// Access to ocdeck's local API.
//
// The start token is in the fragment of the start link (#t=...). It is read once,
// remembered for this tab and removed from the address bar.

import type {
  CommandRecord,
  ConfigMapInfo,
  ContextInfo,
  DebugSession,
  Diagnosis,
  ErrorKind,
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
  WorkloadRef,
  Written,
} from './types';

const TOKEN_KEY = 'ocdeck-token';
const SHELL_KEY = 'ocdeck-shell';
let token = '';

/** Does the UI run in the desktop window instead of the browser? Then links don't open by themselves. */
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
    // Without storage the token only lasts until the next reload.
    token = match?.[1] ?? '';
  }
  if (match) history.replaceState(null, '', location.pathname);
  return token !== '';
}

/** `offline` means ocdeck doesn't respond at all. */
export class ApiError extends Error {
  kind: ErrorKind | 'offline';
  constructor(kind: ApiError['kind'], message: string) {
    super(message);
    this.kind = kind;
  }
}

async function request<T>(method: string, path: string, body?: BodyInit, contentType?: string): Promise<T> {
  let res: Response;
  try {
    res = await fetch('/api' + path, {
      method,
      headers: { 'x-ocdeck-token': token, ...(contentType === undefined ? {} : { 'content-type': contentType }) },
      body,
    });
  } catch {
    throw new ApiError('offline', 'ocdeck is not responding. Is it still running?');
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    throw new ApiError(data?.error?.kind ?? 'other', data?.error?.message ?? `Unexpected response (${res.status})`);
  }
  return data as T;
}

const call = <T>(method: string, path: string, body?: unknown) =>
  body === undefined ? request<T>(method, path) : request<T>(method, path, JSON.stringify(body), 'application/json');

/** Like `call`, but with a raw body instead of JSON, for example for files. */
const send = <T>(method: string, path: string, body: BodyInit) => request<T>(method, path, body, 'application/octet-stream');

const query = (params: Record<string, string>) => '?' + new URLSearchParams(params).toString();
const scope = (context: string, namespace?: string) => query(namespace === undefined ? { context } : { context, namespace });

export const workloadRef = (context: string, namespace: string, w: WorkloadInfo): WorkloadRef => ({ context, namespace, target: w.target });

/** A container whose files are read. `name` is the pod. */
export type FileTarget = { context: string; namespace: string; name: string; container: string };

/** Files in a container. Paths are absolute. Only `list` also knows `.` for the working directory. */
export const files = {
  /** Lists folders, all in one call. */
  list: (t: FileTarget, paths: string[]) =>
    call<{ listings: Listing[] }>('GET', '/files/list' + query({ ...t, paths: paths.join('\n') })),
  read: (t: FileTarget, path: string) => call<FileContent>('GET', '/files/read' + query({ ...t, path })),
  /**
   * Writes a file. `expect` is the modification time at load. If the file has changed since then,
   * an error of kind `conflict` comes back. `create` requires that the name doesn't exist yet.
   */
  write: (t: FileTarget, path: string, body: BodyInit, opts: { expect?: number | null; create?: boolean } = {}) => {
    const params: Record<string, string> = { ...t, path };
    if (opts.expect != null) params.expect = String(opts.expect);
    if (opts.create) params.new = 'true';
    return send<Written>('PUT', '/files/write' + query(params), body);
  },
  remove: (t: FileTarget, path: string, recursive = false) => call<{ ok: true }>('POST', '/files/delete', { ...t, path, recursive }),
  mkdir: (t: FileTarget, path: string) => call<{ ok: true }>('POST', '/files/mkdir', { ...t, path }),
  /** Checks the download and returns a link that works once. */
  link: (t: FileTarget, path: string, dir: boolean) =>
    call<{ url: string; name: string }>('POST', '/files/link', { ...t, path, dir }),
};

