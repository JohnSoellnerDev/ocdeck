// End-to-End-Test: startet das echte ocdeck gegen den Übungs-Cluster und bedient die
// Oberfläche in einem Browser ohne Fenster. Die Abschnitte laufen nacheinander in derselben Seite
// (Reihenfolge ganz unten) und machen dort weiter, wo der vorige aufgehört hat; was sie sonst
// teilen, bekommen sie ausdrücklich übergeben.
//
// Aufruf:  node tests/e2e.cjs            (nach dev/cluster-up.sh und einem Build)
// Braucht: playwright-core (Pfad über PLAYWRIGHT_CORE) und einen Chromium (CHROMIUM_BIN).

const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { PORTS, TOKEN, brokenDemo, check, client, httpGet, oc, ocProcesses, run, startOcdeck, until, workDir } = require('./harness.cjs');
const { appSource, createProject, fromCluster, localMark, prepareStep, startApp } = require('./checkout.cjs');
const { fakeIde } = require('./ide.cjs');

const SHOTS = process.env.SHOTS || path.join(os.tmpdir(), 'ocdeck-e2e-shots');
const PORT = PORTS.e2e;
const API_PORT = 18081;
/** Dorthin legt der Test den Forward zu payment-api im laufenden Betrieb um (siehe `editWhileRunning`). */
const EDITED_PORT = API_PORT + 1;
const REDIS_PORT = 16379;
/** Die Properties des Profils „SIT payments“, wie die Vorschau sie zeigt und mit eingesetztem Secret. */
const PROPS = `payment.api.base-url=http://localhost:${API_PORT}\nspring.data.redis.password={secret:postgres-credentials/password}`;
const RESOLVED_PROPS = PROPS.replace('{secret:postgres-credentials/password}', 'uebungs-passwort');

const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core');

const { get } = client(PORT);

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

/** Prüft, ob alle `locators` binnen je `timeout` ms erscheinen; sonst steht die Meldung von Playwright dabei. */
async function checkVisible(name, timeout, ...locators) {
  for (const locator of locators) {
    const error = await locator.waitFor({ timeout }).then(() => null, (e) => e.message.split('\n').slice(0, 3).join(' | '));
    if (error) return check(name, false, error);
  }
  check(name, true);
}
const portForwards = () => ocProcesses(/port-forward /);

let browser = null;
const blocker = net.createServer();

/** Räumt auf, was nur dieser Test startet; ocdeck und seinen Ordner übernimmt `run`. */
async function cleanup() {
  try {
    brokenDemo(0);
  } catch {
    // Der Cluster ist dann ohnehin nicht erreichbar.
  }
  blocker.close();
  await browser?.close();
}

/**
 * Startet ocdeck und den Browser mit der Seite. Liefert, was die Abschnitte teilen: ocdeck, die Seite,
 * was sie an Verkehr und Fehlern gesehen hat, und Griffe in die Oberfläche.
 */
async function setUp() {
  fs.mkdirSync(SHOTS, { recursive: true });
  console.log(`Bildschirmfotos: ${SHOTS}`);
  const configDir = workDir('e2e');
  const server = await startOcdeck({ port: PORT, configDir });

  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_BIN });
  const context = await browser.newContext({ viewport: { width: 1180, height: 760 }, colorScheme: 'dark' });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: `http://127.0.0.1:${PORT}` });
  // Alles, was die Oberfläche lädt oder anspricht, muss vom lokalen ocdeck kommen.
  const own = (url) => new RegExp(`^(http|ws)://127\\.0\\.0\\.1:${PORT}/`).test(url) || /^(data|blob|about):/.test(url);
  const traffic = { total: 0, foreign: [] };
  const record = (url) => {
    traffic.total += 1;
    if (!own(url)) traffic.foreign.push(url);
  };
  context.on('request', (r) => record(r.url()));
  const page = await context.newPage();
  page.on('websocket', (ws) => record(ws.url()));
  const pageErrors = [];
  page.on('pageerror', (e) => pageErrors.push(e.message));
  page.on('console', (m) => m.type() === 'error' && pageErrors.push(m.text()));

  const row = (target) => page.locator(`[data-forward="${target}"]`);
  const stateDot = (target, state) => row(target).locator(`[data-state="${state}"]`);
  const button = (name) => page.getByRole('button', { name, exact: true });
  return {
    configDir,
    server,
    page,
    traffic,
    pageErrors,
    shot: (name) => page.screenshot({ path: path.join(SHOTS, name + '.png'), animations: 'disabled' }),
    clipboard: () => page.evaluate(() => navigator.clipboard.readText()),
    button,
    field: (scope, name) => scope.getByLabel(name, { exact: true }),
    menu: async (item) => {
      await button('Mehr').click();
      await page.getByRole('menuitem', { name: item, exact: true }).click();
    },
    openCluster: () => page.locator('.side').getByRole('button', { name: 'Cluster', exact: true }).click(),
    /** Die Zeile eines Forwards im Profil, mit seinem Zustand. */
    row,
    stateOf: (target) => row(target).locator('[data-state]').getAttribute('data-state'),
    stateDot,
    waitState: (target, state, timeout = 20000) => stateDot(target, state).waitFor({ timeout }),
    /** Die Pods eines Dienstes in der Pod-Liste. */
    group: (name) => page.locator(`[data-workload="${name}"]`),
    /** Die Details eines Pods; sie liegen über der Liste. */
    panel: page.locator('.panel'),
  };
}

/** Griffe in das Fenster mit den Dateien eines Pods. */
function fileWindow({ page, panel }) {
  const fwin = page.locator('.filewin');
  return {
    fwin,
    entry: (name) => fwin.locator(`.entry[data-entry="${name}"]`),
    editor: fwin.locator('textarea.editor'),
    /** Öffnet die Dateien eines Pods aus der Pod-Liste. */
    openFilesOf: async (pod) => {
      await page.locator(`[data-pod="${pod}"]`).click();
      await panel.getByRole('button', { name: 'Dateien', exact: true }).click();
    },
    /** Springt über das Feld „Pfad öffnen“ zu einem Ordner oder einer Datei. */
    go: async (target) => {
      await fwin.getByLabel('Pfad öffnen').fill(target);
      await fwin.getByLabel('Pfad öffnen').press('Enter');
    },
  };
}

