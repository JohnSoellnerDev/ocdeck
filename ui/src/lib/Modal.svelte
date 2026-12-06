<script lang="ts">
  // Der abgedunkelte Hintergrund unter einem Dialog. Das Fenster mit `role="dialog"` und `tabindex="-1"`
  // gibt der Aufrufer selbst als Inhalt, damit dessen eigene Stile darauf greifen.
  import type { Snippet } from 'svelte';

  type Props = {
    /** Fehlt es, schließen weder Escape noch ein Klick daneben; dann regelt der Dialog das selbst. */
    onclose?: () => void;
    /** Abstand des Fensters vom oberen Rand; hohe Fenster brauchen weniger als die üblichen 15vh. */
    top?: string;
    children: Snippet;
  };

  let { onclose, top, children }: Props = $props();
  let backdrop = $state<HTMLElement>();
  // Beim Erzeugen gemerkt, bevor der Dialog selbst den Fokus nimmt.
  const opener = document.activeElement;

  $effect(() => {
    const own = backdrop;
    if (!own) return;
    // Der Fokus kommt ins Fenster: Screenreader sagen es an, und Tab beginnt darin.
    const box = own.querySelector<HTMLElement>('[role="dialog"]');
    if (box && !box.contains(document.activeElement)) box.focus();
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
<div class="backdrop" style:padding-top={top} bind:this={backdrop} onclick={(e) => e.target === e.currentTarget && onclose?.()}>
  {@render children()}
</div>

<style>
  /* Den Rahmen braucht nur, was man mit Tab erreicht; das Fenster selbst bekommt den Fokus nur beim Öffnen. */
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
