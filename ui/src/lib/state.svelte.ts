// Gemeinsamer Zustand der Oberfläche und die Aktionen darauf.

import { api, ApiError, inApp, initToken, subscribe, type WorkloadRef } from './api';
import type { Draft } from './draft';
import { attempt, Busy, copyText, describe, errorText, notify, type Problem } from './feedback.svelte';
import { STATE_TONE, type Tone } from './format';
import { fileName, shareable, toFile, toLine } from './share';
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
} from './types';

export type ExplorerTab = 'pods' | 'services' | 'routes' | 'config' | 'logs' | 'compare';

/** Ein Pod, in dem ein Terminal oder die Dateiansicht offen ist. */
export type PodSession = { context: string; namespace: string; pod: string; containers: string[] };

/** Was über der Seite offen ist; es ist immer höchstens eines. */
export type Dialog =
  | { kind: 'palette' }
  | { kind: 'import' }
  | { kind: 'shell' | 'files'; session: PodSession }
  | { kind: 'loggers' | 'local'; target: WorkloadRef };

export type UiState = {
  tokenMissing: boolean;
  loaded: boolean;
  /** Version des laufenden ocdeck, für die Zeile unten in der Seitenleiste. */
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
  /** Im Cluster-Browser gewählter Namespace, immer einer aus `context`. */
  namespace: string | null;
  dialog: Dialog | null;
  settings: Settings;
  tab: ExplorerTab;
  /** Im Cluster-Browser geöffneter Pod. */
  pod: string | null;
  /** Auswahl im Logs-Reiter: alle Pods, ein Workload oder ein einzelner Pod. */
  logScope: string;
  /** Pod, von dem der vorherige Lauf gezeigt wird, statt mitzulesen. */
  logPrevious: string | null;
  /** Offene Forwards zu Debug-Agenten. */
  debug: DebugSession[];
  /** Vorbereitete lokale Starts in diesem ocdeck. */
  local: LocalRun[];
  /** Gemerkte lokale Starts nach Kennung. */
  localSetups: Record<string, LocalSetup>;
};

const CONTEXT_KEY = 'ocdeck-context';
/** So viele Befehle behält auch der Kern (`LOG_CAPACITY` in src/oc.rs). */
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

/** Schließt diesen Dialog, falls er noch offen ist; eine späte Antwort soll keinen anderen schließen. */
export function closeDialog(d: Dialog) {
  if (ui.dialog === d) ui.dialog = null;
}

/** Darf ocdeck in diesem Cluster nichts verändern? */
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

/** Für Links nach draußen: Im Browser öffnen sie sich selbst, aus der Fenster-Hülle heraus öffnet sie ocdeck. */
export function openExternal(e: MouseEvent, url: string) {
  if (!inApp) return;
  e.preventDefault();
  void attempt(() => api.openUrl(url));
}

const fwKey = (profileId: string, forwardId: string) => `${profileId}:${forwardId}`;

/** Statt eines Profils nennen die Forwards von Debug-Sitzungen und lokalen Starts diese Besitzer (`Owner` in src/forward/mod.rs). */
const DEBUG_OWNER = 'debug';
const LOCAL_OWNER = 'local';

/** So nennt `oc` die Arten von Workloads. */
const RESOURCE: Record<WorkloadRef['kind'], string> = { deploy: 'deployment', sts: 'statefulset', dc: 'deploymentconfig' };

/** Gehört ein Eintrag des Kerns, etwa ein Debug-Forward, zu diesem Workload? */
const sameWorkload = (w: WorkloadRef) => (x: { context: string; namespace: string; target: string }) =>
  x.context === w.context && x.namespace === w.namespace && x.target === `${RESOURCE[w.kind]}/${w.name}`;

/** Der offene Debug-Forward eines Workloads. */
export const debugSession = (w: WorkloadRef): DebugSession | null => ui.debug.find(sameWorkload(w)) ?? null;

/** Zustand des Forwards einer Debug-Sitzung. */
export const debugForward = (s: DebugSession) => forwardState(DEBUG_OWNER, s.forward_id);

/** Zustand des Forwards zu einem Dienst, den ein lokaler Start braucht. */
export const localForward = (link: LocalRun['links'][number]) => forwardState(LOCAL_OWNER, link.forward_id);

export async function loadDebugSessions() {
  ui.debug = (await api.debugSessions()).sessions;
}

/** Der vorbereitete lokale Start eines Workloads in diesem ocdeck. */
export const localRun = (w: WorkloadRef): LocalRun | null => ui.local.find(sameWorkload(w)) ?? null;

/** Kennung des gemerkten lokalen Starts eines Workloads. */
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

/** Gesamtzustand eines Profils für die Ampel in der Seitenleiste: der auffälligste seiner Forwards. */
export function profileTone(profile: Profile): Tone {
  const tones = profile.forwards.map((f) => STATE_TONE[forwardState(profile.id, f.id)?.state ?? 'stopped']);
  return (['err', 'warn', 'ok'] as const).find((t) => tones.includes(t)) ?? 'off';
}

/** Wie viele Forwards des Profils gerade stehen. */
export function activeCount(profile: Profile): number {
  return profile.forwards.filter((f) => forwardState(profile.id, f.id)?.state === 'active').length;
}

