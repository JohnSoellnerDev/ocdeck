<script lang="ts">
  // Formular zum Anlegen und Bearbeiten eines Profils.
  // Namespaces und Services des gewählten Clusters werden als Vorschläge geladen.
  // Eine Zeile kann statt auf einen Service auf eine Adresse außerhalb zeigen; sie nennt dann den Pod, über den es läuft.
  import { onMount, untrack } from 'svelte';
  import { api } from './api';
  import Icon from './Icon.svelte';
  import {
    addDraftForward,
    attempt,
    describe,
    rematchDraft,
    saveDraft,
    suggestLocalPort,
    ui,
    type Draft,
    type DraftForward,
  } from './state.svelte';
  import type { NamespaceInfo, ServiceInfo, WorkloadInfo } from './types';

  // Der Editor wird nur gezeigt, solange es einen Entwurf gibt. Der leere Ersatz fängt den
  // Moment ab, in dem der Entwurf schon weg ist, die Ansicht aber noch abgebaut wird.
  const EMPTY: Draft = { id: null, name: '', context: '', namespace: '', forwards: [], properties_file: '' };
  const draft = $derived(ui.draft ?? EMPTY);

  let namespaces = $state<NamespaceInfo[]>([]);
  let services = $state<ServiceInfo[]>([]);
  let workloads = $state<WorkloadInfo[]>([]);
  let problem = $state<string | null>(null);
  let saving = $state(false);
  let nameInput = $state<HTMLInputElement>();

  const validNamespace = (ns: string) => /^[a-z0-9]([-a-z0-9]*[a-z0-9])?$/.test(ns);

  onMount(() => {
    if (!draft.name) nameInput?.focus();
  });

  $effect(() => {
    const context = draft.context;
    if (!context) return;
    let current = true;
    api.namespaces(context).then(
      (r) => current && (namespaces = r.namespaces),
      () => current && (namespaces = []),
    );
    return () => (current = false);
  });

  let firstLoad = true;
  $effect(() => {
    const context = draft.context;
    const namespace = draft.namespace.trim();
    services = [];
    if (!context || !validNamespace(namespace)) return;
    let current = true;
    // Beim Öffnen sofort laden; danach kurz warten, damit nicht jeder Tastendruck eine Abfrage auslöst.
    const delay = firstLoad ? 0 : 350;
    firstLoad = false;
    const timer = setTimeout(() => {
      api.services(context, namespace).then(
        (r) => {
          if (!current) return;
          services = r.services;
          // Ziele, die schon eingetippt wurden, bevor die Services da waren, jetzt nachziehen.
          draft.forwards.forEach(targetChosen);
        },
        // Ohne Vorschläge lässt sich das Ziel weiter von Hand eintragen.
        () => current && (services = []),
      );
    }, delay);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  });

  // Vorschläge für „über“: erst laden, wenn es eine Zeile mit externer Adresse gibt.
  const anyExternal = $derived(draft.forwards.some((f) => f.external));
  $effect(() => {
    const context = draft.context;
    const namespace = draft.namespace.trim();
    workloads = [];
    if (!anyExternal || !context || !validNamespace(namespace)) return;
    let current = true;
    const timer = setTimeout(() => {
      api.workloads(context, namespace).then(
        (r) => current && (workloads = r.workloads),
        () => current && (workloads = []),
      );
    }, 350);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  });

  /** Bei einer externen Adresse den lokalen Port vorschlagen, sobald der Port feststeht. */
  function portChosen(f: DraftForward) {
    if (!f.external || f.remote_port == null || f.local_port != null) return;
    const others = untrack(() => draft.forwards.filter((o) => o !== f).flatMap((o) => (o.local_port ? [o.local_port] : [])));
    f.local_port = suggestLocalPort(f.remote_port, others);
  }

  const serviceOf = (target: string) => services.find((s) => `svc/${s.name}` === target.trim());

  /** Nach der Wahl eines Service die Ports vorbelegen, soweit sie noch leer sind. */
  function targetChosen(f: DraftForward) {
    if (f.external) return;
    const service = serviceOf(f.target);
    if (!service || service.ports.length === 0) return;
    if (f.remote_port == null) f.remote_port = service.ports[0].port;
    if (f.local_port == null && f.remote_port != null) {
      const others = untrack(() => draft.forwards.filter((o) => o !== f).flatMap((o) => (o.local_port ? [o.local_port] : [])));
      f.local_port = suggestLocalPort(f.remote_port, others);
    }
  }

  async function save() {
    saving = true;
    problem = null;
    try {
      await saveDraft();
    } catch (e) {
      problem = describe(e).title;
    } finally {
      saving = false;
    }
  }
</script>

<form
  class="page"
  onsubmit={(e) => {
    e.preventDefault();
    void save();
  }}