async function apiGuard() {
  const noToken = await fetch(`http://127.0.0.1:${PORT}/api/profiles`);
  check('API ohne Token wird abgewiesen', noToken.status === 401);
  const wrongHost = await new Promise((resolve) => {
    http
      .get({ host: '127.0.0.1', port: PORT, path: '/api/profiles', headers: { host: 'evil.example', 'x-ocdeck-token': TOKEN } }, (r) => resolve(r.statusCode))
      .on('error', () => resolve(0));
  });
  check('API mit fremdem Host-Kopf wird abgewiesen', wrongHost === 401);
}

/** Start ohne und mit Link. */
async function startLink({ page, shot }) {
  await page.goto(`http://127.0.0.1:${PORT}/`);
  await checkVisible('Ohne Start-Link erklärt die Seite, was fehlt', 5000, page.getByText('Start-Link'));

  await page.goto(`http://127.0.0.1:${PORT}/#t=${TOKEN}`);
  await page.reload();
  await page.locator('.ctx[data-login="ok"]').waitFor({ timeout: 15000 });
  check('Anmeldung wird erkannt', (await page.locator('.ctx').getAttribute('title')).includes('kubernetes-admin'));
  check('Token steht nicht mehr in der Adresszeile', !page.url().includes(TOKEN));
  await page.getByText('Noch kein Profil').waitFor();
  const credit = (await page.locator('.side .credit').textContent()).trim();
  check('Seitenleiste nennt Version und Urheber', /^ocdeck \d+\.\d+\.\d+ · © 2026 John Söllner$/.test(credit), credit);
  await shot('01-leer');
}

