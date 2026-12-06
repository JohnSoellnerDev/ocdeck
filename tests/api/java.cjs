// Was ocdeck an einem laufenden Java-Dienst tut, Abschnitte von api.cjs: Log-Level über Spring Boot
// Actuator samt der Freigabe von /loggers, und der Debugger im Pod.
'use strict';

const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { CONTEXT, ENV, OC, check, oc, ocProcesses, until } = require('../harness.cjs');
const { fakeIde, silentListener } = require('../ide.cjs');
const { ORDERS, ORDERS_API, api, get, ordersScope, podsOf, scope, whileProtected } = require('./common.cjs');

const ordersDeploy = () => JSON.parse(oc('get', 'deploy/orders-api', '-n', ORDERS, '-o', 'json'));
/** Die Variablen von orders-api als Text: Dort steht der Agent für den Debugger, solange er drin ist. */
const agentEnv = () => JSON.stringify(ordersDeploy().spec.template.spec.containers[0].env || []);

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

module.exports = { logLevels, debugging, debugLeavesEnvFrom };
