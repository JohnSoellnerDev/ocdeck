// Das gemeinsame Gerüst der Integrationstests: Prüfungen und Bilanz, Warten, `oc` gegen den
// Übungs-Cluster, ocdeck starten und ansprechen, die Prozesse des eigenen Laufs finden und am Ende
// aufräumen. Läuft nur unter Linux, weil es die Prozesse unter /proc liest.
'use strict';

const { spawn, execFileSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const OC = path.join(ROOT, '.dev/bin/oc');
const KUBECONFIG = path.join(ROOT, '.dev/kubeconfig');
const BIN = process.env.OCDECK_BIN || path.join(ROOT, 'target/debug/ocdeck');
const CONTEXT = 'kind-ocdeck-dev';
// Nur Ziffern und Buchstaben: Mehr liest die Oberfläche aus dem Start-Link nicht (ui/src/lib/api.ts).
const TOKEN = crypto.randomBytes(16).toString('hex');
/**
 * Die Ports der ocdeck je Test. Jeder Test hat eigene, auch für seine Forwards (oben im Test): So
 * gerät keiner an das ocdeck oder die Forwards eines anderen, der gerade läuft.
 */
const PORTS = { e2e: 4791, api: 4792, apiBackground: 4793, local: 4794, kafka: 4795 };

// Was ein Test mit `ENV` startet, erbt diese Variable, auch die oc-Prozesse eines ocdeck und ein
// ocdeck im Hintergrund. Daran erkennt der Test seine eigenen Prozesse; ein anderes ocdeck auf diesem
// Rechner (etwa eine Sandbox) hat eigene Forwards, die er weder zählen noch beenden darf.
const RUN_VAR = 'OCDECK_TEST_RUN';
const RUN = String(process.pid);
/** Die Umgebung für alles, was ein Test startet: der Übungs-Cluster und die Kennung dieses Laufs. */
const ENV = { ...process.env, KUBECONFIG, [RUN_VAR]: RUN };

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Fragt `fn`, bis es etwas Wahres liefert, und gibt das zurück; nach `timeoutMs` null. */
async function until(fn, timeoutMs, stepMs = 300) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(stepMs);
  }
}

// --- Prüfungen ---

const results = [];
/** So viel von der Begründung einer fehlgeschlagenen Prüfung kommt ins Protokoll. */
const DETAIL_LIMIT = 800;
/** So viel von der Ausgabe jedes gestarteten Programms steht am Ende, wenn etwas fehlschlug. */
const LOG_TAIL = 3000;