async function browseCluster({ page, button, openCluster, shot }) {
  await openCluster();
  await button('payments-dev').click();
  await page.locator('[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
  const podRows = await page.locator('[data-pod]').count();
  check('Pods von payments-dev werden gelistet', podRows >= 5, `${podRows} Zeilen`);
  const crash = page.locator('[data-pod^="notification-worker-"] .status');
  await until(async () => /CrashLoopBackOff|Error/.test(await crash.innerText()), 60000, 1000);
  const crashText = await crash.innerText();
  check('Abstürzender Pod ist rot markiert', /CrashLoopBackOff|Error/.test(crashText) && (await crash.getAttribute('class')).includes('err'), crashText);
  await page.getByLabel('Namespace suchen').fill('test');
  check('Namespace-Suche filtert', (await page.locator('.nsrow').count()) === 1);
  await page.getByLabel('Namespace suchen').fill('');
  await page.locator('.nsrow', { hasText: 'payments-dev' }).hover();
  await page.locator('.nsrow', { hasText: 'payments-dev' }).getByRole('button', { name: 'Als Favorit merken' }).click();
  const favFirst = await until(async () => (await page.locator('.nsrow').first().innerText()).trim() === 'payments-dev', 5000);
  check('Favoriten stehen oben', !!favFirst);
  await shot('02-pods');
}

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

  await new Promise((r) => blocker.listen(API_PORT, '127.0.0.1', r));
  await button('Starten').click();
  await waitState('svc/payment-api', 'port_busy', 10000);
  const busyText = (await row('svc/payment-api').innerText()).replace(/\s+/g, ' ');
  check('Belegter Port wird gemeldet, mit Verursacher', busyText.includes(`Port ${API_PORT} ist belegt`), busyText);
  await shot('06-port-belegt');
  await new Promise((r) => blocker.close(r));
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

/** Pods nach Dienst gruppiert, die Details eines abstürzenden Pods und Logs, auch die des vorigen Laufs. */
async function podsAndLogs({ page, button, openCluster, group, panel, shot }) {
  await openCluster();
  await button('payments-dev').click();
  await page.getByRole('tab', { name: /Pods/ }).click();
  await group('payment-api').waitFor({ timeout: 15000 });
  await until(async () => /2\/2/.test(await group('payment-api').innerText()), 60000, 500);
  check('Pods sind nach Dienst gruppiert', /payment-api\s*2\/2/.test((await group('payment-api').innerText()).replace(/\n/g, ' ')));
  await page.locator('[data-pod^="notification-worker-"]').click();
  await checkVisible('Pod-Details nennen das Ende des letzten Laufs', 10000, panel.getByText('Zuletzt: Error, Exit-Code 1'));
  check('Pod-Details zeigen die Ereignisse', (await panel.getByText('BackOff').count()) > 0);
  await shot('10-pod-details');

  await panel.getByRole('button', { name: 'Vorheriger Lauf' }).click();
  const logview = page.locator('.logview');
  // Direkt nach einem Absturz liefert der Cluster die alten Logs für ein paar Sekunden nicht
  // ("unable to retrieve container logs"); dann später noch einmal anfordern.
  const previousShown = await until(async () => {
    if ((await logview.getByText('SMTP_HOST ist nicht gesetzt').count()) > 0) return true;
    if ((await logview.getByText('unable to retrieve container logs').count()) === 0) return false;
    await button('Zurück zu den laufenden Logs').click();
    await page.getByRole('tab', { name: /Pods/ }).click();
    await page.locator('[data-pod^="notification-worker-"]').click();
    await panel.getByRole('button', { name: 'Vorheriger Lauf' }).click();
    return false;
  }, 60000, 4000);
  if (!previousShown) await logview.getByText('SMTP_HOST ist nicht gesetzt').first().waitFor({ timeout: 1000 });
  check('Logs des vorherigen Laufs', (await page.locator('.chipnote').count()) === 1);
  await button('Zurück zu den laufenden Logs').click();
  await page.getByLabel('Pods auswählen').selectOption('all');
  await checkVisible('Live-Logs aller Pods in einer Ansicht', 15000, logview.getByText('Ready to accept connections').first(), logview.getByText('server is listening').first());
  await page.waitForTimeout(500);
  // Verglichen wird der volle Zeitstempel: Die angezeigte Uhrzeit allein springt über Mitternacht zurück.
  const stamps = await logview.locator('.lt').evaluateAll((els) => els.map((e) => ({ at: e.dataset.t, shown: e.textContent })));
  const times = stamps.map((s) => s.at);
  const disorder = times.findIndex((t, i) => !t || (i > 0 && times[i - 1] > t));
  check('Zeilen stehen in zeitlicher Reihenfolge', times.length > 3 && disorder === -1, `${times.length} Zeilen, Bruch bei ${disorder}: ${times[disorder - 1]} > ${times[disorder]}`);
  const otherDay = (iso) => new Date(iso).toDateString() !== new Date().toDateString();
  const wrongDay = stamps.find((s) => /^\d\d\.\d\d\. /.test(s.shown) !== otherDay(s.at));
  check('Zeilen von einem anderen Tag zeigen das Datum', !wrongDay, JSON.stringify(wrongDay));
  await page.getByLabel('Logs filtern').fill('Ready to accept');
  const filtered = await logview.locator('.ll').allInnerTexts();
  check('Filter zeigt nur passende Zeilen', filtered.length >= 1 && filtered.every((l) => l.includes('Ready to accept')), filtered.length + ' Zeilen');
  await page.getByLabel('Logs filtern').fill('');
  await shot('11-logs');
  // Ab hier dürfen die kaputten Dienste anlaufen; bis zur Diagnose sind sie in ihrem Fehler angekommen.
  brokenDemo(1);
}

/** ConfigMaps und Secrets des Namespace, dann der Vergleich mit payments-test. */
async function configAndCompare({ page, button, shot }) {
  await page.getByRole('tab', { name: 'Konfiguration' }).click();
  await page.locator('[data-config="payment-api-config"] .chead').click();
  check('ConfigMap zeigt ihre Werte', /LOG_LEVEL\s*DEBUG/.test((await page.locator('[data-config="payment-api-config"]').innerText()).replace(/\n/g, ' ')));
  const secretBox = page.locator('[data-secret="postgres-credentials"]');
  await secretBox.locator('.chead').click();
  check('Secret-Werte sind zunächst verdeckt', !(await secretBox.innerText()).includes('uebungs-passwort'));
  await button('password anzeigen').click();
  await secretBox.getByText('uebungs-passwort').waitFor({ timeout: 5000 });
  await button('password verbergen').click();
  check('Secret-Wert lässt sich auf- und wieder zudecken', !(await secretBox.innerText()).includes('uebungs-passwort'));

  await page.getByRole('tab', { name: 'Vergleich' }).click();
  await page.locator('[data-compare="payment-api"]').waitFor({ timeout: 15000 });
  check('Vergleich schlägt das Gegenstück vor', (await page.getByLabel('Namespace zum Vergleich').inputValue()) === 'payments-test');
  const rowClass = async (name) => (await page.locator(`[data-compare="${name}"]`).getAttribute('class')) || '';
  check('Gleiche Version ist nicht markiert, ein fehlender Dienst schon', !(await rowClass('payment-api')).includes('diff') && (await rowClass('redis')).includes('diff'));
  const cmpConfig = page.locator('[data-compare-config="payment-api-config"]');
  await cmpConfig.locator('.chead').click();
  const cmpText = (await cmpConfig.innerText()).replace(/\s+/g, ' ');
  check('ConfigMap-Unterschiede stehen nebeneinander', /2 anders/.test(cmpText) && /LOG_LEVEL DEBUG INFO/.test(cmpText) && /FEATURE_INSTANT_PAYMENTS true fehlt/.test(cmpText), cmpText);
  await shot('12-vergleich');
}

/** Skalieren, neu starten und einen Pod löschen. */
async function workloadActions({ page, group, panel }) {
  await page.getByRole('tab', { name: /Pods/ }).click();
  const ledgerPods = page.locator('[data-pod^="ledger-service-"]');
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'Einen Pod mehr' }).click();
  await group('ledger-service').getByRole('button', { name: 'Auf 2 skalieren' }).click();
  check('Skalieren über die Oberfläche', !!(await until(async () => (await ledgerPods.count()) === 2, 30000)));
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'Einen Pod weniger' }).click();
  await group('ledger-service').getByRole('button', { name: 'Auf 1 skalieren' }).click();
  await until(async () => (await ledgerPods.count()) === 1 && /1\/1/.test(await group('ledger-service').innerText()), 60000, 500);
  const ledgerBefore = await ledgerPods.first().getAttribute('data-pod');
  await group('ledger-service').hover();
  await group('ledger-service').getByRole('button', { name: 'Neu starten', exact: true }).click();
  await group('ledger-service').getByRole('button', { name: 'Neu starten?' }).click();
  check('Neustart über die Oberfläche tauscht den Pod', !!(await until(async () => (await page.locator(`[data-pod="${ledgerBefore}"]`).count()) === 0, 60000, 500)));

  const victim = await page.locator('[data-pod^="payment-api-"]').first().getAttribute('data-pod');
  await page.locator(`[data-pod="${victim}"]`).click();
  await panel.getByRole('button', { name: 'Pod löschen' }).click();
  await panel.getByRole('button', { name: 'Wirklich löschen?' }).click();
  const gone = await until(async () => (await page.locator(`[data-pod="${victim}"]`).count()) === 0, 60000, 500);
  check('Pod löschen über die Oberfläche', !!gone && (await panel.count()) === 0);
}

async function terminal({ page, button, panel, shot }) {
  await page.locator('[data-pod="redis-0"]').click();
  await panel.getByRole('button', { name: 'Shell', exact: true }).click();
  await page.locator('.xterm').waitFor({ timeout: 10000 });
  await page.waitForTimeout(1500);
  await page.keyboard.type('echo ok-$((20+3))\n');
  check('Terminal im Pod führt Befehle aus', !!(await until(async () => /ok-23/.test(await page.locator('.xterm-rows').innerText()), 10000)));
  await shot('13-terminal');
  await button('Terminal schließen').click();
  check('Terminal schließt sauber', (await page.locator('.termwin').count()) === 0 && !!(await until(() => ocProcesses(/exec --stdin --tty/) === 0, 5000)));
  await button('Details schließen').click();
}

