<script lang="ts">
  // Live logs of all pods, one service or a single pod in one stream, with a filter.
  import { workloadRef } from './api';
  import DebugLine from './DebugLine.svelte';
  import { shortPodName } from './format';
  import Icon from './Icon.svelte';
  import LogStream from './LogStream.svelte';
  import { debugForward, debugSession, ui } from './state.svelte';
  import type { PodInfo, WorkloadInfo } from './types';

  let { context, namespace, pods, workloads }: { context: string; namespace: string; pods: PodInfo[]; workloads: WorkloadInfo[] } =
    $props();

  /** The core doesn't follow more pods than this (`MAX_PODS` in src/logs.rs). */
  const MAX_PODS = 12;

  let filter = $state('');
  let stream = $state<ReturnType<typeof LogStream>>();
  const following = $derived(stream?.following() ?? true);

  const matching = $derived(
    ui.logScope === 'all' ? pods : pods.filter((p) => p.workload === ui.logScope || p.name === ui.logScope),
  );
  // If a debugger runs for the selected service, its line sits above the logs.
  const debugged = $derived(
    workloads.find((w) => w.name === ui.logScope && (w.debug || debugSession(workloadRef(context, namespace, w)))),
  );
  const session = $derived(debugged && debugSession(workloadRef(context, namespace, debugged)));
  // While debugging, only the pod the debugger is attached to. While it is starting, none yet.
  const debugPod = $derived(session ? (debugForward(session)?.pod ?? null) : null);
  const targets = $derived(session ? (debugPod ? [debugPod] : []) : matching.slice(0, MAX_PODS).map((p) => p.name));
</script>

<div class="logbar">
  {#if ui.logPrevious}
    <span class="chipnote">
      Previous run of <code>{shortPodName(ui.logPrevious)}</code>
      <button class="icon" aria-label="Back to the live logs" onclick={() => (ui.logPrevious = null)}>
        <Icon name="x" size={13} />
      </button>
    </span>
  {:else}
    <select class="in fit" aria-label="Select pods" bind:value={ui.logScope}>
      <option value="all">All pods</option>
      {#each workloads as w (w.name)}<option value={w.name}>{w.name}</option>{/each}
      {#each pods as p (p.name)}<option value={p.name}>{p.name}</option>{/each}
    </select>
  {/if}
  <label class="search grow">
    <Icon name="search" size={14} />
    <input bind:value={filter} placeholder="Filter" aria-label="Filter logs" />
  </label>
  <button
    class="icon"
    class:active={following}
    aria-label="Stay at the bottom"
    aria-pressed={following}
    title="Stay at the bottom"
    onclick={() => stream?.setFollow(!following)}
  >
    <Icon name="down" size={14} />
  </button>
  <button class="icon" aria-label="Clear view" title="Clear view" onclick={() => stream?.clear()}><Icon name="trash" size={14} /></button>
</div>
{#if debugged}<DebugLine w={debugged} {context} {namespace} aboveLogs />{/if}
<!-- Another selection starts over with an empty view, no hint, at the bottom. -->
{#key `${context}/${namespace}/${ui.logScope}/${ui.logPrevious}`}
  <LogStream bind:this={stream} {context} {namespace} previous={ui.logPrevious} pods={targets} {filter}>
    {#if !ui.logPrevious && !session && matching.length > MAX_PODS}
      <div class="faint lognote">{MAX_PODS} of {matching.length} pods</div>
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
    max-width: 260px;
  }
  .chipnote {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 32px;
    padding: 0 4px 0 10px;
    border-radius: var(--r-lg);
    background: var(--code);
    white-space: nowrap;
  }
  .lognote {
    margin-bottom: 6px;
    font-size: var(--fs-sm);
  }
</style>
