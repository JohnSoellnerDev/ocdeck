<script lang="ts">
  // Ein kleines ⓘ mit einer Erklärung, die beim Überfahren, beim Fokus oder per Klick erscheint.
  // So bleibt die Oberfläche kurz, und wer mehr wissen will, findet es an der Stelle.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    label = 'Mehr dazu',
    tone = 'plain',
    children,
  }: { label?: string; tone?: 'plain' | 'warn'; children: Snippet } = $props();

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
    const close = (e: Event) => {
      if (e.type === 'keydown' && (e as KeyboardEvent).key !== 'Escape') return;
      if (e.type === 'pointerdown' && (button?.contains(e.target as Node) || tip?.contains(e.target as Node))) return;
      // Escape schließt erst die Erklärung, nicht gleich den Dialog dahinter.
      if (e.type === 'keydown') e.stopPropagation();
      pinned = false;
      hover = false;
    };
    window.addEventListener('pointerdown', close, true);
    window.addEventListener('keydown', close, true);
    window.addEventListener('scroll', place, true);
    window.addEventListener('resize', place);
    return () => {
      window.removeEventListener('pointerdown', close, true);
      window.removeEventListener('keydown', close, true);
      window.removeEventListener('scroll', place, true);
      window.removeEventListener('resize', place);
    };
  });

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
  type="button"
  class="info {tone}"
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
  <Icon name={tone === 'warn' ? 'warn' : 'info'} size={14} />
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
