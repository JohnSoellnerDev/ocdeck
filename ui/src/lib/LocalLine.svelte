<script lang="ts">
  // The line for a local run. It shows the forwards to the services, and whether requests from the
  // cluster go to the app on your machine right now. It also shows when someone else redirected the service.
  import { api, workloadRef } from './api';
  import { Busy } from './feedback.svelte';
  import type { Tone } from './format';
  import Info from './Info.svelte';
  import { isProtected, loadLocalRuns, localForward, localRun, localSetupId, ui } from './state.svelte';
  import type { LocalRun, WorkloadInfo } from './types';

  let {
    w,
    context,
    namespace,
    reload = () => {},
  }: { w: WorkloadInfo; context: string; namespace: string; reload?: () => void } = $props();

  const busy = new Busy();
  const ref = $derived(workloadRef(context, namespace, w));
  const locked = $derived(isProtected(context));
  const run = $derived(localRun(ref));
  const setupId = $derived(localSetupId(ref));
  const clock = (ms: number) => new Date(ms).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });

  /** `label` is the state in a few words, `detail` the ports or time, `hint` the explanation behind ⓘ. */
  type Line = { tone: Exclude<Tone, 'off'>; label: string; detail: string | null; hint: string | null };

  const isUp = (l: LocalRun['links'][number]) => localForward(l)?.state === 'active';
  const linksUp = $derived(run ? run.links.filter(isUp).length : 0);

  const line = $derived.by((): Line => {
    const r = run?.redirect;
    if (run && r) {
      const local = r.ports.map(([, l], i) => (i === 0 ? `localhost:${l}` : `:${l}`)).join(', ');
      if (r.returning_ms)
        return { tone: 'warn', label: 'Switching back to the cluster …', detail: null, hint: 'Until the pods are ready, requests keep reaching your app.' };
      if (r.stopped_only)
        return { tone: 'ok', label: 'Pods stopped', detail: 'your app works alone', hint: 'The service has no ports. Its pods are stopped so that only your app does the work.' };
      if (r.phase === 'active')
        return {
          tone: 'ok',
          label: 'Redirected',
          detail: `→ ${local}`,
          hint:
            `Requests from the cluster to ${w.name} go to your app, including those from other developers.` +
            (r.served ? ` So far ${r.served} ${r.served === 1 ? 'connection' : 'connections'}.` : ''),
        };
      if (r.phase === 'waiting') {
        const minutes = Math.round(r.gone_after_secs / 60);
        return r.app_seen_ms
          ? { tone: 'err', label: 'Your app is not responding', detail: local, hint: `Without the app, ocdeck brings ${w.name} back to the cluster after ${minutes} minutes.` }
          : { tone: 'warn', label: 'Waiting for your app', detail: local, hint: 'Until it responds, the pod keeps serving requests.' };
      }
      return { tone: 'warn', label: 'Relay is starting …', detail: null, hint: 'ocdeck replaces the pods with a small relay.' };
    }
    // Redirected, but not by this ocdeck. By someone else, or before a restart.
    if (w.local) {
      const mine = w.local.user === ui.user;
      const who = mine ? 'you' : w.local.user;
      return {
        tone: 'warn',
        label: w.local.stopped_only ? `Pods stopped by ${who}` : mine ? 'Running on your machine' : `Running on ${who}'s machine`,
        detail: `since ${clock(w.local.since)}`,
        hint: run ? 'Your forwards to the services are open.' : null,
      };
    }
    if (run) {
      const total = run.links.length;
      return {
        tone: linksUp === total ? 'ok' : 'warn',
        label: 'Prepared locally',
        detail: total ? `${linksUp}/${total} ${total === 1 ? 'service' : 'services'} reachable` : null,
        hint: null,
      };
    }
    return { tone: 'warn', label: '', detail: null, hint: null };
  });

  async function act(call: () => Promise<unknown>, done: string) {
    await busy.run(async () => {
      await call();
      await loadLocalRuns();
    }, done);
    reload();
  }
</script>

<div class="gnote" data-local={w.name}>
  <div class="row">
    <span class="dot {line.tone}"></span>
    <b class="headline">{line.label}</b>
    {#if line.detail}<code class="more ell" title={line.detail}>{line.detail}</code>{/if}
    {#if line.hint}<Info label="What this means">{line.hint}</Info>{/if}
    {#if run && !run.redirect && run.links.length > 0}
      <Info label="Forwards to the services">
        <ul class="forwards">
          {#each run.links as l (l.forward_id)}
            {@const up = isUp(l)}
            <li><span class="dot {up ? 'ok' : 'warn'}"></span><code>{l.service}:{l.port} → localhost:{l.local_port}</code></li>
          {/each}
        </ul>
      </Info>
    {/if}
    <span class="sp"></span>
    {#if run?.redirect}
      {#if !locked && !run.redirect.returning_ms}
        <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localBack(run.id), `${w.name} runs in the cluster again`)}>Back to the cluster</button>
      {/if}
    {:else if w.local && !locked}
      {#if w.local.user === ui.user && setupId}
        <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localPrepare(setupId), 'Connected again')}>Connect</button>
      {/if}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localRestore(ref), `${w.name} runs in the cluster again`)}>Bring back</button>
    {/if}
    {#if run}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localStop(run.id), 'Local run stopped')}>Stop</button>
    {/if}
  </div>
</div>

<style>
  .forwards {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .forwards li {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .headline {
    font-weight: 600;
    white-space: nowrap;
  }
  .more {
    min-width: 0;
    color: var(--fg2);
  }
</style>
