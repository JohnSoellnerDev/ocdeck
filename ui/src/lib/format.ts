// Wie Zustände und Werte aus dem Cluster in der Oberfläche erscheinen.

import type { Forward, FwState, Severity, WorkloadInfo } from './types';

/** Farbe eines Zustands, für Punkt und Text. */
export type Tone = 'ok' | 'warn' | 'err' | 'off';

export const KIND_LABEL: Record<WorkloadInfo['kind'], string> = { deploy: 'Deployment', sts: 'StatefulSet', dc: 'DeploymentConfig' };

export const SEVERITY_TONE: Record<Severity, Tone> = { ok: 'ok', warn: 'warn', error: 'err' };

/** Farbe eines Zustandstexts in einer Liste: Was in Ordnung ist, tritt zurück. */
export const statusClass = (severity: Severity) => (severity === 'ok' ? 'mut' : SEVERITY_TONE[severity]);

export const STATE_LABEL: Record<FwState, string> = {
  stopped: 'aus',
  starting: 'verbindet …',
  active: 'aktiv',
  reconnecting: 'verbindet neu …',
  port_busy: 'Port belegt',
  failed: 'fehlgeschlagen',
};

export const STATE_TONE: Record<FwState, Tone> = {
  stopped: 'off',
  starting: 'warn',
  active: 'ok',
  reconnecting: 'warn',
  port_busy: 'warn',
  failed: 'err',
};

/** Wohin ein Forward führt, so wie es angezeigt wird: `svc/postgres` oder `10.20.30.40:1521`. */
export const forwardLabel = (f: Forward) => (f.host ? `${f.host}:${f.remote_port}` : f.target);

/** Ohne den Hash des ReplicaSets: `api-7f9c8d6b5-x2k4q` → `api-x2k4q`. */
export const shortPodName = (pod: string) => pod.replace(/-[a-z0-9]{8,10}-([a-z0-9]{5})$/, '-$1');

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

/** Dateigröße wie im Dateimanager: `512 B`, `1,5 KB`, `12 MB`. */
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
  return `${value.toLocaleString('de-DE', { maximumFractionDigits: value < 10 ? 1 : 0 })} ${units[i]}`;
}

/** Ein Zeitpunkt in Sekunden seit 1970, kurz mit Datum und Uhrzeit. */
export const dateTime = (seconds: number | null) =>
  seconds === null ? '' : new Date(seconds * 1000).toLocaleString('de-DE', { dateStyle: 'short', timeStyle: 'short' });
