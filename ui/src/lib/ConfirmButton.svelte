<script lang="ts">
  // Ein Icon-Knopf für etwas, das sich nicht zurücknehmen lässt: Der erste Klick fragt, erst der zweite
  // handelt. Es bleibt derselbe Knopf, damit Fokus und Mauszeiger nicht verloren gehen.
  import Icon, { type IconName } from './Icon.svelte';

  type Props = {
    icon: IconName;
    /** Name des Knopfs vor der Rückfrage. */
    label: string;
    title?: string;
    /** Die Rückfrage, zugleich der Text des Knopfs. */
    confirm: string;
    danger?: boolean;
    /** Sperrt die Bestätigung, etwa solange eine andere Aktion läuft. */
    disabled?: boolean;
    onconfirm: () => void;
  };

  let { icon, label, title = label, confirm, danger = false, disabled = false, onconfirm }: Props = $props();
  let armed = $state(false);

  function click() {
    if (!armed) {
      armed = true;
      return;
    }
    armed = false;
    onconfirm();
  }

  function onKey(e: KeyboardEvent) {
    if (!armed || e.key !== 'Escape') return;
    // Escape nimmt erst die Rückfrage zurück, nicht gleich den Dialog dahinter.
    e.stopPropagation();
    armed = false;
  }
</script>

<svelte:window onkeydowncapture={onKey} />

<button
  class={armed ? (danger ? 'btn sm danger' : 'btn sm') : 'icon'}
  aria-label={armed ? undefined : label}
  title={armed ? undefined : title}
  disabled={armed && disabled}
  onclick={click}
  onblur={() => (armed = false)}
>
  {#if armed}{confirm}{:else}<Icon name={icon} size={14} />{/if}
</button>