/** Dateien im Container: ansehen, bearbeiten, hoch- und herunterladen, löschen. Liefert den Pod dafür. */
async function containerFiles(t) {
  const { page, button, shot } = t;
  const { fwin, entry, editor, openFilesOf, go } = fileWindow(t);
  const inReport = (cmd) => oc('exec', '-n', 'payments-dev', `deploy/report-service`, '--', 'sh', '-c', cmd);
  const reportPod = await page.locator('[data-pod^="report-service-"]').first().getAttribute('data-pod');
  await openFilesOf(reportPod);
  await entry('config').waitFor({ timeout: 15000 });
  const crumbText = async () => (await fwin.locator('.crumbs').innerText()).replace(/\s/g, '');
  check('Dateien öffnen im Arbeitsverzeichnis', (await crumbText()) === '/app', await crumbText());
  check('Der Baum ist bis dorthin aufgeklappt', (await fwin.locator('.name[data-path="/app/data"]').count()) === 1 && (await fwin.locator('.name[data-path="/etc"]').count()) === 1);
  await entry('data').locator('.name').click();
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  check('Ordner zeigt Größe, Datum, Rechte und Besitzer', /NOTES\.md\s+52 B\s+\d\d\.\d\d\.\d\d, \d\d:\d\d\s+rw-r--r--\s+1000:1000/.test(await entry('NOTES.md').innerText()), (await entry('NOTES.md').innerText()).replace(/\n/g, ' | '));
  await fwin.locator('.name[data-path="/app/data/reports"]').click();
  await entry('2026-11.csv').waitFor({ timeout: 10000 });
  await shot('14-dateien');

  await entry('2026-11.csv').locator('.name').click();
  await editor.waitFor({ timeout: 10000 });
  check('Datei öffnet im Editor', (await editor.inputValue()).startsWith('datum;umsatz;buchungen'));
  await editor.press('Control+End');
  await editor.pressSequentially('2026-12-01;19020.75;431\n');
  await button('Speichern').waitFor({ timeout: 3000 });
  await shot('15-datei-bearbeiten');
  await page.keyboard.press('Control+s');
  await page.getByText('Gespeichert').waitFor({ timeout: 10000 });
  check('Speichern (Strg+S) schreibt in den Pod', inReport('cat /app/data/reports/2026-11.csv').includes('2026-12-01;19020.75;431'));

  // Jemand ändert die Datei im Pod, während sie offen ist.
  inReport('sleep 1; echo "2026-12-02;1;1" >> /app/data/reports/2026-11.csv');
  await editor.press('Control+End');
  await editor.pressSequentially('lokal\n');
  await button('Speichern').click();
  await fwin.getByText('inzwischen im Container geändert').waitFor({ timeout: 10000 });
  check('Änderung im Pod wird beim Speichern erkannt', !inReport('cat /app/data/reports/2026-11.csv').includes('lokal'));
  await button('Neu laden').click();
  check('Neu laden zeigt den Stand im Pod', !!(await until(async () => (await editor.inputValue()).includes('2026-12-02;1;1'), 10000)));

  // Ungespeichertes geht nicht stillschweigend verloren.
  await editor.press('Control+End');
  await editor.pressSequentially('nicht speichern\n');
  await fwin.locator('.name[data-path="/app/data/NOTES.md"]').click();
  await fwin.locator('.bar').waitFor({ timeout: 3000 });
  check('Wechsel mit ungespeicherten Änderungen fragt nach', (await editor.inputValue()).includes('nicht speichern'));
  await fwin.locator('.bar').getByRole('button', { name: 'Verwerfen' }).click();
  check('Verwerfen wechselt zur anderen Datei', !!(await until(async () => (await editor.inputValue()).includes('jeden Morgen'), 10000)));

  // Scheitert das Lesen des Ordners, nennt „Gehe zu“ diesen Fehler, statt die Datei für fehlend zu halten.
  const failure = 'Ordner im Test nicht lesbar';
  await page.route(
    (url) => url.pathname === '/api/files/list' && url.searchParams.get('paths') === '/app/data',
    (route) => route.fulfill({ status: 502, contentType: 'application/json', body: JSON.stringify({ error: { kind: 'other', message: failure } }) }),
    { times: 1 },
  );
  await go('/app/data/fehlt.txt');
  await checkVisible('„Gehe zu“ zeigt den Fehler beim Lesen des Ordners, nicht „gibt es nicht“', 10000, page.locator('.toast', { hasText: failure }));

  await go('/app/config/application.yaml');
  await fwin.getByText('Nur lesbar').waitFor({ timeout: 10000 });
  check('Eingebundene ConfigMap ist nur lesbar', (await editor.getAttribute('readonly')) !== null && (await editor.inputValue()).includes('currency: EUR'));
  await go('/app/data/cache/export.log');
  await fwin.getByText('zu groß für die Ansicht').waitFor({ timeout: 10000 });
  await shot('16-datei-gross');
  const [download] = await Promise.all([page.waitForEvent('download', { timeout: 20000 }), fwin.locator('.fempty').getByRole('button', { name: 'Herunterladen' }).click()]);
  const downloaded = fs.readFileSync(await download.path());
  check('Große Datei lässt sich herunterladen', download.suggestedFilename() === 'export.log' && downloaded.length > 2 * 1024 * 1024 && downloaded.subarray(0, 6).toString() === '1\n2\n3\n', `${downloaded.length} Bytes`);

  await go('/app/data');
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  const upload = { name: 'hallo.txt', mimeType: 'text/plain', buffer: Buffer.from('Hallo aus dem Test\n') };
  await fwin.locator('input[type=file]').setInputFiles(upload);
  await entry('hallo.txt').waitFor({ timeout: 10000 });
  check('Hochladen legt die Datei im Pod an', inReport('cat /app/data/hallo.txt') === 'Hallo aus dem Test\n');
  await fwin.locator('input[type=file]').setInputFiles({ ...upload, buffer: Buffer.from('Zweite Fassung\n') });
  await fwin.getByText('gibt es in diesem Ordner schon').waitFor({ timeout: 10000 });
  check('Gleicher Name wird nicht ungefragt ersetzt', inReport('cat /app/data/hallo.txt') === 'Hallo aus dem Test\n');
  await fwin.getByRole('button', { name: 'Ersetzen' }).click();
  check('Ersetzen nach Rückfrage', !!(await until(() => inReport('cat /app/data/hallo.txt') === 'Zweite Fassung\n', 10000)));
  await entry('hallo.txt').hover();
  await entry('hallo.txt').getByRole('button', { name: 'hallo.txt löschen' }).click();
  await entry('hallo.txt').getByRole('button', { name: 'Löschen?' }).click();
  check('Datei löschen nach Rückfrage', !!(await until(async () => (await entry('hallo.txt').count()) === 0, 10000)));
  await fwin.getByRole('button', { name: 'Neuer Ordner' }).click();
  await fwin.getByLabel('Name des neuen Ordners').fill('archiv');
  await fwin.getByRole('button', { name: 'Anlegen' }).click();
  await entry('archiv').waitFor({ timeout: 10000 });
  await entry('archiv').locator('.name').click();
  await fwin.getByRole('button', { name: 'Ordner löschen' }).click();
  await fwin.getByRole('button', { name: 'Ordner samt Inhalt löschen?' }).click();
  check('Ordner anlegen und wieder löschen', !!(await until(async () => (await entry('archiv').count()) === 0 && (await crumbText()) === '/app/data', 10000)));
  await button('Dateien schließen').click();
  check('Dateien schließen', (await fwin.count()) === 0);
  await button('Details schließen').click();

  const noShellPod = await page.locator('[data-pod^="ledger-service-"]').first().getAttribute('data-pod');
  await openFilesOf(noShellPod);
  await checkVisible('Container ohne Shell: Meldung statt leerer Ansicht', 15000, fwin.getByText('keine Shell'));
  await shot('17-dateien-ohne-shell');
  await page.keyboard.press('Escape');
  check('Escape schließt die Dateien', !!(await until(async () => (await fwin.count()) === 0, 3000)));
  await button('Details schließen').click();
  return reportPod;
}

