// Tests the core without a browser. The local API and the command line against the practice cluster.
// The sections run one after another against the same ocdeck (order at the very bottom). What several
// of them need is passed to them explicitly. The files in the container, addresses outside the cluster
// and the Java service have their own files in tests/api/, along with the helpers several sections use.
//
// Usage:  node tests/api.cjs            (after dev/cluster-up.sh and a build)

const fs = require('node:fs');
const path = require('node:path');
const { CONTEXT, KUBECONFIG, OC, PORTS, TOKEN, brokenDemo, check, httpGet, oc, ocProcesses, portOpen, run, sleep, startOcdeck, until, workDir } =
  require('./harness.cjs');
const { NS, ORDERS, ORDERS_API, PORT, api, cli, exposedPorts, forwardsOf, get, ordersScope, podsOf, request, scope, whileProtected } =
  require('./api/common.cjs');
const { containerFiles } = require('./api/files.cjs');
const { debugLeavesEnvFrom, debugging, logLevels } = require('./api/java.cjs');
const { outsideAddresses } = require('./api/outside.cjs');

/** A context whose cluster does not answer (see `setUp`). */
const UNREACHABLE = 'ocdeck-offline';
const API_PORT = 18181;
const REDIS_PORT = 16479;
const LEDGER_PORT = 18182;

/** The pod whose container keeps crashing. The pod itself stays. */
const crashPod = () => podsOf('notification-worker')[0];

const allActive = (profile) => async () => {
  const f = await forwardsOf(profile.id);
  return f.length === profile.forwards.length && f.every((x) => x.state === 'active') ? f : null;
};
const paymentForwards = () => ocProcesses(/port-forward --namespace=payments-/);

/** The terminal in a pod of redis. `extra` carries the token. */
const shellUrl = (extra) => `ws://127.0.0.1:${PORT}/api/shell` + scope({ name: podsOf('redis')[0], ...extra });
/** Whether ocdeck accepts the WebSocket connection. */
const wsResult = (url) =>
  new Promise((resolve) => {
    const ws = new WebSocket(url);
    ws.onopen = () => (ws.close(), resolve('open'));
    ws.onerror = () => resolve('refused');
  });

/** The config folder of an ocdeck that `ocdeck up` started in the background, until it has quit again. */
let daemonDir = null;

async function cleanup() {
  if (daemonDir) cli(daemonDir, ['quit'], PORTS.apiBackground);
  try {
    oc('scale', 'deploy/ledger-service', '-n', NS, '--replicas=1');
    brokenDemo(0);
  } catch {
    // The cluster can't be reached then anyway.
  }
}

/**
 * Starts ocdeck with its own folder, notifications into a file and a second cluster without a
 * connection, and waits until the services are ready. `t.server` is the running ocdeck. `t.start`
 * starts it again.
 */
async function setUp() {
  const work = workDir('api');
  const configDir = path.join(work, 'config');
  const notifyLog = path.join(work, 'notify.log');
  const notifyCmd = path.join(work, 'notify.sh');
  fs.writeFileSync(notifyCmd, `#!/bin/sh\nprintf '%s | %s\\n' "$1" "$2" >> "${notifyLog}"\n`, { mode: 0o755 });
  // A second cluster that can't be reached. Nothing listens at the address.
  const offline = path.join(work, 'offline.kubeconfig');
  fs.writeFileSync(
    offline,
    `apiVersion: v1\nkind: Config\nclusters:\n- name: offline\n  cluster:\n    server: https://127.0.0.1:1\nusers:\n- name: offline\n  user: {}\ncontexts:\n- name: ${UNREACHABLE}\n  context:\n    cluster: offline\n    user: offline\n`,
  );
  const env = {
    OCDECK_NOTIFY_CMD: notifyCmd,
    // The alert delay is well above the time a pod switch takes (about one second, or two on a busy machine).
    OCDECK_ALERT_SECS: '5',
    OCDECK_WATCH_SECS: '3',
    KUBECONFIG: [KUBECONFIG, offline].join(path.delimiter),
  };
  const t = {
    work,
    configDir,
    notices: () => (fs.existsSync(notifyLog) ? fs.readFileSync(notifyLog, 'utf8') : ''),
    server: null,
    /** Starts ocdeck, with another `oc` if asked. */
    start: async (ocPath) => (t.server = await startOcdeck({ port: PORT, configDir, env, ocPath })),
  };
  await t.start();

  // Starting point: all services fully ready. Otherwise the checks measure the state of the previous run.
  for (const target of ['deploy/payment-api', 'deploy/ledger-service', 'sts/redis']) {
    oc('rollout', 'status', target, '-n', NS, '--timeout=180s');
  }
  await until(() => podsOf('payment-api').length === 2 && podsOf('ledger-service').length === 1, 60000, 500);
  return t;
}

