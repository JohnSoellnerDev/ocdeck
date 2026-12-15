// Profiles and their forwards in the UI, sections of e2e.cjs. Create from a Service, start and use,
// switch one at a time, pod switch, port in use, edit while running, an address outside, the quick
// search and sharing. All of them work with the profile “SIT payments” that `profileFromService`
// creates.
'use strict';

const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { PORTS, check, client, httpGet, oc, ocProcesses, until } = require('../harness.cjs');
const { checkVisible } = require('./page.cjs');

const API_PORT = 18081;
/** The test moves the forward to payment-api here while it runs (see `editWhileRunning`). */
const EDITED_PORT = API_PORT + 1;
const REDIS_PORT = 16379;
/** The properties of the profile “SIT payments” as the preview shows them, and with the Secret filled in. */
const PROPS = `payment.api.base-url=http://localhost:${API_PORT}\nspring.data.redis.password={secret:postgres-credentials/password}`;
const RESOLVED_PROPS = PROPS.replace('{secret:postgres-credentials/password}', 'practice-password');

const { get } = client(PORTS.e2e);

/** Talks to Redis raw. Proves that non-HTTP traffic goes through the forward too. */
function redisPing(port) {
  return new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port });
    let out = '';
    s.setTimeout(3000, () => s.destroy());
    s.on('connect', () => s.write('PING\r\n'));
    s.on('data', (d) => {
      out += d;
      s.end();
    });
    s.on('close', () => resolve(out.trim()));
    s.on('error', () => resolve(null));
  });
}

/** How many port-forward processes of this run are running now. */
const portForwards = () => ocProcesses(/port-forward /);

/** Creates the profile “SIT payments” from a Service, with two forwards. Returns its properties file. */
async function profileFromService({ page, configDir, button, field, shot }) {
  await page.getByRole('tab', { name: /Services/ }).click();
  await shot('03-services');
  await page.locator('[data-service="payment-api"] .chip').click();
  await field(page, 'Name').fill('SIT payments');
  await field(page, 'Local port').fill(String(API_PORT));
  await field(page, 'Property').fill('payment.api.base-url=http://localhost:{port}');
  await button('Forward').click();
  const second = page.locator('.fwedit').nth(1);
  // As by hand. Type and move on with Tab, so that the field reports its change.
  await field(second, 'Target').pressSequentially('svc/redis');
  await page.keyboard.press('Tab');
  await until(async () => (await field(second, 'Port in the cluster').inputValue()) === '6379', 5000);
  check('The port of the chosen Service is filled in', (await field(second, 'Port in the cluster').inputValue()) === '6379');
  await field(second, 'Local port').fill(String(REDIS_PORT));
  await field(second, 'Property').fill('spring.data.redis.password={secret:postgres-credentials/password}');
  const propsFile = path.join(configDir, 'application-local.properties');
  await page.getByLabel('Properties file').fill(propsFile);
  await shot('04-editor');
  await button('Save').click();
  await page.getByText('application.properties').waitFor();
  check('The preview shows ports and leaves Secrets as placeholders', (await page.locator('pre.code').innerText()).trim() === PROPS);
  const stored = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8'));
  check('The profile is on disk', stored.profiles.length === 1 && stored.profiles[0].forwards.length === 2);
  return propsFile;
}

/** Start and really use it. The properties file, HTTP and TCP through the forwards, the history. */
async function startProfile({ page, button, stateDot, shot }, propsFile) {
  await button('Start').click();
  await page.locator('.toast', { hasText: 'Properties written' }).waitFor({ timeout: 10000 });
  const fileText = fs.readFileSync(propsFile, 'utf8');
  check('Start writes the properties file with the Secret value', fileText.startsWith('# ocdeck:') && fileText.endsWith(RESOLVED_PROPS + '\n'), fileText.slice(0, 80));
  await checkVisible('Both forwards become active', 20000, stateDot('svc/payment-api', 'active'), stateDot('svc/redis', 'active'));
  check('The sidebar counts the active forwards', (await page.locator('.side .nav[data-profile] .count').innerText()) === '2/2');
  const body = await httpGet(API_PORT);
  check('HTTP through the forward reaches the pod', body === 'payment-api in payments-dev', String(body));
  const pong = await redisPing(REDIS_PORT);
  check('TCP through the forward reaches Redis', pong === '+PONG', String(pong));
  const ran = (await get('/commands')).body;
  const forwardCmd = ran.commands.find((c) => c.command.includes('port-forward --namespace=payments-dev pod/payment-api-'));
  check('The history shows the oc call of the forward', !!forwardCmd && forwardCmd.command.endsWith(`${API_PORT}:8080`), forwardCmd?.command);
  check('The command line at the bottom shows the latest command', (await page.locator('.strip code').innerText()).startsWith('oc --context='));
  await shot('05-active');
}

