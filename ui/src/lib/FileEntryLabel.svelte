<script lang="ts">
  // Symbol, Name und Verweis-Zeichen eines Eintrags, im Baum wie in der Ordnerliste.
  import Icon from './Icon.svelte';
  import type { FileEntry } from './types';

  let { entry }: { entry: FileEntry } = $props();
</script>

<span class={entry.kind === 'dir' ? 'fico dir' : entry.kind === 'broken' ? 'fico err' : 'fico'}>
  <Icon name={entry.kind === 'dir' ? 'folder' : 'file'} size={14} />
</span>
<span class="ell">{entry.name}</span>
{#if entry.link}<span class="tlink" title="Verweis"><Icon name="link" size={11} /></span>{/if}

<style>
  .tlink {
    display: inline-flex;
    color: var(--fg3);
  }
</style>