/** Pod details with the diagnosis and the last lines of a crash, workloads, ConfigMaps and Secrets. */
async function podDetails() {
  const pod = crashPod();
  const detail = (await get('/pod' + scope({ name: pod }))).body;
  const worker = detail.pod.containers.find((c) => c.name === 'worker');
  check('Pod details name how the last run ended', worker?.last?.exit_code === 1 && worker.last.reason === 'Error', JSON.stringify(worker?.last));
  check('Pod details include the events', detail.events.some((e) => e.warning && /back-?off/i.test(e.reason)), detail.events.length + ' events');
  check(
    'The diagnosis names the crash and points to the last run',
    detail.diagnosis?.cause === 'The container “worker” crashes (exit code 1).' && detail.diagnosis.logs?.container === 'worker',
    JSON.stringify(detail.diagnosis),
  );
  // The diagnosis says which run has the lines, as in the UI. If the container has just ended, the
  // current one, otherwise the one before the restart. The cluster clears away the runs before that.
  let tail = null;
  const tailOk = await until(async () => {
    const diagLogs = (await get('/pod' + scope({ name: pod }))).body?.diagnosis?.logs;
    if (!diagLogs) return false;
    const r = await get('/logs/tail' + scope({ name: pod, container: diagLogs.container, previous: String(diagLogs.previous) }));
    tail = { diagLogs, body: r.body };
    return r.status === 200 && r.body.lines.some((l) => l.includes('SMTP_HOST'));
  }, 15000, 1000);
  check('The last lines of the crashed run come one by one', !!tailOk, JSON.stringify(tail));
  check('Without a container there are no lines', (await get('/logs/tail' + scope({ name: pod }))).status === 400);

  const workloads = (await get('/workloads' + scope())).body.workloads;
  const api1 = workloads.find((w) => w.name === 'payment-api');
  check('Workloads with count and kind', api1?.kind === 'deploy' && api1.replicas === 2 && workloads.some((w) => w.kind === 'sts' && w.name === 'redis'));

  const cms = (await get('/configmaps' + scope())).body.configmaps;
  check('ConfigMaps without cluster internals', cms.some((c) => c.name === 'payment-api-config' && c.data.LOG_LEVEL === 'DEBUG') && !cms.some((c) => c.name === 'kube-root-ca.crt'));
  const secretsRes = await request('/secrets' + scope());
  const secretsText = await secretsRes.text();
  const secrets = JSON.parse(secretsText).secrets;
  check('Secrets show keys but no values', secrets.some((s) => s.name === 'postgres-credentials' && s.keys.join() === 'password,username') && !/practice-password|cHJhY3RpY2UtcGFzc3dvcmQ/.test(secretsText));
  const revealed = (await get('/secret' + scope({ name: 'postgres-credentials', key: 'password' }))).body;
  check('A Secret value is revealed on its own', revealed.text === 'practice-password');
  check('Invalid names are refused', (await get('/pod' + scope({ name: '--all' }))).status === 400);
}