async function copying({ page, button, row, clipboard }) {
  await row('svc/payment-api').locator('.addr').click();
  await page.locator('.toast', { hasText: 'Copied' }).waitFor({ timeout: 3000 });
  check('A click on the address copies it', (await clipboard()) === `localhost:${API_PORT}`, await clipboard());
  await button('Copy').click();
  check('Copy gives the properties with the Secret filled in', !!(await until(async () => (await clipboard()) === RESOLVED_PROPS, 5000)), await clipboard());
  check('A browser link only for HTTP ports', (await row('svc/payment-api').locator('a').count()) === 1 && (await row('svc/redis').locator('a').count()) === 0);
}

async function switchOneForward({ page, button, row, stateOf, waitState }) {
  await row('svc/redis').getByRole('switch').click();
  await waitState('svc/redis', 'stopped');
  check('A single forward can be stopped', (await redisPing(REDIS_PORT)) === null && (await stateOf('svc/payment-api')) === 'active');
  check('The profile keeps running meanwhile', (await page.locator('.side .nav[data-profile] .count').innerText()) === '1/2' && (await button('Stop').count()) === 1);
  await row('svc/redis').getByRole('switch').click();
  await waitState('svc/redis', 'active');
  check('A single forward can be started again', (await redisPing(REDIS_PORT)) === '+PONG');
}