/** Warum läuft der Pod nicht? Die Diagnose in den Details und, ohne Pod, an der Gruppe. */
async function diagnosis({ page, button, group, panel, shot }) {
  const why = panel.locator('[data-why]');
  await page.locator('[data-pod^="notification-worker-"]').click();
  await why.waitFor({ timeout: 10000 });
  check('Diagnose nennt den Absturz', (await why.innerText()).includes('Der Container „worker“ stürzt ab (Exit-Code 1).'));
  check('Diagnose zeigt die letzten Log-Zeilen', !!(await until(async () => (await why.innerText()).includes('SMTP_HOST'), 20000, 500)));
  await shot('20-diagnose');
  await button('Details schließen').click();
  await button('orders-dev').click();
  await group('orders-api').waitFor({ timeout: 15000 });
  const quota = page.locator('[data-problem="batch-export"]');
  await quota.waitFor({ timeout: 15000 });
  check('Ohne Pod nennt die Gruppe die Quota', (await quota.innerText()).includes('Quota „no-besteffort“'));
  // Das Panel liegt über der Liste; vor dem nächsten Pod wird es geschlossen.
  const whyOf = async (app, keepOpen = false) => {
    await page.locator(`[data-pod^="${app}-"]`).first().click();
    await why.waitFor({ timeout: 15000 });
    const text = (await why.innerText()).replace(/\s+/g, ' ');
    if (!keepOpen) await button('Details schließen').click();
    return text;
  };
  check('Diagnose: fehlendes Secret', (await whyOf('invoice-service')).includes('Das Secret „invoice-db“ fehlt.'));
  // Ohne OOMKilled vom Cluster (siehe api.cjs) steht der Speicher als Vermutung da.
  const memory = await whyOf('pdf-renderer');
  check('Diagnose: zu wenig Speicher', /am Limit von 16Mi beendet \(OOMKilled\)|Vermutlich zu wenig Speicher: Am Limit von 16Mi/.test(memory), memory);
  check('Diagnose: Image gibt es nicht', (await whyOf('report-export')).includes('Das Image „hashicorp/http-echo:9.9.9“ gibt es nicht.'));
  const liveness = await whyOf('audit-log', true);
  check('Diagnose: Liveness-Probe mit Hinweis', liveness.includes('Die Liveness-Probe (GET /health auf Port 8080) schlägt fehl') && liveness.includes('startupProbe'), liveness);
  await until(async () => (await why.innerText()).includes('audit-log startet'), 15000, 500);
  await shot('21-diagnose-probe');
  await button('Details schließen').click();
  brokenDemo(0);
}

/** Log-Level zur Laufzeit, auch bei einem Dienst, der /loggers erst freigeben muss. */
async function logLevels({ page, group, shot }) {
  await group('orders-api').hover();
  await group('orders-api').getByRole('button', { name: 'Log-Level von orders-api' }).click();
  const logwin = page.locator('.logwin');
  await logwin.locator('[data-logger="ROOT"]').waitFor({ timeout: 30000 });
  check('Log-Level zeigen ROOT und die Gruppen', (await logwin.locator('[data-logger="sql"]').count()) === 1);
  await logwin.getByLabel('Logger suchen').fill('com.example.orders');
  const repoLevel = logwin.getByLabel('Level von com.example.orders.OrderRepository');
  await repoLevel.selectOption('DEBUG');
  const resetRepo = logwin.getByRole('button', { name: 'com.example.orders.OrderRepository zurücksetzen' });
  check('Log-Level setzen über die Oberfläche', !!(await until(async () => (await resetRepo.count()) === 1, 15000)) && (await repoLevel.inputValue()) === 'DEBUG');
  const ordersPod = (await page.locator('[data-pod^="orders-api-"]').first().getAttribute('data-pod'));
  const debugLines = () => oc('logs', ordersPod, '-n', 'orders-dev', '--since=8s').includes('INSERT INTO orders');
  check('Der Dienst schreibt danach DEBUG-Zeilen', !!(await until(debugLines, 10000, 1000)));
  await shot('22-log-level');
  await resetRepo.click();
  check('Zurücksetzen über die Oberfläche', !!(await until(async () => (await resetRepo.count()) === 0, 15000)));
  await page.keyboard.press('Escape');
  check('Escape schließt die Log-Level', (await logwin.count()) === 0);

  // Ein Dienst ohne /loggers in der Freigabe: ocdeck gibt es frei und nimmt es wieder zurück.
  const shippingEnv = () => oc('get', 'deploy/shipping-api', '-n', 'orders-dev', '-o', 'jsonpath={.spec.template.spec.containers[0].env}');
  await group('shipping-api').hover();
  await group('shipping-api').getByRole('button', { name: 'Log-Level von shipping-api' }).click();
  await logwin.locator('[data-phase="hidden"]').waitFor({ timeout: 30000 });
  check('Ohne Freigabe sagt der Dialog das', (await logwin.innerText()).includes('Der Dienst gibt /actuator/loggers nicht frei.'));
  check('… und warnt, dass ein Ingress auf den Port führt', (await logwin.locator('[data-outside]').innerText().catch(() => '')).includes('Ingress shipping-api'));
  await shot('25-log-level-freigeben');
  await logwin.getByRole('button', { name: 'Freigeben und neu starten' }).click();
  await logwin.locator('[data-logger="ROOT"]').waitFor({ timeout: 240000 });
  check('Nach der Freigabe zeigt der Dialog die Logger', shippingEnv().includes('health,info,prometheus,loggers'));
  const concealButton = logwin.getByRole('button', { name: 'Freigabe beenden' });
  check('Die Freigabe lässt sich beenden', (await concealButton.count()) === 1);
  await shot('26-log-level-freigegeben');
  await concealButton.click();
  check('Freigabe beenden schließt den Dialog und nimmt die Variable heraus', !!(await until(async () => (await logwin.count()) === 0 && !shippingEnv().includes('EXPOSURE'), 15000, 300)));
  oc('rollout', 'status', 'deploy/shipping-api', '-n', 'orders-dev', '--timeout=300s');
}

