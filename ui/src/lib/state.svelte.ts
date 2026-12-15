// Shared state of the UI and the actions on it.

import { api, ApiError, inApp, initToken, subscribe } from './api';
import type { Draft } from './draft';
import { attempt, Busy, copyText, describe, errorText, notify, type Problem } from './feedback.svelte';
import { STATE_TONE, type Tone } from './format';
import { fileName, shareable, toFile, toLine } from './share';
import { readText, writeText } from './stored';
import type {
  CommandRecord,
  ContextInfo,
  DebugSession,
  Forward,
  ForwardStatus,
  FwState,
  LocalRun,
  LocalSetup,
  Profile,
  ServerEvent,
  Settings,
  WorkloadInfo,
  WorkloadRef,
} from './types';

export type ExplorerTab = 'pods' | 'services' | 'routes' | 'config' | 'logs' | 'compare';

/** A pod in which a terminal or the file view is open. */
export type PodSession = { context: string; namespace: string; pod: string; containers: string[] };

/** What is open on top of the page. There is never more than one. */
export type Dialog =
  | { kind: 'palette' }
  | { kind: 'import' }
  | { kind: 'shell' | 'files'; session: PodSession }
  | { kind: 'loggers' | 'local'; context: string; namespace: string; workload: WorkloadInfo };

export type UiState = {
  tokenMissing: boolean;
  loaded: boolean;
  /** Version of the running ocdeck, for the line at the bottom of the sidebar. */
  version: string;
  fatal: string | null;
  connected: boolean;
  contexts: ContextInfo[];
  context: string;
  user: string | null;
  loginProblem: Problem | null;
  loginChecking: boolean;
  profiles: Profile[];
  selected: string | null;
  forwards: Record<string, ForwardStatus>;
  commands: CommandRecord[];
  view: 'workspace' | 'explorer';
  draft: Draft | null;
  /** Namespace selected in the cluster browser, always one from `context`. */
  namespace: string | null;
  dialog: Dialog | null;
  settings: Settings;
  tab: ExplorerTab;
  /** Pod opened in the cluster browser. */
  pod: string | null;
  /** Selection in the Logs tab. All pods, one workload or a single pod. */
  logScope: string;
  /** Pod whose previous run is shown instead of following live. */
  logPrevious: string | null;
  /** Open forwards to debug agents. */
  debug: DebugSession[];
  /** Prepared local runs in this ocdeck. */
  local: LocalRun[];
  /** Remembered local runs by ID. */
  localSetups: Record<string, LocalSetup>;
};

const CONTEXT_KEY = 'ocdeck-context';
/** The core keeps this many commands too (`LOG_CAPACITY` in src/oc.rs). */
const MAX_COMMANDS = 200;

export const ui = $state<UiState>({
  tokenMissing: false,
  loaded: false,
  version: '',
  fatal: null,
  connected: true,
  contexts: [],
  context: '',
  user: null,
  loginProblem: null,
  loginChecking: false,
  profiles: [],
  selected: null,
  forwards: {},
  commands: [],
  view: 'workspace',
  draft: null,
  namespace: null,
  dialog: null,
  settings: { protected_contexts: [], favorites: [], notifications: true, restore: true },
  tab: 'pods',
  pod: null,
  logScope: 'all',
  logPrevious: null,
  debug: [],
  local: [],
  localSetups: {},
});

/** Closes this dialog if it is still open. A late response must not close another one. */
export function closeDialog(d: Dialog) {
  if (ui.dialog === d) ui.dialog = null;
}

/** Is ocdeck not allowed to change anything in this cluster? */
export const isProtected = (context: string) => ui.settings.protected_contexts.includes(context);

export async function saveSettings(patch: Partial<Settings>) {
  ui.settings = await api.saveSettings(patch);
}

export const isFavorite = (context: string, namespace: string) =>
  ui.settings.favorites.some((f) => f.context === context && f.namespace === namespace);

export function toggleFavorite(context: string, namespace: string) {
  const rest = ui.settings.favorites.filter((f) => !(f.context === context && f.namespace === namespace));
  const favorites = rest.length === ui.settings.favorites.length ? [...rest, { context, namespace }] : rest;
  return saveSettings({ favorites });
}

/** For links to the outside. In the browser they open by themselves. From the desktop window, ocdeck opens them. */
export function openExternal(e: MouseEvent, url: string) {
  if (!inApp) return;
  e.preventDefault();
  void attempt(() => api.openUrl(url));
}

const fwKey = (profileId: string, forwardId: string) => `${profileId}:${forwardId}`;

/** Instead of a profile, the forwards of debug sessions and local runs name these owners (`Owner` in src/forward/mod.rs). */
const DEBUG_OWNER = 'debug';
const LOCAL_OWNER = 'local';

