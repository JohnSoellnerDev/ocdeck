// Profile zum Weitergeben an Kollegen.
//
// Geteilt wird nicht der Kontextname: Bei OpenShift steht darin der eigene Benutzer
// (`payments-dev/api-cluster:6443/jdoe`), und beim Empfänger heißt der Kontext anders.
// Stattdessen geht die Adresse des Clusters mit; beim Empfänger passt der Kontext, der zu
// derselben Adresse gehört. Die Properties-Datei bleibt ebenfalls weg: Sie ist ein Pfad auf dem
// eigenen Rechner, und ein fremdes Profil soll beim Empfänger keine Datei beschreiben können.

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
  /** Adresse des API-Servers, z. B. `https://api.cluster.example:6443`. */
  server: string;
  /** Name des Clusters in der kubeconfig; nur ein Hinweis, falls die Adresse fehlt. */
  cluster: string;
  namespace: string;
  forwards: SharedForward[];
};

const FORMAT = 'ocdeck-profil';
const VERSION = 1;
/** Anfang der einzeiligen Form, die sich in einen Chat einfügen lässt. */
export const LINE_PREFIX = 'ocdeck-profil:';

const NOT_SHARED =
  'Das ist kein geteiltes ocdeck-Profil. Erwartet wird eine Zeile, die mit „ocdeck-profil:“ beginnt, oder eine Profildatei.';

const normServer = (s: string) => s.trim().toLowerCase().replace(/\/+$/, '');

/** Die teilbare Form eines eigenen Profils. */
export function shareable(profile: Profile, contexts: ContextInfo[]): SharedProfile {
  const ctx = contexts.find((c) => c.name === profile.context);
  if (!ctx) {
    throw new Error(
      `Der Cluster „${profile.context}“ fehlt in deiner kubeconfig. Ohne seine Adresse lässt sich das Profil nicht teilen.`,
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

/** Lesbare Form für eine Datei. */
export const toFile = (p: SharedProfile) => JSON.stringify(envelope(p), null, 2) + '\n';

/** Eine Zeile ohne Leerzeichen und Anführungszeichen, damit Chat-Programme nichts daran verändern. */
export function toLine(p: SharedProfile): string {
  let binary = '';
  for (const byte of new TextEncoder().encode(JSON.stringify(envelope(p)))) binary += String.fromCharCode(byte);
  return LINE_PREFIX + btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Dateiname für den Download, aus dem Profilnamen abgeleitet. */
export function fileName(p: SharedProfile): string {
  const slug = p.name
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return `${slug || 'profil'}.ocdeck.json`;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const text = (v: unknown, fallback?: string) => (typeof v === 'string' ? v : fallback);
const port = (v: unknown) => (typeof v === 'number' && Number.isInteger(v) ? v : undefined);

/**
 * Liest ein geteiltes Profil: die Zeile (auch mitten in einer Chat-Nachricht) oder den Inhalt einer Profildatei.
 * Geprüft wird hier nur die Form; ob Ziele, Ports und Properties gültig sind, prüft ocdeck beim Speichern.
 */
export function parseShared(input: string): SharedProfile {
  const line = input.match(/ocdeck-profil:([A-Za-z0-9_-]+)/);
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
      line ? 'Die Zeile ist unvollständig. Bitte den ganzen Text kopieren, er endet ohne Leerzeichen.' : NOT_SHARED,
    );
  }
  if (!isObject(data) || data.format !== FORMAT) throw new Error(NOT_SHARED);
  if (typeof data.version !== 'number' || data.version > VERSION) {
    throw new Error('Dieses Profil stammt aus einer neueren ocdeck-Version. Bitte ocdeck aktualisieren.');
  }
  const name = text(data.name);
  const server = text(data.server, '');
  const cluster = text(data.cluster, '');
  const namespace = text(data.namespace);
  if (name === undefined || namespace === undefined || !Array.isArray(data.forwards) || (!server && !cluster)) {
    throw new Error('Dem geteilten Profil fehlen Angaben. Bitte noch einmal teilen lassen.');
  }
  const forwards = data.forwards.map((f): SharedForward => {
    const target = isObject(f) ? text(f.target) : undefined;
    const remote = isObject(f) ? port(f.remote_port) : undefined;
    const local = isObject(f) ? port(f.local_port) : undefined;
    if (!isObject(f) || target === undefined || remote === undefined || local === undefined) {
      throw new Error('Ein Forward im geteilten Profil ist unvollständig.');
    }
    return {
      target,
      remote_port: remote,
      local_port: local,
      property: text(f.property, '') ?? '',
      host: text(f.host, '') ?? '',
    };
  });
  return {
    name,
    server: server ?? '',
    cluster: cluster ?? '',
    namespace,
    forwards,
  };
}

/**
 * Der eigene Kontext für ein geteiltes Profil: einer mit derselben Cluster-Adresse.
 * Gibt es mehrere, gewinnt der mit demselben Namespace, dann der gerade gewählte, dann der aktuelle der kubeconfig.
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
