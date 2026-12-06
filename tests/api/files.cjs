// Die Dateien in einem Container über die Schnittstelle, ein Abschnitt von api.cjs.
'use strict';

const crypto = require('node:crypto');
const { CONTEXT, check, oc } = require('../harness.cjs');
const { NS, PORT, api, get, podsOf, request, scope, whileProtected } = require('./common.cjs');

/** Für Aufrufe ohne Token: Download-Links und die Abweisung ohne Token. */
const origin = `http://127.0.0.1:${PORT}`;

/** Dateien im Container: lesen, schreiben, hoch- und herunterladen, anlegen und löschen, mit ihren Grenzen. */
async function containerFiles() {
  // report-service: Debian, läuft als Benutzer 1000, Konfiguration schreibgeschützt aus einer ConfigMap.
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
  check('Dateien: Arbeitsverzeichnis und Wurzel in einem Aufruf', start.status === 200 && workingDir?.path === '/app' && rootDir?.path === '/' && names(rootDir).includes('etc'), JSON.stringify(start.body).slice(0, 160));
  const config = (await listing('/app/config', '/root')).body.listings;
  const appYaml = config[0].entries.find((e) => e.name === 'application.yaml');
  const dataLink = config[0].entries.find((e) => e.name === '..data');
  check('Verweise zeigen, worauf sie zeigen', appYaml?.link && appYaml.kind === 'file' && dataLink?.link && dataLink.kind === 'dir', JSON.stringify(appYaml));
  check('Ordner ohne Leserecht: Meldung statt leerer Liste', /nicht lesen/.test(config[1].error ?? ''), config[1].error);
  const yaml = await readFile('/app/config/application.yaml');
  check('Datei lesen', yaml.status === 200 && /port: 8080/.test(yaml.body.text) && yaml.body.writable === false, JSON.stringify(yaml.body).slice(0, 160));
  const big = await readFile('/app/data/cache/export.log');
  check('Große Datei: nur zum Herunterladen', big.body?.too_large === true && big.body.text === null && big.body.size > 2 * 1024 * 1024, JSON.stringify(big.body));
  const bin = await readFile('/app/data/cache/snapshot.bin');
  check('Binärdatei wird erkannt', bin.body?.binary === true && bin.body.text === null && bin.body.size === 65536);
  const proc = await readFile('/proc/self/status');
  check('Dateien ohne Größe (/proc) werden trotzdem gelesen', /^Name:/m.test(proc.body?.text ?? ''), JSON.stringify(proc.body).slice(0, 120));
  const missing = await readFile('/app/gibt-es-nicht');
  check('Fehlende Datei: verständliche Meldung', missing.status === 502 && missing.body.error.kind === 'not_found', JSON.stringify(missing.body));

  // Würde der Name als Befehl gelesen, entstünde /app/data/x (das Skript läuft in /app).
  const odd = '/app/data/Notiz mit Ümlaut $(cd data; touch x) & ;.txt';
  const text = 'Erste Zeile\nZweite Zeile mit Ümlaut und „Anführungszeichen“\n';
  const created = await writeFile(odd, text, { new: 'true' });
  check('Neue Datei mit ungewöhnlichem Namen anlegen', created.status === 200 && created.body.size === Buffer.byteLength(text), JSON.stringify(created.body));
  const again = await writeFile(odd, 'x', { new: 'true' });
  check('Anlegen überschreibt nichts', again.status === 409 && again.body.error.kind === 'conflict');
  const readBack = await readFile(odd);
  check('Inhalt kommt unverändert zurück', readBack.body?.text === text && readBack.body.writable === true);
  const injected = (await listing('/app/data')).body.listings[0];
  check('Der Name wird nicht als Befehl ausgeführt', !names(injected).includes('x') && names(injected).includes(odd.split('/').pop()), names(injected).join(', '));
  const stale = await writeFile(odd, 'neu', { expect: String(readBack.body.modified - 100) });
  check('Speichern über eine inzwischen geänderte Datei wird abgelehnt', stale.status === 409 && /inzwischen/.test(stale.body.error.message));
  const saved = await writeFile(odd, 'neu\n', { expect: String(readBack.body.modified) });
  check('Speichern mit passendem Stand', saved.status === 200 && (await readFile(odd)).body.text === 'neu\n');
  const roFile = await writeFile('/app/config/application.yaml', 'x');
  check('Eingebundene ConfigMap: Meldung zum Schreibschutz', roFile.status === 502 && roFile.body.error.kind === 'forbidden' && /schreibgeschützt/.test(roFile.body.error.message), roFile.body?.error?.message);
  const noRight = await writeFile('/app/neu.txt', 'x', { new: 'true' });
  check('Ohne Schreibrecht: Meldung', noRight.body?.error?.kind === 'forbidden' && /darf das hier nicht/.test(noRight.body.error.message), noRight.body?.error?.message);

  const payload = crypto.randomBytes(3 * 1024 * 1024 + 17);
  const uploaded = await writeFile('/app/data/upload.bin', payload, { new: 'true' });
  const down = await fetchDownload('/app/data/upload.bin');
  check('3 MB hochladen und unverändert herunterladen', uploaded.status === 200 && down.res?.status === 200 && down.data.equals(payload), `${down.data?.length} Bytes`);
  check('Download mit Dateinamen', /attachment; filename="upload.bin"/.test(down.res?.headers.get('content-disposition') ?? ''));
  const reused = await fetch(origin + down.link.body.url);
  check('Ein Download-Link gilt nur einmal', reused.status === 410);
  const tar = await fetchDownload('/app/data/reports', true);
  check('Ordner als tar-Archiv', tar.res?.status === 200 && tar.link.body.name === 'reports.tar' && tar.data.includes(Buffer.from('./reports/2026-11.csv')), `${tar.data?.length} Bytes`);
  const badDownload = await api('POST', '/files/link', { ...ft, path: '/app/gibt-es-nicht' });
  check('Download einer fehlenden Datei scheitert schon beim Link', badDownload.status === 502 && badDownload.body.error.kind === 'not_found');

  const made = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/neu' });
  await writeFile('/app/data/neu/a.txt', 'a', { new: 'true' });
  const notRecursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/neu' });
  const recursive = await api('POST', '/files/delete', { ...ft, path: '/app/data/neu', recursive: true });
  const deletedFile = await api('POST', '/files/delete', { ...ft, path: odd });
  const afterDelete = names((await listing('/app/data')).body.listings[0]);
  check('Ordner anlegen und löschen, Ordner nur ausdrücklich samt Inhalt', made.status === 200 && notRecursive.status === 502 && recursive.status === 200 && !afterDelete.includes('neu'));
  check('Datei löschen', deletedFile.status === 200 && !afterDelete.includes(odd.split('/').pop()));
  await api('POST', '/files/delete', { ...ft, path: '/app/data/upload.bin' });

  const badPaths = await Promise.all([
    readFile('app/relativ'),
    readFile('/a\nb'),
    api('POST', '/files/delete', { ...ft, path: '/', recursive: true }),
    api('POST', '/files/delete', { ...ft, path: '/app/data/../config', recursive: true }),
  ]);
  check('Ungültige Pfade werden abgelehnt (relativ, Zeilenumbruch, Wurzel, ..)', badPaths.every((r) => r.status === 400), badPaths.map((r) => r.status).join(','));
  const noToken = await fetch(`${origin}/api/files/read` + fq({ path: '/etc/hostname' }));
  check('Dateien nur mit Token', noToken.status === 401);
  const noShellFiles = await get('/files/list' + scope({ name: podsOf('ledger-service')[0], paths: '.' }));
  check('Container ohne Shell: klare Meldung', noShellFiles.status === 502 && /keine Shell/.test(noShellFiles.body.error.message), noShellFiles.body?.error?.message);
  const fileCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check('Befehlsprotokoll zeigt oc exec mit Pfad als Argument', fileCmds.some((c) => c.includes(`exec --namespace=${NS} pod/${reportPod} --container=app -- sh -c`) && c.endsWith("sh /app/config/application.yaml 2097152")));

  await whileProtected(async () => {
    const lockedWrite = await writeFile('/app/data/x.txt', 'x', { new: 'true' });
    const lockedDelete = await api('POST', '/files/delete', { ...ft, path: '/app/data/NOTES.md' });
    const lockedMkdir = await api('POST', '/files/mkdir', { ...ft, path: '/app/data/y' });
    check('Schreibschutz blockt Schreiben, Löschen und Anlegen', [lockedWrite, lockedDelete, lockedMkdir].every((r) => r.status === 403 && r.body.error.kind === 'protected'));
    const lockedRead = await readFile('/app/data/NOTES.md');
    const lockedDown = await fetchDownload('/app/data/NOTES.md');
    check('Lesen und Herunterladen bleiben im Schreibschutz möglich', lockedRead.status === 200 && lockedDown.res?.status === 200 && /Notizen/.test(lockedDown.data.toString()));
  });
}

module.exports = { containerFiles };
