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
  let button = $state<HTMLButtonElement>();

  // Solange die Rückfrage steht, nimmt ein Klick daneben sie zurück (Safari gibt Knöpfen beim Klick
  // keinen Fokus, `blur` allein reicht dort nicht), und Escape nimmt sie zurück statt den Dialog
  // dahinter zu schließen.
  $effect(() => {
    if (!armed) return;
    const disarm = (e: Event) => {
      if (e instanceof KeyboardEvent) {
        if (e.key !== 'Escape') return;
        e.stopPropagation();
      } else if (button?.contains(e.target as Node)) {
        return;
      }
      armed = false;
    };
    window.addEventListener('pointerdown', disarm, true);
    window.addEventListener('keydown', disarm, true);
    return () => {
      window.removeEventListener('pointerdown', disarm, true);
      window.removeEventListener('keydown', disarm, true);
    };
  });

  function click() {
    if (!armed) {
      armed = true;
      return;
    }
    armed = false;
    onconfirm();
  }
</script>

<button
  bind:this={button}
  class={armed ? (danger ? 'btn sm danger' : 'btn sm') : 'icon'}
  aria-label={armed ? undefined : label}
  title={armed ? undefined : title}
  disabled={armed && disabled}
  onclick={click}
  onblur={() => (armed = false)}
>
  {#if armed}{confirm}{:else}<Icon name={icon} size={14} />{/if}
</button>
