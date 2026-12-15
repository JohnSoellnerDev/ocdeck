<script lang="ts">
  // The dimmed background under a dialog. The caller passes the window with `role="dialog"` and
  // `tabindex="-1"` as content, so the caller's own styles apply to it.
  import type { Snippet } from 'svelte';

  type Props = {
    /** Without it, neither Escape nor a click outside closes the dialog. The dialog handles that itself then. */
    onclose?: () => void;
    /** Distance of the window from the top edge. Tall windows need less than the usual 15vh. */
    top?: string;
    children: Snippet;
  };

  let { onclose, top, children }: Props = $props();
  let backdrop = $state<HTMLElement>();
  // Remembered on creation, before the dialog takes the focus itself.
  const opener = document.activeElement;

  $effect(() => {
    const own = backdrop;
    if (!own) return;
    // Focus moves into the window. Screen readers announce it, and Tab starts inside it.
    const box = own.querySelector<HTMLElement>('[role="dialog"]');
    if (box && !box.contains(document.activeElement)) box.focus();
    return () => {
      // Back to whatever opened the dialog, unless focus has moved somewhere else in the meantime.
      const now = document.activeElement;
      const lost = !now || now === document.body || own.contains(now);
      if (lost && opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  });
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && onclose?.()} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" style:padding-top={top} bind:this={backdrop} onclick={(e) => e.target === e.currentTarget && onclose?.()}>
  {@render children()}
</div>

<style>
  /* Only what you reach with Tab needs the outline. The window itself only gets focus when it opens. */
  .backdrop > :global([role='dialog']:focus) {
    outline: none;
  }
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: flex;
    justify-content: center;
    align-items: flex-start;
    padding-top: 15vh;
    background: rgba(0, 0, 0, 0.3);
  }
</style>
