// How states and values from the cluster appear in the UI.

import type { Forward, FwState, Severity, WorkloadInfo } from './types';

/** Color of a state, for the dot and the text. */
export type Tone = 'ok' | 'warn' | 'err' | 'off';

export const KIND_LABEL: Record<WorkloadInfo['kind'], string> = { deploy: 'Deployment', sts: 'StatefulSet', dc: 'DeploymentConfig' };

export const SEVERITY_TONE: Record<Severity, Tone> = { ok: 'ok', warn: 'warn', error: 'err' };

/** Color of a status text in a list. What is fine stays in the background. */
export const statusClass = (severity: Severity) => (severity === 'ok' ? 'mut' : SEVERITY_TONE[severity]);

export const STATE_LABEL: Record<FwState, string> = {
  stopped: 'off',
  starting: 'connecting …',
  active: 'active',
  reconnecting: 'reconnecting …',
  port_busy: 'port in use',
  failed: 'failed',
};

export const STATE_TONE: Record<FwState, Tone> = {
  stopped: 'off',
  starting: 'warn',
  active: 'ok',
  reconnecting: 'warn',
  port_busy: 'warn',
  failed: 'err',
};

/** Where a forward leads, as it is shown, like `svc/postgres` or `10.20.30.40:1521`. */
export const forwardLabel = (f: Forward) => (f.host ? `${f.host}:${f.remote_port}` : f.target);

/** Drops the ReplicaSet's hash, so `api-7f9c8d6b5-x2k4q` becomes `api-x2k4q`. */
export const shortPodName = (pod: string) => pod.replace(/-[a-z0-9]{8,10}-([a-z0-9]{5})$/, '-$1');

/** "3d", "5h", "12m" like in `oc get pods`. */
export function age(iso: string | null, now: number): string {
  if (!iso) return '';
  const seconds = Math.max(0, Math.floor((now - Date.parse(iso)) / 1000));
  if (seconds < 120) return `${seconds}s`;
  if (seconds < 7200) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 172800) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

/**
 * The tag of an image, which is usually the version. Only the last part of the name counts, otherwise
 * the registry's port (`registry:5000/app`) would be taken for it. A digest is dropped. Without a tag, `latest` applies.
 */
export function imageTag(image: string): string {
  const name = image.split('/').pop() ?? image;
  const at = name.indexOf('@');
  const clean = at >= 0 ? name.slice(0, at) : name;
  const colon = clean.lastIndexOf(':');
  return colon >= 0 ? clean.slice(colon + 1) : 'latest';
}

/** File size like in a file manager, for example `512 B`, `1.5 KB` or `12 MB`. */
export function byteSize(bytes: number | null): string {
  if (bytes === null) return '';
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value.toLocaleString('en-GB', { maximumFractionDigits: value < 10 ? 1 : 0 })} ${units[i]}`;
}

/** A point in time in seconds since 1970, short with date and time. */
export const dateTime = (seconds: number | null) =>
  seconds === null ? '' : new Date(seconds * 1000).toLocaleString('en-GB', { dateStyle: 'short', timeStyle: 'short' });
