// Run locally in the UI, a section of e2e.cjs.
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { check, oc, until } = require('../harness.cjs');
const { appSource, createProject, fromCluster, localMark, prepareStep, startApp } = require('../checkout.cjs');

/** Run locally as in the cluster. The dialog, the run configuration, the app on this machine and the redirect. */
async function localStart({ page, configDir, button, group, shot }) {
  const localProject = path.join(configDir, 'checkout-project');
  createProject(localProject);
  // The demo service runs only during the tests (see dev/orders.yaml).
  oc('scale', '-n', 'orders-dev', '--replicas=1', 'deploy/checkout-api');
  oc('rollout', 'status', 'deploy/checkout-api', '-n', 'orders-dev', '--timeout=300s');
  await group('checkout-api').hover();
  await group('checkout-api').getByRole('button', { name: 'Run checkout-api locally' }).click();
  const localwin = page.locator('.localwin');
  await localwin.getByText('Taken from the cluster').waitFor({ timeout: 30000 });
  check('Run locally: the dialog is short, details sit in tabs', (await localwin.locator('[data-local-vars], [data-local-links], [data-local-files]').count()) === 0);
  const tabButton = (name) => localwin.locator('.tab').filter({ hasText: name });
  await tabButton('services').click();
  const links = await localwin.locator('[data-local-links]').innerText();
  check('… the services tab shows the forwards and who uses them', /shipping-api:80\s+localhost:\d+\s+SHIPPING_URL/.test(links), links);
  await tabButton('variables').click();
  check('… values from Secrets only hidden', (await localwin.locator('[data-var="DB_PASSWORD"]').innerText()).includes('••••••'));
  const shippingVar = await localwin.locator('[data-var="SHIPPING_URL"]').innerText();
  check('… adjusted values are marked, with the value in the pod', shippingVar.includes('adjusted') && shippingVar.includes('in the pod: http://shipping-api/'), shippingVar);
  const shippingMark = await localwin.locator('[data-var="SHIPPING_URL"] .mark').innerText();
  check('… only what changed is marked', /^localhost:\d+$/.test(shippingMark), shippingMark);
  check('… JVM options one by one, with what only applies in the pod', (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"] .opts .opt').count()) === 2 && (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"]').innerText()).includes('only in the pod: -XX:+UseG1GC'));
  const keystore = await localwin.locator('[data-var="KEYSTORE"]').innerText();
  const copyMark = await localwin.locator('[data-var="KEYSTORE"] .copied').innerText();
  check(
    '… for copies of files from the pod the folder of the copy is marked, different at the top than at the bottom',
    copyMark.endsWith('/local/checkout-api/files') && keystore.includes(`${copyMark}/etc/checkout/keys/store.p12`) && keystore.includes('in the pod: /etc/checkout/keys/store.p12'),
    keystore,
  );
  await localwin.getByLabel('Filter variables').fill('url');
  check('… the filter narrows it down', (await localwin.locator('[data-var]').count()) === 2, String(await localwin.locator('[data-var]').count()));
  await localwin.getByLabel('Filter variables').fill('');
  await tabButton('skipped').click();
  check('… what is skipped shows with the reason', (await localwin.locator('[data-skipped="SERVER_SSL_TRUST_STORE"]').innerText()).includes('is missing on this machine') && (await localwin.locator('[data-var]').count()) === 0);
  await tabButton('skipped').click();
  check('… a second click closes it', (await localwin.locator('[data-local-vars]').count()) === 0);
  const infoButton = localwin.getByRole('button', { name: 'How redirecting works' });
  await infoButton.hover();
  await page.getByRole('tooltip').waitFor({ timeout: 5000 });
  check('Explanations sit behind ⓘ', (await page.getByRole('tooltip').innerText()).includes('10 minutes'));
  await page.mouse.move(5, 5);
  check('… and go away again', !!(await until(async () => (await page.getByRole('tooltip').count()) === 0, 3000, 100)));
  await localwin.getByLabel('Local port for 8080').fill('18480');
  await localwin.getByLabel('Local port for 8080').press('Tab');
  await localwin.getByLabel('Local port for 8081').fill('18481');
  await localwin.getByLabel('Local port for 8081').press('Tab');
  await localwin.getByLabel('Folder of the IntelliJ project').fill(localProject);
  await localwin.locator('[data-project-found]').waitFor({ timeout: 15000 });
  check(
    'The dialog finds the main class and the module',
    (await localwin.locator('[data-project-found]').innerText()).includes('CheckoutApplication') &&
      (await localwin.locator('[data-project-found]').getAttribute('title')) === 'com.example.checkout.CheckoutApplication',
  );
  await localwin.locator('[data-intercept]').check();
  await shot('27-run-locally');
  await localwin.getByRole('button', { name: 'Set up in IntelliJ' }).click();
  await localwin.locator('[data-local-done]').waitFor({ timeout: 30000 });
  check('Set up: the dialog names the run configuration', (await localwin.innerText()).includes('checkout-api (ocdeck)'));
  check('… and it is in the project', fs.existsSync(path.join(localProject, '.run/ocdeck-checkout-api.run.xml')));
  await shot('28-run-locally-set-up');
  await localwin.getByRole('button', { name: 'Done' }).click();
  // The step before the start, as IntelliJ runs it.
  const prepared = prepareStep(localProject).run();
  check('Before the start: ocdeck local works', prepared.status === 0, prepared.stderr);
  const localBar = page.locator('[data-local="checkout-api"]');
  check('Below the service: waiting for the app', !!(await until(async () => /Waiting for your app|Relay is starting/.test(await localBar.innerText().catch(() => '')), 30000, 500)));
  const envPath = /<option value="([^"]*\.env)" \/>/.exec(fs.readFileSync(path.join(localProject, '.run/ocdeck-checkout-api.run.xml'), 'utf8'))?.[1];
  const localApp = startApp(appSource(configDir), envPath);
  try {
    const routed = await until(async () => /Redirected\s+→ localhost:18480, :18481/.test(await localBar.innerText().catch(() => '')), 240000, 1500);
    check('Once the app runs, the requests from the cluster go to it', !!routed, await localBar.innerText().catch(() => ''));
    check('… and get there', !!(await until(() => fromCluster().answer === 'checkout-local', 60000, 2000)));
    await shot('29-run-locally-redirected');
    await localBar.getByRole('button', { name: 'Back to the cluster' }).click();
    check('Back to the cluster: the line says the service is switching back', !!(await until(async () => (await localBar.innerText().catch(() => '')).includes('Switching back to the cluster'), 15000, 300)));
    check('… and after that, that it runs in the cluster again', !!(await until(async () => !localMark('checkout-api') && (await localBar.innerText().catch(() => '')).includes('Prepared locally'), 240000, 1000)));
    await localBar.getByRole('button', { name: 'Stop' }).click();
    check('Stop removes the line', !!(await until(async () => (await localBar.count()) === 0, 15000, 300)));
  } finally {
    await localApp.stop('SIGKILL');
    oc('scale', '-n', 'orders-dev', '--replicas=0', 'deploy/checkout-api');
  }
  await button('payments-dev').click();
  await group('ledger-service').waitFor({ timeout: 15000 });
}

module.exports = { localStart };
