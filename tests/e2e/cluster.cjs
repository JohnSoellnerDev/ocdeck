// The cluster browser, sections of e2e.cjs. Namespaces and pods, pod details and logs, config and
// compare, scale and restart, the terminal, the diagnosis of broken services, log levels and the
// debugger.
'use strict';

const { brokenDemo, check, oc, ocProcesses, until } = require('../harness.cjs');
const { fakeIde } = require('../ide.cjs');
const { checkVisible } = require('./page.cjs');

async function browseCluster({ page, button, openCluster, shot }) {
  await openCluster();
  await button('payments-dev').click();
  await page.locator('[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
  const podRows = await page.locator('[data-pod]').count();
  check('Pods of payments-dev are listed', podRows >= 5, `${podRows} rows`);
  const crash = page.locator('[data-pod^="notification-worker-"] .status');
  await until(async () => /CrashLoopBackOff|Error/.test(await crash.innerText()), 60000, 1000);
  const crashText = await crash.innerText();
  check('A crashing pod is marked red', /CrashLoopBackOff|Error/.test(crashText) && (await crash.getAttribute('class')).includes('err'), crashText);
  await page.getByLabel('Search namespaces').fill('test');
  check('The namespace search filters', (await page.locator('.nsrow').count()) === 1);
  await page.getByLabel('Search namespaces').fill('');
  await page.locator('.nsrow', { hasText: 'payments-dev' }).hover();
  await page.locator('.nsrow', { hasText: 'payments-dev' }).getByRole('button', { name: 'Add to favorites' }).click();
  const favFirst = await until(async () => (await page.locator('.nsrow').first().innerText()).trim() === 'payments-dev', 5000);
  check('Favorites are at the top', !!favFirst);
  await shot('02-pods');
}

/** Pods grouped by service, the details of a crashing pod, and logs, including those of the previous run. */
async function podsAndLogs({ page, button, openCluster, group, panel, shot }) {
  await openCluster();
  await button('payments-dev').click();
  await page.getByRole('tab', { name: /Pods/ }).click();
  await group('payment-api').waitFor({ timeout: 15000 });
  await until(async () => /2\/2/.test(await group('payment-api').innerText()), 60000, 500);
  check('Pods are grouped by service', /payment-api\s*2\/2/.test((await group('payment-api').innerText()).replace(/\n/g, ' ')));
  await page.locator('[data-pod^="notification-worker-"]').click();
  await checkVisible('Pod details name the end of the last run', 10000, panel.getByText('Last: Error, exit code 1'));
  check('Pod details show the events', (await panel.getByText('BackOff').count()) > 0);
  await shot('10-pod-details');

  await panel.getByRole('button', { name: 'Previous run' }).click();
  const logview = page.locator('.logview');
  // Right after a crash the cluster doesn't deliver the old logs for a few seconds
  // ("unable to retrieve container logs"). Then ask again later.
  const previousShown = await until(async () => {
    if ((await logview.getByText('SMTP_HOST is not set').count()) > 0) return true;
    if ((await logview.getByText('unable to retrieve container logs').count()) === 0) return false;
    await button('Back to the live logs').click();
    await page.getByRole('tab', { name: /Pods/ }).click();
    await page.locator('[data-pod^="notification-worker-"]').click();
    await panel.getByRole('button', { name: 'Previous run' }).click();
    return false;
  }, 60000, 4000);
  if (!previousShown) await logview.getByText('SMTP_HOST is not set').first().waitFor({ timeout: 1000 });
  check('Logs of the previous run', (await page.locator('.chipnote').count()) === 1);
  await button('Back to the live logs').click();
  await page.getByLabel('Select pods').selectOption('all');
  await checkVisible('Live logs of all pods in one view', 15000, logview.getByText('Ready to accept connections').first(), logview.getByText('server is listening').first());
  await page.waitForTimeout(500);
  // The full timestamp is compared. The time shown on its own jumps back across midnight.
  const stamps = await logview.locator('.lt').evaluateAll((els) => els.map((e) => ({ at: e.dataset.t, shown: e.textContent })));
  const times = stamps.map((s) => s.at);
  const disorder = times.findIndex((t, i) => !t || (i > 0 && times[i - 1] > t));
  check('Lines are in time order', times.length > 3 && disorder === -1, `${times.length} lines, break at ${disorder}: ${times[disorder - 1]} > ${times[disorder]}`);
  const otherDay = (iso) => new Date(iso).toDateString() !== new Date().toDateString();
  const wrongDay = stamps.find((s) => /^\d\d\/\d\d /.test(s.shown) !== otherDay(s.at));
  check('Lines from another day show the date', !wrongDay, JSON.stringify(wrongDay));
  await page.getByLabel('Filter logs').fill('Ready to accept');
  const filtered = await logview.locator('.ll').allInnerTexts();
  check('The filter shows matching lines only', filtered.length >= 1 && filtered.every((l) => l.includes('Ready to accept')), filtered.length + ' lines');
  await page.getByLabel('Filter logs').fill('');
  await shot('11-logs');
  // From here the broken services may start. By the time of the diagnosis they have reached their fault.
  brokenDemo(1);
}

/** ConfigMaps and Secrets of the namespace, then the comparison with payments-test. */
async function configAndCompare({ page, button, shot }) {
  await page.getByRole('tab', { name: 'Config' }).click();
  await page.locator('[data-config="payment-api-config"] .chead').click();
  check('The ConfigMap shows its values', /LOG_LEVEL\s*DEBUG/.test((await page.locator('[data-config="payment-api-config"]').innerText()).replace(/\n/g, ' ')));
  const secretBox = page.locator('[data-secret="postgres-credentials"]');
  await secretBox.locator('.chead').click();
  check('Secret values are hidden at first', !(await secretBox.innerText()).includes('practice-password'));
  await button('Show password').click();
  await secretBox.getByText('practice-password').waitFor({ timeout: 5000 });
  await button('Hide password').click();
  check('A Secret value can be shown and hidden again', !(await secretBox.innerText()).includes('practice-password'));

  await page.getByRole('tab', { name: 'Compare' }).click();
  await page.locator('[data-compare="payment-api"]').waitFor({ timeout: 15000 });
  check('Compare suggests the counterpart', (await page.getByLabel('Namespace to compare with').inputValue()) === 'payments-test');
  const rowClass = async (name) => (await page.locator(`[data-compare="${name}"]`).getAttribute('class')) || '';
  check('The same version is not marked, a missing service is', !(await rowClass('payment-api')).includes('diff') && (await rowClass('redis')).includes('diff'));
  const cmpConfig = page.locator('[data-compare-config="payment-api-config"]');
  await cmpConfig.locator('.chead').click();
  const cmpText = (await cmpConfig.innerText()).replace(/\s+/g, ' ');
  check('ConfigMap differences are side by side', /2 different/.test(cmpText) && /LOG_LEVEL DEBUG INFO/.test(cmpText) && /FEATURE_INSTANT_PAYMENTS true missing/.test(cmpText), cmpText);
  await shot('12-compare');
}

/** Scale, restart and delete a pod. */
async function workloadActions({ page, group, panel }) {
  await page.getByRole('tab', { name: /Pods/ }).click();
  const ledgerPods = page.locator('[data-pod^="ledger-service-"]');
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'One more pod' }).click();
  await group('ledger-service').getByRole('button', { name: 'Scale to 2' }).click();
  check('Scale through the UI', !!(await until(async () => (await ledgerPods.count()) === 2, 30000)));
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'One fewer pod' }).click();
  await group('ledger-service').getByRole('button', { name: 'Scale to 1' }).click();
  await until(async () => (await ledgerPods.count()) === 1 && /1\/1/.test(await group('ledger-service').innerText()), 60000, 500);
  const ledgerBefore = await ledgerPods.first().getAttribute('data-pod');
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'Restart', exact: true }).click();
  await group('ledger-service').getByRole('button', { name: 'Restart?' }).click();
  check('Restart through the UI replaces the pod', !!(await until(async () => (await page.locator(`[data-pod="${ledgerBefore}"]`).count()) === 0, 60000, 500)));

  const victim = await page.locator('[data-pod^="payment-api-"]').first().getAttribute('data-pod');
  await page.locator(`[data-pod="${victim}"]`).click();
  await panel.getByRole('button', { name: 'Delete pod' }).click();
  await panel.getByRole('button', { name: 'Confirm delete' }).click();
  const gone = await until(async () => (await page.locator(`[data-pod="${victim}"]`).count()) === 0, 60000, 500);
  check('Delete a pod through the UI', !!gone && (await panel.count()) === 0);
}

