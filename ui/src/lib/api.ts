// Zugriff auf die lokale Schnittstelle von ocdeck.
//
// Das Start-Token steht im Fragment des Start-Links (#t=...). Es wird einmal gelesen,
// für diesen Tab gemerkt und aus der Adresszeile entfernt.

import type {
  CommandRecord,
  ConfigMapInfo,
  ContextInfo,
  DebugSession,
  Diagnosis,
  EventInfo,
  FileContent,
  ForwardStatus,
  Listing,
  LogLine,
  LoggersReply,
  LocalPreview,
  LocalProject,
  LocalRun,
  LocalSetup,
  LocalSetupResult,
  LogMessage,
  NamespaceInfo,
  PodDetail,
  PodInfo,
  Profile,
  ProfileInput,
  RouteInfo,
  SecretInfo,
  SecretValue,
  ServerEvent,
  ServiceInfo,
  Settings,
  Started,
  WorkloadInfo,
  Written,
} from './types';

const TOKEN_KEY = 'ocdeck-token';
const SHELL_KEY = 'ocdeck-shell';
let token = '';

/** Läuft die Oberfläche in der Fenster-Hülle statt im Browser? Dann öffnen sich Links nicht von selbst. */
export let inApp = false;

export function initToken(): boolean {
  const match = location.hash.match(/t=([A-Za-z0-9]+)/);
  try {
    if (match) {
      token = match[1];
      sessionStorage.setItem(TOKEN_KEY, token);
      if (location.hash.includes('shell=app')) sessionStorage.setItem(SHELL_KEY, 'app');
    } else {
      token = sessionStorage.getItem(TOKEN_KEY) ?? '';
    }
    inApp = sessionStorage.getItem(SHELL_KEY) === 'app';
  } catch {
    // Ohne Speicher gilt das Token nur bis zum Neuladen.
    token = match?.[1] ?? '';
  }
  if (match) history.replaceState(null, '', location.pathname);
  return token !== '';
}

