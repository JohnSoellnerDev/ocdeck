<script lang="ts">
  // Die Zeile zu einer Debug-Sitzung: wie weit Pod und IntelliJ sind, dazu Verbinden, Trennen und
  // Beenden. Steht unter dem Dienst in der Pod-Liste und über seinen Logs.
  import { api, workloadRef } from './api';
  import { Busy } from './feedback.svelte';
  import type { Tone } from './format';
  import { debugForward, debugSession, isProtected, loadDebugSessions } from './state.svelte';
  import type { WorkloadInfo } from './types';

  let {
    w,
    context,
    namespace,
    reload = () => {},
    aboveLogs = false,
  }: {
    w: WorkloadInfo;
    context: string;
    namespace: string;
    reload?: () => void;
    /** Steht über den Logs statt unter einem Gruppenkopf der Pod-Liste. */
    aboveLogs?: boolean;
  } = $props();

  const busy = new Busy();
  const ref = $derived(workloadRef(context, namespace, w));
  const locked = $derived(isProtected(context));
  const session = $derived(debugSession(ref));

  type Line = {
    tone: Exclude<Tone, 'off'>;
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

  async function act(call: () => Promise<unknown>, done: string) {
    await busy.run(async () => {
      await call();
      await loadDebugSessions();
    }, done);
    reload();
  }
</script>

<div class="gnote" class:logs={aboveLogs} data-debug={w.name}>
  <div class="row">
    <span class="dot {line.tone}"></span>
    <span class="grow ell" title={line.text}>{line.text}</span>
    {#if line.connect}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.connectDebug(ref), 'Debug-Forward offen')}>Verbinden</button>
    {/if}
    {#if !locked}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.stopDebug(ref), `${w.name} startet ohne Debugger neu`)}>Beenden</button>
    {:else if session}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.disconnectDebug(ref), 'Debugger getrennt')}>Trennen</button>
    {/if}
  </div>
  {#if line.listen !== null}
    <span class="faint">
      Die App startet, sobald IntelliJ verbunden ist. IntelliJ: Run › Edit Configurations › + › Remote JVM Debug, „Listen to
      remote JVM“, Port {line.listen}, „Auto restart“ an, dann Debug.
    </span>
  {/if}
</div>

<style>
  .logs {
    margin: 0 0 10px;
  }
</style>
