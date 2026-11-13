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
  const configDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ocdeck-e2e-'));
  const server = spawn(BIN, ['--no-open', '--port', String(PORT), '--oc', OC, '--config-dir', configDir], {
    env: { ...process.env, KUBECONFIG, OCDECK_TOKEN: TOKEN },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let serverLog = '';
  server.stdout.on('data', (d) => (serverLog += d));
  server.stderr.on('data', (d) => (serverLog += d));

  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_BIN });
  const page = await browser.newPage({ viewport: { width: 1180, height: 760 }, colorScheme: 'dark' });
  const pageErrors = [];
  page.on('pageerror', (e) => pageErrors.push(e.message));
  page.on('console', (m) => m.type() === 'error' && pageErrors.push(m.text()));
  const shot = (name) => page.screenshot({ path: path.join(SHOTS, name + '.png') });
  const blocker = net.createServer();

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
    await page.getByText('braucht den Start-Link').waitFor({ timeout: 5000 });
    check('Ohne Start-Link erklärt die Seite, was fehlt', true);

    await page.goto(`http://127.0.0.1:${PORT}/#t=${TOKEN}`);
    await page.reload();
    await page.getByText('angemeldet als kubernetes-admin').waitFor({ timeout: 15000 });
    check('Anmeldung wird erkannt', true);
    check('Token steht nicht mehr in der Adresszeile', !page.url().includes(TOKEN));
    await page.getByText('Noch kein Arbeitsplatz').waitFor();
    await shot('01-leer');

    // --- Cluster durchsuchen ---
    await page.getByRole('button', { name: 'Cluster durchsuchen' }).last().click();
    await page.getByRole('button', { name: 'payments-dev', exact: true }).click();
    await page.locator('tr[data-pod^="payment-api-"]').first().waitFor({ timeout: 15000 });
    const podRows = await page.locator('tr[data-pod]').count();
    check('Pods von payments-dev werden gelistet', podRows >= 5, `${podRows} Zeilen`);
    const crash = page.locator('tr[data-pod^="notification-worker-"] .bdg');
    await until(async () => /CrashLoopBackOff|Error/.test(await crash.innerText()), 60000, 1000);
    const crashText = await crash.innerText();
    const crashClass = await crash.getAttribute('class');
    check('Abstürzender Pod ist rot markiert', /CrashLoopBackOff|Error/.test(crashText) && crashClass.includes('err'), crashText);
    await page.getByPlaceholder('Namespace suchen').fill('test');
    check('Namespace-Suche filtert', (await page.locator('.nsrow').count()) === 1);
    await page.getByPlaceholder('Namespace suchen').fill('');
    await shot('02-cluster');

    // --- Aus einem Service einen Arbeitsplatz machen ---
    await page.locator('[data-service="payment-api"] button').click();
    await page.getByText('Neuer Arbeitsplatz').first().waitFor();
    await page.getByLabel('Name', { exact: true }).fill('SIT payments');
    await page.getByLabel('Lokaler Port', { exact: true }).fill(String(API_PORT));
    await page.getByLabel(/Property-Zeile/).fill('payment.api.base-url=http://localhost:{port}');
    await page.getByRole('button', { name: '+ Forward' }).click();
    const second = page.locator('.fwedit').nth(1);
    // Wie von Hand: tippen und mit Tab weiter, damit das Feld seine Änderung meldet.
    await second.getByLabel('Ziel', { exact: true }).pressSequentially('svc/redis');
    await page.keyboard.press('Tab');
    await until(async () => (await second.getByLabel('Port im Cluster', { exact: true }).inputValue()) === '6379', 5000);
    check('Port des gewählten Service wird vorbelegt', (await second.getByLabel('Port im Cluster', { exact: true }).inputValue()) === '6379');
    await second.getByLabel('Lokaler Port', { exact: true }).fill(String(REDIS_PORT));
    await second.getByLabel(/Property-Zeile/).fill('spring.data.redis.port={port}');
    await shot('03-editor');
    await page.getByRole('button', { name: 'Speichern' }).click();
    await page.getByText('Für application.properties').waitFor();
    const props = await page.locator('pre.code').innerText();
    check(
      'Properties enthalten die lokalen Ports',
      props.includes(`payment.api.base-url=http://localhost:${API_PORT}`) && props.includes(`spring.data.redis.port=${REDIS_PORT}`),
    );
    const stored = JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8'));
    check('Profil liegt auf der Platte', stored.profiles.length === 1 && stored.profiles[0].forwards.length === 2);

    // --- Starten und wirklich benutzen ---
    const apiState = page.locator('[data-forward="svc/payment-api"] [data-state]');
    const redisState = page.locator('[data-forward="svc/redis"] [data-state]');
    await page.getByRole('button', { name: 'Alle starten' }).click();
    await page.locator('[data-forward="svc/payment-api"] [data-state="active"]').waitFor({ timeout: 20000 });
    await page.locator('[data-forward="svc/redis"] [data-state="active"]').waitFor({ timeout: 20000 });
    check('Beide Forwards werden aktiv', true);
    const body = await httpGet(API_PORT);
    check('HTTP über den Forward erreicht den Pod', body === 'payment-api in payments-dev', String(body));
    const pong = await redisPing(REDIS_PORT);
    check('TCP über den Forward erreicht Redis', pong === '+PONG', String(pong));
    const strip = await page.locator('.strip code').innerText();
    check('Befehlszeile zeigt den oc-Aufruf', strip.includes('port-forward') && strip.includes('--namespace=payments-dev'), strip);
    await shot('04-aktiv');

    // --- Pod-Neustart: Forward muss von selbst zurückkommen ---
    oc('delete', 'pods', '-n', 'payments-dev', '-l', 'app=payment-api', '--wait=false');
    // Der Abbruch fällt erst auf, wenn jemand den Forward benutzt.
    const sawBreak = await until(async () => {
      await httpGet(API_PORT);
      return (await apiState.getAttribute('data-state')) !== 'active';
    }, 30000, 250);
    check('Abbruch nach Pod-Neustart wird bemerkt', !!sawBreak, await apiState.getAttribute('data-state'));
    oc('rollout', 'status', 'deploy/payment-api', '-n', 'payments-dev', '--timeout=120s');
    const recovered = await until(async () => (await httpGet(API_PORT)) === 'payment-api in payments-dev', 60000, 500);
    check('Forward baut sich nach Pod-Neustart selbst neu auf', !!recovered);
    await page.locator('[data-forward="svc/payment-api"] [data-state="active"]').waitFor({ timeout: 20000 });
    check('Neuaufbau wird angezeigt', (await page.locator('[data-forward="svc/payment-api"]').innerText()).includes('neu aufgebaut'));
    check('Der andere Forward blieb dabei aktiv', (await redisState.getAttribute('data-state')) === 'active');
    await shot('05-neu-aufgebaut');

    // --- Stoppen räumt die Prozesse weg ---
    await page.getByRole('button', { name: 'Alle stoppen' }).click();
    await page.locator('[data-forward="svc/payment-api"] [data-state="stopped"]').waitFor({ timeout: 10000 });
    check('Nach dem Stoppen ist der Port zu', (await httpGet(API_PORT)) === null);
    check('Nach dem Stoppen läuft kein port-forward mehr', portForwardProcesses() === '0', portForwardProcesses());

    // --- Belegter lokaler Port ---
    await new Promise((r) => blocker.listen(API_PORT, '127.0.0.1', r));
    await page.getByRole('button', { name: 'Alle starten' }).click();
    await page.locator('[data-forward="svc/payment-api"] [data-state="port_busy"]').waitFor({ timeout: 10000 });
    const busyText = await page.locator('[data-forward="svc/payment-api"]').innerText();
    check('Belegter Port wird gemeldet, mit Verursacher', busyText.includes(`Port ${API_PORT} ist belegt`), busyText.replace(/\s+/g, ' '));
    await shot('06-port-belegt');
    await new Promise((r) => blocker.close(r));
    await page.locator('[data-forward="svc/payment-api"] [data-state="active"]').waitFor({ timeout: 15000 });
    check('Sobald der Port frei ist, startet der Forward von selbst', (await httpGet(API_PORT)) === 'payment-api in payments-dev');

    // --- Bearbeiten im laufenden Betrieb ---
    await page.getByRole('button', { name: 'Bearbeiten' }).click();
    await page.locator('.fwedit').first().getByLabel('Lokaler Port', { exact: true }).fill(String(API_PORT + 1));
    await page.getByRole('button', { name: 'Speichern' }).click();
    await page.locator('[data-forward="svc/payment-api"] [data-state="active"]').waitFor({ timeout: 20000 });
    check('Geänderter Port gilt sofort', (await httpGet(API_PORT + 1)) === 'payment-api in payments-dev' && (await httpGet(API_PORT)) === null);

    // --- Ungültige Eingabe ---
    await page.getByRole('button', { name: 'Bearbeiten' }).click();
    await page.locator('.fwedit').first().getByLabel('Ziel', { exact: true }).fill('--kubeconfig=/etc/passwd');
    await page.getByRole('button', { name: 'Speichern' }).click();
    await page.getByText('ist kein gültiges Ziel').waitFor({ timeout: 5000 });
    check('Ungültiges Ziel wird abgelehnt und erklärt', true);
    await page.getByRole('button', { name: 'Abbrechen' }).click();

    // --- Nicht vorhandener Service: Fehler sichtbar, kein Absturz ---
    await page.getByRole('button', { name: 'Duplizieren' }).click();
    await page.getByLabel('Name', { exact: true }).fill('Kaputt');
    await page.locator('.fwedit').nth(1).getByRole('button', { name: 'Entfernen' }).click();
    await page.locator('.fwedit').first().getByLabel('Ziel', { exact: true }).fill('svc/gibt-es-nicht');
    await page.locator('.fwedit').first().getByLabel('Lokaler Port', { exact: true }).fill('18099');
    await page.getByRole('button', { name: 'Speichern' }).click();
    await page.getByRole('button', { name: 'Alle starten' }).click();
    await page.locator('[data-forward="svc/gibt-es-nicht"] [data-state="reconnecting"]').waitFor({ timeout: 15000 });
    const missing = await page.locator('[data-forward="svc/gibt-es-nicht"]').innerText();
    check('Fehlender Service: Meldung von oc wird gezeigt', /not found/i.test(missing), missing.replace(/\s+/g, ' '));
    await shot('07-fehler');
    await page.getByRole('button', { name: 'Alle stoppen' }).click();
    await page.getByRole('button', { name: 'Arbeitsplatz löschen' }).click();
    await page.getByRole('button', { name: 'Löschen', exact: true }).click();
    await until(async () => (await page.locator('.side .it small').count()) === 1, 5000);
    check('Löschen entfernt den Arbeitsplatz', (await page.locator('.side .it small').count()) === 1);

    // --- Verlauf ---
    await page.getByRole('button', { name: /^Verlauf/ }).click();
    const rows = await page.locator('.hrow').count();
    check('Verlauf listet die ausgeführten Befehle', rows > 5, `${rows} Einträge`);
    await shot('08-verlauf');

    // --- Neustart des Programms: Profile bleiben, Forwards nicht ---
    server.kill('SIGTERM');
    await until(() => server.exitCode !== null, 5000);
    check('Beenden räumt alle port-forward-Prozesse weg', portForwardProcesses() === '0', portForwardProcesses());
    check('Profile überleben das Beenden', JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles[0].name === 'SIT payments');
    await page.getByText('Keine Verbindung zu ocdeck').waitFor({ timeout: 10000 });
    check('Oberfläche meldet, wenn ocdeck nicht mehr läuft', true);

    check('Keine Fehler in der Browser-Konsole', pageErrors.filter((e) => !/Failed to load resource|ERR_CONNECTION_REFUSED|net::ERR/.test(e)).length === 0, pageErrors.slice(0, 3).join(' | '));
  } catch (e) {
    check('Ablauf ohne Abbruch', false, e.message.split('\n')[0]);
    await shot('99-abbruch').catch(() => {});
  } finally {
    blocker.close();
    await browser.close();
    if (server.exitCode === null) server.kill('SIGKILL');
    fs.rmSync(configDir, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} von ${results.length} Prüfungen bestanden. Bildschirmfotos: ${SHOTS}`);
  if (failed.length) console.log('Serverausgabe:\n' + serverLog);
  process.exit(failed.length ? 1 : 0);
})();
