// Profiles to pass on to others.
//
// The context name is not shared. On OpenShift it contains your own user
// (`payments-dev/api-cluster:6443/jdoe`), and the recipient's context has a different name.
// The cluster address goes along instead. On the recipient's side, the context that belongs to
// the same address matches. The properties file stays out as well. It is a path on your own
// machine, and a profile from someone else must not be able to write a file on the recipient's machine.

import type { ContextInfo, Profile } from './types';

export type SharedForward = {
  target: string;
  remote_port: number;
  local_port: number;
  property: string;
  host: string;
};

export type SharedProfile = {
  name: string;
  /** Address of the API server, for example `https://api.cluster.example:6443`. */
  server: string;
  /** Name of the cluster in the kubeconfig. Only a hint in case the address is missing. */
  cluster: string;
  namespace: string;
  forwards: SharedForward[];
};

const FORMAT = 'ocdeck-profile';
/** The format value of files and lines shared before ocdeck switched to English. Import still accepts it. */
const OLD_FORMAT = 'ocdeck-profil';
const VERSION = 1;
/** Start of the one-line form that can be pasted into a chat. */
const LINE_PREFIX = 'ocdeck-profile:';
/** Matches the new prefix `ocdeck-profile:` and the old one `ocdeck-profil:`, so lines shared before keep working. */
const LINE = /ocdeck-profile?:([A-Za-z0-9_-]+)/;

const NOT_SHARED =
  'This is not a shared ocdeck profile. Expected a line that starts with “ocdeck-profile:”, or a profile file.';

const normServer = (s: string) => s.trim().toLowerCase().replace(/\/+$/, '');

/** The shareable form of one of your own profiles. */
export function shareable(profile: Profile, contexts: ContextInfo[]): SharedProfile {
  const ctx = contexts.find((c) => c.name === profile.context);
  if (!ctx) {
    throw new Error(
      `The cluster “${profile.context}” is missing from your kubeconfig. Without its address the profile can't be shared.`,
    );
  }
  return {
    name: profile.name,
    server: ctx.server,
    cluster: ctx.cluster,
    namespace: profile.namespace,
    forwards: profile.forwards.map((f) => ({
      target: f.target,
      remote_port: f.remote_port,
      local_port: f.local_port,
      property: f.property,
      host: f.host ?? '',
    })),
  };
}

const envelope = (p: SharedProfile) => ({
  format: FORMAT,
  version: VERSION,
  ...p,
});

/** Readable form for a file. */
export const toFile = (p: SharedProfile) => JSON.stringify(envelope(p), null, 2) + '\n';

/** One line without spaces or quotes, so chat programs don't change anything in it. */
export function toLine(p: SharedProfile): string {
  let binary = '';
  for (const byte of new TextEncoder().encode(JSON.stringify(envelope(p)))) binary += String.fromCharCode(byte);
  return LINE_PREFIX + btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** File name for the download, derived from the profile name. */
export function fileName(p: SharedProfile): string {
  const slug = p.name
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return `${slug || 'profile'}.ocdeck.json`;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const text = (v: unknown) => (typeof v === 'string' ? v : undefined);
const port = (v: unknown) => (typeof v === 'number' && Number.isInteger(v) ? v : undefined);

/**
 * Reads a shared profile, either the line (also in the middle of a chat message) or the content of a profile file.
 * Only the shape is checked here. Whether targets, ports and properties are valid, ocdeck checks on save.
 */
export function parseShared(input: string): SharedProfile {
  const line = input.match(LINE);
  let data: unknown;
  try {
    if (line) {
      const b64 = line[1].replace(/-/g, '+').replace(/_/g, '/');
      const binary = atob(b64 + '='.repeat((4 - (b64.length % 4)) % 4));
      data = JSON.parse(
        new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(binary, (c) => c.charCodeAt(0))),
      );
    } else {
      data = JSON.parse(input);
    }
  } catch {
    throw new Error(
      line ? 'The line is incomplete. Copy the whole line. It contains no spaces.' : NOT_SHARED,
    );
  }
  if (!isObject(data) || (data.format !== FORMAT && data.format !== OLD_FORMAT)) throw new Error(NOT_SHARED);
  if (typeof data.version !== 'number' || data.version > VERSION) {
    throw new Error('This profile comes from a newer version of ocdeck. Update ocdeck first.');
  }
  const name = text(data.name);
  const server = text(data.server) ?? '';
  const cluster = text(data.cluster) ?? '';
  const namespace = text(data.namespace);
  if (name === undefined || namespace === undefined || !Array.isArray(data.forwards) || (!server && !cluster)) {
    throw new Error('The shared profile is missing details. Ask for it to be shared again.');
  }
  const forwards = data.forwards.map((f): SharedForward => {
    const target = isObject(f) ? text(f.target) : undefined;
    const remote = isObject(f) ? port(f.remote_port) : undefined;
    const local = isObject(f) ? port(f.local_port) : undefined;
    if (!isObject(f) || target === undefined || remote === undefined || local === undefined) {
      throw new Error('A forward in the shared profile is incomplete.');
    }
    return {
      target,
      remote_port: remote,
      local_port: local,
      property: text(f.property) ?? '',
      host: text(f.host) ?? '',
    };
  });
  return {
    name,
    server,
    cluster,
    namespace,
    forwards,
  };
}

/**
 * Your own context for a shared profile, one with the same cluster address.
 * If there are several, the one with the same namespace wins, then the one currently selected, then the kubeconfig's current one.
 */
export function matchContext(
  shared: Pick<SharedProfile, 'server' | 'cluster' | 'namespace'>,
  contexts: ContextInfo[],
  selected = '',
): ContextInfo | null {
  const server = normServer(shared.server);
  const same = contexts.filter((c) =>
    server ? normServer(c.server) === server : !!shared.cluster && c.cluster === shared.cluster,
  );
  return (
    same.find((c) => c.namespace === shared.namespace) ??
    same.find((c) => c.name === selected) ??
    same.find((c) => c.current) ??
    same[0] ??
    null
  );
}
