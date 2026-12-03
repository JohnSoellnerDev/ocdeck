<script lang="ts">
  // Einen Dienst auf dem eigenen Rechner starten, mit der Konfiguration aus dem Cluster. Zeigt, was
  // ocdeck übernimmt, und richtet die Run-Konfiguration in IntelliJ ein. Auf Wunsch gehen danach
  // die Anfragen aus dem Cluster an die App auf dem Rechner.
  import { onMount } from 'svelte';
  import { api, type WorkloadRef } from './api';
  import Icon from './Icon.svelte';
  import { describe, loadLocalRuns, notify, ui } from './state.svelte';
  import type { LocalPreview, LocalProject, LocalSetupResult } from './types';

  let { target }: { target: WorkloadRef } = $props();

  let preview = $state<LocalPreview | null>(null);
  let problem = $state<string | null>(null);
  let project = $state('');
  let found = $state<LocalProject | null>(null);
  let projectProblem = $state<string | null>(null);
  let intercept = $state(false);
  /** Port auf dem Rechner je Port der App im Pod. */
  let ports = $state<Record<string, number>>({});
  let busy = $state(false);
  let result = $state<LocalSetupResult | null>(null);
  let showVars = $state(false);
  /** Eingerichtet für IntelliJ (sonst gleich vorbereitet, ohne IDE). */
  let viaIde = $state(true);
  let projectTimer: ReturnType<typeof setTimeout> | undefined;
  let portTimer: ReturnType<typeof setTimeout> | undefined;

  const close = () => (ui.localDialog = null);
  const simple = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');
  /** Nur die Ports, die lokal anders liegen. */
  const moved = $derived(Object.fromEntries(Object.entries(ports).filter(([p, l]) => Number(p) !== l)));
  const otherUser = $derived(preview?.redirected && preview.redirected.user !== ui.user ? preview.redirected.user : null);
  const canIntercept = $derived(!!preview && !preview.protected && !preview.debug && !otherUser);
  const appPorts = $derived(preview?.ports ?? []);
  const changedVars = $derived(preview?.vars.filter((v) => v.changed).length ?? 0);

  async function load(first = false) {
    try {
      const p = await api.localPreview(target, moved);
      preview = p;
      problem = null;
      if (first) {
        ports = Object.fromEntries(p.ports.map((x) => [String(x.port), x.local]));
        intercept = p.setup?.intercept ?? false;
        project = p.setup?.project || p.projects.find((dir) => simple(dir.split('/').pop() ?? '') === simple(target.name)) || '';
        if (project) checkProject();
      }
    } catch (e) {
      problem = describe(e).title;
    }
  }

  function checkProject() {
    clearTimeout(projectTimer);
    found = null;
    projectProblem = null;
    const path = project.trim();
    if (!path) return;
    projectTimer = setTimeout(async () => {
      try {
        const f = await api.localProject(path, target.name);
        if (project.trim() === path) found = f;
      } catch (e) {
        if (project.trim() === path) projectProblem = describe(e).title;
      }
    }, 350);
  }

  function setPort(port: number, value: string) {
    const n = Number(value);
    if (!Number.isInteger(n) || n < 1 || n > 65535) return;
    ports[String(port)] = n;
    clearTimeout(portTimer);
    portTimer = setTimeout(() => void load(), 500);
  }

  async function setup(withIde: boolean) {
    busy = true;
    viaIde = withIde;
    try {
      // Ohne IntelliJ bleibt eine schon eingerichtete Run-Konfiguration bestehen.
      const kept = preview?.setup;
      result = await api.localSetup(target, {
        project: withIde ? project.trim() : (kept?.project ?? ''),
        main_class: withIde ? (found?.main_class ?? '') : (kept?.main_class ?? ''),
        module: withIde ? (found?.module ?? '') : (kept?.module ?? ''),
        intercept: intercept && canIntercept,
        ports: moved,
      });
      await loadLocalRuns();
      if (!withIde) {
        await api.localPrepare(result.id);
        await loadLocalRuns();
        notify(`${target.name}: Forwards offen${intercept ? ', Umleitung startet' : ''}`);
      }
    } catch (e) {
      notify(describe(e).title, 'err');
    }
    busy = false;
  }

  async function remove() {
    if (!preview?.setup) return;
    busy = true;
    try {
      await api.localRemove(preview.id);
      await loadLocalRuns();
      notify(`Lokaler Start von ${target.name} entfernt`);
      close();
    } catch (e) {
      notify(describe(e).title, 'err');
    }
    busy = false;
  }

  onMount(() => {
    void load(true);
    return () => {
      clearTimeout(projectTimer);
      clearTimeout(portTimer);
    };
  });
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && close()} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={(e) => e.target === e.currentTarget && close()}>
  <div class="localwin" role="dialog" aria-label="{target.name} lokal starten">
    <header class="row">
      <h2 class="grow ell">Lokal starten · {target.name}</h2>
      <button class="icon" aria-label="Schließen" onclick={close}><Icon name="x" /></button>
    </header>

    {#if problem}
      <div class="banner err">{problem}</div>
    {:else if !preview}
      <div class="mut">Lese die Konfiguration aus dem Cluster …</div>
    {:else if result}
      <div class="lsdone" data-local-done>
        <b>Eingerichtet.</b>
        {#if viaIde && result.written.length > 0}
          <span>
            In IntelliJ die Run-Konfiguration <code>{result.run_config}</code> wählen, dann Run oder Debug. Vor dem Start holt
            ocdeck die Werte aus dem Cluster und öffnet die Forwards{result.setup.intercept
              ? '; danach gehen die Anfragen aus dem Cluster an deine App'
              : ''}.
          </span>
          <span class="faint">
            Braucht IntelliJ 2023.3 oder neuer. Taucht die Konfiguration nicht gleich auf: File › Reload All from Disk.
            Die Dateien hält ocdeck über .git/info/exclude aus Git heraus.
          </span>
          <ul class="lslist">
            {#each result.written as file (file)}<li><code>{file}</code></li>{/each}
          </ul>
        {:else}
          <span>
            Die Forwards sind offen{result.setup.intercept ? ', und die Umleitung startet' : ''}. Die Werte für deine App stehen
            in der Env-Datei.
          </span>
        {/if}
        <span class="faint">Env-Datei (nur für dich lesbar): <code>{result.env_file}</code></span>
      </div>
      <div class="row lgfoot">
        <span class="grow"></span>
        <button class="btn sm pri" onclick={close}>Fertig</button>
      </div>
    {:else}
      {#if otherUser}
        <div class="banner warn" data-other-user>Der Dienst läuft gerade lokal bei {otherUser}.</div>
      {/if}

      <section class="lssec">
        <h3>Übernommen aus dem Cluster</h3>
        <button class="lsfact" onclick={() => (showVars = !showVars)} aria-expanded={showVars}>
          <Icon name="chevron" size={13} />
          <span>{preview.vars.length} Umgebungsvariablen{changedVars ? `, ${changedVars} für den Rechner angepasst` : ''}</span>
        </button>
        {#if showVars}
          <div class="lsvars" data-local-vars>
            {#each preview.vars as v (v.name)}
              <div class="lsvar" class:changed={v.changed} data-var={v.name}>
                <code class="ell" title={v.name}>{v.name}</code>
                <code class="ell val" title={v.secret ? '' : v.value}>{v.value}</code>
                <span class="faint ell" title={v.source}>{v.changed ? 'angepasst · ' : ''}{v.source}</span>
              </div>
            {/each}
          </div>
        {/if}
        {#if preview.links.length > 0}
          <div class="lsfact" data-local-links>
            <span>Dienste im Cluster über Forwards:</span>
            {#each preview.links as l (`${l.namespace}/${l.service}:${l.port}`)}
              <code>{l.service}{l.namespace !== target.namespace ? `.${l.namespace}` : ''}:{l.port} → localhost:{l.local_port}</code>
            {/each}
          </div>
        {/if}
        {#if preview.files.length > 0}
          <div class="lsfact">
            <span>{preview.files.length} Dateien aus dem Pod:</span>
            {#each preview.files.slice(0, 6) as f (f.pod_path)}<code>{f.pod_path}</code>{/each}
            {#if preview.files.length > 6}<span class="faint">und {preview.files.length - 6} weitere</span>{/if}
          </div>
        {/if}
        {#if preview.notes.length > 0}
          <ul class="lsnotes faint">
            {#each preview.notes as n (n)}<li>{n}</li>{/each}
          </ul>
        {/if}
      </section>

      {#if appPorts.length > 0}
        <section class="lssec">
          <h3>Ports deiner App</h3>
          {#each appPorts as p (p.port)}
            <label class="lsport">
              <span class="ell">{p.name ?? 'Port'} {p.port} im Pod →</span>
              <span class="mut">localhost:</span>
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
        </section>
      {/if}

      <section class="lssec">
        <label class="lscheck">
          <input type="checkbox" bind:checked={intercept} disabled={!canIntercept} data-intercept />
          <span>
            <b>Anfragen aus dem Cluster zu mir umleiten</b>
            <span class="faint">
              {#if preview.protected}
                Geht nicht: Der Cluster ist schreibgeschützt.
              {:else if preview.debug}
                Geht nicht, solange der Debugger im Dienst läuft.
              {:else if appPorts.length === 0}
                Der Dienst hat keine Ports: Seine Pods werden gestoppt, damit nur deine App arbeitet (etwa an einer Queue).
              {:else}
                Statt der Pods läuft ein Weiterleiter von ocdeck. Alle Anfragen an {target.name} im Namespace gehen dann an deine
                App, auch die anderer Entwickler. Bis deine App antwortet, bedient der alte Pod sie weiter. Antwortet sie 10
                Minuten nicht oder endet ocdeck, läuft der Dienst wieder im Cluster.
              {/if}
            </span>
          </span>
        </label>
      </section>

      <section class="lssec">
        <h3>IntelliJ-Projekt</h3>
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
          <span class="faint" data-project-found>
            Hauptklasse <code>{found.main_class}</code> · Modul <code>{found.module}</code>
          </span>
        {:else if projectProblem}
          <span class="err">{projectProblem}</span>
        {/if}
      </section>

      <div class="row lgfoot">
        {#if preview.setup}
          <button class="btn sm" disabled={busy} onclick={remove}>Einrichtung entfernen</button>
        {/if}
        <span class="grow"></span>
        <button class="btn sm" disabled={busy || !!otherUser} onclick={() => setup(false)}>Ohne IntelliJ starten</button>
        <button class="btn sm pri" disabled={busy || !found} onclick={() => setup(true)}>In IntelliJ einrichten</button>
      </div>
    {/if}
  </div>
</div>
