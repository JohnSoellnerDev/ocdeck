// Gemeinsamer Zustand der Oberfläche und die Aktionen darauf.

import { api, ApiError, inApp, initToken, subscribe, type WorkloadRef } from './api';
import { fileName, matchContext, shareable, toFile, toLine, type SharedProfile } from './share';
import type {
  CommandRecord,
  ContextInfo,
  DebugSession,
  Forward,
  ForwardInput,
  ForwardStatus,
  FwState,
  LocalRun,
  LocalSetup,
  Profile,
  ProfileInput,
  ServerEvent,
  Settings,
} from './types';

export type DraftForward = {
  id: string | null;
  target: string;
  remote_port: number | null;
  local_port: number | null;
  property: string;
  /** Adresse außerhalb des Clusters; nur bei Zeilen mit `external`. */
  host: string;
  external: boolean;
};

/** Ein Profil in Bearbeitung. `id === null` heißt: neu. */
export type Draft = {
  id: string | null;
  name: string;
  context: string;
  namespace: string;
  forwards: DraftForward[];
  properties_file: string;
  /** Gesetzt bei einem importierten Profil: woher es kommt und ob ein eigener Kontext dazu passt. */
  origin?: { server: string; cluster: string; matched: boolean };
};

export type ExplorerTab = 'pods' | 'services' | 'routes' | 'config' | 'logs' | 'compare';

export type Problem = { kind: string; title: string; detail: string | null };

const CONTEXT_KEY = 'ocdeck-context';
/** So viele Befehle behält auch der Kern (`LOG_CAPACITY` in src/oc.rs). */
const MAX_COMMANDS = 200;

export const ui = $state({
  tokenMissing: false,
  loaded: false,
  /** Version des laufenden ocdeck, für die Zeile unten in der Seitenleiste. */
  version: '',
  fatal: null as string | null,
  connected: true,
  contexts: [] as ContextInfo[],
  context: '',
  user: null as string | null,
  loginProblem: null as Problem | null,
  loginChecking: false,
  profiles: [] as Profile[],
  selected: null as string | null,
  forwards: {} as Record<string, ForwardStatus>,
  commands: [] as CommandRecord[],
  view: 'workspace' as 'workspace' | 'explorer',
  draft: null as Draft | null,
  /** Im Cluster-Browser gewählter Namespace und der Kontext, zu dem er gehört. */
  namespace: null as string | null,
  namespaceFor: '',
  palette: false,
  /** Der Dialog zum Importieren eines geteilten Profils ist offen. */
  importing: false,
  toast: null as { text: string; tone: 'ok' | 'err' } | null,
  settings: { protected_contexts: [], favorites: [], notifications: true, restore: true } as Settings,
  loggingIn: false,
  tab: 'pods' as ExplorerTab,
  /** Im Cluster-Browser geöffneter Pod. */
  pod: null as string | null,
  /** Auswahl im Logs-Reiter: alle Pods, ein Workload oder ein einzelner Pod. */
  logScope: 'all',
  /** Pod, von dem der vorherige Lauf gezeigt wird, statt mitzulesen. */
  logPrevious: null as string | null,
  /** Offenes Terminal. */
  shell: null as { context: string; namespace: string; pod: string; containers: string[] } | null,
  /** Offene Dateiansicht eines Pods. */
  files: null as { context: string; namespace: string; pod: string; containers: string[] } | null,
  /** Offene Forwards zu Debug-Agenten. */
  debug: [] as DebugSession[],
  /** Dienst, dessen Log-Level gerade bearbeitet werden. */
  loggers: null as WorkloadRef | null,
  /** Vorbereitete lokale Starts in diesem ocdeck. */
  local: [] as LocalRun[],
  /** Gemerkte lokale Starts nach Kennung. */
  localSetups: {} as Record<string, LocalSetup>,
  /** Dienst, dessen lokaler Start gerade eingerichtet wird. */
  localDialog: null as WorkloadRef | null,
});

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

