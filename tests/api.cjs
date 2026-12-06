// Prüft den Kern ohne Browser: die lokale Schnittstelle und die Befehlszeile gegen den Übungs-Cluster.
// Die Abschnitte laufen nacheinander gegen dasselbe ocdeck (Reihenfolge ganz unten); was mehrere von
// ihnen brauchen, bekommen sie ausdrücklich übergeben. Die Dateien im Container, Adressen außerhalb und
// der Java-Dienst stehen in eigenen Dateien in tests/api/, dazu die Helfer, die mehrere Abschnitte nutzen.
//
// Aufruf:  node tests/api.cjs            (nach dev/cluster-up.sh und einem Build)

const fs = require('node:fs');
const path = require('node:path');
const { CONTEXT, KUBECONFIG, OC, PORTS, TOKEN, brokenDemo, check, httpGet, oc, ocProcesses, portOpen, run, sleep, startOcdeck, until, workDir } =
  require('./harness.cjs');
const { NS, ORDERS, ORDERS_API, PORT, api, cli, exposedPorts, forwardsOf, get, ordersScope, podsOf, request, scope, whileProtected } =
  require('./api/common.cjs');
const { containerFiles } = require('./api/files.cjs');
const { debugLeavesEnvFrom, debugging, logLevels } = require('./api/java.cjs');
const { outsideAddresses } = require('./api/outside.cjs');

/** Ein Kontext, dessen Cluster nicht antwortet (siehe `setUp`). */
const UNREACHABLE = 'ocdeck-offline';
const API_PORT = 18181;
const REDIS_PORT = 16479;
const LEDGER_PORT = 18182;

/** Der Pod, dessen Container immer wieder abstürzt; der Pod selbst bleibt. */
const crashPod = () => podsOf('notification-worker')[0];

const allActive = (profile) => async () => {
  const f = await forwardsOf(profile.id);
  return f.length === profile.forwards.length && f.every((x) => x.state === 'active') ? f : null;
};
const paymentForwards = () => ocProcesses(/port-forward --namespace=payments-/);

/** Das Terminal in einem Pod von redis; `extra` trägt das Token. */
const shellUrl = (extra) => `ws://127.0.0.1:${PORT}/api/shell` + scope({ name: podsOf('redis')[0], ...extra });
/** Ob ocdeck die WebSocket-Verbindung annimmt. */
const wsResult = (url) =>
  new Promise((resolve) => {
    const ws = new WebSocket(url);
    ws.onopen = () => (ws.close(), resolve('offen'));
    ws.onerror = () => resolve('abgewiesen');
  });

/** Der Konfigurationsordner eines ocdeck, das `ocdeck up` im Hintergrund gestartet hat, bis es wieder beendet ist. */
let daemonDir = null;

async function cleanup() {
  if (daemonDir) cli(daemonDir, ['quit'], PORTS.apiBackground);
  try {
    oc('scale', 'deploy/ledger-service', '-n', NS, '--replicas=1');
    brokenDemo(0);
  } catch {
    // Der Cluster ist dann ohnehin nicht erreichbar.
  }
}

/**
 * Startet ocdeck mit eigenem Ordner, Meldungen in eine Datei und einem zweiten Cluster ohne Verbindung,
 * und wartet, bis die Dienste bereit sind. `t.server` ist das laufende ocdeck; `t.start` startet es neu.
 */
