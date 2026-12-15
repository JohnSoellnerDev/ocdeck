<script lang="ts">
  // An icon button for something that can't be undone. The first click asks, only the second one
  // acts. It stays the same button, so focus and mouse pointer are not lost.
  import { dismiss } from './dismiss';
  import Icon, { type IconName } from './Icon.svelte';

  type Props = {
    icon: IconName;
    /** Name of the button before the confirmation. */
    label: string;
    title?: string;
    /** The confirmation question, which is also the button's text. */
    confirm: string;
    danger?: boolean;
    /** Blocks the confirmation, for example while another action is running. */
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
</script>

<button
  {@attach armed && dismiss(() => (armed = false))}
  class={armed ? (danger ? 'btn sm danger' : 'btn sm') : 'icon'}
  aria-label={armed ? undefined : label}
  title={armed ? undefined : title}
  disabled={armed && disabled}
  onclick={click}
>
  {#if armed}{confirm}{:else}<Icon name={icon} size={14} />{/if}
</button>
