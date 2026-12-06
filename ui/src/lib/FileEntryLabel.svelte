<script lang="ts">
  // Symbol, Name und Verweis-Zeichen eines Eintrags, im Baum wie in der Ordnerliste. Namen mit Punkt vorn
  // sind sonst versteckt und stehen deshalb blasser da.
  import Icon from './Icon.svelte';
  import type { FileEntry } from './types';

  let { entry }: { entry: Pick<FileEntry, 'name' | 'kind' | 'link'> } = $props();
</script>

<span class="ico" class:dir={entry.kind === 'dir'} class:err={entry.kind === 'broken'}>
  <Icon name={entry.kind === 'dir' ? 'folder' : 'file'} size={14} />
</span>
<span class="ell" class:dim={entry.name.startsWith('.')}>{entry.name}</span>
{#if entry.link}<span class="link" title="Verweis"><Icon name="link" size={11} /></span>{/if}

<style>
  .ico {
    display: inline-flex;
    color: var(--fg3);
  }
  .ico.dir {
    color: color-mix(in srgb, var(--accent) 70%, var(--fg2));
  }
  .ico.err {
    color: var(--err);
  }
  .dim {
    color: var(--fg2);
  }
  .link {
    display: inline-flex;
    color: var(--fg3);
  }
</style>
