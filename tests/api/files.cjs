// The files in a container through the API, a section of api.cjs.
'use strict';

const crypto = require('node:crypto');
const { CONTEXT, check, oc } = require('../harness.cjs');
const { NS, PORT, api, get, podsOf, request, scope, whileProtected } = require('./common.cjs');

/** For calls without the token. Download links and the refusal without a token. */
const origin = `http://127.0.0.1:${PORT}`;

/** Files in the container. Read, write, upload and download, create and delete, with their limits. */
async function containerFiles() {
  // report-service: Debian, runs as user 1000, config read-only from a ConfigMap.
  oc('rollout', 'status', 'deploy/report-service', '-n', NS, '--timeout=180s');
  const reportPod = podsOf('report-service')[0];
  const ft = { context: CONTEXT, namespace: NS, name: reportPod, container: 'app' };
  const fq = (extra) => '?' + new URLSearchParams({ ...ft, ...extra });
  const listing = (...paths) => get('/files/list' + fq({ paths: paths.join('\n') }));
  const readFile = (p) => get('/files/read' + fq({ path: p }));
  const writeFile = async (p, body, extra = {}) => {
    const res = await request('/files/write' + fq({ path: p, ...extra }), {
      method: 'PUT',
      headers: { 'content-type': 'application/octet-stream' },
      body,
    });
    return { status: res.status, body: await res.json().catch(() => null) };
  };
  const fetchDownload = async (p, dir = false) => {
    const link = await api('POST', '/files/link', { ...ft, path: p, dir });
    if (link.status !== 200) return { link, data: null };
    const res = await fetch(origin + link.body.url);
    return { link, res, data: Buffer.from(await res.arrayBuffer()) };
  };
  const names = (l) => (l?.entries ?? []).map((e) => e.name);

  const start = await listing('.', '/');
  const [workingDir, rootDir] = start.body?.listings ?? [];
  check('Files: working directory and root in one call', start.status === 200 && workingDir?.path === '/app' && rootDir?.path === '/' && names(rootDir).includes('etc'), JSON.stringify(start.body).slice(0, 160));
  const config = (await listing('/app/config', '/root')).body.listings;
  const appYaml = config[0].entries.find((e) => e.name === 'application.yaml');
  const dataLink = config[0].entries.find((e) => e.name === '..data');
  check('Links show what they point to', appYaml?.link && appYaml.kind === 'file' && dataLink?.link && dataLink.kind === 'dir', JSON.stringify(appYaml));
  check('Folder without read permission: a message instead of an empty list', /may not read/.test(config[1].error ?? ''), config[1].error);
  const yaml = await readFile('/app/config/application.yaml');
  check('Read a file', yaml.status === 200 && /port: 8080/.test(yaml.body.text) && yaml.body.writable === false, JSON.stringify(yaml.body).slice(0, 160));
  const big = await readFile('/app/data/cache/export.log');
  check('Large file: download only', big.body?.too_large === true && big.body.text === null && big.body.size > 2 * 1024 * 1024, JSON.stringify(big.body));
  const bin = await readFile('/app/data/cache/snapshot.bin');
  check('A binary file is detected', bin.body?.binary === true && bin.body.text === null && bin.body.size === 65536);
  const proc = await readFile('/proc/self/status');
  check('Files without a size (/proc) are still read', /^Name:/m.test(proc.body?.text ?? ''), JSON.stringify(proc.body).slice(0, 120));
  const missing = await readFile('/app/does-not-exist');
  check('Missing file: a clear message', missing.status === 502 && missing.body.error.kind === 'not_found', JSON.stringify(missing.body));

  // If the name were read as a command, /app/data/x would appear (the script runs in /app).
  // The Ü and the curly quotes test names and contents beyond ASCII.
  const odd = '/app/data/Note with Ü $(cd data; touch x) & ;.txt';
  const text = 'First line\nSecond line with Ü and “curly quotes”\n';
  const created = await writeFile(odd, text, { new: 'true' });
  check('Create a new file with an unusual name', created.status === 200 && created.body.size === Buffer.byteLength(text), JSON.stringify(created.body));
  const again = await writeFile(odd, 'x', { new: 'true' });
  check('Create overwrites nothing', again.status === 409 && again.body.error.kind === 'conflict');
  const readBack = await readFile(odd);
  check('The content comes back unchanged', readBack.body?.text === text && readBack.body.writable === true);
  const injected = (await listing('/app/data')).body.listings[0];
  check('The name is not run as a command', !names(injected).includes('x') && names(injected).includes(odd.split('/').pop()), names(injected).join(', '));
  const stale = await writeFile(odd, 'new', { expect: String(readBack.body.modified - 100) });
  check('Saving over a file changed in the meantime is refused', stale.status === 409 && /in the meantime/.test(stale.body.error.message));
  const saved = await writeFile(odd, 'new\n', { expect: String(readBack.body.modified) });
  check('Save with a matching version', saved.status === 200 && (await readFile(odd)).body.text === 'new\n');
  const roFile = await writeFile('/app/config/application.yaml', 'x');
  check('Mounted ConfigMap: a message about the read-only file system', roFile.status === 502 && roFile.body.error.kind === 'forbidden' && /read-only/.test(roFile.body.error.message), roFile.body?.error?.message);
  const noRight = await writeFile('/app/new.txt', 'x', { new: 'true' });
  check('Without write permission: a message', noRight.body?.error?.kind === 'forbidden' && /may not do that here/.test(noRight.body.error.message), noRight.body?.error?.message);

  const payload = crypto.randomBytes(3 * 1024 * 1024 + 17);
  const uploaded = await writeFile('/app/data/upload.bin', payload, { new: 'true' });
  const down = await fetchDownload('/app/data/upload.bin');
  check('Upload 3 MB and download it unchanged', uploaded.status === 200 && down.res?.status === 200 && down.data.equals(payload), `${down.data?.length} bytes`);
  check('Download with the file name', /attachment; filename="upload.bin"/.test(down.res?.headers.get('content-disposition') ?? ''));
  const reused = await fetch(origin + down.link.body.url);
  check('A download link works only once', reused.status === 410);
  const tar = await fetchDownload('/app/data/reports', true);
  check('Folder as a tar archive', tar.res?.status === 200 && tar.link.body.name === 'reports.tar' && tar.data.includes(Buffer.from('./reports/2026-11.csv')), `${tar.data?.length} bytes`);
  const badDownload = await api('POST', '/files/link', { ...ft, path: '/app/does-not-exist' });
  check('Downloading a missing file fails at the link already', badDownload.status === 502 && badDownload.body.error.kind === 'not_found');

  const made = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/new' });
  await writeFile('/app/data/new/a.txt', 'a', { new: 'true' });
  const notRecursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/new' });
  const recursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/new', recursive: true });
  const deletedFile = await api('POST', '/files/delete', { ...ft, path: odd });
  const afterDelete = names((await listing('/app/data')).body.listings[0]);
  check('Create and delete a folder, a folder with its contents only when asked', made.status === 200 && notRecursive.status === 502 && recursive.status === 200 && !afterDelete.includes('new'));
  check('Delete a file', deletedFile.status === 200 && !afterDelete.includes(odd.split('/').pop()));
  await api('POST', '/files/delete', { ...ft, path: '/app/data/upload.bin' });

  const badPaths = await Promise.all([
    readFile('app/relative'),
    readFile('/a\nb'),
    api('POST', '/files/delete', { ...ft, path: '/', recursive: true }),
    api('POST', '/files/delete', { ...ft, path: '/app/data/../config', recursive: true }),
  ]);
  check('Invalid paths are refused (relative, line break, root, ..)', badPaths.every((r) => r.status === 400), badPaths.map((r) => r.status).join(','));
  const noToken = await fetch(`${origin}/api/files/read` + fq({ path: '/etc/hostname' }));
  check('Files only with the token', noToken.status === 401);
  const noShellFiles = await get('/files/list' + scope({ name: podsOf('ledger-service')[0], paths: '.' }));
  check('Container without a shell: a clear message', noShellFiles.status === 502 && /no shell/.test(noShellFiles.body.error.message), noShellFiles.body?.error?.message);
  const fileCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check('The command log shows oc exec with the path as an argument', fileCmds.some((c) => c.includes(`exec --namespace=${NS} pod/${reportPod} --container=app -- sh -c`) && c.endsWith("sh /app/config/application.yaml 2097152")));

  await whileProtected(async () => {
    const lockedWrite = await writeFile('/app/data/x.txt', 'x', { new: 'true' });
    const lockedDelete = await api('POST', '/files/delete', { ...ft, path: '/app/data/NOTES.md' });
    const lockedMkdir = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/y' });
    check('Read-only mode blocks write, delete and create', [lockedWrite, lockedDelete, lockedMkdir].every((r) => r.status === 403 && r.body.error.kind === 'protected'));
    const lockedRead = await readFile('/app/data/NOTES.md');
    const lockedDown = await fetchDownload('/app/data/NOTES.md');
    check('Read and download still work in read-only mode', lockedRead.status === 200 && lockedDown.res?.status === 200 && /Notes/.test(lockedDown.data.toString()));
  });
}

module.exports = { containerFiles };
