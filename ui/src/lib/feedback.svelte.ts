// Rückmeldungen an den Nutzer: kurze Meldungen am unteren Rand, lesbare Fehler, laufende Aktionen.

import { ApiError } from './api';

export type Problem = { kind: ApiError['kind']; title: string; detail: string | null };

type Toast = { text: string; tone: 'ok' | 'err' };

/** Die kurze Meldung am unteren Rand. */
export const feedback = $state<{ toast: Toast | null }>({ toast: null });

let toastTimer: ReturnType<typeof setTimeout> | undefined;

export function notify(text: string, tone: Toast['tone'] = 'ok') {
  feedback.toast = { text, tone };
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (feedback.toast = null), tone === 'err' ? 6000 : 1600);
}

export async function copyText(text: string, done = 'Kopiert') {
  try {
    await navigator.clipboard.writeText(text);
    notify(done);
  } catch {
    notify('Der Browser hat das Kopieren abgelehnt', 'err');
  }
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

/** Ein Fehler als ein Satz zum Anzeigen, mit dem Detail, etwa der Meldung von `oc`. */
export function errorText(e: unknown): string {
  const p = describe(e);
  return p.detail ? `${p.title}. ${p.detail}` : p.title;
}

/** Führt eine Aktion aus und zeigt einen Fehler an, statt ihn zu verschlucken. */
export async function attempt(action: () => Promise<unknown>): Promise<boolean> {
  try {
    await action();
    return true;
  } catch (e) {
    notify(errorText(e), 'err');
    return false;
  }
}

/** Eine Aktion, die gerade läuft; solange `on` gilt, sind die Knöpfe gesperrt, die sie auslösen. */
export class Busy {
  on = $state(false);

  /** Wie `attempt`; ist es gelungen, erscheint `done` als Meldung. */
  async run(action: () => Promise<unknown>, done?: string): Promise<boolean> {
    this.on = true;
    const ok = await attempt(action);
    this.on = false;
    if (ok && done) notify(done);
    return ok;
  }
}