/** So nennt `oc` die Arten von Workloads. */
const RESOURCE: Record<WorkloadRef['kind'], string> = { deploy: 'deployment', sts: 'statefulset', dc: 'deploymentconfig' };
/** Und so heißen sie in der Oberfläche. */
export const KIND_LABEL: Record<WorkloadRef['kind'], string> = { deploy: 'Deployment', sts: 'StatefulSet', dc: 'DeploymentConfig' };

/** Der offene Debug-Forward eines Workloads. */
export function debugSession(w: WorkloadRef): DebugSession | null {
  const target = `${RESOURCE[w.kind]}/${w.name}`;
  return ui.debug.find((s) => s.context === w.context && s.namespace === w.namespace && s.target === target) ?? null;
}

/** Zustand des Forwards einer Debug-Sitzung; die Forwards laufen unter dem Profil `debug`. */
export const debugForward = (s: DebugSession) => forwardState('debug', s.forward_id);

export async function loadDebugSessions() {
  ui.debug = (await api.debugSessions()).sessions;
}

/** Der vorbereitete lokale Start eines Workloads in diesem ocdeck. */
export function localRun(w: WorkloadRef): LocalRun | null {
  const target = `${RESOURCE[w.kind]}/${w.name}`;
  return ui.local.find((r) => r.context === w.context && r.namespace === w.namespace && r.target === target) ?? null;
}

/** Kennung des gemerkten lokalen Starts eines Workloads. */
export function localSetupId(w: WorkloadRef): string | null {
  const target = `${RESOURCE[w.kind]}/${w.name}`;
  const hit = Object.entries(ui.localSetups).find(
    ([, s]) => s.context === w.context && s.namespace === w.namespace && s.target === target,
  );
  return hit?.[0] ?? null;
}

export async function loadLocalRuns() {
  const r = await api.localRuns();
  ui.local = r.runs;
  ui.localSetups = r.setups;
}

export const STATE_LABEL: Record<FwState, string> = {
  stopped: 'aus',
  starting: 'verbindet …',
  active: 'aktiv',
  reconnecting: 'verbindet neu …',
  port_busy: 'Port belegt',
  failed: 'fehlgeschlagen',
};

export const STATE_TONE: Record<FwState, 'ok' | 'warn' | 'err' | 'off'> = {
  stopped: 'off',
  starting: 'warn',
  active: 'ok',
  reconnecting: 'warn',
  port_busy: 'warn',
  failed: 'err',
};

export function forwardState(profileId: string, forwardId: string): ForwardStatus | null {
  return ui.forwards[fwKey(profileId, forwardId)] ?? null;
}

/** Gesamtzustand eines Profils für die Ampel in der Seitenleiste. */
export function profileTone(profile: Profile): 'ok' | 'warn' | 'err' | 'off' {
  const states = profile.forwards.map((f) => forwardState(profile.id, f.id)?.state ?? 'stopped');
  if (states.some((s) => s === 'failed')) return 'err';
  if (states.some((s) => s === 'starting' || s === 'reconnecting' || s === 'port_busy')) return 'warn';
  if (states.some((s) => s === 'active')) return 'ok';
  return 'off';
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

let toastTimer: ReturnType<typeof setTimeout> | undefined;

/** Kurze Rückmeldung am unteren Rand. */
export function notify(text: string, tone: 'ok' | 'err' = 'ok') {
  ui.toast = { text, tone };
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (ui.toast = null), tone === 'err' ? 6000 : 1600);
}

export async function copyText(text: string, done = 'Kopiert') {
  try {
    await navigator.clipboard.writeText(text);
    notify(done);
  } catch {
    notify('Der Browser hat das Kopieren abgelehnt', 'err');
  }
}

/** Führt eine Aktion aus und zeigt einen Fehler an, statt ihn zu verschlucken. */
export async function attempt(action: () => Promise<unknown>): Promise<boolean> {
  try {
    await action();
    return true;
  } catch (e) {
    notify(errorText(e), 'err');
    return false;
  }
}

/** Läuft für das Profil noch mindestens ein Forward (oder versucht es)? */
export function profileRunning(profile: Profile): boolean {
  return profile.forwards.some((f) => forwardOn(profile.id, f.id));
}

