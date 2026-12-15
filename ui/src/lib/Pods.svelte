<script lang="ts">
  // Pods of a namespace, grouped by Deployment or StatefulSet. The group header lets you scale,
  // restart, start with a debugger and change the log level, as long as the cluster is not
  // read-only. Run locally always works. Redirect only where ocdeck may change something.
  import { api, workloadRef } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import DebugLine from './DebugLine.svelte';
  import { Busy } from './feedback.svelte';
  import { age, imageTag, SEVERITY_TONE, statusClass } from './format';
  import Icon from './Icon.svelte';
  import LocalLine from './LocalLine.svelte';
  import { debugSession, isProtected, loadDebugSessions, localRun, showLogs, ui } from './state.svelte';
  import type { PodInfo, WorkloadInfo } from './types';

  let {
    pods,
    workloads,
    context,
    namespace,
    now,
    reload,
  }: {
    pods: PodInfo[];
    workloads: WorkloadInfo[];
    context: string;
    namespace: string;
    now: number;
    reload: () => void;
  } = $props();

  type Group = { key: string; name: string; workload: WorkloadInfo | null; pods: PodInfo[] };

  const locked = $derived(isProtected(context));

  const groups = $derived.by(() => {
    const out: Group[] = workloads.map((w) => ({
      key: w.target,
      name: w.name,
      workload: w,
      pods: pods.filter((p) => p.workload === w.name),
    }));
    const known = new Set(workloads.map((w) => w.name));
    const rest = pods.filter((p) => !p.workload || !known.has(p.workload));
    if (rest.length > 0) out.push({ key: 'rest', name: workloads.length > 0 ? 'Other pods' : 'Pods', workload: null, pods: rest });
    return out;
  });

  /** The core allows no more pods than this (`MAX_REPLICAS` in src/server/scope.rs). */
  const MAX_REPLICAS = 50;

  // Wanted count per workload (by `target`), while it is not confirmed yet.
  let wanted = $state<Record<string, number>>({});
  const busy = new Busy();

  const ref = (w: WorkloadInfo) => workloadRef(context, namespace, w);

  function step(w: WorkloadInfo, by: number) {
    const next = Math.max(0, Math.min(MAX_REPLICAS, (wanted[w.target] ?? w.replicas) + by));
    if (next === w.replicas) delete wanted[w.target];
    else wanted[w.target] = next;
  }

  async function run(action: () => Promise<unknown>, done: string) {
    const ok = await busy.run(action, done);
    reload();
    return ok;
  }

  async function scale(w: WorkloadInfo) {
    const replicas = wanted[w.target];
    if (replicas === undefined) return;
    await run(() => api.scaleWorkload(ref(w), replicas), `${w.name} scaled to ${replicas}`);
    delete wanted[w.target];
  }

  async function restart(w: WorkloadInfo) {
    await run(() => api.restartWorkload(ref(w)), `${w.name} is restarting`);
  }

  /** Restarts the service with a debugger and shows its logs, so the start can be seen. */
  async function startDebug(w: WorkloadInfo) {
    const started = await run(async () => {
      await api.startDebug(ref(w));
      await loadDebugSessions();
    }, `${w.name} restarts with debugger`);
    if (started) showLogs(w.name);
  }
</script>

<div class="phead">
  <span></span><span>Pod</span><span>Status</span><span class="num">Ready</span>
  <span class="num" title="Restarts">↻</span><span class="num">Age</span>
