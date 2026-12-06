// Die Seite im Browser für die Abschnitte von e2e.cjs: was sie lädt und an Fehlern meldet, die allgemeinen
// Griffe in die Oberfläche und die Prüfung, ob etwas erscheint.
'use strict';

const path = require('node:path');
const { check } = require('../harness.cjs');

/**
 * Eine neue Seite in `browser` für die Oberfläche des ocdeck auf `port`. Liefert die Seite, was sie an
 * Verkehr und Fehlern gesehen hat, und Griffe in die Oberfläche; Bildschirmfotos landen in `shots`.
 */
async function openPage(browser, port, shots) {
  const context = await browser.newContext({ viewport: { width: 1180, height: 760 }, colorScheme: 'dark' });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: `http://127.0.0.1:${port}` });
  // Alles, was die Oberfläche lädt oder anspricht, muss vom lokalen ocdeck kommen.
  const own = (url) => new RegExp(`^(http|ws)://127\\.0\\.0\\.1:${port}/`).test(url) || /^(data|blob|about):/.test(url);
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
    page,
    traffic,
    pageErrors,
    shot: (name) => page.screenshot({ path: path.join(shots, name + '.png'), animations: 'disabled' }),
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

/** Prüft, ob alle `locators` binnen je `timeout` ms erscheinen; sonst steht die Meldung von Playwright dabei. */
async function checkVisible(name, timeout, ...locators) {
  for (const locator of locators) {
    const error = await locator.waitFor({ timeout }).then(() => null, (e) => e.message.split('\n').slice(0, 3).join(' | '));
    if (error) return check(name, false, error);
  }
  check(name, true);
}

module.exports = { openPage, checkVisible };
