// Profile und ihre Forwards in der Oberfläche, Abschnitte von e2e.cjs: aus einem Service anlegen, starten
// und benutzen, einzeln schalten, Pod-Wechsel, belegter Port, Bearbeiten im Betrieb, eine Adresse
// außerhalb, die Schnellsuche und das Teilen. Alle arbeiten mit dem Profil „SIT payments“, das
// `profileFromService` anlegt.
'use strict';

const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { PORTS, check, client, httpGet, oc, ocProcesses, until } = require('../harness.cjs');
const { checkVisible } = require('./page.cjs');

const API_PORT = 18081;
/** Dorthin legt der Test den Forward zu payment-api im laufenden Betrieb um (siehe `editWhileRunning`). */
const EDITED_PORT = API_PORT + 1;
const REDIS_PORT = 16379;
/** Die Properties des Profils „SIT payments“, wie die Vorschau sie zeigt und mit eingesetztem Secret. */
const PROPS = `payment.api.base-url=http://localhost:${API_PORT}\nspring.data.redis.password={secret:postgres-credentials/password}`;
const RESOLVED_PROPS = PROPS.replace('{secret:postgres-credentials/password}', 'uebungs-passwort');

const { get } = client(PORTS.e2e);

/** Spricht Redis roh an; beweist, dass auch Nicht-HTTP-Verkehr durch den Forward geht. */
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

/** Wie viele port-forward-Prozesse dieses Laufs gerade laufen. */
const portForwards = () => ocProcesses(/port-forward /);

/** Legt aus einem Service das Profil „SIT payments“ an, mit zwei Forwards; liefert seine Properties-Datei. */
async function profileFromService({ page, configDir, button, field, shot }) {
  await page.getByRole('tab', { name: /Services/ }).click();
  await shot('03-services');
  await page.locator('[data-service="payment-api"] .chip').click();
  await field(page, 'Name').fill('SIT payments');
  await field(page, 'Lokaler Port').fill(String(API_PORT));
  await field(page, 'Property').fill('payment.api.base-url=http://localhost:{port}');
  await button('Forward').click();
  const second = page.locator('.fwedit').nth(1);
  // Wie von Hand: tippen und mit Tab weiter, damit das Feld seine Änderung meldet.
  await field(second, 'Ziel').pressSequentially('svc/redis');
  await page.keyboard.press('Tab');
  await until(async () => (await field(second, 'Port im Cluster').inputValue()) === '6379', 5000);
  check('Port des gewählten Service wird vorbelegt', (await field(second, 'Port im Cluster').inputValue()) === '6379');
  await field(second, 'Lokaler Port').fill(String(REDIS_PORT));
  await field(second, 'Property').fill('spring.data.redis.password={secret:postgres-credentials/password}');
  const propsFile = path.join(configDir, 'application-local.properties');
  await page.getByLabel('Properties-Datei').fill(propsFile);
  await shot('04-editor');
  await button('Speichern').click();
  await page.getByText('application.properties').waitFor();
  check('Vorschau zeigt Ports und lässt Secrets als Platzhalter', (await page.locator('pre.code').innerText()).trim() === PROPS);
  const stored = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8'));
  check('Profil liegt auf der Platte', stored.profiles.length === 1 && stored.profiles[0].forwards.length === 2);
  return propsFile;
}

