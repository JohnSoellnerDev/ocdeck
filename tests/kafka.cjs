// Tests “Run locally” with Kafka over mTLS against the practice cluster. The app keeps the names of
// the bootstrap and the brokers, a Java agent makes its JVM point these names to ocdeck, and ocdeck
// passes the TLS connections on unchanged to the Service and the broker pods. TLS checks the name as
// in the cluster. The client is a real Kafka client (from the Kafka image) against a real broker, with
// a client certificate from a Secret.
//
// Usage:  node tests/kafka.cjs   (after dev/cluster-up.sh and a build. Needs java, openssl and
//          keytool. With docker, also Java 11 and 17.)

const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const harness = require('./harness.cjs');
const { CONTEXT, ENV, OC, PORTS, ROOT, client, oc, parseEnv, run, startOcdeck, workDir } = harness;

const PORT = PORTS.kafka;
const NS = 'orders-dev';
const CHECK = path.join(ROOT, 'tests/kafka/KafkaCheck.java');

const { api } = client(PORT);
const ocBytes = (...args) => execFileSync(OC, args, { env: ENV, maxBuffer: 64 << 20, stdio: ['ignore', 'pipe', 'pipe'] });
const tool = (cmd, args, opts = {}) => execFileSync(cmd, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], ...opts });

/** Creates certificates and stores them as Secrets if they don't exist yet. The repo holds no key. */
function ensureSecrets(work) {
  try {
    oc('get', 'secret', 'kafka-client-tls', '-n', NS);
    oc('get', 'secret', 'kafka-broker-tls', '-n', NS);
    return;
  } catch {
    // Not created yet.
  }
  const d = path.join(work, 'certs');
  fs.mkdirSync(d);
  const P = 'changeit';
  const ssl = (...a) => tool('openssl', a, { cwd: d });
  ssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'ca.key', '-out', 'ca.crt', '-days', '365', '-subj', '/CN=ocdeck-test-ca');
  const names = ['kafka-0.kafka-brokers.orders-dev.svc', 'kafka-0.kafka-brokers.orders-dev.svc.cluster.local', 'kafka-bootstrap', 'kafka-bootstrap.orders-dev', 'kafka-bootstrap.orders-dev.svc', 'kafka-bootstrap.orders-dev.svc.cluster.local'];
  fs.writeFileSync(path.join(d, 'broker.ext'), `subjectAltName=${names.map((n) => 'DNS:' + n).join(',')}\nextendedKeyUsage=serverAuth,clientAuth\n`);
  fs.writeFileSync(path.join(d, 'client.ext'), 'extendedKeyUsage=clientAuth\n');
  for (const [who, cn] of [['broker', 'kafka-broker'], ['client', 'billing-worker']]) {
    ssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', `${who}.key`, '-out', `${who}.csr`, '-subj', `/CN=${cn}`);
    ssl('x509', '-req', '-in', `${who}.csr`, '-CA', 'ca.crt', '-CAkey', 'ca.key', '-CAcreateserial', '-out', `${who}.crt`, '-days', '365', '-extfile', `${who}.ext`);
    ssl('pkcs12', '-export', '-in', `${who}.crt`, '-inkey', `${who}.key`, '-certfile', 'ca.crt', '-name', who, '-out', `${who}-keystore.p12`, '-passout', `pass:${P}`);
  }
  tool('keytool', ['-importcert', '-noprompt', '-alias', 'ca', '-file', 'ca.crt', '-keystore', 'truststore.p12', '-storetype', 'PKCS12', '-storepass', P], { cwd: d });
  const f = (n) => path.join(d, n);
  oc('create', 'secret', 'generic', 'kafka-broker-tls', '-n', NS, `--from-file=keystore.p12=${f('broker-keystore.p12')}`, `--from-file=truststore.p12=${f('truststore.p12')}`);
  oc('create', 'secret', 'generic', 'kafka-client-tls', '-n', NS, `--from-file=keystore.p12=${f('client-keystore.p12')}`, `--from-file=truststore.p12=${f('truststore.p12')}`, `--from-literal=password=${P}`);
}

/** The Kafka client like the local app, with the own environment plus the env file (like IntelliJ). */
function kafkaCheck(env, libs, javaArgs = []) {
  const r = spawnSync('java', [...javaArgs, '-cp', `${libs}/*`, CHECK], { env: { ...ENV, ...env }, encoding: 'utf8', timeout: 120000 });
  return { out: (r.stdout || '').trim(), err: r.stderr || '', status: r.status };
}