/** Hält eine Prüfung fest. `detail` hilft bei der Fehlersuche und erscheint nur, wenn sie fehlschlägt. */
function check(name, ok, detail = '') {
  results.push({ name, ok: !!ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${!ok && detail !== '' ? `  (${String(detail).slice(0, DETAIL_LIMIT)})` : ''}`);
}

/**
 * Führt einen Test aus. Vorher beendet es, was abgebrochene Läufe hinterlassen haben; ein Abbruch zählt
 * als fehlgeschlagene Prüfung. Danach räumt erst `cleanup` des Tests auf, solange ocdeck noch läuft (es
 * holt etwa Umleitungen über die Schnittstelle zurück), dann werden alle gestarteten Programme beendet
 * und die Arbeitsordner gelöscht. Zuletzt die Bilanz und der Exit-Code.
 */
async function run(main, cleanup = async () => {}) {
  await stopLeftovers();
  try {
    await main();
  } catch (e) {
    check('Ablauf ohne Abbruch', false, String(e?.stack ?? e).split('\n').slice(0, 3).join(' | '));
  } finally {
    try {
      await cleanup();
    } catch (e) {
      console.log(`Aufräumen gescheitert: ${e.message}`);
    }
    for (const program of programs.toReversed()) await program.stop();
    for (const dir of workDirs) fs.rmSync(dir, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} von ${results.length} Prüfungen bestanden.`);
  if (failed.length) for (const program of programs) console.log(`--- ${program.name} ---\n${program.log.slice(-LOG_TAIL)}`);
  process.exit(failed.length ? 1 : 0);
}

// --- Programme und Prozesse ---

const programs = [];

/** Ein gestartetes Programm; seine Ausgabe sammelt sich in `log`. */
class Program {
  constructor(name, command, args, env) {
    this.name = name;
    this.log = '';
    this.child = spawn(command, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
    this.child.stdout.on('data', (d) => (this.log += d));
    this.child.stderr.on('data', (d) => (this.log += d));
    // Ließ es sich nicht starten (etwa ohne java), steht das im Log, statt den Test abzubrechen.
    this.child.on('error', (e) => (this.log += `${e}\n`));
  }

  get running() {
    return this.child.exitCode === null && this.child.signalCode === null;
  }

  /** Beendet es mit `signal`, nach 20 s hart: So lange kann ocdeck brauchen, wenn es dabei eine Umleitung im Cluster zurücknimmt. */
  async stop(signal = 'SIGTERM') {
    if (!this.running) return;
    this.child.kill(signal);
    if (!(await until(() => !this.running, 20000, 100))) this.child.kill('SIGKILL');
  }
}

/** Startet ein Programm mit `env`; am Ende des Laufs wird es beendet. */
function launch(name, command, args, env) {
  const program = new Program(name, command, args, env);
  programs.push(program);
  return program;
}

/** Startet ocdeck mit eigenem Konfigurationsordner und wartet, bis es antwortet. */
async function startOcdeck({ port, configDir, env = {}, ocPath = OC }) {
  // Meldungen gehen an /bin/true statt an den Desktop dessen, der die Tests laufen lässt.
  const server = launch(`ocdeck auf Port ${port}`, BIN, ['--no-open', '--port', String(port), '--oc', ocPath, '--config-dir', configDir], {
    ...ENV,
    OCDECK_TOKEN: TOKEN,
    OCDECK_NOTIFY_CMD: '/bin/true',
    ...env,
  });
  const { get } = client(port);
  if (!(await until(() => get('/session').then((r) => r.status === 200, () => false), 10000, 100))) {
    throw new Error(`ocdeck auf Port ${port} antwortet nicht: ${server.log.slice(-500)}`);
  }
  return server;
}

/** Die Schnittstelle des ocdeck auf `port`, mit dem Token dieses Laufs. */
function client(port) {
  const request = (route, init = {}) => fetch(`http://127.0.0.1:${port}/api${route}`, { ...init, headers: { 'x-ocdeck-token': TOKEN, ...init.headers } });
  async function api(method, route, body) {
    const res = await request(route, {
      method,
      headers: body ? { 'content-type': 'application/json' } : {},
      body: body ? JSON.stringify(body) : undefined,
    });
    return { status: res.status, body: await res.json().catch(() => null) };
  }
  /** Führt `fn` im Schreibschutz des Übungs-Clusters aus; danach ist er wieder aus, auch wenn `fn` scheitert. */
  async function whileProtected(fn) {
    await api('PUT', '/settings', { protected_contexts: [CONTEXT] });
    try {
      return await fn();
    } finally {
      await api('PUT', '/settings', { protected_contexts: [] });
    }
  }
  return { request, api, get: (route) => api('GET', route), whileProtected };
}

/** Die Prozesse dieses Benutzers mit ihren Argumenten und der Kennung des Testlaufs, aus dem sie stammen. */
function processes() {
  const list = [];
  for (const entry of fs.readdirSync('/proc')) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      const argv = fs.readFileSync(`/proc/${entry}/cmdline`, 'utf8').split('\0').slice(0, -1);
      const environ = fs.readFileSync(`/proc/${entry}/environ`, 'utf8').split('\0');
      const run = environ.find((v) => v.startsWith(`${RUN_VAR}=`))?.slice(RUN_VAR.length + 1);
      list.push({ pid: Number(entry), argv, run });
    } catch {
      // Inzwischen beendet, oder er gehört einem anderen Benutzer.
    }
  }
  return list;
}

