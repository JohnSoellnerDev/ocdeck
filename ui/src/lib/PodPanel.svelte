<script lang="ts">
  // Details zu einem Pod: Container mit Zustand und dem Ende des vorherigen Laufs, darunter die Ereignisse.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Icon from './Icon.svelte';
  import { age, attempt, describe, imageTag, isProtected, notify, showLogs, ui } from './state.svelte';
  import type { EventInfo, PodDetail } from './types';

  let { context, namespace, name, reload }: { context: string; namespace: string; name: string; reload: () => void } = $props();

  let detail = $state<PodDetail | null>(null);
  let events = $state<EventInfo[]>([]);
  let problem = $state<string | null>(null);
  let confirmDelete = $state(false);
  let now = $state(Date.now());

  const locked = $derived(isProtected(context));
  const tone = $derived(detail ? (detail.severity === 'error' ? 'err' : detail.severity) : 'mut');

  $effect(() => {
    const pod = name;
    let current = true;
    untrack(() => {
      detail = null;
      events = [];
      problem = null;
      confirmDelete = false;
    });
    const load = async () => {
      try {
        const r = await api.pod(context, namespace, pod);
        if (!current) return;
        detail = r.pod;
        events = r.events;
        problem = null;
        now = Date.now();
      } catch (e) {
        if (!current) return;
        const p = describe(e);
        problem = p.kind === 'not_found' ? 'Diesen Pod gibt es nicht mehr.' : p.title;
      }
    };
    void load();
    const timer = setInterval(load, 5000);
    return () => {
      current = false;
      clearInterval(timer);
    };
  });

  function openFiles() {
    if (!detail) return;
    ui.files = { context, namespace, pod: name, containers: detail.containers.filter((c) => !c.init).map((c) => c.name) };
  }

  function openShell() {
    if (!detail) return;
    ui.shell = { context, namespace, pod: name, containers: detail.containers.filter((c) => !c.init).map((c) => c.name) };
  }

  async function remove() {
    confirmDelete = false;
    if (await attempt(() => api.deletePod(context, namespace, name))) {
      notify('Pod wird gelöscht');
      ui.pod = null;
      reload();
    }
  }
</script>

<aside class="panel" aria-label="Pod-Details">
  <header class="row">
    <code class="grow wrap">{name}</code>
    <button class="icon" aria-label="Details schließen" onclick={() => (ui.pod = null)}><Icon name="x" /></button>
  </header>

  {#if problem}<div class="banner err">{problem}</div>{/if}

  {#if detail}
    <div class="sub">
      <span class={tone}>{detail.status}</span> · {detail.ready} bereit · {age(detail.created, now)} alt
    </div>
    <div class="row actions">
      <button class="btn sm" onclick={() => showLogs(name)}>Logs</button>
      {#if detail.restarts > 0}
        <button class="btn sm" onclick={() => showLogs(name, name)}>Vorheriger Lauf</button>
      {/if}
      <button class="btn sm" onclick={openFiles}>Dateien</button>
      {#if !locked}
        <button class="btn sm" onclick={openShell}>Shell</button>
        <span class="sp"></span>
        {#if confirmDelete}
          <button class="btn sm danger" onclick={remove}>Wirklich löschen?</button>
        {:else}
          <button class="icon" aria-label="Pod löschen" title="Pod löschen" onclick={() => (confirmDelete = true)}>
            <Icon name="trash" size={14} />
          </button>
        {/if}
      {/if}
    </div>

    {#each detail.containers as c (c.name)}
      <div class="cont" data-container={c.name}>
        <div class="row">
          <b>{c.name}</b>
          {#if c.init}<span class="faint">init</span>{/if}
          <span class="faint ell" title={c.image}>{imageTag(c.image)}</span>
          <span class="sp"></span>
          <span class={c.state === 'läuft' ? 'mut' : c.state.startsWith('beendet: Completed') ? 'mut' : 'warn'}>{c.state}</span>
        </div>
        {#if c.last}
          <div class="last">
            <span class="err">
              Zuletzt: {c.last.reason}{c.last.exit_code !== null ? `, Exit-Code ${c.last.exit_code}` : ''}
            </span>
            <span class="faint">vor {age(c.last.finished, now)}</span>
          </div>
          {#if c.last.message}<pre class="code">{c.last.message}</pre>{/if}
        {/if}
      </div>
    {/each}

    {#if events.length > 0}
      <div class="label">Ereignisse</div>
      {#each events as e, i (i)}
        <div class="ev">
          <span class={e.warning ? 'warn' : 'mut'}>{e.reason}</span>
          <span class="faint">{e.count > 1 ? `${e.count}× · ` : ''}{age(e.time, now)}</span>
          <div class="evmsg">{e.message}</div>
        </div>
      {/each}
    {/if}
  {/if}
</aside>
