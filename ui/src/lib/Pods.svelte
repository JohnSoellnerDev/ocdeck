<script lang="ts">
  // Pods eines Namespace, gruppiert nach Deployment oder StatefulSet. Am Gruppenkopf lässt sich
  // skalieren, neu starten, mit Debugger starten und der Log-Level ändern, sofern der Cluster nicht
  // schreibgeschützt ist.
  import { api, type WorkloadRef } from './api';
  import Icon from './Icon.svelte';
  import {
    age,
    attempt,
    debugForward,
    debugSession,
    imageTag,
    isProtected,
    loadDebugSessions,
    notify,
    showLogs,
    ui,
  } from './state.svelte';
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

  // Gewünschte Anzahl je Workload, solange sie noch nicht bestätigt ist.
  let wanted = $state<Record<string, number>>({});
  let confirmRestart = $state<string | null>(null);
  let confirmDebug = $state<string | null>(null);
  let busy = $state(false);

  const ref = (w: WorkloadInfo): WorkloadRef => ({ context, namespace, kind: w.kind, name: w.name });

  function step(g: Group, by: number) {
    if (!g.workload) return;
    const next = Math.max(0, Math.min(50, (wanted[g.key] ?? g.workload.replicas) + by));
    if (next === g.workload.replicas) delete wanted[g.key];
    else wanted[g.key] = next;
  }

  async function run(action: () => Promise<unknown>, done: string) {
    busy = true;
    if (await attempt(action)) notify(done);
    busy = false;
    reload();
  }

  async function scale(g: Group) {
    const replicas = wanted[g.key];
    if (!g.workload || replicas === undefined) return;
    await run(() => api.scaleWorkload(ref(g.workload!), replicas), `${g.name} auf ${replicas} skaliert`);
    delete wanted[g.key];
  }

  async function restart(g: Group) {
    confirmRestart = null;
    if (g.workload) await run(() => api.restartWorkload(ref(g.workload!)), `${g.name} wird neu gestartet`);
  }

  type DebugAction = 'start' | 'connect' | 'disconnect' | 'stop';

  async function debug(w: WorkloadInfo, action: DebugAction) {
    confirmDebug = null;
    const call = { start: api.startDebug, connect: api.connectDebug, disconnect: api.disconnectDebug, stop: api.stopDebug }[action];
    const done = {
      start: `${w.name} startet mit Debugger neu`,
      connect: 'Debug-Forward offen',
      disconnect: 'Debugger getrennt',
      stop: `${w.name} startet ohne Debugger neu`,
    }[action];
    await run(async () => {
      await call(ref(w));
      await loadDebugSessions();
    }, done);
  }

  type DebugLine = {
    tone: 'ok' | 'warn' | 'err';
    text: string;
    /** Der Forward läuft nicht und lässt sich neu öffnen. */
    connect: boolean;
    /** Darunter: wie IntelliJ wartet (`setup`) oder worauf bei Breakpoints zu achten ist (`suspend`). */
    hint: 'setup' | 'suspend' | null;
  };

  /** Was die Debug-Zeile über den Forward und die IDE sagt. */
  function debugText(w: WorkloadInfo): DebugLine {
    const session = debugSession(ref(w));
    if (!session) return { tone: 'warn', text: 'Debug-Agent an', connect: true, hint: null };
    const fw = debugForward(session);
    switch (fw?.state) {
      case 'active':
        if (session.ide === 'connected') return { tone: 'ok', text: 'Debugger verbunden', connect: false, hint: 'suspend' };
        if (session.ide === 'foreign')
          return { tone: 'err', text: `Auf Port ${session.port} lauscht ein anderes Programm`, connect: false, hint: null };
        return { tone: 'warn', text: `Warte auf IntelliJ auf Port ${session.port}`, connect: false, hint: 'setup' };
      case 'port_busy':
        return { tone: 'err', text: fw.detail ?? 'Port belegt', connect: false, hint: null };
      case 'failed':
      case 'stopped':
        return { tone: 'err', text: fw.detail ?? 'Der Forward steht nicht', connect: true, hint: null };
      default:
        return w.debug
          ? { tone: 'warn', text: 'Pods starten mit Debug-Agent …', connect: false, hint: 'setup' }
          : { tone: 'warn', text: 'Debug-Agent fehlt in den Pods', connect: false, hint: null };
    }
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
      <span class="tools" class:show={wanted[g.key] !== undefined || confirmRestart === g.key || confirmDebug === g.key}>
        {#if !locked}
          {#if wanted[g.key] !== undefined}
            <button class="btn sm pri" disabled={busy} onclick={() => scale(g)}>Auf {wanted[g.key]} skalieren</button>
          {/if}
          <button class="icon" aria-label="Einen Pod weniger" title="Einen Pod weniger" onclick={() => step(g, -1)}>
            <Icon name="minus" size={14} />
          </button>
          <span class="num want">{wanted[g.key] ?? w.replicas}</span>
          <button class="icon" aria-label="Einen Pod mehr" title="Einen Pod mehr" onclick={() => step(g, 1)}>
            <Icon name="plus" size={14} />
          </button>
          {#if confirmRestart === g.key}
            <button class="btn sm" disabled={busy} onclick={() => restart(g)}>Neu starten?</button>
          {:else}
            <button class="icon" aria-label="Neu starten" title="Neu starten" onclick={() => (confirmRestart = g.key)}>
              <Icon name="refresh" size={14} />
            </button>
          {/if}
          {#if !w.debug && !debugSession(ref(w))}
            {#if confirmDebug === g.key}
              <button class="btn sm" disabled={busy} onclick={() => debug(w, 'start')}>Mit Debugger neu starten?</button>
            {:else}
              <button class="icon" aria-label="Debuggen" title="Debuggen" onclick={() => (confirmDebug = g.key)}>
                <Icon name="bug" size={14} />
              </button>
            {/if}
          {/if}
          <button
            class="icon"
            class:active={w.loggers_exposed}
            aria-label="Log-Level von {g.name}"
            title={w.loggers_exposed ? 'Log-Level · /loggers von ocdeck freigegeben' : 'Log-Level'}
            onclick={() => (ui.loggers = ref(w))}
          >
            <Icon name="levels" size={14} />
          </button>
        {/if}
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
    {@const d = debugText(w)}
    <div class="gnote dbg" data-debug={g.name}>
      <div class="row">
        <span class="dot {d.tone}"></span>
        <span class="grow ell" title={d.text}>{d.text}</span>
        {#if d.connect}
          <button class="btn sm" disabled={busy} onclick={() => debug(w, 'connect')}>Verbinden</button>
        {/if}
        {#if !locked}
          <button class="btn sm" disabled={busy} onclick={() => debug(w, 'stop')}>Beenden</button>
        {:else if debugSession(ref(w))}
          <button class="btn sm" disabled={busy} onclick={() => debug(w, 'disconnect')}>Trennen</button>
        {/if}
      </div>
      {#if d.hint === 'setup'}
        {@const port = debugSession(ref(w))?.port}
        <span class="faint">
          IntelliJ: Run › Edit Configurations › + › Remote JVM Debug, „Listen to remote JVM“, Port {port}, „Auto restart“ an,
          dann Debug.
        </span>
      {:else if d.hint === 'suspend'}
        <span class="faint">
          Breakpoints mit Suspend „Thread“ setzen, sonst startet die Liveness-Probe den Pod neu.{w.replicas > 1
            ? ` Der Debugger hängt an einem von ${w.replicas} Pods.`
            : ''}
        </span>
      {/if}
    </div>
  {/if}
  {#each g.pods as p (p.name)}
    {@const tone = p.severity === 'error' ? 'err' : p.severity}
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
