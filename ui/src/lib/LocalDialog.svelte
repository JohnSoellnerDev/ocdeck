<script lang="ts">
  // Einen Dienst auf dem eigenen Rechner starten, mit der Konfiguration aus dem Cluster. Zeigt, was
  // ocdeck übernimmt, und richtet die Run-Konfiguration in IntelliJ ein. Auf Wunsch gehen danach
  // die Anfragen aus dem Cluster an die App auf dem Rechner. Erklärungen stehen hinter ⓘ.
  import { onMount } from 'svelte';
  import { api, workloadRef } from './api';
  import { Busy, errorText, notify } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import { Newest } from './latest';
  import LocalDone from './LocalDone.svelte';
  import LocalTaken from './LocalTaken.svelte';
  import Modal from './Modal.svelte';
  import { loadLocalRuns, ui } from './state.svelte';
  import type { LocalPreview, LocalProject, LocalSetupResult, WorkloadInfo } from './types';

  let {
    context,
    namespace,
    workload,
    onclose,
  }: { context: string; namespace: string; workload: WorkloadInfo; onclose: () => void } = $props();

  const target = $derived(workloadRef(context, namespace, workload));

  let preview = $state<LocalPreview | null>(null);
  let problem = $state<string | null>(null);
  let project = $state('');
  let found = $state<LocalProject | null>(null);
  let projectProblem = $state<string | null>(null);
  let intercept = $state(false);
  /** Port auf dem Rechner je Port der App im Pod. */
  let ports = $state<Record<string, number>>({});
  const busy = new Busy();
  /** Das Ergebnis des Einrichtens; `ide`: mit Run-Konfiguration für IntelliJ. */
  let done = $state<{ result: LocalSetupResult; ide: boolean } | null>(null);
  // Es zählt nur die Antwort auf die letzte Eingabe.
  const previewRequest = new Newest();
  const projectRequest = new Newest();

  /** Zum Vergleich von Ordner- und Dienstnamen: `Payment_API` passt zu `payment-api`. */
  const simple = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');
  /** Nur die Ports, die lokal anders liegen. */
  const moved = $derived(Object.fromEntries(Object.entries(ports).filter(([p, l]) => Number(p) !== l)));
  const otherUser = $derived(preview?.redirected && preview.redirected.user !== ui.user ? preview.redirected.user : null);
  /** Warum Umleiten nicht geht; null, wenn es geht. */
  const blocked = $derived(
    preview?.protected
      ? 'Geht nicht: Der Cluster ist schreibgeschützt.'
      : preview?.debug
        ? 'Geht nicht, solange der Debugger läuft.'
        : otherUser
          ? `Geht nicht, ${otherUser} hat ihn schon umgeleitet.`
          : null,
  );
  const canIntercept = $derived(!!preview && blocked === null);
  const appPorts = $derived(preview?.ports ?? []);
  const shortClass = (c: string) => c.split('.').pop() ?? c;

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
        project = p.setup?.project || p.projects.find((dir) => simple(dir.split('/').pop() ?? '') === simple(workload.name)) || '';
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
      () => api.localProject(path, workload.name),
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

  /** `intellij`: das gefundene Projekt, für das ocdeck eine Run-Konfiguration anlegt. */
  async function setup(intellij: LocalProject | null) {
    // Ohne IntelliJ bleibt eine schon eingerichtete Run-Konfiguration bestehen.
    const from = intellij ? { project: project.trim(), ...intellij } : (preview?.setup ?? { project: '', main_class: '', module: '' });
    await busy.run(async () => {
      const result = await api.localSetup(target, {
        project: from.project,
        main_class: from.main_class,
        module: from.module,
        intercept: intercept && canIntercept,
        ports: moved,
      });
      done = { result, ide: !!intellij };
      await loadLocalRuns();
      if (!intellij) {
        await api.localPrepare(result.id);
        await loadLocalRuns();
        notify(`${workload.name}: Forwards offen${result.setup.intercept ? ', Umleitung startet' : ''}`);
      }
    });
  }

  async function remove() {
    if (!preview?.setup) return;
    const { id } = preview;
    const removed = await busy.run(async () => {
      await api.localRemove(id);
      await loadLocalRuns();
    }, `Lokaler Start von ${workload.name} entfernt`);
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

<Modal {onclose} top="6vh">
  <div class="win localwin" role="dialog" aria-label="{workload.name} lokal starten" tabindex="-1">
    <header class="row">
      <h2 class="grow ell">{workload.name} lokal starten</h2>
      <button class="icon" aria-label="Schließen" onclick={onclose}><Icon name="x" /></button>
    </header>

    {#if problem}
      <div class="banner err">{problem}</div>
    {:else if !preview}
      <div class="mut">Lese die Konfiguration aus dem Cluster …</div>
    {:else if done}
      <LocalDone {...done} {onclose} />
    {:else}
      {#if otherUser}
        <div class="banner warn" data-other-user>Der Dienst läuft gerade lokal bei {otherUser}.</div>
      {/if}

      <section class="sec">
        <div class="head">
          <h3>Übernommen aus dem Cluster</h3>
          <Info label="Was ocdeck übernimmt">
            Die Konfiguration des Pods: Variablen, ConfigMaps, Secrets und eingebundene Dateien. Adressen anderer Dienste zeigen
            auf Forwards nach <code>localhost</code>, Pfade auf Kopien der Dateien. Werte aus Secrets sind hier verdeckt; in der
            Env-Datei stehen sie im Klartext, nur für dich lesbar.
          </Info>
        </div>
        <LocalTaken {preview} {namespace} kind={workload.kind} />
      </section>

      <section class="sec">
        <div class="head">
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
          placeholder="/Users/du/projects/{workload.name}"
          aria-label="Ordner des IntelliJ-Projekts"
        />
        <datalist id="local-projects">
          {#each preview.projects as dir (dir)}<option value={dir}></option>{/each}
        </datalist>
        {#if found}
          <span class="found" data-project-found title={found.main_class}>
            <span class="tick"><Icon name="check" size={13} /></span>
            <code>{shortClass(found.main_class)}</code>
            <span class="faint">· Modul</span>
            <code>{found.module}</code>
          </span>
        {:else if projectProblem}
          <span class="err">{projectProblem}</span>
        {/if}
      </section>

      {#if appPorts.length > 0}
        <section class="sec">
          <div class="head">
            <h3>Ports deiner App</h3>
            <Info label="Wozu die Ports">
              Auf diesen Ports lauscht deine App auf dem Rechner; ocdeck setzt <code>SERVER_PORT</code> und passende Variablen.
              Ist ein Port bei dir schon belegt, nimm einen anderen.
            </Info>
          </div>
          <div class="ports">
            {#each appPorts as p (p.port)}
              <span class="ell">{p.name ?? 'Port'}</span>
              <code class="faint">Pod {p.port}</code>
              <span class="faint">→</span>
              <label class="port">
                <code class="faint">localhost:</code>
                <input
                  class="in sm"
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

      <section class="sec">
        <div class="intercept">
          <!-- Den Namen gibt das <label for> daneben; das erkennt die Prüfung bei Buttons nicht. -->
          <!-- svelte-ignore a11y_consider_explicit_label -->
          <button
            id="local-intercept"
            class="switch"
            role="switch"
            aria-checked={intercept}
            disabled={!canIntercept}
            onclick={() => (intercept = !intercept)}
            data-intercept><span></span></button
          >
          <div class="grow">
            <div class="row title">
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
            <span class="faint hint">{blocked ?? 'Betrifft alle im Namespace, auch andere Entwickler.'}</span>
          </div>
        </div>
      </section>

      <footer class="row">
        {#if preview.setup}
          <button class="btn sm" disabled={busy.on} onclick={remove}>Einrichtung entfernen</button>
        {/if}
        <span class="sp"></span>
        <button
          class="btn sm"
          disabled={busy.on || !!otherUser}
          title="Forwards öffnen und die Env-Datei schreiben, ohne Run-Konfiguration"
          onclick={() => setup(null)}>Ohne IntelliJ starten</button
        >
        <button class="btn sm pri" disabled={busy.on || !found} onclick={() => setup(found)}>In IntelliJ einrichten</button>
      </footer>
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
  }
  .localwin > header {
    position: sticky;
    top: -18px;
    z-index: 1;
    margin: -18px -20px -6px;
    padding: 18px 20px 8px;
    background: var(--bg);
  }
  .localwin h3 {
    margin: 0;
    font-size: var(--fs-sm);
    font-weight: 600;
    color: var(--fg2);
  }
  .sec {
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .found {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-sm);
  }
  .tick {
    display: inline-flex;
    color: var(--ok);
  }
  .ports {
    display: grid;
    grid-template-columns: auto auto auto 1fr;
    gap: 6px 10px;
    align-items: center;
  }
  .port {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .port .in {
    width: 88px;
    font-family: var(--mono);
    font-size: var(--fs-sm);
  }
  .intercept {
    display: flex;
    align-items: flex-start;
    gap: 10px;
  }
  .intercept label {
    cursor: pointer;
  }
  .title {
    gap: 4px;
  }
  .hint {
    font-size: var(--fs-sm);
  }
  /* Auf einer Linie mit der ersten Textzeile daneben. */
  .intercept .switch {
    margin-top: 1px;
  }
  @media (max-width: 560px) {
    .ports {
      grid-template-columns: auto auto;
    }
  }
</style>