/** The logs of the previous run and live logs of several pods in one stream. */
async function logs() {
  // Shortly after a container restart, the cluster sometimes delivers the old logs only on the second try.
  const pod = crashPod();
  let prev = { lines: [] };
  const prevOk = await until(async () => {
    prev = (await get('/logs/previous' + scope({ name: pod }))).body;
    return (prev.lines || []).some((l) => l.text.includes('SMTP_HOST') && l.container === 'worker');
  }, 15000, 1000);
  check('Logs of the previous container', !!prevOk, JSON.stringify(prev).slice(0, 160));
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
  check('Live logs of several pods in one stream', seenPods.size >= 2 && /server is listening/.test(streamed), [...seenPods].join(', '));
  const logProcesses = () => ocProcesses(/logs --namespace=payments-dev/);
  check('One oc logs runs per pod for this', logProcesses() === 2, logProcesses());
  abort.abort();
  await reader.cancel().catch(() => {});
  check('Closing the stream ends the processes', !!(await until(() => logProcesses() === 0, 5000)));
}

/**
 * Creates the profile “SIT payments” with placeholders for a Secret and a ConfigMap and a properties
 * file, and starts it. The sections after it need the input, the profile and the file.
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
  const bad = await api('POST', '/profiles', { ...input, forwards: [{ ...input.forwards[0], property: 'x={secret:broken}' }] });
  check('A misspelled placeholder is refused on save', bad.status === 400 && /[Pp]laceholder/.test(bad.body.error.message));
  const profile = (await api('POST', '/profiles', input)).body;
  check('The preview leaves Secrets as placeholders', profile.needs_cluster === true && profile.properties.includes('{secret:postgres-credentials/password}') && profile.properties.includes(`localhost:${API_PORT}`));
  const resolved = (await get(`/profiles/${profile.id}/properties`)).body.text;
  const expected = `payment.api.base-url=http://localhost:${API_PORT}\ndb.password=practice-password\nlog.level=DEBUG`;
  check('Placeholders are filled from the Secret and the ConfigMap', resolved === expected, resolved);

  const started = (await api('POST', `/profiles/${profile.id}/start`)).body;
  const written = fs.existsSync(propsFile) ? fs.readFileSync(propsFile, 'utf8') : '';
  check('Start writes the properties file', started.written === propsFile && written.startsWith('# ocdeck:') && written.endsWith(expected + '\n'), started.warning || written.slice(0, 60));
  check('A file with a Secret is readable by the user only', (fs.statSync(propsFile).mode & 0o777) === 0o600, (fs.statSync(propsFile).mode & 0o777).toString(8));
  return { input, profile, propsFile };
}

/** The forwards stick to one chosen pod and switch on their own when it ends. */
async function forwardsFollowPods(profile) {
  const fwd = await until(allActive(profile), 30000);
  check('All three forwards become active', !!fwd);
  const apiFwd = () => forwardsOf(profile.id).then((f) => f.find((x) => x.forward_id === profile.forwards[0].id));
  const firstPod = (await apiFwd()).pod;
  check('The forward names its pod', podsOf('payment-api').includes(firstPod), firstPod);
  check('A deployment as the target is resolved too', /^ledger-service-/.test(fwd.find((x) => x.forward_id === profile.forwards[2].id).pod || ''));
  check('HTTP gets through', (await httpGet(API_PORT)) === 'payment-api in payments-dev' && (await httpGet(LEDGER_PORT)) === 'ledger-service in payments-dev');
  const { exposed, checked } = await exposedPorts([PORT, API_PORT, REDIS_PORT]);
  check('The UI and the forwards can be reached on this machine only', exposed.length === 0, exposed.join(', ') || `${checked} addresses checked`);
  const cmds = (await get('/commands')).body.commands;
  check('The command log shows the pod forward', cmds.some((c) => c.command.includes(`port-forward --namespace=${NS} pod/${firstPod} ${API_PORT}:8080`)));

  // The pod ends without anyone using the forward.
  const del = await api('POST', '/pods/delete', { context: CONTEXT, namespace: NS, name: firstPod });
  check('Delete a pod through the API', del.status === 200);
  const t0 = Date.now();
  const moved = await until(async () => {
    const f = await apiFwd();
    return f.state === 'active' && f.pod && f.pod !== firstPod ? f : null;
  }, 30000, 150);
  check('The forward switches to another pod on its own', !!moved && moved.restarts >= 1, moved ? `${moved.pod} after ${Date.now() - t0} ms` : 'no switch');
  check('The first connection after that works', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
}

/** A properties file that ocdeck did not write stays untouched. */
async function foreignFile({ work }, { input, profile }) {
  const foreign = path.join(work, 'application.properties');
  fs.writeFileSync(foreign, 'spring.application.name=payments\n');
  await api('PUT', `/profiles/${profile.id}`, { ...input, properties_file: foreign, forwards: profile.forwards });
  const refused = await api('POST', `/profiles/${profile.id}/properties/write`);
  check('A file from elsewhere is not overwritten', refused.status === 400 && /was not written by ocdeck/.test(refused.body.error.message) && fs.readFileSync(foreign, 'utf8') === 'spring.application.name=payments\n');
  await api('PUT', `/profiles/${profile.id}`, { ...input, forwards: profile.forwards });
  await until(allActive(profile), 30000);
}

/** status, down and up against the running ocdeck, plus a second start. */
async function commandLine({ configDir }, { propsFile }) {
  const st = cli(configDir, ['status']);
  check('ocdeck status lists profiles and states', st.status === 0 && /SIT payments/.test(st.stdout) && /svc\/payment-api:8080 -> localhost:18181\s+active/.test(st.stdout), st.stdout + st.stderr);
  const dn = cli(configDir, ['down', 'sit PAYMENTS']);
  check('ocdeck down stops (the name ignores case)', dn.status === 0 && !(await portOpen(API_PORT)), dn.stdout + dn.stderr);
  fs.rmSync(propsFile);
  const upRes = cli(configDir, ['up', 'SIT payments']);
  check('ocdeck up waits until everything is up', upRes.status === 0 && (upRes.stdout.match(/active/g) || []).length === 3 && upRes.stdout.includes(`Properties: ${propsFile}`), upRes.stdout + upRes.stderr);
  check('After that the services can be reached right away', (await httpGet(API_PORT)) === 'payment-api in payments-dev' && fs.existsSync(propsFile));
  const unknown = cli(configDir, ['up', 'does not exist']);
  check('Unknown profile gives an error with the available names', unknown.status === 1 && /Available: SIT payments/.test(unknown.stderr), unknown.stderr);
  const twice = cli(configDir, ['--no-open']);
  check('A second start sees the running ocdeck', twice.status === 0 && /already running/.test(twice.stdout), twice.stdout + twice.stderr);
}

/** After a restart the forwards that were on before run again. Without “resume”, none do. */
async function resume(t, profile) {
  await api('POST', `/profiles/${profile.id}/forwards/${profile.forwards[1].id}/stop`);
  await t.server.stop();
  check('Quitting takes the forwards along', paymentForwards() === 0 && !fs.existsSync(path.join(t.configDir, 'runtime.json')));
  await t.start();
  const resumed = await until(async () => {
    const f = await forwardsOf(profile.id).catch(() => []);
    const on = f.filter((x) => x.state === 'active').map((x) => x.forward_id).sort();
    return on.join() === [profile.forwards[0].id, profile.forwards[2].id].sort().join() ? f : null;
  }, 30000);
  check('After the restart exactly the forwards that were on before are running', !!resumed && !(await portOpen(REDIS_PORT)) && (await httpGet(API_PORT)) === 'payment-api in payments-dev');
  await api('PUT', '/settings', { restore: false });
  await t.server.stop();
  await t.start();
  await sleep(1500);
  check('Without “resume” everything stays off after the restart', (await forwardsOf(profile.id)).every((f) => f.state === 'stopped') && !(await portOpen(API_PORT)));
  await api('PUT', '/settings', { restore: true });
}

/** Alerts about a forward that stays down and a crashing pod, each one once. */
async function notifications({ notices }, profile) {
  await api('POST', `/profiles/${profile.id}/forwards/${profile.forwards[2].id}/start`);
  await until(async () => (await forwardsOf(profile.id)).some((f) => f.forward_id === profile.forwards[2].id && f.state === 'active'), 20000);
  const scaled = await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 0 });
  check('Scale through the API', scaled.status === 200);
  const alerted = await until(() => /SIT payments: deploy\/ledger-service is down/.test(notices()), 30000);
  check('A forward that stays down is reported', !!alerted, notices().trim().split('\n').pop());
  await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 1 });
  const back = await until(async () => (await httpGet(LEDGER_PORT)) === 'ledger-service in payments-dev', 60000, 500);
  check('When the pod comes back, the forward is up again', !!back);
  check('A short pod switch earlier was not reported', !/payment-api is down/.test(notices()));

  // A favorite in a cluster without a connection comes first. The other one is still watched.
  await api('PUT', '/settings', { favorites: [{ context: UNREACHABLE, namespace: NS }, { context: CONTEXT, namespace: NS }] });
  const crashed = await until(() => /payments-dev: notification-worker keeps crashing/.test(notices()), 20000);
  check('A crashing pod in a favorite is reported, even behind a cluster without a connection', !!crashed, notices().trim().split('\n').pop());
  const linesBefore = notices().split('\n').length;
  await sleep(7000);
  check('The same crash is not repeated over and over', notices().split('\n').length === linesBefore);
  // From here on only the reachable cluster again, so the queries to the other one stop.
  await api('PUT', '/settings', { favorites: [{ context: CONTEXT, namespace: NS }] });
}

