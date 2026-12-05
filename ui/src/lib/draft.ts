// Ein Profil in Bearbeitung: anlegen, ändern, duplizieren, importieren und speichern.

import { api } from './api';
import { matchContext, type SharedProfile } from './share';
import { ui } from './state.svelte';
import type { Forward, ForwardInput, Profile, ProfileInput } from './types';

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
  const forward = { ...emptyForward(), target: `svc/${service}`, remote_port: port, local_port: suggestLocalPort(port) };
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
