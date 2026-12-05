<script lang="ts">
  // Einen Dienst auf dem eigenen Rechner starten, mit der Konfiguration aus dem Cluster. Zeigt, was
  // ocdeck übernimmt, und richtet die Run-Konfiguration in IntelliJ ein. Auf Wunsch gehen danach
  // die Anfragen aus dem Cluster an die App auf dem Rechner. Erklärungen stehen hinter ⓘ.
  import { onMount } from 'svelte';
  import { api, type WorkloadRef } from './api';
  import { Busy, copyText, errorText, notify } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import { Newest } from './latest';
  import LocalVars, { type VarFilter } from './LocalVars.svelte';
  import Modal from './Modal.svelte';
  import { loadLocalRuns, ui } from './state.svelte';
  import type { LocalLink, LocalPreview, LocalProject, LocalSetupResult } from './types';

  let { target, onclose }: { target: WorkloadRef; onclose: () => void } = $props();

  let preview = $state<LocalPreview | null>(null);
  let problem = $state<string | null>(null);
  let project = $state('');
  let found = $state<LocalProject | null>(null);
  let projectProblem = $state<string | null>(null);
  let intercept = $state(false);
  /** Port auf dem Rechner je Port der App im Pod. */
  let ports = $state<Record<string, number>>({});
  const busy = new Busy();
  let result = $state<LocalSetupResult | null>(null);
  /** Der aufgeklappte Teil von „Übernommen aus dem Cluster“. */
  let tab = $state<'vars' | 'links' | 'files' | 'notes' | null>(null);
  let varFilter = $state<VarFilter>('all');
  /** Eingerichtet für IntelliJ (sonst gleich vorbereitet, ohne IDE). */
  let viaIde = $state(true);
  // Es zählt nur die Antwort auf die letzte Eingabe.
  const previewRequest = new Newest();
  const projectRequest = new Newest();

  /** Zum Vergleich von Ordner- und Dienstnamen: `Payment_API` passt zu `payment-api`. */
  const simple = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');
  /** Nur die Ports, die lokal anders liegen. */
  const moved = $derived(Object.fromEntries(Object.entries(ports).filter(([p, l]) => Number(p) !== l)));
  const otherUser = $derived(preview?.redirected && preview.redirected.user !== ui.user ? preview.redirected.user : null);
  const canIntercept = $derived(!!preview && !preview.protected && !preview.debug && !otherUser);
  const appPorts = $derived(preview?.ports ?? []);
  const changedVars = $derived(preview?.vars.filter((v) => v.changed).length ?? 0);
  /** Hinweise, die zu keiner Variablen und keiner Datei gehören. */
  const looseNotes = $derived(
    preview?.notes.filter((n) => !preview!.vars.some((v) => v.name === n.about) && !preview!.files.some((f) => f.pod_path === n.about)) ?? [],
  );
  const shortClass = (c: string) => c.split('.').pop() ?? c;

  /** Variablen: alle, oder nur was nicht übernommen wird. Ein zweiter Klick klappt wieder zu. */
  function toggleVars(skippedOnly: boolean) {
    const showing = tab === 'vars' && (varFilter === 'skipped') === skippedOnly;
    tab = showing ? null : 'vars';
    if (!showing) varFilter = skippedOnly ? 'skipped' : 'all';
  }
  const toggle = (which: 'links' | 'files' | 'notes') => (tab = tab === which ? null : which);

  /** Namen, die die App für einen Dienst behält (Kafka). */
  const keptNames = (l: LocalLink) => (preview?.hosts ?? []).filter((h) => h.link.local_port === l.local_port).map((h) => h.host);

  /** Variablen, die einen Dienst erreichen: über seinen Forward oder mit seinem Namen (Kafka). */
  function usedBy(l: LocalLink): string[] {
    const names = keptNames(l);
    return (preview?.vars ?? [])
      .filter(
        (v) =>
          !v.secret &&
          (v.value.includes(`localhost:${l.local_port}`) || v.value.trim() === String(l.local_port) || names.some((n) => v.value.toLowerCase().includes(n))),
      )
      .map((v) => v.name);
  }

  /** Die Vorschau holen; beim ersten Mal übernimmt sie auch, was schon eingerichtet ist. */
  function load(delay: number, first = false) {
    previewRequest.run(
      () => api.localPreview(target, moved),
      (p) => {
        preview = p;
        problem = null;
        if (!first) return;
        ports = Object.fromEntries(p.ports.map((x) => [String(x.port), x.local]));
        intercept = p.setup?.intercept ?? false;
        project = p.setup?.project || p.projects.find((dir) => simple(dir.split('/').pop() ?? '') === simple(target.name)) || '';
        if (project) checkProject();
      },
      { fail: (e) => (problem = errorText(e)), delay },
    );
  }

  function checkProject() {
    projectRequest.cancel();
    found = null;
    projectProblem = null;
    const path = project.trim();
    if (!path) return;
    // Beim Tippen kurz warten, damit nicht jeder Buchstabe eine Anfrage wird.
    projectRequest.run(
      () => api.localProject(path, target.name),
      (f) => (found = f),
      { fail: (e) => (projectProblem = errorText(e)), delay: 350 },
    );
  }

  function setPort(port: number, value: string) {
    const n = Number(value);
    if (!Number.isInteger(n) || n < 1 || n > 65535) return;
    ports[String(port)] = n;
    // Erst wenn das Tippen kurz ruht; sonst fragte jede Ziffer an.
    load(500);
  }

  async function setup(withIde: boolean) {
    viaIde = withIde;
    await busy.run(async () => {
      // Ohne IntelliJ bleibt eine schon eingerichtete Run-Konfiguration bestehen.
      const kept = preview?.setup;
      const done = await api.localSetup(target, {
        project: withIde ? project.trim() : (kept?.project ?? ''),
        main_class: withIde ? (found?.main_class ?? '') : (kept?.main_class ?? ''),
        module: withIde ? (found?.module ?? '') : (kept?.module ?? ''),
        intercept: intercept && canIntercept,
        ports: moved,
      });
      result = done;
      await loadLocalRuns();
      if (!withIde) {
        await api.localPrepare(done.id);
        await loadLocalRuns();
        notify(`${target.name}: Forwards offen${done.setup.intercept ? ', Umleitung startet' : ''}`);
      }
    });
  }

  async function remove() {
    if (!preview?.setup) return;
    const { id } = preview;
    const removed = await busy.run(async () => {
      await api.localRemove(id);
      await loadLocalRuns();
    }, `Lokaler Start von ${target.name} entfernt`);
    if (removed) onclose();
  }

  onMount(() => {
    load(0, true);
    return () => {
      previewRequest.cancel();
      projectRequest.cancel();
    };
  });
