// A profile being edited. Create, change, duplicate, import and save.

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
  /** Address outside the cluster. Only for rows with `external`. */
  host: string;
  external: boolean;
};

/** A profile being edited. `id === null` means new. */
export type Draft = {
  id: string | null;
  name: string;
  context: string;
  namespace: string;
  forwards: DraftForward[];
  properties_file: string;
  /** Set for an imported profile. Where it comes from and whether one of your own contexts matches it. */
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
    name: `${profile.name} (copy)`,
    context: profile.context,
    namespace: profile.namespace,
    forwards: profile.forwards.map((f) => ({ ...toDraft(f), id: null })),
    // Two profiles must not write to the same file.
    properties_file: '',
  };
}

/** Opens a shared profile in the editor. It is only saved once the recipient confirms it. */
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

/** After an `oc login`, read the contexts again and search again for the imported draft. */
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
 * A local port that no profile uses yet, preferably the same as in the cluster. Only root may open ports
 * below 1024. In that case, and when the port is taken, the next free one from `remote + 10000` applies,
 * so the cluster port is still recognisable (80 becomes 10080). If that is above 65535, the search starts
 * at 20000. That is above the usual ports of services and below the ones the system hands out for
 * outgoing connections.
 */
export function suggestLocalPort(remote: number, alsoTaken: number[] = []): number {
  const taken = new Set([...ui.profiles.flatMap((p) => p.forwards.map((f) => f.local_port)), ...alsoTaken]);
  if (!taken.has(remote) && remote >= 1024) return remote;
  let candidate = remote + 10000 <= 65535 ? remote + 10000 : 20000;
  while (taken.has(candidate) && candidate < 65535) candidate += 1;
  return candidate;
}

/** From the cluster browser. Queue a Service port as a forward and open the editor. */
export function draftForwardFor(context: string, namespace: string, service: string, port: number) {
  const forward = { ...emptyForward(), target: `svc/${service}`, remote_port: port, local_port: suggestLocalPort(port) };
  const existing = ui.profiles.find((p) => p.context === context && p.namespace === namespace);
  if (existing) editProfile(existing, [forward]);
  else newDraft({ name: namespace, context, namespace, forwards: [forward] });
}

const validPort = (v: number | null): v is number => typeof v === 'number' && Number.isInteger(v) && v >= 1 && v <= 65535;

/** Saves the draft. Throws an error with a readable message if any input is invalid. */
export async function saveDraft(): Promise<void> {
  const d = ui.draft;
  if (!d) return;
  // Completely empty rows are not an error. They are not saved.
  const rows = d.forwards.filter(
    (f) => f.target.trim() || f.host.trim() || f.remote_port != null || f.local_port != null || f.property.trim(),
  );
  const forwards: ForwardInput[] = [];
  for (const f of rows) {
    const name = (f.external ? f.host.trim() : f.target.trim()) || 'Forward';
    if (f.external && !f.host.trim()) throw new Error('Enter the host of the external address, for example 10.20.30.40.');
    if (f.external && !f.target.trim()) throw new Error(`Enter the pod that ${name} runs through, for example deploy/payment-api.`);
    if (!validPort(f.remote_port) || !validPort(f.local_port)) {
      throw new Error(`Enter both ports of ${name} (1 to 65535).`);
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