export class ApiError extends Error {
  kind: string;
  constructor(kind: string, message: string) {
    super(message);
    this.kind = kind;
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch('/api' + path, {
      method,
      headers: { 'x-ocdeck-token': token, ...(body === undefined ? {} : { 'content-type': 'application/json' }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiError('offline', 'ocdeck antwortet nicht. Läuft das Programm noch?');
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    throw new ApiError(data?.error?.kind ?? 'other', data?.error?.message ?? `Unerwartete Antwort (${res.status})`);
  }
  return data as T;
}

/** Wie `call`, aber mit rohem Körper statt JSON, etwa für Dateien. */
async function send<T>(method: string, path: string, body: BodyInit): Promise<T> {
  let res: Response;
  try {
    res = await fetch('/api' + path, {
      method,
      headers: { 'x-ocdeck-token': token, 'content-type': 'application/octet-stream' },
      body,
    });
  } catch {
    throw new ApiError('offline', 'ocdeck antwortet nicht. Läuft das Programm noch?');
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    throw new ApiError(data?.error?.kind ?? 'other', data?.error?.message ?? `Unerwartete Antwort (${res.status})`);
  }
  return data as T;
}

const query = (params: Record<string, string>) => '?' + new URLSearchParams(params).toString();
const scope = (context: string, namespace?: string) => query(namespace === undefined ? { context } : { context, namespace });

export type WorkloadRef = { context: string; namespace: string; kind: WorkloadInfo['kind']; name: string };

/** Ein Container, in dessen Dateien gelesen wird; `name` ist der Pod. */
export type FileTarget = { context: string; namespace: string; name: string; container: string };

/** Dateien in einem Container. Pfade sind immer absolut. */
export const files = {
  /** Listet Ordner; ohne Pfad das Arbeitsverzeichnis des Containers. */
  list: (t: FileTarget, paths: string[]) =>
    call<{ listings: Listing[] }>('GET', '/files/list' + query({ ...t, paths: paths.join('\n') })),
  read: (t: FileTarget, path: string) => call<FileContent>('GET', '/files/read' + query({ ...t, path })),
  /**
   * Schreibt eine Datei. `expect` ist die Änderungszeit beim Laden: Hat sich die Datei seitdem
   * geändert, kommt ein Fehler der Art `conflict`. `create` verlangt, dass es den Namen noch nicht gibt.
   */
  write: (t: FileTarget, path: string, body: BodyInit, opts: { expect?: number | null; create?: boolean } = {}) => {
    const params: Record<string, string> = { ...t, path };
    if (opts.expect != null) params.expect = String(opts.expect);
    if (opts.create) params.new = 'true';
    return send<Written>('PUT', '/files/write' + query(params), body);
  },
  remove: (t: FileTarget, path: string, recursive = false) => call<{ ok: true }>('POST', '/files/delete', { ...t, path, recursive }),
  mkdir: (t: FileTarget, path: string) => call<{ ok: true }>('POST', '/files/mkdir', { ...t, path }),
  /** Prüft den Download und liefert einen Link, der einmal gilt. */
  link: (t: FileTarget, path: string, dir: boolean) =>
    call<{ url: string; name: string }>('POST', '/files/link', { ...t, path, dir }),
};

export const api = {
  contexts: () => call<{ contexts: ContextInfo[] }>('GET', '/contexts'),
  whoami: (context: string) => call<{ user: string }>('GET', '/whoami' + scope(context)),
  login: (context: string) => call<{ ok: true }>('POST', '/login', { context }),
  namespaces: (context: string) =>
    call<{ namespaces: NamespaceInfo[]; openshift: boolean }>('GET', '/namespaces' + scope(context)),
  pods: (context: string, namespace: string) => call<{ pods: PodInfo[] }>('GET', '/pods' + scope(context, namespace)),
  pod: (context: string, namespace: string, name: string) =>
    call<{ pod: PodDetail; events: EventInfo[]; diagnosis: Diagnosis | null }>('GET', '/pod' + query({ context, namespace, name })),
  /** Die letzten Zeilen eines Containers; `previous`: der Lauf vor dem letzten Neustart. */
  logTail: (context: string, namespace: string, name: string, container: string, previous: boolean) =>
    call<{ lines: string[] }>(
      'GET',
      '/logs/tail' + query({ context, namespace, name, container, previous: String(previous), tail: '12' }),
    ),
  deletePod: (context: string, namespace: string, name: string) =>
    call<{ ok: true }>('POST', '/pods/delete', { context, namespace, name }),
  services: (context: string, namespace: string) =>
    call<{ services: ServiceInfo[]; routes: RouteInfo[] }>('GET', '/services' + scope(context, namespace)),
  workloads: (context: string, namespace: string) =>
    call<{ workloads: WorkloadInfo[] }>('GET', '/workloads' + scope(context, namespace)),
  restartWorkload: (w: WorkloadRef) => call<{ ok: true }>('POST', '/workloads/restart', w),
  scaleWorkload: (w: WorkloadRef, replicas: number) => call<{ ok: true }>('POST', '/workloads/scale', { ...w, replicas }),
  debugSessions: () => call<{ sessions: DebugSession[] }>('GET', '/debug'),
  /** Schaltet den Debug-Agenten ein (die Pods starten neu) und öffnet den Forward. */
  startDebug: (w: WorkloadRef) => call<DebugSession>('POST', '/debug/start', w),
  connectDebug: (w: WorkloadRef) => call<DebugSession>('POST', '/debug/connect', w),
  /** Schließt nur den Forward; der Agent bleibt im Workload. */
  disconnectDebug: (w: WorkloadRef) => call<{ ok: true }>('POST', '/debug/disconnect', w),
  stopDebug: (w: WorkloadRef) => call<{ ok: true }>('POST', '/debug/stop', w),
  localRuns: () => call<{ runs: LocalRun[]; setups: Record<string, LocalSetup> }>('GET', '/local'),
  /** Was ein lokaler Start übernähme; `ports` legt Ports der App lokal auf andere. */
  localPreview: (w: WorkloadRef, ports: Record<string, number> = {}) =>
    call<LocalPreview>('POST', '/local/preview', { ...w, ports }),
  localProject: (path: string, name: string) => call<LocalProject>('GET', '/local/project' + query({ path, name })),
  localSetup: (
    w: WorkloadRef,
    input: { project: string; main_class: string; module: string; intercept: boolean; ports: Record<string, number> },
  ) => call<LocalSetupResult>('POST', '/local/setup', { ...w, ...input }),
  /** Wie `ocdeck local`: Werte holen, Forwards öffnen, auf Wunsch umleiten. */
  localPrepare: (id: string) => call<LocalRun>('POST', `/local/${encodeURIComponent(id)}/prepare`),
  /** Zurück in den Cluster: die Umleitung endet, die Forwards bleiben. */
  localBack: (id: string) => call<{ ok: true }>('POST', `/local/${encodeURIComponent(id)}/back`),
  localStop: (id: string) => call<{ ok: true }>('POST', `/local/${encodeURIComponent(id)}/stop`),
  localRemove: (id: string) => call<{ ok: true }>('DELETE', `/local/${encodeURIComponent(id)}`),
  /** Holt einen umgeleiteten Dienst zurück, egal wer ihn umgeleitet hat. */
  localRestore: (w: WorkloadRef) => call<{ ok: true }>('POST', '/local/restore', w),
  loggers: (w: WorkloadRef) => call<LoggersReply>('GET', '/loggers' + query(w)),
  /** Gibt `/actuator/loggers` am Workload frei; die Pods starten neu. */
  exposeLoggers: (w: WorkloadRef) => call<{ ok: true }>('POST', '/loggers/expose', w),
  concealLoggers: (w: WorkloadRef) => call<{ ok: true }>('POST', '/loggers/conceal', w),
  /** `level: null` setzt den Logger zurück. */
  setLogger: (w: WorkloadRef, logger: string, level: string | null) =>
    call<{ pods: number; failed: { pod: string; message: string }[] }>('POST', '/loggers', { ...w, logger, level }),
  configmaps: (context: string, namespace: string) =>
    call<{ configmaps: ConfigMapInfo[] }>('GET', '/configmaps' + scope(context, namespace)),
  secrets: (context: string, namespace: string) =>
    call<{ secrets: SecretInfo[] }>('GET', '/secrets' + scope(context, namespace)),
  secret: (context: string, namespace: string, name: string, key: string) =>
    call<SecretValue>('GET', '/secret' + query({ context, namespace, name, key })),
  previousLogs: (context: string, namespace: string, name: string) =>
    call<{ lines: LogLine[] }>('GET', '/logs/previous' + query({ context, namespace, name })),
  session: () => call<{ version: string }>('GET', '/session'),
  settings: () => call<Settings>('GET', '/settings'),
  saveSettings: (patch: Partial<Settings>) => call<Settings>('PUT', '/settings', patch),
  profiles: () => call<{ profiles: Profile[] }>('GET', '/profiles'),
  createProfile: (input: ProfileInput) => call<Profile>('POST', '/profiles', input),
  updateProfile: (id: string, input: ProfileInput) => call<Profile>('PUT', `/profiles/${id}`, input),
  deleteProfile: (id: string) => call<{ deleted: string }>('DELETE', `/profiles/${id}`),
  startProfile: (id: string) => call<Started>('POST', `/profiles/${id}/start`),
  stopProfile: (id: string) => call<Profile>('POST', `/profiles/${id}/stop`),
  startForward: (id: string, forward: string) =>
    call<{ forwards: ForwardStatus[] }>('POST', `/profiles/${id}/forwards/${forward}/start`),
  stopForward: (id: string, forward: string) =>
    call<{ forwards: ForwardStatus[] }>('POST', `/profiles/${id}/forwards/${forward}/stop`),
  properties: (id: string) => call<{ text: string }>('GET', `/profiles/${id}/properties`),
  writeProperties: (id: string) => call<{ path: string }>('POST', `/profiles/${id}/properties/write`),
  forwards: () => call<{ forwards: ForwardStatus[] }>('GET', '/forwards'),
  commands: () => call<{ commands: CommandRecord[] }>('GET', '/commands'),
  openUrl: (url: string) => call<{ ok: true }>('POST', '/open', { url }),
};

/** Adresse des Terminals in einem Pod. Ein WebSocket kennt keine eigenen Köpfe, deshalb steht das Token hier. */
export function shellUrl(context: string, namespace: string, name: string, container: string): string {
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
  return `${scheme}://${location.host}/api/shell` + query({ context, namespace, name, container, token });
}

/** Liest einen Ereignisstrom, bis er endet. `EventSource` kann keine eigenen Köpfe senden. */
async function readStream(
  path: string,
  signal: AbortSignal | undefined,
  onData: (data: string) => void,
  onOpen?: () => void,
) {
  const res = await fetch('/api' + path, { headers: { 'x-ocdeck-token': token }, signal });
  if (!res.ok || !res.body) throw new Error('keine Verbindung');
  onOpen?.();
  const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = '';
  for (;;) {
    const { value, done } = await reader.read();
    if (done) return;
    buffer += value;
    let end: number;
    while ((end = buffer.indexOf('\n\n')) >= 0) {
      const block = buffer.slice(0, end);
      buffer = buffer.slice(end + 2);
      const data = block
        .split('\n')
        .filter((l) => l.startsWith('data:'))
        .map((l) => l.slice(5).trimStart())
        .join('\n');
      if (data) onData(data);
    }
  }
}

/** Hält die Ereignis-Verbindung offen und baut sie nach einem Abbruch neu auf. */
export async function subscribe(onEvent: (e: ServerEvent) => void, onConnection: (connected: boolean) => void) {
  for (;;) {
    try {
      await readStream(
        '/events',
        undefined,
        (data) => {
          try {
            onEvent(JSON.parse(data) as ServerEvent);
          } catch {
            // Unlesbare Zeile überspringen.
          }
        },
        () => onConnection(true),
      );
    } catch {
      // Gleich neu versuchen.
    }
    onConnection(false);
    await new Promise((r) => setTimeout(r, 2000));
  }
}

/**
 * Liest die Logs mehrerer Pods mit. `since` knüpft an einen früheren Strom an (Sekunden zurück),
 * sonst kommen die letzten Zeilen jedes Pods. Der Rückgabewert beendet das Mitlesen.
 */
export function followLogs(
  context: string,
  namespace: string,
  pods: string[],
  since: number | null,
  onMessage: (m: LogMessage) => void,
): () => void {
  const stop = new AbortController();
  const params: Record<string, string> = { context, namespace, pods: pods.join(',') };
  if (since !== null) params.since = String(since);
  readStream('/logs' + query(params), stop.signal, (data) => {
    try {
      onMessage(JSON.parse(data) as LogMessage);
    } catch {
      // Unlesbare Zeile überspringen.
    }
  }).catch(() => {
    // Abgebrochen oder Verbindung weg; die Ansicht zeigt weiter, was schon da ist.
  });
  return () => stop.abort();
}