const isOn = (state: FwState) => state !== 'stopped' && state !== 'failed';

/** Ist dieser eine Forward eingeschaltet (auch wenn er gerade noch verbindet)? */
export function forwardOn(profileId: string, forwardId: string): boolean {
  return isOn(forwardState(profileId, forwardId)?.state ?? 'stopped');
}

/** Läuft für das Profil noch mindestens ein Forward (oder versucht es)? */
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
    let saved: string | null = null;
    try {
      saved = localStorage.getItem(CONTEXT_KEY);
    } catch {
      saved = null;
    }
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

/** Lädt alles, was der Kern sonst über Ereignisse meldet. */
function loadSynced() {
  return Promise.all([loadProfiles(), loadForwards(), loadCommands(), loadSettings(), loadDebugSessions(), loadLocalRuns()]);
}

async function resync() {
  try {
    await loadSynced();
  } catch {
    // Was nicht ankam, bleibt auf dem alten Stand: Ist der Ereignisstrom weg, sagt das der Hinweis oben,
    // und nach dem Neuverbinden wird wieder abgeglichen; sonst holt der nächste Abgleich nach, was fehlt.
  }
}

function recordCommand(c: CommandRecord) {
  const i = ui.commands.findIndex((x) => x.id === c.id);
  if (i >= 0) ui.commands[i] = c;
  else ui.commands.unshift(c);
  // Der Kern fasst fertige Einträge desselben Befehls zusammen; hier genauso.
  if (c.duration_ms !== null) {
    ui.commands = ui.commands.filter((x) => x.id === c.id || x.command !== c.command || x.duration_ms === null);
  }
  // Ein wiederholter Befehl behält seinen Eintrag und rückt nach vorn; deshalb nach Startzeit ordnen.
  ui.commands.sort((a, b) => b.started_ms - a.started_ms || b.id - a.id);
  if (ui.commands.length > MAX_COMMANDS) ui.commands.pop();
}

function onEvent(e: ServerEvent) {
  // Scheitert ein Nachladen, bleibt der alte Stand bis zum nächsten Abgleich (siehe `resync`).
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

let everConnected = false;

function onConnection(connected: boolean) {
  const wasDown = !ui.connected;
  ui.connected = connected;
  // Auch beim ersten Verbinden abgleichen: Was zwischen Laden und Verbinden geschah, kam nicht als Ereignis an.
  if (connected && (wasDown || !everConnected)) void resync();
  everConnected ||= connected;
}

export function selectContext(name: string) {
  ui.context = name;
  // Namespace und Pod gehören zum vorigen Cluster.
  ui.namespace = null;
  ui.pod = null;
  try {
    localStorage.setItem(CONTEXT_KEY, name);
  } catch {
    // Dann gilt die Wahl nur bis zum Neuladen.
  }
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

/** Meldet über `oc login --web` neu an; oc öffnet dafür selbst den Browser. */
export async function login() {
  if (await signingIn.run(() => api.login(ui.context))) await checkLogin();
}

export function selectProfile(id: string) {
  ui.selected = id;
  ui.view = 'workspace';
  ui.draft = null;
}

/** Startet ein Profil und meldet, was mit der Properties-Datei geschah. */
async function startProfile(id: string) {
  const started = await api.startProfile(id);
  if (started.warning) notify(started.warning, 'err');
  else if (started.written) notify('Properties geschrieben');
}

export const toggleProfile = (profile: Profile) =>
  profileRunning(profile) ? api.stopProfile(profile.id) : startProfile(profile.id);

/** Der Properties-Block zum Kopieren; Platzhalter für Secrets füllt der Cluster. */
export async function copyProperties(profile: Profile) {
  if (!profile.needs_cluster) return copyText(profile.properties);
  await attempt(async () => copyText((await api.properties(profile.id)).text));
}

export async function writeProperties(profile: Profile) {
  if (await attempt(() => api.writeProperties(profile.id))) notify('Properties geschrieben');
}

/** Öffnet den Logs-Reiter für einen Pod, einen Workload oder alle Pods. */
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

/** Öffnet den Cluster-Browser auf einem Namespace des aktuellen Clusters. */
export function openNamespace(name: string) {
  ui.pod = null;
  ui.namespace = name;
  ui.draft = null;
  ui.view = 'explorer';
}

/** Gibt es für diesen Service-Port schon einen Forward? */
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

/** Kopiert ein Profil als eine Zeile, die sich in einen Chat einfügen lässt. */
export function shareProfile(profile: Profile) {
  return copyText(toLine(shareable(profile, ui.contexts)), 'Profil zum Teilen kopiert');
}

/** Speichert ein Profil als Datei, etwa zum Anhängen an eine Mail. */
export function saveProfileFile(profile: Profile) {
  const shared = shareable(profile, ui.contexts);
  const url = URL.createObjectURL(new Blob([toFile(shared)], { type: 'application/json' }));
  const link = Object.assign(document.createElement('a'), { href: url, download: fileName(shared) });
  link.click();
  // Der Download beginnt erst nach dem Klick; bis dahin braucht der Browser die Adresse noch.
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