async function terminal({ page, button, panel, shot }) {
  await page.locator('[data-pod="redis-0"]').click();
  await panel.getByRole('button', { name: 'Shell', exact: true }).click();
  await page.locator('.xterm').waitFor({ timeout: 10000 });
  await page.waitForTimeout(1500);
  await page.keyboard.type('echo ok-$((20+3))\n');
  check('The terminal in the pod runs commands', !!(await until(async () => /ok-23/.test(await page.locator('.xterm-rows').innerText()), 10000)));
  await shot('13-terminal');
  await button('Close terminal').click();
  check('The terminal closes cleanly', (await page.locator('.termwin').count()) === 0 && !!(await until(() => ocProcesses(/exec --stdin --tty/) === 0, 5000)));
  await button('Close details').click();
}

/** Why doesn't the pod run? The diagnosis in the details and, without a pod, on the group. */
async function diagnosis({ page, button, group, panel, shot }) {
  const why = panel.locator('[data-why]');
  await page.locator('[data-pod^="notification-worker-"]').click();
  await why.waitFor({ timeout: 10000 });
  check('The diagnosis names the crash', (await why.innerText()).includes('The container “worker” crashes (exit code 1).'));
  check('The diagnosis shows the last log lines', !!(await until(async () => (await why.innerText()).includes('SMTP_HOST'), 20000, 500)));
  await shot('20-diagnosis');
  await button('Close details').click();
  await button('orders-dev').click();
  await group('orders-api').waitFor({ timeout: 15000 });
  const quota = page.locator('[data-problem="batch-export"]');
  await quota.waitFor({ timeout: 15000 });
  check('Without a pod the group names the quota', (await quota.innerText()).includes('quota “no-besteffort”'));
  // The panel lies on top of the list, so it is closed before the next pod. The wait is as long as in
  // `diagnoses` (tests/api.cjs), because audit-log runs a few seconds without a finding between two restarts.
  const whyOf = async (app, keepOpen = false) => {
    await page.locator(`[data-pod^="${app}-"]`).first().click();
    await why.waitFor({ timeout: 60000 });
    const text = (await why.innerText()).replace(/\s+/g, ' ');
    if (!keepOpen) await button('Close details').click();
    return text;
  };
  check('Diagnosis: missing Secret', (await whyOf('invoice-service')).includes('The Secret “invoice-db” is missing.'));
  // Without OOMKilled from the cluster (see `diagnoses` in tests/api.cjs), memory shows up as a guess.
  const memory = await whyOf('pdf-renderer');
  check('Diagnosis: out of memory', /killed at its limit of 16Mi \(OOMKilled\)|Probably out of memory\. The cluster kills the container at the limit of 16Mi/.test(memory), memory);
  check('Diagnosis: the image doesn\'t exist', (await whyOf('report-export')).includes('The image “hashicorp/http-echo:9.9.9” doesn\'t exist.'));
  const liveness = await whyOf('audit-log', true);
  check('Diagnosis: liveness probe with a hint', liveness.includes('The liveness probe (GET /health on port 8080) fails') && liveness.includes('startupProbe'), liveness);
  await until(async () => (await why.innerText()).includes('audit-log starting'), 15000, 500);
  await shot('21-diagnosis-probe');
  await button('Close details').click();
  brokenDemo(0);
}

