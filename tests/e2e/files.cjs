// Die Dateien in einem Container, ein Abschnitt von e2e.cjs. Die Griffe in ihr Fenster braucht auch der
// Schreibschutz dort.
'use strict';

const fs = require('node:fs');
const { check, oc, until } = require('../harness.cjs');
const { checkVisible } = require('./page.cjs');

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

module.exports = { fileWindow, containerFiles };
