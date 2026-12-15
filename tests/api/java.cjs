// What ocdeck does with a running Java service, sections of api.cjs. Log levels through Spring Boot
// Actuator including exposing /loggers, and the debugger in the pod.
'use strict';

const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { CONTEXT, ENV, OC, check, oc, ocProcesses, until } = require('../harness.cjs');
const { fakeIde, silentListener } = require('../ide.cjs');
const { ORDERS, ORDERS_API, api, get, ordersScope, podsOf, scope, whileProtected } = require('./common.cjs');

const ordersDeploy = () => JSON.parse(oc('get', 'deploy/orders-api', '-n', ORDERS, '-o', 'json'));
/** The variables of orders-api as text. The agent for the debugger is there as long as it is in. */
const agentEnv = () => JSON.stringify(ordersDeploy().spec.template.spec.containers[0].env || []);

/** Log levels at runtime through the actuator, plus exposing /loggers where the service doesn't. */
async function logLevels() {
  oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
  const levelList = await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }));
  const loggerNames = (levelList.body?.loggers || []).map((l) => l.name);
  check('Log levels: loggers and groups from the actuator', levelList.status === 200 && levelList.body.pods === 1 && loggerNames[0] === 'ROOT' && levelList.body.loggers.some((l) => l.group && l.name === 'sql'), JSON.stringify(levelList.body).slice(0, 200));
  const setLevel = (logger, level) => api('POST', '/loggers', { ...ORDERS_API, logger, level });
  check('An invalid logger and level are refused', (await setLevel('a/../b', 'DEBUG')).status === 400 && (await setLevel('ROOT', 'LOUD')).status === 400);
  const ordersPod = podsOf('orders-api', ORDERS)[0];
  const debugLines = () => oc('logs', ordersPod, '-n', ORDERS, '--since=8s').includes('INSERT INTO orders');
  check('No DEBUG lines before', !debugLines());
  const setRes = await setLevel('com.example.orders.OrderRepository', 'DEBUG');
  check('Set a log level', setRes.status === 200 && setRes.body.pods === 1 && setRes.body.failed.length === 0, JSON.stringify(setRes.body));
  check('After that the service writes DEBUG lines', !!(await until(debugLines, 10000, 1000)));
  const afterSet = (await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }))).body.loggers;
  check('The level set is in the list', afterSet.find((l) => l.name === 'com.example.orders.OrderRepository')?.configured === 'DEBUG');
  await setLevel('com.example.orders.OrderRepository', null);
  const afterReset = (await get('/loggers' + ordersScope({ target: 'deployment/orders-api' }))).body.loggers;
  check('Reset takes the level out again', afterReset.find((l) => l.name === 'com.example.orders.OrderRepository')?.configured === null);

  // If a service doesn't expose /loggers, ocdeck does it through the environment variable, with a restart.
  const shipping = { ...ORDERS_API, target: 'deployment/shipping-api' };
  const shippingScope = ordersScope({ target: 'deployment/shipping-api' });
  const exposureVar = () =>
    JSON.parse(oc('get', 'deploy/shipping-api', '-n', ORDERS, '-o', 'jsonpath={.spec.template.spec.containers[0].env}') || '[]').find(
      (e) => e.name === 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE',
    )?.value;
  const exposureMark = () => JSON.parse(oc('get', 'deploy/shipping-api', '-n', ORDERS, '-o', 'jsonpath={.metadata.annotations}') || '{}')['ocdeck/exposure-before'];
  const loggersReady = () => until(async () => (await get('/loggers' + shippingScope)).body?.state === 'ready', 240000, 2000);
  const hiddenList = await get('/loggers' + shippingScope);
  check('Without /loggers exposed: state “hidden”', hiddenList.status === 200 && hiddenList.body.state === 'hidden' && hiddenList.body.exposed === false, JSON.stringify(hiddenList.body));
  check('Beforehand ocdeck says that an Ingress leads to the port of the actuator', JSON.stringify(hiddenList.body.outside) === '["Ingress shipping-api"]', JSON.stringify(hiddenList.body.outside));
  const exposeRes = await api('POST', '/loggers/expose', shipping);
  check(
    'Expose keeps the existing endpoints and adds loggers',
    exposeRes.status === 200 && exposureVar() === 'health,info,prometheus,loggers' && exposureMark() === '',
    JSON.stringify(exposeRes.body) + ' ' + exposureVar(),
  );
  const exposedWorkload = (await get('/workloads' + ordersScope())).body.workloads.find((w) => w.name === 'shipping-api');
  check('The workload reports the exposure', exposedWorkload?.loggers_exposed === true);
  check('After the restart the loggers are there', !!(await loggersReady()));
  const shippingPod = podsOf('shipping-api', ORDERS).find((p) => oc('get', 'pod', p, '-n', ORDERS, '-o', 'jsonpath={.spec.containers[0].env}').includes('loggers'));
  const shippingDebug = () => oc('logs', shippingPod, '-n', ORDERS, '--since=8s').includes('INSERT INTO orders');
  const shippingSet = await api('POST', '/loggers', { ...shipping, logger: 'com.example.orders.OrderRepository', level: 'DEBUG' });
  check('The level takes effect in the exposed service', shippingSet.status === 200 && shippingSet.body.failed.length === 0 && !!(await until(shippingDebug, 10000, 1000)), JSON.stringify(shippingSet.body));
  const concealRes = await api('POST', '/loggers/conceal', shipping);
  check('Stop exposing removes the variable and the annotation', concealRes.status === 200 && exposureVar() === undefined && exposureMark() === undefined);
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');
  check('After that /loggers is closed again', (await get('/loggers' + shippingScope)).body.state === 'hidden');
  // If the variable was on the container already, its value comes back.
  oc('set', 'env', 'deploy/shipping-api', '-n', ORDERS, 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE=health,info');
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');
  await api('POST', '/loggers/expose', shipping);
  check('An existing value is extended and remembered', exposureVar() === 'health,info,loggers' && exposureMark() === 'health,info', exposureVar());
  await loggersReady();
  await api('POST', '/loggers/conceal', shipping);
  check('… and written back on stop', exposureVar() === 'health,info' && exposureMark() === undefined, exposureVar());
  oc('set', 'env', 'deploy/shipping-api', '-n', ORDERS, 'MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE-');
  oc('rollout', 'status', 'deploy/shipping-api', '-n', ORDERS, '--timeout=300s');

  const noSpring = await get('/loggers' + scope({ target: 'deployment/ledger-service' }));
  check('Without an actuator a clear message', noSpring.status === 502 && /No Spring Boot Actuator found/.test(noSpring.body.error.message), noSpring.body?.error?.message);
  check('The forwards for it are closed again', !!(await until(() => ocProcesses(/port-forward --namespace=orders-dev/) === 0, 5000)));
}

