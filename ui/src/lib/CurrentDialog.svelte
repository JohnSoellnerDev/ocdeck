<script lang="ts">
  // The open dialog. Each one gets its own instance (`{#key}` in App) that holds on to it when created,
  // instead of deriving it from `ui.dialog`. What a dialog still reads or closes after a response then
  // applies to itself, even if it has been closed by then. A derived value of a block that is already
  // removed is not reliable in Svelte (warning `derived_inert`).
  import { untrack } from 'svelte';
  import Files from './Files.svelte';
  import ImportProfile from './ImportProfile.svelte';
  import LocalDialog from './LocalDialog.svelte';
  import Loggers from './Loggers.svelte';
  import Palette from './Palette.svelte';
  import { closeDialog, type Dialog } from './state.svelte';
  import Terminal from './Terminal.svelte';

  let { dialog }: { dialog: Dialog } = $props();
  const d = untrack(() => dialog);
  const close = () => closeDialog(d);
</script>

{#if d.kind === 'palette'}
  <Palette onclose={close} />
{:else if d.kind === 'import'}
  <ImportProfile onclose={close} />
{:else if d.kind === 'shell'}
  <Terminal session={d.session} onclose={close} />
{:else if d.kind === 'files'}
  <Files session={d.session} onclose={close} />
{:else if d.kind === 'loggers'}
  <Loggers context={d.context} namespace={d.namespace} workload={d.workload} onclose={close} />
{:else if d.kind === 'local'}
  <LocalDialog context={d.context} namespace={d.namespace} workload={d.workload} onclose={close} />
{/if}
