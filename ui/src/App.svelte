<script lang="ts">
  import { onMount } from 'svelte';
  import CommandStrip from './lib/CommandStrip.svelte';
  import Explorer from './lib/Explorer.svelte';
  import Icon from './lib/Icon.svelte';
  import Palette from './lib/Palette.svelte';
  import ProfileEditor from './lib/ProfileEditor.svelte';
  import SettingsMenu from './lib/SettingsMenu.svelte';
  import Files from './lib/Files.svelte';
  import ImportProfile from './lib/ImportProfile.svelte';
  import LocalDialog from './lib/LocalDialog.svelte';
  import Loggers from './lib/Loggers.svelte';
  import Terminal from './lib/Terminal.svelte';
  import Workspace from './lib/Workspace.svelte';
  import { newDraft } from './lib/draft';
  import { feedback } from './lib/feedback.svelte';
  import {
    activeCount,
    checkLogin,
    closeDialog,
    isProtected,
    login as signIn,
    profileRunning,
    profileTone,
    selectContext,
    selectProfile,
    signingIn,
    start,
    ui,
  } from './lib/state.svelte';

  onMount(() => void start());

  const selected = $derived(ui.profiles.find((p) => p.id === ui.selected) ?? null);
  const inExplorer = $derived(ui.view === 'explorer' && !ui.draft);
  const login = $derived(ui.user ? 'ok' : ui.loginProblem ? 'err' : 'off');

  function onKey(e: KeyboardEvent) {
    if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== 'k') return;
    e.preventDefault();
    // Nicht über einem anderen Dialog: Die Schnellsuche träte an seine Stelle und schlösse ihn, die
    // Dateiansicht samt ungespeicherter Änderungen.
    if (!ui.dialog) ui.dialog = { kind: 'palette' };
    else if (ui.dialog.kind === 'palette') ui.dialog = null;
  }
</script>

<svelte:window onkeydown={onKey} />

{#if ui.tokenMissing}
  <main class="center">
    <h1>ocdeck</h1>
    <p class="mut">Bitte über den Start-Link öffnen, den ocdeck im Terminal ausgibt.</p>
  </main>
{:else if ui.fatal}
  <main class="center">
    <h1>ocdeck</h1>
    <p class="err">{ui.fatal}</p>
  </main>
{:else if ui.loaded}
  <div class="shell">
    <aside class="side">
      <div class="brand">
        <span class="logo"></span>ocdeck
        <span class="sp"></span>
        <SettingsMenu />
        <button class="icon" aria-label="Suchen" title="Suchen (⌘K)" onclick={() => (ui.dialog = { kind: 'palette' })}>
          <Icon name="search" />
        </button>
      </div>

      {#if ui.contexts.length === 0}
        <p class="note warn">Kein Cluster gefunden. Zuerst „oc login“ ausführen.</p>
      {:else}
        <label
          class="ctx"
          data-login={login}
          title={ui.user ? `Angemeldet als ${ui.user}` : (ui.loginProblem?.title ?? 'Anmeldung wird geprüft')}
        >
          <span class="dot {login}"></span>
          <select aria-label="Cluster" value={ui.context} onchange={(e) => selectContext(e.currentTarget.value)}>
            {#each ui.contexts as c (c.name)}
              <option value={c.name}>{c.name}</option>
            {/each}
          </select>
          {#if isProtected(ui.context)}<span class="lock" title="Schreibgeschützt"><Icon name="lock" size={13} /></span>{/if}
          <Icon name="chevron" size={14} />
        </label>
        {#if ui.loginProblem}
          <div class="note">
            <span class="err">{ui.loginProblem.title}</span>
            {#if ui.loginProblem.kind === 'unauthorized'}
              <button class="btn sm pri" disabled={signingIn.on} onclick={() => void signIn()}>
                {signingIn.on ? 'Warte auf den Browser …' : 'Anmelden'}
              </button>
            {:else if ui.loginProblem.detail}
              <span class="faint">{ui.loginProblem.detail}</span>
            {/if}
            <button class="lnk" disabled={ui.loginChecking} onclick={() => void checkLogin()}>
              <Icon name="refresh" size={13} />Erneut prüfen
            </button>
          </div>
        {/if}
      {/if}

      <div class="label">
        Profile
        <span class="sp"></span>
        <button class="icon" aria-label="Profil importieren" title="Profil importieren" onclick={() => (ui.dialog = { kind: 'import' })}>
          <Icon name="import" />
        </button>
        <button class="icon" aria-label="Neues Profil" title="Neues Profil" onclick={() => newDraft()}>
          <Icon name="plus" />
        </button>
      </div>
      {#each ui.profiles as p (p.id)}
        <button
          class="nav"
          data-profile={p.id}
          class:on={!ui.draft && ui.view === 'workspace' && p.id === ui.selected}
          onclick={() => selectProfile(p.id)}
        >
          <span class="dot {profileTone(p)}"></span>
          <span class="grow ell">{p.name}</span>
          {#if profileRunning(p)}<span class="count">{activeCount(p)}/{p.forwards.length}</span>{/if}
        </button>
      {/each}

      <span class="sp"></span>
      <button
        class="nav"
        class:on={inExplorer}
        onclick={() => {
          ui.draft = null;
          ui.view = 'explorer';
        }}
      >
        <Icon name="layers" />Cluster
      </button>
      <p class="credit" title="Veröffentlicht unter der MIT-Lizenz">ocdeck {ui.version} · © 2026 John Söllner</p>
    </aside>

    <section class="main">
      {#if !ui.connected}
        <div class="banner err">ocdeck antwortet nicht mehr.</div>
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
          <h1>Noch kein Profil</h1>
          <div class="row">
            <button class="btn pri" onclick={() => newDraft()}>Profil anlegen</button>
            <button class="btn" onclick={() => (ui.dialog = { kind: 'import' })}>Profil importieren</button>
            <button class="btn" onclick={() => (ui.view = 'explorer')}>Cluster durchsuchen</button>
          </div>
        </div>
      {/if}
    </section>

    <CommandStrip />
  </div>

  {#if ui.dialog}
    {@const d = ui.dialog}
    {@const close = () => closeDialog(d)}
    {#if d.kind === 'palette'}
      <Palette onclose={close} />
    {:else if d.kind === 'import'}
      <ImportProfile onclose={close} />
    {:else if d.kind === 'shell'}
      <Terminal session={d.session} onclose={close} />
    {:else if d.kind === 'files'}
      <Files session={d.session} onclose={close} />
    {:else if d.kind === 'loggers'}
      <Loggers target={d.target} onclose={close} />
    {:else if d.kind === 'local'}
      <LocalDialog target={d.target} onclose={close} />
    {/if}
  {/if}
{/if}

{#if feedback.toast}
  <div class="toast {feedback.toast.tone}" role="status">{feedback.toast.text}</div>
{/if}