/** Starten und wirklich benutzen: Properties-Datei, HTTP und TCP über die Forwards, der Verlauf. */
async function startProfile({ page, button, stateDot, shot }, propsFile) {
  await button('Starten').click();
  await page.locator('.toast', { hasText: 'Properties geschrieben' }).waitFor({ timeout: 10000 });
  const fileText = fs.readFileSync(propsFile, 'utf8');
  check('Start schreibt die Properties-Datei mit dem Secret-Wert', fileText.startsWith('# ocdeck:') && fileText.endsWith(RESOLVED_PROPS + '\n'), fileText.slice(0, 80));
  await checkVisible('Beide Forwards werden aktiv', 20000, stateDot('svc/payment-api', 'active'), stateDot('svc/redis', 'active'));
  check('Seitenleiste zählt die aktiven Forwards', (await page.locator('.side .nav[data-profile] .count').innerText()) === '2/2');
  const body = await httpGet(API_PORT);
  check('HTTP über den Forward erreicht den Pod', body === 'payment-api in payments-dev', String(body));
  const pong = await redisPing(REDIS_PORT);
  check('TCP über den Forward erreicht Redis', pong === '+PONG', String(pong));
  const ran = (await get('/commands')).body;
  const forwardCmd = ran.commands.find((c) => c.command.includes('port-forward --namespace=payments-dev pod/payment-api-'));
  check('Der Verlauf zeigt den oc-Aufruf des Forwards', !!forwardCmd && forwardCmd.command.endsWith(`${API_PORT}:8080`), forwardCmd?.command);
  check('Die Befehlszeile unten zeigt den jüngsten Befehl', (await page.locator('.strip code').innerText()).startsWith('oc --context='));
  await shot('05-aktiv');
}

async function copying({ page, button, row, clipboard }) {
  await row('svc/payment-api').locator('.addr').click();
  await page.locator('.toast', { hasText: 'Kopiert' }).waitFor({ timeout: 3000 });
  check('Klick auf die Adresse kopiert sie', (await clipboard()) === `localhost:${API_PORT}`, await clipboard());
  await button('Kopieren').click();
  check('Kopieren liefert die Properties mit eingesetztem Secret', !!(await until(async () => (await clipboard()) === RESOLVED_PROPS, 5000)), await clipboard());
  check('Link in den Browser nur bei HTTP-Ports', (await row('svc/payment-api').locator('a').count()) === 1 && (await row('svc/redis').locator('a').count()) === 0);
}

async function switchOneForward({ page, button, row, stateOf, waitState }) {
  await row('svc/redis').getByRole('switch').click();
  await waitState('svc/redis', 'stopped');
  check('Einzelner Forward lässt sich stoppen', (await redisPing(REDIS_PORT)) === null && (await stateOf('svc/payment-api')) === 'active');
  check('Profil läuft dabei weiter', (await page.locator('.side .nav[data-profile] .count').innerText()) === '1/2' && (await button('Stoppen').count()) === 1);
  await row('svc/redis').getByRole('switch').click();
  await waitState('svc/redis', 'active');
  check('Einzelner Forward lässt sich wieder starten', (await redisPing(REDIS_PORT)) === '+PONG');
}