/** Übersetzt einen Fehler in eine Meldung, mit der man etwas anfangen kann. */
export function describe(e: unknown): Problem {
  const kind = e instanceof ApiError ? e.kind : 'other';
  const raw = e instanceof Error ? e.message : String(e);
  switch (kind) {
    case 'unauthorized':
      return {
        kind,
        title: 'Anmeldung fehlt oder ist abgelaufen',
        detail: 'Im Terminal „oc login --web“ ausführen und dann erneut prüfen.',
      };
    case 'unreachable':
      return { kind, title: 'Cluster nicht erreichbar', detail: 'Ist das VPN verbunden? ' + raw };
    case 'forbidden':
      return { kind, title: 'Keine Berechtigung', detail: raw };
    case 'not_installed':
      return { kind, title: '„oc“ wurde nicht gefunden', detail: raw };
    default:
      return { kind, title: raw, detail: null };
  }
}

/** Ein Fehler als ein Satz zum Anzeigen, mit dem Detail, etwa der Meldung von `oc`. */
export function errorText(e: unknown): string {
  const p = describe(e);
  return p.detail ? `${p.title}. ${p.detail}` : p.title;
}

export async function start() {
  if (!initToken()) {
    ui.tokenMissing = true;
    return;
  }
  try {
    const [contexts, profiles, forwards, commands, settings, session, debug, local] = await Promise.all([
      api.contexts(),
      api.profiles(),
      api.forwards(),
      api.commands(),
      api.settings(),
      api.session(),
      api.debugSessions(),
      api.localRuns(),
    ]);
    ui.debug = debug.sessions;
    ui.local = local.runs;
    ui.localSetups = local.setups;
    ui.version = session.version;
    ui.settings = settings;
    ui.contexts = contexts.contexts;
    ui.profiles = profiles.profiles;
    setForwards(forwards.forwards);
    ui.commands = commands.commands;
    ui.selected = ui.profiles[0]?.id ?? null;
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

function setForwards(list: ForwardStatus[]) {
  const next: Record<string, ForwardStatus> = {};
  for (const f of list) next[fwKey(f.profile_id, f.forward_id)] = f;
  ui.forwards = next;
}

async function resync() {
  try {
    const [profiles, forwards, commands, settings, debug, local] = await Promise.all([
      api.profiles(),
      api.forwards(),
      api.commands(),
      api.settings(),
      api.debugSessions(),
      api.localRuns(),
    ]);
    ui.profiles = profiles.profiles;
    ui.settings = settings;
    ui.debug = debug.sessions;
    ui.local = local.runs;
    ui.localSetups = local.setups;
    setForwards(forwards.forwards);
    ui.commands = commands.commands;
    if (!ui.profiles.some((p) => p.id === ui.selected)) ui.selected = ui.profiles[0]?.id ?? null;
  } catch {
    // Es bleibt der alte Stand: Ist der Ereignisstrom weg, sagt das der Hinweis oben, und nach dem
    // Neuverbinden wird wieder abgeglichen; sonst holt der nächste Abgleich nach, was hier fehlt.
  }
}

function onEvent(e: ServerEvent) {
  if (e.type === 'forward') {
    ui.forwards[fwKey(e.data.profile_id, e.data.forward_id)] = e.data;
  } else if (e.type === 'command') {
    const i = ui.commands.findIndex((c) => c.id === e.data.id);
    if (i >= 0) ui.commands[i] = e.data;
    else ui.commands.unshift(e.data);
    // Der Kern fasst fertige Einträge desselben Befehls zusammen; hier genauso.
    if (e.data.duration_ms !== null) {
      ui.commands = ui.commands.filter(
        (c) => c.id === e.data.id || c.command !== e.data.command || c.duration_ms === null,
      );
    }
    // Ein wiederholter Befehl behält seinen Eintrag und rückt nach vorn; deshalb nach Startzeit ordnen.
    ui.commands.sort((a, b) => b.started_ms - a.started_ms || b.id - a.id);
    if (ui.commands.length > MAX_COMMANDS) ui.commands.pop();
  } else if (e.type === 'notice') {
    notify(e.data.text, e.data.problem ? 'err' : 'ok');
  } else if (e.type === 'settings') {
    void api.settings().then((s) => (ui.settings = s)).catch(() => {});
  } else if (e.type === 'debug') {
    void loadDebugSessions().catch(() => {});
  } else if (e.type === 'local') {
    void loadLocalRuns().catch(() => {});
  } else {
    void resync();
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

/** Meldet über `oc login --web` neu an; oc öffnet dafür selbst den Browser. */
export async function login() {
  ui.loggingIn = true;
  const ok = await attempt(() => api.login(ui.context));
  ui.loggingIn = false;
  if (ok) await checkLogin();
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

/** Öffnet den Cluster-Browser auf einem bestimmten Namespace. */
export function openNamespace(name: string) {
  ui.pod = null;
  ui.namespace = name;
  ui.namespaceFor = ui.context;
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

export const emptyForward = (external = false): DraftForward => ({
  id: null,
  target: '',
  remote_port: null,
  local_port: null,
  property: '',
  host: '',
  external,
});

const toDraft = (f: Forward): DraftForward => ({ ...f, host: f.host ?? '', external: !!f.host });

/** Wohin ein Forward führt, so wie es angezeigt wird: `svc/postgres` oder `10.20.30.40:1521`. */
export const forwardLabel = (f: Forward) => (f.host ? `${f.host}:${f.remote_port}` : f.target);

export function newDraft(prefill: Partial<Draft> = {}) {
  ui.draft = {
    id: null,
    name: '',
    context: ui.context,
    namespace: '',
    forwards: [emptyForward()],
    properties_file: '',
    ...prefill,
  };
}

export function editProfile(profile: Profile, extra: DraftForward[] = []) {
  ui.draft = {
    id: profile.id,
    name: profile.name,
    context: profile.context,
    namespace: profile.namespace,
    forwards: [...profile.forwards.map(toDraft), ...extra],
    properties_file: profile.properties_file,
  };
}

export function duplicateProfile(profile: Profile) {
  ui.draft = {
    id: null,
    name: `${profile.name} (Kopie)`,
    context: profile.context,
    namespace: profile.namespace,
    forwards: profile.forwards.map((f) => ({ ...toDraft(f), id: null })),
    // Zwei Profile sollen nicht in dieselbe Datei schreiben.
    properties_file: '',
  };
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
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/** Öffnet ein geteiltes Profil im Editor. Gespeichert wird es erst, wenn der Empfänger es bestätigt. */
export function importShared(shared: SharedProfile) {
  const match = matchContext(shared, ui.contexts, ui.context);
  newDraft({
    name: shared.name,
    context: match?.name ?? '',
    namespace: shared.namespace,
    forwards: shared.forwards.map((f) => ({ ...f, id: null, external: !!f.host })),
    properties_file: '',
    origin: { server: shared.server, cluster: shared.cluster, matched: !!match },
  });
}

/** Nach einem `oc login` die Kontexte neu lesen und für den importierten Entwurf erneut suchen. */
export async function rematchDraft() {
  ui.contexts = (await api.contexts()).contexts;
  const d = ui.draft;
  if (!d?.origin) return;
  const match = matchContext({ ...d.origin, namespace: d.namespace }, ui.contexts, ui.context);
  if (match) d.context = match.name;
  d.origin.matched = !!match;
}

export function addDraftForward(external = false) {
  ui.draft?.forwards.push(emptyForward(external));
}

/**
 * Lokaler Port, der in keinem Profil vergeben ist; bevorzugt derselbe wie im Cluster. Ports unter 1024
 * darf nur root öffnen; dann, und wenn der Port vergeben ist, gilt der nächste freie ab `remote + 10000`,
 * damit man den Port im Cluster noch wiedererkennt (aus 80 wird 10080). Läge das über 65535, beginnt die
 * Suche bei 20000: über den üblichen Ports von Diensten, unter denen, die das System für ausgehende
 * Verbindungen vergibt.
 */
export function suggestLocalPort(remote: number, alsoTaken: number[] = []): number {
  const taken = new Set([...ui.profiles.flatMap((p) => p.forwards.map((f) => f.local_port)), ...alsoTaken]);
  if (!taken.has(remote) && remote >= 1024) return remote;
  let candidate = remote + 10000 <= 65535 ? remote + 10000 : 20000;
  while (taken.has(candidate) && candidate < 65535) candidate += 1;
  return candidate;
}

/** Aus dem Cluster-Browser: einen Service-Port als Forward vormerken und den Editor öffnen. */
export function draftForwardFor(context: string, namespace: string, service: string, port: number) {
  const forward: DraftForward = {
    id: null,
    target: `svc/${service}`,
    remote_port: port,
    local_port: suggestLocalPort(port),
    property: '',
    host: '',
    external: false,
  };
  const existing = ui.profiles.find((p) => p.context === context && p.namespace === namespace);
  if (existing) editProfile(existing, [forward]);
  else newDraft({ name: namespace, context, namespace, forwards: [forward] });
}

const validPort = (v: number | null): v is number => typeof v === 'number' && Number.isInteger(v) && v >= 1 && v <= 65535;

/** Speichert den Entwurf. Wirft bei ungültigen Angaben einen Fehler mit lesbarer Meldung. */
export async function saveDraft(): Promise<void> {
  const d = ui.draft;
  if (!d) return;
  // Ganz leere Zeilen sind kein Fehler, sie werden einfach nicht gespeichert.
  const rows = d.forwards.filter(
    (f) => f.target.trim() || f.host.trim() || f.remote_port != null || f.local_port != null || f.property.trim(),
  );
  const forwards: ForwardInput[] = [];
  for (const f of rows) {
    const name = (f.external ? f.host.trim() : f.target.trim()) || 'Forward';
    if (f.external && !f.host.trim()) throw new Error('Externe Adresse: Bitte die Adresse eintragen, z. B. 10.20.30.40.');
    if (f.external && !f.target.trim()) throw new Error(`${name}: Bitte angeben, über welchen Pod es läuft, z. B. deploy/payment-api.`);
    if (!validPort(f.remote_port) || !validPort(f.local_port)) {
      throw new Error(`${name}: Bitte beide Ports angeben (1 bis 65535).`);
    }
    forwards.push({
      id: f.id,
      target: f.target.trim(),
      remote_port: f.remote_port,
      local_port: f.local_port,
      property: f.property,
      host: f.external ? f.host.trim() : '',
    });
  }
  const input: ProfileInput = {
    name: d.name,
    context: d.context,
    namespace: d.namespace.trim(),
    properties_file: d.properties_file.trim(),
    forwards,
  };
  const saved = d.id ? await api.updateProfile(d.id, input) : await api.createProfile(input);
  const i = ui.profiles.findIndex((p) => p.id === saved.id);
  if (i >= 0) ui.profiles[i] = saved;
  else ui.profiles.push(saved);
  ui.selected = saved.id;
  ui.view = 'workspace';
  ui.draft = null;
}

/** "3d", "5h", "12m" wie in `oc get pods`. */
export function age(iso: string | null, now: number): string {
  if (!iso) return '';
  const seconds = Math.max(0, Math.floor((now - Date.parse(iso)) / 1000));
  if (seconds < 120) return `${seconds}s`;
  if (seconds < 7200) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 172800) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

/**
 * Das Tag eines Images, also meist die Version. Nur der letzte Teil des Namens zählt, sonst hielte man
 * den Port der Registry (`registry:5000/app`) dafür; ein Digest fällt weg, ohne Tag gilt `latest`.
 */
export function imageTag(image: string): string {
  const name = image.split('/').pop() ?? image;
  const at = name.indexOf('@');
  const clean = at >= 0 ? name.slice(0, at) : name;
  const colon = clean.lastIndexOf(':');
  return colon >= 0 ? clean.slice(colon + 1) : 'latest';
}