/** Wie viele oc-Prozesse dieses Laufs gerade laufen, deren Argumente auf `pattern` passen. */
const ocProcesses = (pattern) =>
  processes().filter((p) => p.run === RUN && path.basename(p.argv[0] ?? '') === 'oc' && pattern.test(p.argv.join(' '))).length;

/** Ob der Prozess noch lebt; EPERM heißt, er gehört einem anderen Benutzer. */
function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
}

/**
 * Beendet, was Läufe hinterlassen haben, deren Test nicht mehr lebt: ocdeck, seine oc-Prozesse, eine
 * lokale App. Sie belegten sonst die Ports der Tests. Erst höflich, damit ein ocdeck eine Umleitung im
 * Cluster zurücknimmt.
 */
async function stopLeftovers() {
  const leftovers = () => processes().filter((p) => p.run !== undefined && !alive(Number(p.run)));
  const send = (signal) => {
    for (const p of leftovers()) {
      try {
        process.kill(p.pid, signal);
      } catch {
        // Schon beendet.
      }
    }
  };
  send('SIGTERM');
  if (!(await until(() => leftovers().length === 0, 20000, 200))) send('SIGKILL');
}

// --- Cluster, Netz, Dateien ---

/** `oc` gegen den Übungs-Cluster. Liefert die Ausgabe; scheitert es, steht die Meldung von oc im Fehler. */
const oc = (...args) => execFileSync(OC, args, { env: ENV, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

/** Die kaputten Dienste in orders-dev laufen nur während der Prüfungen (siehe dev/orders.yaml). */
const brokenDemo = (replicas) =>
  oc('scale', '-n', 'orders-dev', `--replicas=${replicas}`, ...['invoice-service', 'pdf-renderer', 'search-indexer', 'audit-log', 'report-export'].map((d) => `deploy/${d}`));

/** Was ein HTTP-Dienst auf diesem Rechner unter `route` antwortet, ohne Leerraum am Rand; null, wenn nichts kommt. */
function httpGet(port, route = '/') {
  return new Promise((resolve) => {
    // Großzügig: Die lokale App fragt für manche Pfade erst selbst im Cluster nach.
    const req = http.get({ host: '127.0.0.1', port, path: route, timeout: 8000 }, (res) => {
      let body = '';
      res.on('data', (d) => (body += d));
      res.on('end', () => resolve(body.trim()));
    });
    req.on('error', () => resolve(null));
    req.on('timeout', () => req.destroy());
  });
}

const portOpen = (port, host = '127.0.0.1') =>
  new Promise((resolve) => {
    const s = net.connect({ host, port, timeout: 1500 });
    s.on('connect', () => (s.destroy(), resolve(true)));
    s.on('timeout', () => (s.destroy(), resolve(false)));
    s.on('error', () => resolve(false));
  });

/** So liest IntelliJ eine Env-Datei: Wert in doppelten Anführungszeichen, das letzte schließt ihn ab. */
function parseEnv(text) {
  const out = {};
  for (const line of text.split('\n')) {
    if (line.trimStart().startsWith('#') || !line.includes('=')) continue;
    const i = line.indexOf('=');
    let value = line.slice(i + 1).trim();
    if (value.startsWith('"') && value.endsWith('"') && value.length >= 2) value = value.slice(1, -1);
    out[line.slice(0, i).trim()] = value;
  }
  return out;
}

const workDirs = [];
/** Ein frischer Ordner für die Dateien des Tests; am Ende des Laufs wird er gelöscht. */
function workDir(name) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `ocdeck-${name}-`));
  workDirs.push(dir);
  return dir;
}

module.exports = {
  ROOT,
  OC,
  KUBECONFIG,
  BIN,
  CONTEXT,
  TOKEN,
  PORTS,
  ENV,
  sleep,
  until,
  check,
  run,
  launch,
  startOcdeck,
  client,
  ocProcesses,
  oc,
  brokenDemo,
  httpGet,
  portOpen,
  parseEnv,
  workDir,
};
