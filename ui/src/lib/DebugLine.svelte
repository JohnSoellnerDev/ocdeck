<script lang="ts">
  // Die Zeile zu einer Debug-Sitzung: wie weit Pod und IntelliJ sind, dazu Verbinden, Trennen und
  // Beenden. Steht unter dem Dienst in der Pod-Liste und über seinen Logs.
  import { api, type WorkloadRef } from './api';
  import { attempt, debugForward, debugSession, isProtected, loadDebugSessions, notify } from './state.svelte';
  import type { WorkloadInfo } from './types';

  let {
    w,
    context,
    namespace,
    reload = () => {},
  }: { w: WorkloadInfo; context: string; namespace: string; reload?: () => void } = $props();

  let busy = $state(false);
  const ref = $derived<WorkloadRef>({ context, namespace, kind: w.kind, name: w.name });
  const locked = $derived(isProtected(context));
  const session = $derived(debugSession(ref));

  type Line = {
    tone: 'ok' | 'warn' | 'err';
    text: string;
    /** Der Forward läuft nicht und lässt sich neu öffnen. */
    connect: boolean;
    /** Der Port, auf dem IntelliJ lauschen soll, solange der Pod auf den Debugger wartet; darunter steht, wie man das einrichtet. */
    listen: number | null;
  };

  const line = $derived.by((): Line => {
    if (!session) return { tone: 'warn', text: 'Debug-Agent an', connect: true, listen: null };
    const fw = debugForward(session);
    switch (fw?.state) {
      case 'active':
        if (session.ide === 'connected') return { tone: 'ok', text: 'Debugger verbunden', connect: false, listen: null };
        if (session.ide === 'foreign')
          return { tone: 'err', text: `Auf Port ${session.port} lauscht ein anderes Programm`, connect: false, listen: null };
        return { tone: 'warn', text: `Warte auf IntelliJ auf Port ${session.port}`, connect: false, listen: session.port };
      case 'port_busy':
        return { tone: 'err', text: fw.detail ?? 'Port belegt', connect: false, listen: null };
      case 'failed':
      case 'stopped':
        return { tone: 'err', text: fw.detail ?? 'Der Forward steht nicht', connect: true, listen: null };
      default:
        return w.debug
          ? { tone: 'warn', text: 'Pod startet mit Debug-Agent …', connect: false, listen: session.port }
          : { tone: 'warn', text: 'Debug-Agent fehlt in den Pods', connect: false, listen: null };
    }
  });

  async function act(action: 'connect' | 'disconnect' | 'stop') {
    const call = { connect: api.connectDebug, disconnect: api.disconnectDebug, stop: api.stopDebug }[action];
    const done = { connect: 'Debug-Forward offen', disconnect: 'Debugger getrennt', stop: `${w.name} startet ohne Debugger neu` }[action];
    busy = true;
    if (
      await attempt(async () => {
        await call(ref);
        await loadDebugSessions();
      })
    )
      notify(done);
    busy = false;
    reload();
  }
</script>

<div class="gnote dbg" data-debug={w.name}>
  <div class="row">
    <span class="dot {line.tone}"></span>
    <span class="grow ell" title={line.text}>{line.text}</span>
    {#if line.connect}
      <button class="btn sm" disabled={busy} onclick={() => act('connect')}>Verbinden</button>
    {/if}
    {#if !locked}
      <button class="btn sm" disabled={busy} onclick={() => act('stop')}>Beenden</button>
    {:else if session}
      <button class="btn sm" disabled={busy} onclick={() => act('disconnect')}>Trennen</button>
    {/if}
  </div>
  {#if line.listen !== null}
    <span class="faint">
      Die App startet, sobald IntelliJ verbunden ist. IntelliJ: Run › Edit Configurations › + › Remote JVM Debug, „Listen to
      remote JVM“, Port {line.listen}, „Auto restart“ an, dann Debug.
    </span>
  {/if}
</div>
