<script lang="ts">
  // Ein Profil: seine Forwards mit Schalter und Zustand, darunter der Block für die application.properties.
  import { inApp } from './api';
  import { duplicateProfile, editProfile, emptyForward } from './draft';
  import { dismiss } from './dismiss';
  import { attempt, Busy, copyText } from './feedback.svelte';
  import { forwardLabel, STATE_LABEL, STATE_TONE } from './format';
  import Icon from './Icon.svelte';
  import {
    copyProperties,
    deleteProfile,
    forwardOn,
    forwardState,
    openExternal,
    profileRunning,
    saveProfileFile,
    shareProfile,
    toggleForward,
    toggleProfile,
    ui,
    writeProperties,
  } from './state.svelte';
  import type { Profile } from './types';

  let { profile }: { profile: Profile } = $props();

  const busy = new Busy();
  let menu = $state(false);
  let confirmDelete = $state(false);

  const running = $derived(profileRunning(profile));
  const contextKnown = $derived(ui.contexts.some((c) => c.name === profile.context));

  // Nur bei Ports, hinter denen üblicherweise HTTP läuft, lohnt ein Link in den Browser.
  const HTTP_PORTS = new Set([80, 443, 3000, 4200, 5000, 8443, 9000, 9090]);
  const looksHttp = (port: number) => HTTP_PORTS.has(port) || (port >= 8000 && port <= 8099);

  function closeMenu() {
    menu = false;
    confirmDelete = false;
  }
</script>

