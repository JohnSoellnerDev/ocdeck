<script lang="ts">
  // Die Zeile zu einem lokalen Start: Forwards zu den Diensten, und ob die Anfragen aus dem Cluster
  // gerade an die App auf dem Rechner gehen. Zeigt auch, wenn ein anderer den Dienst umgeleitet hat.
  import { api, workloadRef } from './api';
  import { Busy } from './feedback.svelte';
  import type { Tone } from './format';
  import Info from './Info.svelte';
  import { forwardState, isProtected, loadLocalRuns, localRun, localSetupId, ui } from './state.svelte';
  import type { WorkloadInfo } from './types';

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
  const clock = (ms: number) => new Date(ms).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' });

  /** `label`: der Zustand in wenigen Worten, `detail`: Ports oder Zeit, `hint`: die Erklärung hinter ⓘ. */
  type Line = { tone: Exclude<Tone, 'off'>; label: string; detail: string | null; hint: string | null };

  const linksUp = $derived(run ? run.links.filter((l) => forwardState('local', l.forward_id)?.state === 'active').length : 0);

  const line = $derived.by((): Line => {
    const r = run?.redirect;
    if (run && r) {
      const local = r.ports.map(([, l], i) => (i === 0 ? `localhost:${l}` : `:${l}`)).join(', ');
      if (r.returning_ms)
        return { tone: 'warn', label: 'Wechselt zurück in den Cluster …', detail: null, hint: 'Bis die Pods bereit sind, kommen die Anfragen weiter bei deiner App an.' };
      if (r.stopped_only)
        return { tone: 'ok', label: 'Pods gestoppt', detail: 'deine App arbeitet allein', hint: 'Der Dienst hat keine Ports. Seine Pods sind gestoppt, damit nur deine App arbeitet.' };
      if (r.phase === 'active')
        return {
          tone: 'ok',
          label: 'Umgeleitet',
          detail: `→ ${local}`,
          hint:
            `Die Anfragen aus dem Cluster an ${w.name} gehen an deine App, auch die anderer Entwickler.` +
            (r.served ? ` Bisher ${r.served} ${r.served === 1 ? 'Verbindung' : 'Verbindungen'}.` : ''),
        };
      if (r.phase === 'waiting') {
        const minutes = Math.round(r.gone_after_secs / 60);
        return r.app_seen_ms
          ? { tone: 'err', label: 'Deine App antwortet nicht', detail: local, hint: `Ohne App holt ocdeck ${w.name} nach ${minutes} Minuten zurück in den Cluster.` }
          : { tone: 'warn', label: 'Warte auf deine App', detail: local, hint: 'Bis sie antwortet, bedient der Pod die Anfragen weiter.' };
      }
      return { tone: 'warn', label: 'Weiterleiter startet …', detail: null, hint: 'ocdeck ersetzt die Pods durch einen kleinen Weiterleiter.' };
    }
    // Umgeleitet, aber nicht von diesem ocdeck: von einem Kollegen oder vor einem Neustart.
    if (w.local) {
      const who = w.local.user === ui.user ? 'dir' : w.local.user;
      return {
        tone: 'warn',
        label: w.local.stopped_only ? `Pods gestoppt für ${who}` : `Läuft lokal bei ${who}`,
        detail: `seit ${clock(w.local.since)}`,
        hint: run ? 'Deine Forwards zu den Diensten sind offen.' : null,
      };
    }
    if (run) {
      const total = run.links.length;
      return {
        tone: linksUp === total ? 'ok' : 'warn',
        label: 'Lokal vorbereitet',
        detail: total ? `${linksUp}/${total} ${total === 1 ? 'Dienst' : 'Dienste'} erreichbar` : null,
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

<div class="gnote dbg lsstate" data-local={w.name}>
  <div class="row">
    <span class="dot {line.tone}"></span>
    <b class="lslabel">{line.label}</b>
    {#if line.detail}<code class="lsdetail ell" title={line.detail}>{line.detail}</code>{/if}
    {#if line.hint}<Info label="Was das heißt">{line.hint}</Info>{/if}
    {#if run && !run.redirect && run.links.length > 0}
      <Info label="Forwards zu den Diensten">
        <ul class="lslist plain">
          {#each run.links as l (l.forward_id)}
            {@const up = forwardState('local', l.forward_id)?.state === 'active'}
            <li><span class="dot {up ? 'ok' : 'warn'}"></span><code>{l.service}:{l.port} → localhost:{l.local_port}</code></li>
          {/each}
        </ul>
      </Info>
    {/if}
    <span class="grow"></span>
    {#if run?.redirect}
      {#if !locked && !run.redirect.returning_ms}
        <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localBack(run.id), `${w.name} läuft wieder im Cluster`)}>Zurück in den Cluster</button>
      {/if}
    {:else if w.local && !locked}
      {#if w.local.user === ui.user && setupId}
        <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localPrepare(setupId), 'Wieder verbunden')}>Verbinden</button>
      {/if}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localRestore(ref), `${w.name} läuft wieder im Cluster`)}>Zurückholen</button>
    {/if}
    {#if run}
      <button class="btn sm" disabled={busy.on} onclick={() => act(() => api.localStop(run.id), 'Lokaler Start beendet')}>Beenden</button>
    {/if}
  </div>
</div>

<style>
  .lslist.plain {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0;
    list-style: none;
  }
  .lslist.plain li {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .lslabel {
    font-weight: 600;
    white-space: nowrap;
  }
  .lsdetail {
    min-width: 0;
    color: var(--fg2);
  }
</style>
