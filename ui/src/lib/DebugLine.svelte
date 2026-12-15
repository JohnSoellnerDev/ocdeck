<script lang="ts">
  // The line for a debug session. It shows how far the pod and IntelliJ are, with Connect, Disconnect
  // and Stop. It sits below the service in the pod list and above its logs.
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
    /** Sits above the logs instead of below a group header in the pod list. */
    aboveLogs?: boolean;
  } = $props();

  const busy = new Busy();
  const ref = $derived(workloadRef(context, namespace, w));
  const locked = $derived(isProtected(context));
  const session = $derived(debugSession(ref));

  type Line = {
    tone: Exclude<Tone, 'off'>;
    text: string;
    /** The forward is not running and can be opened again. */
    connect: boolean;
    /** The port IntelliJ should listen on while the pod waits for the debugger. Below it is how to set that up. */
    listen: number | null;
  };

  const line = $derived.by((): Line => {
    if (!session) return { tone: 'warn', text: 'Debug agent on', connect: true, listen: null };
    const fw = debugForward(session);
    switch (fw?.state) {
      case 'active':
        if (session.ide === 'connected') return { tone: 'ok', text: 'Debugger connected', connect: false, listen: null };
        if (session.ide === 'foreign')
          return { tone: 'err', text: `Another program is listening on port ${session.port}`, connect: false, listen: null };
        return { tone: 'warn', text: `Waiting for IntelliJ on port ${session.port}`, connect: false, listen: session.port };
      case 'port_busy':
        return { tone: 'err', text: fw.detail ?? 'Port in use', connect: false, listen: null };
      case 'failed':
      case 'stopped':
        return { tone: 'err', text: fw.detail ?? 'The forward is not up', connect: true, listen: null };
      default:
        return w.debug
          ? { tone: 'warn', text: 'Pod is starting with the debug agent …', connect: false, listen: session.port }
          : { tone: 'warn', text: 'The pods have no debug agent', connect: false, listen: null };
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
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.connectDebug(ref), 'Debug forward open')}>Connect</button>
    {/if}
    {#if !locked}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.stopDebug(ref), `${w.name} restarts without debugger`)}>Stop</button>
    {:else if session}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.disconnectDebug(ref), 'Debugger disconnected')}>Disconnect</button>
    {/if}
  </div>
  {#if line.listen !== null}
    <span class="faint">
      The app starts as soon as IntelliJ is connected. In IntelliJ, go to Run › Edit Configurations › + › Remote JVM Debug,
      pick “Listen to remote JVM”, port {line.listen}, turn on “Auto restart”, then Debug.
    </span>
  {/if}
</div>

<style>
  .logs {
    margin: 0 0 10px;
  }
</style>