export const api = {
  contexts: () => call<{ contexts: ContextInfo[] }>('GET', '/contexts'),
  whoami: (context: string) => call<{ user: string }>('GET', '/whoami' + scope(context)),
  login: (context: string) => call<{ ok: true }>('POST', '/login', { context }),
  namespaces: (context: string) => call<{ namespaces: string[] }>('GET', '/namespaces' + scope(context)),
  pods: (context: string, namespace: string) => call<{ pods: PodInfo[] }>('GET', '/pods' + scope(context, namespace)),
  pod: (context: string, namespace: string, name: string) =>
    call<{ pod: PodDetail; events: EventInfo[]; diagnosis: Diagnosis | null }>('GET', '/pod' + query({ context, namespace, name })),
  /** The last lines of a container. `previous` means the run before the last restart. */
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
  /** Turns on the debug agent (the pods restart) and opens the forward. */
  startDebug: (w: WorkloadRef) => call<DebugSession>('POST', '/debug/start', w),
  connectDebug: (w: WorkloadRef) => call<DebugSession>('POST', '/debug/connect', w),
  /** Only closes the forward. The agent stays in the workload. */
  disconnectDebug: (w: WorkloadRef) => call<{ ok: true }>('POST', '/debug/disconnect', w),
  stopDebug: (w: WorkloadRef) => call<{ ok: true }>('POST', '/debug/stop', w),
  localRuns: () => call<{ runs: LocalRun[]; setups: Record<string, LocalSetup> }>('GET', '/local'),
  /** What a local run would take over. `ports` maps the app's ports to other local ports. */
  localPreview: (w: WorkloadRef, ports: Record<string, number> = {}) =>
    call<LocalPreview>('POST', '/local/preview', { ...w, ports }),
  localProject: (path: string, name: string) => call<LocalProject>('GET', '/local/project' + query({ path, name })),
  localSetup: (
    w: WorkloadRef,
    input: { project: string; main_class: string; module: string; intercept: boolean; ports: Record<string, number> },
  ) => call<LocalSetupResult>('POST', '/local/setup', { ...w, ...input }),
  /** Like `ocdeck local`. Fetch values, open forwards, redirect if asked. */
  localPrepare: (id: string) => call<LocalRun>('POST', `/local/${encodeURIComponent(id)}/prepare`),
  /** Back to the cluster. The redirect ends, the forwards stay. */
  localBack: (id: string) => call<{ ok: true }>('POST', `/local/${encodeURIComponent(id)}/back`),
  localStop: (id: string) => call<{ ok: true }>('POST', `/local/${encodeURIComponent(id)}/stop`),
  localRemove: (id: string) => call<{ ok: true }>('DELETE', `/local/${encodeURIComponent(id)}`),
  /** Brings a redirected service back, no matter who redirected it. */
  localRestore: (w: WorkloadRef) => call<{ ok: true }>('POST', '/local/restore', w),
  loggers: (w: WorkloadRef) => call<LoggersReply>('GET', '/loggers' + query(w)),
  /** Exposes `/actuator/loggers` on the workload. The pods restart. */
  exposeLoggers: (w: WorkloadRef) => call<{ ok: true }>('POST', '/loggers/expose', w),
  concealLoggers: (w: WorkloadRef) => call<{ ok: true }>('POST', '/loggers/conceal', w),
  /** `level: null` resets the logger. */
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

/** Address of the terminal in a pod. A WebSocket can't send custom headers, so the token goes here. */
export function shellUrl(context: string, namespace: string, name: string, container: string): string {
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
  return `${scheme}://${location.host}/api/shell` + query({ context, namespace, name, container, token });
}

/** Reads an event stream until it ends. `EventSource` can't send custom headers. */
async function readStream(
  path: string,
  signal: AbortSignal | undefined,
  onData: (data: string) => void,
  onOpen?: () => void,
) {
  const res = await fetch('/api' + path, { headers: { 'x-ocdeck-token': token }, signal });
  if (!res.ok || !res.body) throw new Error('no connection');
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

/** Keeps the event connection open and rebuilds it after it drops. */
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
            // Skip an unreadable line.
          }
        },
        () => onConnection(true),
      );
    } catch {
      // Try again right away.
    }
    onConnection(false);
    await new Promise((r) => setTimeout(r, 2000));
  }
}

/**
 * Follows the logs of several pods. `since` continues an earlier stream (seconds back).
 * Otherwise the last lines of each pod come. The returned function stops following.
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
      // Skip an unreadable line.
    }
  }).catch(() => {
    // Aborted or connection lost. The view keeps showing what is already there.
  });
  return () => stop.abort();
}
