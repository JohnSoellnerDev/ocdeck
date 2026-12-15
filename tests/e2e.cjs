// End-to-end test. Starts the real ocdeck against the practice cluster and drives the UI in a
// headless browser. The sections run one after another in the same page (order at the very bottom)
// and carry on where the previous one stopped. What else they share is passed to them explicitly.
// Most of them live by topic in tests/e2e/, along with the page and its handles.
//
// Usage:  node tests/e2e.cjs            (after dev/cluster-up.sh and a build)
// Needs:  playwright-core (path through PLAYWRIGHT_CORE) and a Chromium (CHROMIUM_BIN).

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

/** Cleans up what only this test starts. `run` takes care of ocdeck and its folder. */
async function cleanup() {
  try {
    brokenDemo(0);
  } catch {
    // The cluster can't be reached then anyway.
  }
  await browser?.close();
}

/**
 * Starts ocdeck and the browser with the page. Returns what the sections share. That is ocdeck, its
 * folder and the page with everything `openPage` returns for it.
 */
async function setUp() {
  fs.mkdirSync(SHOTS, { recursive: true });
  console.log(`Screenshots: ${SHOTS}`);
  const configDir = workDir('e2e');
  const server = await startOcdeck({ port: PORT, configDir });
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_BIN });
  return { configDir, server, ...(await openPage(browser, PORT, SHOTS)) };
}

async function apiGuard() {
  const noToken = await fetch(`http://127.0.0.1:${PORT}/api/profiles`);
  check('API without the token is refused', noToken.status === 401);
  const wrongHost = await new Promise((resolve) => {
    http
      .get({ host: '127.0.0.1', port: PORT, path: '/api/profiles', headers: { host: 'evil.example', 'x-ocdeck-token': TOKEN } }, (r) => resolve(r.statusCode))
      .on('error', () => resolve(0));
  });
  check('API with a foreign Host header is refused', wrongHost === 401);
}

/** Start without and with the link. */
async function startLink({ page, shot }) {
  await page.goto(`http://127.0.0.1:${PORT}/`);
  await checkVisible('Without the start link the page explains what is missing', 5000, page.getByText('start link'));

  await page.goto(`http://127.0.0.1:${PORT}/#t=${TOKEN}`);
  await page.reload();
  await page.locator('.ctx[data-login="ok"]').waitFor({ timeout: 15000 });
  check('The login is detected', (await page.locator('.ctx').getAttribute('title')).includes('kubernetes-admin'));
  check('The token is no longer in the address bar', !page.url().includes(TOKEN));
  await page.getByText('No profile yet').waitFor();
  const credit = (await page.locator('.side .credit').textContent()).trim();
  check('The sidebar names the version and the author', /^ocdeck \d+\.\d+\.\d+ · © 2026 John Söllner$/.test(credit), credit);
  await shot('01-empty');
}

/** The switches in the settings menu. */
async function settingsMenu({ page, button, shot }) {
  await button('Settings').click();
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
    'The switches in the settings menu are flat pills, on hover too',
    shapes.length === 3 && shapes.every((s) => s.w === 30 && s.h === 18 && s.round && s.filled) && shapes[0].bg === shapes.find((s, i) => i > 0 && s.on === shapes[0].on)?.bg,
    JSON.stringify(shapes),
  );
  await shot('18-settings');
  await page.keyboard.press('Escape');
}

/** Read-only mode, turned on and off again through the settings menu. `reportPod` has files. */
async function writeProtection(t, reportPod) {
  const { page, button, group, panel } = t;
  const { fwin, entry, editor, openFilesOf, go } = fileWindow(t);
  const protect = async () => {
    await button('Settings').click();
    await page.getByRole('switch', { name: 'Read-only' }).click();
    await page.keyboard.press('Escape');
  };
  await protect();
  await page.locator('.ctx .lock').waitFor({ timeout: 5000 });
  await group('ledger-service').hover();
  const tools = group('ledger-service');
  check('Read-only mode takes away scale and restart, logs stay', (await tools.getByRole('button', { name: 'One more pod' }).count()) === 0 && (await tools.getByRole('button', { name: /^Logs of/ }).count()) === 1);
  check('Read-only mode takes away the debugger and log levels', (await tools.getByRole('button', { name: 'Debug' }).count()) === 0 && (await tools.getByRole('button', { name: /^Log levels of/ }).count()) === 0);
  await page.locator('[data-pod="redis-0"]').click();
  await panel.locator('.cont').first().waitFor({ timeout: 10000 });
  check('Read-only mode takes away shell and delete', (await panel.getByRole('button', { name: 'Shell', exact: true }).count()) === 0 && (await panel.getByRole('button', { name: 'Delete pod' }).count()) === 0 && (await panel.getByRole('button', { name: 'Logs', exact: true }).count()) === 1);
  await button('Close details').click();
  await openFilesOf(reportPod);
  await entry('data').waitFor({ timeout: 15000 });
  await go('/app/data/NOTES.md');
  await fwin.getByText('Read-only cluster').waitFor({ timeout: 10000 });
  check('Read-only mode: files are read only', (await editor.getAttribute('readonly')) !== null && (await fwin.getByRole('button', { name: 'Delete file' }).count()) === 0);
  await go('/app/data');
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  check('Read-only mode: no upload, download stays', (await fwin.getByRole('button', { name: 'Upload' }).count()) === 0 && (await fwin.getByRole('button', { name: 'Download folder as .tar' }).count()) === 1);
  await button('Close files').click();
  await button('Close details').click();
  await protect();
  check('Read-only mode can be turned off again', !!(await until(async () => (await page.locator('.ctx .lock').count()) === 0, 5000)));
}

async function history({ page, button, shot }) {
  await button('Command history').click();
  const rows = await page.locator('.hrow').count();
  check('The history lists the commands that ran', rows > 5, `${rows} entries`);
  await shot('09-history');
}

/** Quitting the program. Profiles stay, forwards don't. Then the tally over the whole session. */
async function shutdown({ page, configDir, server, traffic, pageErrors }) {
  // SIGHUP is how ocdeck ends when the terminal window is closed.
  await server.stop('SIGHUP');
  check('Quitting clears away all port-forward processes', portForwards() === 0, portForwards());
  check('Profiles survive quitting', JSON.parse(fs.readFileSync(path.join(configDir, 'profiles.json'), 'utf8')).profiles[0].name === 'SIT payments');
  await checkVisible('The UI reports when ocdeck is no longer running', 10000, page.getByText('ocdeck has stopped responding'));

  check('The UI talks only to the local ocdeck', traffic.total > 20 && traffic.foreign.length === 0, traffic.foreign.slice(0, 3).join(' | ') || `${traffic.total} requests`);
  const unexpected = pageErrors.filter((e) => !/Failed to load resource|ERR_CONNECTION_REFUSED|net::ERR/.test(e));
  check('No errors in the browser console', unexpected.length === 0, unexpected.slice(0, 3).join(' | '));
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
    // The screenshot shows where the UI was when the run aborted.
    await t.shot('99-abort').catch(() => {});
    throw e;
  }
}, cleanup);
