<script lang="ts">
  import { onMount } from 'svelte';
  import CommandStrip from './lib/CommandStrip.svelte';
  import Explorer from './lib/Explorer.svelte';
  import ProfileEditor from './lib/ProfileEditor.svelte';
  import Workspace from './lib/Workspace.svelte';
  import { checkLogin, newDraft, profileTone, selectContext, selectProfile, start, ui } from './lib/state.svelte';

  onMount(() => void start());

  const selected = $derived(ui.profiles.find((p) => p.id === ui.selected) ?? null);
</script>

{#if ui.tokenMissing}
  <main class="center">
    <h1>ocdeck</h1>
    <p>Diese Seite braucht den Start-Link. ocdeck zeigt ihn beim Start im Terminal an:</p>
    <p><code>http://127.0.0.1:4780/#t=…</code></p>
  </main>
{:else if ui.fatal}
  <main class="center">
    <h1>ocdeck</h1>
    <p class="err">{ui.fatal}</p>
  </main>
{:else if !ui.loaded}
  <main class="center"><p class="mut">Lädt …</p></main>
{:else}
  <div class="shell">
    <aside class="side">
      <div class="brand">ocdeck</div>
      {#if ui.contexts.length === 0}
        <p class="sm warn">Keine Cluster in deiner kubeconfig. Zuerst im Terminal „oc login“ ausführen.</p>
      {:else}
        <select
          class="in"
          aria-label="Cluster-Kontext"
          value={ui.context}
          onchange={(e) => selectContext(e.currentTarget.value)}
        >
          {#each ui.contexts as c (c.name)}
            <option value={c.name}>{c.name}</option>
          {/each}
        </select>
        <div class="login sm">
          {#if ui.loginChecking && !ui.user && !ui.loginProblem}
            <span class="mut">prüfe Anmeldung …</span>
          {:else if ui.user}
            <span class="ok">● angemeldet als {ui.user}</span>
          {:else if ui.loginProblem}
            <span class="err">● {ui.loginProblem.title}</span>
            {#if ui.loginProblem.detail}<span class="mut">{ui.loginProblem.detail}</span>{/if}
            <button class="lnk" onclick={() => void checkLogin()}>Erneut prüfen</button>
          {/if}
        </div>
      {/if}

      <div class="h">Arbeitsplätze</div>
      {#each ui.profiles as p (p.id)}
        <button
          class="it"
          class:on={!ui.draft && ui.view === 'workspace' && p.id === ui.selected}
          onclick={() => selectProfile(p.id)}
        >
          <span class="dot {profileTone(p)}"></span>
          <span class="grow">{p.name}</span>
          <small>{p.namespace}</small>
        </button>
      {/each}
      <button class="it mut" onclick={() => newDraft()}>+ Neuer Arbeitsplatz</button>

      <span class="sp"></span>
      <button
        class="btn"
        class:on={ui.view === 'explorer' && !ui.draft}
        onclick={() => {
          ui.draft = null;
          ui.view = ui.view === 'explorer' ? 'workspace' : 'explorer';
        }}
      >
        {ui.view === 'explorer' && !ui.draft ? 'Zurück zum Arbeitsplatz' : 'Cluster durchsuchen'}
      </button>
    </aside>

    <section class="main">
      {#if !ui.connected}
        <div class="banner err">Keine Verbindung zu ocdeck. Läuft das Programm noch?</div>
      {/if}
      {#if ui.draft}
        <ProfileEditor />
      {:else if ui.view === 'explorer'}
        <Explorer />
      {:else if selected}
        {#key selected.id}
          <Workspace profile={selected} />
        {/key}
      {:else}
        <div class="empty">
          <h2>Noch kein Arbeitsplatz</h2>
          <p class="mut">
            Ein Arbeitsplatz bündelt die Port-Forwards für einen Testlauf. Lege einen an oder suche im Cluster nach
            einem Service und mache daraus einen Forward.
          </p>
          <div class="row">
            <button class="btn pri" onclick={() => newDraft()}>Arbeitsplatz anlegen</button>
            <button class="btn" onclick={() => (ui.view = 'explorer')}>Cluster durchsuchen</button>
          </div>
        </div>
      {/if}
    </section>

    <CommandStrip />
  </div>
{/if}
