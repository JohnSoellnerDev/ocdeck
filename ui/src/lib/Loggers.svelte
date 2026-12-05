<script lang="ts">
  // Log-Level eines Dienstes zur Laufzeit, über Spring Boot Actuator. Eine Änderung gilt in allen
  // bereiten Pods, bis sie neu starten. Gibt der Dienst /loggers nicht frei, holt ocdeck das auf
  // Wunsch nach; die Pods starten dafür neu.
  import { onMount } from 'svelte';
  import { api, type WorkloadRef } from './api';
  import Icon from './Icon.svelte';
  import { describe, isProtected, KIND_LABEL, notify, ui } from './state.svelte';
  import type { LoggerInfo } from './types';

  let { target }: { target: WorkloadRef } = $props();

  /** Mehr Zeilen auf einmal liest niemand; die Suche grenzt ein. */
  const LIMIT = 60;
  /** Welche Namen der Kern als Logger annimmt (`valid_logger` in src/actuator.rs). */
  const VALID = /^[A-Za-z0-9_.$-]{1,300}$/;
  /** So oft wird nach der Freigabe nachgesehen, ob ein neuer Pod bereit ist, und so lange. */
  const RESTART_POLL = 2000;
  const RESTART_WAIT = 180_000;

  let loggers = $state<LoggerInfo[]>([]);
  let levels = $state<string[]>([]);
  let pods = $state(0);
  let phase = $state<'loading' | 'ready' | 'hidden' | 'starting' | 'error'>('loading');
  /** ocdeck hat /loggers freigegeben. */
  let exposed = $state(false);
  let problem = $state<string | null>(null);
  /** Routes und Ingresses, über die /loggers nach der Freigabe von außen erreichbar wäre. */
  let outside = $state<string[]>([]);
  /** Bis dahin wird nachgesehen; gilt schon beim Öffnen, falls eine Freigabe gerade erst begonnen hat. */
  let pollUntil = Date.now() + RESTART_WAIT;
  /** Die Pods sind in der Zeit nicht bereit geworden. */
  let gaveUp = $state(false);
  let filter = $state('');
  let busy = $state(false);
  let search = $state<HTMLInputElement>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;

  const locked = $derived(isProtected(target.context));
  const close = () => (ui.loggers = null);

  async function load() {
    clearTimeout(timer);
    try {
      const r = await api.loggers(target);
      exposed = r.exposed;
      problem = null;
      if (r.state === 'ready') {
        loggers = r.loggers;
        levels = r.levels;
        pods = r.pods;
      } else if (r.state === 'hidden') {
        outside = r.outside;
      } else if (r.state === 'error') {
        problem = r.message;
      }
      phase = r.state;
    } catch (e) {
      problem = describe(e).title;
      phase = 'error';
    }
    // Nach der Freigabe starten die Pods neu, und der Actuator braucht einen Moment.
    const waiting = phase === 'starting' || (phase === 'error' && exposed);
    if (waiting && !closed) {
      if (Date.now() < pollUntil) timer = setTimeout(() => void load(), RESTART_POLL);
      else gaveUp = true;
    }
  }

  onMount(() => {
    void load().then(() => search?.focus());
    return () => {
      closed = true;
      clearTimeout(timer);
    };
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

  async function expose() {
    busy = true;
    try {
      await api.exposeLoggers(target);
      notify(`${target.name} startet mit freigegebenem /loggers neu`);
      pollUntil = Date.now() + RESTART_WAIT;
      gaveUp = false;
    } catch (e) {
      notify(describe(e).title, 'err');
    }
    await load();
    busy = false;
  }

  async function conceal() {
    busy = true;
    try {
      await api.concealLoggers(target);
      notify(`${target.name} startet ohne Freigabe neu`);
      close();
    } catch (e) {
      notify(describe(e).title, 'err');
    }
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
    {#if phase === 'loading'}
      <div class="mut">Suche den Actuator …</div>
    {:else if phase === 'error'}
      <div class="banner err">{problem}</div>
    {:else if phase === 'starting'}
      <div class="mut" data-phase="starting">
        {gaveUp ? 'Noch kein neuer Pod bereit. Die Pod-Liste zeigt, warum.' : 'Pods starten neu …'}
      </div>
    {:else if phase === 'hidden'}
      {#if exposed}
        <div class="banner err">Trotz Freigabe antwortet /actuator/loggers nicht.</div>
      {:else}
        <div data-phase="hidden">Der Dienst gibt /actuator/loggers nicht frei.</div>
        {#if !locked}
          {#if outside.length > 0}
            <div class="warn" data-outside>
              Über {outside.join(', ')} wäre /actuator/loggers dann auch von außerhalb des Clusters erreichbar.
            </div>
          {/if}
          <div class="row">
            <button class="btn pri" disabled={busy} onclick={expose}>Freigeben und neu starten</button>
          </div>
          <div class="faint">
            Setzt MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE am {KIND_LABEL[target.kind]}, bis du die Freigabe beendest.
          </div>
        {/if}
      {/if}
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
            <select class="in inherited" value="" disabled={busy} aria-label="Level von {fresh}" onchange={(e) => set(fresh, e.currentTarget.value)}>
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
    {#if exposed && !locked && phase !== 'loading'}
      <div class="row lgfoot">
        <span class="grow"></span>
        <button class="btn sm" disabled={busy} onclick={conceal}>Freigabe beenden</button>
      </div>
    {/if}
  </div>
</div>
