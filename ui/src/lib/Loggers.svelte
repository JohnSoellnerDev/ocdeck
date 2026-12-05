<script lang="ts">
  // Log-Level eines Dienstes zur Laufzeit, über Spring Boot Actuator. Eine Änderung gilt in allen
  // bereiten Pods, bis sie neu starten. Gibt der Dienst /loggers nicht frei, holt ocdeck das auf
  // Wunsch nach; die Pods starten dafür neu.
  import { onMount } from 'svelte';
  import { api, type WorkloadRef } from './api';
  import { attempt, Busy, errorText, notify } from './feedback.svelte';
  import { KIND_LABEL } from './format';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import { isProtected } from './state.svelte';
  import type { LoggersReply } from './types';

  let { target, onclose }: { target: WorkloadRef; onclose: () => void } = $props();

  /** Mehr Zeilen auf einmal liest niemand; die Suche grenzt ein. */
  const LIMIT = 60;
  /** Welche Namen der Kern als Logger annimmt (`valid_logger` in src/actuator.rs). */
  const VALID = /^[A-Za-z0-9_.$-]{1,300}$/;
  /** So oft wird nach der Freigabe nachgesehen, ob ein neuer Pod bereit ist, und so lange. */
  const RESTART_POLL = 2000;
  const RESTART_WAIT = 180_000;

  /** Die letzte Antwort des Kerns; sie bleibt, wenn eine spätere Anfrage scheitert. */
  let reply = $state<LoggersReply | null>(null);
  /** Die letzte Anfrage ist gescheitert. */
  let failure = $state<string | null>(null);
  /** Bis dahin wird nachgesehen; gilt schon beim Öffnen, falls eine Freigabe gerade erst begonnen hat. */
  let pollUntil = Date.now() + RESTART_WAIT;
  /** Die Pods sind in der Zeit nicht bereit geworden. */
  let gaveUp = $state(false);
  let filter = $state('');
  const busy = new Busy();
  let search = $state<HTMLInputElement>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;

  const locked = $derived(isProtected(target.context));
  const loggers = $derived(reply?.state === 'ready' ? reply.loggers : []);

  async function load() {
    clearTimeout(timer);
    try {
      reply = await api.loggers(target);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
    // Nach der Freigabe starten die Pods neu, und der Actuator braucht einen Moment; bis dahin antwortet
    // er mit einem Fehler oder gar nicht.
    const waiting = !!reply?.exposed && (failure !== null || reply.state === 'starting' || reply.state === 'error');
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

  const set = (name: string, level: string | null) =>
    busy.run(async () => {
      await attempt(async () => {
        const r = await api.setLogger(target, name, level);
        if (r.failed.length > 0) notify(`${name}: in ${r.failed.length} von ${r.pods} Pods nicht gesetzt. ${r.failed[0].message}`, 'err');
        else notify(level ? `${name} auf ${level}` : `${name} zurückgesetzt`);
      });
      // Auch nach einem Fehler: Die Auswahl soll zeigen, was im Dienst wirklich gilt.
      await load();
    });

  const expose = () =>
    busy.run(async () => {
      if (await attempt(() => api.exposeLoggers(target))) {
        notify(`${target.name} startet mit freigegebenem /loggers neu`);
        pollUntil = Date.now() + RESTART_WAIT;
        gaveUp = false;
      }
      await load();
    });

  async function conceal() {
    if (await busy.run(() => api.concealLoggers(target), `${target.name} startet ohne Freigabe neu`)) onclose();
  }
</script>

<Modal {onclose}>
  <div class="logwin" role="dialog" aria-label="Log-Level von {target.name}" tabindex="-1">
    <header class="row">
      <h2 class="grow ell">Log-Level · {target.name}</h2>
      <button class="icon" aria-label="Schließen" onclick={onclose}><Icon name="x" /></button>
    </header>
    {#if failure}
      <div class="banner err">{failure}</div>
    {:else if !reply}
      <div class="mut">Suche den Actuator …</div>
    {:else if reply.state === 'error'}
      <div class="banner err">{reply.message}</div>
    {:else if reply.state === 'starting'}
      <div class="mut" data-phase="starting">
        {gaveUp ? 'Noch kein neuer Pod bereit. Die Pod-Liste zeigt, warum.' : 'Pods starten neu …'}
      </div>
    {:else if reply.state === 'hidden'}
      {#if reply.exposed}
        <div class="banner err">Trotz Freigabe antwortet /actuator/loggers nicht.</div>
      {:else}
        <div data-phase="hidden">Der Dienst gibt /actuator/loggers nicht frei.</div>
        {#if !locked}
          {#if reply.outside.length > 0}
            <div class="warn" data-outside>
              Über {reply.outside.join(', ')} wäre /actuator/loggers dann auch von außerhalb des Clusters erreichbar.
            </div>
          {/if}
          <div class="row">
            <button class="btn pri" disabled={busy.on} onclick={expose}>Freigeben und neu starten</button>
          </div>
          <div class="faint">
            Setzt MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE am {KIND_LABEL[target.kind]}, bis du die Freigabe beendest.
          </div>
        {/if}
      {/if}
    {:else}
      {@const { levels, pods } = reply}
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
              disabled={busy.on}
              aria-label="Level von {l.name}"
              onchange={(e) => set(l.name, e.currentTarget.value || null)}
            >
              {#if !l.configured}<option value="">{l.effective ?? '–'}</option>{/if}
              {#each levels as level (level)}<option value={level}>{level}</option>{/each}
            </select>
            {#if l.configured && l.name !== 'ROOT'}
              <button class="icon" aria-label="{l.name} zurücksetzen" title="Zurücksetzen" disabled={busy.on} onclick={() => set(l.name, null)}>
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
            <select class="in inherited" value="" disabled={busy.on} aria-label="Level von {fresh}" onchange={(e) => set(fresh, e.currentTarget.value)}>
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
    {#if reply?.exposed && !locked}
      <div class="row lgfoot">
        <span class="grow"></span>
        <button class="btn sm" disabled={busy.on} onclick={conceal}>Freigabe beenden</button>
      </div>
    {/if}
  </div>
</Modal>

<style>
  .logwin {
    display: flex;
    flex-direction: column;
    gap: 12px;
    width: min(560px, calc(100vw - 32px));
    max-height: 70vh;
    padding: 18px 20px;
    border-radius: 12px;
    background: var(--bg);
    box-shadow: var(--shadow);
  }
  .logwin h2 {
    margin: 0;
    font-size: 15px;
  }
  .logwin .banner {
    margin: 0;
  }
  .lglist {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: auto;
  }
  .lgrow {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 36px;
    border-bottom: 1px solid var(--line);
  }
  .lgrow select.in {
    width: 104px;
    height: 28px;
    padding: 0 6px;
  }
  .lgrow select.inherited {
    color: var(--fg2);
  }
  .lgrow .gap {
    width: 28px;
    flex: none;
  }
</style>