</div>
{#each groups as g (g.key)}
  {@const w = g.workload}
  <div class="ghead" data-workload={g.name}>
    <b class="ell">{g.name}</b>
    {#if w}
      <span class="mut">{w.ready}/{w.replicas}</span>
      {#if w.images[0]}<span class="faint ell" title={w.images.join('\n')}>{imageTag(w.images[0])}</span>{/if}
    {/if}
    <span class="sp"></span>
    {#if w}
      <span class="tools">
        {#if !locked}
          {#if wanted[w.target] !== undefined}
            <button class="btn sm pri" disabled={busy.on} onclick={() => scale(w)}>Scale to {wanted[w.target]}</button>
          {/if}
          <button class="icon" aria-label="One fewer pod" title="One fewer pod" onclick={() => step(w, -1)}>
            <Icon name="minus" size={14} />
          </button>
          <span class="num want">{wanted[w.target] ?? w.replicas}</span>
          <button class="icon" aria-label="One more pod" title="One more pod" onclick={() => step(w, 1)}>
            <Icon name="plus" size={14} />
          </button>
          <ConfirmButton icon="refresh" label="Restart" confirm="Restart?" disabled={busy.on} onconfirm={() => restart(w)} />
          {#if !w.debug && !debugSession(ref(w)) && !w.local}
            <ConfirmButton icon="bug" label="Debug" confirm="Restart with debugger?" disabled={busy.on} onconfirm={() => startDebug(w)} />
          {/if}
          <!-- If the service is redirected to someone else's machine, only that person changes the log level. -->
          {#if !w.local || w.local.user === ui.user || !!localRun(ref(w))?.redirect}
            <button
              class="icon"
              class:active={w.loggers_exposed}
              aria-label="Log levels of {g.name}"
              title={w.loggers_exposed ? 'Log levels · /loggers exposed by ocdeck' : 'Log levels'}
              onclick={() => (ui.dialog = { kind: 'loggers', context, namespace, workload: w })}
            >
              <Icon name="levels" size={14} />
            </button>
          {/if}
        {/if}
        <button class="icon" aria-label="Run {g.name} locally" title="Run locally" onclick={() => (ui.dialog = { kind: 'local', context, namespace, workload: w })}>
          <Icon name="laptop" size={14} />
        </button>
        <button class="icon" aria-label="Logs of {g.name}" title="Logs" onclick={() => showLogs(g.name)}>
          <Icon name="terminal" size={14} />
        </button>
      </span>
    {/if}
  </div>
  {#if w?.problem}
    <div class="gnote" data-problem={g.name}>
      <span class="err">{w.problem.cause}</span>
      {#if w.problem.detail}<span class="faint">{w.problem.detail}</span>{/if}
    </div>
  {/if}
  {#if w && (w.debug || debugSession(ref(w)))}
    <DebugLine {w} {context} {namespace} {reload} />
  {/if}
  {#if w && (w.local || localRun(ref(w)))}
    <LocalLine {w} {context} {namespace} {reload} />
  {/if}
  {#each g.pods as p (p.name)}
    <button class="prow" data-pod={p.name} class:on={ui.pod === p.name} onclick={() => (ui.pod = p.name)}>
      <span class="dot {SEVERITY_TONE[p.severity]}"></span>
      <code class="ell" title={p.name}>{p.name}</code>
      <span class="status ell {statusClass(p.severity)}">{p.status}</span>
      <span class="num">{p.ready}</span>
      <span class="num mut">{p.restarts}</span>
      <span class="num mut">{age(p.created, now)}</span>
    </button>
  {/each}
{/each}

<style>
  .phead,
  .prow {
    display: grid;
    grid-template-columns: 7px minmax(0, 1fr) 150px 48px 34px 48px;
    column-gap: 12px;
    align-items: center;
  }
  .phead {
    padding: 10px 8px 4px;
    font-size: var(--fs-sm);
    color: var(--fg2);
  }
  .ghead {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 40px;
    margin-top: 6px;
    padding: 6px 4px 2px 8px;
    border-top: 1px solid var(--line);
  }
  .ghead:hover .tools {
    opacity: 1;
  }
  .want {
    min-width: 20px;
    text-align: center;
  }
  .prow {
    width: 100%;
    min-height: 34px;
    padding: 0 8px;
    border: 0;
    border-radius: var(--r-md);
    background: none;
    text-align: left;
  }
  .prow:hover {
    background: var(--hover);
  }
  .prow.on {
    background: var(--active);
  }
</style>
