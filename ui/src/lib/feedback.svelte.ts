// Feedback for the user. Short messages at the bottom edge, readable errors, running actions.

import { ApiError } from './api';

export type Problem = { kind: ApiError['kind']; title: string; detail: string | null };

type Toast = { text: string; tone: 'ok' | 'err' };

/** The short message at the bottom edge. */
export const feedback = $state<{ toast: Toast | null }>({ toast: null });

let toastTimer: ReturnType<typeof setTimeout> | undefined;

export function notify(text: string, tone: Toast['tone'] = 'ok') {
  feedback.toast = { text, tone };
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (feedback.toast = null), tone === 'err' ? 6000 : 1600);
}

export async function copyText(text: string, done = 'Copied') {
  try {
    await navigator.clipboard.writeText(text);
    notify(done);
  } catch {
    notify('The browser refused to copy', 'err');
  }
}

/** Turns an error into a message you can act on. */
export function describe(e: unknown): Problem {
  const kind = e instanceof ApiError ? e.kind : 'other';
  const raw = e instanceof Error ? e.message : String(e);
  switch (kind) {
    case 'unauthorized':
      return {
        kind,
        title: 'Not logged in, or the login has expired',
        detail: 'Run “oc login --web” in a terminal, then check again.',
      };
    case 'unreachable':
      return { kind, title: 'Cluster not reachable', detail: 'Is the VPN connected? ' + raw };
    case 'forbidden':
      return { kind, title: 'No permission', detail: raw };
    case 'not_installed':
      return { kind, title: '“oc” was not found', detail: raw };
    default:
      return { kind, title: raw, detail: null };
  }
}

/** An error as one sentence to show, with the detail, like the message from `oc`. */
export function errorText(e: unknown): string {
  const p = describe(e);
  return p.detail ? `${p.title}. ${p.detail}` : p.title;
}

/** Runs an action and shows an error instead of swallowing it. */
export async function attempt(action: () => Promise<unknown>): Promise<boolean> {
  try {
    await action();
    return true;
  } catch (e) {
    notify(errorText(e), 'err');
    return false;
  }
}

/** An action that is running. While `on` is set, the buttons that trigger it are disabled. */
export class Busy {
  on = $state(false);

  /** Like `attempt`. If it succeeded, `done` appears as a message. */
  async run(action: () => Promise<unknown>, done?: string): Promise<boolean> {
    this.on = true;
    const ok = await attempt(action);
    this.on = false;
    if (ok && done) notify(done);
    return ok;
  }
}