/** Log levels at runtime, also for a service that has to expose /loggers first. */
async function logLevels({ page, group, shot }) {
  await group('orders-api').hover();
  await group('orders-api').getByRole('button', { name: 'Log levels of orders-api' }).click();
  const logwin = page.locator('.logwin');
  await logwin.locator('[data-logger="ROOT"]').waitFor({ timeout: 30000 });
  check('Log levels show ROOT and the groups', (await logwin.locator('[data-logger="sql"]').count()) === 1);
  await logwin.getByLabel('Search loggers').fill('com.example.orders');
  const repoLevel = logwin.getByLabel('Level of com.example.orders.OrderRepository');
  await repoLevel.selectOption('DEBUG');
  const resetRepo = logwin.getByRole('button', { name: 'Reset com.example.orders.OrderRepository' });
  check('Set a log level through the UI', !!(await until(async () => (await resetRepo.count()) === 1, 15000)) && (await repoLevel.inputValue()) === 'DEBUG');
  const ordersPod = (await page.locator('[data-pod^="orders-api-"]').first().getAttribute('data-pod'));
  const debugLines = () => oc('logs', ordersPod, '-n', 'orders-dev', '--since=8s').includes('INSERT INTO orders');
  check('After that the service writes DEBUG lines', !!(await until(debugLines, 10000, 1000)));
  await shot('22-log-levels');
  await resetRepo.click();
  check('Reset through the UI', !!(await until(async () => (await resetRepo.count()) === 0, 15000)));
  await page.keyboard.press('Escape');
  check('Escape closes the log levels', (await logwin.count()) === 0);

  // A service whose exposure lacks /loggers. ocdeck exposes it and takes it back again.
  const shippingEnv = () => oc('get', 'deploy/shipping-api', '-n', 'orders-dev', '-o', 'jsonpath={.spec.template.spec.containers[0].env}');
  await group('shipping-api').hover();
  await group('shipping-api').getByRole('button', { name: 'Log levels of shipping-api' }).click();
  await logwin.locator('[data-phase="hidden"]').waitFor({ timeout: 30000 });
  check('Without the exposure the dialog says so', (await logwin.innerText()).includes('The service does not expose /actuator/loggers.'));
  check('… and warns that an Ingress leads to the port', (await logwin.locator('[data-outside]').innerText().catch(() => '')).includes('Ingress shipping-api'));
  await shot('25-log-levels-expose');
  await logwin.getByRole('button', { name: 'Expose and restart' }).click();
  await logwin.locator('[data-logger="ROOT"]').waitFor({ timeout: 240000 });
  check('After exposing, the dialog shows the loggers', shippingEnv().includes('health,info,prometheus,loggers'));
  const concealButton = logwin.getByRole('button', { name: 'Stop exposing' });
  check('Exposing can be stopped', (await concealButton.count()) === 1);
  await shot('26-log-levels-exposed');
  await concealButton.click();
  check('Stop exposing closes the dialog and takes the variable out', !!(await until(async () => (await logwin.count()) === 0 && !shippingEnv().includes('EXPOSURE'), 15000, 300)));
  oc('rollout', 'status', 'deploy/shipping-api', '-n', 'orders-dev', '--timeout=300s');
}