/** In read-only mode ocdeck changes nothing in the cluster but keeps reading. */
async function writeProtection() {
  await whileProtected(async () => {
    const blockedDelete = await api('POST', '/pods/delete', { context: CONTEXT, namespace: NS, name: podsOf('redis')[0] });
    const blockedScale = await api('POST', '/workloads/scale', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service', replicas: 3 });
    const blockedRestart = await api('POST', '/workloads/restart', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service' });
    check('Read-only mode blocks delete, scale and restart', [blockedDelete, blockedScale, blockedRestart].every((r) => r.status === 403 && r.body.error.kind === 'protected'));
    check('Read-only mode blocks the terminal too', (await wsResult(shellUrl({ token: TOKEN }))) === 'refused');
    const blockedDebug = await api('POST', '/debug/start', ORDERS_API);
    const blockedLevel = await api('POST', '/loggers', { ...ORDERS_API, logger: 'ROOT', level: 'DEBUG' });
    const blockedExpose = await api('POST', '/loggers/expose', { ...ORDERS_API, target: 'deployment/shipping-api' });
    const blockedConceal = await api('POST', '/loggers/conceal', { ...ORDERS_API, target: 'deployment/shipping-api' });
    check(
      'Read-only mode blocks the debugger, log levels and exposing /loggers',
      [blockedDebug, blockedLevel, blockedExpose, blockedConceal].every((r) => r.status === 403 && r.body.error.kind === 'protected'),
    );
    check('Reading still works in read-only mode', (await get('/pods' + scope())).status === 200);
  });
}

async function restartDeployment() {
  const before = podsOf('ledger-service').join();
  const restarted = await api('POST', '/workloads/restart', { context: CONTEXT, namespace: NS, target: 'deployment/ledger-service' });
  const replaced = await until(() => podsOf('ledger-service').join() !== before, 30000, 500);
  check('Restarting a deployment replaces the pods', restarted.status === 200 && !!replaced);
}

async function terminal() {
  check('The terminal without the token is refused', (await wsResult(shellUrl({ token: 'wrong' }))) === 'refused');
  const shellOut = await new Promise((resolve) => {
    const ws = new WebSocket(shellUrl({ token: TOKEN }));
    ws.binaryType = 'arraybuffer';
    let out = '';
    const done = (v) => (ws.close(), resolve(v));
    const timer = setTimeout(() => done(out), 15000);
    ws.onopen = () => {
      ws.send(JSON.stringify({ t: 'r', c: 100, r: 30 }));
      // The sum is only in the result, not in the echo of the input.
      setTimeout(() => ws.send(JSON.stringify({ t: 'i', d: 'echo ocdeck-$((6*7)); stty size\r' })), 800);
    };
    ws.onmessage = (e) => {
      out += typeof e.data === 'string' ? e.data : Buffer.from(e.data).toString('utf8');
      if (/ocdeck-42/.test(out) && /30 100/.test(out)) (clearTimeout(timer), done(out));
    };
    ws.onerror = () => (clearTimeout(timer), resolve('error: ' + out));
  });
  check('The terminal in the pod runs commands and knows the window size', /ocdeck-42/.test(shellOut) && /30 100/.test(shellOut), shellOut.replace(/\s+/g, ' ').slice(-120));
  check('Closing the terminal ends oc exec', !!(await until(() => ocProcesses(/exec --stdin --tty/) === 0, 5000)));
}

/** Repeated queries show up only once in the command log. */
async function compactLog() {
  for (let i = 0; i < 4; i++) await get('/pods' + scope());
  // If the same query is running right now (the background check of the favorites), the entry counts as
  // running for that long or briefly has a twin. So the count happens once exactly one finished entry is there.
  let podGets = [];
  await until(async () => {
    const log = (await get('/commands')).body.commands;
    podGets = log.filter((c) => c.command === `oc --context=${CONTEXT} get pods --namespace=${NS} -o json` && c.duration_ms !== null);
    return podGets.length === 1 && podGets[0].runs >= 4;
  }, 5000);
  check('Repeated queries show up only once in the log', podGets.length === 1 && podGets[0].runs >= 4, `${podGets.length} entries, ${podGets[0]?.runs}×`);
}

/** Why doesn't the pod run? The broken services in orders-dev, each with its cause. */
async function diagnoses() {
  brokenDemo(1);
  const diagnosisOf = async (app) => {
    const pod = podsOf(app, ORDERS)[0];
    return pod ? (await get('/pod' + ordersScope({ name: pod }))).body?.diagnosis : null;
  };
  const expected = {
    'invoice-service': (d) => d.cause === 'The Secret “invoice-db” is missing.',
    // The cluster doesn't always report the kill at the limit as OOMKilled, sometimes only with exit
    // code 137. Then the diagnosis suspects memory.
    'pdf-renderer': (d) =>
      d.cause === 'Out of memory. The container “app” was killed at its limit of 16Mi (OOMKilled).' ||
      (d.cause === 'The container “app” was killed (exit code 137).' && !!d.hint?.startsWith('Probably out of memory. The cluster kills the container at the limit of 16Mi')),
    'search-indexer': (d) => d.cause === 'The readiness probe (GET /ready on port 8081) fails with connection refused.',
    'audit-log': (d) => d.cause === 'The liveness probe (GET /health on port 8080) fails with connection refused.',
    'mail-relay': (d) => d.cause === 'No node has enough free memory. The pod requests 64Gi of memory.',
    'report-export': (d) => d.cause === 'The image “hashicorp/http-echo:9.9.9” doesn\'t exist.',
  };
  for (const [app, ok] of Object.entries(expected)) {
    let last = null;
    // The pods need a moment to reach their fault.
    const found = await until(async () => ok((last = await diagnosisOf(app)) ?? {}), 90000, 2000);
    check(`Diagnosis: ${app}`, !!found, JSON.stringify(last));
  }
  const ordersWorkloads = (await get('/workloads' + ordersScope())).body.workloads;
  const batchExport = ordersWorkloads.find((w) => w.name === 'batch-export');
  check('Diagnosis without a pod: the quota prevents it', batchExport?.problem?.cause === 'The namespace\'s quota “no-besteffort” blocks new pods.', JSON.stringify(batchExport?.problem));
  check('Running services have no diagnosis', ordersWorkloads.find((w) => w.name === 'orders-api')?.problem === null);
  brokenDemo(0);
}

/** Log in calls oc login --web with the address of the cluster. Checked with an `oc` that records the call. */
async function login(t) {
  await t.server.stop();
  const fakeLog = path.join(t.work, 'login-args.log');
  const fakeOc = path.join(t.work, 'oc-wrapper.sh');
  fs.writeFileSync(fakeOc, `#!/bin/sh\ncase "$*" in *"login --web"*) echo "$*" > "${fakeLog}"; exit 0;; esac\nexec "${OC}" "$@"\n`, { mode: 0o755 });
  await t.start(fakeOc);
  const loginRes = await api('POST', '/login', { context: CONTEXT });
  const loginArgs = fs.existsSync(fakeLog) ? fs.readFileSync(fakeLog, 'utf8').trim() : '';
  check('Log in calls oc login --web for the cluster', loginRes.status === 200 && /^login --web --server=https:\/\/127\.0\.0\.1:\d+$/.test(loginArgs), loginArgs);
}

/** ocdeck up starts an ocdeck in the background itself when needed. If one of another version runs there, it refuses. */
async function background({ work, configDir, server }, profile) {
  // The ocdeck in the background should start the profile. The test's ocdeck makes way for it, ports included.
  await api('POST', `/profiles/${profile.id}/stop`);
  await server.stop();
  daemonDir = path.join(work, 'daemon');
  fs.mkdirSync(daemonDir);
  fs.copyFileSync(path.join(configDir, 'profiles.json'), path.join(daemonDir, 'profiles.json'));
  const dUp = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  check('ocdeck up without a running ocdeck starts one in the background', dUp.status === 0 && (await httpGet(API_PORT)) === 'payment-api in payments-dev', dUp.stdout + dUp.stderr);
  const dStatus = cli(daemonDir, ['status'], PORTS.apiBackground);
  check('The background ocdeck stays after the call', /localhost:18181\s+active/.test(dStatus.stdout), dStatus.stdout);
  // Another version in the background, only faked in runtime.json here. Reading and stopping still
  // work, only up refuses it before it sets anything off.
  const runtimeFile = path.join(daemonDir, 'runtime.json');
  const ownRuntime = fs.readFileSync(runtimeFile, 'utf8');
  fs.writeFileSync(runtimeFile, JSON.stringify({ ...JSON.parse(ownRuntime), version: '0.0.1' }));
  const dOtherStatus = cli(daemonDir, ['status'], PORTS.apiBackground);
  check('ocdeck status shows what it can read, even with another version', /localhost:18181\s+active/.test(dOtherStatus.stdout), dOtherStatus.stdout + dOtherStatus.stderr);
  const dDown = cli(daemonDir, ['down', 'SIT payments'], PORTS.apiBackground);
  const downClean = await until(async () => paymentForwards() === 0, 5000);
  check('ocdeck down stops with another version too', dDown.status === 0 && !!downClean, dDown.stdout + dDown.stderr);
  const dOther = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  const startedAnyway = await until(async () => paymentForwards() > 0, 2000);
  check('With another version running, ocdeck up names the way out and starts nothing', dOther.status !== 0 && /ocdeck 0\.0\.1 running in the background, .*`ocdeck quit`/.test(dOther.stderr) && !startedAnyway, dOther.stderr);
  fs.writeFileSync(runtimeFile, ownRuntime);
  const dUpAgain = cli(daemonDir, ['up', 'SIT payments'], PORTS.apiBackground);
  check('ocdeck up accepts the same version again', dUpAgain.status === 0, dUpAgain.stdout + dUpAgain.stderr);
  const dQuit = cli(daemonDir, ['quit'], PORTS.apiBackground);
  const quitClean = await until(async () => !(await portOpen(API_PORT)) && paymentForwards() === 0, 5000);
  check('ocdeck quit ends it along with its forwards', dQuit.status === 0 && !!quitClean, dQuit.stdout + dQuit.stderr);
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
