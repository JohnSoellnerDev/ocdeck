// End-to-End-Test: startet das echte ocdeck gegen den Übungs-Cluster und bedient die
// Oberfläche in einem Browser ohne Fenster. Die Abschnitte laufen nacheinander in derselben Seite
// (Reihenfolge ganz unten) und machen dort weiter, wo der vorige aufgehört hat; was sie sonst
// teilen, bekommen sie ausdrücklich übergeben. Die meisten stehen nach Thema in tests/e2e/,
// dort auch die Seite mit ihren Griffen.
//
// Aufruf:  node tests/e2e.cjs            (nach dev/cluster-up.sh und einem Build)
// Braucht: playwright-core (Pfad über PLAYWRIGHT_CORE) und einen Chromium (CHROMIUM_BIN).

const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { PORTS, TOKEN, brokenDemo, check, run, startOcdeck, until, workDir } = require('./harness.cjs');
const { browseCluster, configAndCompare, debugging, diagnosis, logLevels, podsAndLogs, terminal, workloadActions } = require('./e2e/cluster.cjs');
const { containerFiles, fileWindow } = require('./e2e/files.cjs');
const { localStart } = require('./e2e/local.cjs');
const { checkVisible, openPage } = require('./e2e/page.cjs');
const {
  copying,
  editWhileRunning,
  knownForwards,
  outsideAddress,
  podRestart,
  portForwards,
  profileFromService,
  quickSearch,
  shareAndImport,
  startProfile,
  stopAndBusyPort,
  switchOneForward,
} = require('./e2e/profiles.cjs');

const SHOTS = process.env.SHOTS || path.join(os.tmpdir(), 'ocdeck-e2e-shots');
const PORT = PORTS.e2e;

const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core');

let browser = null;

/** Räumt auf, was nur dieser Test startet; ocdeck und seinen Ordner übernimmt `run`. */
async function cleanup() {
  try {
    brokenDemo(0);
  } catch {
    // Der Cluster ist dann ohnehin nicht erreichbar.
  }
  await browser?.close();
}

/**
 * Startet ocdeck und den Browser mit der Seite. Liefert, was die Abschnitte teilen: ocdeck, seinen Ordner
 * und die Seite mit allem, was `openPage` dazu liefert.
 */
async function setUp() {
  fs.mkdirSync(SHOTS, { recursive: true });
  console.log(`Bildschirmfotos: ${SHOTS}`);
  const configDir = workDir('e2e');
  const server = await startOcdeck({ port: PORT, configDir });
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_BIN });
  return { configDir, server, ...(await openPage(browser, PORT, SHOTS)) };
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

async function history({ page, button, shot }) {
  await button('Befehlsverlauf').click();
  const rows = await page.locator('.hrow').count();
  check('Verlauf listet die ausgeführten Befehle', rows > 5, `${rows} Einträge`);
  await shot('09-verlauf');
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
