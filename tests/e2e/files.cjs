// The files in a container, a section of e2e.cjs. The read-only check there needs the handles into
// their window too.
'use strict';

const fs = require('node:fs');
const { check, oc, until } = require('../harness.cjs');
const { checkVisible } = require('./page.cjs');

/** Handles into the window with the files of a pod. */
function fileWindow({ page, panel }) {
  const fwin = page.locator('.filewin');
  return {
    fwin,
    entry: (name) => fwin.locator(`.entry[data-entry="${name}"]`),
    editor: fwin.locator('textarea.editor'),
    /** Opens the files of a pod from the pod list. */
    openFilesOf: async (pod) => {
      await page.locator(`[data-pod="${pod}"]`).click();
      await panel.getByRole('button', { name: 'Files', exact: true }).click();
    },
    /** Jumps to a folder or a file through the field “Open path”. */
    go: async (target) => {
      await fwin.getByLabel('Open path').fill(target);
      await fwin.getByLabel('Open path').press('Enter');
    },
  };
}

/** Files in the container. View, edit, upload and download, delete. Returns the pod used for it. */
async function containerFiles(t) {
  const { page, button, shot } = t;
  const { fwin, entry, editor, openFilesOf, go } = fileWindow(t);
  const inReport = (cmd) => oc('exec', '-n', 'payments-dev', `deploy/report-service`, '--', 'sh', '-c', cmd);
  const reportPod = await page.locator('[data-pod^="report-service-"]').first().getAttribute('data-pod');
  await openFilesOf(reportPod);
  await entry('config').waitFor({ timeout: 15000 });
  const crumbText = async () => (await fwin.locator('.crumbs').innerText()).replace(/\s/g, '');
  check('Files open in the working directory', (await crumbText()) === '/app', await crumbText());
  check('The tree is expanded down to it', (await fwin.locator('.name[data-path="/app/data"]').count()) === 1 && (await fwin.locator('.name[data-path="/etc"]').count()) === 1);
  await entry('data').locator('.name').click();
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  check('The folder shows size, date, permissions and owner', /NOTES\.md\s+52 B\s+\d\d\/\d\d\/\d{4}, \d\d:\d\d\s+rw-r--r--\s+1000:1000/.test(await entry('NOTES.md').innerText()), (await entry('NOTES.md').innerText()).replace(/\n/g, ' | '));
  await fwin.locator('.name[data-path="/app/data/reports"]').click();
  await entry('2026-11.csv').waitFor({ timeout: 10000 });
  await shot('14-files');

  await entry('2026-11.csv').locator('.name').click();
  await editor.waitFor({ timeout: 10000 });
  check('The file opens in the editor', (await editor.inputValue()).startsWith('date;revenue;bookings'));
  await editor.press('Control+End');
  await editor.pressSequentially('2026-12-01;19020.75;431\n');
  await button('Save').waitFor({ timeout: 3000 });
  await shot('15-file-edit');
  await page.keyboard.press('Control+s');
  await page.getByText('Saved').waitFor({ timeout: 10000 });
  check('Save (Ctrl+S) writes into the pod', inReport('cat /app/data/reports/2026-11.csv').includes('2026-12-01;19020.75;431'));

  // Someone changes the file in the pod while it is open.
  inReport('sleep 1; echo "2026-12-02;1;1" >> /app/data/reports/2026-11.csv');
  await editor.press('Control+End');
  await editor.pressSequentially('local\n');
  await button('Save').click();
  await fwin.getByText('changed in the container in the meantime').waitFor({ timeout: 10000 });
  check('A change in the pod is detected on save', !inReport('cat /app/data/reports/2026-11.csv').includes('local'));
  await button('Reload').click();
  check('Reload shows the version in the pod', !!(await until(async () => (await editor.inputValue()).includes('2026-12-02;1;1'), 10000)));

  // Unsaved work is not lost silently.
  await editor.press('Control+End');
  await editor.pressSequentially('do not save\n');
  await fwin.locator('.name[data-path="/app/data/NOTES.md"]').click();
  await fwin.locator('.bar').waitFor({ timeout: 3000 });
  check('Switching with unsaved changes asks first', (await editor.inputValue()).includes('do not save'));
  await fwin.locator('.bar').getByRole('button', { name: 'Discard' }).click();
  check('Discard switches to the other file', !!(await until(async () => (await editor.inputValue()).includes('every morning'), 10000)));

  // If reading the folder fails, “Go to” names that error instead of taking the file for missing.
  const failure = 'Folder not readable in the test';
  await page.route(
    (url) => url.pathname === '/api/files/list' && url.searchParams.get('paths') === '/app/data',
    (route) => route.fulfill({ status: 502, contentType: 'application/json', body: JSON.stringify({ error: { kind: 'other', message: failure } }) }),
    { times: 1 },
  );
  await go('/app/data/missing.txt');
  await checkVisible('“Go to” shows the error from reading the folder, not “does not exist”', 10000, page.locator('.toast', { hasText: failure }));

  await go('/app/config/application.yaml');
  await fwin.getByText('Read-only. The user in the container may not change this file').waitFor({ timeout: 10000 });
  check('A mounted ConfigMap is read-only', (await editor.getAttribute('readonly')) !== null && (await editor.inputValue()).includes('currency: EUR'));
  await go('/app/data/cache/export.log');
  await fwin.getByText('too large to show').waitFor({ timeout: 10000 });
  await shot('16-file-large');
  const [download] = await Promise.all([page.waitForEvent('download', { timeout: 20000 }), fwin.locator('.fempty').getByRole('button', { name: 'Download' }).click()]);
  const downloaded = fs.readFileSync(await download.path());
  check('A large file can be downloaded', download.suggestedFilename() === 'export.log' && downloaded.length > 2 * 1024 * 1024 && downloaded.subarray(0, 6).toString() === '1\n2\n3\n', `${downloaded.length} bytes`);

  await go('/app/data');
  await entry('NOTES.md').waitFor({ timeout: 10000 });
  const upload = { name: 'hello.txt', mimeType: 'text/plain', buffer: Buffer.from('Hello from the test\n') };
  await fwin.locator('input[type=file]').setInputFiles(upload);
  await entry('hello.txt').waitFor({ timeout: 10000 });
  check('Upload creates the file in the pod', inReport('cat /app/data/hello.txt') === 'Hello from the test\n');
  await fwin.locator('input[type=file]').setInputFiles({ ...upload, buffer: Buffer.from('Second version\n') });
  await fwin.getByText(/already exists? in this folder/).waitFor({ timeout: 10000 });
  check('The same name is not replaced without asking', inReport('cat /app/data/hello.txt') === 'Hello from the test\n');
  await fwin.getByRole('button', { name: 'Replace' }).click();
  check('Replace after asking', !!(await until(() => inReport('cat /app/data/hello.txt') === 'Second version\n', 10000)));
  await entry('hello.txt').hover();
  await entry('hello.txt').getByRole('button', { name: 'Delete hello.txt' }).click();
  await entry('hello.txt').getByRole('button', { name: 'Delete?' }).click();
  check('Delete a file after asking', !!(await until(async () => (await entry('hello.txt').count()) === 0, 10000)));
  await fwin.getByRole('button', { name: 'New folder' }).click();
  await fwin.getByLabel('Name of the new folder').fill('archive');
  await fwin.getByRole('button', { name: 'Create' }).click();
  await entry('archive').waitFor({ timeout: 10000 });
  await entry('archive').locator('.name').click();
  await fwin.getByRole('button', { name: 'Delete folder' }).click();
  await fwin.getByRole('button', { name: 'Delete folder and its contents?' }).click();
  check('Create a folder and delete it again', !!(await until(async () => (await entry('archive').count()) === 0 && (await crumbText()) === '/app/data', 10000)));
  await button('Close files').click();
  check('Close files', (await fwin.count()) === 0);
  await button('Close details').click();

  const noShellPod = await page.locator('[data-pod^="ledger-service-"]').first().getAttribute('data-pod');
  await openFilesOf(noShellPod);
  await checkVisible('Container without a shell: a message instead of an empty view', 15000, fwin.getByText('has no shell'));
  await shot('17-files-no-shell');
  await page.keyboard.press('Escape');
  check('Escape closes the files', !!(await until(async () => (await fwin.count()) === 0, 3000)));
  await button('Close details').click();
  return reportPod;
}

module.exports = { fileWindow, containerFiles };
