<script lang="ts">
  // Live-Logs: alle Pods, ein Dienst oder ein einzelner Pod in einem Strom, mit Filter.
  // Die Zeilen werden direkt ins Dokument gehängt; bei tausenden Zeilen wäre jede andere Art zu träge.
  import { untrack } from 'svelte';
  import { api, followLogs } from './api';
  import DebugLine from './DebugLine.svelte';
  import Icon from './Icon.svelte';
  import { debugForward, debugSession, describe, ui } from './state.svelte';
  import type { LogLine, LogMessage, PodInfo, WorkloadInfo } from './types';

  let { context, namespace, pods, workloads }: { context: string; namespace: string; pods: PodInfo[]; workloads: WorkloadInfo[] } =
    $props();

  const MAX_LINES = 4000;
  /** Mehr Pods liest der Kern nicht mit (`MAX_PODS` in src/logs.rs). */
  const MAX_PODS = 12;
  const MAX_SEEN = 20000;

  let view = $state<HTMLElement>();
  let filter = $state('');
  let follow = $state(true);
  let note = $state<string | null>(null);

  // Bewusst kein $state: Der Puffer wird sehr oft geändert und nie direkt angezeigt.
  let buffer: LogLine[] = [];
  const seen = new Set<string>();
  /** Pods, deren Logs schon einmal geladen wurden. */
  const followed = new Set<string>();
  let redrawTimer: ReturnType<typeof setTimeout> | undefined;

  const matching = $derived(
    ui.logScope === 'all' ? pods : pods.filter((p) => p.workload === ui.logScope || p.name === ui.logScope),
  );
  // Läuft für den gewählten Dienst ein Debugger, steht seine Zeile über den Logs.
  const debugged = $derived(
    workloads.find(
      (w) => w.name === ui.logScope && (w.debug || debugSession({ context, namespace, kind: w.kind, name: w.name })),
    ),
  );
  // Beim Debuggen nur der Pod, an dem der Debugger hängt. `null`: Er startet noch.
  const debugPod = $derived.by(() => {
    const session = debugged && debugSession({ context, namespace, kind: debugged.kind, name: debugged.name });
    return session ? (debugForward(session)?.pod ?? null) : undefined;
  });
  const targets = $derived(
    debugPod !== undefined ? (debugPod ? [debugPod] : []) : matching.slice(0, MAX_PODS).map((p) => p.name),
  );
  // Nur wenn sich die Menge der Pods ändert, wird neu verbunden.
  const targetKey = $derived(targets.join(','));
  const several = $derived(targets.length > 1);

  /** Ohne den Hash des ReplicaSets: `api-7f9c8d6b5-x2k4q` → `api-x2k4q`. */
  const shortName = (pod: string) => pod.replace(/-[a-z0-9]{8,10}-([a-z0-9]{5})$/, '-$1');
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
      pod.textContent = shortName(l.pod);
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

  function clear() {
    buffer = [];
    view?.replaceChildren();
  }

  // Andere Auswahl oder anderer Namespace: von vorn beginnen.
  $effect(() => {
    void [context, namespace, ui.logScope, ui.logPrevious];
    untrack(() => {
      clear();
      seen.clear();
      followed.clear();
      note = null;
      follow = true;
    });
  });

  $effect(() => {
    const [c, n, previous, key] = [context, namespace, ui.logPrevious, targetKey];
    if (previous) {
      let current = true;
      api.previousLogs(c, n, previous).then(
        (r) => {
          if (!current) return;
          r.lines.forEach(add);
          if (r.lines.length === 0) note = 'Der vorherige Lauf hat nichts ausgegeben.';
        },
        (e) => current && (note = describe(e).title),
      );
      return () => (current = false);
    }
    if (!key) return;
    const names = key.split(',');
    // Beim Wiederanknüpfen genügen die letzten Sekunden. Ein neuer Pod, etwa nach einem Neustart,
    // kommt dagegen von Anfang an; doppelte Zeilen der übrigen fallen in `add` heraus.
    const since = names.every((p) => followed.has(p)) ? 15 : null;
    names.forEach((p) => followed.add(p));
    return followLogs(c, n, names, since, (m: LogMessage) => {
      if (m.type === 'line') add(m);
      else if (m.error) note = `${shortName(m.pod)}: ${m.error}`;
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

<div class="logbar">
  {#if ui.logPrevious}
    <span class="chipnote">
      Vorheriger Lauf von <code>{shortName(ui.logPrevious)}</code>
      <button class="icon" aria-label="Zurück zu den laufenden Logs" onclick={() => (ui.logPrevious = null)}>
        <Icon name="x" size={13} />
      </button>
    </span>
  {:else}
    <select class="in" aria-label="Pods auswählen" bind:value={ui.logScope}>
      <option value="all">Alle Pods</option>
      {#each workloads as w (w.name)}<option value={w.name}>{w.name}</option>{/each}
      {#each pods as p (p.name)}<option value={p.name}>{p.name}</option>{/each}
    </select>
  {/if}
  <label class="search grow">
    <Icon name="search" size={14} />
    <input bind:value={filter} placeholder="Filter" aria-label="Logs filtern" />
  </label>
  <button class="icon" class:active={follow} aria-label="Am Ende bleiben" aria-pressed={follow} title="Am Ende bleiben" onclick={() => {
    follow = !follow;
    if (follow && view) view.scrollTop = view.scrollHeight;
  }}>
    <Icon name="down" size={14} />
  </button>
  <button class="icon" aria-label="Anzeige leeren" title="Anzeige leeren" onclick={clear}><Icon name="trash" size={14} /></button>
</div>
{#if debugged}<DebugLine w={debugged} {context} {namespace} />{/if}
{#if note}<div class="banner warn">{note}</div>{/if}
{#if !ui.logPrevious && debugPod === undefined && matching.length > MAX_PODS}
  <div class="faint lognote">{MAX_PODS} von {matching.length} Pods</div>
{/if}
<div class="logview" bind:this={view} onscroll={onScroll} role="log" aria-label="Logs"></div>