/** Endet der Pod, wechselt der Forward von selbst, ohne dass jemand zugreift. */
async function podRestart({ row, stateOf }) {
  const dot = row('svc/payment-api').locator('[data-state]');
  const podBefore = await dot.getAttribute('data-pod');
  check('Der Punkt verrät den Pod hinter dem Forward', /^payment-api-/.test(podBefore), podBefore);
  oc('delete', 'pod', '-n', 'payments-dev', podBefore, '--wait=false');
  const switched = await until(async () => {
    const podNow = await dot.getAttribute('data-pod');
    return (await stateOf('svc/payment-api')) === 'active' && podNow && podNow !== podBefore;
  }, 30000, 200);
  check('Forward wechselt nach Pod-Neustart von selbst den Pod', !!switched);
  check('Die erste Verbindung danach gelingt', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
  check('Neuaufbau wird mitgezählt', Number(await row('svc/payment-api').getAttribute('data-restarts')) >= 1);
  check('Der andere Forward blieb dabei aktiv', (await stateOf('svc/redis')) === 'active');
}

/** Der Cluster-Browser kennt vorhandene Forwards. */
async function knownForwards({ page, openCluster }) {
  await openCluster();
  await page.getByRole('tab', { name: /Services/ }).click();
  const done = page.locator('[data-service="payment-api"] .chip.done');
  await done.waitFor({ timeout: 10000 });
  check('Vorhandener Forward ist am Service markiert', (await done.innerText()).replace(/\s+/g, ' ').includes(`8080 → ${API_PORT}`));
  await done.click();
  await checkVisible('Klick darauf führt zum Profil', 5000, page.getByRole('heading', { name: 'SIT payments' }));
}

/** Stoppen räumt die Prozesse weg; ist der lokale Port belegt, wartet der Forward, bis er frei ist. */
async function stopAndBusyPort({ button, row, waitState, shot }) {
  await button('Stoppen').click();
  await waitState('svc/payment-api', 'stopped', 10000);
  check('Nach dem Stoppen ist der Port zu', (await httpGet(API_PORT)) === null);
  check('Nach dem Stoppen läuft kein port-forward mehr', portForwards() === 0, portForwards());

  const blocker = net.createServer();
  await new Promise((r) => blocker.listen(API_PORT, '127.0.0.1', r));
  try {
    await button('Starten').click();
    await waitState('svc/payment-api', 'port_busy', 10000);
    const busyText = (await row('svc/payment-api').innerText()).replace(/\s+/g, ' ');
    check('Belegter Port wird gemeldet, mit Verursacher', busyText.includes(`Port ${API_PORT} ist belegt`), busyText);
    await shot('06-port-belegt');
  } finally {
    await new Promise((r) => blocker.close(r));
  }
  await waitState('svc/payment-api', 'active', 15000);
  check('Sobald der Port frei ist, startet der Forward von selbst', (await httpGet(API_PORT)) === 'payment-api in payments-dev');
}

/** Bearbeiten im laufenden Betrieb, eine ungültige Eingabe und ein Service, den es nicht gibt. */
async function editWhileRunning({ page, button, field, menu, row, waitState, shot }) {
  await menu('Bearbeiten');
  await field(page.locator('.fwedit').first(), 'Lokaler Port').fill(String(EDITED_PORT));
  await button('Speichern').click();
  await waitState('svc/payment-api', 'active');
  check('Geänderter Port gilt sofort', (await httpGet(EDITED_PORT)) === 'payment-api in payments-dev' && (await httpGet(API_PORT)) === null);

  await menu('Bearbeiten');
  await field(page.locator('.fwedit').first(), 'Ziel').fill('--kubeconfig=/etc/passwd');
  await button('Speichern').click();
  await checkVisible('Ungültiges Ziel wird abgelehnt und erklärt', 5000, page.getByText('ist kein gültiges Ziel'));
  await button('Abbrechen').click();

  // Ein nicht vorhandener Service: Fehler sichtbar, kein Absturz.
  await menu('Duplizieren');
  await field(page, 'Name').fill('Kaputt');
  await page.locator('.fwedit').nth(1).getByRole('button', { name: 'Forward entfernen' }).click();
  await field(page.locator('.fwedit').first(), 'Ziel').fill('svc/gibt-es-nicht');
  await field(page.locator('.fwedit').first(), 'Lokaler Port').fill('18099');
  await button('Speichern').click();
  await button('Starten').click();
  await waitState('svc/gibt-es-nicht', 'reconnecting', 15000);
  const missing = (await row('svc/gibt-es-nicht').innerText()).replace(/\s+/g, ' ');
  check('Fehlender Service: Meldung von oc wird gezeigt', /not found/i.test(missing), missing);
  await shot('07-fehler');
  await button('Stoppen').click();
  await button('Mehr').click();
  await page.getByRole('menuitem', { name: 'Löschen', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Wirklich löschen?' }).click();
  await until(async () => (await page.locator('.side .nav[data-profile]').count()) === 1, 5000);
  check('Löschen fragt nach und entfernt das Profil', (await page.locator('.side .nav[data-profile]').count()) === 1);
}

/** Eine Adresse außerhalb des Namespace, über einen Pod. */
async function outsideAddress({ page, button, field, menu, row, waitState, shot }) {
  const EXT_PORT = 18391;
  const extHost = 'payment-api.payments-test.svc.cluster.local';
  await menu('Bearbeiten');
  await button('Externe Adresse').click();
  const extRow = page.locator('.fwedit.ext');
  await field(extRow, 'Adresse').fill(extHost);
  await field(extRow, 'Über Pod').fill('sts/redis');
  await field(extRow, 'Port an der Adresse').pressSequentially('8080');
  await page.keyboard.press('Tab');
  check('Für die externe Adresse wird ein lokaler Port vorgeschlagen', (await field(extRow, 'Lokaler Port').inputValue()) !== '');
  await field(extRow, 'Lokaler Port').fill(String(EXT_PORT));
  await shot('07b-externe-adresse');
  await button('Speichern').click();
  await waitState(`${extHost}:8080`, 'active', 30000);
  check('Die Adresse außerhalb ist über den Pod erreichbar', (await httpGet(EXT_PORT)) === 'payment-api in payments-test');
  const extText = (await row(`${extHost}:8080`).innerText()).replace(/\s+/g, ' ');
  const extPod = await row(`${extHost}:8080`).locator('[data-state]').getAttribute('data-pod');
  check('Die Zeile nennt Adresse und Pod', extText.includes('über sts/redis') && extPod === 'redis-0', `${extText} / ${extPod}`);
  await shot('07c-extern-aktiv');
  await menu('Bearbeiten');
  await page.locator('.fwedit.ext').getByRole('button', { name: 'Forward entfernen' }).click();
  await button('Speichern').click();
  await waitState('svc/payment-api', 'active');
  check('Ohne die Zeile ist ihr Port wieder zu', (await httpGet(EXT_PORT)) === null && (await page.locator('.fwd').count()) === 2);
}

async function quickSearch({ page, shot }) {
  await page.keyboard.press('Control+k');
  await page.locator('.palette input').fill('payments-test');
  await page.locator('.result', { hasText: 'Namespace' }).waitFor({ timeout: 5000 });
  await shot('08-suche');
  await page.keyboard.press('Enter');
  await checkVisible('Schnellsuche springt zu einem Namespace', 15000, page.getByRole('heading', { name: 'payments-test' }), page.locator('[data-pod^="payment-api-"]').first());
  await page.keyboard.press('Control+k');
  await page.locator('.palette input').fill('sit payments stoppen');
  await page.keyboard.press('Enter');
  check('Schnellsuche schaltet ein Profil', !!(await until(() => httpGet(EDITED_PORT).then((b) => b === null), 10000)));
}

/** Ein Profil teilen, als Zeile und als Datei, und wieder importieren, auch aus einem fremden Cluster. */
async function shareAndImport({ page, configDir, button, field, menu, clipboard, shot }) {
  const decodeLine = (line) => JSON.parse(Buffer.from(line.replace(/^.*?ocdeck-profil:/s, '').trim(), 'base64url').toString('utf8'));
  const toLine = (data) => 'ocdeck-profil:' + Buffer.from(JSON.stringify(data)).toString('base64url');
  const profileForm = page.locator('form.page');
  const profileNav = page.locator('.side .nav[data-profile]');
  await profileNav.first().click();
  await page.getByRole('heading', { name: 'SIT payments' }).waitFor({ timeout: 5000 });
  await menu('Teilen');
  await page.locator('.toast', { hasText: 'Profil zum Teilen kopiert' }).waitFor({ timeout: 3000 });
  const line = await clipboard();
  const sharedData = decodeLine(line);
  const kindServer = (await get('/contexts')).body.contexts.find((c) => c.name === 'kind-ocdeck-dev')?.server;
  check('Teilen kopiert eine einzige Zeile', /^ocdeck-profil:[A-Za-z0-9_-]+$/.test(line), line.slice(0, 40));
  check(
    'Geteilt werden Cluster-Adresse, Namespace und Forwards',
    sharedData.server === kindServer && sharedData.namespace === 'payments-dev' && sharedData.forwards.length === 2,
    JSON.stringify(sharedData).slice(0, 120),
  );
  check(
    'Nicht geteilt: Kontext, Properties-Datei, Kennungen und Secret-Werte',
    !('context' in sharedData) && !('properties_file' in sharedData) && !line.includes('uebungs-passwort') && !JSON.stringify(sharedData).includes('uebungs-passwort') && sharedData.forwards.every((f) => !('id' in f)) && sharedData.forwards[1].property.includes('{secret:postgres-credentials/password}'),
  );
  const [profileDownload] = await Promise.all([page.waitForEvent('download'), menu('Als Datei speichern')]);
  const fileData = JSON.parse(fs.readFileSync(await profileDownload.path(), 'utf8'));
  check('Als Datei speichern liefert dasselbe Profil', profileDownload.suggestedFilename() === 'sit-payments.ocdeck.json' && JSON.stringify(fileData) === JSON.stringify(sharedData), profileDownload.suggestedFilename());

  await button('Profil importieren').click();
  const importWin = page.getByRole('dialog', { name: 'Profil importieren' });
  await importWin.getByLabel('Geteiltes Profil').fill('Hallo, hier ist nichts zum Importieren');
  await importWin.getByRole('button', { name: 'Weiter' }).click();
  check('Import erklärt, wenn der Text kein Profil ist', (await importWin.locator('.banner.err').innerText()).includes('kein geteiltes ocdeck-Profil'));
  await importWin.getByLabel('Geteiltes Profil').fill(`Schau mal, mein Profil:\n${line}\nGruß`);
  await importWin.getByRole('button', { name: 'Weiter' }).click();
  await profileForm.waitFor({ timeout: 3000 });
  check(
    'Import öffnet den Editor mit dem passenden eigenen Kontext',
    (await field(profileForm, 'Name').inputValue()) === 'SIT payments' && (await profileForm.locator('select').first().inputValue()) === 'kind-ocdeck-dev' && (await field(profileForm, 'Namespace').inputValue()) === 'payments-dev' && (await profileForm.locator('.fwedit').count()) === 2,
  );
  check('Import übernimmt keine Properties-Datei', (await page.getByLabel('Properties-Datei').inputValue()) === '' && (await profileForm.locator('.banner', { hasText: 'Importiert' }).count()) === 1);
  await shot('19-import');
  await field(profileForm, 'Name').fill('SIT payments (Kollege)');
  await button('Speichern').click();
  await until(async () => (await profileNav.count()) === 2, 5000);
  const afterImport = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles;
  const imported = afterImport.find((p) => p.name === 'SIT payments (Kollege)');
  check(
    'Gespeichert ist ein neues Profil mit eigenem Kontext und neuen Kennungen',
    afterImport.length === 2 && imported?.context === 'kind-ocdeck-dev' && imported.properties_file === '' && imported.forwards.length === 2 && imported.forwards.every((f) => !afterImport[0].forwards.some((o) => o.id === f.id)),
  );

  await button('Profil importieren').click();
  await importWin.getByLabel('Geteiltes Profil').fill(toLine({ ...sharedData, server: 'https://api.anderer-cluster.example:6443', cluster: 'anderer' }));
  await importWin.getByRole('button', { name: 'Weiter' }).click();
  await profileForm.locator('.banner.warn', { hasText: 'noch keinen Kontext' }).waitFor({ timeout: 3000 });
  check('Fremder Cluster: Import sagt, dass erst oc login nötig ist', (await profileForm.locator('select').first().inputValue()) === '' && (await profileForm.locator('.banner.warn code').last().innerText()) === 'oc login https://api.anderer-cluster.example:6443');
  await button('Abbrechen').click();

  await page.getByRole('heading', { name: 'SIT payments (Kollege)' }).waitFor({ timeout: 5000 });
  await button('Mehr').click();
  await page.getByRole('menuitem', { name: 'Löschen', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Wirklich löschen?' }).click();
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