async function debugging({ page, group, shot }) {
  await group('orders-api').hover();
  await group('orders-api').getByRole('button', { name: 'Debuggen', exact: true }).click();
  await group('orders-api').getByRole('button', { name: 'Mit Debugger neu starten?' }).click();
  // Danach zeigt ocdeck die Logs des Dienstes, darüber die Debug-Zeile: Der Start ist von der ersten Zeile an zu sehen.
  const debugBar = page.locator('[data-debug="orders-api"]');
  const logView = page.locator('.logview');
  await logView.waitFor({ timeout: 10000 });
  check('Mit Debugger starten öffnet die Logs des Dienstes', (await page.getByLabel('Pods auswählen').inputValue()) === 'orders-api');
  const idePort = await until(async () => {
    const m = (await debugBar.innerText().catch(() => '')).match(/Warte auf IntelliJ auf Port (\d+)/);
    return m ? Number(m[1]) : null;
  }, 240000, 1500);
  check('Die Debug-Zeile über den Logs wartet auf IntelliJ', !!idePort);
  check('… und sagt, wie IntelliJ wartet', (await debugBar.innerText()).includes('„Listen to remote JVM“') && (await debugBar.innerText()).includes('„Auto restart“'));
  check('Die JVM wartet, die Logs zeigen es', !!(await until(async () => (await logView.innerText()).includes('Listening for transport dt_socket'), 60000, 1000)));
  await shot('23-debugger');
  const ide = fakeIde(idePort);
  await ide.ready;
  try {
    const linked = await until(async () => ide.answered >= 1 && (await debugBar.innerText()).includes('Debugger verbunden'), 40000, 500);
    check('Debugger über die Oberfläche: ocdeck verbindet die IDE mit dem Agenten', !!linked);
    check('Verbunden braucht die Zeile keinen Hinweis mehr', !(await debugBar.innerText()).includes('Listen to remote JVM'));
    // Die Logs zeigen nur den Pod mit dem Debugger: erst das Warten der JVM, dann den Start der App.
    const startedAfterWaiting = async () => {
      const text = await logView.innerText();
      const waiting = text.indexOf('Listening for transport dt_socket');
      return waiting >= 0 && text.indexOf('orders-api läuft auf Port 8080', waiting) > waiting;
    };
    check('Nach dem Verbinden zeigen die Logs den Start der App', !!(await until(startedAfterWaiting, 60000, 1000)), (await logView.innerText()).slice(0, 400));
    check('… und nur den Pod mit dem Debugger', (await logView.locator('.lp').count()) === 0);
    await shot('24-debugger-verbunden');
    await debugBar.getByRole('button', { name: 'Beenden' }).click();
    check('Beenden trennt die IDE', !!(await until(() => ide.open === 0, 10000, 200)));
  } finally {
    await ide.close();
  }
  const agentGone = await until(async () => (await debugBar.count()) === 0 && !oc('get', 'deploy/orders-api', '-n', 'orders-dev', '-o', 'jsonpath={.spec.template.spec.containers[0].env}').includes('jdwp'), 30000, 500);
  check('Debugger beenden nimmt den Agenten heraus', !!agentGone);
  await page.getByRole('tab', { name: /Pods/ }).click();
  oc('rollout', 'status', 'deploy/orders-api', '-n', 'orders-dev', '--timeout=300s');
}