async function setUp() {
  const work = workDir('api');
  const configDir = path.join(work, 'config');
  const notifyLog = path.join(work, 'notify.log');
  const notifyCmd = path.join(work, 'notify.sh');
  fs.writeFileSync(notifyCmd, `#!/bin/sh\nprintf '%s | %s\\n' "$1" "$2" >> "${notifyLog}"\n`, { mode: 0o755 });
  // Ein zweiter Cluster, zu dem es keine Verbindung gibt: An der Adresse lauscht nichts.
  const offline = path.join(work, 'offline.kubeconfig');
  fs.writeFileSync(
    offline,
    `apiVersion: v1\nkind: Config\nclusters:\n- name: offline\n  cluster:\n    server: https://127.0.0.1:1\nusers:\n- name: offline\n  user: {}\ncontexts:\n- name: ${UNREACHABLE}\n  context:\n    cluster: offline\n    user: offline\n`,
  );
  const env = {
    OCDECK_NOTIFY_CMD: notifyCmd,
    // Die Meldefrist liegt deutlich über der Dauer eines Pod-Wechsels (rund eine Sekunde, auf einem ausgelasteten Rechner auch zwei).
    OCDECK_ALERT_SECS: '5',
    OCDECK_WATCH_SECS: '3',
    KUBECONFIG: [KUBECONFIG, offline].join(path.delimiter),
  };
  const t = {
    work,
    configDir,
    notices: () => (fs.existsSync(notifyLog) ? fs.readFileSync(notifyLog, 'utf8') : ''),
    server: null,
    /** Startet ocdeck, auf Wunsch mit einem anderen `oc`. */
    start: async (ocPath) => (t.server = await startOcdeck({ port: PORT, configDir, env, ocPath })),
  };
  await t.start();

  // Ausgangslage: alle Dienste vollständig bereit, sonst messen die Prüfungen den Zustand des vorigen Laufs.
  for (const target of ['deploy/payment-api', 'deploy/ledger-service', 'sts/redis']) {
    oc('rollout', 'status', target, '-n', NS, '--timeout=180s');
  }
  await until(() => podsOf('payment-api').length === 2 && podsOf('ledger-service').length === 1, 60000, 500);
  return t;
}

/** Pod-Details mit Diagnose und den letzten Zeilen eines Absturzes, Workloads, ConfigMaps und Secrets. */
async function podDetails() {
  const pod = crashPod();
  const detail = (await get('/pod' + scope({ name: pod }))).body;
  const worker = detail.pod.containers.find((c) => c.name === 'worker');
  check('Pod-Details nennen, wie der letzte Lauf endete', worker?.last?.exit_code === 1 && worker.last.reason === 'Error', JSON.stringify(worker?.last));
  check('Pod-Details bringen die Ereignisse mit', detail.events.some((e) => e.warning && /back-?off/i.test(e.reason)), detail.events.length + ' Ereignisse');
  check(
    'Die Diagnose nennt den Absturz und verweist auf den letzten Lauf',
    detail.diagnosis?.cause === 'Der Container „worker“ stürzt ab (Exit-Code 1).' && detail.diagnosis.logs?.container === 'worker',
    JSON.stringify(detail.diagnosis),
  );
  // Welcher Lauf die Zeilen hat, sagt die Diagnose wie in der Oberfläche: Ist der Container gerade beendet,
  // der aktuelle, sonst der vor dem Neustart. Die Läufe davor räumt der Cluster weg.
  let tail = null;
  const tailOk = await until(async () => {
    const diagLogs = (await get('/pod' + scope({ name: pod }))).body?.diagnosis?.logs;
    if (!diagLogs) return false;
    const r = await get('/logs/tail' + scope({ name: pod, container: diagLogs.container, previous: String(diagLogs.previous) }));
    tail = { diagLogs, body: r.body };
    return r.status === 200 && r.body.lines.some((l) => l.includes('SMTP_HOST'));
  }, 15000, 1000);
  check('Die letzten Zeilen des abgestürzten Laufs kommen einzeln', !!tailOk, JSON.stringify(tail));
  check('Ohne Container gibt es keine Zeilen', (await get('/logs/tail' + scope({ name: pod }))).status === 400);

  const workloads = (await get('/workloads' + scope())).body.workloads;
  const api1 = workloads.find((w) => w.name === 'payment-api');
  check('Workloads mit Anzahl und Art', api1?.kind === 'deploy' && api1.replicas === 2 && workloads.some((w) => w.kind === 'sts' && w.name === 'redis'));

  const cms = (await get('/configmaps' + scope())).body.configmaps;
  check('ConfigMaps ohne Cluster-Interna', cms.some((c) => c.name === 'payment-api-config' && c.data.LOG_LEVEL === 'DEBUG') && !cms.some((c) => c.name === 'kube-root-ca.crt'));
  const secretsRes = await request('/secrets' + scope());
  const secretsText = await secretsRes.text();
  const secrets = JSON.parse(secretsText).secrets;
  check('Secrets zeigen Schlüssel, aber keine Werte', secrets.some((s) => s.name === 'postgres-credentials' && s.keys.join() === 'password,username') && !/uebungs|dWVidW5ncy/.test(secretsText));
  const revealed = (await get('/secret' + scope({ name: 'postgres-credentials', key: 'password' }))).body;
  check('Ein Secret-Wert wird einzeln aufgedeckt', revealed.text === 'uebungs-passwort');
  check('Ungültige Namen werden abgewiesen', (await get('/pod' + scope({ name: '--all' }))).status === 400);
}

