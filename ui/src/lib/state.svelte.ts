// Gemeinsamer Zustand der Oberfläche und die Aktionen darauf.

import { api, ApiError, initToken, subscribe } from './api';
import type {
  CommandRecord,
  ContextInfo,
  Forward,
  ForwardStatus,
  FwState,
  Profile,
  ProfileInput,
  ServerEvent,
} from './types';

export type DraftForward = {
  id: string | null;
  target: string;
  remote_port: number | null;
  local_port: number | null;
  property: string;
};

/** Ein Profil in Bearbeitung. `id === null` heißt: neu. */
export type Draft = { id: string | null; name: string; context: string; namespace: string; forwards: DraftForward[] };

export type Problem = { kind: string; title: string; detail: string | null };

const CONTEXT_KEY = 'ocdeck-context';
const MAX_COMMANDS = 200;

export const ui = $state({
  tokenMissing: false,
  loaded: false,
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
  toast: null as { text: string; tone: 'ok' | 'err' } | null,
});

export const fwKey = (profileId: string, forwardId: string) => `${profileId}:${forwardId}`;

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
  if (states.length > 0 && states.every((s) => s === 'active')) return 'ok';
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

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    notify('Kopiert');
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
    const p = describe(e);
    notify(p.detail ? `${p.title}. ${p.detail}` : p.title, 'err');
    return false;
  }
}

/** Läuft für das Profil noch mindestens ein Forward (oder versucht es)? */
export function profileRunning(profile: Profile): boolean {
  return profile.forwards.some((f) => {
    const s = forwardState(profile.id, f.id)?.state ?? 'stopped';
    return s !== 'stopped' && s !== 'failed';
  });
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

export async function start() {
  if (!initToken()) {
    ui.tokenMissing = true;
    return;
  }
  try {
    const [contexts, profiles, forwards, commands] = await Promise.all([
      api.contexts(),
      api.profiles(),
      api.forwards(),
      api.commands(),
    ]);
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
    else ui.fatal = describe(e).title;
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
    const [profiles, forwards, commands] = await Promise.all([api.profiles(), api.forwards(), api.commands()]);
    ui.profiles = profiles.profiles;
    setForwards(forwards.forwards);
    ui.commands = commands.commands;
    if (!ui.profiles.some((p) => p.id === ui.selected)) ui.selected = ui.profiles[0]?.id ?? null;
  } catch {
    // Die Verbindungsanzeige meldet das Problem bereits.
  }
}

function onEvent(e: ServerEvent) {
  if (e.type === 'forward') {
    ui.forwards[fwKey(e.data.profile_id, e.data.forward_id)] = e.data;
  } else if (e.type === 'command') {
    const i = ui.commands.findIndex((c) => c.id === e.data.id);
    if (i >= 0) ui.commands[i] = e.data;
    else {
      // Ereignisse können leicht verdreht ankommen; die Nummer bestimmt die Reihenfolge.
      ui.commands.unshift(e.data);
      ui.commands.sort((a, b) => b.id - a.id);
      if (ui.commands.length > MAX_COMMANDS) ui.commands.pop();
    }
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

export function selectProfile(id: string) {
  ui.selected = id;
  ui.view = 'workspace';
  ui.draft = null;
}

export const startProfile = (id: string) => api.startProfile(id);
export const stopProfile = (id: string) => api.stopProfile(id);

export const toggleProfile = (profile: Profile) =>
  profileRunning(profile) ? api.stopProfile(profile.id) : api.startProfile(profile.id);

export const toggleForward = (profile: Profile, forward: Forward) =>
  forwardOn(profile.id, forward.id)
    ? api.stopForward(profile.id, forward.id)
    : api.startForward(profile.id, forward.id);

/** Öffnet den Cluster-Browser auf einem bestimmten Namespace. */
export function openNamespace(name: string) {
  ui.namespace = name;
  ui.namespaceFor = ui.context;
  ui.draft = null;
  ui.view = 'explorer';
}

/** Gibt es für diesen Service-Port schon einen Forward? */
export function findForward(context: string, namespace: string, service: string, port: number) {
  for (const profile of ui.profiles) {
    if (profile.context !== context || profile.namespace !== namespace) continue;
    const forward = profile.forwards.find((f) => f.target === `svc/${service}` && f.remote_port === port);
    if (forward) return { profile, forward };
  }
  return null;
}

export async function deleteProfile(id: string) {
  await api.deleteProfile(id);
  ui.profiles = ui.profiles.filter((p) => p.id !== id);
  if (ui.selected === id) ui.selected = ui.profiles[0]?.id ?? null;
}

export const emptyForward = (): DraftForward => ({ id: null, target: '', remote_port: null, local_port: null, property: '' });

export function newDraft(prefill: Partial<Draft> = {}) {
  ui.draft = { id: null, name: '', context: ui.context, namespace: '', forwards: [emptyForward()], ...prefill };
}

export function editProfile(profile: Profile, extra: DraftForward[] = []) {
  ui.draft = {
    id: profile.id,
    name: profile.name,
    context: profile.context,
    namespace: profile.namespace,
    forwards: [...profile.forwards.map((f) => ({ ...f })), ...extra],
  };
}

export function duplicateProfile(profile: Profile) {
  ui.draft = {
    id: null,
    name: `${profile.name} (Kopie)`,
    context: profile.context,
    namespace: profile.namespace,
    forwards: profile.forwards.map((f) => ({ ...f, id: null })),
  };
}

export function addDraftForward() {
  ui.draft?.forwards.push(emptyForward());
}

/** Lokaler Port, der in keinem Profil vergeben ist; bevorzugt derselbe wie im Cluster. */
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
  const rows = d.forwards.filter((f) => f.target.trim() || f.remote_port != null || f.local_port != null || f.property.trim());
  for (const f of rows) {
    if (!validPort(f.remote_port) || !validPort(f.local_port)) {
      throw new Error(`${f.target.trim() || 'Forward'}: Bitte beide Ports angeben (1 bis 65535).`);
    }
  }
  const input: ProfileInput = {
    name: d.name,
    context: d.context,
    namespace: d.namespace.trim(),
    forwards: rows.map((f) => ({
      id: f.id,
      target: f.target.trim(),
      remote_port: f.remote_port as number,
      local_port: f.local_port as number,
      property: f.property,
    })),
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

/** Der Teil hinter dem letzten Doppelpunkt, also meist die Version. */
export function imageTag(image: string): string {
  const name = image.split('/').pop() ?? image;
  const at = name.indexOf('@');
  const clean = at >= 0 ? name.slice(0, at) : name;
  const colon = clean.lastIndexOf(':');
  return colon >= 0 ? clean.slice(colon + 1) : 'latest';
}