/** Lokal starten wie im Cluster: der Dialog, die Run-Konfiguration, die App auf dem Rechner und das Umleiten. */
async function localStart({ page, configDir, button, group, shot }) {
  const localProject = path.join(configDir, 'checkout-project');
  createProject(localProject);
  // Der Übungsdienst läuft nur während der Tests (siehe dev/orders.yaml).
  oc('scale', '-n', 'orders-dev', '--replicas=1', 'deploy/checkout-api');
  oc('rollout', 'status', 'deploy/checkout-api', '-n', 'orders-dev', '--timeout=300s');
  await group('checkout-api').hover();
  await group('checkout-api').getByRole('button', { name: 'checkout-api lokal starten' }).click();
  const localwin = page.locator('.localwin');
  await localwin.getByText('Übernommen aus dem Cluster').waitFor({ timeout: 30000 });
  check('Lokal starten: Der Dialog ist kurz, Einzelheiten stecken in Reitern', (await localwin.locator('[data-local-vars], [data-local-links], [data-local-files]').count()) === 0);
  const tabButton = (name) => localwin.locator('.tab').filter({ hasText: name });
  await tabButton('Dienste').click();
  const links = await localwin.locator('[data-local-links]').innerText();
  check('… der Reiter Dienste zeigt die Forwards und wer sie nutzt', /shipping-api:80\s+localhost:\d+\s+SHIPPING_URL/.test(links), links);
  await tabButton('Variablen').click();
  check('… Werte aus Secrets nur verdeckt', (await localwin.locator('[data-var="DB_PASSWORD"]').innerText()).includes('••••••'));
  const shippingVar = await localwin.locator('[data-var="SHIPPING_URL"]').innerText();
  check('… angepasste Werte sind markiert, mit dem Wert im Pod', shippingVar.includes('angepasst') && shippingVar.includes('im Pod: http://shipping-api/'), shippingVar);
  const shippingMark = await localwin.locator('[data-var="SHIPPING_URL"] .mark').innerText();
  check('… markiert ist nur, was sich geändert hat', /^localhost:\d+$/.test(shippingMark), shippingMark);
  check('… JVM-Optionen einzeln, mit dem, was nur im Pod gilt', (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"] .opts .opt').count()) === 2 && (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"]').innerText()).includes('nur im Pod: -XX:+UseG1GC'));
  const keystore = await localwin.locator('[data-var="KEYSTORE"]').innerText();
  const copyMark = await localwin.locator('[data-var="KEYSTORE"] .copied').innerText();
  check(
    '… bei Kopien von Dateien aus dem Pod steht der Ordner der Kopie markiert da, oben anders als unten',
    copyMark.endsWith('/local/checkout-api/files') && keystore.includes(`${copyMark}/etc/checkout/keys/store.p12`) && keystore.includes('im Pod: /etc/checkout/keys/store.p12'),
    keystore,
  );
  await localwin.getByLabel('Variablen filtern').fill('url');
  check('… der Filter grenzt ein', (await localwin.locator('[data-var]').count()) === 2, String(await localwin.locator('[data-var]').count()));
  await localwin.getByLabel('Variablen filtern').fill('');
  await tabButton('nicht übernommen').click();
  check('… was nicht übernommen wird, steht mit Grund da', (await localwin.locator('[data-skipped="SERVER_SSL_TRUST_STORE"]').innerText()).includes('fehlt auf dem Rechner') && (await localwin.locator('[data-var]').count()) === 0);
  await tabButton('nicht übernommen').click();
  check('… ein zweiter Klick klappt zu', (await localwin.locator('[data-local-vars]').count()) === 0);
  const infoButton = localwin.getByRole('button', { name: 'So funktioniert das Umleiten' });
  await infoButton.hover();
  await page.getByRole('tooltip').waitFor({ timeout: 5000 });
  check('Erklärungen stehen hinter ⓘ', (await page.getByRole('tooltip').innerText()).includes('10 Minuten'));
  await page.mouse.move(5, 5);
  check('… und gehen wieder weg', !!(await until(async () => (await page.getByRole('tooltip').count()) === 0, 3000, 100)));
  await localwin.getByLabel('Lokaler Port für 8080').fill('18480');
  await localwin.getByLabel('Lokaler Port für 8080').press('Tab');
  await localwin.getByLabel('Lokaler Port für 8081').fill('18481');
  await localwin.getByLabel('Lokaler Port für 8081').press('Tab');
  await localwin.getByLabel('Ordner des IntelliJ-Projekts').fill(localProject);
  await localwin.locator('[data-project-found]').waitFor({ timeout: 15000 });
  check(
    'Der Dialog findet Hauptklasse und Modul',
    (await localwin.locator('[data-project-found]').innerText()).includes('CheckoutApplication') &&
      (await localwin.locator('[data-project-found]').getAttribute('title')) === 'com.example.checkout.CheckoutApplication',
  );
  await localwin.locator('[data-intercept]').check();
  await shot('27-lokal-starten');
  await localwin.getByRole('button', { name: 'In IntelliJ einrichten' }).click();
  await localwin.locator('[data-local-done]').waitFor({ timeout: 30000 });
  check('Eingerichtet: Der Dialog nennt die Run-Konfiguration', (await localwin.innerText()).includes('checkout-api (ocdeck)'));
  check('… und sie liegt im Projekt', fs.existsSync(path.join(localProject, '.run/ocdeck-checkout-api.run.xml')));
  await shot('28-lokal-eingerichtet');
  await localwin.getByRole('button', { name: 'Fertig' }).click();
  // Der Schritt vor dem Start, wie IntelliJ ihn ausführt.
  const prepared = prepareStep(localProject).run();
  check('Vor dem Start: ocdeck local klappt', prepared.status === 0, prepared.stderr);
  const localBar = page.locator('[data-local="checkout-api"]');
  check('Unter dem Dienst: Warte auf die App', !!(await until(async () => /Warte auf deine App|Weiterleiter startet/.test(await localBar.innerText().catch(() => '')), 30000, 500)));
  const envPath = /<option value="([^"]*\.env)" \/>/.exec(fs.readFileSync(path.join(localProject, '.run/ocdeck-checkout-api.run.xml'), 'utf8'))?.[1];
  const localApp = startApp(appSource(configDir), envPath);
  try {
    const routed = await until(async () => /Umgeleitet\s+→ localhost:18480, :18481/.test(await localBar.innerText().catch(() => '')), 240000, 1500);
    check('Läuft die App, gehen die Anfragen aus dem Cluster an sie', !!routed, await localBar.innerText().catch(() => ''));
    check('… und kommen dort an', !!(await until(() => fromCluster().answer === 'checkout-lokal', 60000, 2000)));
    await shot('29-lokal-umgeleitet');
    await localBar.getByRole('button', { name: 'Zurück in den Cluster' }).click();
    check('Zurück in den Cluster: Die Zeile sagt, dass der Dienst zurückwechselt', !!(await until(async () => (await localBar.innerText().catch(() => '')).includes('Wechselt zurück in den Cluster'), 15000, 300)));
    check('… und danach, dass er wieder im Cluster läuft', !!(await until(async () => !localMark('checkout-api') && (await localBar.innerText().catch(() => '')).includes('Lokal vorbereitet'), 240000, 1000)));
    await localBar.getByRole('button', { name: 'Beenden' }).click();
    check('Beenden nimmt die Zeile weg', !!(await until(async () => (await localBar.count()) === 0, 15000, 300)));
  } finally {
    await localApp.stop('SIGKILL');
    oc('scale', '-n', 'orders-dev', '--replicas=0', 'deploy/checkout-api');
  }
  await button('payments-dev').click();
  await group('ledger-service').waitFor({ timeout: 15000 });
}