async function debugging({ page, group, shot }) {
  await group('orders-api').hover();
  await group('orders-api').getByRole('button', { name: 'Debug', exact: true }).click();
  await group('orders-api').getByRole('button', { name: 'Restart with debugger?' }).click();
  // After that ocdeck shows the logs of the service with the debug line above them, so the start shows from the first line.
  const debugBar = page.locator('[data-debug="orders-api"]');
  const logView = page.locator('.logview');
  await logView.waitFor({ timeout: 10000 });
  check('Starting with the debugger opens the logs of the service', (await page.getByLabel('Select pods').inputValue()) === 'orders-api');
  const idePort = await until(async () => {
    const m = (await debugBar.innerText().catch(() => '')).match(/Waiting for IntelliJ on port (\d+)/);
    return m ? Number(m[1]) : null;
  }, 240000, 1500);
  check('The debug line above the logs waits for IntelliJ', !!idePort);
  check('… and says how IntelliJ waits', (await debugBar.innerText()).includes('“Listen to remote JVM”') && (await debugBar.innerText()).includes('“Auto restart”'));
  check('The JVM waits, and the logs show it', !!(await until(async () => (await logView.innerText()).includes('Listening for transport dt_socket'), 60000, 1000)));
  await shot('23-debugger');
  const ide = fakeIde(idePort);
  await ide.ready;
  try {
    const linked = await until(async () => ide.answered >= 1 && (await debugBar.innerText()).includes('Debugger connected'), 40000, 500);
    check('Debugger through the UI: ocdeck connects the IDE to the agent', !!linked);
    check('Once connected, the line needs no hint any more', !(await debugBar.innerText()).includes('Listen to remote JVM'));
    // The logs show only the pod with the debugger. First the JVM waiting, then the start of the app.
    const startedAfterWaiting = async () => {
      const text = await logView.innerText();
      const waiting = text.indexOf('Listening for transport dt_socket');
      return waiting >= 0 && text.indexOf('orders-api running on port 8080', waiting) > waiting;
    };
    check('After connecting, the logs show the start of the app', !!(await until(startedAfterWaiting, 60000, 1000)), (await logView.innerText()).slice(0, 400));
    check('… and only the pod with the debugger', (await logView.locator('.lp').count()) === 0);
    await shot('24-debugger-connected');
    await debugBar.getByRole('button', { name: 'Stop' }).click();
    check('Stop disconnects the IDE', !!(await until(() => ide.open === 0, 10000, 200)));
  } finally {
    await ide.close();
  }
  const agentGone = await until(async () => (await debugBar.count()) === 0 && !oc('get', 'deploy/orders-api', '-n', 'orders-dev', '-o', 'jsonpath={.spec.template.spec.containers[0].env}').includes('jdwp'), 30000, 500);
  check('Stopping the debugger takes the agent out', !!agentGone);
  await page.getByRole('tab', { name: /Pods/ }).click();
  oc('rollout', 'status', 'deploy/orders-api', '-n', 'orders-dev', '--timeout=300s');
}

module.exports = { browseCluster, podsAndLogs, configAndCompare, workloadActions, terminal, diagnosis, logLevels, debugging };
