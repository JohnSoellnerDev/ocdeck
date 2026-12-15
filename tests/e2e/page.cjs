// The page in the browser for the sections of e2e.cjs. What it loads and which errors it reports, the
// general handles into the UI, and the check whether something appears.
'use strict';

const path = require('node:path');
const { check } = require('../harness.cjs');

/**
 * A new page in `browser` for the UI of the ocdeck on `port`. Returns the page, the traffic and errors
 * it saw, and handles into the UI. Screenshots go to `shots`.
 */
async function openPage(browser, port, shots) {
  const context = await browser.newContext({ viewport: { width: 1180, height: 760 }, colorScheme: 'dark' });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: `http://127.0.0.1:${port}` });
  // Everything the UI loads or talks to must come from the local ocdeck.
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
      await button('More').click();
      await page.getByRole('menuitem', { name: item, exact: true }).click();
    },
    openCluster: () => page.locator('.side').getByRole('button', { name: 'Cluster', exact: true }).click(),
    /** The row of a forward in the profile, with its state. */
    row,
    stateOf: (target) => row(target).locator('[data-state]').getAttribute('data-state'),
    stateDot,
    waitState: (target, state, timeout = 20000) => stateDot(target, state).waitFor({ timeout }),
    /** The pods of a service in the pod list. */
    group: (name) => page.locator(`[data-workload="${name}"]`),
    /** The details of a pod. They lie on top of the list. */
    panel: page.locator('.panel'),
  };
}

/** Checks whether all `locators` appear within `timeout` ms each. Otherwise the check carries Playwright's message. */
async function checkVisible(name, timeout, ...locators) {
  for (const locator of locators) {
    const error = await locator.waitFor({ timeout }).then(() => null, (e) => e.message.split('\n').slice(0, 3).join(' | '));
    if (error) return check(name, false, error);
  }
  check(name, true);
}

module.exports = { openPage, checkVisible };
