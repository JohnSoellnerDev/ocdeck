<script lang="ts">
  // The stream of log lines for a selection. It is created anew for every other selection (`{#key}` in Logs).
  // The lines are appended to the document directly. With thousands of lines, any other way would be too slow.
  import { untrack, type Snippet } from 'svelte';
  import { api, followLogs } from './api';
  import { errorText } from './feedback.svelte';
  import { shortPodName } from './format';
  import { latest } from './latest';
  import type { LogLine, LogMessage } from './types';

  type Props = {
    context: string;
    namespace: string;
    /** Pod whose previous run is shown instead of following live. */
    previous: string | null;
    /** Pods whose logs are followed. */
    pods: string[];
    filter: string;
    /** Sits between the notice and the lines. */
    children?: Snippet;
  };

  let { context, namespace, previous, pods, filter, children }: Props = $props();

  /** The view keeps this many lines. Older ones drop out at the top, otherwise it would get slow. */
  const MAX_LINES = 4000;
  const MAX_SEEN = 20000;

  let view = $state<HTMLElement>();
  let follow = $state(true);
  let note = $state<string | null>(null);

  // Not $state on purpose. The buffer changes all the time and is never shown directly.
  let buffer: LogLine[] = [];
  const seen = new Set<string>();
  /** Pods whose logs have been loaded before. */
  const followed = new Set<string>();
  let redrawTimer: ReturnType<typeof setTimeout> | undefined;

  // It only reconnects when the set of pods changes.
  const podKey = $derived(pods.join(','));
  const several = $derived(pods.length > 1);

  /** Does the view stay at the bottom while new lines arrive? */
  export function following() {
    return follow;
  }

  export function setFollow(on: boolean) {
    follow = on;
    if (on && view) view.scrollTop = view.scrollHeight;
  }

  export function clear() {
    buffer = [];
    view?.replaceChildren();
  }

  const hue = (pod: string) => [...pod].reduce((h, c) => (h * 31 + c.charCodeAt(0)) % 360, 7);
  // Lines from another day also get the date. Otherwise the order would look wrong across midnight.
  function clock(time: string | null): string {
    if (!time) return '';
    const at = new Date(time);
    const today = at.toDateString() === new Date().toDateString();
    const day = today ? '' : at.toLocaleDateString('en-GB', { day: '2-digit', month: '2-digit' }) + ' ';
    return day + at.toLocaleTimeString('en-GB');
  }
  const level = (text: string) => (/\b(ERROR|FATAL|SEVERE)\b/.test(text) ? ' err' : /\bWARN(ING)?\b/.test(text) ? ' warn' : '');
  const visible = (l: LogLine) => {
    const needle = filter.trim().toLowerCase();
    return !needle || `${l.pod} ${l.text}`.toLowerCase().includes(needle);
  };

  function row(l: LogLine): HTMLElement {
    const el = document.createElement('div');
    el.className = 'll' + level(l.text);
    const time = document.createElement('span');
    time.className = 'lt';
    time.textContent = clock(l.time);
    time.dataset.t = l.time ?? '';
    el.append(time);
    if (several) {
      const pod = document.createElement('span');
      pod.className = 'lp';
      pod.style.color = `hsl(${hue(l.pod)} 55% 55%)`;
      pod.textContent = shortPodName(l.pod);
      el.append(pod);
    }
    el.append(l.text);
    return el;
  }

  function show(l: LogLine) {
    if (!view || !visible(l)) return;
    view.append(row(l));
    if (view.childElementCount > MAX_LINES) view.firstElementChild?.remove();
    if (follow) view.scrollTop = view.scrollHeight;
  }

  function add(l: LogLine) {
    // On reconnect the last few seconds arrive again. Duplicate lines drop out here.
    // If the set gets too large, it starts over empty. That costs at most one batch of duplicate
    // lines, the ones from the last few seconds on the next reconnect.
    const id = `${l.pod}|${l.time}|${l.text}`;
    if (seen.has(id)) return;
    if (seen.size > MAX_SEEN) seen.clear();
    seen.add(id);
    const last = buffer[buffer.length - 1];
    if (last?.time && l.time && l.time < last.time) {
      // An older line, typical when several pods load for the first time. Sort it into the right place
      // and rebuild the view right after in one go.
      let at = buffer.length;
      while (at > 0 && (buffer[at - 1].time ?? '') > l.time) at -= 1;
      buffer.splice(at, 0, l);
      if (buffer.length > MAX_LINES) buffer.shift();
      clearTimeout(redrawTimer);
      redrawTimer = setTimeout(redraw, 60);
      return;
    }
    buffer.push(l);
    if (buffer.length > MAX_LINES) buffer.shift();
    show(l);
  }

  function redraw() {
    clearTimeout(redrawTimer);
    if (!view) return;
    view.replaceChildren(...buffer.filter(visible).map(row));
    if (follow) view.scrollTop = view.scrollHeight;
  }

  $effect(() => {
    if (previous) {
      const pod = previous;
      return latest(
        () => api.previousLogs(context, namespace, pod),
        (r) => {
          r.lines.forEach(add);
          if (r.lines.length === 0) note = 'The previous run printed nothing.';
        },
        { fail: (e) => (note = errorText(e)) },
      );
    }
    const key = podKey;
    if (!key) return;
    const names = key.split(',');
    // On reconnect the last few seconds are enough. A new pod, for example after a restart,
    // comes from the start instead. Duplicate lines of the others drop out in `add`.
    const since = names.every((p) => followed.has(p)) ? 15 : null;
    names.forEach((p) => followed.add(p));
    return followLogs(context, namespace, names, since, (m: LogMessage) => {
      if (m.type === 'line') add(m);
      else if (m.error) note = `${shortPodName(m.pod)}: ${m.error}`;
    });
  });

  $effect(() => {
    void [filter, several];
    untrack(redraw);
  });

  function onScroll() {
    if (!view) return;
    follow = view.scrollHeight - view.scrollTop - view.clientHeight < 24;
  }
</script>

{#if note}<div class="banner warn">{note}</div>{/if}
{@render children?.()}
<div class="logview" bind:this={view} onscroll={onScroll} role="log" aria-label="Logs"></div>

<style>
  .logview {
    padding: 10px 12px;
    border-radius: var(--r-lg);
    background: var(--code);
    font-family: var(--mono);
    font-size: var(--fs-xs);
    line-height: 1.6;
    white-space: pre;
    overflow: auto;
  }
  /* The lines are made with `createElement`, so they don't carry this component's class. */
  .logview :global(.lt) {
    margin-right: 10px;
    color: var(--fg3);
  }
  .logview :global(.lp) {
    margin-right: 10px;
  }
</style>
