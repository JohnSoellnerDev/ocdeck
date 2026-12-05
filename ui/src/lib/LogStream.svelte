<script lang="ts">
  // Der Strom der Log-Zeilen zu einer Auswahl. Für jede andere Auswahl entsteht er neu (`{#key}` in Logs).
  // Die Zeilen werden direkt ins Dokument gehängt; bei tausenden Zeilen wäre jede andere Art zu träge.
  import { untrack, type Snippet } from 'svelte';
  import { api, followLogs } from './api';
  import { errorText } from './feedback.svelte';
  import { shortPodName } from './format';
  import { latest } from './latest';
  import type { LogLine, LogMessage } from './types';

  type Props = {
    context: string;
    namespace: string;
    /** Pod, dessen vorheriger Lauf gezeigt wird, statt mitzulesen. */
    previous: string | null;
    /** Pods, deren Logs mitgelesen werden. */
    pods: string[];
    filter: string;
    /** Steht zwischen Hinweis und Zeilen. */
    children?: Snippet;
  };

  let { context, namespace, previous, pods, filter, children }: Props = $props();

  /** So viele Zeilen hält die Anzeige; ältere fallen vorn heraus, sonst würde sie träge. */
  const MAX_LINES = 4000;
  const MAX_SEEN = 20000;

  let view = $state<HTMLElement>();
  let follow = $state(true);
  let note = $state<string | null>(null);

  // Bewusst kein $state: Der Puffer wird sehr oft geändert und nie direkt angezeigt.
  let buffer: LogLine[] = [];
  const seen = new Set<string>();
  /** Pods, deren Logs schon einmal geladen wurden. */
  const followed = new Set<string>();
  let redrawTimer: ReturnType<typeof setTimeout> | undefined;

  // Nur wenn sich die Menge der Pods ändert, wird neu verbunden.
  const podKey = $derived(pods.join(','));
  const several = $derived(pods.length > 1);

  /** Bleibt die Anzeige am Ende, während neue Zeilen kommen? */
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
  // Zeilen von einem anderen Tag bekommen das Datum dazu; sonst sähe die Reihenfolge über Mitternacht hinweg falsch aus.
  function clock(time: string | null): string {
    if (!time) return '';
    const at = new Date(time);
    const today = at.toDateString() === new Date().toDateString();
    const day = today ? '' : at.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit' }) + ' ';
    return day + at.toLocaleTimeString('de-DE');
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
    // Beim Wiederanknüpfen kommen die letzten Sekunden noch einmal; doppelte Zeilen fallen hier heraus.
    // Wird die Menge zu groß, fängt sie leer neu an. Das kostet höchstens einmal ein paar doppelte
    // Zeilen: die der letzten Sekunden beim nächsten Wiederanknüpfen.
    const id = `${l.pod}|${l.time}|${l.text}`;
    if (seen.has(id)) return;
    if (seen.size > MAX_SEEN) seen.clear();
    seen.add(id);
    const last = buffer[buffer.length - 1];
    if (last?.time && l.time && l.time < last.time) {
      // Ältere Zeile, typisch beim ersten Laden mehrerer Pods: an die richtige Stelle einsortieren
      // und die Anzeige gleich danach in einem Rutsch neu aufbauen.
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
          if (r.lines.length === 0) note = 'Der vorherige Lauf hat nichts ausgegeben.';
        },
        { fail: (e) => (note = errorText(e)) },
      );
    }
    const key = podKey;
    if (!key) return;
    const names = key.split(',');
    // Beim Wiederanknüpfen genügen die letzten Sekunden. Ein neuer Pod, etwa nach einem Neustart,
    // kommt dagegen von Anfang an; doppelte Zeilen der übrigen fallen in `add` heraus.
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
  /* Die Zeilen entstehen per `createElement` und tragen darum nicht die Klasse dieser Komponente. */
  .logview :global(.lt) {
    margin-right: 10px;
    color: var(--fg3);
  }
  .logview :global(.lp) {
    margin-right: 10px;
  }
</style>
