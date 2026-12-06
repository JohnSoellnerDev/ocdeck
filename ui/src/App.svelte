<script lang="ts">
  import { onMount } from 'svelte';
  import CommandStrip from './lib/CommandStrip.svelte';
  import CurrentDialog from './lib/CurrentDialog.svelte';
  import Explorer from './lib/Explorer.svelte';
  import Icon from './lib/Icon.svelte';
  import ProfileEditor from './lib/ProfileEditor.svelte';
  import SettingsMenu from './lib/SettingsMenu.svelte';
  import Workspace from './lib/Workspace.svelte';
  import { newDraft } from './lib/draft';
  import { feedback } from './lib/feedback.svelte';
  import {
    activeCount,
    checkLogin,
    isProtected,
    profileRunning,
    profileTone,
    selectContext,
    selectProfile,
    signIn,
    signingIn,
    start,
    ui,
  } from './lib/state.svelte';

  onMount(() => void start());

  const selected = $derived(ui.profiles.find((p) => p.id === ui.selected) ?? null);
  const inExplorer = $derived(ui.view === 'explorer' && !ui.draft);
  const loginTone = $derived(ui.user ? 'ok' : ui.loginProblem ? 'err' : 'off');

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
          data-login={loginTone}
          title={ui.user ? `Angemeldet als ${ui.user}` : (ui.loginProblem?.title ?? 'Anmeldung wird geprüft')}
        >
          <span class="dot {loginTone}"></span>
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
    {#key ui.dialog}<CurrentDialog dialog={ui.dialog} />{/key}
  {/if}
{/if}

{#if feedback.toast}
  <div class="toast {feedback.toast.tone}" role="status">{feedback.toast.text}</div>
{/if}

<style>
  .shell {
    height: 100%;
    display: grid;
    grid-template-columns: 236px minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) auto;
  }
  .side {
    background: var(--side);
    border-right: 1px solid var(--line);
    padding: 14px 10px 10px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    overflow: auto;
  }
  .main {
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .center {
    max-width: 420px;
    margin: 22vh auto 0;
    padding: 0 24px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 0 2px 12px 8px;
    font-size: var(--fs-lg);
    font-weight: 650;
    letter-spacing: -0.01em;
  }
  .logo {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    border: 4px solid var(--accent);
  }
  .ctx {
    display: flex;
    align-items: center;
    gap: 9px;
    height: 32px;
    padding: 0 8px 0 10px;
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    background: var(--bg);
    color: var(--fg3);
  }
  .ctx:focus-within {
    border-color: var(--accent);
  }
  .ctx select {
    flex: 1;
    min-width: 0;
    height: 100%;
    padding: 0;
    border: 0;
    outline: 0;
    background: none;
    color: var(--fg);
    appearance: none;
    text-overflow: ellipsis;
    cursor: pointer;
  }
  .ctx option {
    background: var(--bg);
    color: var(--fg);
  }
  .side .label {
    padding: 16px 2px 4px 8px;
  }
  .credit {
    margin: 0;
    padding: 10px 8px 0;
    font-size: var(--fs-2xs);
    color: var(--fg3);
  }
  .main > .banner {
    margin: 12px 36px 0;
  }
  .toast {
    position: fixed;
    left: 50%;
    bottom: 46px;
    z-index: 60;
    max-width: min(560px, 90vw);
    padding: 7px 15px;
    border-radius: 99px;
    background: var(--fg);
    color: var(--bg);
    font-size: var(--fs-md);
    box-shadow: var(--shadow);
    transform: translateX(-50%);
  }
  .toast.err {
    border-radius: var(--r-2xl);
    background: var(--err);
    color: #fff;
  }
</style>
