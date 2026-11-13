<script lang="ts">
  // Ein Arbeitsplatz: seine Forwards mit Zustand und der Block für die application.properties.
  import {
    STATE_LABEL,
    STATE_TONE,
    deleteProfile,
    describe,
    duplicateProfile,
    editProfile,
    forwardState,
    profileRunning,
    startProfile,
    stopProfile,
    ui,
  } from './state.svelte';
  import type { Profile } from './types';

  let { profile }: { profile: Profile } = $props();

  let busy = $state(false);
  let problem = $state<string | null>(null);
  let copied = $state(false);
  let confirmDelete = $state(false);

  const running = $derived(profileRunning(profile));
  const contextKnown = $derived(ui.contexts.some((c) => c.name === profile.context));

  async function run(action: () => Promise<unknown>) {
    busy = true;
    problem = null;
    try {
      await action();
    } catch (e) {
      const p = describe(e);
      problem = p.detail ? `${p.title}. ${p.detail}` : p.title;
    } finally {
      busy = false;
    }
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(profile.properties);
      copied = true;
      setTimeout(() => (copied = false), 1500);
    } catch {
      problem = 'Kopieren wurde vom Browser abgelehnt. Bitte den Text von Hand markieren.';
    }
  }
</script>

<div class="row head">
  <b class="ttl">{profile.name}</b>
  <span class="mut sm">{profile.namespace} auf {profile.context}</span>
  <span class="sp"></span>
  <button class="btn" onclick={() => editProfile(profile)}>Bearbeiten</button>
  <button class="btn" onclick={() => duplicateProfile(profile)}>Duplizieren</button>
  {#if running}
    <button class="btn big" disabled={busy} onclick={() => run(() => stopProfile(profile.id))}>Alle stoppen</button>
  {:else}
    <button
      class="btn big pri"
      disabled={busy || profile.forwards.length === 0}
      onclick={() => run(() => startProfile(profile.id))}
    >
      Alle starten
    </button>
  {/if}
</div>

<div class="pane">
  {#if !contextKnown}
    <div class="banner warn">
      Der Kontext „{profile.context}“ steht nicht (mehr) in deiner kubeconfig. Bitte das Profil bearbeiten oder mit
      „oc login“ neu anmelden.
    </div>
  {/if}
  {#if problem}<div class="banner err">{problem}</div>{/if}

  <div class="card">
    <div class="h">Forwards</div>
    {#if profile.forwards.length === 0}
      <p class="mut">Noch keine Forwards. Über „Bearbeiten“ fügst du welche hinzu.</p>
    {/if}
    {#each profile.forwards as f (f.id)}
      {@const status = forwardState(profile.id, f.id)}
      {@const state = status?.state ?? 'stopped'}
      <div class="fw" data-forward={f.target}>
        <code>{f.target}:{f.remote_port}</code>
        <span class="mut">→</span>
        <code>localhost:{f.local_port}</code>
        <span class="bdg {STATE_TONE[state]}" data-state={state}>{STATE_LABEL[state]}</span>
        {#if status && status.restarts > 0 && state !== 'stopped'}
          <span class="mut sm">{status.restarts}× neu aufgebaut</span>
        {/if}
        {#if status?.detail && state !== 'stopped'}
          <div class="detail sm {state === 'active' ? 'warn' : 'mut'}">{status.detail}</div>
        {/if}
      </div>
    {/each}
  </div>

  {#if profile.properties}
    <div class="card">
      <div class="row">
        <div class="h">Für application.properties</div>
        <span class="sp"></span>
        <button class="lnk" onclick={copy}>{copied ? 'Kopiert' : 'Kopieren'}</button>
      </div>
      <pre class="code">{profile.properties}</pre>
    </div>
  {/if}

  <div class="row">
    <span class="sp"></span>
    {#if confirmDelete}
      <span class="sm">„{profile.name}“ wirklich löschen?</span>
      <button class="btn danger" disabled={busy} onclick={() => run(() => deleteProfile(profile.id))}>Löschen</button>
      <button class="btn" onclick={() => (confirmDelete = false)}>Abbrechen</button>
    {:else}
      <button class="lnk mut" onclick={() => (confirmDelete = true)}>Arbeitsplatz löschen</button>
    {/if}
  </div>
</div>