/** Die Logs des vorigen Laufs und Live-Logs mehrerer Pods in einem Strom. */
async function logs() {
  // Kurz nach einem Neustart des Containers liefert der Cluster die alten Logs manchmal erst beim zweiten Versuch.
  const pod = crashPod();
  let prev = { lines: [] };
  const prevOk = await until(async () => {
    prev = (await get('/logs/previous' + scope({ name: pod }))).body;
    return (prev.lines || []).some((l) => l.text.includes('SMTP_HOST') && l.container === 'worker');
  }, 15000, 1000);
  check('Logs des vorherigen Containers', !!prevOk, JSON.stringify(prev).slice(0, 160));
  const abort = new AbortController();
  const stream = await request('/logs' + scope({ pods: podsOf('payment-api').join(','), tail: '5' }), { signal: abort.signal });
  const reader = stream.body.pipeThrough(new TextDecoderStream()).getReader();
  let streamed = '';
  const seenPods = new Set();
  await until(async () => {
    const { value } = await reader.read();
    streamed += value || '';
    for (const m of streamed.matchAll(/"pod":"([^"]+)"/g)) seenPods.add(m[1]);
    return seenPods.size >= 2;
  }, 15000, 10);
  check('Live-Logs mehrerer Pods in einem Strom', seenPods.size >= 2 && /server is listening/.test(streamed), [...seenPods].join(', '));
  const logProcesses = () => ocProcesses(/logs --namespace=payments-dev/);
  check('Dabei läuft je Pod ein oc logs', logProcesses() === 2, logProcesses());
  abort.abort();
  await reader.cancel().catch(() => {});
  check('Schließen des Stroms beendet die Prozesse', !!(await until(() => logProcesses() === 0, 5000)));
}

/**
 * Legt das Profil „SIT payments“ an, mit Platzhaltern für Secret und ConfigMap und einer Properties-Datei,
 * und startet es. Eingabe, Profil und Datei brauchen die Abschnitte danach.
 */
async function profileWithSecrets({ work }) {
  const propsFile = path.join(work, 'application-local.properties');
  const input = {
    name: 'SIT payments',
    context: CONTEXT,
    namespace: NS,
    properties_file: propsFile,
    forwards: [
      { target: 'svc/payment-api', remote_port: 8080, local_port: API_PORT, property: 'payment.api.base-url=http://localhost:{port}' },
      { target: 'svc/redis', remote_port: 6379, local_port: REDIS_PORT, property: 'db.password={secret:postgres-credentials/password}' },
      { target: 'deploy/ledger-service', remote_port: 8080, local_port: LEDGER_PORT, property: 'log.level={configmap:payment-api-config/LOG_LEVEL}' },
    ],
  };
  const bad = await api('POST', '/profiles', { ...input, forwards: [{ ...input.forwards[0], property: 'x={secret:kaputt}' }] });
  check('Falsch geschriebener Platzhalter wird beim Speichern abgelehnt', bad.status === 400 && /Platzhalter/.test(bad.body.error.message));
  const profile = (await api('POST', '/profiles', input)).body;
  check('Vorschau lässt Secrets als Platzhalter stehen', profile.needs_cluster === true && profile.properties.includes('{secret:postgres-credentials/password}') && profile.properties.includes(`localhost:${API_PORT}`));
  const resolved = (await get(`/profiles/${profile.id}/properties`)).body.text;
  const expected = `payment.api.base-url=http://localhost:${API_PORT}\ndb.password=uebungs-passwort\nlog.level=DEBUG`;
  check('Platzhalter werden aus Secret und ConfigMap gefüllt', resolved === expected, resolved);

  const started = (await api('POST', `/profiles/${profile.id}/start`)).body;
  const written = fs.existsSync(propsFile) ? fs.readFileSync(propsFile, 'utf8') : '';
  check('Start schreibt die Properties-Datei', started.written === propsFile && written.startsWith('# ocdeck:') && written.endsWith(expected + '\n'), started.warning || written.slice(0, 60));
  check('Datei mit Secret ist nur für den Nutzer lesbar', (fs.statSync(propsFile).mode & 0o777) === 0o600, (fs.statSync(propsFile).mode & 0o777).toString(8));
  return { input, profile, propsFile };
}

