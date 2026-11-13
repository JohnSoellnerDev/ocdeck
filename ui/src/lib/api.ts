// Zugriff auf die lokale Schnittstelle von ocdeck.
//
// Das Start-Token steht im Fragment des Start-Links (#t=...). Es wird einmal gelesen,
// für diesen Tab gemerkt und aus der Adresszeile entfernt.

import type {
  CommandRecord,
  ContextInfo,
  ForwardStatus,
  NamespaceInfo,
  PodInfo,
  Profile,
  ProfileInput,
  RouteInfo,
  ServerEvent,
  ServiceInfo,
} from './types';

const TOKEN_KEY = 'ocdeck-token';
let token = '';

export function initToken(): boolean {
  const match = location.hash.match(/t=([A-Za-z0-9]+)/);
  if (match) {
    token = match[1];
    try {
      sessionStorage.setItem(TOKEN_KEY, token);
    } catch {
      // Ohne Speicher gilt das Token nur bis zum Neuladen.
    }
    history.replaceState(null, '', location.pathname);
  } else {
    try {
      token = sessionStorage.getItem(TOKEN_KEY) ?? '';
    } catch {
      token = '';
    }
  }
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

const scope = (context: string, namespace?: string) =>
  '?' + new URLSearchParams(namespace === undefined ? { context } : { context, namespace }).toString();

export const api = {
  contexts: () => call<{ contexts: ContextInfo[] }>('GET', '/contexts'),
  whoami: (context: string) => call<{ user: string }>('GET', '/whoami' + scope(context)),
  namespaces: (context: string) =>
    call<{ namespaces: NamespaceInfo[]; openshift: boolean }>('GET', '/namespaces' + scope(context)),
  pods: (context: string, namespace: string) => call<{ pods: PodInfo[] }>('GET', '/pods' + scope(context, namespace)),
  services: (context: string, namespace: string) =>
    call<{ services: ServiceInfo[]; routes: RouteInfo[] }>('GET', '/services' + scope(context, namespace)),
  profiles: () => call<{ profiles: Profile[] }>('GET', '/profiles'),
  createProfile: (input: ProfileInput) => call<Profile>('POST', '/profiles', input),
  updateProfile: (id: string, input: ProfileInput) => call<Profile>('PUT', `/profiles/${id}`, input),
  deleteProfile: (id: string) => call<{ deleted: string }>('DELETE', `/profiles/${id}`),
  startProfile: (id: string) => call<Profile>('POST', `/profiles/${id}/start`),
  stopProfile: (id: string) => call<Profile>('POST', `/profiles/${id}/stop`),
  startForward: (id: string, forward: string) =>
    call<{ forwards: ForwardStatus[] }>('POST', `/profiles/${id}/forwards/${forward}/start`),
  stopForward: (id: string, forward: string) =>
    call<{ forwards: ForwardStatus[] }>('POST', `/profiles/${id}/forwards/${forward}/stop`),
  forwards: () => call<{ forwards: ForwardStatus[] }>('GET', '/forwards'),
  commands: () => call<{ commands: CommandRecord[] }>('GET', '/commands'),
};

/**
 * Hält die Ereignis-Verbindung offen und baut sie nach einem Abbruch neu auf.
 * `EventSource` kann keine eigenen Köpfe senden, deshalb wird der Strom von Hand gelesen.
 */
export async function subscribe(onEvent: (e: ServerEvent) => void, onConnection: (connected: boolean) => void) {
  for (;;) {
    try {
      const res = await fetch('/api/events', { headers: { 'x-ocdeck-token': token } });
      if (!res.ok || !res.body) throw new Error('keine Verbindung');
      onConnection(true);
      const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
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
          if (!data) continue;
          try {
            onEvent(JSON.parse(data) as ServerEvent);
          } catch {
            // Unlesbare Zeile überspringen.
          }
        }
      }
    } catch {
      // Gleich neu versuchen.
    }
    onConnection(false);
    await new Promise((r) => setTimeout(r, 2000));
  }
}
