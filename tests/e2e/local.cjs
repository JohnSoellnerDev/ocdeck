// Lokal starten in der Oberfläche, ein Abschnitt von e2e.cjs.
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { check, oc, until } = require('../harness.cjs');
const { appSource, createProject, fromCluster, localMark, prepareStep, startApp } = require('../checkout.cjs');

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

module.exports = { localStart };
