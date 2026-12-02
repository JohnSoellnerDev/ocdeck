<script lang="ts">
  // Schnellsuche (⌘K): Profile öffnen oder schalten, Namespaces und Cluster anspringen.
  import { onMount } from 'svelte';
  import { api } from './api';
  import {
    attempt,
    newDraft,
    openNamespace,
    profileRunning,
    selectContext,
    selectProfile,
    toggleProfile,
    ui,
  } from './state.svelte';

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
    all.push({ key: 'import', label: 'Profil importieren', hint: 'Aktion', run: () => (ui.importing = true) });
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
    ui.palette = false;
    item.run();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') ui.palette = false;
    else if (e.key === 'Enter') choose(items[index]);
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const step = e.key === 'ArrowDown' ? 1 : -1;
      index = Math.max(0, Math.min(items.length - 1, index + step));
      list?.children[index]?.scrollIntoView({ block: 'nearest' });
    }
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={(e) => e.target === e.currentTarget && (ui.palette = false)}>
  <div class="palette" role="dialog" aria-label="Schnellsuche">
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
</div>