/** Die Schalter im Einstellungsmenü. */
async function settingsMenu({ page, button, shot }) {
  await button('Einstellungen').click();
  const switches = page.locator('.menu.floating .switch');
  await switches.first().hover();
  const shapes = await switches.evaluateAll((list) =>
    list.map((s) => {
      const r = s.getBoundingClientRect();
      const css = getComputedStyle(s);
      const on = s.getAttribute('aria-checked') === 'true';
      return { w: r.width, h: r.height, round: parseFloat(css.borderRadius) >= r.height / 2, filled: css.backgroundColor !== 'rgba(0, 0, 0, 0)', on, bg: css.backgroundColor };
    }),
  );
  check(
    'Schalter im Einstellungsmenü sind flache Pillen, auch beim Überfahren',
    shapes.length === 3 && shapes.every((s) => s.w === 30 && s.h === 18 && s.round && s.filled) && shapes[0].bg === shapes.find((s, i) => i > 0 && s.on === shapes[0].on)?.bg,
    JSON.stringify(shapes),
  );
  await shot('18-einstellungen');
  await page.keyboard.press('Escape');
}

/** Der Schreibschutz, über das Einstellungsmenü an- und wieder ausgeschaltet; `reportPod` hat Dateien. */
async function writeProtection(t, reportPod) {
  const { page, button, group, panel } = t;
  const { fwin, entry, editor, openFilesOf, go } = fileWindow(t);
  const protect = async () => {
    await button('Einstellungen').click();
    await page.getByRole('switch', { name: 'Schreibschutz' }).click();
    await page.keyboard.press('Escape');
  };
  await protect();
  await page.locator('.ctx .lock').waitFor({ timeout: 5000 });
  await group('ledger-service').hover();
  const tools = group('ledger-service');
  check('Schreibschutz nimmt Skalieren und Neustart weg, Logs bleiben', (await tools.getByRole('button', { name: 'Einen Pod mehr' }).count()) === 0 && (await tools.getByRole('button', { name: /^Logs von/ }).count()) === 1);
  check('Schreibschutz nimmt Debugger und Log-Level weg', (await tools.getByRole('button', { name: 'Debuggen' }).count()) === 0 && (await tools.getByRole('button', { name: /^Log-Level von/ }).count()) === 0);
  await page.locator('[data-pod="redis-0"]').click();
  await panel.locator('.cont').first().waitFor({ timeout: 10000 });
  check('Schreibschutz nimmt Shell und Löschen weg', (await panel.getByRole('button', { name: 'Shell', exact: true }).count()) === 0 && (await panel.getByRole('button', { name: 'Pod löschen' }).count()) === 0 && (await panel.getByRole('button', { name: 'Logs', exact: true }).count()) === 1);
  await button('Details schließen').click();
  await openFilesOf(reportPod);
  await entry('data').waitFor({ timeout: 15000 });
  await go('/app/data/NOTES.md');
  await fwin.getByText('Schreibgeschützter Cluster').waitFor({ timeout: 10000 });
  check('Schreibschutz: Dateien nur lesen', (await editor.getAttribute('readonly')) !== null && (await fwin.getByRole('button', { name: 'Datei löschen' }).count()) === 0);
  await go('/app/data');
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  check('Schreibschutz: kein Hochladen, Herunterladen bleibt', (await fwin.getByRole('button', { name: 'Hochladen' }).count()) === 0 && (await fwin.getByRole('button', { name: 'Ordner als .tar herunterladen' }).count()) === 1);
  await button('Dateien schließen').click();
  await button('Details schließen').click();
  await protect();
  check('Schreibschutz lässt sich wieder aufheben', !!(await until(async () => (await page.locator('.ctx .lock').count()) === 0, 5000)));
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

async function history({ page, button, shot }) {
  await button('Befehlsverlauf').click();
  const rows = await page.locator('.hrow').count();
  check('Verlauf listet die ausgeführten Befehle', rows > 5, `${rows} Einträge`);
  await shot('09-verlauf');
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

/** Beenden des Programms: Profile bleiben, Forwards nicht. Danach die Bilanz über die ganze Sitzung. */
async function shutdown({ page, configDir, server, traffic, pageErrors }) {
  // SIGHUP: so endet ocdeck, wenn das Terminalfenster geschlossen wird.
  await server.stop('SIGHUP');
  check('Beenden räumt alle port-forward-Prozesse weg', portForwards() === 0, portForwards());
  check('Profile überleben das Beenden', JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles[0].name === 'SIT payments');
  await checkVisible('Oberfläche meldet, wenn ocdeck nicht mehr läuft', 10000, page.getByText('ocdeck antwortet nicht mehr'));

  check('Oberfläche spricht nur mit dem lokalen ocdeck', traffic.total > 20 && traffic.foreign.length === 0, traffic.foreign.slice(0, 3).join(' | ') || `${traffic.total} Anfragen`);
  const unexpected = pageErrors.filter((e) => !/Failed to load resource|ERR_CONNECTION_REFUSED|net::ERR/.test(e));
  check('Keine Fehler in der Browser-Konsole', unexpected.length === 0, unexpected.slice(0, 3).join(' | '));
}

run(async () => {
  const t = await setUp();
  try {
    await apiGuard();
    await startLink(t);
    await browseCluster(t);
    const propsFile = await profileFromService(t);
    await startProfile(t, propsFile);
    await copying(t);
    await switchOneForward(t);
    await podRestart(t);
    await knownForwards(t);
    await stopAndBusyPort(t);
    await editWhileRunning(t);
    await outsideAddress(t);
    await podsAndLogs(t);
    await configAndCompare(t);
    await workloadActions(t);
    await terminal(t);
    const reportPod = await containerFiles(t);
    await diagnosis(t);
    await logLevels(t);
    await debugging(t);
    await localStart(t);
    await settingsMenu(t);
    await writeProtection(t, reportPod);
    await quickSearch(t);
    await history(t);
    await shareAndImport(t);
    await shutdown(t);
  } catch (e) {
    // Das Bildschirmfoto zeigt, wo die Oberfläche beim Abbruch stand.
    await t.shot('99-abbruch').catch(() => {});
    throw e;
  }
}, cleanup);