>
  <header class="top">
    <input class="title" bind:this={nameInput} bind:value={draft.name} placeholder="Name des Profils" aria-label="Name" />
    <button type="button" class="btn" onclick={() => (ui.draft = null)}>Abbrechen</button>
    <button class="btn pri" disabled={saving}>Speichern</button>
  </header>

  {#if problem}<div class="banner err">{problem}</div>{/if}
  {#if draft.origin}
    {#if draft.origin.matched}
      <div class="banner">
        Importiert. Prüfe Cluster, Namespace und Forwards, dann speichern. Eine Properties-Datei trägst du selbst ein.
      </div>
    {:else}
      <div class="banner warn">
        Für den Cluster <code>{draft.origin.server || draft.origin.cluster}</code> hast du noch keinen Kontext. Melde dich
        zuerst an und such dann erneut:
        <div class="cmdline">
          <code>oc login {draft.origin.server}</code>
          <button type="button" class="btn sm" onclick={() => void attempt(rematchDraft)}>Erneut suchen</button>
        </div>
      </div>
    {/if}
  {/if}

  <div class="pair">
    <label class="field">
      <span>Cluster</span>
      <select class="in" bind:value={draft.context}>
        {#if !ui.contexts.some((c) => c.name === draft.context)}
          <option value={draft.context}>{draft.context || 'Bitte wählen'}</option>
        {/if}
        {#each ui.contexts as c (c.name)}
          <option value={c.name}>{c.name}</option>
        {/each}
      </select>
    </label>
    <label class="field">
      <span>Namespace</span>
      <input class="in" bind:value={draft.namespace} list="ns-options" autocomplete="off" />
    </label>
    <label class="field span">
      <span>Properties-Datei</span>
      <input
        class="in mono"
        bind:value={draft.properties_file}
        placeholder="~/projekt/src/test/resources/application-local.properties"
        autocomplete="off"
      />
    </label>
  </div>
  <datalist id="ns-options">
    {#each namespaces as n (n.name)}<option value={n.name}></option>{/each}
  </datalist>
  <datalist id="target-options">
    {#each services as s (s.name)}<option value="svc/{s.name}"></option>{/each}
  </datalist>
  <datalist id="via-options">
    {#each workloads as w (w.kind + w.name)}<option value="{w.kind}/{w.name}"></option>{/each}
  </datalist>

  {#if draft.forwards.length > 0}
    <div class="cols">
      <span>Ziel</span>
      <span>Port</span>
      <span>Lokal</span>
      <span title={'{port} = lokaler Port · {secret:name/schlüssel} und {configmap:name/schlüssel} = Wert aus dem Namespace'}>Property</span>
      <span></span>
    </div>
  {/if}
  {#each draft.forwards as f, i (i)}
    {@const service = f.external ? undefined : serviceOf(f.target)}
    <div class="fwedit" class:ext={f.external}>
      {#if f.external}
        <div class="stack">
          <input class="in mono" aria-label="Adresse" bind:value={f.host} placeholder="10.20.30.40" autocomplete="off" spellcheck="false" />
          <div class="via">
            <span>über</span>
            <input class="in mono" aria-label="Über Pod" bind:value={f.target} list="via-options" placeholder="deploy/…" autocomplete="off" />
          </div>
        </div>
        <input
          class="in mono"
          aria-label="Port an der Adresse"
          type="number"
          min="1"
          max="65535"
          bind:value={f.remote_port}
          onchange={() => portChosen(f)}
        />
      {:else}
        <input
          class="in mono"
          aria-label="Ziel"
          bind:value={f.target}
          list="target-options"
          placeholder="svc/…"
          autocomplete="off"
          onchange={() => targetChosen(f)}
        />
        <input class="in mono" aria-label="Port im Cluster" type="number" min="1" max="65535" bind:value={f.remote_port} list="ports-{i}" />
      {/if}
      <input class="in mono" aria-label="Lokaler Port" type="number" min="1" max="65535" bind:value={f.local_port} />
      <input
        class="in mono"
        aria-label="Property"
        bind:value={f.property}
        placeholder={'name=http://localhost:{port}'}
        autocomplete="off"
      />
      <button type="button" class="icon" aria-label="Forward entfernen" title="Entfernen" onclick={() => draft.forwards.splice(i, 1)}>
        <Icon name="x" size={14} />
      </button>
      <datalist id="ports-{i}">
        {#each service?.ports ?? [] as p (p.port)}<option value={p.port}>{p.name ?? ''}</option>{/each}
      </datalist>
    </div>
  {/each}
  <div class="row adds">
    <button type="button" class="addrow" onclick={() => addDraftForward()}><Icon name="plus" size={14} />Forward</button>
    <button type="button" class="addrow" onclick={() => addDraftForward(true)}><Icon name="plus" size={14} />Externe Adresse</button>
  </div>
</form>