/** If the pod ends, the forward switches on its own without anyone using it. */
async function podRestart({ row, stateOf }) {
  const dot = row('svc/payment-api').locator('[data-state]');
  const podBefore = await dot.getAttribute('data-pod');
  check('The dot tells the pod behind the forward', /^payment-api-/.test(podBefore), podBefore);
  oc('delete', 'pod', '-n', 'payments-dev', podBefore, '--wait=false');
  const switched = await until(async () => {
    const podNow = await dot.getAttribute('data-pod');
    return (await stateOf('svc/payment-api')) === 'active' && podNow && podNow !== podBefore;
  }, 30000, 200);
  check('After a pod restart the forward switches the pod on its own', !!switched);
  check('The first connection after that works', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
  check('The reconnect is counted', Number(await row('svc/payment-api').getAttribute('data-restarts')) >= 1);
  check('The other forward stayed active meanwhile', (await stateOf('svc/redis')) === 'active');
}

/** The cluster browser knows existing forwards. */
async function knownForwards({ page, openCluster }) {
  await openCluster();
  await page.getByRole('tab', { name: /Services/ }).click();
  const done = page.locator('[data-service="payment-api"] .chip.done');
  await done.waitFor({ timeout: 10000 });
  check('An existing forward is marked on the Service', (await done.innerText()).replace(/\s+/g, ' ').includes(`8080 → ${API_PORT}`));
  await done.click();
  await checkVisible('A click on it leads to the profile', 5000, page.getByRole('heading', { name: 'SIT payments' }));
}

/** Stop clears away the processes. If the local port is in use, the forward waits until it is free. */
async function stopAndBusyPort({ button, row, waitState, shot }) {
  await button('Stop').click();
  await waitState('svc/payment-api', 'stopped', 10000);
  check('After stopping the port is closed', (await httpGet(API_PORT)) === null);
  check('After stopping no port-forward runs any more', portForwards() === 0, portForwards());

  const blocker = net.createServer();
  await new Promise((r) => blocker.listen(API_PORT, '127.0.0.1', r));
  try {
    await button('Start').click();
    await waitState('svc/payment-api', 'port_busy', 10000);
    const busyText = (await row('svc/payment-api').innerText()).replace(/\s+/g, ' ');
    check('A port in use is reported, with the program that holds it', busyText.includes(`Port ${API_PORT} is in use`), busyText);
    await shot('06-port-in-use');
  } finally {
    await new Promise((r) => blocker.close(r));
  }
  await waitState('svc/payment-api', 'active', 15000);
  check('As soon as the port is free, the forward starts on its own', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
}

/** Edit while running, an invalid input and a Service that doesn't exist. */
async function editWhileRunning({ page, button, field, menu, row, waitState, shot }) {
  await menu('Edit');
  await field(page.locator('.fwedit').first(), 'Local port').fill(String(EDITED_PORT));
  await button('Save').click();
  await waitState('svc/payment-api', 'active');
  check('A changed port applies right away', (await httpGet(EDITED_PORT)) === 'payment-api in payments-dev' && (await httpGet(API_PORT)) === null);

  await menu('Edit');
  await field(page.locator('.fwedit').first(), 'Target').fill('--kubeconfig=/etc/passwd');
  await button('Save').click();
  await checkVisible('An invalid target is refused and explained', 5000, page.getByText('is not a valid target'));
  await button('Cancel').click();

  // A Service that doesn't exist. The error shows, nothing crashes.
  await menu('Duplicate');
  await field(page, 'Name').fill('Broken');
  await page.locator('.fwedit').nth(1).getByRole('button', { name: 'Remove forward' }).click();
  await field(page.locator('.fwedit').first(), 'Target').fill('svc/does-not-exist');
  await field(page.locator('.fwedit').first(), 'Local port').fill('18099');
  await button('Save').click();
  await button('Start').click();
  await waitState('svc/does-not-exist', 'reconnecting', 15000);
  const missing = (await row('svc/does-not-exist').innerText()).replace(/\s+/g, ' ');
  check('Missing Service: the message from oc shows', /not found/i.test(missing), missing);
  await shot('07-error');
  await button('Stop').click();
  await button('More').click();
  await page.getByRole('menuitem', { name: 'Delete', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Confirm delete' }).click();
  await until(async () => (await page.locator('.side .nav[data-profile]').count()) === 1, 5000);
  check('Delete asks first and removes the profile', (await page.locator('.side .nav[data-profile]').count()) === 1);
}

/** An address outside the namespace, through a pod. */
async function outsideAddress({ page, button, field, menu, row, waitState, shot }) {
  const EXT_PORT = 18391;
  const extHost = 'payment-api.payments-test.svc.cluster.local';
  await menu('Edit');
  await button('External address').click();
  const extRow = page.locator('.fwedit.ext');
  await field(extRow, 'Address').fill(extHost);
  await field(extRow, 'Via pod').fill('sts/redis');
  await field(extRow, 'Port at the address').pressSequentially('8080');
  await page.keyboard.press('Tab');
  check('A local port is suggested for the external address', (await field(extRow, 'Local port').inputValue()) !== '');
  await field(extRow, 'Local port').fill(String(EXT_PORT));
  await shot('07b-external-address');
  await button('Save').click();
  await waitState(`${extHost}:8080`, 'active', 30000);
  check('The address outside can be reached through the pod', (await httpGet(EXT_PORT)) === 'payment-api in payments-test');
  const extText = (await row(`${extHost}:8080`).innerText()).replace(/\s+/g, ' ');
  const extPod = await row(`${extHost}:8080`).locator('[data-state]').getAttribute('data-pod');
  check('The row names the address and the pod', extText.includes('via sts/redis') && extPod === 'redis-0', `${extText} / ${extPod}`);
  await shot('07c-external-active');
  await menu('Edit');
  await page.locator('.fwedit.ext').getByRole('button', { name: 'Remove forward' }).click();
  await button('Save').click();
  await waitState('svc/payment-api', 'active');
  check('Without the row its port is closed again', (await httpGet(EXT_PORT)) === null && (await page.locator('.fwd').count()) === 2);
}

async function quickSearch({ page, shot }) {
  await page.keyboard.press('Control+k');
  await page.locator('.palette input').fill('payments-test');
  await page.locator('.result', { hasText: 'Namespace' }).waitFor({ timeout: 5000 });
  await shot('08-search');
  await page.keyboard.press('Enter');
  await checkVisible('The quick search jumps to a namespace', 15000, page.getByRole('heading', { name: 'payments-test' }), page.locator('[data-pod^="payment-api-"]').first());
  await page.keyboard.press('Control+k');
  await page.locator('.palette input').fill('stop sit payments');
  await page.keyboard.press('Enter');
  check('The quick search switches a profile', !!(await until(() => httpGet(EDITED_PORT).then((b) => b === null), 10000)));
}

/** Share a profile, as a line and as a file, and import it again, also from a foreign cluster. */
async function shareAndImport({ page, configDir, button, field, menu, clipboard, shot }) {
  const decodeLine = (line) => JSON.parse(Buffer.from(line.replace(/^.*?ocdeck-profile:/s, '').trim(), 'base64url').toString('utf8'));
  const toLine = (data) => 'ocdeck-profile:' + Buffer.from(JSON.stringify(data)).toString('base64url');
  const profileForm = page.locator('form.page');
  const profileNav = page.locator('.side .nav[data-profile]');
  await profileNav.first().click();
  await page.getByRole('heading', { name: 'SIT payments' }).waitFor({ timeout: 5000 });
  await menu('Share');
  await page.locator('.toast', { hasText: 'Profile copied for sharing' }).waitFor({ timeout: 3000 });
  const line = await clipboard();
  const sharedData = decodeLine(line);
  const kindServer = (await get('/contexts')).body.contexts.find((c) => c.name === 'kind-ocdeck-dev')?.server;
  check('Share copies a single line', /^ocdeck-profile:[A-Za-z0-9_-]+$/.test(line), line.slice(0, 40));
  check(
    'What is shared is the cluster address, the namespace and the forwards',
    sharedData.server === kindServer && sharedData.namespace === 'payments-dev' && sharedData.forwards.length === 2,
    JSON.stringify(sharedData).slice(0, 120),
  );
  check(
    'Not shared: context, properties file, IDs and Secret values',
    !('context' in sharedData) && !('properties_file' in sharedData) && !line.includes('practice-password') && !JSON.stringify(sharedData).includes('practice-password') && sharedData.forwards.every((f) => !('id' in f)) && sharedData.forwards[1].property.includes('{secret:postgres-credentials/password}'),
  );
  const [profileDownload] = await Promise.all([page.waitForEvent('download'), menu('Save as file')]);
  const fileData = JSON.parse(fs.readFileSync(await profileDownload.path(), 'utf8'));
  check('Save as file gives the same profile', profileDownload.suggestedFilename() === 'sit-payments.ocdeck.json' && JSON.stringify(fileData) === JSON.stringify(sharedData), profileDownload.suggestedFilename());

  await button('Import profile').click();
  const importWin = page.getByRole('dialog', { name: 'Import profile' });
  await importWin.getByLabel('Shared profile').fill('Hello, there is nothing to import here');
  await importWin.getByRole('button', { name: 'Continue' }).click();
  check('Import explains when the text is not a profile', (await importWin.locator('.banner.err').innerText()).includes('not a shared ocdeck profile'));
  await importWin.getByLabel('Shared profile').fill(`Have a look, my profile:\n${line}\nCheers`);
  await importWin.getByRole('button', { name: 'Continue' }).click();
  await profileForm.waitFor({ timeout: 3000 });
  check(
    'Import opens the editor with the matching own context',
    (await field(profileForm, 'Name').inputValue()) === 'SIT payments' && (await profileForm.locator('select').first().inputValue()) === 'kind-ocdeck-dev' && (await field(profileForm, 'Namespace').inputValue()) === 'payments-dev' && (await profileForm.locator('.fwedit').count()) === 2,
  );
  check('Import takes over no properties file', (await page.getByLabel('Properties file').inputValue()) === '' && (await profileForm.locator('.banner', { hasText: 'Imported' }).count()) === 1);
  await shot('19-import');
  await field(profileForm, 'Name').fill('SIT payments (shared)');
  await button('Save').click();
  await until(async () => (await profileNav.count()) === 2, 5000);
  const afterImport = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles;
  const imported = afterImport.find((p) => p.name === 'SIT payments (shared)');
  check(
    'What is saved is a new profile with its own context and new IDs',
    afterImport.length === 2 && imported?.context === 'kind-ocdeck-dev' && imported.properties_file === '' && imported.forwards.length === 2 && imported.forwards.every((f) => !afterImport[0].forwards.some((o) => o.id === f.id)),
  );

  await button('Import profile').click();
  await importWin.getByLabel('Shared profile').fill(toLine({ ...sharedData, server: 'https://api.other-cluster.example:6443', cluster: 'other' }));
  await importWin.getByRole('button', { name: 'Continue' }).click();
  await profileForm.locator('.banner.warn', { hasText: "don't have a context" }).waitFor({ timeout: 3000 });
  check('Foreign cluster: import says that oc login comes first', (await profileForm.locator('select').first().inputValue()) === '' && (await profileForm.locator('.banner.warn code').last().innerText()) === 'oc login https://api.other-cluster.example:6443');
  await button('Cancel').click();

  await page.getByRole('heading', { name: 'SIT payments (shared)' }).waitFor({ timeout: 5000 });
  await button('More').click();
  await page.getByRole('menuitem', { name: 'Delete', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Confirm delete' }).click();
  await until(async () => (await profileNav.count()) === 1, 5000);
}

module.exports = {
  portForwards,
  profileFromService,
  startProfile,
  copying,
  switchOneForward,
  podRestart,
  knownForwards,
  stopAndBusyPort,
  editWhileRunning,
  outsideAddress,
  quickSearch,
  shareAndImport,
};
