// Prüft den Kern ohne Browser: die lokale Schnittstelle und die Befehlszeile gegen den Übungs-Cluster.
// Die Abschnitte laufen nacheinander gegen dasselbe ocdeck (Reihenfolge ganz unten); was mehrere von
// ihnen brauchen, bekommen sie ausdrücklich übergeben.
//
// Aufruf:  node tests/api.cjs            (nach dev/cluster-up.sh und einem Build)

const { spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { BIN, CONTEXT, ENV, KUBECONFIG, OC, PORTS, TOKEN, brokenDemo, check, client, httpGet, oc, ocProcesses, portOpen, run, sleep, startOcdeck, until, workDir } =
  require('./harness.cjs');
const { fakeIde, silentListener } = require('./ide.cjs');

const PORT = PORTS.api;
/** Ein Kontext, dessen Cluster nicht antwortet (siehe `setUp`). */
const UNREACHABLE = 'ocdeck-offline';
const NS = 'payments-dev';
const ORDERS = 'orders-dev';
const API_PORT = 18181;
const REDIS_PORT = 16479;
const LEDGER_PORT = 18182;
/** Der Java-Dienst für Schreibschutz, Log-Level und Debuggen. */
const ORDERS_API = { context: CONTEXT, namespace: ORDERS, target: 'deployment/orders-api' };

const { request, api, get, whileProtected } = client(PORT);
/** Für Aufrufe ohne Token: Download-Links und die Abweisung ohne Token. */
const origin = `http://127.0.0.1:${PORT}`;
const scope = (extra = {}) => '?' + new URLSearchParams({ context: CONTEXT, namespace: NS, ...extra });
const ordersScope = (extra = {}) => scope({ namespace: ORDERS, ...extra });

/** Schickt Daten an ein Echo hinter dem Port und liefert, was zurückkommt. */
function echo(port, data, timeoutMs = 15000) {
  return new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port });
    const chunks = [];
    let size = 0;
    const done = () => (s.destroy(), resolve(Buffer.concat(chunks)));
    s.setTimeout(timeoutMs, done);
    s.on('connect', () => s.write(data));
    s.on('data', (d) => {
      chunks.push(d);
      size += d.length;
      if (size >= data.length) done();
    });
    s.on('error', done);
    s.on('end', done);
  });
}

const podsOf = (app, ns = NS) =>
  oc('get', 'pods', '-n', ns, '-l', `app=${app}`, '-o', 'jsonpath={.items[*].metadata.name}').trim().split(/\s+/).filter(Boolean);
/** Der Pod, dessen Container immer wieder abstürzt; der Pod selbst bleibt. */
const crashPod = () => podsOf('notification-worker')[0];

const cli = (configDir, args, port = PORT) =>
  spawnSync(BIN, ['--port', String(port), '--oc', OC, '--config-dir', configDir, ...args], {
    env: { ...ENV, OCDECK_TOKEN: TOKEN },
    encoding: 'utf8',
    timeout: 90000,
  });

const forwardsOf = async (profileId) => (await get('/forwards')).body.forwards.filter((f) => f.profile_id === profileId);
const allActive = (profile) => async () => {
  const f = await forwardsOf(profile.id);
  return f.length === profile.forwards.length && f.every((x) => x.state === 'active') ? f : null;
};
const paymentForwards = () => ocProcesses(/port-forward --namespace=payments-/);
const ordersDeploy = () => JSON.parse(oc('get', 'deploy/orders-api', '-n', ORDERS, '-o', 'json'));
/** Die Variablen von orders-api als Text: Dort steht der Agent für den Debugger, solange er drin ist. */
const agentEnv = () => JSON.stringify(ordersDeploy().spec.template.spec.containers[0].env || []);

/** Welche der `ports` über eine Netzwerk-Adresse des Rechners erreichbar sind; ocdeck hört nur auf 127.0.0.1. */
async function exposedPorts(ports) {
  const hosts = Object.values(os.networkInterfaces()).flat().filter((a) => a.family === 'IPv4' && !a.internal).map((a) => a.address);
  const exposed = [];
  for (const host of hosts) {
    for (const port of ports) if (await portOpen(port, host)) exposed.push(`${host}:${port}`);
  }
  return { exposed, checked: hosts.length };
}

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