/** Die Forwards hängen an einem ausgesuchten Pod und wechseln von selbst, wenn er endet. */
async function forwardsFollowPods(profile) {
  const fwd = await until(allActive(profile), 30000);
  check('Alle drei Forwards werden aktiv', !!fwd);
  const apiFwd = () => forwardsOf(profile.id).then((f) => f.find((x) => x.forward_id === profile.forwards[0].id));
  const firstPod = (await apiFwd()).pod;
  check('Der Forward nennt seinen Pod', podsOf('payment-api').includes(firstPod), firstPod);
  check('Auch ein Deployment als Ziel wird aufgelöst', /^ledger-service-/.test(fwd.find((x) => x.forward_id === profile.forwards[2].id).pod || ''));
  check('HTTP kommt an', (await httpGet(API_PORT)) === 'payment-api in payments-dev' && (await httpGet(LEDGER_PORT)) === 'ledger-service in payments-dev');
  const { exposed, checked } = await exposedPorts([PORT, API_PORT, REDIS_PORT]);
  check('Oberfläche und Forwards sind nur auf diesem Rechner erreichbar', exposed.length === 0, exposed.join(', ') || `${checked} Adressen geprüft`);
  const cmds = (await get('/commands')).body.commands;
  check('Befehlsprotokoll zeigt den Pod-Forward', cmds.some((c) => c.command.includes(`port-forward --namespace=${NS} pod/${firstPod} ${API_PORT}:8080`)));

  // Der Pod endet, ohne dass jemand über den Forward zugreift.
  const del = await api('POST', '/pods/delete', { context: CONTEXT, namespace: NS, name: firstPod });
  check('Pod löschen über die Schnittstelle', del.status === 200);
  const t0 = Date.now();
  const moved = await until(async () => {
    const f = await apiFwd();
    return f.state === 'active' && f.pod && f.pod !== firstPod ? f : null;
  }, 30000, 150);
  check('Forward wechselt von selbst auf einen anderen Pod', !!moved && moved.restarts >= 1, moved ? `${moved.pod} nach ${Date.now() - t0} ms` : 'kein Wechsel');
  check('Die erste Verbindung danach gelingt', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
}

/** Eine Properties-Datei, die nicht von ocdeck stammt, bleibt unberührt. */
async function foreignFile({ work }, { input, profile }) {
  const foreign = path.join(work, 'application.properties');
  fs.writeFileSync(foreign, 'spring.application.name=payments\n');
  await api('PUT', `/profiles/${profile.id}`, { ...input, properties_file: foreign, forwards: profile.forwards });
  const refused = await api('POST', `/profiles/${profile.id}/properties/write`);
  check('Eine fremde Datei wird nicht überschrieben', refused.status === 400 && /stammt nicht von ocdeck/.test(refused.body.error.message) && fs.readFileSync(foreign, 'utf8') === 'spring.application.name=payments\n');
  await api('PUT', `/profiles/${profile.id}`, { ...input, forwards: profile.forwards });
  await until(allActive(profile), 30000);
}

/** status, down und up gegen das laufende ocdeck, dazu ein zweiter Start. */
async function commandLine({ configDir }, { propsFile }) {
  const st = cli(configDir, ['status']);
  check('ocdeck status listet Profile und Zustände', st.status === 0 && /SIT payments/.test(st.stdout) && /svc\/payment-api:8080 -> localhost:18181\s+aktiv/.test(st.stdout), st.stdout + st.stderr);
  const dn = cli(configDir, ['down', 'sit PAYMENTS']);
  check('ocdeck down stoppt (Name ohne Rücksicht auf Großschreibung)', dn.status === 0 && !(await portOpen(API_PORT)), dn.stdout + dn.stderr);
  fs.rmSync(propsFile);
  const upRes = cli(configDir, ['up', 'SIT payments']);
  check('ocdeck up wartet, bis alles steht', upRes.status === 0 && (upRes.stdout.match(/aktiv/g) || []).length === 3 && upRes.stdout.includes(`Properties: ${propsFile}`), upRes.stdout + upRes.stderr);
  check('Danach sind die Dienste sofort erreichbar', (await httpGet(API_PORT)) === 'payment-api in payments-dev' && fs.existsSync(propsFile));
  const unknown = cli(configDir, ['up', 'gibt es nicht']);
  check('Unbekanntes Profil: Fehler mit den vorhandenen Namen', unknown.status === 1 && /Vorhanden: SIT payments/.test(unknown.stderr), unknown.stderr);
  const twice = cli(configDir, ['--no-open']);
  check('Zweiter Start erkennt das laufende ocdeck', twice.status === 0 && /läuft schon/.test(twice.stdout), twice.stdout + twice.stderr);
}

/** Nach einem Neustart laufen die Forwards wieder, die vorher an waren, ohne „Fortsetzen“ keiner. */
async function resume(t, profile) {
  await api('POST', `/profiles/${profile.id}/forwards/${profile.forwards[1].id}/stop`);
  await t.server.stop();
  check('Beenden nimmt die Forwards mit', paymentForwards() === 0 && !fs.existsSync(path.join(t.configDir, 'runtime.json')));
  await t.start();
  const resumed = await until(async () => {
    const f = await forwardsOf(profile.id).catch(() => []);
    const on = f.filter((x) => x.state === 'active').map((x) => x.forward_id).sort();
    return on.join() === [profile.forwards[0].id, profile.forwards[2].id].sort().join() ? f : null;
  }, 30000);
  check('Nach dem Neustart laufen genau die Forwards, die vorher an waren', !!resumed && !(await portOpen(REDIS_PORT)) && (await httpGet(API_PORT)) === 'payment-api in payments-dev');
  await api('PUT', '/settings', { restore: false });
  await t.server.stop();
  await t.start();
  await sleep(1500);
  check('Ohne „Fortsetzen“ bleibt nach dem Neustart alles aus', (await forwardsOf(profile.id)).every((f) => f.state === 'stopped') && !(await portOpen(API_PORT)));
  await api('PUT', '/settings', { restore: true });
}

/** Meldungen über einen dauerhaft unterbrochenen Forward und einen abstürzenden Pod, jeweils einmal. */
async function notifications({ notices }, profile) {
  await api('POST', `/profiles/${profile.id}/forwards/${profile.forwards[2].id}/start`);
  await until(async () => (await forwardsOf(profile.id)).some((f) => f.forward_id === profile.forwards[2].id && f.state === 'active'), 20000);
  const scaled = await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 0 });
  check('Skalieren über die Schnittstelle', scaled.status === 200);
  const alerted = await until(() => /SIT payments: deploy\/ledger-service ist unterbrochen/.test(notices()), 30000);
  check('Dauerhaft unterbrochener Forward wird gemeldet', !!alerted, notices().trim().split('\n').pop());
  await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 1 });
  const back = await until(async () => (await httpGet(LEDGER_PORT)) === 'ledger-service in payments-dev', 60000, 500);
  check('Kommt der Pod zurück, steht der Forward wieder', !!back);
  check('Ein kurzer Pod-Wechsel wurde vorhin nicht gemeldet', !/payment-api ist unterbrochen/.test(notices()));

  // Ein Favorit in einem Cluster ohne Verbindung steht davor: Der andere wird trotzdem beobachtet.
  await api('PUT', '/settings', { favorites: [{ context: UNREACHABLE, namespace: NS }, { context: CONTEXT, namespace: NS }] });
  const crashed = await until(() => /payments-dev: notification-worker stürzt wiederholt ab/.test(notices()), 20000);
  check('Abstürzender Pod in einem Favoriten wird gemeldet, auch hinter einem Cluster ohne Verbindung', !!crashed, notices().trim().split('\n').pop());
  const linesBefore = notices().split('\n').length;
  await sleep(7000);
  check('Derselbe Absturz wird nicht ständig wiederholt', notices().split('\n').length === linesBefore);
  // Ab hier wieder nur der erreichbare Cluster, damit die Abfragen an den anderen aufhören.
  await api('PUT', '/settings', { favorites: [{ context: CONTEXT, namespace: NS }] });
}

