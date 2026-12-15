// Tests “Run locally” against the practice cluster. Config from the deployment, the env file, run
// configurations for IntelliJ, the step before the start (`ocdeck local`), the app on this machine
// with exactly these values, and redirecting the requests from the cluster, including bringing back.
//
// Usage:  node tests/local.cjs   (after dev/cluster-up.sh and a build. Needs java.)

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { CONTEXT, OC, PORTS, check, client, httpGet, oc, ocProcesses, parseEnv, portOpen, run, sleep, startOcdeck, until, workDir } = require('./harness.cjs');
const { appSource, createProject, fromCluster, localMark, prepareStep, startApp } = require('./checkout.cjs');

const PORT = PORTS.local;
const NS = 'orders-dev';
// The app runs locally on other ports than in the pod (8080/8081 are in use on some machines).
const APP_PORT = 18380;
const MGMT_PORT = 18381;
/** How long without the local app before ocdeck brings the service back (10 minutes in normal use). */
const GONE_SECS = 20;
/**
 * A variable that holds a value from a Secret through `$(…)`. It is on the deployment only during the
 * test and not in dev/orders.yaml. That way the test also runs on a practice cluster that
 * dev/cluster-up.sh created earlier, and the other tests see checkout-api as described there.
 */
const SECRET_INSIDE = 'DB_LOGIN';

const { api, get, whileProtected } = client(PORT);
const deploy = (name) => JSON.parse(oc('get', `deploy/${name}`, '-n', NS, '-o', 'json'));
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
/** The spec without the fields the cluster sets itself on every change. */
const spec = (name) => JSON.stringify(deploy(name).spec.template.spec);
const ordersForwards = () => ocProcesses(/port-forward --namespace=orders-dev/);

const ref = { context: CONTEXT, namespace: NS, target: 'deployment/checkout-api' };
/** The test's ocdeck. It is restarted once. */
let server = null;

async function cleanup() {
  // Bring back whatever the test redirected in the cluster, no matter what.
  for (const name of ['checkout-api', 'kitchen-worker']) {
    try {
      if (localMark(name)) await api('POST', '/local/restore', { context: CONTEXT, namespace: NS, target: `deployment/${name}` });
    } catch {
      // Without a server or a cluster only the message is left.
    }
  }
  // Quit ocdeck first, then scale down. When it quits, ocdeck brings back what is still redirected and
  // sets kitchen-worker back to one pod.
  await server?.stop();
  try {
    oc('scale', '-n', NS, '--replicas=0', 'deploy/checkout-api', 'deploy/kitchen-worker');
  } catch {
    // The cluster can't be reached then anyway.
  }
  // On its own, so the variable doesn't stay even if scaling fails.
  try {
    oc('set', 'env', '-n', NS, 'deploy/checkout-api', `${SECRET_INSIDE}-`);
  } catch {
    // Without a cluster or a deployment the variable isn't left behind either.
  }
}