/** Dateien im Container: lesen, schreiben, hoch- und herunterladen, anlegen und löschen, mit ihren Grenzen. */
async function containerFiles() {
  // report-service: Debian, läuft als Benutzer 1000, Konfiguration schreibgeschützt aus einer ConfigMap.
  oc('rollout', 'status', 'deploy/report-service', '-n', NS, '--timeout=180s');
  const reportPod = podsOf('report-service')[0];
  const ft = { context: CONTEXT, namespace: NS, name: reportPod, container: 'app' };
  const fq = (extra) => '?' + new URLSearchParams({ ...ft, ...extra });
  const listing = (...paths) => get('/files/list' + fq({ paths: paths.join('\n') }));
  const readFile = (p) => get('/files/read' + fq({ path: p }));
  const writeFile = async (p, body, extra = {}) => {
    const res = await request('/files/write' + fq({ path: p, ...extra }), {
      method: 'PUT',
      headers: { 'content-type': 'application/octet-stream' },
      body,
    });
    return { status: res.status, body: await res.json().catch(() => null) };
  };
  const fetchDownload = async (p, dir = false) => {
    const link = await api('POST', '/files/link', { ...ft, path: p, dir });
    if (link.status !== 200) return { link, data: null };
    const res = await fetch(origin + link.body.url);
    return { link, res, data: Buffer.from(await res.arrayBuffer()) };
  };
  const names = (l) => (l?.entries ?? []).map((e) => e.name);

  const start = await listing('.', '/');
  const [workingDir, rootDir] = start.body?.listings ?? [];
  check('Dateien: Arbeitsverzeichnis und Wurzel in einem Aufruf', start.status === 200 && workingDir?.path === '/app' && rootDir?.path === '/' && names(rootDir).includes('etc'), JSON.stringify(start.body).slice(0, 160));
  const config = (await listing('/app/config', '/root')).body.listings;
  const appYaml = config[0].entries.find((e) => e.name === 'application.yaml');
  const dataLink = config[0].entries.find((e) => e.name === '..data');
  check('Verweise zeigen, worauf sie zeigen', appYaml?.link && appYaml.kind === 'file' && dataLink?.link && dataLink.kind === 'dir', JSON.stringify(appYaml));
  check('Ordner ohne Leserecht: Meldung statt leerer Liste', /nicht lesen/.test(config[1].error ?? ''), config[1].error);
  const yaml = await readFile('/app/config/application.yaml');
  check('Datei lesen', yaml.status === 200 && /port: 8080/.test(yaml.body.text) && yaml.body.writable === false, JSON.stringify(yaml.body).slice(0, 160));
  const big = await readFile('/app/data/cache/export.log');
  check('Große Datei: nur zum Herunterladen', big.body?.too_large === true && big.body.text === null && big.body.size > 2 * 1024 * 1024, JSON.stringify(big.body));
  const bin = await readFile('/app/data/cache/snapshot.bin');
  check('Binärdatei wird erkannt', bin.body?.binary === true && bin.body.text === null && bin.body.size === 65536);
  const proc = await readFile('/proc/self/status');
  check('Dateien ohne Größe (/proc) werden trotzdem gelesen', /^Name:/m.test(proc.body?.text ?? ''), JSON.stringify(proc.body).slice(0, 120));
  const missing = await readFile('/app/gibt-es-nicht');
  check('Fehlende Datei: verständliche Meldung', missing.status === 502 && missing.body.error.kind === 'not_found', JSON.stringify(missing.body));

  // Würde der Name als Befehl gelesen, entstünde /app/data/x (das Skript läuft in /app).
  const odd = '/app/data/Notiz mit Ümlaut $(cd data; touch x) & ;.txt';
  const text = 'Erste Zeile\nZweite Zeile mit Ümlaut und „Anführungszeichen“\n';
  const created = await writeFile(odd, text, { new: 'true' });
  check('Neue Datei mit ungewöhnlichem Namen anlegen', created.status === 200 && created.body.size === Buffer.byteLength(text), JSON.stringify(created.body));
  const again = await writeFile(odd, 'x', { new: 'true' });
  check('Anlegen überschreibt nichts', again.status === 409 && again.body.error.kind === 'conflict');
  const readBack = await readFile(odd);
  check('Inhalt kommt unverändert zurück', readBack.body?.text === text && readBack.body.writable === true);
  const injected = (await listing('/app/data')).body.listings[0];
  check('Der Name wird nicht als Befehl ausgeführt', !names(injected).includes('x') && names(injected).includes(odd.split('/').pop()), names(injected).join(', '));
  const stale = await writeFile(odd, 'neu', { expect: String(readBack.body.modified - 100) });
  check('Speichern über eine inzwischen geänderte Datei wird abgelehnt', stale.status === 409 && /inzwischen/.test(stale.body.error.message));
  const saved = await writeFile(odd, 'neu\n', { expect: String(readBack.body.modified) });
  check('Speichern mit passendem Stand', saved.status === 200 && (await readFile(odd)).body.text === 'neu\n');
  const roFile = await writeFile('/app/config/application.yaml', 'x');
  check('Eingebundene ConfigMap: Meldung zum Schreibschutz', roFile.status === 502 && roFile.body.error.kind === 'forbidden' && /schreibgeschützt/.test(roFile.body.error.message), roFile.body?.error?.message);
  const noRight = await writeFile('/app/neu.txt', 'x', { new: 'true' });
  check('Ohne Schreibrecht: Meldung', noRight.body?.error?.kind === 'forbidden' && /darf das hier nicht/.test(noRight.body.error.message), noRight.body?.error?.message);

  const payload = crypto.randomBytes(3 * 1024 * 1024 + 17);
  const uploaded = await writeFile('/app/data/upload.bin', payload, { new: 'true' });
  const down = await fetchDownload('/app/data/upload.bin');
  check('3 MB hochladen und unverändert herunterladen', uploaded.status === 200 && down.res?.status === 200 && down.data.equals(payload), `${down.data?.length} Bytes`);
  check('Download mit Dateinamen', /attachment; filename="upload.bin"/.test(down.res?.headers.get('content-disposition') ?? ''));
  const reused = await fetch(origin + down.link.body.url);
  check('Ein Download-Link gilt nur einmal', reused.status === 410);
  const tar = await fetchDownload('/app/data/reports', true);
  check('Ordner als tar-Archiv', tar.res?.status === 200 && tar.link.body.name === 'reports.tar' && tar.data.includes(Buffer.from('./reports/2026-11.csv')), `${tar.data?.length} Bytes`);
  const badDownload = await api('POST', '/files/link', { ...ft, path: '/app/gibt-es-nicht' });
  check('Download einer fehlenden Datei scheitert schon beim Link', badDownload.status === 502 && badDownload.body.error.kind === 'not_found');

  const made = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/neu' });
  await writeFile('/app/data/neu/a.txt', 'a', { new: 'true' });
  const notRecursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/neu' });
  const recursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/neu', recursive: true });
  const deletedFile = await api('POST', '/files/delete', { ...ft, path: odd });
  const afterDelete = names((await listing('/app/data')).body.listings[0]);
  check('Ordner anlegen und löschen, Ordner nur ausdrücklich samt Inhalt', made.status === 200 && notRecursive.status === 502 && recursive.status === 200 && !afterDelete.includes('neu'));
  check('Datei löschen', deletedFile.status === 200 && !afterDelete.includes(odd.split('/').pop()));
  await api('POST', '/files/delete', { ...ft, path: '/app/data/upload.bin' });

  const badPaths = await Promise.all([
    readFile('app/relativ'),
    readFile('/a\nb'),
    api('POST', '/files/delete', { ...ft, path: '/', recursive: true }),
    api('POST', '/files/delete', { ...ft, path: '/app/data/../config', recursive: true }),
  ]);
  check('Ungültige Pfade werden abgelehnt (relativ, Zeilenumbruch, Wurzel, ..)', badPaths.every((r) => r.status === 400), badPaths.map((r) => r.status).join(','));
  const noToken = await fetch(`${origin}/api/files/read` + fq({ path: '/etc/hostname' }));
  check('Dateien nur mit Token', noToken.status === 401);
  const noShellFiles = await get('/files/list' + scope({ name: podsOf('ledger-service')[0], paths: '.' }));
  check('Container ohne Shell: klare Meldung', noShellFiles.status === 502 && /keine Shell/.test(noShellFiles.body.error.message), noShellFiles.body?.error?.message);
  const fileCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check('Befehlsprotokoll zeigt oc exec mit Pfad als Argument', fileCmds.some((c) => c.includes(`exec --namespace=${NS} pod/${reportPod} --container=app -- sh -c`) && c.endsWith("sh /app/config/application.yaml 2097152")));

  await whileProtected(async () => {
    const lockedWrite = await writeFile('/app/data/x.txt', 'x', { new: 'true' });
    const lockedDelete = await api('POST', '/files/delete', { ...ft, path: '/app/data/NOTES.md' });
    const lockedMkdir = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/y' });
    check('Schreibschutz blockt Schreiben, Löschen und Anlegen', [lockedWrite, lockedDelete, lockedMkdir].every((r) => r.status === 403 && r.body.error.kind === 'protected'));
    const lockedRead = await readFile('/app/data/NOTES.md');
    const lockedDown = await fetchDownload('/app/data/NOTES.md');
    check('Lesen und Herunterladen bleiben im Schreibschutz möglich', lockedRead.status === 200 && lockedDown.res?.status === 200 && /Notizen/.test(lockedDown.data.toString()));
  });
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

/** Adressen außerhalb des Namespace, erreichbar nur über einen Pod mit socat, bash oder nc. */
async function outsideAddresses({ configDir }) {
  // toolbox hat socat, runner nur bash, cache nur nc, gateway gar keine Shell.
  const EXT = 'payments-ext';
  for (const d of ['toolbox', 'runner', 'cache', 'gateway']) oc('rollout', 'status', `deploy/${d}`, '-n', EXT, '--timeout=180s');
  const partner = 'payment-api.payments-test.svc.cluster.local';
  const echoIp = oc('get', 'svc', 'echo', '-n', EXT, '-o', 'jsonpath={.spec.clusterIP}').trim();
  const gatewayIp = oc('get', 'pods', '-n', EXT, '-l', 'app=gateway', '-o', 'jsonpath={.items[0].status.podIP}').trim();
  const extInput = (forwards) => ({ name: 'Extern', context: CONTEXT, namespace: EXT, forwards, properties_file: '' });
  const row = (host, target, remote_port, local_port, property = '') => ({ host, target, remote_port, local_port, property });
  const badHost = await api('POST', '/profiles', extInput([row('10.0.0.1; id', 'deploy/toolbox', 80, 18399)]));
  const noVia = await api('POST', '/profiles', extInput([row('10.0.0.1', '', 80, 18399)]));
  check('Ungültige Adresse oder fehlender Pod wird abgelehnt', badHost.status === 400 && noVia.status === 400 && /über welchen Pod/.test(noVia.body.error.message), badHost.body?.error?.message);
  const E = { socat: 18311, bash: 18312, nc: 18313, svc: 18314, noShell: 18315, dead: 18316, refused: 18317, refusedEarly: 18318 };
  const ext = (
    await api(
      'POST',
      '/profiles',
      extInput([
        row(partner, 'deploy/toolbox', 8080, E.socat, 'partner.url=http://localhost:{port}'),
        row(echoIp, 'deploy/runner', 7000, E.bash),
        row(partner, 'deploy/cache', 8080, E.nc),
        row(echoIp, 'svc/echo', 7000, E.svc),
        row(echoIp, 'deploy/gateway', 7000, E.noShell),
        // Am Service gibt es diesen Port nicht: Der Verbindungsversuch bleibt ohne Antwort.
        row(echoIp, 'deploy/toolbox', 7999, E.dead),
        // Am Pod selbst ist der Port zu: Die Verbindung wird abgelehnt. Über nc zeigt sich das erst beim Zugriff,
        // über bash schon beim Start.
        row(gatewayIp, 'deploy/cache', 7999, E.refused),
        row(gatewayIp, 'deploy/runner', 7999, E.refusedEarly),
      ]),
    )
  ).body;
  check('Profil mit Adressen außerhalb wird gespeichert', ext.forwards?.[0].host === partner && ext.properties === `partner.url=http://localhost:${E.socat}`, JSON.stringify(ext).slice(0, 160));
  await api('POST', `/profiles/${ext.id}/start`);
  const extFwd = async (port) => (await forwardsOf(ext.id)).find((f) => f.forward_id === ext.forwards.find((x) => x.local_port === port).id);
  const extStates = async (ports) => Promise.all(ports.map(extFwd));
  const extUp = await until(async () => {
    const s = await extStates([E.socat, E.bash, E.nc, E.svc, E.refused]);
    return s.every((f) => f?.state === 'active') ? s : null;
  }, 45000);
  check('Forwards über socat, bash und nc werden aktiv', !!extUp, (await extStates([E.socat, E.bash, E.nc, E.svc, E.refused])).map((f) => `${f?.state}: ${f?.detail ?? ''}`).join(' | '));
  check('Der Forward nennt den Pod, über den er läuft', !!extUp && /^toolbox-/.test(extUp[0].pod) && /^runner-/.test(extUp[1].pod) && /^cache-/.test(extUp[2].pod) && /^toolbox-/.test(extUp[3].pod));
  check('Über socat im Pod antwortet die Adresse', (await httpGet(E.socat)) === 'payment-api in payments-test');
  check('Über nc im Pod ebenso', (await httpGet(E.nc)) === 'payment-api in payments-test');
  const blob = crypto.randomBytes(1 << 20);
  const viaBash = await echo(E.bash, blob);
  check('1 MB Binärdaten kommen über bash unverändert zurück', viaBash.equals(blob), `${viaBash.length} Bytes`);
  const viaSocat = await echo(E.svc, blob);
  check('Ebenso über socat', viaSocat.equals(blob), `${viaSocat.length} Bytes`);
  const parallel = await Promise.all([...Array.from({ length: 6 }, () => httpGet(E.socat)), ...Array.from({ length: 6 }, () => httpGet(E.nc))]);
  const { exposed } = await exposedPorts([E.socat, E.bash, E.nc]);
  check('Auch diese Ports sind nur auf diesem Rechner erreichbar', exposed.length === 0, exposed.join(', '));
  check('Mehrere Verbindungen gleichzeitig', parallel.every((b) => b === 'payment-api in payments-test'), parallel.filter((b) => b !== 'payment-api in payments-test').length + ' fehlgeschlagen');
  const noShell = await until(async () => {
    const f = await extFwd(E.noShell);
    return f?.state === 'failed' ? f : null;
  }, 20000);
  check('Pod ohne Shell: klare Meldung, kein endloses Wiederholen', /keine Shell/.test(noShell?.detail ?? ''), noShell?.detail);
  const dead = await until(async () => {
    const f = await extFwd(E.dead);
    return f?.state === 'reconnecting' && /nicht erreichbar/.test(f.detail ?? '') ? f : null;
  }, 30000);
  check('Nicht erreichbare Adresse wird mit Grund gemeldet', !!dead && !(await portOpen(E.dead)), dead?.detail);
  await httpGet(E.refused);
  const turnedDown = await until(async () => {
    const f = await extFwd(E.refused);
    return /kam nicht zustande/.test(f?.detail ?? '') ? f : null;
  }, 10000);
  check('Scheitert eine Verbindung im Pod, steht das am Forward', turnedDown?.state === 'active', turnedDown?.detail);
  const refusedEarly = await extFwd(E.refusedEarly);
  check('Abgelehnte Verbindung: der Grund steht schon beim Start da', refusedEarly?.state === 'reconnecting' && /nicht erreichbar: Verbindung abgelehnt/.test(refusedEarly.detail ?? ''), refusedEarly?.detail);
  const extCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check(
    'Befehlsprotokoll zeigt socat im Pod und den Forward darauf',
    extCmds.some((c) => /exec -i --namespace=payments-ext pod\/toolbox-\S+ -- sh -c .*TCP-LISTEN:\d+,bind=127\.0\.0\.1/.test(c)) &&
      extCmds.some((c) => new RegExp(`port-forward --namespace=payments-ext pod/toolbox-\\S+ ${E.socat}:\\d+`).test(c)),
  );
  const extStatus = cli(configDir, ['status']);
  check('ocdeck status nennt Adresse und Pod', extStatus.stdout.includes(`${partner}:8080 über deploy/toolbox -> localhost:${E.socat}  aktiv`), extStatus.stdout.split('Extern')[1]);
  const listeners = (pod) => {
    try {
      // Je offener Verbindung läuft ein Kind mit denselben Argumenten; gezählt wird deshalb je Port.
      const ports = oc('exec', '-n', EXT, pod, '--', 'ps', '-o', 'args').split('\n').map((l) => l.trim().match(/^socat TCP-LISTEN:(\d+),bind=127\.0\.0\.1/)?.[1]);
      return new Set(ports.filter(Boolean)).size;
    } catch {
      return -1;
    }
  };
  const oldToolbox = extUp?.[0].pod;
  oc('delete', 'pod', oldToolbox, '-n', EXT, '--wait=false');
  const movedExt = await until(async () => {
    const f = await extFwd(E.socat);
    return f?.state === 'active' && f.pod !== oldToolbox && (await httpGet(E.socat)) === 'payment-api in payments-test' ? f : null;
  }, 60000, 500);
  check('Wird der Pod ersetzt, läuft der Forward über den neuen', !!movedExt && movedExt.restarts >= 1, movedExt?.pod);
  await until(async () => (await extFwd(E.svc))?.state === 'active', 30000);
  const newToolbox = movedExt?.pod;
  check('Im Pod lauscht socat je Forward', listeners(newToolbox) === 2, String(listeners(newToolbox)));
  await api('POST', `/profiles/${ext.id}/stop`);
  const leftovers = () => `${listeners(newToolbox)} im Pod, ${ocProcesses(/(exec -i|port-forward) --namespace=payments-ext/)} lokal`;
  const clean = await until(() => leftovers() === '0 im Pod, 0 lokal', 8000, 300);
  check('Nach dem Stoppen bleibt weder im Pod noch lokal etwas zurück', !!clean, leftovers());
  check('Die lokalen Ports sind wieder frei', !(await portOpen(E.socat)) && !(await portOpen(E.bash)) && !(await portOpen(E.nc)));
  await api('DELETE', `/profiles/${ext.id}`);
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

/** Log-Level zur Laufzeit über den Actuator, dazu das Freigeben von /loggers, wo der Dienst es nicht tut. */
async function logLevels() {
  oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
  const levelList = await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }));
  const loggerNames = (levelList.body?.loggers || []).map((l) => l.name);
  check('Log-Level: Logger und Gruppen aus dem Actuator', levelList.status === 200 && levelList.body.pods === 1 && loggerNames[0] === 'ROOT' && levelList.body.loggers.some((l) => l.group && l.name === 'sql'), JSON.stringify(levelList.body).slice(0, 200));
  const setLevel = (logger, level) => api('POST', '/loggers', { ...ORDERS_API, logger, level });
  check('Ungültiger Logger und Level werden abgewiesen', (await setLevel('a/../b', 'DEBUG')).status === 400 && (await setLevel('ROOT', 'LAUT')).status === 400);
  const ordersPod = podsOf('orders-api', ORDERS)[0];
  const debugLines = () => oc('logs', ordersPod, '-n', ORDERS, '--since=8s').includes('INSERT INTO orders');
  check('Vorher keine DEBUG-Zeilen', !debugLines());
  const setRes = await setLevel('com.example.orders.OrderRepository', 'DEBUG');
  check('Log-Level setzen', setRes.status === 200 && setRes.body.pods === 1 && setRes.body.failed.length === 0, JSON.stringify(setRes.body));
  check('Danach schreibt der Dienst DEBUG-Zeilen', !!(await until(debugLines, 10000, 1000)));
  const afterSet = (await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }))).body.loggers;
  check('Der gesetzte Level steht in der Liste', afterSet.find((l) => l.name === 'com.example.orders.OrderRepository')?.configured === 'DEBUG');
  await setLevel('com.example.orders.OrderRepository', null);
  const afterReset = (await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }))).body.loggers;
  check('Zurücksetzen nimmt den Level wieder heraus', afterReset.find((l) => l.name === 'com.example.orders.OrderRepository')?.configured === null);

  // Gibt ein Dienst /loggers nicht frei, holt ocdeck das nach: über die Umgebungsvariable, mit Neustart.
  const shipping = { ...ORDERS_API, target: 'deployment/shipping-api' };
  const shippingScope = ordersScope({ target: 'deployment/shipping-api' });
  const exposureVar = () =>
    JSON.parse(oc('get', 'deploy/shipping-api', '-n', ORDERS, '-o', 'jsonpath={.spec.template.spec.containers[0].env}') || '[]').find(
      (e) => e.name === 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE',
    )?.value;
  const exposureMark = () => JSON.parse(oc('get', 'deploy/shipping-api', '-n', ORDERS, '-o', 'jsonpath={.metadata.annotations}') || '{}')['ocdeck/exposure-before'];
  const loggersReady = () => until(async () => (await get('/loggers' + shippingScope)).body?.state === 'ready', 240000, 2000);
  const hiddenList = await get('/loggers' + shippingScope);
  check('Ohne Freigabe von /loggers: Zustand „hidden“', hiddenList.status === 200 && hiddenList.body.state === 'hidden' && hiddenList.body.exposed === false, JSON.stringify(hiddenList.body));
  check('Vorher sagt ocdeck, dass ein Ingress auf den Port des Actuators führt', JSON.stringify(hiddenList.body.outside) === '["Ingress shipping-api"]', JSON.stringify(hiddenList.body.outside));
  const exposeRes = await api('POST', '/loggers/expose', shipping);
  check(
    'Freigeben behält die vorhandenen Endpunkte und ergänzt loggers',
    exposeRes.status === 200 && exposureVar() === 'health,info,prometheus,loggers' && exposureMark() === '',
    JSON.stringify(exposeRes.body) + ' ' + exposureVar(),
  );
  const exposedWorkload = (await get('/workloads' + ordersScope())).body.workloads.find((w) => w.name === 'shipping-api');
  check('Der Workload meldet die Freigabe', exposedWorkload?.loggers_exposed === true);
  check('Nach dem Neustart gibt es die Logger', !!(await loggersReady()));
  const shippingPod = podsOf('shipping-api', ORDERS).find((p) => oc('get', 'pod', p, '-n', ORDERS, '-o', 'jsonpath={.spec.containers[0].env}').includes('loggers'));
  const shippingDebug = () => oc('logs', shippingPod, '-n', ORDERS, '--since=8s').includes('INSERT INTO orders');
  const shippingSet = await api('POST', '/loggers', { ...shipping, logger: 'com.example.orders.OrderRepository', level: 'DEBUG' });
  check('Im freigegebenen Dienst wirkt der Level', shippingSet.status === 200 && shippingSet.body.failed.length === 0 && !!(await until(shippingDebug, 10000, 1000)), JSON.stringify(shippingSet.body));
  const concealRes = await api('POST', '/loggers/conceal', shipping);
  check('Freigabe beenden entfernt Variable und Annotation', concealRes.status === 200 && exposureVar() === undefined && exposureMark() === undefined);
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');
  check('Danach ist /loggers wieder zu', (await get('/loggers' + shippingScope)).body.state === 'hidden');
  // Stand die Variable schon am Container, kommt ihr Wert zurück.
  oc('set', 'env', 'deploy/shipping-api', '-n', ORDERS, 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE=health,info');
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');
  await api('POST', '/loggers/expose', shipping);
  check('Ein vorhandener Wert wird ergänzt und gemerkt', exposureVar() === 'health,info,loggers' && exposureMark() === 'health,info', exposureVar());
  await loggersReady();
  await api('POST', '/loggers/conceal', shipping);
  check('… und beim Beenden zurückgeschrieben', exposureVar() === 'health,info' && exposureMark() === undefined, exposureVar());
  oc('set', 'env', 'deploy/shipping-api', '-n', ORDERS, 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE-');
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');

  const noSpring = await get('/loggers' + scope({ target: 'deployment/ledger-service' }));
  check('Ohne Actuator eine klare Meldung', noSpring.status === 502 && /Kein Spring Boot Actuator gefunden/.test(noSpring.body.error.message), noSpring.body?.error?.message);
  check('Die Forwards dafür sind wieder zu', !!(await until(() => ocProcesses(/port-forward --namespace=orders-dev/) === 0, 5000)));
}

/**
 * Debuggen im Pod. Die IDE wartet auf localhost (IntelliJ: „Listen to remote JVM“); ocdeck verbindet sie
 * mit dem Agenten. Die JVM wartet beim Start auf den Debugger, damit auch Breakpoints im Startcode halten.
 */
async function debugging({ configDir }) {
  const originalLiveness = ordersDeploy().spec.template.spec.containers[0].livenessProbe;
  const debugStart = await api('POST', '/debug/start', ORDERS_API);
  const debugPort = debugStart.body?.port;
  const patched = ordersDeploy();
  const debugBefore = JSON.parse(patched.metadata.annotations?.['ocdeck/debug-before'] || '{}');
  check(
    'Debuggen schaltet den Agenten mit suspend=y ein',
    debugStart.status === 200 && debugPort >= 5005 && debugStart.body.ide === 'waiting' && agentEnv().includes('suspend=y,address=127.0.0.1:5005'),
    JSON.stringify(debugStart.body),
  );
  check(
    '… nimmt die Liveness-Probe heraus und merkt sie sich',
    !!originalLiveness && !patched.spec.template.spec.containers[0].livenessProbe && JSON.stringify(debugBefore.livenessProbe) === JSON.stringify(originalLiveness),
    JSON.stringify(debugBefore),
  );
  const debugFwd = async () => (await get('/forwards')).body.forwards.find((f) => f.profile_id === 'debug');
  const ideState = async () => (await get('/debug')).body.sessions[0]?.ide;
  check('Der Forward steht, obwohl der Pod noch nicht bereit ist', !!(await until(async () => (await debugFwd())?.state === 'active', 240000, 2000)), JSON.stringify(await debugFwd()));
  const waitingPod = (await debugFwd())?.pod;
  const podLog = () => oc('logs', waitingPod, '-n', ORDERS);
  const podReady = () => oc('get', 'pod', waitingPod, '-n', ORDERS, '-o', 'jsonpath={.status.conditions[?(@.type=="Ready")].status}').trim() === 'True';
  await until(() => podLog().includes('Listening for transport dt_socket'), 30000, 1000);
  check('Ohne Debugger wartet die JVM vor dem Start der App', podLog().includes('Listening for transport dt_socket') && !podLog().includes('läuft auf Port') && !podReady(), podLog().slice(-300));
  // Ein Programm auf dem Port, das selbst auf einen Debugger wartet: ocdeck verbindet es nicht.
  const silent = silentListener(debugPort);
  await silent.ready;
  check('Ein Programm ohne JDWP-Gruß gilt nicht als IDE', !!(await until(async () => (await ideState()) === 'foreign', 20000, 500)));
  await silent.close();
  const ide = fakeIde(debugPort);
  await ide.ready;
  try {
    check(
      'ocdeck verbindet die wartende IDE mit der JVM im Pod',
      !!(await until(async () => ide.answered >= 1 && (await ideState()) === 'connected', 40000, 500)),
      `answered=${ide.answered} ide=${await ideState()}`,
    );
    check('Mit dem Debugger startet die App', !!(await until(() => podLog().includes('läuft auf Port') && podReady(), 60000, 1000)), podLog().slice(-300));
    const ports = JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).debug_ports || {};
    check('Der Port der IDE bleibt dem Dienst', ports[`${CONTEXT}|${ORDERS}|deployment/orders-api`] === debugPort, JSON.stringify(ports));
    // Beendet die IDE ihre Sitzung und wartet wieder, verbindet ocdeck sie von selbst neu.
    let answered = ide.answered;
    ide.drop();
    check(
      'Trennt sich die IDE, verbindet ocdeck sie wieder',
      !!(await until(async () => ide.answered > answered && ide.open === 1 && (await ideState()) === 'connected', 20000, 300)),
      `answered=${ide.answered}`,
    );
    const debugPod = (await debugFwd())?.pod;
    const podEnv = debugPod ? oc('get', 'pod', debugPod, '-n', ORDERS, '-o', 'jsonpath={.spec.containers[0].env}') : '';
    check('Der Forward hängt an einem Pod mit Agent', podEnv.includes('-agentlib:jdwp'), debugPod);
    // Von einem anderen Pod aus: Die App antwortet über die Pod-Adresse, der Agent nicht.
    const podIp = oc('get', 'pod', debugPod, '-n', ORDERS, '-o', 'jsonpath={.status.podIP}').trim();
    const reach = (port) =>
      spawnSync(OC, ['exec', '-n', 'payments-ext', 'deploy/runner', '--', 'bash', '-c', `timeout 3 bash -c 'exec 3<>/dev/tcp/${podIp}/${port}'`], {
        env: ENV,
      }).status === 0;
    check('Der Agent lauscht im Pod nur auf 127.0.0.1', reach(8080) && !reach(5005), podIp);
    const ordersListed = (await get('/workloads' + ordersScope())).body.workloads.find((w) => w.name === 'orders-api');
    check('Der Workload meldet den Debugger', ordersListed?.debug === true && (await get('/debug')).body.sessions.length === 1);
    const remembered = JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).running || [];
    check('Der Debug-Forward wird nicht für den nächsten Start gemerkt', !remembered.some(([p]) => p === 'debug'), JSON.stringify(remembered));
    // Startet der Pod neu, verbindet ocdeck die IDE mit dem neuen Pod, ohne dass jemand etwas tut.
    answered = ide.answered;
    oc('delete', 'pod', debugPod, '-n', ORDERS, '--wait=false');
    check(
      'Nach einem Neustart des Pods verbindet ocdeck die IDE von selbst wieder',
      !!(await until(async () => ide.answered > answered && (await ideState()) === 'connected' && (await debugFwd())?.pod !== debugPod, 240000, 1000)),
      `answered=${ide.answered} pod=${(await debugFwd())?.pod}`,
    );
    // Im Schreibschutz lässt sich die Sitzung trennen, aber der Agent nicht herausnehmen.
    const [lockedStop, lockedDisconnect] = await whileProtected(async () => [await api('POST', '/debug/stop', ORDERS_API), await api('POST', '/debug/disconnect', ORDERS_API)]);
    check(
      'Im Schreibschutz: Trennen geht, Beenden nicht',
      lockedStop.status === 403 && lockedDisconnect.status === 200 && !!(await until(() => ide.open === 0, 5000, 100)) && agentEnv().includes('jdwp'),
    );
    check('Getrennt gibt es keine Sitzung mehr', (await get('/debug')).body.sessions.length === 0);
    answered = ide.answered;
    const reconnected = await api('POST', '/debug/connect', ORDERS_API);
    check(
      'Verbinden bringt die IDE wieder an den Agenten, auf demselben Port',
      reconnected.status === 200 && reconnected.body.port === debugPort && !!(await until(async () => ide.answered > answered && (await ideState()) === 'connected', 60000, 1000)),
      `answered=${ide.answered}`,
    );
    const debugStop = await api('POST', '/debug/stop', ORDERS_API);
    check('Beenden nimmt den Agenten wieder heraus und trennt die IDE', debugStop.status === 200 && !agentEnv().includes('jdwp') && !!(await until(() => ide.open === 0, 5000, 100)));
    check('Danach gibt es keine Debug-Sitzung mehr', (await get('/debug')).body.sessions.length === 0);
    const restored = ordersDeploy();
    check(
      'Beenden stellt die Liveness-Probe wieder her und nimmt die Annotation weg',
      JSON.stringify(restored.spec.template.spec.containers[0].livenessProbe) === JSON.stringify(originalLiveness) &&
        !restored.metadata.annotations?.['ocdeck/debug-before'] &&
        restored.spec.replicas === 1,
      JSON.stringify(restored.spec.template.spec.containers[0].livenessProbe),
    );
  } finally {
    await ide.close();
  }
  oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
}

/** Kommt JAVA_TOOL_OPTIONS über envFrom, würde ein eigener Wert ihn verdecken: ocdeck lässt es. */
async function debugLeavesEnvFrom() {
  oc('create', 'configmap', 'jvm-opts', '-n', ORDERS, '--from-literal=JAVA_TOOL_OPTIONS=-Xmx200m');
  const envFromPatch = (op) =>
    oc('patch', 'deploy/orders-api', '-n', ORDERS, '--type=json', '-p',
      JSON.stringify([op === 'add' ? { op, path: '/spec/template/spec/containers/0/envFrom', value: [{ configMapRef: { name: 'jvm-opts' } }] } : { op, path: '/spec/template/spec/containers/0/envFrom' }]));
  try {
    envFromPatch('add');
    oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
    const refused = await api('POST', '/debug/start', ORDERS_API);
    check('Debuggen verdeckt kein JAVA_TOOL_OPTIONS aus envFrom', refused.status === 400 && /envFrom/.test(refused.body.error.message) && !agentEnv().includes('jdwp'), refused.body?.error?.message);
  } finally {
    envFromPatch('remove');
    oc('delete', 'configmap', 'jvm-opts', '-n', ORDERS);
    oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
  }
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