/** Does an entry from the core, like a debug forward, belong to this workload? */
const sameWorkload = (w: WorkloadRef) => (x: WorkloadRef) =>
  x.context === w.context && x.namespace === w.namespace && x.target === w.target;

/** The open debug forward of a workload. */
export const debugSession = (w: WorkloadRef): DebugSession | null => ui.debug.find(sameWorkload(w)) ?? null;

/** State of a debug session's forward. */
export const debugForward = (s: DebugSession) => forwardState(DEBUG_OWNER, s.forward_id);

/** State of the forward to a service that a local run needs. */
export const localForward = (link: LocalRun['links'][number]) => forwardState(LOCAL_OWNER, link.forward_id);

export async function loadDebugSessions() {
  ui.debug = (await api.debugSessions()).sessions;
}

/** The prepared local run of a workload in this ocdeck. */
export const localRun = (w: WorkloadRef): LocalRun | null => ui.local.find(sameWorkload(w)) ?? null;

/** ID of the remembered local run of a workload. */
export function localSetupId(w: WorkloadRef): string | null {
  const matches = sameWorkload(w);
  return Object.entries(ui.localSetups).find(([, s]) => matches(s))?.[0] ?? null;
}

export async function loadLocalRuns() {
  const r = await api.localRuns();
  ui.local = r.runs;
  ui.localSetups = r.setups;
}

export function forwardState(profileId: string, forwardId: string): ForwardStatus | null {
  return ui.forwards[fwKey(profileId, forwardId)] ?? null;
}

/** Overall state of a profile for the status dot in the sidebar. The most noticeable of its forwards. */
export function profileTone(profile: Profile): Tone {
  const tones = profile.forwards.map((f) => STATE_TONE[forwardState(profile.id, f.id)?.state ?? 'stopped']);
  return (['err', 'warn', 'ok'] as const).find((t) => tones.includes(t)) ?? 'off';
}

/** How many of the profile's forwards are up right now. */
export function activeCount(profile: Profile): number {
  return profile.forwards.filter((f) => forwardState(profile.id, f.id)?.state === 'active').length;
}

const isOn = (state: FwState) => state !== 'stopped' && state !== 'failed';

/** Is this one forward switched on (even if it is still connecting)? */
export function forwardOn(profileId: string, forwardId: string): boolean {
  return isOn(forwardState(profileId, forwardId)?.state ?? 'stopped');
}

/** Is at least one forward of the profile still running (or trying to)? */
export function profileRunning(profile: Profile): boolean {
  return profile.forwards.some((f) => forwardOn(profile.id, f.id));
}

export async function start() {
  if (!initToken()) {
    ui.tokenMissing = true;
    return;
  }
  try {
    const [contexts, session] = await Promise.all([api.contexts(), api.session(), loadSynced()]);
    ui.version = session.version;
    ui.contexts = contexts.contexts;
    const saved = readText(CONTEXT_KEY);
    const preferred =
      ui.contexts.find((c) => c.name === saved) ?? ui.contexts.find((c) => c.current) ?? ui.contexts[0];
    ui.context = preferred?.name ?? '';
    ui.loaded = true;
  } catch (e) {
    if (e instanceof ApiError && e.kind === 'token') ui.tokenMissing = true;
    else ui.fatal = errorText(e);
    return;
  }
  void checkLogin();
  void subscribe(onEvent, onConnection);
}

async function loadProfiles() {
  ui.profiles = (await api.profiles()).profiles;
  if (!ui.profiles.some((p) => p.id === ui.selected)) ui.selected = ui.profiles[0]?.id ?? null;
}

async function loadForwards() {
  const next: Record<string, ForwardStatus> = {};
  for (const f of (await api.forwards()).forwards) next[fwKey(f.profile_id, f.forward_id)] = f;
  ui.forwards = next;
}

async function loadCommands() {
  ui.commands = (await api.commands()).commands;
}

async function loadSettings() {
  ui.settings = await api.settings();
}

/** Loads everything the core otherwise reports through events. */
function loadSynced() {
  return Promise.all([loadProfiles(), loadForwards(), loadCommands(), loadSettings(), loadDebugSessions(), loadLocalRuns()]);
}

async function resync() {
  try {
    await loadSynced();
  } catch {
    // What didn't arrive stays at its old state. If the event stream is gone, the notice at the top says so,
    // and after reconnecting everything is synced again. Otherwise the next sync catches up on what is missing.
  }
}

function recordCommand(c: CommandRecord) {
  const i = ui.commands.findIndex((x) => x.id === c.id);
  if (i >= 0) ui.commands[i] = c;
  else ui.commands.unshift(c);
  // The core merges finished entries of the same command. Same here.
  if (c.duration_ms !== null) {
    ui.commands = ui.commands.filter((x) => x.id === c.id || x.command !== c.command || x.duration_ms === null);
  }
  // A repeated command keeps its entry and moves to the front. That's why it sorts by start time.
  ui.commands.sort((a, b) => b.started_ms - a.started_ms || b.id - a.id);
  if (ui.commands.length > MAX_COMMANDS) ui.commands.pop();
}