/** Im Schreibschutz ändert ocdeck nichts am Cluster, liest aber weiter. */
async function writeProtection() {
  await whileProtected(async () => {
    const blockedDelete = await api('POST', '/pods/delete', { context: CONTEXT, namespace: NS, name: podsOf('redis')[0] });
    const blockedScale = await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 3 });
    const blockedRestart = await api('POST', '/workloads/restart', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service' });
    check('Schreibschutz blockt Löschen, Skalieren und Neustart', [blockedDelete, blockedScale, blockedRestart].every((r) => r.status === 403 && r.body.error.kind === 'protected'));
    check('Schreibschutz blockt auch das Terminal', (await wsResult(shellUrl({ token: TOKEN }))) === 'abgewiesen');
    const blockedDebug = await api('POST', '/debug/start', ORDERS_API);
    const blockedLevel = await api('POST', '/loggers', { ...ORDERS_API, logger: 'ROOT', level: 'DEBUG' });
    const blockedExpose = await api('POST', '/loggers/expose', { ...ORDERS_API, target: 'deployment/shipping-api' });
    const blockedConceal = await api('POST', '/loggers/conceal', { ...ORDERS_API, target: 'deployment/shipping-api' });
    check(
      'Schreibschutz blockt Debugger, Log-Level und die Freigabe von /loggers',
      [blockedDebug, blockedLevel, blockedExpose, blockedConceal].every((r) => r.status === 403 && r.body.error.kind === 'protected'),
    );
    check('Lesen bleibt im Schreibschutz möglich', (await get('/pods' + scope())).status === 200);
  });
}

