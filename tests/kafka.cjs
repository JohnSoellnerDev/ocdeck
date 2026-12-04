// Prüft „Lokal starten“ mit Kafka über mTLS gegen den Übungs-Cluster: Die App behält die Namen von
// Bootstrap und Brokern, ein Java-Agent lässt ihre JVM diese Namen auf ocdeck zeigen, und ocdeck reicht
// die TLS-Verbindungen unverändert an Service und Broker-Pods weiter. TLS prüft dabei den Namen wie im
// Cluster. Der Client ist ein echter Kafka-Client (aus dem Image von Kafka) gegen einen echten Broker,
// mit Client-Zertifikat aus einem Secret.
//
// Aufruf:  node tests/kafka.cjs   (nach dev/cluster-up.sh und einem Build; braucht java, openssl,
//          keytool; mit docker zusätzlich Java 11 und 17)

const { spawn, spawnSync, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const OC = path.join(ROOT, '.dev/bin/oc');
const KUBECONFIG = path.join(ROOT, '.dev/kubeconfig');
const BIN = process.env.OCDECK_BIN || path.join(ROOT, 'target/debug/ocdeck');
const PORT = 4797;
const TOKEN = 'kafkatoken' + Date.now();
const CONTEXT = 'kind-ocdeck-dev';
const NS = 'orders-dev';
const CHECK = path.join(ROOT, 'tests/kafka/KafkaCheck.java');

const results = [];
/** Vorsilbe für die Prüfungen des zweiten Durchgangs. */
let prefix = '';
function check(name, ok, extra = '') {
  name = prefix + name;
  results.push({ name, ok: !!ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${extra && !ok ? '  (' + String(extra).slice(0, 600) + ')' : ''}`);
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
async function api(method, route, body) {
  const res = await fetch(`http://127.0.0.1:${PORT}/api${route}`, {
    method,
    headers: { 'x-ocdeck-token': TOKEN, ...(body ? { 'content-type': 'application/json' } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}
const oc = (...args) => execFileSync(OC, args, { env: { ...process.env, KUBECONFIG }, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
const ocBytes = (...args) => execFileSync(OC, args, { env: { ...process.env, KUBECONFIG }, maxBuffer: 64 << 20, stdio: ['ignore', 'pipe', 'pipe'] });
const run = (cmd, args, opts = {}) => execFileSync(cmd, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], ...opts });

/** So liest IntelliJ eine Env-Datei (siehe tests/local.cjs). */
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

/** Zertifikate erzeugen und als Secrets anlegen, falls es sie noch nicht gibt. Im Repo liegt kein Schlüssel. */
function ensureSecrets(work) {
  try {
    oc('get', 'secret', 'kafka-client-tls', '-n', NS);
    oc('get', 'secret', 'kafka-broker-tls', '-n', NS);
    return;
  } catch {}
  const d = path.join(work, 'certs');
  fs.mkdirSync(d);
  const P = 'changeit';
  const ssl = (...a) => run('openssl', a, { cwd: d });
  ssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'ca.key', '-out', 'ca.crt', '-days', '365', '-subj', '/CN=ocdeck-test-ca');
  const names = ['kafka-0.kafka-brokers.orders-dev.svc', 'kafka-0.kafka-brokers.orders-dev.svc.cluster.local', 'kafka-bootstrap', 'kafka-bootstrap.orders-dev', 'kafka-bootstrap.orders-dev.svc', 'kafka-bootstrap.orders-dev.svc.cluster.local'];
  fs.writeFileSync(path.join(d, 'broker.ext'), `subjectAltName=${names.map((n) => 'DNS:' + n).join(',')}\nextendedKeyUsage=serverAuth,clientAuth\n`);
  fs.writeFileSync(path.join(d, 'client.ext'), 'extendedKeyUsage=clientAuth\n');
  for (const [who, cn] of [['broker', 'kafka-broker'], ['client', 'billing-worker']]) {
    ssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', `${who}.key`, '-out', `${who}.csr`, '-subj', `/CN=${cn}`);
    ssl('x509', '-req', '-in', `${who}.csr`, '-CA', 'ca.crt', '-CAkey', 'ca.key', '-CAcreateserial', '-out', `${who}.crt`, '-days', '365', '-extfile', `${who}.ext`);
    ssl('pkcs12', '-export', '-in', `${who}.crt`, '-inkey', `${who}.key`, '-certfile', 'ca.crt', '-name', who, '-out', `${who}-keystore.p12`, '-passout', `pass:${P}`);
  }
  run('keytool', ['-importcert', '-noprompt', '-alias', 'ca', '-file', 'ca.crt', '-keystore', 'truststore.p12', '-storetype', 'PKCS12', '-storepass', P], { cwd: d });
  const f = (n) => path.join(d, n);
  oc('create', 'secret', 'generic', 'kafka-broker-tls', '-n', NS, `--from-file=keystore.p12=${f('broker-keystore.p12')}`, `--from-file=truststore.p12=${f('truststore.p12')}`);
  oc('create', 'secret', 'generic', 'kafka-client-tls', '-n', NS, `--from-file=keystore.p12=${f('client-keystore.p12')}`, `--from-file=truststore.p12=${f('truststore.p12')}`, `--from-literal=password=${P}`);
}

/** Der Kafka-Client wie die lokale App: eigene Umgebung plus Env-Datei (wie IntelliJ). */
function kafkaCheck(env, libs, javaArgs = []) {
  const r = spawnSync('java', [...javaArgs, '-cp', `${libs}/*`, CHECK], { env: { ...process.env, ...env }, encoding: 'utf8', timeout: 120000 });
  return { out: (r.stdout || '').trim(), err: r.stderr || '', status: r.status };
}

/** Derselbe Client in einem Container mit anderer Java-Version; Netz des Rechners, gleiche Pfade. */
function kafkaCheckIn(image, env, libs, mounts) {
  const args = ['run', '--rm', '--network', 'host', '--user', `${process.getuid()}:${process.getgid()}`];
  for (const m of mounts) args.push('-v', `${m}:${m}:ro`);
  for (const [k, v] of Object.entries(env)) args.push('-e', `${k}=${v}`);
  args.push(image, 'java', '-cp', `${libs}/*`, CHECK);
  const r = spawnSync('docker', args, { encoding: 'utf8', timeout: 240000 });
  return { out: (r.stdout || '').trim(), err: r.stderr || '', status: r.status };
}

const work = fs.mkdtempSync(path.join(os.tmpdir(), 'ocdeck-kafka-'));
const libs = path.join(work, 'libs');
fs.mkdirSync(libs);
const ref = { context: CONTEXT, namespace: NS, kind: 'deploy', name: 'billing-worker' };
/** Das ocdeck des laufenden Durchgangs. */
let current = null;

/** Ein Durchgang mit eigenem ocdeck: Vorschau, Einrichten, Vorbereiten, die App, Beenden. */
async function scenario(shared, otherJava) {
  const configDir = path.join(work, shared ? 'config-shared' : 'config');
  const server = spawn(BIN, ['--no-open', '--port', String(PORT), '--oc', OC, '--config-dir', configDir], {
    env: { ...process.env, KUBECONFIG, OCDECK_TOKEN: TOKEN, OCDECK_NOTIFY_CMD: '/bin/true', ...(shared ? { OCDECK_SHARED_LOOPBACK: '1' } : {}) },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  current = server;
  server.log = '';
  server.stdout.on('data', (d) => (server.log += d));
  server.stderr.on('data', (d) => (server.log += d));
  await until(() => api('GET', '/session').then((r) => r.status === 200, () => false), 8000, 100);

  // --- Vorschau ---
  const pv = await api('POST', '/local/preview', { ...ref, ports: {} });
  check('Vorschau', pv.status === 200, JSON.stringify(pv.body).slice(0, 300));
  const v = (name) => pv.body.vars.find((x) => x.name === name);
  check(
    'Die Adresse von Kafka bleibt, wie sie ist (kein localhost)',
    v('SPRING_KAFKA_BOOTSTRAP_SERVERS')?.value === 'kafka-bootstrap.orders-dev.svc:9093' && !v('SPRING_KAFKA_BOOTSTRAP_SERVERS').changed,
    JSON.stringify(v('SPRING_KAFKA_BOOTSTRAP_SERVERS')),
  );
  const hosts = pv.body.hosts.map((h) => `${h.host}:${h.port} ${h.link.pod ? 'pod/' + h.link.pod : 'service/' + h.link.service}`);
  check(
    'Bootstrap und Broker gehen an Service und Pod',
    hosts.includes('kafka-bootstrap.orders-dev.svc:9093 service/kafka-bootstrap') &&
      hosts.includes('kafka-0.kafka-brokers.orders-dev.svc:9093 pod/kafka-0') &&
      hosts.includes('kafka-0.kafka-brokers.orders-dev.svc.cluster.local:9093 pod/kafka-0'),
    hosts.join(' | '),
  );
  check(
    'Der Agent kommt über JAVA_TOOL_OPTIONS dazu',
    /-javaagent:\S+\/local\/billing-worker\/ocdeck-hosts\.jar=\S+\/local\/billing-worker\/hosts\.txt$/.test(v('JAVA_TOOL_OPTIONS')?.value ?? '') && v('JAVA_TOOL_OPTIONS').changed,
    JSON.stringify(v('JAVA_TOOL_OPTIONS')),
  );
  check(
    'Keystore und Truststore zeigen auf die Kopien aus dem Secret',
    v('SPRING_KAFKA_SSL_KEY_STORE_LOCATION')?.value === `file:${pv.body.files_dir}/etc/kafka-client/keystore.p12` &&
      v('SPRING_KAFKA_SSL_TRUST_STORE_LOCATION')?.value === `file:${pv.body.files_dir}/etc/kafka-client/truststore.p12`,
    JSON.stringify([v('SPRING_KAFKA_SSL_KEY_STORE_LOCATION'), pv.body.files_dir]),
  );

  // --- Einrichten und vorbereiten wie vor dem Start in IntelliJ ---
  const setup = await api('POST', '/local/setup', { ...ref, project: '', intercept: false, ports: {} });
  check('Einrichten', setup.status === 200, JSON.stringify(setup.body));
  const envFile = setup.body.env_file;
  const prep = await api('POST', '/local/billing-worker/prepare');
  check('Vorbereiten öffnet Forwards und die Adressen für Kafka', prep.status === 200, JSON.stringify(prep.body));
  const env = parseEnv(fs.readFileSync(envFile, 'utf8'));
  const dir = path.join(configDir, 'local/billing-worker');
  const hostsFile = fs.readFileSync(path.join(dir, 'hosts.txt'), 'utf8');
  const listed = /\n(127\.\d+\.\d+\.\d+) kafka-0\.kafka-brokers\.orders-dev\.svc\n/.exec(hostsFile);
  check('Die Namensliste für den Agenten ist geschrieben', !!listed && (listed[1] === '127.0.0.1') === shared, hostsFile);
  check('Der Agent liegt daneben', fs.statSync(path.join(dir, 'ocdeck-hosts.jar')).size > 5000);

  // --- Die App auf dem Rechner: ein echter Kafka-Client mit Client-Zertifikat ---
  const ok = kafkaCheck(env, libs);
  check('Lokal: Senden und Lesen über mTLS geht', ok.out.startsWith('OK '), ok.out + ' ' + ok.err.slice(-1500));
  const broker = /Broker: kafka-0\.kafka-brokers\.orders-dev\.svc:9093 -> (127\.\d+\.\d+\.\d+)/.exec(ok.err);
  check('… der Broker heißt wie im Cluster und zeigt auf ocdeck', !!broker, ok.err.slice(0, 800));
  check('… TLS prüft den Namen wie im Cluster (nichts abgeschaltet)', ok.err.includes('Einstellungen:') && !ok.err.includes('endpoint.identification'), ok.err.slice(0, 800));

  // Gegenprobe: ohne Agent kennt die JVM die Namen nicht.
  const plain = { ...env, JAVA_TOOL_OPTIONS: (env.JAVA_TOOL_OPTIONS || '').replace(/\s*"?-javaagent:[^"]*"?|\s*-javaagent:\S+/, '') };
  const without = kafkaCheck(plain, libs);
  check('Gegenprobe: ohne den Agenten geht es nicht', !without.out.startsWith('OK'), without.out);

  // --- Andere Java-Versionen: bis 17 setzt der Agent einen Vermittler vor den Namensdienst ---
  if (otherJava) {
    for (const version of ['11', '17']) {
      const image = `eclipse-temurin:${version}-jdk-alpine`;
      const r = kafkaCheckIn(image, env, libs, [configDir, libs, path.dirname(CHECK)]);
      check(`Mit Java ${version} genauso`, r.out.startsWith('OK '), r.out + ' ' + r.err.slice(-1200));
    }
  }

  const stop = await api('POST', '/local/billing-worker/stop');
  check('Beenden', stop.status === 200, JSON.stringify(stop.body));
  const after = kafkaCheck(env, libs);
  check('Danach nimmt ocdeck für Kafka nichts mehr an', !after.out.startsWith('OK'), after.out);
  await api('DELETE', '/local/billing-worker');
  server.kill('SIGTERM');
  await until(() => server.exitCode !== null, 20000, 100);
}

(async () => {
  try {
    // --- Kafka mit mTLS im Cluster (siehe dev/kafka.yaml) ---
    ensureSecrets(work);
    oc('apply', '-f', path.join(ROOT, 'dev/kafka.yaml'));
    oc('scale', 'sts/kafka', '-n', NS, '--replicas=1');
    oc('rollout', 'status', 'sts/kafka', '-n', NS, '--timeout=600s');
    oc('wait', '--for=condition=Ready', 'pod/kafka-0', '-n', NS, '--timeout=300s');
    // Der Kafka-Client für die App auf dem Rechner kommt aus dem Image des Brokers.
    const jars = oc('exec', 'kafka-0', '-n', NS, '--', 'ls', '/opt/kafka/libs').split('\n').filter((j) => /^(kafka-clients|slf4j-api)-.*\.jar$/.test(j));
    for (const j of jars) fs.writeFileSync(path.join(libs, j), ocBytes('exec', 'kafka-0', '-n', NS, '--', 'cat', `/opt/kafka/libs/${j}`));
    check('Der Kafka-Client liegt bereit', jars.length === 2, jars.join(' '));

    const hasDocker = spawnSync('docker', ['version', '--format', '{{.Server.Version}}'], { encoding: 'utf8' }).status === 0;
    // Erst wie unter Linux und Windows (eigene Adresse je Ziel), dann wie unter macOS (alle an
    // 127.0.0.1, das Ziel kommt aus dem TLS-Handshake).
    for (const shared of [false, true]) {
      prefix = shared ? '[eine Adresse] ' : '';
      console.log(shared ? '\n— eine Adresse für alle, Ziel aus dem TLS-Handshake (wie macOS) —' : '— eigene Adresse je Ziel (wie Linux, Windows) —');
      await scenario(shared, hasDocker && !shared);
    }
    prefix = '';
  } catch (e) {
    check('Ablauf ohne Ausnahme', false, e.stack || String(e));
    if (current) console.log(current.log.slice(-2000));
  } finally {
    if (current && current.exitCode === null) {
      current.kill('SIGTERM');
      await until(() => current.exitCode !== null, 20000, 100);
    }
    // Kafka braucht Speicher; zwischen den Läufen ruht es.
    try {
      oc('scale', 'sts/kafka', '-n', NS, '--replicas=0');
    } catch {}
    fs.rmSync(work, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed} von ${results.length} Prüfungen bestanden.`);
  process.exit(failed ? 1 : 0);
})();