</script>

{#snippet envFile(path: string)}
  <div class="lsenv">
    <span class="faint">Env-Datei</span>
    <code class="grow ell" title={path}>{path}</code>
    <button class="icon" aria-label="Pfad der Env-Datei kopieren" onclick={() => copyText(path, 'Pfad kopiert')}><Icon name="copy" size={14} /></button>
  </div>
{/snippet}

<Modal {onclose}>
  <div class="localwin" role="dialog" aria-label="{target.name} lokal starten" tabindex="-1">
    <header class="row">
      <h2 class="grow ell">{target.name} lokal starten</h2>
      <button class="icon" aria-label="Schließen" onclick={onclose}><Icon name="x" /></button>
    </header>

    {#if problem}
      <div class="banner err">{problem}</div>
    {:else if !preview}
      <div class="mut">Lese die Konfiguration aus dem Cluster …</div>
    {:else if result}
      <div class="lsdone" data-local-done>
        <div class="lsdonehead">
          <span class="lsok"><Icon name="check" size={17} /></span>
          <b>{viaIde && result.written.length > 0 ? 'Eingerichtet' : 'Gestartet'}</b>
          <Info label="Was ocdeck eingerichtet hat">
            {#if viaIde && result.written.length > 0}
              <p>Im Projekt liegen jetzt:</p>
              <ul class="lslist">
                {#each result.written as file (file)}<li><code>{file}</code></li>{/each}
              </ul>
              <p>Git sieht sie nicht (über <code>.git/info/exclude</code>). Braucht IntelliJ 2023.3 oder neuer; taucht die Konfiguration nicht auf: File › Reload All from Disk.</p>
            {:else}
              <p>Die Env-Datei enthält alle Variablen für deine App. Nur du kannst sie lesen; Werte aus Secrets stehen darin im Klartext.</p>
            {/if}
          </Info>
        </div>
        {#if viaIde && result.written.length > 0}
          <ol class="lssteps">
            <li><span>1</span>In IntelliJ <code>{result.run_config}</code> wählen</li>
            <li>
              <span>2</span>Run oder Debug drücken. ocdeck holt vorher die Werte und öffnet die Forwards{result.setup.intercept
                ? ', danach gehen die Anfragen aus dem Cluster an deine App'
                : ''}.
            </li>
          </ol>
        {:else}
          <ol class="lssteps">
            <li><span>1</span>Die Forwards sind offen{result.setup.intercept ? ', die Umleitung startet' : ''}.</li>
            <li><span>2</span>Starte deine App mit den Werten aus der Env-Datei.</li>
          </ol>
        {/if}
        {@render envFile(result.env_file)}
      </div>
      <div class="row lgfoot">
        <span class="grow"></span>
        <button class="btn sm pri" onclick={onclose}>Fertig</button>
      </div>
    {:else}
      {#if otherUser}
        <div class="banner warn" data-other-user>Der Dienst läuft gerade lokal bei {otherUser}.</div>
      {/if}

      <section class="lssec">
        <div class="lshead">
          <h3>Übernommen aus dem Cluster</h3>
          <Info label="Was ocdeck übernimmt">
            Die Konfiguration des Pods: Variablen, ConfigMaps, Secrets und eingebundene Dateien. Adressen anderer Dienste zeigen
            auf Forwards nach <code>localhost</code>, Pfade auf Kopien der Dateien. Werte aus Secrets sind hier verdeckt; in der
            Env-Datei stehen sie im Klartext, nur für dich lesbar.
          </Info>
        </div>
        <div class="lstabs">
          <button
            class="lstab"
            class:on={tab === 'vars' && varFilter !== 'skipped'}
            aria-expanded={tab === 'vars' && varFilter !== 'skipped'}
            onclick={() => toggleVars(false)}
          >
            <Icon name="list" size={14} /><b>{preview.vars.length}</b> Variablen
            {#if changedVars}<span class="lsbadge acc">{changedVars} angepasst</span>{/if}
          </button>
          {#if preview.links.length > 0}
            <button class="lstab" class:on={tab === 'links'} aria-expanded={tab === 'links'} onclick={() => toggle('links')}>
              <Icon name="link" size={14} /><b>{preview.links.length}</b>
              {preview.links.length === 1 ? 'Dienst' : 'Dienste'}
            </button>
          {/if}
          {#if preview.files.length > 0}
            <button class="lstab" class:on={tab === 'files'} aria-expanded={tab === 'files'} onclick={() => toggle('files')}>
              <Icon name="file" size={14} /><b>{preview.files.length}</b>
              {preview.files.length === 1 ? 'Datei' : 'Dateien'}
            </button>
          {/if}
          {#if preview.skipped.length > 0}
            <button
              class="lstab warn"
              class:on={tab === 'vars' && varFilter === 'skipped'}
              aria-expanded={tab === 'vars' && varFilter === 'skipped'}
              data-local-skipped
              onclick={() => toggleVars(true)}
            >
              <Icon name="warn" size={14} /><b>{preview.skipped.length}</b> nicht übernommen
            </button>
          {/if}
          {#if looseNotes.length > 0}
            <button class="lstab warn" class:on={tab === 'notes'} aria-expanded={tab === 'notes'} onclick={() => toggle('notes')}>
              <Icon name="info" size={14} /><b>{looseNotes.length}</b>
              {looseNotes.length === 1 ? 'Hinweis' : 'Hinweise'}
            </button>
          {/if}
        </div>

        {#if tab === 'vars'}
          <LocalVars
            vars={preview.vars}
            skipped={preview.skipped}
            notes={preview.notes}
            filesDir={preview.files_dir}
            filesLabel={preview.files_dir_short}
            kind={target.kind}
            bind:filter={varFilter}
          />
        {:else if tab === 'links'}
          <div class="lspanel lslinks" data-local-links>
            {#each preview.links as l (`${l.namespace}/${l.pod ?? ''}/${l.service}:${l.port}`)}
              {@const kept = keptNames(l)}
              {@const users = usedBy(l)}
              <code class="lssvc">{l.pod ? `${l.pod}.` : ''}{l.service}{l.namespace !== target.namespace ? `.${l.namespace}` : ''}:{l.port}</code>
              <span class="lsline" aria-label="über einen Forward nach"></span>
              {#if kept.length > 0}
                <code class="lslocal" title={kept.join('\n')} data-kept>Name bleibt</code>
              {:else}
                <code class="lslocal">localhost:{l.local_port}</code>
              {/if}
              <span class="lsused">
                {#each users as name (name)}<span class="lsbadge">{name}</span>{/each}
                {#if l.pod && users.length === 0}<span class="lsbadge">Broker</span>{/if}
              </span>
            {/each}
          </div>
        {:else if tab === 'files'}
          <div class="lspanel" data-local-files>
            {#each preview.files as f (f.pod_path)}
              {@const fileNotes = preview.notes.filter((n) => n.about === f.pod_path)}
              <div class="lsfile">
                <Icon name={f.secret ? 'lock' : 'file'} size={13} />
                <code class="grow">{f.pod_path}</code>
                {#if f.secret}<span class="lsbadge">Secret</span>{/if}
                {#each fileNotes as n (n.text)}<span class="lsfnote"><Icon name="warn" size={12} />{n.text}</span>{/each}
              </div>
            {/each}
            <div class="lsfoot faint">Kopien unter <code title={preview.files_dir}>{preview.files_dir_short}</code></div>
          </div>
        {:else if tab === 'notes'}
          <div class="lspanel" data-local-notes>
            {#each looseNotes as n (`${n.about} ${n.text}`)}
              <div class="lsfile"><Icon name="warn" size={13} /><code>{n.about}</code><span>{n.text}</span></div>
            {/each}
          </div>
        {/if}
      </section>

      <section class="lssec">
        <div class="lshead">
          <h3>IntelliJ-Projekt</h3>
          <Info label="Was im Projekt landet">
            ocdeck legt im Projekt unter <code>.run/</code> eine Run-Konfiguration an. Vor jedem Start holt sie die Werte aus dem
            Cluster. Git sieht die Dateien nicht. Braucht IntelliJ 2023.3 oder neuer.
          </Info>
        </div>
        <input
          class="in"
          list="local-projects"
          bind:value={project}
          oninput={checkProject}
          placeholder="/Users/du/projects/{target.name}"
          aria-label="Ordner des IntelliJ-Projekts"
        />
        <datalist id="local-projects">
          {#each preview.projects as dir (dir)}<option value={dir}></option>{/each}
        </datalist>
        {#if found}
          <span class="lsfound" data-project-found title={found.main_class}>
            <span class="lsok"><Icon name="check" size={13} /></span>
            <code>{shortClass(found.main_class)}</code>
            <span class="faint">· Modul</span>
            <code>{found.module}</code>
          </span>
        {:else if projectProblem}
          <span class="err">{projectProblem}</span>
        {/if}
      </section>

      {#if appPorts.length > 0}
        <section class="lssec">
          <div class="lshead">
            <h3>Ports deiner App</h3>
            <Info label="Wozu die Ports">
              Auf diesen Ports lauscht deine App auf dem Rechner; ocdeck setzt <code>SERVER_PORT</code> und passende Variablen.
              Ist ein Port bei dir schon belegt, nimm einen anderen.
            </Info>
          </div>
          <div class="lsports">
            {#each appPorts as p (p.port)}
              <span class="ell">{p.name ?? 'Port'}</span>
              <code class="faint">Pod {p.port}</code>
              <span class="faint">→</span>
              <label class="lsport">
                <code class="faint">localhost:</code>
                <input
                  class="in"
                  type="number"
                  min="1"
                  max="65535"
                  value={ports[String(p.port)] ?? p.port}
                  aria-label="Lokaler Port für {p.port}"
                  onchange={(e) => setPort(p.port, e.currentTarget.value)}
                />
              </label>
            {/each}
          </div>
        </section>
      {/if}

      <section class="lssec">
        <div class="lsintercept">
          <input
            id="local-intercept"
            class="lsswitch"
            type="checkbox"
            bind:checked={intercept}
            disabled={!canIntercept}
            data-intercept
          />
          <div class="grow">
            <div class="row lstitle">
              <label for="local-intercept"><b>{appPorts.length === 0 ? 'Pods stoppen, solange meine App läuft' : 'Anfragen aus dem Cluster zu mir umleiten'}</b></label>
              <Info label="So funktioniert das Umleiten">
                {#if appPorts.length === 0}
                  <p>Der Dienst hat keine Ports. ocdeck stoppt seine Pods, damit nur deine App arbeitet, etwa an einer Queue.</p>
                {:else}
                  <p>
                    Statt der Pods läuft ein kleiner Weiterleiter von ocdeck, der jede Anfrage an deine App schickt. Bis deine App
                    antwortet, bedient der alte Pod die Anfragen weiter.
                  </p>
                {/if}
                <p>Antwortet deine App 10 Minuten nicht oder endet ocdeck, läuft der Dienst von selbst wieder im Cluster.</p>
              </Info>
            </div>
            <span class="faint lshint">
              {#if preview.protected}
                Geht nicht: Der Cluster ist schreibgeschützt.
              {:else if preview.debug}
                Geht nicht, solange der Debugger läuft.
              {:else if otherUser}
                Geht nicht, {otherUser} hat ihn schon umgeleitet.
              {:else}
                Betrifft alle im Namespace, auch andere Entwickler.
              {/if}
            </span>
          </div>
        </div>
      </section>

      <div class="row lgfoot">
        {#if preview.setup}
          <button class="btn sm" disabled={busy.on} onclick={remove}>Einrichtung entfernen</button>
        {/if}
        <span class="grow"></span>
        <button
          class="btn sm"
          disabled={busy.on || !!otherUser}
          title="Forwards öffnen und die Env-Datei schreiben, ohne Run-Konfiguration"
          onclick={() => setup(false)}>Ohne IntelliJ starten</button
        >
        <button class="btn sm pri" disabled={busy.on || !found} onclick={() => setup(true)}>In IntelliJ einrichten</button>
      </div>
    {/if}
  </div>
</Modal>

<style>
  .localwin {
    display: flex;
    flex-direction: column;
    gap: 16px;
    width: min(700px, calc(100vw - 32px));
    max-height: 82vh;
    padding: 18px 20px;
    overflow: auto;
    border-radius: 12px;
    background: var(--bg);
    box-shadow: var(--shadow);
  }
  .localwin > header {
    position: sticky;
    top: -18px;
    z-index: 1;
    margin: -18px -20px -6px;
    padding: 18px 20px 8px;
    background: var(--bg);
  }
  .localwin h2 {
    margin: 0;
    font-size: 15px;
  }
  .localwin h3 {
    margin: 0;
    font-size: 12px;
    font-weight: 600;
    color: var(--fg2);
  }
  .localwin .banner {
    margin: 0;
  }
  .lssec {
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .lshead {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  /* Was aus dem Cluster kommt: Reiter mit Zahlen */
  .lstabs {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .lstab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: none;
    font-size: 12.5px;
  }
  .lstab :global(svg) {
    color: var(--fg3);
  }
  .lstab b {
    font-weight: 650;
  }
  .lstab:hover {
    border-color: var(--fg3);
    background: var(--hover);
  }
  .lstab.on {
    border-color: var(--accent);
    background: var(--active);
  }
  .lstab.warn {
    border-color: color-mix(in srgb, var(--warn) 45%, transparent);
  }
  .lstab.warn :global(svg) {
    color: var(--warn);
  }
  .lstab.warn.on {
    border-color: var(--warn);
  }
  .lspanel {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--line);
    border-radius: 9px;
  }
  .lsfnote {
    display: inline-flex;
    align-items: flex-start;
    gap: 5px;
    color: var(--fg2);
    font-size: 11.5px;
  }
  .lsfnote :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .lsfnote {
    flex-basis: 100%;
    padding-left: 19px;
    color: var(--warn);
  }
  .lslinks {
    display: grid;
    grid-template-columns: auto minmax(28px, 1fr) auto minmax(0, auto);
    gap: 8px 10px;
    align-items: center;
    padding: 10px 12px;
  }
  .lssvc,
  .lslocal {
    padding: 2px 7px;
    border-radius: 6px;
    white-space: nowrap;
  }
  .lssvc {
    border: 1px solid var(--line);
  }
  .lslocal {
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    color: var(--accent);
  }
  .lsline {
    position: relative;
    height: 1px;
    background: linear-gradient(90deg, var(--line), var(--accent));
  }
  .lsline::after {
    content: '';
    position: absolute;
    top: -3.5px;
    right: -1px;
    border: 4px solid transparent;
    border-left: 6px solid var(--accent);
    border-right: 0;
  }
  .lsused {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .lsfile {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 7px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--line);
  }
  .lsfile > :global(svg) {
    color: var(--fg3);
  }
  .lsfile code {
    overflow-wrap: anywhere;
  }
  .lsfoot {
    padding: 7px 12px;
    font-size: 11.5px;
    overflow-wrap: anywhere;
  }
  .lsfound {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
  }
  .lsok {
    display: inline-flex;
    color: var(--ok);
  }
  .lsports {
    display: grid;
    grid-template-columns: auto auto auto 1fr;
    gap: 6px 10px;
    align-items: center;
  }
  .lsport {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .lsport .in {
    width: 88px;
    height: 28px;
    font-family: var(--mono);
    font-size: 12px;
  }
  .lsintercept {
    display: flex;
    align-items: flex-start;
    gap: 10px;
  }
  .lsintercept label {
    cursor: pointer;
  }
  .lstitle {
    gap: 4px;
  }
  .lshint {
    font-size: 12px;
  }
  .lsswitch {
    appearance: none;
    position: relative;
    width: 30px;
    height: 18px;
    margin: 1px 0 0;
    flex: none;
    border-radius: 99px;
    background: var(--fg3);
    cursor: pointer;
    transition: background 0.15s;
  }
  .lsswitch::after {
    content: '';
    position: absolute;
    top: 2px;
    left: 2px;
    width: 14px;
    height: 14px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 1px 2px rgba(0, 0, 0, 0.3);
    transition: transform 0.15s;
  }
  .lsswitch:checked {
    background: var(--ok);
  }
  .lsswitch:checked::after {
    transform: translateX(12px);
  }
  .lsswitch:disabled {
    cursor: not-allowed;
    opacity: 0.45;
  }
  .lsdone {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .lsdonehead {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 14px;
  }
  .lssteps {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .lssteps li {
    display: flex;
    align-items: baseline;
    gap: 10px;
  }
  .lssteps li > span {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    flex: none;
    border-radius: 50%;
    background: var(--active);
    font-size: 11px;
    font-weight: 700;
    transform: translateY(-1px);
  }
  .lsenv {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 6px 5px 10px;
    border-radius: 7px;
    background: var(--code);
  }
  .lsenv .faint {
    font-size: 12px;
    white-space: nowrap;
  }
  @media (max-width: 560px) {
    .lslinks {
      grid-template-columns: auto minmax(20px, 1fr) auto;
    }
    .lsused {
      grid-column: 1 / -1;
    }
    .lsports {
      grid-template-columns: auto auto;
    }
  }
  :global(.backdrop):has(.localwin) {
    padding-top: 6vh;
  }
</style>
