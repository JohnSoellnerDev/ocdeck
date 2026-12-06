<script lang="ts">
  // Der offene Dialog. Für jeden entsteht eine eigene Instanz (`{#key}` in App), die ihn beim Erzeugen
  // festhält, statt ihn aus `ui.dialog` abzuleiten: Was ein Dialog nach einer Antwort noch liest oder
  // schließt, gilt so ihm selbst, auch wenn er bis dahin zu ist. Ein abgeleiteter Wert eines schon
  // entfernten Blocks dagegen ist in Svelte nicht verlässlich (Warnung `derived_inert`).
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