async function restartDeployment() {
  const before = podsOf('ledger-service').join();
  const restarted = await api('POST', '/workloads/restart', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service' });
  const replaced = await until(() => podsOf('ledger-service').join() !== before, 30000, 500);
  check('Neustart eines Deployments tauscht die Pods', restarted.status === 200 && !!replaced);
}

async function terminal() {
  check('Terminal ohne Token wird abgewiesen', (await wsResult(shellUrl({ token: 'falsch' }))) === 'abgewiesen');
  const shellOut = await new Promise((resolve) => {
    const ws = new WebSocket(shellUrl({ token: TOKEN }));
    ws.binaryType = 'arraybuffer';
    let out = '';
    const done = (v) => (ws.close(), resolve(v));
    const timer = setTimeout(() => done(out), 15000);
    ws.onopen = () => {
      ws.send(JSON.stringify({ t: 'r', c: 100, r: 30 }));
      // Die Rechnung steht nur im Ergebnis, nicht im Echo der Eingabe.
      setTimeout(() => ws.send(JSON.stringify({ t: 'i', d: 'echo ocdeck-$((6*7)); stty size\r' })), 800);
    };
    ws.onmessage = (e) => {
      out += typeof e.data === 'string' ? e.data : Buffer.from(e.data).toString('utf8');
      if (/ocdeck-42/.test(out) && /30 100/.test(out)) (clearTimeout(timer), done(out));
    };
    ws.onerror = () => (clearTimeout(timer), resolve('Fehler: ' + out));
  });
  check('Terminal im Pod führt Befehle aus und kennt die Fenstergröße', /ocdeck-42/.test(shellOut) && /30 100/.test(shellOut), shellOut.replace(/\s+/g, ' ').slice(-120));
  check('Schließen des Terminals beendet oc exec', !!(await until(() => ocProcesses(/exec --stdin --tty/) === 0, 5000)));
}

/** Wiederholte Abfragen stehen nur einmal im Befehlsprotokoll. */
async function compactLog() {
  for (let i = 0; i < 4; i++) await get('/pods' + scope());
  // Läuft dieselbe Abfrage gerade (die Hintergrundprüfung der Favoriten), gilt der Eintrag so lange als laufend
  // oder hat kurz einen Zwilling. Gezählt wird deshalb, sobald genau ein abgeschlossener Eintrag dasteht.
  let podGets = [];
  await until(async () => {
    const log = (await get('/commands')).body.commands;
    podGets = log.filter((c) => c.command === `oc --context=${CONTEXT} get pods --namespace=${NS} -o json` && c.duration_ms !== null);
    return podGets.length === 1 && podGets[0].runs >= 4;
  }, 5000);
  check('Wiederholte Abfragen stehen nur einmal im Protokoll', podGets.length === 1 && podGets[0].runs >= 4, `${podGets.length} Einträge, ${podGets[0]?.runs}×`);
}

/** Warum läuft der Pod nicht? Die kaputten Dienste in orders-dev, je mit ihrer Ursache. */
async function diagnoses() {
  brokenDemo(1);
  const diagnosisOf = async (app) => {
    const pod = podsOf(app, ORDERS)[0];
    return pod ? (await get('/pod' + ordersScope({ name: pod }))).body?.diagnosis : null;
  };
  const expected = {
    'invoice-service': (d) => d.cause === 'Das Secret „invoice-db“ fehlt.',
    // Der Cluster meldet das Ende am Limit nicht immer als OOMKilled, manchmal nur mit Exit-Code 137;
    // dann vermutet die Diagnose den Speicher.
    'pdf-renderer': (d) =>
      d.cause === 'Zu wenig Speicher: Der Container „app“ wurde am Limit von 16Mi beendet (OOMKilled).' ||
      (d.cause === 'Der Container „app“ wurde hart beendet (Exit-Code 137).' && !!d.hint?.startsWith('Vermutlich zu wenig Speicher: Am Limit von 16Mi')),
    'search-indexer': (d) => d.cause === 'Die Readiness-Probe (GET /ready auf Port 8081) schlägt fehl: Verbindung abgelehnt.',
    'audit-log': (d) => d.cause === 'Die Liveness-Probe (GET /health auf Port 8080) schlägt fehl: Verbindung abgelehnt.',
    'mail-relay': (d) => d.cause === 'Kein Node hat genug Speicher frei: Der Pod fordert 64Gi Speicher an.',
    'report-export': (d) => d.cause === 'Das Image „hashicorp/http-echo:9.9.9“ gibt es nicht.',
  };
  for (const [app, ok] of Object.entries(expected)) {
    let last = null;
    // Die Pods brauchen einen Moment, bis sie in ihrem Fehler angekommen sind.
    const found = await until(async () => ok((last = await diagnosisOf(app)) ?? {}), 90000, 2000);
    check(`Diagnose: ${app}`, !!found, JSON.stringify(last));
  }
  const ordersWorkloads = (await get('/workloads' + ordersScope())).body.workloads;
  const batchExport = ordersWorkloads.find((w) => w.name === 'batch-export');
  check('Diagnose ohne Pod: Die Quota verhindert ihn', batchExport?.problem?.cause === 'Neue Pods scheitern an der Quota „no-besteffort“ des Namespace.', JSON.stringify(batchExport?.problem));
  check('Laufende Dienste haben keine Diagnose', ordersWorkloads.find((w) => w.name === 'orders-api')?.problem === null);
  brokenDemo(0);
}

/** Anmelden ruft oc login --web mit der Adresse des Clusters auf; geprüft mit einem `oc`, das den Aufruf mitschreibt. */
async function login(t) {
  await t.server.stop();
  const fakeLog = path.join(t.work, 'login-args.log');
  const fakeOc = path.join(t.work, 'oc-wrapper.sh');
  fs.writeFileSync(fakeOc, `#!/bin/sh\ncase "$*" in *"login --web"*) echo "$*" > "${fakeLog}"; exit 0;; esac\nexec "${OC}" "$@"\n`, { mode: 0o755 });
  await t.start(fakeOc);
  const loginRes = await api('POST', '/login', { context: CONTEXT });
  const loginArgs = fs.existsSync(fakeLog) ? fs.readFileSync(fakeLog, 'utf8').trim() : '';
  check('Anmelden ruft oc login --web für den Cluster auf', loginRes.status === 200 && /^login --web --server=https:\/\/127\.0\.0\.1:\d+$/.test(loginArgs), loginArgs);
}

/** ocdeck up startet bei Bedarf selbst ein ocdeck im Hintergrund; läuft dort eines in anderer Version, lehnt es ab. */
async function background({ work, configDir, server }, profile) {
  // Das Profil soll das ocdeck im Hintergrund starten; das ocdeck des Tests gibt es dafür samt seinen Ports frei.
  await api('POST', `/profiles/${profile.id}/stop`);
  await server.stop();
  daemonDir = path.join(work, 'daemon');
  fs.mkdirSync(daemonDir);
  fs.copyFileSync(path.join(configDir, 'profiles.json'), path.join(daemonDir, 'profiles.json'));
  const dUp = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  check('ocdeck up ohne laufendes ocdeck startet eines im Hintergrund', dUp.status === 0 && (await httpGet(API_PORT)) === 'payment-api in payments-dev', dUp.stdout + dUp.stderr);
  const dStatus = cli(daemonDir, ['status'], PORTS.apiBackground);
  check('Das Hintergrund-ocdeck bleibt nach dem Aufruf bestehen', /localhost:18181\s+aktiv/.test(dStatus.stdout), dStatus.stdout);
  // Eine andere Version im Hintergrund, hier nur in runtime.json vorgetäuscht: Lesen und Stoppen
  // gehen weiter, nur up lehnt sie ab, bevor es etwas auslöst.
  const runtimeFile = path.join(daemonDir, 'runtime.json');
  const ownRuntime = fs.readFileSync(runtimeFile, 'utf8');
  fs.writeFileSync(runtimeFile, JSON.stringify({ ...JSON.parse(ownRuntime), version: '0.0.1' }));
  const dOtherStatus = cli(daemonDir, ['status'], PORTS.apiBackground);
  check('ocdeck status zeigt auch bei einer anderen Version, was es lesen kann', /localhost:18181\s+aktiv/.test(dOtherStatus.stdout), dOtherStatus.stdout + dOtherStatus.stderr);
  const dDown = cli(daemonDir, ['down', 'SIT payments'], PORTS.apiBackground);
  const downClean = await until(async () => paymentForwards() === 0, 5000);
  check('ocdeck down stoppt auch bei einer anderen Version', dDown.status === 0 && !!downClean, dDown.stdout + dDown.stderr);
  const dOther = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  const startedAnyway = await until(async () => paymentForwards() > 0, 2000);
  check('Läuft eine andere Version, nennt ocdeck up den Ausweg und startet nichts', dOther.status !== 0 && /läuft ocdeck 0\.0\.1, .*`ocdeck quit`/.test(dOther.stderr) && !startedAnyway, dOther.stderr);
  fs.writeFileSync(runtimeFile, ownRuntime);
  const dUpAgain = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  check('Dieselbe Version nimmt ocdeck up wieder an', dUpAgain.status === 0, dUpAgain.stdout + dUpAgain.stderr);
  const dQuit = cli(daemonDir, ['quit'], PORTS.apiBackground);
  const quitClean = await until(async () => !(await portOpen(API_PORT)) && paymentForwards() === 0, 5000);
  check('ocdeck quit beendet es samt Forwards', dQuit.status === 0 && !!quitClean, dQuit.stdout + dQuit.stderr);
  daemonDir = null;
}

run(async () => {
  const t = await setUp();
  await podDetails();
  await logs();
  const payments = await profileWithSecrets(t);
  await forwardsFollowPods(payments.profile);
  await foreignFile(t, payments);
  await commandLine(t, payments);
  await resume(t, payments.profile);
  await notifications(t, payments.profile);
  await writeProtection();
  await restartDeployment();
  await terminal();
  await containerFiles();
  await compactLog();
  await outsideAddresses(t);
  await diagnoses();
  await logLevels();
  await debugging(t);
  await debugLeavesEnvFrom();
  await login(t);
  await background(t, payments.profile);
}, cleanup);