<div class="page">
  <header class="top">
    <div class="grow">
      <h1 class="ell">{profile.name}</h1>
      <div class="sub ell">{profile.namespace} · {profile.context}</div>
    </div>
    <button
      class="btn"
      class:pri={!running}
      disabled={busy.on || profile.forwards.length === 0}
      onclick={() => busy.run(() => toggleProfile(profile))}
    >
      {running ? 'Stoppen' : 'Starten'}
    </button>
    <div class="menuwrap" {@attach menu && dismiss(closeMenu)}>
      <button class="icon" aria-label="Mehr" aria-expanded={menu} onclick={() => (menu ? closeMenu() : (menu = true))}>
        <Icon name="more" />
      </button>
      {#if menu}
        <div class="menu" role="menu">
          <button role="menuitem" onclick={() => editProfile(profile)}><Icon name="pencil" />Bearbeiten</button>
          <button role="menuitem" onclick={() => duplicateProfile(profile)}><Icon name="copy" />Duplizieren</button>
          <button
            role="menuitem"
            title="Kopiert eine Zeile für den Chat; der Empfänger importiert sie über die Seitenleiste."
            onclick={() => {
              closeMenu();
              void attempt(() => shareProfile(profile));
            }}><Icon name="share" />Teilen</button
          >
          <!-- Die Fenster-Hülle speichert keine Downloads. -->
          {#if !inApp}
            <button
              role="menuitem"
              onclick={() => {
                closeMenu();
                void attempt(async () => saveProfileFile(profile));
              }}><Icon name="down" />Als Datei speichern</button
            >
          {/if}
          {#if confirmDelete}
            <button role="menuitem" class="danger" disabled={busy.on} onclick={() => busy.run(() => deleteProfile(profile.id))}>
              <Icon name="trash" />Wirklich löschen?
            </button>
          {:else}
            <button role="menuitem" class="danger" onclick={() => (confirmDelete = true)}>
              <Icon name="trash" />Löschen
            </button>
          {/if}
        </div>
      {/if}
    </div>
  </header>

  {#if !contextKnown}
    <div class="banner warn">Der Cluster „{profile.context}“ fehlt in deiner kubeconfig.</div>
  {/if}

  <div class="list">
    {#each profile.forwards as f (f.id)}
      {@const status = forwardState(profile.id, f.id)}
      {@const state = status?.state ?? 'stopped'}
      {@const on = forwardOn(profile.id, f.id)}
      {@const [kind, name] = f.target.split('/')}
      {@const label = forwardLabel(f)}
      <div class="fwd" data-forward={label} data-restarts={status?.restarts ?? 0}>
        <span
          class="dot {STATE_TONE[state]}"
          data-state={state}
          data-pod={status?.pod ?? ''}
          title={status?.pod ? `${STATE_LABEL[state]} · ${status.pod}` : STATE_LABEL[state]}
        ></span>
        {#if f.host}
          <code class="target ell" title="{label} über {f.target}">{f.host}<span class="faint">:{f.remote_port} über {f.target}</span></code>
        {:else}
          <code class="target ell"><span class="faint">{kind}/</span>{name}<span class="faint">:{f.remote_port}</span></code>
        {/if}
        <span class="faint"><Icon name="arrow" size={14} /></span>
        <span class="local">
          <button class="addr" title="Adresse kopieren" onclick={() => copyText(`localhost:${f.local_port}`)}>
            localhost:{f.local_port}
          </button>
          {#if looksHttp(f.remote_port)}
            <a
              class="icon ghost"
              href="http://localhost:{f.local_port}"
              target="_blank"
              rel="noopener noreferrer"
              aria-label="Im Browser öffnen"
              title="Im Browser öffnen"
              onclick={(e) => openExternal(e, `http://localhost:${f.local_port}`)}
            >
              <Icon name="external" size={14} />
            </a>
          {/if}
        </span>
        <span class="state ell {STATE_TONE[state]}">{state === 'active' || state === 'stopped' ? '' : STATE_LABEL[state]}</span>
        <button
          class="switch"
          role="switch"
          aria-checked={on}
          aria-label="{label} {on ? 'stoppen' : 'starten'}"
          onclick={() => attempt(() => toggleForward(profile, f))}
        >
          <span></span>
        </button>
        {#if status?.detail && state !== 'stopped'}
          <div class="detail" class:warn={state === 'active'}>{status.detail}</div>
        {/if}
      </div>
    {/each}
    <button class="addrow" onclick={() => editProfile(profile, [emptyForward()])}>
      <Icon name="plus" size={14} />Forward
    </button>
  </div>

  {#if profile.properties}
    <section class="props">
      <div class="row">
        <span class="label">application.properties</span>
        {#if profile.properties_file}
          <code class="faint grow ell" title={profile.properties_file}>{profile.properties_file}</code>
          <button class="lnk" onclick={() => writeProperties(profile)}><Icon name="down" size={13} />Schreiben</button>
        {:else}
          <span class="sp"></span>
        {/if}
        <button class="lnk" onclick={() => copyProperties(profile)}><Icon name="copy" size={13} />Kopieren</button>
      </div>
      <pre class="code">{profile.properties}</pre>
    </section>
  {/if}
</div>

<style>
  /* Forwards eines Profils: ein gemeinsames Raster, damit die Spalten aller Zeilen fluchten */
  .list {
    display: grid;
    grid-template-columns: 7px minmax(0, max-content) 14px max-content minmax(0, 1fr) 30px;
    column-gap: 10px;
    border-top: 1px solid var(--line);
  }
  .fwd {
    display: grid;
    grid-column: 1 / -1;
    grid-template-columns: subgrid;
    align-items: center;
    row-gap: 4px;
    min-height: 46px;
    padding: 9px 2px;
    border-bottom: 1px solid var(--line);
  }
  .local {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .addr {
    margin: 0 -6px;
    padding: 3px 6px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    font-family: var(--mono);
    font-size: var(--fs-sm);
  }
  .addr:hover {
    background: var(--hover);
  }
  .ghost {
    opacity: 0;
  }
  .fwd:hover .ghost,
  .ghost:focus-visible {
    opacity: 1;
  }
  .state {
    font-size: var(--fs-sm);
    text-align: right;
  }
  .props {
    margin-top: 26px;
  }
  .props .row {
    margin-bottom: 8px;
  }
</style>
