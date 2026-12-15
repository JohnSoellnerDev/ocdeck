<script lang="ts">
  // Form for creating and editing a profile.
  // Namespaces and Services of the selected cluster are loaded as suggestions.
  // A row can point to an address outside instead of a Service. It then names the pod it runs through.
  import { onMount } from 'svelte';
  import { api } from './api';
  import { addDraftForward, rematchDraft, saveDraft, suggestLocalPort, type Draft, type DraftForward } from './draft';
  import { attempt, errorText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import { latest } from './latest';
  import { ui } from './state.svelte';
  import type { ServiceInfo, WorkloadInfo } from './types';

  // The editor is only shown while there is a draft. The empty stand-in covers the moment
  // when the draft is already gone but the view is still being torn down.
  const EMPTY: Draft = { id: null, name: '', context: '', namespace: '', forwards: [], properties_file: '' };
  const draft = $derived(ui.draft ?? EMPTY);

  let namespaces = $state<string[]>([]);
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
    return latest(
      () => api.namespaces(context),
      (r) => (namespaces = r.namespaces),
      { fail: () => (namespaces = []) },
    );
  });

  let firstLoad = true;
  $effect(() => {
    const context = draft.context;
    const namespace = draft.namespace.trim();
    services = [];
    if (!context || !validNamespace(namespace)) return;
    // Load right away on open. After that wait briefly, so not every keystroke triggers a request.
    const delay = firstLoad ? 0 : 350;
    firstLoad = false;
    return latest(
      () => api.services(context, namespace),
      (r) => {
        services = r.services;
        // Catch up on targets that were typed before the Services arrived.
        draft.forwards.forEach(targetChosen);
      },
      // Without suggestions, the target can still be entered by hand.
      { fail: () => (services = []), delay },
    );
  });

  // Suggestions for “via”. Only load them once there is a row with an external address.
  const anyExternal = $derived(draft.forwards.some((f) => f.external));
  $effect(() => {
    const context = draft.context;
    const namespace = draft.namespace.trim();
    workloads = [];
    if (!anyExternal || !context || !validNamespace(namespace)) return;
    return latest(
      () => api.workloads(context, namespace),
      (r) => (workloads = r.workloads),
      { fail: () => (workloads = []), delay: 350 },
    );
  });

  const otherLocalPorts = (f: DraftForward) => draft.forwards.filter((o) => o !== f).flatMap((o) => (o.local_port ? [o.local_port] : []));

  /** For an external address, suggest the local port as soon as the port is known. */
  function portChosen(f: DraftForward) {
    if (!f.external || f.remote_port == null || f.local_port != null) return;
    f.local_port = suggestLocalPort(f.remote_port, otherLocalPorts(f));
  }

  const serviceOf = (target: string) => services.find((s) => `svc/${s.name}` === target.trim());

  /** After a Service is chosen, prefill the ports that are still empty. */
  function targetChosen(f: DraftForward) {
    if (f.external) return;
    const service = serviceOf(f.target);
    if (!service || service.ports.length === 0) return;
    if (f.remote_port == null) f.remote_port = service.ports[0].port;
    if (f.local_port == null) f.local_port = suggestLocalPort(f.remote_port, otherLocalPorts(f));
  }

  async function save() {
    saving = true;
    problem = null;
    try {
      await saveDraft();
    } catch (e) {
      problem = errorText(e);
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
    <input class="title" bind:this={nameInput} bind:value={draft.name} placeholder="Profile name" aria-label="Name" />
    <button type="button" class="btn" onclick={() => (ui.draft = null)}>Cancel</button>
    <button class="btn pri" disabled={saving}>Save</button>
  </header>

  {#if problem}<div class="banner err">{problem}</div>{/if}
  {#if draft.origin}
    {#if draft.origin.matched}
      <div class="banner">
        Imported. Check cluster, namespace and forwards, then save. You enter a properties file yourself.
      </div>
    {:else}
      <div class="banner warn">
        You don't have a context for the cluster <code>{draft.origin.server || draft.origin.cluster}</code> yet. Log in
        first, then search again:
        <div class="cmdline">
          <code>oc login {draft.origin.server}</code>
          <button type="button" class="btn sm" onclick={() => void attempt(rematchDraft)}>Search again</button>
        </div>
      </div>
    {/if}
  {/if}

  <div class="pair">
    <label class="field">
      <span>Cluster</span>
      <select class="in" bind:value={draft.context}>
        {#if !ui.contexts.some((c) => c.name === draft.context)}
          <option value={draft.context}>{draft.context || 'Choose a context'}</option>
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
      <span>Properties file</span>
      <input
        class="in mono"
        bind:value={draft.properties_file}
        placeholder="~/project/src/test/resources/application-local.properties"
        autocomplete="off"
      />
    </label>
  </div>
  <datalist id="ns-options">
    {#each namespaces as n (n)}<option value={n}></option>{/each}
  </datalist>
  <datalist id="target-options">
    {#each services as s (s.name)}<option value="svc/{s.name}"></option>{/each}
  </datalist>
  <datalist id="via-options">
    {#each workloads as w (w.kind + w.name)}<option value="{w.kind}/{w.name}"></option>{/each}
  </datalist>

  {#if draft.forwards.length > 0}
    <div class="cols">
      <span>Target</span>
      <span>Port</span>
      <span>Local</span>
      <span title={'{port} = local port · {secret:name/key} and {configmap:name/key} = value from the namespace'}>Property</span>
      <span></span>
    </div>
  {/if}
  {#each draft.forwards as f, i (i)}
    {@const service = f.external ? undefined : serviceOf(f.target)}
    <div class="fwedit" class:ext={f.external}>
      {#if f.external}
        <div class="stack">
          <input class="in mono" aria-label="Address" bind:value={f.host} placeholder="10.20.30.40" autocomplete="off" spellcheck="false" />
          <div class="via">
            <span>via</span>
            <input class="in mono" aria-label="Via pod" bind:value={f.target} list="via-options" placeholder="deploy/…" autocomplete="off" />
          </div>
        </div>
        <input
          class="in mono"
          aria-label="Port at the address"
          type="number"
          min="1"
          max="65535"
          bind:value={f.remote_port}
          onchange={() => portChosen(f)}
        />
      {:else}
        <input
          class="in mono"
          aria-label="Target"
          bind:value={f.target}
          list="target-options"
          placeholder="svc/…"
          autocomplete="off"
          onchange={() => targetChosen(f)}
        />
        <input class="in mono" aria-label="Port in the cluster" type="number" min="1" max="65535" bind:value={f.remote_port} list="ports-{i}" />
      {/if}
      <input class="in mono" aria-label="Local port" type="number" min="1" max="65535" bind:value={f.local_port} />
      <input
        class="in mono"
        aria-label="Property"
        bind:value={f.property}
        placeholder={'name=http://localhost:{port}'}
        autocomplete="off"
      />
      <button type="button" class="icon" aria-label="Remove forward" title="Remove" onclick={() => draft.forwards.splice(i, 1)}>
        <Icon name="x" size={14} />
      </button>
      <datalist id="ports-{i}">
        {#each service?.ports ?? [] as p (p.port)}<option value={p.port}>{p.name ?? ''}</option>{/each}
      </datalist>
    </div>
  {/each}
  <div class="row adds">
    <button type="button" class="addrow" onclick={() => addDraftForward()}><Icon name="plus" size={14} />Forward</button>
    <button type="button" class="addrow" onclick={() => addDraftForward(true)}><Icon name="plus" size={14} />External address</button>
  </div>
</form>

<style>
  .title {
    flex: 1;
    min-width: 0;
    padding: 0;
    border: 0;
    outline: 0;
    background: none;
    font-size: var(--fs-2xl);
    font-weight: 650;
    letter-spacing: -0.015em;
  }
  .title::placeholder {
    color: var(--fg3);
  }
  .title:hover,
  .title:focus {
    box-shadow: 0 1px 0 var(--line);
  }
  .pair {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
    margin-bottom: 28px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 5px;
    min-width: 0;
  }
  .field > span,
  .cols {
    font-size: var(--fs-sm);
    color: var(--fg2);
  }
  .cols,
  .fwedit {
    display: grid;
    grid-template-columns: minmax(130px, 1.2fr) 78px 78px minmax(150px, 2fr) 26px;
    gap: 8px;
    align-items: center;
  }
  .cols {
    padding: 0 1px 6px;
  }
  .fwedit {
    margin-bottom: 8px;
  }
  /* Row with an external address. The address, and below it the pod it runs through. */
  .fwedit.ext {
    align-items: start;
  }
  .fwedit.ext > .icon {
    margin-top: 3px;
  }
  .stack {
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  .via {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    padding-left: 10px;
  }
  .via span {
    font-size: var(--fs-sm);
    color: var(--fg3);
  }
  .adds {
    gap: 18px;
  }
  .field.span {
    grid-column: 1 / -1;
  }
  .cmdline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 12px;
    margin-top: 8px;
  }
  .cmdline code {
    white-space: nowrap;
  }
</style>
