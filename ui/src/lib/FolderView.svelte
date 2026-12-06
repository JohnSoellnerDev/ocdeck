<script lang="ts">
  // Ein Ordner in der Dateiansicht: seine Einträge, dazu Hochladen (auch per Ziehen), neuer Ordner und
  // Löschen. Für jeden gewählten Ordner entsteht eine neue Instanz.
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
    /** Einen Ordner neu lesen, nachdem sich darin etwas geändert hat. */
    onchanged: (dir: string) => Promise<unknown>;
  };

  let { target, path, listing, loading, locked, crumbs, onpick, ondownload, onremove, uploads, onchanged }: Props = $props();

  let newFolder = $state<string | null>(null);
  let dragging = $state(false);
  let picker = $state<HTMLInputElement>();

  /** Mehr Einträge eines Ordners liefert der Kern nicht (`MAX_ENTRIES` in src/files.rs). */
  const MAX_ENTRIES = 5000;

  const clashed = $derived(uploads.clashesIn(target, path));
  const owner = (e: FileEntry) => [e.user, e.group].filter(Boolean).join(':');

  async function makeFolder(e: SubmitEvent) {
    e.preventDefault();
    const name = (newFolder ?? '').trim();
    if (!validName(name)) {
      notify('Bitte einen Namen ohne „/“ angeben', 'err');
      return;
    }
    // Gilt diesem Ordner, auch wenn die Auswahl bis zur Antwort schon weiter ist.
    const dir = path;
    if (await attempt(() => files.mkdir(target, join(dir, name)))) {
      newFolder = null;
      notify('Ordner angelegt');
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
      notify('Ordner lassen sich nicht hochladen, nur einzelne Dateien', 'err');
      return;
    }
    void uploads.put(target, path, [...data.files]);
  }

  function onKey(e: KeyboardEvent) {
    if (newFolder === null || e.key !== 'Escape') return;
    // Escape schließt erst das Namensfeld, nicht gleich die Dateiansicht.
    e.stopPropagation();
    newFolder = null;
  }
</script>

<svelte:window onkeydowncapture={onKey} />

<section
  class="fmain"
  class:drop={dragging}
  aria-label="Ordner {path}"
  {@attach !locked && dropzone({ over: (on) => (dragging = on), drop })}
>
  <div class="fhead">
    {@render crumbs(path)}
    <span class="sp"></span>
    {#if uploads.running > 0}<span class="fmeta">lädt hoch …</span>{/if}
    {#if !locked}
      <input bind:this={picker} type="file" multiple hidden onchange={pickFiles} />
      <button class="btn sm" disabled={!!listing?.error} onclick={() => picker?.click()}><Icon name="up" size={13} />Hochladen</button>
      <button class="icon" aria-label="Neuer Ordner" title="Neuer Ordner" disabled={!!listing?.error} onclick={() => (newFolder = '')}>
        <Icon name="folderplus" size={15} />
      </button>
    {/if}
    {#if path !== '/'}
      <button class="icon" aria-label="Ordner als .tar herunterladen" title="Als .tar herunterladen" onclick={() => ondownload(path, true)}>
        <Icon name="down" size={15} />
      </button>
      {#if !locked}
        <ConfirmButton icon="trash" label="Ordner löschen" confirm="Ordner samt Inhalt löschen?" danger onconfirm={() => onremove(path, true)} />
      {/if}
    {/if}
  </div>

  {#if newFolder !== null}
    <form class="new" onsubmit={makeFolder}>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="in" bind:value={newFolder} placeholder="Name des neuen Ordners" aria-label="Name des neuen Ordners" autofocus />
      <button class="btn sm pri">Anlegen</button>
      <button type="button" class="lnk" onclick={() => (newFolder = null)}>Abbrechen</button>
    </form>
  {/if}
  {#if clashed}
    <div class="banner warn">
      {clashed.length === 1 ? `„${clashed[0].name}“ gibt es` : `${clashed.length} Dateien gibt es`} in diesem Ordner schon.
      <button class="btn sm" onclick={() => uploads.replaceClashes(target, path)}>Ersetzen</button>
      <button class="lnk" onclick={() => uploads.skipClashes(target, path)}>Überspringen</button>
    </div>
  {/if}
  {#if listing?.error}<div class="banner err">{listing.error}</div>{/if}

  <div class="list">
    {#if listing && !listing.error}
      <div class="cols"><span>Name</span><span class="num">Größe</span><span>Geändert</span><span>Rechte</span><span>Besitzer</span><span></span></div>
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
              <button class="icon" aria-label="{e.name} herunterladen" title="Herunterladen" onclick={() => ondownload(p, false)}>
                <Icon name="down" size={14} />
              </button>
            {/if}
            {#if !locked && e.kind !== 'dir'}
              <ConfirmButton icon="trash" label="{e.name} löschen" title="Löschen" confirm="Löschen?" danger onconfirm={() => onremove(p, false)} />
            {/if}
          </span>
        </div>
      {:else}
        <p class="faint pad">Der Ordner ist leer.{locked ? '' : ' Dateien hierher ziehen, um sie hochzuladen.'}</p>
      {/each}
      {#if listing.truncated}<p class="faint pad">Es werden nur die ersten {MAX_ENTRIES} Einträge gezeigt.</p>{/if}
    {:else if loading}
      <p class="faint pad">lädt …</p>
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
