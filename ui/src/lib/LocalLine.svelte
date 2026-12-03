<script lang="ts">
  // Die Zeile zu einem lokalen Start: Forwards zu den Diensten, und ob die Anfragen aus dem Cluster
  // gerade an die App auf dem Rechner gehen. Zeigt auch, wenn ein anderer den Dienst umgeleitet hat.
  import { api, type WorkloadRef } from './api';
  import {
    attempt,
    forwardState,
    isProtected,
    loadLocalRuns,
    localRun,
    localSetupId,
    notify,
    ui,
  } from './state.svelte';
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
  const run = $derived(localRun(ref));
  const setupId = $derived(localSetupId(ref));
  const clock = (ms: number) => new Date(ms).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' });

  type Line = { tone: 'ok' | 'warn' | 'err'; text: string; hint: string | null };

  const linksUp = $derived(run ? run.links.filter((l) => forwardState('local', l.forward_id)?.state === 'active').length : 0);

  const line = $derived.by((): Line => {
    const r = run?.redirect;
    if (run && r) {
      const local = r.ports.map(([, l]) => `localhost:${l}`).join(', ');
      if (r.returning_ms)
        return { tone: 'warn', text: 'Wechselt zurück in den Cluster …', hint: 'Bis die Pods bereit sind, kommen die Anfragen weiter bei deiner App an.' };
      if (r.stopped_only) return { tone: 'ok', text: 'Pods gestoppt, deine App arbeitet', hint: null };
      if (r.phase === 'active')
        return { tone: 'ok', text: 'Anfragen aus dem Cluster gehen an deine App', hint: `${local}${r.served ? ` · ${r.served} Verbindungen bisher` : ''}` };
      if (r.phase === 'waiting') {
        const minutes = Math.round(r.gone_after_secs / 60);
        return r.app_seen_ms
          ? { tone: 'err', text: 'Deine App antwortet nicht', hint: `Ohne App holt ocdeck ${w.name} nach ${minutes} Minuten zurück in den Cluster.` }
          : { tone: 'warn', text: `Warte auf deine App auf ${local}`, hint: 'Bis sie antwortet, bedient der Pod die Anfragen weiter.' };
      }
      return { tone: 'warn', text: 'Der Weiterleiter startet im Pod …', hint: null };
    }
    // Umgeleitet, aber nicht von diesem ocdeck: von einem Kollegen oder vor einem Neustart.
    if (w.local) {
      const who = w.local.user === ui.user ? 'dir' : w.local.user;
      return {
        tone: 'warn',
        text: w.local.stopped_only ? `Pods gestoppt für ${who} seit ${clock(w.local.since)}` : `Läuft lokal bei ${who} seit ${clock(w.local.since)}`,
        hint: run ? 'Deine Forwards zu den Diensten sind offen.' : null,
      };
    }
    if (run) {
      const total = run.links.length;
      return {
        tone: linksUp === total ? 'ok' : 'warn',
        text: total ? `Lokal vorbereitet · ${linksUp} von ${total} Diensten erreichbar` : 'Lokal vorbereitet',
        hint: null,
      };
    }
    return { tone: 'warn', text: '', hint: null };
  });

  async function act(action: 'back' | 'stop' | 'connect' | 'restore') {
    busy = true;
    const done = { back: `${w.name} läuft wieder im Cluster`, stop: 'Lokaler Start beendet', connect: 'Wieder verbunden', restore: `${w.name} läuft wieder im Cluster` }[action];
    const ok = await attempt(async () => {
      if (action === 'back' && run) await api.localBack(run.id);
      else if (action === 'stop' && run) await api.localStop(run.id);
      else if (action === 'connect' && setupId) await api.localPrepare(setupId);
      else if (action === 'restore') await api.localRestore(ref);
      await loadLocalRuns();
    });
    if (ok) notify(done);
    busy = false;
    reload();
  }
</script>

<div class="gnote dbg" data-local={w.name}>
  <div class="row">
    <span class="dot {line.tone}"></span>
    <span class="grow ell" title={line.text}>{line.text}</span>
    {#if run?.redirect}
      {#if !locked && !run.redirect.returning_ms}
        <button class="btn sm" disabled={busy} onclick={() => act('back')}>Zurück in den Cluster</button>
      {/if}
    {:else if w.local && !locked}
      {#if w.local.user === ui.user && setupId}
        <button class="btn sm" disabled={busy} onclick={() => act('connect')}>Verbinden</button>
      {/if}
      <button class="btn sm" disabled={busy} onclick={() => act('restore')}>Zurückholen</button>
    {/if}
    {#if run}
      <button class="btn sm" disabled={busy} onclick={() => act('stop')}>Beenden</button>
    {/if}
  </div>
  {#if line.hint}<span class="faint">{line.hint}</span>{/if}
</div>
