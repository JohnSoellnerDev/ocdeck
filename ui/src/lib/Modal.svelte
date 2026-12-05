<script lang="ts">
  // Der abgedunkelte Hintergrund unter einem Dialog. Das Fenster mit `role="dialog"` gibt der Aufrufer
  // selbst als Inhalt, damit dessen eigene Stile darauf greifen.
  import type { Snippet } from 'svelte';

  type Props = {
    /** Fehlt es, schließen weder Escape noch ein Klick daneben; dann regelt der Dialog das selbst. */
    onclose?: () => void;
    children: Snippet;
  };

  let { onclose, children }: Props = $props();
  let backdrop = $state<HTMLElement>();
  // Beim Erzeugen gemerkt, bevor der Dialog selbst den Fokus nimmt.
  const opener = document.activeElement;

  $effect(() => {
    const own = backdrop;
    if (!own) return;
    // Tab soll im Dialog weitergehen, nicht auf der Seite dahinter.
    if (!own.contains(document.activeElement)) own.focus();
    return () => {
      // Zurück zu dem, was den Dialog geöffnet hat, außer der Fokus ist inzwischen woanders hingegangen.
      const now = document.activeElement;
      const lost = !now || now === document.body || own.contains(now);
      if (lost && opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  });
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && onclose?.()} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" tabindex="-1" bind:this={backdrop} onclick={(e) => e.target === e.currentTarget && onclose?.()}>
  {@render children()}
</div>

<style>
  .backdrop:focus {
    outline: none;
  }
</style>