/**
 * Debugging in the pod. The IDE waits on localhost (IntelliJ: “Listen to remote JVM”), and ocdeck
 * connects it to the agent. The JVM waits for the debugger at startup, so that breakpoints in the
 * startup code hold too.
 */
async function debugging({ configDir }) {
  const originalLiveness = ordersDeploy().spec.template.spec.containers[0].livenessProbe;
  const debugStart = await api('POST', '/debug/start', ORDERS_API);
  const debugPort = debugStart.body?.port;
  const patched = ordersDeploy();
  const debugBefore = JSON.parse(patched.metadata.annotations?.['ocdeck/debug-before'] || '{}');
  check(
    'Debug turns on the agent with suspend=y',
    debugStart.status === 200 && debugPort >= 5005 && debugStart.body.ide === 'waiting' && agentEnv().includes('suspend=y,address=127.0.0.1:5005'),
    JSON.stringify(debugStart.body),
  );
  check(
    '… takes out the liveness probe and remembers it',
    !!originalLiveness && !patched.spec.template.spec.containers[0].livenessProbe && JSON.stringify(debugBefore.livenessProbe) === JSON.stringify(originalLiveness),
    JSON.stringify(debugBefore),
  );
  const debugFwd = async () => (await get('/forwards')).body.forwards.find((f) => f.profile_id === 'debug');
  const ideState = async () => (await get('/debug')).body.sessions[0]?.ide;
  check('The forward is up although the pod is not ready yet', !!(await until(async () => (await debugFwd())?.state === 'active', 240000, 2000)), JSON.stringify(await debugFwd()));
  const waitingPod = (await debugFwd())?.pod;
  const podLog = () => oc('logs', waitingPod, '-n', ORDERS);
  const podReady = () => oc('get', 'pod', waitingPod, '-n', ORDERS, '-o', 'jsonpath={.status.conditions[?(@.type=="Ready")].status}').trim() === 'True';
  await until(() => podLog().includes('Listening for transport dt_socket'), 30000, 1000);
  check('Without a debugger the JVM waits before the app starts', podLog().includes('Listening for transport dt_socket') && !podLog().includes('running on port') && !podReady(), podLog().slice(-300));
  // A program on the port that waits for a debugger itself. ocdeck doesn't connect it.
  const silent = silentListener(debugPort);
  await silent.ready;
  check('A program without the JDWP greeting does not count as an IDE', !!(await until(async () => (await ideState()) === 'foreign', 20000, 500)));
  await silent.close();
  const ide = fakeIde(debugPort);
  await ide.ready;
  try {
    check(
      'ocdeck connects the waiting IDE to the JVM in the pod',
      !!(await until(async () => ide.answered >= 1 && (await ideState()) === 'connected', 40000, 500)),
      `answered=${ide.answered} ide=${await ideState()}`,
    );
    check('With the debugger the app starts', !!(await until(() => podLog().includes('running on port') && podReady(), 60000, 1000)), podLog().slice(-300));
    const ports = JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).debug_ports || {};
    check('The service keeps the port of the IDE', ports[`${CONTEXT}|${ORDERS}|deployment/orders-api`] === debugPort, JSON.stringify(ports));
    // If the IDE ends its session and waits again, ocdeck reconnects it on its own.
    let answered = ide.answered;
    ide.drop();
    check(
      'If the IDE disconnects, ocdeck connects it again',
      !!(await until(async () => ide.answered > answered && ide.open === 1 && (await ideState()) === 'connected', 20000, 300)),
      `answered=${ide.answered}`,
    );
    const debugPod = (await debugFwd())?.pod;
    const podEnv = debugPod ? oc('get', 'pod', debugPod, '-n', ORDERS, '-o', 'jsonpath={.spec.containers[0].env}') : '';
    check('The forward sticks to a pod with the agent', podEnv.includes('-agentlib:jdwp'), debugPod);
    // From another pod, the app answers on the pod address and the agent doesn't.
    const podIp = oc('get', 'pod', debugPod, '-n', ORDERS, '-o', 'jsonpath={.status.podIP}').trim();
    const reach = (port) =>
      spawnSync(OC, ['exec', '-n', 'payments-ext', 'deploy/runner', '--', 'bash', '-c', `timeout 3 bash -c 'exec 3<>/dev/tcp/${podIp}/${port}'`], {
        env: ENV,
      }).status === 0;
    check('The agent listens on 127.0.0.1 only in the pod', reach(8080) && !reach(5005), podIp);
    const ordersListed = (await get('/workloads' + ordersScope())).body.workloads.find((w) => w.name === 'orders-api');
    check('The workload reports the debugger', ordersListed?.debug === true && (await get('/debug')).body.sessions.length === 1);
    const remembered = JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).running || [];
    check('The debug forward is not remembered for the next start', !remembered.some(([p]) => p === 'debug'), JSON.stringify(remembered));
    // If the pod restarts, ocdeck connects the IDE to the new pod without anyone doing anything.
    answered = ide.answered;
    oc('delete', 'pod', debugPod, '-n', ORDERS, '--wait=false');
    check(
      'After a pod restart ocdeck reconnects the IDE on its own',
      !!(await until(async () => ide.answered > answered && (await ideState()) === 'connected' && (await debugFwd())?.pod !== debugPod, 240000, 1000)),
      `answered=${ide.answered} pod=${(await debugFwd())?.pod}`,
    );
    // In read-only mode the session can be disconnected, but the agent can't be taken out.
    const [lockedStop, lockedDisconnect] = await whileProtected(async () => [await api('POST', '/debug/stop', ORDERS_API), await api('POST', '/debug/disconnect', ORDERS_API)]);
    check(
      'In read-only mode, disconnect works and stop does not',
      lockedStop.status === 403 && lockedDisconnect.status === 200 && !!(await until(() => ide.open === 0, 5000, 100)) && agentEnv().includes('jdwp'),
    );
    check('After disconnecting there is no session any more', (await get('/debug')).body.sessions.length === 0);
    answered = ide.answered;
    const reconnected = await api('POST', '/debug/connect', ORDERS_API);
    check(
      'Connect brings the IDE back to the agent, on the same port',
      reconnected.status === 200 && reconnected.body.port === debugPort && !!(await until(async () => ide.answered > answered && (await ideState()) === 'connected', 60000, 1000)),
      `answered=${ide.answered}`,
    );
    const debugStop = await api('POST', '/debug/stop', ORDERS_API);
    check('Stop takes the agent out again and disconnects the IDE', debugStop.status === 200 && !agentEnv().includes('jdwp') && !!(await until(() => ide.open === 0, 5000, 100)));
    check('After that there is no debug session any more', (await get('/debug')).body.sessions.length === 0);
    const restored = ordersDeploy();
    check(
      'Stop restores the liveness probe and removes the annotation',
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

/** If JAVA_TOOL_OPTIONS comes through envFrom, a value of ocdeck's own would hide it, so ocdeck leaves it. */
async function debugLeavesEnvFrom() {
  oc('create', 'configmap', 'jvm-opts', '-n', ORDERS, '--from-literal=JAVA_TOOL_OPTIONS=-Xmx200m');
  const envFromPatch = (op) =>
    oc('patch', 'deploy/orders-api', '-n', ORDERS, '--type=json', '-p',
      JSON.stringify([op === 'add' ? { op, path: '/spec/template/spec/containers/0/envFrom', value: [{ configMapRef: { name: 'jvm-opts' } }] } : { op, path: '/spec/template/spec/containers/0/envFrom' }]));
  try {
    envFromPatch('add');
    oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
    const refused = await api('POST', '/debug/start', ORDERS_API);
    check('Debug does not hide a JAVA_TOOL_OPTIONS from envFrom', refused.status === 400 && /envFrom/.test(refused.body.error.message) && !agentEnv().includes('jdwp'), refused.body?.error?.message);
  } finally {
    envFromPatch('remove');
    oc('delete', 'configmap', 'jvm-opts', '-n', ORDERS);
    oc('rollout', 'status', 'deploy/orders-api', '-n', ORDERS, '--timeout=300s');
  }
}

module.exports = { logLevels, debugging, debugLeavesEnvFrom };
