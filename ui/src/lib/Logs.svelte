<script lang="ts">
  // Live-Logs: alle Pods, ein Dienst oder ein einzelner Pod in einem Strom, mit Filter.
  import { workloadRef } from './api';
  import DebugLine from './DebugLine.svelte';
  import { shortPodName } from './format';
  import Icon from './Icon.svelte';
  import LogStream from './LogStream.svelte';
  import { debugForward, debugSession, ui } from './state.svelte';
  import type { PodInfo, WorkloadInfo } from './types';

  let { context, namespace, pods, workloads }: { context: string; namespace: string; pods: PodInfo[]; workloads: WorkloadInfo[] } =
    $props();

  /** Mehr Pods liest der Kern nicht mit (`MAX_PODS` in src/logs.rs). */
  const MAX_PODS = 12;

  let filter = $state('');
  let stream = $state<ReturnType<typeof LogStream>>();
  const following = $derived(stream?.following() ?? true);

  const matching = $derived(
    ui.logScope === 'all' ? pods : pods.filter((p) => p.workload === ui.logScope || p.name === ui.logScope),
  );
  // Läuft für den gewählten Dienst ein Debugger, steht seine Zeile über den Logs.
  const debugged = $derived(
    workloads.find((w) => w.name === ui.logScope && (w.debug || debugSession(workloadRef(context, namespace, w)))),
  );
  const session = $derived(debugged && debugSession(workloadRef(context, namespace, debugged)));
  // Beim Debuggen nur der Pod, an dem der Debugger hängt; solange er startet, noch keiner.
  const debugPod = $derived(session ? (debugForward(session)?.pod ?? null) : null);
  const targets = $derived(session ? (debugPod ? [debugPod] : []) : matching.slice(0, MAX_PODS).map((p) => p.name));
</script>

<div class="logbar">
  {#if ui.logPrevious}
    <span class="chipnote">
      Vorheriger Lauf von <code>{shortPodName(ui.logPrevious)}</code>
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
  <button
    class="icon"
    class:active={following}
    aria-label="Am Ende bleiben"
    aria-pressed={following}
    title="Am Ende bleiben"
    onclick={() => stream?.setFollow(!following)}
  >
    <Icon name="down" size={14} />
  </button>
  <button class="icon" aria-label="Anzeige leeren" title="Anzeige leeren" onclick={() => stream?.clear()}><Icon name="trash" size={14} /></button>
</div>
{#if debugged}<DebugLine w={debugged} {context} {namespace} />{/if}
<!-- Eine andere Auswahl beginnt von vorn: leere Anzeige, ohne Hinweis, am Ende. -->
{#key `${context}/${namespace}/${ui.logScope}/${ui.logPrevious}`}
  <LogStream bind:this={stream} {context} {namespace} previous={ui.logPrevious} pods={targets} {filter}>
    {#if !ui.logPrevious && !session && matching.length > MAX_PODS}
      <div class="faint lognote">{MAX_PODS} von {matching.length} Pods</div>
    {/if}
  </LogStream>
{/key}

<style>
  .logbar {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 12px 0 10px;
  }
  .logbar select.in {
    width: auto;
    max-width: 260px;
  }
  .logbar .search {
    margin: 0;
  }
  .chipnote {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 32px;
    padding: 0 4px 0 10px;
    border-radius: 8px;
    background: var(--code);
    white-space: nowrap;
  }
  .lognote {
    margin-bottom: 6px;
    font-size: 12px;
  }
</style>
