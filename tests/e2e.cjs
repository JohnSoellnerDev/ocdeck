// End-to-End-Test: startet das echte ocdeck gegen den Übungs-Cluster und bedient die
// Oberfläche in einem Browser ohne Fenster.
//
// Aufruf:  node tests/e2e.cjs            (nach dev/cluster-up.sh und einem Build)
// Braucht: playwright-core (Pfad über PLAYWRIGHT_CORE) und einen Chromium (CHROMIUM_BIN).

const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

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
const portForwardProcesses = () => {
  try {
    return execFileSync('pgrep', ['-fc', `port-forward.*:(8080|6379)`], { encoding: 'utf8' }).trim();
  } catch {
    return '0';
  }
};

(async () => {
  fs.mkdirSync(SHOTS, { recursive: true });
  // Reste eines abgebrochenen Laufs würden die Testports belegen.
  try {
    execFileSync('pkill', ['-f', '[o]c .*port-forward --namespace=payments-']);
  } catch {
    // Nichts zu beenden.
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
  const page = await context.newPage();
  const pageErrors = [];
  page.on('pageerror', (e) => pageErrors.push(e.message));
  page.on('console', (m) => m.type() === 'error' && pageErrors.push(m.text()));
  const shot = (name) => page.screenshot({ path: path.join(SHOTS, name + '.png') });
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
    await shot('01-leer');

    // --- Cluster durchsuchen ---
    await openCluster();
    await button('payments-dev').click();
    await page.locator('tr[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
    const podRows = await page.locator('tr[data-pod]').count();
    check('Pods von payments-dev werden gelistet', podRows >= 5, `${podRows} Zeilen`);
    const crash = page.locator('tr[data-pod^="notification-worker-"] .status');
    await until(async () => /CrashLoopBackOff|Error/.test(await crash.innerText()), 60000, 1000);
    const crashText = await crash.innerText();
    check('Abstürzender Pod ist rot markiert', /CrashLoopBackOff|Error/.test(crashText) && (await crash.getAttribute('class')).includes('err'), crashText);
    await page.getByLabel('Namespace suchen').fill('test');
    check('Namespace-Suche filtert', (await page.locator('.nsrow').count()) === 1);
    await page.getByLabel('Namespace suchen').fill('');
    await page.locator('.nsrow', { hasText: 'payments-dev' }).hover();
    await page.locator('.nsrow', { hasText: 'payments-dev' }).getByRole('button', { name: 'Als Favorit merken' }).click();
    check('Favoriten stehen oben', (await page.locator('.nsrow').first().innerText()).trim() === 'payments-dev');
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
    await field(second, 'Property').fill('spring.data.redis.port={port}');
    await shot('04-editor');
    await button('Speichern').click();
    await page.getByText('application.properties').waitFor();
    const expectedProps = `payment.api.base-url=http://localhost:${API_PORT}\nspring.data.redis.port=${REDIS_PORT}`;
    check('Properties enthalten die lokalen Ports', (await page.locator('pre.code').innerText()).trim() === expectedProps);
    const stored = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8'));
    check('Profil liegt auf der Platte', stored.profiles.length === 1 && stored.profiles[0].forwards.length === 2);

    // --- Starten und wirklich benutzen ---
    await button('Starten').click();
    await waitState('svc/payment-api', 'active');
    await waitState('svc/redis', 'active');
    check('Beide Forwards werden aktiv', true);
    check('Seitenleiste zählt die aktiven Forwards', (await page.locator('.side .nav[data-profile] .count').innerText()) === '2/2');
    const body = await httpGet(API_PORT);
    check('HTTP über den Forward erreicht den Pod', body === 'payment-api in payments-dev', String(body));
    const pong = await redisPing(REDIS_PORT);
    check('TCP über den Forward erreicht Redis', pong === '+PONG', String(pong));
    const strip = await page.locator('.strip code').innerText();
    check('Befehlszeile zeigt den oc-Aufruf', strip.includes('port-forward') && strip.includes('--namespace=payments-dev'), strip);
    await shot('05-aktiv');

    // --- Kopieren ---
    await row('svc/payment-api').locator('.addr').click();
    await page.locator('.toast', { hasText: 'Kopiert' }).waitFor({ timeout: 3000 });
    check('Klick auf die Adresse kopiert sie', (await clipboard()) === `localhost:${API_PORT}`, await clipboard());
    await button('Kopieren').click();
    check('Properties lassen sich kopieren', (await clipboard()) === expectedProps);
    check('Link in den Browser nur bei HTTP-Ports', (await row('svc/payment-api').locator('a').count()) === 1 && (await row('svc/redis').locator('a').count()) === 0);

    // --- Einzelnen Forward schalten ---
    await row('svc/redis').getByRole('switch').click();
    await waitState('svc/redis', 'stopped');
    check('Einzelner Forward lässt sich stoppen', (await redisPing(REDIS_PORT)) === null && (await stateOf('svc/payment-api')) === 'active');
    check('Profil läuft dabei weiter', (await page.locator('.side .nav[data-profile] .count').innerText()) === '1/2' && (await button('Stoppen').count()) === 1);
    await row('svc/redis').getByRole('switch').click();
    await waitState('svc/redis', 'active');
    check('Einzelner Forward lässt sich wieder starten', (await redisPing(REDIS_PORT)) === '+PONG');

    // --- Pod-Neustart: Forward muss von selbst zurückkommen ---
    oc('delete', 'pods', '-n', 'payments-dev', '-l', 'app=payment-api', '--wait=false');
    // Der Abbruch fällt erst auf, wenn jemand den Forward benutzt.
    const sawBreak = await until(async () => {
      await httpGet(API_PORT);
      return (await stateOf('svc/payment-api')) !== 'active';
    }, 30000, 250);
    check('Abbruch nach Pod-Neustart wird bemerkt', !!sawBreak, await stateOf('svc/payment-api'));
    oc('rollout', 'status', 'deploy/payment-api', '-n', 'payments-dev', '--timeout=120s');
    const recovered = await until(async () => (await httpGet(API_PORT)) === 'payment-api in payments-dev', 60000, 500);
    check('Forward baut sich nach Pod-Neustart selbst neu auf', !!recovered);
    await waitState('svc/payment-api', 'active');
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

    // --- Schnellsuche ---
    await page.keyboard.press('Control+k');
    await page.locator('.palette input').fill('payments-test');
    await page.locator('.result', { hasText: 'Namespace' }).waitFor({ timeout: 5000 });
    await shot('08-suche');
    await page.keyboard.press('Enter');
    await page.getByRole('heading', { name: 'payments-test' }).waitFor({ timeout: 5000 });
    await page.locator('tr[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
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

    // --- Neustart des Programms: Profile bleiben, Forwards nicht ---
    // SIGHUP: so endet ocdeck, wenn das Terminalfenster geschlossen wird.
    server.kill('SIGHUP');
    await until(() => server.exitCode !== null, 5000);
    check('Beenden räumt alle port-forward-Prozesse weg', portForwardProcesses() === '0', portForwardProcesses());
    check('Profile überleben das Beenden', JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles[0].name === 'SIT payments');
    await page.getByText('ocdeck antwortet nicht mehr').waitFor({ timeout: 10000 });
    check('Oberfläche meldet, wenn ocdeck nicht mehr läuft', true);

    const unexpected = pageErrors.filter((e) => !/Failed to load resource|ERR_CONNECTION_REFUSED|net::ERR/.test(e));
    check('Keine Fehler in der Browser-Konsole', unexpected.length === 0, unexpected.slice(0, 3).join(' | '));
  } catch (e) {
    check('Ablauf ohne Abbruch', false, e.message.split('\n')[0]);
    await shot('99-abbruch').catch(() => {});
  } finally {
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
