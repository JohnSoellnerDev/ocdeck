<script lang="ts">
  // Log-Level eines Dienstes zur Laufzeit, über Spring Boot Actuator. Eine Änderung gilt in allen
  // bereiten Pods, bis sie neu starten.
  import { onMount } from 'svelte';
  import { api, type WorkloadRef } from './api';
  import Icon from './Icon.svelte';
  import { describe, notify, ui } from './state.svelte';
  import type { LoggerInfo } from './types';

  let { target }: { target: WorkloadRef } = $props();

  /** Mehr Zeilen auf einmal liest niemand; die Suche grenzt ein. */
  const LIMIT = 60;
  const VALID = /^[A-Za-z0-9_.$-]{1,300}$/;

  let loggers = $state<LoggerInfo[]>([]);
  let levels = $state<string[]>([]);
  let pods = $state(0);
  let problem = $state<string | null>(null);
  let loading = $state(true);
  let filter = $state('');
  let busy = $state(false);
  let search = $state<HTMLInputElement>();

  const close = () => (ui.loggers = null);

  async function load() {
    try {
      const r = await api.loggers(target);
      loggers = r.loggers;
      levels = r.levels;
      pods = r.pods;
      problem = null;
    } catch (e) {
      problem = describe(e).title;
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void load().then(() => search?.focus());
  });

  // Ohne Suche: ROOT, die Gruppen und alles, was ausdrücklich gesetzt ist.
  const matches = $derived.by(() => {
    const f = filter.trim().toLowerCase();
    return f
      ? loggers.filter((l) => l.name.toLowerCase().includes(f))
      : loggers.filter((l) => l.name === 'ROOT' || l.group || l.configured !== null);
  });
  // Ein Paket, das es noch nicht als Logger gibt: Spring legt ihn beim Setzen an.
  const fresh = $derived.by(() => {
    const name = filter.trim();
    return VALID.test(name) && !loggers.some((l) => l.name === name) ? name : null;
  });

  async function set(name: string, level: string | null) {
    busy = true;
    try {
      const r = await api.setLogger(target, name, level);
      if (r.failed.length > 0) notify(`${name}: in ${r.failed.length} von ${r.pods} Pods nicht gesetzt. ${r.failed[0].message}`, 'err');
      else notify(level ? `${name} auf ${level}` : `${name} zurückgesetzt`);
    } catch (e) {
      notify(describe(e).title, 'err');
    }
    // Auch nach einem Fehler: Die Auswahl soll zeigen, was im Dienst wirklich gilt.
    await load();
    busy = false;
  }
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && close()} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={(e) => e.target === e.currentTarget && close()}>
  <div class="logwin" role="dialog" aria-label="Log-Level von {target.name}">
    <header class="row">
      <h2 class="grow ell">Log-Level · {target.name}</h2>
      <button class="icon" aria-label="Schließen" onclick={close}><Icon name="x" /></button>
    </header>
    {#if loading}
      <div class="mut">Suche den Actuator …</div>
    {:else if problem}
      <div class="banner err">{problem}</div>
    {:else}
      <input class="in" bind:this={search} bind:value={filter} placeholder="Logger oder Paket" aria-label="Logger suchen" />
      <div class="lglist">
        {#each matches.slice(0, LIMIT) as l (`${l.group}:${l.name}`)}
          <div class="lgrow" data-logger={l.name}>
            <code class="grow ell" title={l.name}>{l.name}</code>
            {#if l.group}<span class="faint">Gruppe</span>{/if}
            <select
              class="in"
              class:inherited={!l.configured}
              value={l.configured ?? ''}
              disabled={busy}
              aria-label="Level von {l.name}"
              onchange={(e) => set(l.name, e.currentTarget.value || null)}
            >
              {#if !l.configured}<option value="">{l.effective ?? '–'}</option>{/if}
              {#each levels as level (level)}<option value={level}>{level}</option>{/each}
            </select>
            {#if l.configured && l.name !== 'ROOT'}
              <button class="icon" aria-label="{l.name} zurücksetzen" title="Zurücksetzen" disabled={busy} onclick={() => set(l.name, null)}>
                <Icon name="x" size={13} />
              </button>
            {:else}
              <span class="gap"></span>
            {/if}
          </div>
        {/each}
        {#if fresh}
          <div class="lgrow" data-logger={fresh}>
            <code class="grow ell" title={fresh}>{fresh}</code>
            <select class="in inherited" value="" disabled={busy} aria-label="Level von {fresh}" onchange={(e) => set(fresh!, e.currentTarget.value)}>
              <option value="" disabled>Level</option>
              {#each levels as level (level)}<option value={level}>{level}</option>{/each}
            </select>
            <span class="gap"></span>
          </div>
        {/if}
        {#if matches.length > LIMIT}
          <div class="faint">{matches.length - LIMIT} weitere, Suche eingrenzen</div>
        {/if}
      </div>
      <div class="faint">
        {pods === 1 ? 'Gilt bis zum nächsten Neustart des Pods.' : `Gilt in allen ${pods} Pods bis zu ihrem nächsten Neustart.`}
      </div>
    {/if}
  </div>
</div>
