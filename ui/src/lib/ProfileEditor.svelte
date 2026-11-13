<script lang="ts">
  // Formular zum Anlegen und Bearbeiten eines Arbeitsplatzes.
  // Namespaces und Services des gewählten Kontexts werden als Vorschläge geladen.
  import { untrack } from 'svelte';
  import { api } from './api';
  import { addDraftForward, describe, saveDraft, suggestLocalPort, ui, type Draft, type DraftForward } from './state.svelte';
  import type { NamespaceInfo, ServiceInfo } from './types';

  // Der Editor wird nur gezeigt, solange es einen Entwurf gibt. Der leere Ersatz fängt den
  // Moment ab, in dem der Entwurf schon weg ist, die Ansicht aber noch abgebaut wird.
  const EMPTY: Draft = { id: null, name: '', context: '', namespace: '', forwards: [] };
  const draft = $derived(ui.draft ?? EMPTY);

  let namespaces = $state<NamespaceInfo[]>([]);
  let services = $state<ServiceInfo[]>([]);
  let hint = $state<string | null>(null);
  let problem = $state<string | null>(null);
  let saving = $state(false);

  const validNamespace = (ns: string) => /^[a-z0-9]([-a-z0-9]*[a-z0-9])?$/.test(ns);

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
    hint = null;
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
        (e) => current && (hint = `Services konnten nicht geladen werden: ${describe(e).title}`),
      );
    }, delay);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  });

  const serviceOf = (target: string) => services.find((s) => `svc/${s.name}` === target.trim());

  /** Nach der Wahl eines Service die Ports vorbelegen, soweit sie noch leer sind. */
  function targetChosen(f: DraftForward) {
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

<div class="row head">
  <b class="ttl">{draft.id ? 'Arbeitsplatz bearbeiten' : 'Neuer Arbeitsplatz'}</b>
  <span class="sp"></span>
  <button class="btn" onclick={() => (ui.draft = null)}>Abbrechen</button>
  <button class="btn big pri" disabled={saving} onclick={save}>Speichern</button>
</div>

<form
  class="pane"
  onsubmit={(e) => {
    e.preventDefault();
    void save();
  }}
>
  {#if problem}<div class="banner err">{problem}</div>{/if}

  <div class="card">
    <div class="fields">
      <label>
        <span>Name</span>
        <input class="in" bind:value={draft.name} placeholder="z. B. SIT payments" />
      </label>
      <label>
        <span>Cluster-Kontext</span>
        <select class="in" bind:value={draft.context}>
          {#if !ui.contexts.some((c) => c.name === draft.context)}
            <option value={draft.context}>{draft.context || 'bitte wählen'}</option>
          {/if}
          {#each ui.contexts as c (c.name)}
            <option value={c.name}>{c.name}</option>
          {/each}
        </select>
      </label>
      <label>
        <span>Namespace</span>
        <input class="in" bind:value={draft.namespace} list="ns-options" placeholder="z. B. payments-dev" autocomplete="off" />
      </label>
    </div>
    <datalist id="ns-options">
      {#each namespaces as n (n.name)}<option value={n.name}></option>{/each}
    </datalist>
  </div>

  <div class="card">
    <div class="h">Forwards</div>
    {#if hint}<p class="sm warn">{hint}</p>{/if}
    <datalist id="target-options">
      {#each services as s (s.name)}<option value="svc/{s.name}"></option>{/each}
    </datalist>
    {#each draft.forwards as f, i (i)}
      {@const service = serviceOf(f.target)}
      <div class="fwedit">
        <label class="target">
          <span>Ziel</span>
          <input
            class="in"
            bind:value={f.target}
            list="target-options"
            placeholder="svc/postgres"
            autocomplete="off"
            onchange={() => targetChosen(f)}
          />
        </label>
        <label class="port">
          <span>Port im Cluster</span>
          <input class="in" type="number" min="1" max="65535" bind:value={f.remote_port} list="ports-{i}" />
        </label>
        <label class="port">
          <span>Lokaler Port</span>
          <input class="in" type="number" min="1" max="65535" bind:value={f.local_port} />
        </label>
        <label class="prop">
          <span>Property-Zeile (optional, {'{port}'} = lokaler Port)</span>
          <input
            class="in"
            bind:value={f.property}
            placeholder={'spring.datasource.url=jdbc:postgresql://localhost:{port}/db'}
            autocomplete="off"
          />
        </label>
        <button type="button" class="lnk mut remove" onclick={() => draft.forwards.splice(i, 1)}>Entfernen</button>
        <!-- Außerhalb der Beschriftung, sonst zählen die Vorschläge zum Feldnamen. -->
        <datalist id="ports-{i}">
          {#each service?.ports ?? [] as p (p.port)}<option value={p.port}>{p.name ?? ''}</option>{/each}
        </datalist>
      </div>
    {/each}
    <div><button type="button" class="btn" onclick={addDraftForward}>+ Forward</button></div>
  </div>
</form>
