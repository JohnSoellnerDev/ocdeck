// Prüft „Lokal starten“ gegen den Übungs-Cluster: Konfiguration aus dem Deployment, Env-Datei,
// Run-Konfigurationen für IntelliJ, der Schritt vor dem Start (`ocdeck local`), die App auf dem
// Rechner mit genau diesen Werten und das Umleiten der Anfragen aus dem Cluster, samt Zurückholen.
//
// Aufruf:  node tests/local.cjs   (nach dev/cluster-up.sh und einem Build; braucht java)

const { spawn, spawnSync, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const OC = path.join(ROOT, '.dev/bin/oc');
const KUBECONFIG = path.join(ROOT, '.dev/kubeconfig');
const BIN = process.env.OCDECK_BIN || path.join(ROOT, 'target/debug/ocdeck');
const PORT = 4798;
const TOKEN = 'localtoken' + Date.now();
const CONTEXT = 'kind-ocdeck-dev';
const NS = 'orders-dev';
// Die App lokal auf anderen Ports als im Pod (8080/8081 sind auf manchem Rechner belegt).
const APP_PORT = 18380;
const MGMT_PORT = 18381;
/** Frist ohne lokale App, nach der ocdeck zurückholt (im Betrieb 10 Minuten). */
const GONE_SECS = 20;

const results = [];
function check(name, ok, extra = '') {
  results.push({ name, ok: !!ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${extra && !ok ? '  (' + String(extra).slice(0, 300) + ')' : ''}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, timeoutMs, stepMs = 300) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(stepMs);
  }
}

const base = `http://127.0.0.1:${PORT}/api`;
async function api(method, route, body) {
  const res = await fetch(base + route, {
    method,
    headers: { 'x-ocdeck-token': TOKEN, ...(body ? { 'content-type': 'application/json' } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}
const get = (route) => api('GET', route);

function httpText(port, route) {
  return new Promise((resolve) => {
    const req = http.get({ host: '127.0.0.1', port, path: route, timeout: 8000 }, (res) => {
      let body = '';
      res.on('data', (d) => (body += d));
      res.on('end', () => resolve({ status: res.statusCode, body: body.trim() }));
    });
    req.on('error', () => resolve({ status: 0, body: '' }));
    req.on('timeout', () => req.destroy());
  });
}
const portOpen = (port) =>
  new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port, timeout: 1500 });
    s.on('connect', () => (s.destroy(), resolve(true)));
    s.on('timeout', () => (s.destroy(), resolve(false)));
    s.on('error', () => resolve(false));
  });

const oc = (...args) => execFileSync(OC, args, { env: { ...process.env, KUBECONFIG }, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
const count = (pattern) => Number((spawnSync('pgrep', ['-fc', pattern], { encoding: 'utf8' }).stdout || '0').trim());
const deploy = (name) => JSON.parse(oc('get', `deploy/${name}`, '-n', NS, '-o', 'json'));
const mark = (name) => deploy(name).metadata.annotations?.['ocdeck/local-before'];
const pods = (app) => JSON.parse(oc('get', 'pods', '-n', NS, '-l', `app=${app}`, '-o', 'json')).items.filter((p) => !p.metadata.deletionTimestamp);
const ready = (p) => p.status.conditions?.some((c) => c.type === 'Ready' && c.status === 'True');
const hasConfigMap = (name) => {
  try {
    oc('get', 'configmap', name, '-n', NS);
    return true;
  } catch {
    return false;
  }
};
/** Eine Anfrage aus dem Cluster heraus, von einem anderen Pod an den Service. */
const inCluster = (route) => {
  try {
    return oc('exec', '-n', NS, 'deploy/shipping-api', '--', 'wget', '-qO-', '-T', '5', `http://checkout-api:8080${route}`).trim();
  } catch {
    return null;
  }
};
/** So liest IntelliJ eine Env-Datei: Wert in doppelten Anführungszeichen, das letzte schließt ihn ab. */
function parseEnv(text) {
  const out = {};
  for (const line of text.split('\n')) {
    if (line.trimStart().startsWith('#') || !line.includes('=')) continue;
    const i = line.indexOf('=');
    let value = line.slice(i + 1).trim();
    if (value.startsWith('"') && value.endsWith('"') && value.length >= 2) value = value.slice(1, -1);
    out[line.slice(0, i).trim()] = value;
  }
  return out;
}
const unxml = (s) => s.replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&apos;/g, "'").replace(/&amp;/g, '&');
/** Spec ohne die Felder, die der Cluster bei jeder Änderung selbst setzt. */
const spec = (name) => JSON.stringify(deploy(name).spec.template.spec);

function startServer(configDir) {
  const child = spawn(BIN, ['--no-open', '--port', String(PORT), '--oc', OC, '--config-dir', configDir], {
    env: { ...process.env, KUBECONFIG, OCDECK_TOKEN: TOKEN, OCDECK_LOCAL_GONE_SECS: String(GONE_SECS), OCDECK_NOTIFY_CMD: '/bin/true' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.log = '';
  child.stdout.on('data', (d) => (child.log += d));
  child.stderr.on('data', (d) => (child.log += d));
  return child;
}
async function stopServer(child) {
  if (!child || child.exitCode !== null) return;
  child.kill('SIGTERM');
  await until(() => child.exitCode !== null, 20000, 100);
  if (child.exitCode === null) child.kill('SIGKILL');
}

(async () => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'ocdeck-local-'));
  const configDir = path.join(work, 'config');
  let server = startServer(configDir);
  let app = null;
  const ref = { context: CONTEXT, namespace: NS, kind: 'deploy', name: 'checkout-api' };
  const ports = { 8080: APP_PORT, 8081: MGMT_PORT };
  const mainJava = path.join(work, 'Main.java');
  let envFile = '';
  function startApp() {
    const values = parseEnv(fs.readFileSync(envFile, 'utf8'));
    // Wie IntelliJ: die eigene Umgebung plus die Werte der Env-Datei. Der Name zeigt, wer antwortet.
    const child = spawn('java', [mainJava], { env: { ...process.env, ...values, APP_NAME: 'checkout-lokal' }, stdio: ['ignore', 'pipe', 'pipe'] });
    child.log = '';
    child.stdout.on('data', (d) => (child.log += d));
    child.stderr.on('data', (d) => (child.log += d));
    return child;
  }
  async function stopApp() {
    if (!app || app.exitCode !== null) return;
    app.kill('SIGKILL');
    await until(() => app.exitCode !== null, 5000, 50);
  }

  try {
    // Die beiden Übungsdienste laufen nur während der Tests (siehe dev/orders.yaml).
    oc('scale', '-n', NS, '--replicas=1', 'deploy/checkout-api', 'deploy/kitchen-worker');
    for (const d of ['checkout-api', 'kitchen-worker', 'shipping-api', 'orders-api']) oc('rollout', 'status', `deploy/${d}`, '-n', NS, '--timeout=300s');
    await until(() => get('/session').then((r) => r.status === 200, () => false), 8000, 100);
    const original = spec('checkout-api');
    const user = (await get(`/whoami?context=${CONTEXT}`)).body.user;

    // --- Vorschau: was ocdeck übernimmt ---
    const pv = await api('POST', '/local/preview', { ...ref, ports });
    const v = (name) => pv.body?.vars.find((x) => x.name === name);
    check('Vorschau mit Kennung aus dem Namen des Dienstes', pv.status === 200 && pv.body.id === 'checkout-api', JSON.stringify(pv.body).slice(0, 300));
    check(
      'Werte aus ConfigMap, envFrom und dem Pod',
      v('PRICE_LABEL')?.value === 'Preis in EUR' && v('CURRENCY')?.value === 'EUR' && v('POD_NAMESPACE')?.value === 'orders-dev' && v('TEAM')?.value === 'kasse',
      JSON.stringify([v('PRICE_LABEL'), v('TEAM')]),
    );
    check('Werte aus Secrets stehen verdeckt in der Vorschau', v('DB_PASSWORD')?.secret === true && v('DB_PASSWORD').value === '••••••');
    const shipping = pv.body.links.find((l) => l.service === 'shipping-api');
    const orders = pv.body.links.find((l) => l.service === 'orders-api');
    check(
      'Adressen anderer Dienste zeigen auf lokale Forwards',
      shipping?.port === 80 && v('SHIPPING_URL')?.value === `http://localhost:${shipping.local_port}/` && orders?.port === 8080 && v('ORDERS_URL')?.value === `http://localhost:${orders.local_port}/`,
      JSON.stringify(pv.body.links),
    );
    check('-D-Optionen aus JAVA_TOOL_OPTIONS und dem Befehl', v('JAVA_TOOL_OPTIONS')?.value === '-Dcheckout.tool=an -Dcheckout.mode=cluster', v('JAVA_TOOL_OPTIONS')?.value);
    check('Argumente des Pods als Spring-Properties', JSON.parse(v('SPRING_APPLICATION_JSON')?.value || '{}')['spring.profiles.active'] === 'dev');
    check('Die Ports der App liegen lokal woanders', v('SERVER_PORT')?.value === String(APP_PORT) && v('MANAGEMENT_SERVER_PORT')?.value === String(MGMT_PORT));
    check(
      'Pfade zeigen auf die Kopien der Dateien aus dem Pod',
      v('CONFIG_FILE')?.value.endsWith('/local/checkout-api/files/config/application.properties') && v('KEYSTORE')?.value.endsWith('/local/checkout-api/files/etc/checkout/keys/store.p12'),
      v('CONFIG_FILE')?.value,
    );
    check(
      'Ein Pfad auf eine Datei, die ocdeck nicht hat, fällt weg, mit Grund',
      !v('SERVER_SSL_TRUST_STORE') &&
        pv.body.skipped.some((s) => s.name === 'SERVER_SSL_TRUST_STORE' && s.reason === 'Datei /etc/checkout/keys/truststore.p12 fehlt auf dem Rechner'),
      JSON.stringify(pv.body.skipped),
    );
    check(
      '… in einer Spring-Konfiguration ist die Zeile auskommentiert, der Hinweis hängt an der Datei',
      pv.body.notes.some((n) => n.about === '/config/application.properties' && n.text.includes('/etc/checkout/keys/truststore.p12')),
      JSON.stringify(pv.body.notes),
    );
    check(
      'Angepasste Werte zeigen den Wert im Pod',
      v('SHIPPING_URL')?.pod_value === 'http://shipping-api/' &&
        v('ORDERS_URL')?.pod_value === 'http://orders-api.orders-dev.svc.cluster.local:8080/' &&
        v('JAVA_TOOL_OPTIONS')?.pod_value === '-Dcheckout.tool=an -XX:+UseG1GC' &&
        v('MANAGEMENT_SERVER_PORT')?.pod_value === '8081' &&
        v('SERVER_PORT')?.changed && v('SERVER_PORT').pod_value === undefined &&
        v('CURRENCY')?.pod_value === undefined,
      JSON.stringify([v('SHIPPING_URL'), v('ORDERS_URL'), v('JAVA_TOOL_OPTIONS'), v('SERVER_PORT'), v('MANAGEMENT_SERVER_PORT')]),
    );
    check('Die Vorschau nennt den Ordner der Kopien', pv.body.files_dir.endsWith('/local/checkout-api/files') && v('KEYSTORE')?.value.startsWith(pv.body.files_dir));
    check(
      '… auch kurz zum Anzeigen, mit ~ für den Benutzerordner',
      pv.body.files_dir_short.endsWith('/local/checkout-api/files') &&
        (pv.body.files_dir_short === pv.body.files_dir || (pv.body.files_dir_short.startsWith('~/') && pv.body.files_dir.startsWith(os.homedir()))),
      pv.body.files_dir_short,
    );
    check('Relative Pfade bleiben, wie sie sind', v('SSL_RELATIVE')?.value === 'file:ssl/zertifikat.p12' && !v('SSL_RELATIVE').changed);
    check('classpath: ist kein Pfad und bleibt, wie es ist', v('SSL_CLASSPATH')?.value === 'classpath:/etc/checkout/keys/store.p12' && !v('SSL_CLASSPATH').changed, JSON.stringify(v('SSL_CLASSPATH')));
    check(
      'Ports der App mit Namen',
      JSON.stringify(pv.body.ports.map((p) => [p.port, p.name, p.local])) === JSON.stringify([[8080, 'http', APP_PORT], [8081, 'management', MGMT_PORT]]),
      JSON.stringify(pv.body.ports),
    );
    check(
      'Dateien aus ConfigMap- und Secret-Volumes',
      JSON.stringify(pv.body.files.map((f) => f.pod_path).sort()) === JSON.stringify(['/app/Main.java', '/config/application.properties', '/etc/checkout/keys/store.p12']),
      JSON.stringify(pv.body.files),
    );

    // --- Ein Maven-Projekt wie in IntelliJ ---
    const project = path.join(work, 'checkout');
    fs.mkdirSync(path.join(project, 'src/main/java/com/example/checkout'), { recursive: true });
    fs.writeFileSync(path.join(project, 'pom.xml'), '<project><parent><artifactId>shop</artifactId></parent><artifactId>checkout-api</artifactId></project>');
    fs.writeFileSync(
      path.join(project, 'src/main/java/com/example/checkout/CheckoutApplication.java'),
      'package com.example.checkout;\n\n@SpringBootApplication\npublic class CheckoutApplication {\n  public static void main(String[] args) {}\n}\n',
    );
    execFileSync('git', ['init', '-q', project]);
    const found = await get('/local/project?' + new URLSearchParams({ path: project, name: 'checkout-api' }));
    check('Hauptklasse und Maven-Modul gefunden', found.body?.main_class === 'com.example.checkout.CheckoutApplication' && found.body.module === 'checkout-api', JSON.stringify(found.body));
    check('Ein relativer Projektpfad wird abgewiesen', (await get('/local/project?path=projekt&name=x')).status === 400);

    // --- Einrichten: Run-Konfigurationen und Env-Datei ---
    const setup = await api('POST', '/local/setup', { ...ref, project, intercept: false, ports });
    check('Einrichten schreibt zwei Run-Konfigurationen', setup.status === 200 && setup.body.written.length === 2, JSON.stringify(setup.body));
    envFile = setup.body.env_file;
    const appXml = fs.readFileSync(path.join(project, '.run/ocdeck-checkout-api.run.xml'), 'utf8');
    const prepXml = fs.readFileSync(path.join(project, '.run/ocdeck-checkout-api-vorbereiten.run.xml'), 'utf8');
    check(
      'Die Application-Konfiguration liest die Env-Datei und baut vorher',
      appXml.includes(`<option value="${envFile}" />`) &&
        appXml.includes('name="MAIN_CLASS_NAME" value="com.example.checkout.CheckoutApplication"') &&
        appXml.includes('<module name="checkout-api" />') &&
        appXml.indexOf('name="Make"') < appXml.indexOf('RunConfigurationTask'),
    );
    const script = unxml(/name="SCRIPT_TEXT" value="([^"]*)"/.exec(prepXml)?.[1] ?? '');
    check('Vor dem Start ruft sie ocdeck local auf', script.endsWith(" local 'checkout-api'") && script.includes(`--config-dir '${configDir}'`) && script.includes(`--oc '${OC}'`), script);
    const gitStatus = execFileSync('git', ['-C', project, 'status', '--porcelain', '--untracked-files=all'], { encoding: 'utf8' });
    check('Git sieht die Run-Konfigurationen nicht', !gitStatus.includes('.run/') && gitStatus.includes('pom.xml'), gitStatus);
    const envValues = parseEnv(fs.readFileSync(envFile, 'utf8'));
    check(
      'Die Env-Datei ist nur für dich lesbar und hat das echte Secret',
      (fs.statSync(envFile).mode & 0o777) === 0o600 && envValues.DB_PASSWORD === 's3cr#t "quoted"',
      `${(fs.statSync(envFile).mode & 0o777).toString(8)} ${envValues.DB_PASSWORD}`,
    );
    const filesDir = path.join(configDir, 'local/checkout-api/files');
    const props = fs.readFileSync(path.join(filesDir, 'config/application.properties'), 'utf8');
    check(
      'Eine Zeile mit einer Datei, die ocdeck nicht hat, ist auskommentiert',
      props.includes('# ocdeck: Datei fehlt auf dem Rechner: payments.trust=/etc/checkout/keys/truststore.p12'),
      props,
    );
    check(
      'In den Dateien aus dem Pod sind Adressen und Pfade umgeschrieben',
      props.includes(`shipping.url=http://localhost:${shipping.local_port}/`) && props.includes(`payments.store=${filesDir}/etc/checkout/keys/store.p12`),
      props,
    );

    // --- Der Schritt vor dem Start, wie IntelliJ ihn ausführt ---
    const prepare = () => spawnSync('/bin/sh', ['-c', script], { env: { ...process.env, KUBECONFIG }, encoding: 'utf8', timeout: 120000 });
    const pre = prepare();
    check(
      'Vor dem Start: Exit-Code 0, Forwards stehen',
      pre.status === 0 && /shipping-api:80 -> localhost:\d+\s+aktiv/.test(pre.stdout) && /orders-api:8080 -> localhost:\d+\s+aktiv/.test(pre.stdout),
      pre.stdout + pre.stderr,
    );
    check('Über den Forward antwortet shipping-api', (await httpText(shipping.local_port, '/')).body === 'shipping-api');
    check('Die Forwards werden nicht für den nächsten Start gemerkt', !JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).running.some(([p]) => p === 'local'));

    // --- Die App auf dem Rechner, mit den Werten aus der Env-Datei ---
    fs.writeFileSync(mainJava, oc('get', 'configmap', 'orders-api-code', '-n', NS, '-o', 'jsonpath={.data.Main\\.java}'));
    app = startApp();
    check('Die App startet lokal auf dem Port aus der Env-Datei', !!(await until(() => portOpen(APP_PORT), 90000, 500)), app.log.slice(-300));
    const local = async (route) => (await httpText(APP_PORT, route)).body;
    check(
      'Sie hat die Werte aus ConfigMap, Secret und Pod',
      (await local('/env/PRICE_LABEL')) === 'Preis in EUR' && (await local('/env/DB_PASSWORD')) === 's3cr#t "quoted"' && (await local('/env/POD_NAMESPACE')) === 'orders-dev',
    );
    check('Die auskommentierte Zeile gilt nicht', (await local('/setting/payments.trust')) === 'null');
    check('Sie hat die -D-Optionen', (await local('/prop/checkout.tool')) === 'an' && (await local('/prop/checkout.mode')) === 'cluster');
    check(
      'Sie liest die Dateien aus dem Pod',
      (await local('/setting/payments.store')) === `${filesDir}/etc/checkout/keys/store.p12` && (await local('/file/KEYSTORE')) === 'Inhalt des Schlüsselspeichers',
    );
    check(
      'Sie erreicht die anderen Dienste im Cluster',
      (await local('/fetch/SHIPPING_URL')) === 'shipping-api' && (await local('/fetch/ORDERS_URL')) === 'orders-api',
      await local('/fetch/SHIPPING_URL'),
    );
    check('Ihr Actuator liegt auf dem lokalen Management-Port', (await httpText(MGMT_PORT, '/actuator/health')).body.includes('UP'));

    // --- Umleiten: Anfragen aus dem Cluster gehen an die App auf dem Rechner ---
    const before = pods('checkout-api').map((p) => p.metadata.name);
    await api('POST', '/local/setup', { ...ref, project, intercept: true, ports });
    const pre2 = prepare();
    check('ocdeck local leitet um', pre2.status === 0 && pre2.stdout.includes('Anfragen aus dem Cluster kommen zu dir'), pre2.stdout + pre2.stderr);
    const saved = JSON.parse(mark('checkout-api') || '{}');
    check('Am Deployment steht, wer umgeleitet hat', saved.user === user && saved.ports?.join() === '8080,8081', JSON.stringify(saved));
    check('Die ConfigMap mit dem Weiterleiter liegt im Namespace', hasConfigMap('ocdeck-relay-checkout-api'));
    check('Anfragen aus dem Cluster kommen bei der App auf dem Rechner an', !!(await until(() => inCluster('/') === 'checkout-lokal', 240000, 2000)), inCluster('/'));
    // Auch der alte Pod, der gerade beendet wird, muss weg sein: Er bekommt sonst noch Anfragen,
    // und die Übungs-App bricht sie beim Beenden ab (ohne Graceful Shutdown wie Spring Boot).
    const relay = await until(() => {
      const all = JSON.parse(oc('get', 'pods', '-n', NS, '-l', 'app=checkout-api', '-o', 'json')).items;
      return all.length === 1 && ready(all[0]) && !before.includes(all[0].metadata.name) ? all[0] : null;
    }, 90000, 1000);
    check('Der alte Pod ist weg; der neue mit Weiterleiter ist bereit', !!relay && relay.spec.containers[0].command.includes('OcdeckRelay'));
    const relayEnv = relay?.spec.containers[0].env ?? [];
    // Leer speichert der Cluster ohne `value`. Dass der Pod mit -XX:+UseG1GC der App überhaupt läuft, zeigt es auch.
    const relayTool = relayEnv.find((e) => e.name === 'JAVA_TOOL_OPTIONS');
    check('Der Weiterleiter erbt die JVM-Optionen der App nicht', !!relayTool && !relayTool.value && !relayTool.valueFrom, JSON.stringify(relayTool));
    check('Mehrere Pfade kommen an', inCluster('/env/APP_NAME') === 'checkout-lokal' && inCluster('/env/SERVER_PORT') === String(APP_PORT));
    const runOf = async () => (await get('/local')).body.runs.find((r) => r.id === 'checkout-api');
    check('ocdeck meldet die Umleitung als aktiv', !!(await until(async () => (await runOf())?.redirect?.phase === 'active', 20000, 500)), JSON.stringify(await runOf()));
    const listed = (await get(`/workloads?context=${CONTEXT}&namespace=${NS}`)).body.workloads.find((w) => w.name === 'checkout-api');
    check('Die Liste der Workloads nennt die Umleitung', listed?.local?.user === user && listed.local.stopped_only === false, JSON.stringify(listed?.local));
    const debugRefused = await api('POST', '/debug/start', ref);
    check('Debuggen ist während der Umleitung gesperrt', debugRefused.status === 400 && /läuft gerade auf einem Rechner/.test(debugRefused.body.error.message));
    const pre3 = prepare();
    check('Ein zweiter Start ändert am Cluster nichts', pre3.status === 0 && pods('checkout-api').map((p) => p.metadata.name).join() === relay?.metadata.name);

    // Die App neu starten, wie mit Stop und Run in IntelliJ.
    await stopApp();
    check('Ohne App ist der Pod nicht bereit', !!(await until(() => pods('checkout-api').every((p) => !ready(p)), 30000, 1000)));
    check('ocdeck sieht, dass die App fehlt', !!(await until(async () => (await runOf())?.redirect?.phase === 'waiting', 15000, 500)));
    app = startApp();
    check('Ist die App wieder da, kommen die Anfragen wieder an', !!(await until(() => inCluster('/') === 'checkout-lokal', 120000, 2000)));

    check('… und ocdeck sieht sie', !!(await until(async () => (await runOf())?.redirect?.phase === 'active', 15000, 500)));

    // --- Ohne App holt ocdeck den Dienst nach der Frist zurück ---
    await stopApp();
    const gone = Date.now();
    check('Nach der Frist läuft der Dienst wieder im Cluster', !!(await until(() => !mark('checkout-api'), (GONE_SECS + 60) * 1000, 2000)));
    // Die Frist zählt ab dem letzten Lebenszeichen der App (Probe alle 2 s, Blick alle 3 s), nicht ab dem Beenden.
    check('… nicht vor der Frist', Date.now() - gone >= GONE_SECS * 1000 - 6000, `${Date.now() - gone} ms`);
    check('… mit Befehl, Probes und Volumes wie vorher', spec('checkout-api') === original);
    check('… ohne die ConfigMap des Weiterleiters', !!(await until(() => !hasConfigMap('ocdeck-relay-checkout-api'), 20000, 1000)));
    check('… und ocdeck zeigt es an', (await runOf())?.redirect === null);
    check('Danach antwortet wieder der Pod im Cluster', !!(await until(() => inCluster('/') === 'checkout-api', 240000, 2000)));

    // --- Zurück in den Cluster per Knopf ---
    app = startApp();
    await until(() => portOpen(APP_PORT), 90000, 500);
    const again = await api('POST', '/local/checkout-api/prepare');
    check('Erneut umleiten', again.status === 200 && !!again.body.redirect, JSON.stringify(again.body).slice(0, 300));
    check('… kommt an', !!(await until(() => inCluster('/') === 'checkout-lokal', 240000, 2000)));
    // Während des Wechsels zurück bleibt die App erreichbar: Jede Anfrage kommt an, vom Rechner oder vom Pod.
    let gaps = 0;
    let calls = 0;
    let probing = true;
    const failures = [];
    const prober = (async () => {
      while (probing) {
        const r = spawnSync(OC, ['exec', '-n', NS, 'deploy/shipping-api', '--', 'wget', '-qO-', '-T', '5', 'http://checkout-api:8080/'], { env: { ...process.env, KUBECONFIG }, encoding: 'utf8' });
        const answer = r.status === 0 ? r.stdout.trim() : null;
        calls += 1;
        if (answer !== 'checkout-lokal' && answer !== 'checkout-api') {
          gaps += 1;
          failures.push(`${new Date().toISOString()} ${r.status} ${(r.stderr || r.stdout).trim().slice(0, 160)}`);
        }
        await sleep(500);
      }
    })();
    const back = await api('POST', '/local/checkout-api/back');
    check('„Zurück in den Cluster“ stellt alles wieder her', back.status === 200 && !mark('checkout-api') && spec('checkout-api') === original);
    check('… erst wechselt der Dienst, der Tunnel bleibt offen', (await runOf())?.redirect?.returning_ms > 0, JSON.stringify((await runOf())?.redirect));
    check('… bis der Pod der App bereit ist', !!(await until(async () => (await runOf())?.redirect === null, 240000, 1000)) && inCluster('/') === 'checkout-api');
    probing = false;
    await prober;
    // Höchstens eine Anfrage ohne Antwort: So viel verliert im Übungs-Cluster auch ein gewöhnlicher
    // Rollout des Dienstes ohne ocdeck (gemessen: 1 von gut 70, „Connection refused“ beim Wechsel der Endpunkte).
    check('Der Wechsel zurück geht ohne Lücke (wie ein gewöhnlicher Rollout)', gaps <= 1 && calls > 3, `${gaps} von ${calls} Anfragen ohne Antwort: ${failures.join(' | ')}`);
    check('Die Forwards zu den Diensten bleiben dabei offen', (await httpText(shipping.local_port, '/')).body === 'shipping-api');
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- Beim Beenden von ocdeck ---
    await api('POST', '/local/checkout-api/prepare');
    check('Umgeleitet vor dem Beenden', !!mark('checkout-api'));
    await stopServer(server);
    check('Beim Beenden holt ocdeck den Dienst zurück', !mark('checkout-api') && spec('checkout-api') === original && !hasConfigMap('ocdeck-relay-checkout-api'));
    check('… und schließt die Forwards', count('[o]c .*port-forward --namespace=orders-dev') === 0);
    server = startServer(configDir);
    await until(() => get('/session').then((r) => r.status === 200, () => false), 8000, 100);
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- Ein anderer holt zurück ---
    await api('POST', '/local/checkout-api/prepare');
    await until(() => !!mark('checkout-api'), 10000, 500);
    const restored = await api('POST', '/local/restore', ref);
    check('„Zurückholen“ geht für jeden Dienst mit Umleitung', restored.status === 200 && !mark('checkout-api') && spec('checkout-api') === original);
    await stopApp();
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- Ohne Ports: nur die Pods stoppen ---
    const worker = { context: CONTEXT, namespace: NS, kind: 'deploy', name: 'kitchen-worker' };
    const ws = await api('POST', '/local/setup', { ...worker, intercept: true });
    const wp = await api('POST', `/local/${ws.body.id}/prepare`);
    check('Ein Dienst ohne Ports geht auf 0 Pods', wp.status === 200 && wp.body.redirect?.stopped_only === true && deploy('kitchen-worker').spec.replicas === 0, JSON.stringify(wp.body).slice(0, 300));
    const wl = (await get(`/workloads?context=${CONTEXT}&namespace=${NS}`)).body.workloads.find((w) => w.name === 'kitchen-worker');
    check('… und die Liste sagt es', wl?.local?.stopped_only === true);
    await api('POST', `/local/${ws.body.id}/back`);
    check('Zurück: wieder ein Pod', deploy('kitchen-worker').spec.replicas === 1 && !mark('kitchen-worker'));

    // --- Schreibschutz ---
    await api('PUT', '/settings', { protected_contexts: [CONTEXT] });
    const refused = await api('POST', '/local/setup', { ...ref, project, intercept: true, ports });
    check('Im schreibgeschützten Cluster wird nicht umgeleitet', refused.status === 403);
    const plain = await api('POST', '/local/setup', { ...ref, project, intercept: false, ports });
    check('Lokal starten geht dort trotzdem', plain.status === 200);
    await api('PUT', '/settings', { protected_contexts: [] });

    // --- Entfernen ---
    const removed = await api('DELETE', '/local/checkout-api');
    check(
      'Entfernen löscht Run-Konfigurationen und Env-Datei',
      removed.status === 200 && !fs.existsSync(path.join(project, '.run/ocdeck-checkout-api.run.xml')) && !fs.existsSync(envFile) && !(await get('/local')).body.setups['checkout-api'],
    );
    await api('DELETE', `/local/${ws.body.id}`);
    check('Danach laufen keine Forwards mehr', !!(await until(() => count('[o]c .*port-forward --namespace=orders-dev') === 0, 10000, 300)));
  } catch (e) {
    check('Ablauf ohne Abbruch', false, e.stack.split('\n').slice(0, 3).join(' | '));
  } finally {
    await stopApp();
    // Was der Test im Cluster umgeleitet hat, auf jeden Fall zurückholen.
    for (const name of ['checkout-api', 'kitchen-worker']) {
      try {
        if (mark(name)) await api('POST', '/local/restore', { context: CONTEXT, namespace: NS, kind: 'deploy', name });
      } catch {
        // Ohne Server oder Cluster bleibt nur die Meldung.
      }
    }
    await stopServer(server);
    try {
      oc('scale', '-n', NS, '--replicas=0', 'deploy/checkout-api', 'deploy/kitchen-worker');
    } catch {
      // Der Cluster ist dann ohnehin nicht erreichbar.
    }
    fs.rmSync(work, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} von ${results.length} Prüfungen bestanden.`);
  if (failed.length && server?.log) console.log('--- ocdeck ---\n' + server.log.slice(-2000));
  process.exit(failed.length ? 1 : 0);
})();
