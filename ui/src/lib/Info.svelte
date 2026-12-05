<script lang="ts">
  // Ein kleines ⓘ mit einer Erklärung, die beim Überfahren, beim Fokus oder per Klick erscheint.
  import type { Snippet } from 'svelte';
  import { dismiss } from './dismiss';
  import Icon from './Icon.svelte';

  let { label = 'Mehr dazu', children }: { label?: string; children: Snippet } = $props();

  let button = $state<HTMLButtonElement>();
  let tip = $state<HTMLDivElement>();
  let hover = $state(false);
  let pinned = $state(false);
  let spot = $state({ top: 0, left: 0 });
  let timer: ReturnType<typeof setTimeout> | undefined;
  const id = `info-${Math.random().toString(36).slice(2, 9)}`;
  const open = $derived(hover || pinned);

  /** Unter dem Icon, sonst darüber; nie über den Rand des Fensters. */
  function place() {
    if (!button || !tip) return;
    const b = button.getBoundingClientRect();
    const t = tip.getBoundingClientRect();
    const left = Math.max(8, Math.min(b.left - 14, window.innerWidth - t.width - 8));
    const below = b.bottom + 8;
    const top = below + t.height > window.innerHeight - 8 ? Math.max(8, b.top - t.height - 8) : below;
    spot = { top, left };
  }

  $effect(() => {
    if (!open || !tip) return;
    place();
    window.addEventListener('scroll', place, true);
    window.addEventListener('resize', place);
    return () => {
      window.removeEventListener('scroll', place, true);
      window.removeEventListener('resize', place);
    };
  });

  function close() {
    pinned = false;
    hover = false;
  }

  function enter() {
    clearTimeout(timer);
    timer = setTimeout(() => (hover = true), 120);
  }
  function leave() {
    clearTimeout(timer);
    timer = setTimeout(() => (hover = false), 100);
  }
</script>

<button
  bind:this={button}
  {@attach open && dismiss(close, () => [tip])}
  type="button"
  class="info"
  class:open
  aria-label={label}
  aria-expanded={open}
  aria-describedby={open ? id : undefined}
  onclick={(e) => {
    e.stopPropagation();
    e.preventDefault();
    pinned = !pinned;
  }}
  onpointerenter={enter}
  onpointerleave={leave}
  onfocus={() => (hover = true)}
  onblur={() => (hover = false)}
>
  <Icon name="info" size={14} />
</button>
{#if open}
  <div
    bind:this={tip}
    {id}
    class="infotip"
    role="tooltip"
    style="top: {spot.top}px; left: {spot.left}px"
    onpointerenter={enter}
    onpointerleave={leave}
  >
    {@render children()}
  </div>
{/if}

<style>
  .info {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    padding: 0;
    flex: none;
    border: 0;
    border-radius: 50%;
    background: none;
    color: var(--fg3);
  }
  .info:hover,
  .info.open,
  .info:focus-visible {
    color: var(--accent);
    background: var(--hover);
  }
  /* Die Erklärung hängt im DOM bei ihrem ⓘ, etwa in einem Gruppenkopf in Großbuchstaben (.lsgroup);
     deshalb setzt sie Schrift und Umbruch zurück. */
  .infotip {
    position: fixed;
    z-index: 60;
    display: flex;
    flex-direction: column;
    gap: 6px;
    width: max-content;
    max-width: min(340px, calc(100vw - 16px));
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    background: var(--bg);
    box-shadow: var(--shadow);
    color: var(--fg);
    font-size: var(--fs-sm);
    font-weight: 400;
    line-height: 1.5;
    text-align: left;
    text-transform: none;
    letter-spacing: 0;
    white-space: normal;
  }
  /* Der Inhalt kommt vom Aufrufer und trägt dessen Klasse. */
  .infotip :global(code) {
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
</style>