function onEvent(e: ServerEvent) {
  // If a reload fails, the old state stays until the next sync (see `resync`).
  switch (e.type) {
    case 'forward':
      ui.forwards[fwKey(e.data.profile_id, e.data.forward_id)] = e.data;
      break;
    case 'command':
      recordCommand(e.data);
      break;
    case 'notice':
      notify(e.data.text, 'err');
      break;
    case 'settings':
      void loadSettings().catch(() => {});
      break;
    case 'debug':
      void loadDebugSessions().catch(() => {});
      break;
    case 'local':
      void loadLocalRuns().catch(() => {});
      break;
    case 'profiles':
    case 'resync':
      void resync();
      break;
    default:
      e satisfies never;
  }
}

function onConnection(connected: boolean) {
  ui.connected = connected;
  // What happened without a connection, including between load and first connect, didn't arrive as an event.
  if (connected) void resync();
}

export function selectContext(name: string) {
  ui.context = name;
  // Namespace and pod belong to the previous cluster.
  ui.namespace = null;
  ui.pod = null;
  writeText(CONTEXT_KEY, name);
  void checkLogin();
}

export async function checkLogin() {
  const context = ui.context;
  if (!context) return;
  ui.loginChecking = true;
  try {
    const { user } = await api.whoami(context);
    if (ui.context !== context) return;
    ui.user = user;
    ui.loginProblem = null;
  } catch (e) {
    if (ui.context !== context) return;
    ui.user = null;
    ui.loginProblem = describe(e);
  } finally {
    if (ui.context === context) ui.loginChecking = false;
  }
}

export const signingIn = new Busy();

/** Logs in again through `oc login --web`. oc opens the browser itself for that. */
export async function signIn() {
  if (await signingIn.run(() => api.login(ui.context))) await checkLogin();
}

export function selectProfile(id: string) {
  ui.selected = id;
  ui.view = 'workspace';
  ui.draft = null;
}

/** Starts a profile and reports what happened to the properties file. */
async function startProfile(id: string) {
  const started = await api.startProfile(id);
  if (started.warning) notify(started.warning, 'err');
  else if (started.written) notify('Properties written');
}

export const toggleProfile = (profile: Profile) =>
  profileRunning(profile) ? api.stopProfile(profile.id) : startProfile(profile.id);

/** The properties block to copy. The cluster fills in placeholders for Secrets and ConfigMaps. */
export async function copyProperties(profile: Profile) {
  if (!profile.needs_cluster) return copyText(profile.properties);
  await attempt(async () => copyText((await api.properties(profile.id)).text));
}

export async function writeProperties(profile: Profile) {
  if (await attempt(() => api.writeProperties(profile.id))) notify('Properties written');
}

/** Opens the Logs tab for a pod, a workload or all pods. */
export function showLogs(scope: string, previous: string | null = null) {
  ui.logScope = scope;
  ui.logPrevious = previous;
  ui.tab = 'logs';
  ui.pod = null;
}

export const toggleForward = (profile: Profile, forward: Forward) =>
  forwardOn(profile.id, forward.id)
    ? api.stopForward(profile.id, forward.id)
    : api.startForward(profile.id, forward.id);

/** Opens the cluster browser on a namespace of the current cluster. */
export function openNamespace(name: string) {
  ui.pod = null;
  ui.namespace = name;
  ui.draft = null;
  ui.view = 'explorer';
}

/** Is there already a forward for this Service port? */
export function findForward(context: string, namespace: string, service: string, port: number) {
  for (const profile of ui.profiles) {
    if (profile.context !== context || profile.namespace !== namespace) continue;
    const forward = profile.forwards.find((f) => !f.host && f.target === `svc/${service}` && f.remote_port === port);
    if (forward) return { profile, forward };
  }
  return null;
}

export async function deleteProfile(id: string) {
  await api.deleteProfile(id);
  ui.profiles = ui.profiles.filter((p) => p.id !== id);
  if (ui.selected === id) ui.selected = ui.profiles[0]?.id ?? null;
}

/** Copies a profile as one line that can be pasted into a chat. */
export function shareProfile(profile: Profile) {
  return copyText(toLine(shareable(profile, ui.contexts)), 'Profile copied for sharing');
}

/** Saves a profile as a file, for example to attach to an email. */
export function saveProfileFile(profile: Profile) {
  const shared = shareable(profile, ui.contexts);
  const url = URL.createObjectURL(new Blob([toFile(shared)], { type: 'application/json' }));
  const link = Object.assign(document.createElement('a'), { href: url, download: fileName(shared) });
  link.click();
  // The download only starts after the click. Until then the browser still needs the address.
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
