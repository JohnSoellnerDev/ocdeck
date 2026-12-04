// End-to-End-Test: startet das echte ocdeck gegen den Übungs-Cluster und bedient die
// Oberfläche in einem Browser ohne Fenster.
//
// Aufruf:  node tests/e2e.cjs            (nach dev/cluster-up.sh und einem Build)
// Braucht: playwright-core (Pfad über PLAYWRIGHT_CORE) und einen Chromium (CHROMIUM_BIN).

const { spawn, spawnSync, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { fakeIde } = require('./ide.cjs');

const ROOT = path.resolve(__dirname, '..');
const OC = path.join(ROOT, '.dev/bin/oc');
const KUBECONFIG = path.join(ROOT, '.dev/kubeconfig');
const BIN = process.env.OCDECK_BIN || path.join(ROOT, 'target/debug/ocdeck');
const SHOTS = process.env.SHOTS || path.join(os.tmpdir(), 'ocdeck-e2e-shots');
const PORT = 4791;
const TOKEN = 'e2etoken' + Date.now();
const API_PORT = 18081;
const REDIS_PORT = 16379;

const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core');

const results = [];
function check(name, ok, extra = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${extra ? '  (' + extra + ')' : ''}`);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function httpGet(port) {
  return new Promise((resolve) => {
    const req = http.get({ host: '127.0.0.1', port, path: '/', timeout: 3000 }, (res) => {
      let body = '';
      res.on('data', (d) => (body += d));
      res.on('end', () => resolve(body.trim()));
    });
    req.on('error', () => resolve(null));
    req.on('timeout', () => req.destroy());
  });
}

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

async function until(fn, timeoutMs, stepMs = 300) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(stepMs);
  }
}

const oc = (...args) => execFileSync(OC, args, { env: { ...process.env, KUBECONFIG }, encoding: 'utf8' });
const countProc = (pattern) => {
  try {
    return Number(execFileSync('pgrep', ['-fc', pattern], { encoding: 'utf8' }).trim());
  } catch {
    return 0;
  }
};
// Laufende `oc port-forward`-Prozesse mit Sitzung und Elternprozess. Ein anderes ocdeck auf diesem
// Rechner (etwa eine Sandbox) hat eigene Forwards; seine Kinder liegen in seiner eigenen Sitzung.
const portForwardList = () => {
  const rows = execFileSync('ps', ['-eo', 'pid=,ppid=,sid=,args='], { encoding: 'utf8' })
    .split('\n')
    .map((l) => l.trim().match(/^(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/))
    .filter(Boolean)
    .map(([, pid, ppid, sid, args]) => ({ pid, ppid, sid, args }));
  const argsOf = new Map(rows.map((r) => [r.pid, r.args]));
  return rows
    .filter((r) => /^\S*\/oc --context=\S+ port-forward /.test(r.args))
    .map((r) => ({ ...r, parent: argsOf.get(r.ppid) ?? '' }));
};
/** Die kaputten Dienste in orders-dev laufen nur während der Prüfungen (siehe dev/orders.yaml). */
const brokenDemo = (replicas) => oc('scale', '-n', 'orders-dev', `--replicas=${replicas}`, ...['invoice-service', 'pdf-renderer', 'search-indexer', 'audit-log', 'report-export'].map((d) => `deploy/${d}`));
const ownSession = execFileSync('ps', ['-o', 'sid=', '-p', String(process.pid)], { encoding: 'utf8' }).trim();
const portForwardProcesses = () => String(portForwardList().filter((r) => r.sid === ownSession).length);

(async () => {
  fs.mkdirSync(SHOTS, { recursive: true });
  // Reste eines abgebrochenen Laufs würden die Testports belegen. Nur verwaiste Forwards beenden,
  // nicht die eines anderen laufenden ocdeck.
  for (const r of portForwardList()) {
    if (r.args.includes('port-forward --namespace=payments-') && !/ocdeck/.test(r.parent)) {
      try {
        process.kill(Number(r.pid));
      } catch {
        // Schon beendet.
      }
    }
  }
  const configDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ocdeck-e2e-'));
  const server = spawn(BIN, ['--no-open', '--port', String(PORT), '--oc', OC, '--config-dir', configDir], {
    env: { ...process.env, KUBECONFIG, OCDECK_TOKEN: TOKEN },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let serverLog = '';
  server.stdout.on('data', (d) => (serverLog += d));
  server.stderr.on('data', (d) => (serverLog += d));

  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_BIN });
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
  const shot = (name) => page.screenshot({ path: path.join(SHOTS, name + '.png'), animations: 'disabled' });
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText());
  const blocker = net.createServer();

  const row = (target) => page.locator(`[data-forward="${target}"]`);
  const stateOf = (target) => row(target).locator('[data-state]').getAttribute('data-state');
  const waitState = (target, state, timeout = 20000) =>
    row(target).locator(`[data-state="${state}"]`).waitFor({ timeout });
  const button = (name) => page.getByRole('button', { name, exact: true });
  const field = (scope, name) => scope.getByLabel(name, { exact: true });
  const menu = async (item) => {
    await button('Mehr').click();
    await page.getByRole('menuitem', { name: item, exact: true }).click();
  };
  const openCluster = () => page.locator('.side').getByRole('button', { name: 'Cluster', exact: true }).click();

  try {
    await until(() => serverLog.includes('ocdeck läuft'), 5000);

    // --- Schutz der Schnittstelle ---
    const noToken = await fetch(`http://127.0.0.1:${PORT}/api/profiles`);
    check('API ohne Token wird abgewiesen', noToken.status === 401);
    const wrongHost = await new Promise((resolve) => {
      http
        .get({ host: '127.0.0.1', port: PORT, path: '/api/profiles', headers: { host: 'evil.example', 'x-ocdeck-token': TOKEN } }, (r) => resolve(r.statusCode))
        .on('error', () => resolve(0));
    });
    check('API mit fremdem Host-Kopf wird abgewiesen', wrongHost === 401);

    // --- Start ohne und mit Link ---
    await page.goto(`http://127.0.0.1:${PORT}/`);
    await page.getByText('Start-Link').waitFor({ timeout: 5000 });
    check('Ohne Start-Link erklärt die Seite, was fehlt', true);

    await page.goto(`http://127.0.0.1:${PORT}/#t=${TOKEN}`);
    await page.reload();
    await page.locator('.ctx[data-login="ok"]').waitFor({ timeout: 15000 });
    check('Anmeldung wird erkannt', (await page.locator('.ctx').getAttribute('title')).includes('kubernetes-admin'));
    check('Token steht nicht mehr in der Adresszeile', !page.url().includes(TOKEN));
    await page.getByText('Noch kein Profil').waitFor();
    const credit = (await page.locator('.side .credit').textContent()).trim();
    check('Seitenleiste nennt Version und Urheber', /^ocdeck \d+\.\d+\.\d+ · © 2026 John Söllner$/.test(credit), credit);
    await shot('01-leer');

    // --- Cluster durchsuchen ---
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

    // --- Aus einem Service ein Profil machen ---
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
    const expectedProps = `payment.api.base-url=http://localhost:${API_PORT}\nspring.data.redis.password={secret:postgres-credentials/password}`;
    const resolvedProps = expectedProps.replace('{secret:postgres-credentials/password}', 'uebungs-passwort');
    check('Vorschau zeigt Ports und lässt Secrets als Platzhalter', (await page.locator('pre.code').innerText()).trim() === expectedProps);
    const stored = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8'));
    check('Profil liegt auf der Platte', stored.profiles.length === 1 && stored.profiles[0].forwards.length === 2);

    // --- Starten und wirklich benutzen ---
    await button('Starten').click();
    await page.locator('.toast', { hasText: 'Properties geschrieben' }).waitFor({ timeout: 10000 });
    const fileText = fs.readFileSync(propsFile, 'utf8');
    check('Start schreibt die Properties-Datei mit dem Secret-Wert', fileText.startsWith('# ocdeck:') && fileText.endsWith(resolvedProps + '\n'), fileText.slice(0, 80));
    await waitState('svc/payment-api', 'active');
    await waitState('svc/redis', 'active');
    check('Beide Forwards werden aktiv', true);
    check('Seitenleiste zählt die aktiven Forwards', (await page.locator('.side .nav[data-profile] .count').innerText()) === '2/2');
    const body = await httpGet(API_PORT);
    check('HTTP über den Forward erreicht den Pod', body === 'payment-api in payments-dev', String(body));
    const pong = await redisPing(REDIS_PORT);
    check('TCP über den Forward erreicht Redis', pong === '+PONG', String(pong));
    const ran = await fetch(`http://127.0.0.1:${PORT}/api/commands`, { headers: { 'x-ocdeck-token': TOKEN } }).then((r) => r.json());
    const forwardCmd = ran.commands.find((c) => c.command.includes('port-forward --namespace=payments-dev pod/payment-api-'));
    check('Der Verlauf zeigt den oc-Aufruf des Forwards', !!forwardCmd && forwardCmd.command.endsWith(`${API_PORT}:8080`), forwardCmd?.command);
    check('Die Befehlszeile unten zeigt den jüngsten Befehl', (await page.locator('.strip code').innerText()).startsWith('oc --context='));
    await shot('05-aktiv');

    // --- Kopieren ---
    await row('svc/payment-api').locator('.addr').click();
    await page.locator('.toast', { hasText: 'Kopiert' }).waitFor({ timeout: 3000 });
    check('Klick auf die Adresse kopiert sie', (await clipboard()) === `localhost:${API_PORT}`, await clipboard());
    await button('Kopieren').click();
    check('Kopieren liefert die Properties mit eingesetztem Secret', !!(await until(async () => (await clipboard()) === resolvedProps, 5000)), await clipboard());
    check('Link in den Browser nur bei HTTP-Ports', (await row('svc/payment-api').locator('a').count()) === 1 && (await row('svc/redis').locator('a').count()) === 0);

    // --- Einzelnen Forward schalten ---
    await row('svc/redis').getByRole('switch').click();
    await waitState('svc/redis', 'stopped');
    check('Einzelner Forward lässt sich stoppen', (await redisPing(REDIS_PORT)) === null && (await stateOf('svc/payment-api')) === 'active');
    check('Profil läuft dabei weiter', (await page.locator('.side .nav[data-profile] .count').innerText()) === '1/2' && (await button('Stoppen').count()) === 1);
    await row('svc/redis').getByRole('switch').click();
    await waitState('svc/redis', 'active');
    check('Einzelner Forward lässt sich wieder starten', (await redisPing(REDIS_PORT)) === '+PONG');

    // --- Pod-Neustart: Der Forward wechselt von selbst, ohne dass jemand zugreift ---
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

    // --- Der Cluster-Browser kennt vorhandene Forwards ---
    await openCluster();
    await page.getByRole('tab', { name: /Services/ }).click();
    const done = page.locator('[data-service="payment-api"] .chip.done');
    await done.waitFor({ timeout: 10000 });
    check('Vorhandener Forward ist am Service markiert', (await done.innerText()).replace(/\s+/g, ' ').includes(`8080 → ${API_PORT}`));
    await done.click();
    await page.getByRole('heading', { name: 'SIT payments' }).waitFor({ timeout: 5000 });
    check('Klick darauf führt zum Profil', true);

    // --- Stoppen räumt die Prozesse weg ---
    await button('Stoppen').click();
    await waitState('svc/payment-api', 'stopped', 10000);
    check('Nach dem Stoppen ist der Port zu', (await httpGet(API_PORT)) === null);
    check('Nach dem Stoppen läuft kein port-forward mehr', portForwardProcesses() === '0', portForwardProcesses());

    // --- Belegter lokaler Port ---
    await new Promise((r) => blocker.listen(API_PORT, '127.0.0.1', r));
    await button('Starten').click();
    await waitState('svc/payment-api', 'port_busy', 10000);
    const busyText = (await row('svc/payment-api').innerText()).replace(/\s+/g, ' ');
    check('Belegter Port wird gemeldet, mit Verursacher', busyText.includes(`Port ${API_PORT} ist belegt`), busyText);
    await shot('06-port-belegt');
    await new Promise((r) => blocker.close(r));
    await waitState('svc/payment-api', 'active', 15000);
    check('Sobald der Port frei ist, startet der Forward von selbst', (await httpGet(API_PORT)) === 'payment-api in payments-dev');

    // --- Bearbeiten im laufenden Betrieb ---
    await menu('Bearbeiten');
    await field(page.locator('.fwedit').first(), 'Lokaler Port').fill(String(API_PORT + 1));
    await button('Speichern').click();
    await waitState('svc/payment-api', 'active');
    check('Geänderter Port gilt sofort', (await httpGet(API_PORT + 1)) === 'payment-api in payments-dev' && (await httpGet(API_PORT)) === null);

    // --- Ungültige Eingabe ---
    await menu('Bearbeiten');
    await field(page.locator('.fwedit').first(), 'Ziel').fill('--kubeconfig=/etc/passwd');
    await button('Speichern').click();
    await page.getByText('ist kein gültiges Ziel').waitFor({ timeout: 5000 });
    check('Ungültiges Ziel wird abgelehnt und erklärt', true);
    await button('Abbrechen').click();

    // --- Nicht vorhandener Service: Fehler sichtbar, kein Absturz ---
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

    // --- Adresse außerhalb des Namespace, über einen Pod ---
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

    // --- Pods nach Dienst gruppiert, Details zu einem Pod ---
    await openCluster();
    await button('payments-dev').click();
    await page.getByRole('tab', { name: /Pods/ }).click();
    const group = (name) => page.locator(`[data-workload="${name}"]`);
    const panel = page.locator('.panel');
    await group('payment-api').waitFor({ timeout: 15000 });
    await until(async () => /2\/2/.test(await group('payment-api').innerText()), 60000, 500);
    check('Pods sind nach Dienst gruppiert', /payment-api\s*2\/2/.test((await group('payment-api').innerText()).replace(/\n/g, ' ')));
    await page.locator('[data-pod^="notification-worker-"]').click();
    await panel.getByText('Zuletzt: Error, Exit-Code 1').waitFor({ timeout: 10000 });
    check('Pod-Details nennen das Ende des letzten Laufs', true);
    check('Pod-Details zeigen die Ereignisse', (await panel.getByText('BackOff').count()) > 0);
    await shot('10-pod-details');

    // --- Logs ---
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
    await logview.getByText('Ready to accept connections').first().waitFor({ timeout: 15000 });
    await logview.getByText('server is listening').first().waitFor({ timeout: 15000 });
    check('Live-Logs aller Pods in einer Ansicht', true);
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

    // --- Konfiguration ---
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

    // --- Vergleich ---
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

    // --- Skalieren und neu starten ---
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

    // --- Pod löschen ---
    const victim = await page.locator('[data-pod^="payment-api-"]').first().getAttribute('data-pod');
    await page.locator(`[data-pod="${victim}"]`).click();
    await panel.getByRole('button', { name: 'Pod löschen' }).click();
    await panel.getByRole('button', { name: 'Wirklich löschen?' }).click();
    const gone = await until(async () => (await page.locator(`[data-pod="${victim}"]`).count()) === 0, 60000, 500);
    check('Pod löschen über die Oberfläche', !!gone && (await panel.count()) === 0);

    // --- Terminal ---
    await page.locator('[data-pod="redis-0"]').click();
    await panel.getByRole('button', { name: 'Shell', exact: true }).click();
    await page.locator('.xterm').waitFor({ timeout: 10000 });
    await page.waitForTimeout(1500);
    await page.keyboard.type('echo ok-$((20+3))\n');
    check('Terminal im Pod führt Befehle aus', !!(await until(async () => /ok-23/.test(await page.locator('.xterm-rows').innerText()), 10000)));
    await shot('13-terminal');
    await button('Terminal schließen').click();
    check('Terminal schließt sauber', (await page.locator('.termwin').count()) === 0 && !!(await until(() => countProc('[o]c .*exec --stdin --tty') === 0, 5000)));
    await button('Details schließen').click();

    // --- Dateien im Container ---
    const fwin = page.locator('.filewin');
    const entry = (name) => fwin.locator(`.frow[data-entry="${name}"]`);
    const editor = fwin.locator('textarea.fedit');
    const inReport = (cmd) => oc('exec', '-n', 'payments-dev', `deploy/report-service`, '--', 'sh', '-c', cmd);
    const openFilesOf = async (pod) => {
      await page.locator(`[data-pod="${pod}"]`).click();
      await panel.getByRole('button', { name: 'Dateien', exact: true }).click();
    };
    const reportPod = await page.locator('[data-pod^="report-service-"]').first().getAttribute('data-pod');
    await openFilesOf(reportPod);
    await entry('config').waitFor({ timeout: 15000 });
    const crumbText = async () => (await fwin.locator('.crumbs').innerText()).replace(/\s/g, '');
    check('Dateien öffnen im Arbeitsverzeichnis', (await crumbText()) === '/app', await crumbText());
    check('Der Baum ist bis dorthin aufgeklappt', (await fwin.locator('.tname[data-path="/app/data"]').count()) === 1 && (await fwin.locator('.tname[data-path="/etc"]').count()) === 1);
    await entry('data').locator('.fname').click();
    await entry('NOTES.md').waitFor({ timeout: 10000 });
    check('Ordner zeigt Größe, Datum, Rechte und Besitzer', /NOTES\.md\s+52 B\s+\d\d\.\d\d\.\d\d, \d\d:\d\d\s+rw-r--r--\s+1000:1000/.test(await entry('NOTES.md').innerText()), (await entry('NOTES.md').innerText()).replace(/\n/g, ' | '));
    await fwin.locator('.tname[data-path="/app/data/reports"]').click();
    await entry('2026-11.csv').waitFor({ timeout: 10000 });
    await shot('14-dateien');

    await entry('2026-11.csv').locator('.fname').click();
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
    await fwin.locator('.tname[data-path="/app/data/NOTES.md"]').click();
    await fwin.locator('.fbar').waitFor({ timeout: 3000 });
    check('Wechsel mit ungespeicherten Änderungen fragt nach', (await editor.inputValue()).includes('nicht speichern'));
    await fwin.locator('.fbar').getByRole('button', { name: 'Verwerfen' }).click();
    check('Verwerfen wechselt zur anderen Datei', !!(await until(async () => (await editor.inputValue()).includes('jeden Morgen'), 10000)));

    const go = async (target) => {
      await fwin.getByLabel('Pfad öffnen').fill(target);
      await fwin.getByLabel('Pfad öffnen').press('Enter');
    };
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
    await entry('archiv').locator('.fname').click();
    await fwin.getByRole('button', { name: 'Ordner löschen' }).click();
    await fwin.getByRole('button', { name: 'Ordner samt Inhalt löschen?' }).click();
    check('Ordner anlegen und wieder löschen', !!(await until(async () => (await entry('archiv').count()) === 0 && (await crumbText()) === '/app/data', 10000)));
    await button('Dateien schließen').click();
    check('Dateien schließen', (await fwin.count()) === 0);
    await button('Details schließen').click();

    const noShellPod = await page.locator('[data-pod^="ledger-service-"]').first().getAttribute('data-pod');
    await openFilesOf(noShellPod);
    await fwin.getByText('keine Shell').waitFor({ timeout: 15000 });
    check('Container ohne Shell: Meldung statt leerer Ansicht', true);
    await shot('17-dateien-ohne-shell');
    await page.keyboard.press('Escape');
    check('Escape schließt die Dateien', !!(await until(async () => (await fwin.count()) === 0, 3000)));
    await button('Details schließen').click();

    // --- Warum läuft der Pod nicht? ---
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
    check('Diagnose: zu wenig Speicher', (await whyOf('pdf-renderer')).includes('am Limit von 16Mi beendet (OOMKilled)'));
    check('Diagnose: Image gibt es nicht', (await whyOf('report-export')).includes('Das Image „hashicorp/http-echo:9.9.9“ gibt es nicht.'));
    const liveness = await whyOf('audit-log', true);
    check('Diagnose: Liveness-Probe mit Hinweis', liveness.includes('Die Liveness-Probe (GET /health auf Port 8080) schlägt fehl') && liveness.includes('startupProbe'), liveness);
    await until(async () => (await why.innerText()).includes('audit-log startet'), 15000, 500);
    await shot('21-diagnose-probe');
    await button('Details schließen').click();
    brokenDemo(0);

    // --- Log-Level zur Laufzeit ---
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

    // --- Debuggen im Pod ---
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

    // --- Lokal starten wie im Cluster, mit Umleiten ---
    const checkoutMark = () => JSON.parse(oc('get', 'deploy/checkout-api', '-n', 'orders-dev', '-o', 'json')).metadata.annotations?.['ocdeck/local-before'];
    const localProject = path.join(configDir, 'checkout-project');
    fs.mkdirSync(path.join(localProject, 'src/main/java/com/example/checkout'), { recursive: true });
    fs.writeFileSync(path.join(localProject, 'pom.xml'), '<project><artifactId>checkout-api</artifactId></project>');
    fs.writeFileSync(path.join(localProject, 'src/main/java/com/example/checkout/CheckoutApplication.java'), 'package com.example.checkout;\n@SpringBootApplication\npublic class CheckoutApplication {}\n');
    execFileSync('git', ['init', '-q', localProject]);
    // Der Übungsdienst läuft nur während der Tests (siehe dev/orders.yaml).
    oc('scale', '-n', 'orders-dev', '--replicas=1', 'deploy/checkout-api');
    oc('rollout', 'status', 'deploy/checkout-api', '-n', 'orders-dev', '--timeout=300s');
    await group('checkout-api').hover();
    await group('checkout-api').getByRole('button', { name: 'checkout-api lokal starten' }).click();
    const localwin = page.locator('.localwin');
    await localwin.getByText('Übernommen aus dem Cluster').waitFor({ timeout: 30000 });
    check('Lokal starten: Der Dialog ist kurz, Einzelheiten stecken in Reitern', (await localwin.locator('[data-local-vars], [data-local-links], [data-local-files]').count()) === 0);
    const tabButton = (name) => localwin.locator('.lstab').filter({ hasText: name });
    await tabButton('Dienste').click();
    const links = await localwin.locator('[data-local-links]').innerText();
    check('… der Reiter Dienste zeigt die Forwards und wer sie nutzt', /shipping-api:80\s+localhost:\d+\s+SHIPPING_URL/.test(links), links);
    await tabButton('Variablen').click();
    check('… Werte aus Secrets nur verdeckt', (await localwin.locator('[data-var="DB_PASSWORD"]').innerText()).includes('••••••'));
    const shippingVar = await localwin.locator('[data-var="SHIPPING_URL"]').innerText();
    check('… angepasste Werte sind markiert, mit dem Wert im Pod', shippingVar.includes('angepasst') && shippingVar.includes('im Pod: http://shipping-api/'), shippingVar);
    const shippingMark = await localwin.locator('[data-var="SHIPPING_URL"] .lsins').innerText();
    check('… markiert ist nur, was sich geändert hat', /^localhost:\d+$/.test(shippingMark), shippingMark);
    check('… JVM-Optionen einzeln, mit dem, was nur im Pod gilt', (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"] .lsopts .lsopt').count()) === 2 && (await localwin.locator('[data-var="JAVA_TOOL_OPTIONS"]').innerText()).includes('nur im Pod: -XX:+UseG1GC'));
    const keystore = await localwin.locator('[data-var="KEYSTORE"]').innerText();
    const copyMark = await localwin.locator('[data-var="KEYSTORE"] .lscopy').innerText();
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
    const prepXml = fs.readFileSync(path.join(localProject, '.run/ocdeck-checkout-api-vorbereiten.run.xml'), 'utf8');
    const prepScript = (/name="SCRIPT_TEXT" value="([^"]*)"/.exec(prepXml)?.[1] ?? '').replace(/&quot;/g, '"').replace(/&amp;/g, '&');
    const prepared = spawnSync('/bin/sh', ['-c', prepScript], { env: { ...process.env, KUBECONFIG }, encoding: 'utf8', timeout: 120000 });
    check('Vor dem Start: ocdeck local klappt', prepared.status === 0, prepared.stderr);
    const localBar = page.locator('[data-local="checkout-api"]');
    check('Unter dem Dienst: Warte auf die App', !!(await until(async () => /Warte auf deine App|Weiterleiter startet/.test(await localBar.innerText().catch(() => '')), 30000, 500)));
    const localEnv = {};
    const envPath = /<option value="([^"]*\.env)" \/>/.exec(fs.readFileSync(path.join(localProject, '.run/ocdeck-checkout-api.run.xml'), 'utf8'))?.[1];
    for (const line of fs.readFileSync(envPath, 'utf8').split('\n')) {
      const m = /^([^#=][^=]*)="(.*)"$/.exec(line);
      if (m) localEnv[m[1]] = m[2];
    }
    const mainJava = path.join(configDir, 'Main.java');
    fs.writeFileSync(mainJava, oc('get', 'configmap', 'orders-api-code', '-n', 'orders-dev', '-o', 'jsonpath={.data.Main\\.java}'));
    const localApp = spawn('java', [mainJava], { env: { ...process.env, ...localEnv, APP_NAME: 'checkout-lokal' }, stdio: 'ignore' });
    try {
      const routed = await until(async () => /Umgeleitet\s+→ localhost:18480, :18481/.test(await localBar.innerText().catch(() => '')), 240000, 1500);
      check('Läuft die App, gehen die Anfragen aus dem Cluster an sie', !!routed, await localBar.innerText().catch(() => ''));
      const fromCluster = () => {
        try {
          return oc('exec', '-n', 'orders-dev', 'deploy/shipping-api', '--', 'wget', '-qO-', '-T', '5', 'http://checkout-api:8080/').trim();
        } catch {
          return null;
        }
      };
      check('… und kommen dort an', !!(await until(() => fromCluster() === 'checkout-lokal', 60000, 2000)));
      await shot('29-lokal-umgeleitet');
      await localBar.getByRole('button', { name: 'Zurück in den Cluster' }).click();
      check('Zurück in den Cluster: Die Zeile sagt, dass der Dienst zurückwechselt', !!(await until(async () => (await localBar.innerText().catch(() => '')).includes('Wechselt zurück in den Cluster'), 15000, 300)));
      check('… und danach, dass er wieder im Cluster läuft', !!(await until(async () => !checkoutMark() && (await localBar.innerText().catch(() => '')).includes('Lokal vorbereitet'), 240000, 1000)));
      await localBar.getByRole('button', { name: 'Beenden' }).click();
      check('Beenden nimmt die Zeile weg', !!(await until(async () => (await localBar.count()) === 0, 15000, 300)));
    } finally {
      localApp.kill('SIGKILL');
      oc('scale', '-n', 'orders-dev', '--replicas=0', 'deploy/checkout-api');
    }
    await button('payments-dev').click();
    await group('ledger-service').waitFor({ timeout: 15000 });

    // --- Einstellungen ---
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

    // --- Schreibschutz ---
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

    // --- Schnellsuche ---
    await page.keyboard.press('Control+k');
    await page.locator('.palette input').fill('payments-test');
    await page.locator('.result', { hasText: 'Namespace' }).waitFor({ timeout: 5000 });
    await shot('08-suche');
    await page.keyboard.press('Enter');
    await page.getByRole('heading', { name: 'payments-test' }).waitFor({ timeout: 5000 });
    await page.locator('[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
    check('Schnellsuche springt zu einem Namespace', true);
    await page.keyboard.press('Control+k');
    await page.locator('.palette input').fill('sit payments stoppen');
    await page.keyboard.press('Enter');
    check('Schnellsuche schaltet ein Profil', !!(await until(() => httpGet(API_PORT + 1).then((b) => b === null), 10000)));

    // --- Verlauf ---
    await button('Befehlsverlauf').click();
    const rows = await page.locator('.hrow').count();
    check('Verlauf listet die ausgeführten Befehle', rows > 5, `${rows} Einträge`);
    await shot('09-verlauf');

    // --- Profil teilen und importieren ---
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
    const kindServer = (await fetch(`http://127.0.0.1:${PORT}/api/contexts`, { headers: { 'x-ocdeck-token': TOKEN } }).then((r) => r.json())).contexts.find((c) => c.name === 'kind-ocdeck-dev')?.server;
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

    // --- Neustart des Programms: Profile bleiben, Forwards nicht ---
    // SIGHUP: so endet ocdeck, wenn das Terminalfenster geschlossen wird.
    server.kill('SIGHUP');
    await until(() => server.exitCode !== null, 5000);
    check('Beenden räumt alle port-forward-Prozesse weg', portForwardProcesses() === '0', portForwardProcesses());
    check('Profile überleben das Beenden', JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles[0].name === 'SIT payments');
    await page.getByText('ocdeck antwortet nicht mehr').waitFor({ timeout: 10000 });
    check('Oberfläche meldet, wenn ocdeck nicht mehr läuft', true);

    check('Oberfläche spricht nur mit dem lokalen ocdeck', traffic.total > 20 && traffic.foreign.length === 0, traffic.foreign.slice(0, 3).join(' | ') || `${traffic.total} Anfragen`);
    const unexpected = pageErrors.filter((e) => !/Failed to load resource|ERR_CONNECTION_REFUSED|net::ERR/.test(e));
    check('Keine Fehler in der Browser-Konsole', unexpected.length === 0, unexpected.slice(0, 3).join(' | '));
  } catch (e) {
    check('Ablauf ohne Abbruch', false, e.message.split('\n')[0]);
    await shot('99-abbruch').catch(() => {});
  } finally {
    try {
      brokenDemo(0);
    } catch {
      // Der Cluster ist dann ohnehin nicht erreichbar.
    }
    blocker.close();
    await browser.close();
    // Erst höflich beenden, damit ocdeck seine port-forward-Prozesse mitnimmt.
    if (server.exitCode === null) {
      server.kill('SIGTERM');
      await until(() => server.exitCode !== null, 4000);
    }
    if (server.exitCode === null) server.kill('SIGKILL');
    fs.rmSync(configDir, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} von ${results.length} Prüfungen bestanden. Bildschirmfotos: ${SHOTS}`);
  if (failed.length) console.log('Serverausgabe:\n' + serverLog);
  process.exit(failed.length ? 1 : 0);
})();