/** The same client in a container with another Java version. The machine's network, the same paths. */
function kafkaCheckIn(image, env, libs, mounts) {
  const args = ['run', '--rm', '--network', 'host', '--user', `${process.getuid()}:${process.getgid()}`];
  for (const m of mounts) args.push('-v', `${m}:${m}:ro`);
  for (const [k, v] of Object.entries(env)) args.push('-e', `${k}=${v}`);
  args.push(image, 'java', '-cp', `${libs}/*`, CHECK);
  const r = spawnSync('docker', args, { encoding: 'utf8', timeout: 240000 });
  return { out: (r.stdout || '').trim(), err: r.stderr || '', status: r.status };
}

const work = workDir('kafka');
const libs = path.join(work, 'libs');
fs.mkdirSync(libs);
const ref = { context: CONTEXT, namespace: NS, target: 'deployment/billing-worker' };

/** One pass with its own ocdeck. Preview, setup, prepare, the app, stop. */
async function scenario(shared, otherJava) {
  // The checks of the second pass carry a prefix, so a failure shows which pass it was in.
  const check = (name, ok, detail) => harness.check((shared ? '[one address] ' : '') + name, ok, detail);
  const configDir = path.join(work, shared ? 'config-shared' : 'config');
  const server = await startOcdeck({ port: PORT, configDir, env: shared ? { OCDECK_SHARED_LOOPBACK: '1' } : {} });

  // --- Preview ---
  const pv = await api('POST', '/local/preview', { ...ref, ports: {} });
  check('Preview', pv.status === 200, JSON.stringify(pv.body).slice(0, 300));
  const v = (name) => pv.body.vars.find((x) => x.name === name);
  check(
    'The address of Kafka stays as it is (no localhost)',
    v('SPRING_KAFKA_BOOTSTRAP_SERVERS')?.value === 'kafka-bootstrap.orders-dev.svc:9093' && !v('SPRING_KAFKA_BOOTSTRAP_SERVERS').changed,
    JSON.stringify(v('SPRING_KAFKA_BOOTSTRAP_SERVERS')),
  );
  const hosts = pv.body.hosts.map((h) => `${h.host}:${h.port} ${h.link.pod ? 'pod/' + h.link.pod : 'service/' + h.link.service}`);
  check(
    'Bootstrap and broker go to the Service and the pod',
    hosts.includes('kafka-bootstrap.orders-dev.svc:9093 service/kafka-bootstrap') &&
      hosts.includes('kafka-0.kafka-brokers.orders-dev.svc:9093 pod/kafka-0') &&
      hosts.includes('kafka-0.kafka-brokers.orders-dev.svc.cluster.local:9093 pod/kafka-0'),
    hosts.join(' | '),
  );
  const bootstrap = pv.body.links.find((l) => l.service === 'kafka-bootstrap' && !l.pod);
  check('… the forward to the Service names the variable that holds Kafka', !!bootstrap?.vars.includes('SPRING_KAFKA_BOOTSTRAP_SERVERS'), JSON.stringify(pv.body.links));
  const firstBroker = pv.body.links.find((l) => l.pod === 'kafka-0');
  check('… the forward to a broker carries the variable that names it directly', !!firstBroker?.vars.includes('KAFKA_FIRST_BROKER'), JSON.stringify(pv.body.links));
  check(
    'The agent is added through JAVA_TOOL_OPTIONS',
    /-javaagent:\S+\/local\/billing-worker\/ocdeck-hosts\.jar=\S+\/local\/billing-worker\/hosts\.txt$/.test(v('JAVA_TOOL_OPTIONS')?.value ?? '') && v('JAVA_TOOL_OPTIONS').changed,
    JSON.stringify(v('JAVA_TOOL_OPTIONS')),
  );
  check(
    'Keystore and truststore point to the copies from the Secret',
    v('SPRING_KAFKA_SSL_KEY_STORE_LOCATION')?.value === `file:${pv.body.files_dir.path}/etc/kafka-client/keystore.p12` &&
      v('SPRING_KAFKA_SSL_TRUST_STORE_LOCATION')?.value === `file:${pv.body.files_dir.path}/etc/kafka-client/truststore.p12`,
    JSON.stringify([v('SPRING_KAFKA_SSL_KEY_STORE_LOCATION'), pv.body.files_dir]),
  );

  // --- Setup and prepare as before the start in IntelliJ ---
  const setup = await api('POST', '/local/setup', { ...ref, project: '', intercept: false, ports: {} });
  check('Setup', setup.status === 200, JSON.stringify(setup.body));
  const envFile = setup.body.env_file;
  const prep = await api('POST', '/local/billing-worker/prepare');
  check('Prepare opens the forwards and the addresses for Kafka', prep.status === 200, JSON.stringify(prep.body));
  const env = parseEnv(fs.readFileSync(envFile, 'utf8'));
  const dir = path.join(configDir, 'local/billing-worker');
  const hostsFile = fs.readFileSync(path.join(dir, 'hosts.txt'), 'utf8');
  const listed = /\n(127\.\d+\.\d+\.\d+) kafka-0\.kafka-brokers\.orders-dev\.svc\n/.exec(hostsFile);
  check('The list of names for the agent is written', !!listed && (listed[1] === '127.0.0.1') === shared, hostsFile);
  check('The agent is next to it', fs.statSync(path.join(dir, 'ocdeck-hosts.jar')).size > 5000);

  // --- The app on this machine: a real Kafka client with a client certificate ---
  const ok = kafkaCheck(env, libs);
  check('Local: sending and reading over mTLS works', ok.out.startsWith('OK '), ok.out + ' ' + ok.err.slice(-1500));
  const broker = /Broker: kafka-0\.kafka-brokers\.orders-dev\.svc:9093 -> (127\.\d+\.\d+\.\d+)/.exec(ok.err);
  check('… the broker has the same name as in the cluster and points to ocdeck', !!broker, ok.err.slice(0, 800));
  check('… TLS checks the name as in the cluster (nothing turned off)', ok.err.includes('Settings:') && !ok.err.includes('endpoint.identification'), ok.err.slice(0, 800));

  // Cross-check: without the agent the JVM doesn't know the names.
  const plain = { ...env, JAVA_TOOL_OPTIONS: (env.JAVA_TOOL_OPTIONS || '').replace(/\s*"?-javaagent:[^"]*"?|\s*-javaagent:\S+/, '') };
  const without = kafkaCheck(plain, libs);
  check('Cross-check: it fails without the agent', !without.out.startsWith('OK'), without.out);

  // --- Other Java versions: up to 17 the agent puts a go-between in front of the name service ---
  if (otherJava) {
    for (const version of ['11', '17']) {
      const image = `eclipse-temurin:${version}-jdk-alpine`;
      const r = kafkaCheckIn(image, env, libs, [configDir, libs, path.dirname(CHECK)]);
      check(`Same with Java ${version}`, r.out.startsWith('OK '), r.out + ' ' + r.err.slice(-1200));
    }
  }

  const stop = await api('POST', '/local/billing-worker/stop');
  check('Stop', stop.status === 200, JSON.stringify(stop.body));
  const after = kafkaCheck(env, libs);
  check('After that ocdeck accepts nothing for Kafka any more', !after.out.startsWith('OK'), after.out);
  await api('DELETE', '/local/billing-worker');
  await server.stop();
}

// Kafka needs memory, so it rests between runs.
function cleanup() {
  try {
    oc('scale', 'sts/kafka', '-n', NS, '--replicas=0');
  } catch {
    // The cluster can't be reached then anyway.
  }
}

run(
  async () => {
    // --- Kafka with mTLS in the cluster (see dev/kafka.yaml) ---
    ensureSecrets(work);
    oc('apply', '-f', path.join(ROOT, 'dev/kafka.yaml'));
    oc('scale', 'sts/kafka', '-n', NS, '--replicas=1');
    oc('rollout', 'status', 'sts/kafka', '-n', NS, '--timeout=600s');
    oc('wait', '--for=condition=Ready', 'pod/kafka-0', '-n', NS, '--timeout=300s');
    // The Kafka client for the app on this machine comes from the broker's image.
    const jars = oc('exec', 'kafka-0', '-n', NS, '--', 'ls', '/opt/kafka/libs').split('\n').filter((j) => /^(kafka-clients|slf4j-api)-.*\.jar$/.test(j));
    for (const j of jars) fs.writeFileSync(path.join(libs, j), ocBytes('exec', 'kafka-0', '-n', NS, '--', 'cat', `/opt/kafka/libs/${j}`));
    harness.check('The Kafka client is ready', jars.length === 2, jars.join(' '));

    const hasDocker = spawnSync('docker', ['version', '--format', '{{.Server.Version}}'], { encoding: 'utf8' }).status === 0;
    // First as on Linux and Windows (one address per target), then as on macOS (all on 127.0.0.1,
    // the target comes from the TLS handshake).
    for (const shared of [false, true]) {
      console.log(shared ? '\n--- one address for all, target from the TLS handshake (like macOS) ---' : '--- one address per target (like Linux, Windows) ---');
      await scenario(shared, hasDocker && !shared);
    }
  },
  cleanup,
);
