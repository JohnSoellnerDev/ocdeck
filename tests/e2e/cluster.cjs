// Der Cluster-Browser, Abschnitte von e2e.cjs: Namespaces und Pods, Pod-Details und Logs, Konfiguration
// und Vergleich, Skalieren und Neustarten, das Terminal, die Diagnose kaputter Dienste, Log-Level und
// der Debugger.
'use strict';

const { brokenDemo, check, oc, ocProcesses, until } = require('../harness.cjs');
const { fakeIde } = require('../ide.cjs');
const { checkVisible } = require('./page.cjs');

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
  // Das Panel liegt über der Liste; vor dem nächsten Pod wird es geschlossen. Die Wartezeit ist lang wie in
  // `diagnoses` (tests/api.cjs): audit-log läuft zwischen zwei Neustarts jeweils ein paar Sekunden ohne Befund.
  const whyOf = async (app, keepOpen = false) => {
    await page.locator(`[data-pod^="${app}-"]`).first().click();
    await why.waitFor({ timeout: 60000 });
    const text = (await why.innerText()).replace(/\s+/g, ' ');
    if (!keepOpen) await button('Details schließen').click();
    return text;
  };
  check('Diagnose: fehlendes Secret', (await whyOf('invoice-service')).includes('Das Secret „invoice-db“ fehlt.'));
  // Ohne OOMKilled vom Cluster (siehe `diagnoses` in tests/api.cjs) steht der Speicher als Vermutung da.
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

module.exports = { browseCluster, podsAndLogs, configAndCompare, workloadActions, terminal, diagnosis, logLevels, debugging };