run(
  async () => {
    const work = workDir('local');
    const configDir = path.join(work, 'config');
    const startServer = () => startOcdeck({ port: PORT, configDir, env: { OCDECK_LOCAL_GONE_SECS: String(GONE_SECS) } });
    server = await startServer();
    const ports = { 8080: APP_PORT, 8081: MGMT_PORT };
    let app = null;
    const stopApp = () => app?.stop('SIGKILL');

    // `oc set env` appends it at the end, after DB_PASSWORD. `$(…)` only knows variables that come before.
    // Before scaling up already, so that it stays at one rollout.
    oc('set', 'env', '-n', NS, 'deploy/checkout-api', `${SECRET_INSIDE}=checkout/$(DB_PASSWORD)`);
    // The two demo services run only during the tests (see dev/orders.yaml).
    oc('scale', '-n', NS, '--replicas=1', 'deploy/checkout-api', 'deploy/kitchen-worker');
    for (const d of ['checkout-api', 'kitchen-worker', 'shipping-api', 'orders-api']) oc('rollout', 'status', `deploy/${d}`, '-n', NS, '--timeout=300s');
    const original = spec('checkout-api');
    const user = (await get(`/whoami?context=${CONTEXT}`)).body.user;

    // --- Preview: what ocdeck takes over ---
    const pv = await api('POST', '/local/preview', { ...ref, ports });
    const v = (name) => pv.body?.vars.find((x) => x.name === name);
    check('Preview with an ID from the name of the service', pv.status === 200 && pv.body.id === 'checkout-api', JSON.stringify(pv.body).slice(0, 300));
    check(
      'Values from the ConfigMap, envFrom and the pod',
      v('PRICE_LABEL')?.value === 'Price in EUR' && v('CURRENCY')?.value === 'EUR' && v('POD_NAMESPACE')?.value === 'orders-dev' && v('TEAM')?.value === 'checkout',
      JSON.stringify([v('PRICE_LABEL'), v('TEAM')]),
    );
    check('Values from Secrets are hidden in the preview', v('DB_PASSWORD')?.secret === true && v('DB_PASSWORD').value === '••••••');
    check(
      '… also in a variable that holds one of them through $(…)',
      v(SECRET_INSIDE)?.secret === true && v(SECRET_INSIDE).value === '••••••' && v(SECRET_INSIDE).origin.kind === 'workload',
      JSON.stringify(v(SECRET_INSIDE)),
    );
    check(
      'Every variable names its origin',
      JSON.stringify([v('DB_PASSWORD')?.origin, v('CURRENCY')?.origin, v('PRICE_LABEL')?.origin, v('TEAM')?.origin, v('SERVER_PORT')?.origin.kind]) ===
        JSON.stringify([{ kind: 'secret', name: 'checkout-api-secrets' }, { kind: 'config_map', name: 'checkout-api-env' }, { kind: 'workload' }, { kind: 'pod' }, 'ocdeck']),
      JSON.stringify([v('DB_PASSWORD'), v('CURRENCY'), v('PRICE_LABEL'), v('TEAM'), v('SERVER_PORT')]),
    );
    const shipping = pv.body.links.find((l) => l.service === 'shipping-api');
    const orders = pv.body.links.find((l) => l.service === 'orders-api');
    check(
      'Addresses of other services point to local forwards',
      shipping?.port === 80 && v('SHIPPING_URL')?.value === `http://localhost:${shipping.local_port}/` && orders?.port === 8080 && v('ORDERS_URL')?.value === `http://localhost:${orders.local_port}/`,
      JSON.stringify(pv.body.links),
    );
    check('Every forward names the variables that use it', shipping?.vars.join() === 'SHIPPING_URL' && orders?.vars.join() === 'ORDERS_URL', JSON.stringify(pv.body.links));
    check('-D options from JAVA_TOOL_OPTIONS and the command', v('JAVA_TOOL_OPTIONS')?.value === '-Dcheckout.tool=on -Dcheckout.mode=cluster', v('JAVA_TOOL_OPTIONS')?.value);
    check('Arguments of the pod as Spring properties', JSON.parse(v('SPRING_APPLICATION_JSON')?.value || '{}')['spring.profiles.active'] === 'dev');
    check('The ports of the app are elsewhere locally', v('SERVER_PORT')?.value === String(APP_PORT) && v('MANAGEMENT_SERVER_PORT')?.value === String(MGMT_PORT));
    check(
      'Paths point to the copies of the files from the pod',
      v('CONFIG_FILE')?.value.endsWith('/local/checkout-api/files/config/application.properties') && v('KEYSTORE')?.value.endsWith('/local/checkout-api/files/etc/checkout/keys/store.p12'),
      v('CONFIG_FILE')?.value,
    );
    check(
      'A path to a file ocdeck doesn\'t have is dropped, with a reason',
      !v('SERVER_SSL_TRUST_STORE') &&
        pv.body.skipped.some((s) => s.name === 'SERVER_SSL_TRUST_STORE' && s.reason === 'file /etc/checkout/keys/truststore.p12 is missing on this machine'),
      JSON.stringify(pv.body.skipped),
    );
    check(
      '… in a Spring config the line is commented out, and the note belongs to the file',
      pv.body.notes.some((n) => n.about === '/config/application.properties' && n.text.includes('/etc/checkout/keys/truststore.p12')),
      JSON.stringify(pv.body.notes),
    );
    check(
      'Adjusted values show the value in the pod',
      v('SHIPPING_URL')?.pod_value === 'http://shipping-api/' &&
        v('ORDERS_URL')?.pod_value === 'http://orders-api.orders-dev.svc.cluster.local:8080/' &&
        v('JAVA_TOOL_OPTIONS')?.pod_value === '-Dcheckout.tool=on -XX:+UseG1GC' &&
        v('MANAGEMENT_SERVER_PORT')?.pod_value === '8081' &&
        v('SERVER_PORT')?.changed && v('SERVER_PORT').pod_value === undefined &&
        v('CURRENCY')?.pod_value === undefined,
      JSON.stringify([v('SHIPPING_URL'), v('ORDERS_URL'), v('JAVA_TOOL_OPTIONS'), v('SERVER_PORT'), v('MANAGEMENT_SERVER_PORT')]),
    );
    const { dir, files_dir: files } = pv.body;
    check(
      'The preview names the folder of the run and the folder of the copies in it',
      dir.path.endsWith('/local/checkout-api') && files.path === `${dir.path}/files` && v('KEYSTORE')?.value.startsWith(files.path),
      JSON.stringify([dir, files]),
    );
    check(
      '… also short for display, with ~ for the home folder',
      files.short.endsWith('/local/checkout-api/files') && (files.short === files.path || (files.short.startsWith('~/') && files.path.startsWith(os.homedir()))),
      files.short,
    );
    check('Relative paths stay as they are', v('SSL_RELATIVE')?.value === 'file:ssl/certificate.p12' && !v('SSL_RELATIVE').changed);
    check('classpath: is not a path and stays as it is', v('SSL_CLASSPATH')?.value === 'classpath:/etc/checkout/keys/store.p12' && !v('SSL_CLASSPATH').changed, JSON.stringify(v('SSL_CLASSPATH')));
    check(
      'Ports of the app with names',
      JSON.stringify(pv.body.ports.map((p) => [p.port, p.name, p.local])) === JSON.stringify([[8080, 'http', APP_PORT], [8081, 'management', MGMT_PORT]]),
      JSON.stringify(pv.body.ports),
    );
    check(
      'Files from ConfigMap and Secret volumes',
      JSON.stringify(pv.body.files.map((f) => f.pod_path).sort()) === JSON.stringify(['/app/Main.java', '/config/application.properties', '/etc/checkout/keys/store.p12']),
      JSON.stringify(pv.body.files),
    );

    // --- A Maven project as in IntelliJ ---
    const project = path.join(work, 'checkout');
    createProject(project);
    const found = await get('/local/project?' + new URLSearchParams({ path: project, name: 'checkout-api' }));
    check('Main class and Maven module found', found.body?.main_class === 'com.example.checkout.CheckoutApplication' && found.body.module === 'checkout-api', JSON.stringify(found.body));
    check('A relative project path is refused', (await get('/local/project?path=project&name=x')).status === 400);

    // --- Setup: run configurations and env file ---
    const setup = await api('POST', '/local/setup', { ...ref, project, intercept: false, ports });
    check('Setup writes two run configurations', setup.status === 200 && setup.body.written.length === 2, JSON.stringify(setup.body));
    const envFile = setup.body.env_file;
    const appXml = fs.readFileSync(path.join(project, '.run/ocdeck-checkout-api.run.xml'), 'utf8');
    check(
      'The Application configuration reads the env file and builds first',
      appXml.includes(`<option value="${envFile}" />`) &&
        appXml.includes('name="MAIN_CLASS_NAME" value="com.example.checkout.CheckoutApplication"') &&
        appXml.includes('<module name="checkout-api" />') &&
        appXml.indexOf('name="Make"') < appXml.indexOf('RunConfigurationTask'),
    );
    const prepare = prepareStep(project);
    const { script } = prepare;
    check('Before the start it calls ocdeck local', script.endsWith(" local 'checkout-api'") && script.includes(`--config-dir '${configDir}'`) && script.includes(`--oc '${OC}'`), script);
    const gitStatus = execFileSync('git', ['-C', project, 'status', '--porcelain', '--untracked-files=all'], { encoding: 'utf8' });
    check('Git ignores the run configurations', !gitStatus.includes('.run/') && gitStatus.includes('pom.xml'), gitStatus);
    const envValues = parseEnv(fs.readFileSync(envFile, 'utf8'));
    check(
      'Only you can read the env file, and it has the real Secret',
      (fs.statSync(envFile).mode & 0o777) === 0o600 && envValues.DB_PASSWORD === 's3cr#t "quoted"',
      `${(fs.statSync(envFile).mode & 0o777).toString(8)} ${envValues.DB_PASSWORD}`,
    );
    check('… also where it is inside another variable', envValues[SECRET_INSIDE] === 'checkout/s3cr#t "quoted"', envValues[SECRET_INSIDE]);
    const filesDir = path.join(configDir, 'local/checkout-api/files');
    const props = fs.readFileSync(path.join(filesDir, 'config/application.properties'), 'utf8');
    check(
      'A line with a file ocdeck doesn\'t have is commented out',
      props.includes('# ocdeck: file missing on this machine: payments.trust=/etc/checkout/keys/truststore.p12'),
      props,
    );
    check(
      'Addresses and paths are rewritten in the files from the pod',
      props.includes(`shipping.url=http://localhost:${shipping.local_port}/`) && props.includes(`payments.store=${filesDir}/etc/checkout/keys/store.p12`),
      props,
    );

    // --- The step before the start, as IntelliJ runs it ---
    const pre = prepare.run();
    check(
      'Before the start: exit code 0, forwards are up',
      pre.status === 0 && /shipping-api:80 -> localhost:\d+\s+active/.test(pre.stdout) && /orders-api:8080 -> localhost:\d+\s+active/.test(pre.stdout),
      pre.stdout + pre.stderr,
    );
    check('shipping-api answers through the forward', (await httpGet(shipping.local_port)) === 'shipping-api');
    check('The forwards are not remembered for the next start', !JSON.parse(fs.readFileSync(path.join(configDir, 'settings.json'), 'utf8')).running.some(([p]) => p === 'local'));

    // --- The app on this machine, with the values from the env file ---
    const mainJava = appSource(work);
    app = startApp(mainJava, envFile);
    check('The app starts locally on the port from the env file', !!(await until(() => portOpen(APP_PORT), 90000, 500)), app.log.slice(-300));
    const local = (route) => httpGet(APP_PORT, route);
    check(
      'It has the values from the ConfigMap, the Secret and the pod',
      (await local('/env/PRICE_LABEL')) === 'Price in EUR' && (await local('/env/DB_PASSWORD')) === 's3cr#t "quoted"' && (await local('/env/POD_NAMESPACE')) === 'orders-dev',
    );
    check('The commented-out line does not apply', (await local('/setting/payments.trust')) === 'null');
    check('It has the -D options', (await local('/prop/checkout.tool')) === 'on' && (await local('/prop/checkout.mode')) === 'cluster');
    check(
      'It reads the files from the pod',
      (await local('/setting/payments.store')) === `${filesDir}/etc/checkout/keys/store.p12` && (await local('/file/KEYSTORE')) === 'Keystore contents',
    );
    check(
      'It reaches the other services in the cluster',
      (await local('/fetch/SHIPPING_URL')) === 'shipping-api' && (await local('/fetch/ORDERS_URL')) === 'orders-api',
      await local('/fetch/SHIPPING_URL'),
    );
    check('Its actuator is on the local management port', (await httpGet(MGMT_PORT, '/actuator/health'))?.includes('UP'));

    // --- Redirect: requests from the cluster go to the app on this machine ---
    const before = pods('checkout-api').map((p) => p.metadata.name);
    await api('POST', '/local/setup', { ...ref, project, intercept: true, ports });
    const pre2 = prepare.run();
    check('ocdeck local redirects', pre2.status === 0 && pre2.stdout.includes('Requests from the cluster come to you'), pre2.stdout + pre2.stderr);
    const saved = JSON.parse(localMark('checkout-api') || '{}');
    check('The deployment says who redirected it', saved.user === user && saved.ports?.join() === '8080,8081', JSON.stringify(saved));
    check('The ConfigMap with the relay is in the namespace', hasConfigMap('ocdeck-relay-checkout-api'));
    check('Requests from the cluster reach the app on this machine', !!(await until(() => fromCluster('/').answer === 'checkout-local', 240000, 2000)), JSON.stringify(fromCluster('/')));
    // The old pod that is shutting down must be gone too. Otherwise it still gets requests, and the
    // demo app aborts them when it ends (it has no graceful shutdown like Spring Boot).
    const relay = await until(() => {
      const all = JSON.parse(oc('get', 'pods', '-n', NS, '-l', 'app=checkout-api', '-o', 'json')).items;
      return all.length === 1 && ready(all[0]) && !before.includes(all[0].metadata.name) ? all[0] : null;
    }, 90000, 1000);
    check('The old pod is gone and the new one with the relay is ready', !!relay && relay.spec.containers[0].command.includes('OcdeckRelay'));
    const relayEnv = relay?.spec.containers[0].env ?? [];
    // The cluster stores an empty value without `value`. That the pod runs at all with the app's -XX:+UseG1GC shows it too.
    const relayTool = relayEnv.find((e) => e.name === 'JAVA_TOOL_OPTIONS');
    check('The relay does not inherit the JVM options of the app', !!relayTool && !relayTool.value && !relayTool.valueFrom, JSON.stringify(relayTool));
    check('Several paths get through', fromCluster('/env/APP_NAME').answer === 'checkout-local' && fromCluster('/env/SERVER_PORT').answer === String(APP_PORT));
    const runOf = async () => (await get('/local')).body.runs.find((r) => r.id === 'checkout-api');
    check('ocdeck reports the redirect as active', !!(await until(async () => (await runOf())?.redirect?.phase === 'active', 20000, 500)), JSON.stringify(await runOf()));
    const listed = (await get(`/workloads?context=${CONTEXT}&namespace=${NS}`)).body.workloads.find((w) => w.name === 'checkout-api');
    check('The list of workloads names the redirect', listed?.local?.user === user && listed.local.stopped_only === false, JSON.stringify(listed?.local));
    const debugRefused = await api('POST', '/debug/start', ref);
    check('Debug is blocked during the redirect', debugRefused.status === 400 && /running on a machine right now/.test(debugRefused.body.error.message));
    const pre3 = prepare.run();
    check('A second start changes nothing in the cluster', pre3.status === 0 && pods('checkout-api').map((p) => p.metadata.name).join() === relay?.metadata.name);

    // Restart the app, like with Stop and Run in IntelliJ.
    await stopApp();
    check('Without the app the pod is not ready', !!(await until(() => pods('checkout-api').every((p) => !ready(p)), 30000, 1000)));
    check('ocdeck sees that the app is missing', !!(await until(async () => (await runOf())?.redirect?.phase === 'waiting', 15000, 500)));
    app = startApp(mainJava, envFile);
    check('When the app is back, the requests get through again', !!(await until(() => fromCluster('/').answer === 'checkout-local', 120000, 2000)));

    check('… and ocdeck sees it', !!(await until(async () => (await runOf())?.redirect?.phase === 'active', 15000, 500)));

    // --- Without the app, ocdeck brings the service back after the delay ---
    await stopApp();
    const gone = Date.now();
    check('After the delay the service runs in the cluster again', !!(await until(() => !localMark('checkout-api'), (GONE_SECS + 60) * 1000, 2000)));
    // The delay counts from the app's last sign of life (probe every 2 s, a look every 3 s), not from when it ended.
    check('… not before the delay', Date.now() - gone >= GONE_SECS * 1000 - 6000, `${Date.now() - gone} ms`);
    check('… with command, probes and volumes as before', spec('checkout-api') === original);
    check('… without the ConfigMap of the relay', !!(await until(() => !hasConfigMap('ocdeck-relay-checkout-api'), 20000, 1000)));
    check('… and ocdeck shows it', (await runOf())?.redirect === null);
    check('After that the pod in the cluster answers again', !!(await until(() => fromCluster('/').answer === 'checkout-api', 240000, 2000)));

    // --- Back to the cluster with the button ---
    app = startApp(mainJava, envFile);
    await until(() => portOpen(APP_PORT), 90000, 500);
    const again = await api('POST', '/local/checkout-api/prepare');
    check('Redirect again', again.status === 200 && !!again.body.redirect, JSON.stringify(again.body).slice(0, 300));
    check('… gets through', !!(await until(() => fromCluster('/').answer === 'checkout-local', 240000, 2000)));
    // While switching back the app stays reachable. Every request gets an answer, from the machine or from the pod.
    let gaps = 0;
    let calls = 0;
    let probing = true;
    const failures = [];
    const prober = (async () => {
      while (probing) {
        const { answer, error } = fromCluster();
        calls += 1;
        if (answer !== 'checkout-local' && answer !== 'checkout-api') {
          gaps += 1;
          failures.push(`${new Date().toISOString()} ${(error ?? answer).slice(0, 160)}`);
        }
        await sleep(500);
      }
    })();
    const back = await api('POST', '/local/checkout-api/back');
    check('“Back to the cluster” restores everything', back.status === 200 && !localMark('checkout-api') && spec('checkout-api') === original);
    check('… first the service switches and the tunnel stays open', (await runOf())?.redirect?.returning_ms > 0, JSON.stringify((await runOf())?.redirect));
    check('… until the pod of the app is ready', !!(await until(async () => (await runOf())?.redirect === null, 240000, 1000)) && fromCluster('/').answer === 'checkout-api');
    probing = false;
    await prober;
    // At most one request without an answer. An ordinary rollout of the service without ocdeck loses that
    // much in the practice cluster too (measured: 1 of about 70, “Connection refused” while the endpoints switch).
    check('Switching back has no gap (like an ordinary rollout)', gaps <= 1 && calls > 3, `${gaps} of ${calls} requests without an answer: ${failures.join(' | ')}`);
    check('The forwards to the services stay open meanwhile', (await httpGet(shipping.local_port)) === 'shipping-api');
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- When ocdeck quits ---
    await api('POST', '/local/checkout-api/prepare');
    check('Redirected before quitting', !!localMark('checkout-api'));
    await server.stop();
    check('When it quits, ocdeck brings the service back', !localMark('checkout-api') && spec('checkout-api') === original && !hasConfigMap('ocdeck-relay-checkout-api'));
    check('… and closes the forwards', ordersForwards() === 0);
    server = await startServer();
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- Someone else brings it back ---
    await api('POST', '/local/checkout-api/prepare');
    await until(() => !!localMark('checkout-api'), 10000, 500);
    const restored = await api('POST', '/local/restore', ref);
    check('“Bring back” works for every service with a redirect', restored.status === 200 && !localMark('checkout-api') && spec('checkout-api') === original);
    await stopApp();
    await until(() => pods('checkout-api').length === 1 && ready(pods('checkout-api')[0]), 240000, 2000);

    // --- Without ports: only stop the pods ---
    const worker = { context: CONTEXT, namespace: NS, target: 'deployment/kitchen-worker' };
    const ws = await api('POST', '/local/setup', { ...worker, intercept: true });
    const wp = await api('POST', `/local/${ws.body.id}/prepare`);
    check('A service without ports goes to 0 pods', wp.status === 200 && wp.body.redirect?.stopped_only === true && deploy('kitchen-worker').spec.replicas === 0, JSON.stringify(wp.body).slice(0, 300));
    const wl = (await get(`/workloads?context=${CONTEXT}&namespace=${NS}`)).body.workloads.find((w) => w.name === 'kitchen-worker');
    check('… and the list says so', wl?.local?.stopped_only === true);
    await api('POST', `/local/${ws.body.id}/back`);
    check('Back: one pod again', deploy('kitchen-worker').spec.replicas === 1 && !localMark('kitchen-worker'));

    // --- Read-only mode ---
    await whileProtected(async () => {
      const refused = await api('POST', '/local/setup', { ...ref, project, intercept: true, ports });
      check('A read-only cluster is not redirected', refused.status === 403);
      const plain = await api('POST', '/local/setup', { ...ref, project, intercept: false, ports });
      check('Run locally still works there', plain.status === 200);
    });

    // --- Remove ---
    const removed = await api('DELETE', '/local/checkout-api');
    check(
      'Remove deletes the run configurations and the env file',
      removed.status === 200 && !fs.existsSync(path.join(project, '.run/ocdeck-checkout-api.run.xml')) && !fs.existsSync(envFile) && !(await get('/local')).body.setups['checkout-api'],
    );
    await api('DELETE', `/local/${ws.body.id}`);
    check('After that no forwards run any more', !!(await until(() => ordersForwards() === 0, 10000, 300)));
  },
  cleanup,
);
