<script lang="ts">
  // A folder in the file view. Its entries, plus upload (also by dragging), new folder and
  // delete. Each selected folder gets a new instance.
  import type { Snippet } from 'svelte';
  import { files, type FileTarget } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import { dropzone } from './dropzone';
  import { attempt, notify } from './feedback.svelte';
  import FileEntryLabel from './FileEntryLabel.svelte';
  import { join, validName } from './filepath';
  import { byteSize, dateTime } from './format';
  import Icon from './Icon.svelte';
  import type { FileEntry, Listing } from './types';
  import type { Uploads } from './uploads.svelte';

  type Props = {
    target: FileTarget;
    path: string;
    listing: Listing | undefined;
    loading: boolean;
    locked: boolean;
    crumbs: Snippet<[string]>;
    onpick: (path: string, entry: FileEntry) => void;
    ondownload: (path: string, dir: boolean) => void;
    onremove: (path: string, dir: boolean) => void;
    uploads: Uploads;
    /** Read a folder again after something in it changed. */
    onchanged: (dir: string) => Promise<unknown>;
  };

  let { target, path, listing, loading, locked, crumbs, onpick, ondownload, onremove, uploads, onchanged }: Props = $props();

  let newFolder = $state<string | null>(null);
  let dragging = $state(false);
  let picker = $state<HTMLInputElement>();

  /** The core returns no more entries of a folder than this (`MAX_ENTRIES` in src/files.rs). */
  const MAX_ENTRIES = 5000;

  const clashed = $derived(uploads.clashesIn(target, path));
  const owner = (e: FileEntry) => [e.user, e.group].filter(Boolean).join(':');

  async function makeFolder(e: SubmitEvent) {
    e.preventDefault();
    const name = (newFolder ?? '').trim();
    if (!validName(name)) {
      notify('Enter a name without “/”', 'err');
      return;
    }
    // Applies to this folder, even if the selection has moved on by the time the response arrives.
    const dir = path;
    if (await attempt(() => files.mkdir(target, join(dir, name)))) {
      newFolder = null;
      notify('Folder created');
      await onchanged(dir);
    }
  }

  function pickFiles(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    void uploads.put(target, path, [...(input.files ?? [])]);
    input.value = '';
  }

  function drop(data: DataTransfer) {
    if ([...data.items].some((i) => i.webkitGetAsEntry?.()?.isDirectory)) {
      notify("Folders can't be uploaded, only single files", 'err');
      return;
    }
    void uploads.put(target, path, [...data.files]);
  }

  function onKey(e: KeyboardEvent) {
    if (newFolder === null || e.key !== 'Escape') return;
    // Escape closes the name field first, not the file view right away.
    e.stopPropagation();
    newFolder = null;
  }
</script>

<svelte:window onkeydowncapture={onKey} />

<section
  class="fmain"
  class:drop={dragging}
  aria-label="Folder {path}"
  {@attach !locked && dropzone({ over: (on) => (dragging = on), drop })}
>
  <div class="fhead">
    {@render crumbs(path)}
    <span class="sp"></span>
    {#if uploads.running > 0}<span class="fmeta">uploading …</span>{/if}
    {#if !locked}
      <input bind:this={picker} type="file" multiple hidden onchange={pickFiles} />
      <button class="btn sm" disabled={!!listing?.error} onclick={() => picker?.click()}><Icon name="up" size={13} />Upload</button>
      <button class="icon" aria-label="New folder" title="New folder" disabled={!!listing?.error} onclick={() => (newFolder = '')}>
        <Icon name="folderplus" size={15} />
      </button>
    {/if}
    {#if path !== '/'}
      <button class="icon" aria-label="Download folder as .tar" title="Download as .tar" onclick={() => ondownload(path, true)}>
        <Icon name="down" size={15} />
      </button>
      {#if !locked}
        <ConfirmButton icon="trash" label="Delete folder" confirm="Delete folder and its contents?" danger onconfirm={() => onremove(path, true)} />
      {/if}
    {/if}
  </div>

  {#if newFolder !== null}
    <form class="new" onsubmit={makeFolder}>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="in" bind:value={newFolder} placeholder="Name of the new folder" aria-label="Name of the new folder" autofocus />
      <button class="btn sm pri">Create</button>
      <button type="button" class="lnk" onclick={() => (newFolder = null)}>Cancel</button>
    </form>
  {/if}
  {#if clashed}
    <div class="banner warn">
      {clashed.length === 1 ? `“${clashed[0].name}” already exists` : `${clashed.length} files already exist`} in this folder.
      <button class="btn sm" onclick={() => uploads.replaceClashes(target, path)}>Replace</button>
      <button class="lnk" onclick={() => uploads.skipClashes(target, path)}>Skip</button>
    </div>
  {/if}
  {#if listing?.error}<div class="banner err">{listing.error}</div>{/if}

  <div class="list">
    {#if listing && !listing.error}
      <div class="cols"><span>Name</span><span class="num">Size</span><span>Modified</span><span>Permissions</span><span>Owner</span><span></span></div>
      {#each listing.entries as e (e.name)}
        {@const p = join(path, e.name)}
        <div class="entry" data-entry={e.name}>
          <button class="name" onclick={() => onpick(p, e)}><FileEntryLabel entry={e} /></button>
          <span class="num mut">{e.kind === 'dir' ? '' : byteSize(e.size)}</span>
          <span class="mut">{dateTime(e.modified)}</span>
          <code class="mut">{e.mode ?? ''}</code>
          <span class="mut ell">{owner(e)}</span>
          <span class="tools">
            {#if e.kind === 'file'}
              <button class="icon" aria-label="Download {e.name}" title="Download" onclick={() => ondownload(p, false)}>
                <Icon name="down" size={14} />
              </button>
            {/if}
            {#if !locked && e.kind !== 'dir'}
              <ConfirmButton icon="trash" label="Delete {e.name}" title="Delete" confirm="Delete?" danger onconfirm={() => onremove(p, false)} />
            {/if}
          </span>
        </div>
      {:else}
        <p class="faint pad">The folder is empty.{locked ? '' : ' Drag files here to upload them.'}</p>
      {/each}
      {#if listing.truncated}<p class="faint pad">Only the first {MAX_ENTRIES} entries are shown.</p>{/if}
    {:else if loading}
      <p class="faint pad">loading …</p>
    {/if}
  </div>
</section>

<style>
  .fmain.drop {
    outline: 2px dashed var(--accent);
    outline-offset: -8px;
    background: color-mix(in srgb, var(--accent) 5%, var(--bg));
  }
  .new {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px 0;
  }
  .new .in {
    max-width: 300px;
    height: 30px;
  }
  .list {
    flex: 1;
    min-height: 0;
    padding: 4px 8px 14px;
    overflow: auto;
  }
  .cols,
  .entry {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 76px 124px 92px minmax(0, 120px) 64px;
    column-gap: 12px;
    align-items: center;
  }
  .cols {
    padding: 8px 8px 4px;
    font-size: var(--fs-sm);
    color: var(--fg2);
  }
  .entry {
    min-height: 32px;
    padding: 0 4px 0 8px;
    border-radius: var(--r-md);
    font-size: var(--fs-md);
  }
  .entry:hover {
    background: var(--hover);
  }
  .entry code {
    font-size: var(--fs-xs);
  }
  .name {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    height: 32px;
    padding: 0;
    border: 0;
    background: none;
    text-align: left;
  }
  .entry .tools {
    justify-content: flex-end;
  }
  .entry:hover .tools {
    opacity: 1;
  }
  .pad {
    padding: 12px 8px;
  }
</style>
