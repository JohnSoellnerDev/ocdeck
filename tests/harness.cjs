// The shared frame of the integration tests. Checks and the tally, waiting, `oc` against the
// practice cluster, starting and talking to ocdeck, finding the processes of this run and cleaning
// up at the end. Runs on Linux only, because it reads the processes under /proc.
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
// Only digits and letters. The UI reads no more than that from the start link (ui/src/lib/api.ts).
const TOKEN = crypto.randomBytes(16).toString('hex');
/**
 * The ocdeck port of each test. Every test has its own ports, also for its forwards (at the top of
 * the test). That way no test reaches the ocdeck or the forwards of another test that is running.
 */
const PORTS = { e2e: 4791, api: 4792, apiBackground: 4793, local: 4794, kafka: 4795 };

// Whatever a test starts with `ENV` inherits this variable, including the oc processes of an ocdeck
// and an ocdeck in the background. That is how the test tells its own processes apart. Another ocdeck
// on this machine (a sandbox, for example) has forwards of its own that the test must neither count
// nor stop.
const RUN_VAR = 'OCDECK_TEST_RUN';
const RUN = String(process.pid);
/** The environment for everything a test starts: the practice cluster and the ID of this run. */
const ENV = { ...process.env, KUBECONFIG, [RUN_VAR]: RUN };

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Asks `fn` until it returns something truthy and returns that. Returns null after `timeoutMs`. */
async function until(fn, timeoutMs, stepMs = 300) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(stepMs);
  }
}

// --- Checks ---

const results = [];
/** How much of the reason for a failed check goes into the log. */
const DETAIL_LIMIT = 800;
/** How much of the output of each started program is printed at the end when something failed. */
const LOG_TAIL = 3000;

/** Records a check. `detail` helps with debugging and only shows when the check fails. */
function check(name, ok, detail = '') {
  results.push({ name, ok: !!ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${!ok && detail !== '' ? `  (${String(detail).slice(0, DETAIL_LIMIT)})` : ''}`);
}

/**
 * Runs a test. First it stops whatever aborted runs left behind. An abort counts as a failed check.
 * Afterwards the test's `cleanup` runs while ocdeck is still up (it brings back redirects through the
 * API, for example). Then all started programs are stopped and the work folders deleted. Last come the
 * tally and the exit code.
 */
async function run(main, cleanup = async () => {}) {
  await stopLeftovers();
  try {
    await main();
  } catch (e) {
    check('run without abort', false, String(e?.stack ?? e).split('\n').slice(0, 3).join(' | '));
  } finally {
    try {
      await cleanup();
    } catch (e) {
      console.log(`Cleanup failed: ${e.message}`);
    }
    for (const program of programs.toReversed()) await program.stop();
    for (const dir of workDirs) fs.rmSync(dir, { recursive: true, force: true });
  }
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} of ${results.length} checks passed.`);
  if (failed.length) for (const program of programs) console.log(`--- ${program.name} ---\n${program.log.slice(-LOG_TAIL)}`);
  process.exit(failed.length ? 1 : 0);
}

// --- Programs and processes ---

const programs = [];

/** A started program. Its output collects in `log`. */
class Program {
  constructor(name, command, args, env) {
    this.name = name;
    this.log = '';
    this.child = spawn(command, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
    this.child.stdout.on('data', (d) => (this.log += d));
    this.child.stderr.on('data', (d) => (this.log += d));
    // If it would not start (without java, for example), that goes into the log instead of aborting the test.
    this.child.on('error', (e) => (this.log += `${e}\n`));
  }

  get running() {
    return this.child.exitCode === null && this.child.signalCode === null;
  }

  /** Stops it with `signal`, and kills it after 20 s. ocdeck can take that long when it brings back a redirect in the cluster. */
  async stop(signal = 'SIGTERM') {
    if (!this.running) return;
    this.child.kill(signal);
    if (!(await until(() => !this.running, 20000, 100))) this.child.kill('SIGKILL');
  }
}

/** Starts a program with `env`. It is stopped at the end of the run. */
function launch(name, command, args, env) {
  const program = new Program(name, command, args, env);
  programs.push(program);
  return program;
}

/** Starts ocdeck with its own config folder and waits until it answers. */
async function startOcdeck({ port, configDir, env = {}, ocPath = OC }) {
  // Notifications go to /bin/true instead of the desktop of whoever runs the tests.
  const server = launch(`ocdeck on port ${port}`, BIN, ['--no-open', '--port', String(port), '--oc', ocPath, '--config-dir', configDir], {
    ...ENV,
    OCDECK_TOKEN: TOKEN,
    OCDECK_NOTIFY_CMD: '/bin/true',
    ...env,
  });
  const { get } = client(port);
  if (!(await until(() => get('/session').then((r) => r.status === 200, () => false), 10000, 100))) {
    throw new Error(`ocdeck on port ${port} does not answer: ${server.log.slice(-500)}`);
  }
  return server;
}

/** The API of the ocdeck on `port`, with the token of this run. */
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
  /** Runs `fn` with read-only mode on for the practice cluster. Afterwards it is off again, even if `fn` fails. */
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

/** The processes of this user with their arguments and the ID of the test run they come from. */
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
      // Ended in the meantime, or it belongs to another user.
    }
  }
  return list;
}

/** How many oc processes of this run are running now whose arguments match `pattern`. */
const ocProcesses = (pattern) =>
  processes().filter((p) => p.run === RUN && path.basename(p.argv[0] ?? '') === 'oc' && pattern.test(p.argv.join(' '))).length;

/** Whether the process is still alive. EPERM means it belongs to another user. */
function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
}

/**
 * Stops what runs left behind whose test is no longer alive: ocdeck, its oc processes, a local app.
 * They would hold the ports of the tests otherwise. Politely first, so that an ocdeck brings back a
 * redirect in the cluster.
 */
async function stopLeftovers() {
  const leftovers = () => processes().filter((p) => p.run !== undefined && !alive(Number(p.run)));
  const send = (signal) => {
    for (const p of leftovers()) {
      try {
        process.kill(p.pid, signal);
      } catch {
        // Already ended.
      }
    }
  };
  send('SIGTERM');
  if (!(await until(() => leftovers().length === 0, 20000, 200))) send('SIGKILL');
}

// --- Cluster, network, files ---

/** `oc` against the practice cluster. Returns the output. If it fails, the error holds the message from oc. */
const oc = (...args) => execFileSync(OC, args, { env: ENV, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

/** The broken services in orders-dev run only during the checks (see dev/orders.yaml). */
const brokenDemo = (replicas) =>
  oc('scale', '-n', 'orders-dev', `--replicas=${replicas}`, ...['invoice-service', 'pdf-renderer', 'search-indexer', 'audit-log', 'report-export'].map((d) => `deploy/${d}`));

/** What an HTTP service on this machine answers at `route`, trimmed. Null if nothing comes. */
function httpGet(port, route = '/') {
  return new Promise((resolve) => {
    // Generous, because the local app asks the cluster itself first for some paths.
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

/** How IntelliJ reads an env file. The value is in double quotes, and the last quote ends it. */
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
/** A fresh folder for the files of the test. It is deleted at the end of the run. */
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
