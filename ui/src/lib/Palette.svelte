<script lang="ts">
  // Schnellsuche (⌘K): Profile öffnen oder schalten, Namespaces und Cluster anspringen.
  import { onMount } from 'svelte';
  import { api } from './api';
  import { newDraft } from './draft';
  import { attempt } from './feedback.svelte';
  import Modal from './Modal.svelte';
  import { openNamespace, profileRunning, selectContext, selectProfile, toggleProfile, ui } from './state.svelte';

  let { onclose }: { onclose: () => void } = $props();

  type Item = { key: string; label: string; hint: string; run: () => void };

  let query = $state('');
  let index = $state(0);
  let namespaces = $state<string[]>([]);
  let input = $state<HTMLInputElement>();
  let list = $state<HTMLElement>();

  onMount(() => {
    input?.focus();
    if (!ui.context) return;
    api.namespaces(ui.context).then(
      (r) => (namespaces = r.namespaces.map((n) => n.name)),
      () => (namespaces = []),
    );
  });

  const items = $derived.by(() => {
    const all: Item[] = [];
    for (const p of ui.profiles) {
      all.push({ key: `open:${p.id}`, label: p.name, hint: 'Profil', run: () => selectProfile(p.id) });
      all.push({
        key: `toggle:${p.id}`,
        label: `${p.name} ${profileRunning(p) ? 'stoppen' : 'starten'}`,
        hint: 'Aktion',
        run: () => void attempt(() => toggleProfile(p)),
      });
    }
    all.push({ key: 'new', label: 'Neues Profil', hint: 'Aktion', run: () => newDraft() });
    all.push({ key: 'import', label: 'Profil importieren', hint: 'Aktion', run: () => (ui.dialog = { kind: 'import' }) });
    for (const n of namespaces) all.push({ key: `ns:${n}`, label: n, hint: 'Namespace', run: () => openNamespace(n) });
    for (const c of ui.contexts) {
      if (c.name !== ui.context) {
        all.push({ key: `ctx:${c.name}`, label: c.name, hint: 'Cluster', run: () => selectContext(c.name) });
      }
    }
    const needle = query.trim().toLowerCase();
    return needle ? all.filter((i) => `${i.label} ${i.hint}`.toLowerCase().includes(needle)) : all;
  });

  function choose(item: Item | undefined) {
    if (!item) return;
    onclose();
    item.run();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Enter') choose(items[index]);
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const step = e.key === 'ArrowDown' ? 1 : -1;
      index = Math.max(0, Math.min(items.length - 1, index + step));
      list?.children[index]?.scrollIntoView({ block: 'nearest' });
    }
  }
</script>

<Modal {onclose}>
  <div class="win palette" role="dialog" aria-label="Schnellsuche" tabindex="-1">
    <input
      bind:this={input}
      bind:value={query}
      oninput={() => (index = 0)}
      onkeydown={onKey}
      placeholder="Profil, Namespace oder Aktion"
      aria-label="Schnellsuche"
      autocomplete="off"
    />
    <div class="results" bind:this={list}>
      {#each items as item, i (item.key)}
        <button class="result" class:on={i === index} onclick={() => choose(item)} onmousemove={() => (index = i)}>
          <span class="grow ell">{item.label}</span>
          <span class="hint">{item.hint}</span>
        </button>
      {:else}
        <div class="result faint">Nichts gefunden</div>
      {/each}
    </div>
  </div>
</Modal>

<style>
  .palette {
    width: min(540px, calc(100vw - 32px));
    overflow: hidden;
  }
  .palette input {
    width: 100%;
    height: 48px;
    padding: 0 18px;
    border: 0;
    border-bottom: 1px solid var(--line);
    outline: 0;
    background: none;
    font-size: var(--fs-xl);
  }
  .palette input::placeholder {
    color: var(--fg3);
  }
  .results {
    max-height: 330px;
    padding: 6px;
    overflow: auto;
  }
  .result {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    height: 34px;
    padding: 0 12px;
    border: 0;
    border-radius: var(--r-md);
    background: none;
    text-align: left;
  }
  .result.on {
    background: var(--active);
  }
  .hint {
    font-size: var(--fs-sm);
    color: var(--fg3);
  }
</style>
