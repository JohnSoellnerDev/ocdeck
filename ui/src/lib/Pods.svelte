<script lang="ts">
  // Pods eines Namespace, gruppiert nach Deployment oder StatefulSet. Am Gruppenkopf lässt sich
  // skalieren, neu starten, mit Debugger starten und der Log-Level ändern, sofern der Cluster nicht
  // schreibgeschützt ist. Lokal starten geht immer; umleiten nur, wo ocdeck etwas ändern darf.
  import { api, workloadRef } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import DebugLine from './DebugLine.svelte';
  import { Busy } from './feedback.svelte';
  import { age, imageTag, SEVERITY_TONE } from './format';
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
      key: `${w.kind}/${w.name}`,
      name: w.name,
      workload: w,
      pods: pods.filter((p) => p.workload === w.name),
    }));
    const known = new Set(workloads.map((w) => w.name));
    const rest = pods.filter((p) => !p.workload || !known.has(p.workload));
    if (rest.length > 0) out.push({ key: 'rest', name: workloads.length > 0 ? 'Weitere Pods' : 'Pods', workload: null, pods: rest });
    return out;
  });

  /** Mehr Pods lässt der Kern nicht zu (`scale_workload` in src/server/cluster.rs). */
  const MAX_REPLICAS = 50;

  // Gewünschte Anzahl je Workload, solange sie noch nicht bestätigt ist.
  let wanted = $state<Record<string, number>>({});
  const busy = new Busy();

  const ref = (w: WorkloadInfo) => workloadRef(context, namespace, w);

  function step(g: Group, by: number) {
    if (!g.workload) return;
    const next = Math.max(0, Math.min(MAX_REPLICAS, (wanted[g.key] ?? g.workload.replicas) + by));
    if (next === g.workload.replicas) delete wanted[g.key];
    else wanted[g.key] = next;
  }

  async function run(action: () => Promise<unknown>, done: string) {
    const ok = await busy.run(action, done);
    reload();
    return ok;
  }

  async function scale(g: Group) {
    const w = g.workload;
    const replicas = wanted[g.key];
    if (!w || replicas === undefined) return;
    await run(() => api.scaleWorkload(ref(w), replicas), `${g.name} auf ${replicas} skaliert`);
    delete wanted[g.key];
  }

  async function restart(g: Group) {
    const w = g.workload;
    if (w) await run(() => api.restartWorkload(ref(w)), `${g.name} wird neu gestartet`);
  }

  /** Startet den Dienst mit Debugger neu und zeigt seine Logs, damit der Start zu sehen ist. */
  async function startDebug(w: WorkloadInfo) {
    const started = await run(async () => {
      await api.startDebug(ref(w));
      await loadDebugSessions();
    }, `${w.name} startet mit Debugger neu`);
    if (started) showLogs(w.name);
  }
</script>

<div class="phead">
  <span></span><span>Pod</span><span>Status</span><span class="num">Bereit</span>
  <span class="num" title="Neustarts">↻</span><span class="num">Alter</span>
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
          {#if wanted[g.key] !== undefined}
            <button class="btn sm pri" disabled={busy.on} onclick={() => scale(g)}>Auf {wanted[g.key]} skalieren</button>
          {/if}
          <button class="icon" aria-label="Einen Pod weniger" title="Einen Pod weniger" onclick={() => step(g, -1)}>
            <Icon name="minus" size={14} />
          </button>
          <span class="num want">{wanted[g.key] ?? w.replicas}</span>
          <button class="icon" aria-label="Einen Pod mehr" title="Einen Pod mehr" onclick={() => step(g, 1)}>
            <Icon name="plus" size={14} />
          </button>
          <ConfirmButton icon="refresh" label="Neu starten" confirm="Neu starten?" disabled={busy.on} onconfirm={() => restart(g)} />
          {#if !w.debug && !debugSession(ref(w)) && !w.local}
            <ConfirmButton icon="bug" label="Debuggen" confirm="Mit Debugger neu starten?" disabled={busy.on} onconfirm={() => startDebug(w)} />
          {/if}
          <button
            class="icon"
            class:active={w.loggers_exposed}
            aria-label="Log-Level von {g.name}"
            title={w.loggers_exposed ? 'Log-Level · /loggers von ocdeck freigegeben' : 'Log-Level'}
            onclick={() => (ui.dialog = { kind: 'loggers', target: ref(w), workload: w })}
          >
            <Icon name="levels" size={14} />
          </button>
        {/if}
        <button class="icon" aria-label="{g.name} lokal starten" title="Lokal starten" onclick={() => (ui.dialog = { kind: 'local', target: ref(w), workload: w })}>
          <Icon name="laptop" size={14} />
        </button>
        <button class="icon" aria-label="Logs von {g.name}" title="Logs" onclick={() => showLogs(g.name)}>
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
    {@const tone = SEVERITY_TONE[p.severity]}
    <button class="prow" data-pod={p.name} class:on={ui.pod === p.name} onclick={() => (ui.pod = p.name)}>
      <span class="dot {tone}"></span>
      <code class="ell" title={p.name}>{p.name}</code>
      <span class="status ell {tone === 'ok' ? 'mut' : tone}">{p.status}</span>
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
