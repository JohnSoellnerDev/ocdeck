<script lang="ts">
  // Ein Ordner in der Dateiansicht: seine Einträge, dazu Hochladen (auch per Ziehen), neuer Ordner und
  // Löschen. Für jeden gewählten Ordner entsteht eine neue Instanz.
  import type { Snippet } from 'svelte';
  import { ApiError, files, type FileTarget } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import { dropzone } from './dropzone';
  import { attempt, errorText, notify } from './feedback.svelte';
  import FileEntryLabel from './FileEntryLabel.svelte';
  import { join, validName } from './filepath';
  import { byteSize, dateTime } from './format';
  import Icon from './Icon.svelte';
  import type { FileEntry, Listing } from './types';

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
    /** Einen Ordner neu lesen, nachdem sich darin etwas geändert hat. */
    onchanged: (dir: string) => Promise<void>;
  };

  let { target, path, listing, loading, locked, crumbs, onpick, ondownload, onremove, onchanged }: Props = $props();

  let newFolder = $state<string | null>(null);
  let uploading = $state(0);
  /** Hochgeladene Dateien, deren Namen es im Ordner schon gab. */
  let clashes = $state<{ dir: string; files: File[] } | null>(null);
  let dragging = $state(false);
  let picker = $state<HTMLInputElement>();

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

  async function upload(list: File[], dir: string, replace = false) {
    if (list.length === 0) return;
    const clashed: File[] = [];
    let done = 0;
    uploading += list.length;
    for (const f of list) {
      try {
        await files.write(target, join(dir, f.name), f, { create: !replace });
        done += 1;
      } catch (e) {
        if (e instanceof ApiError && e.kind === 'conflict' && !replace) clashed.push(f);
        else notify(`${f.name}: ${errorText(e)}`, 'err');
      } finally {
        uploading -= 1;
      }
    }
    if (done > 0) notify(done === 1 ? 'Hochgeladen' : `${done} Dateien hochgeladen`);
    clashes = clashed.length > 0 ? { dir, files: clashed } : null;
    await onchanged(dir);
  }

  function replaceClashes() {
    if (!clashes) return;
    const { dir, files: list } = clashes;
    clashes = null;
    void upload(list, dir, true);
  }

  function pickFiles(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    void upload([...(input.files ?? [])], path);
    input.value = '';
  }

  function drop(data: DataTransfer) {
    if ([...data.items].some((i) => i.webkitGetAsEntry?.()?.isDirectory)) {
      notify('Ordner lassen sich nicht hochladen, nur einzelne Dateien', 'err');
      return;
    }
    void upload([...data.files], path);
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
    {#if uploading > 0}<span class="fmeta">lädt hoch …</span>{/if}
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
    <form class="fnew" onsubmit={makeFolder}>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="in" bind:value={newFolder} placeholder="Name des neuen Ordners" aria-label="Name des neuen Ordners" autofocus />
      <button class="btn sm pri">Anlegen</button>
      <button type="button" class="lnk" onclick={() => (newFolder = null)}>Abbrechen</button>
    </form>
  {/if}
  {#if clashes}
    <div class="banner warn">
      {clashes.files.length === 1 ? `„${clashes.files[0].name}“ gibt es` : `${clashes.files.length} Dateien gibt es`} in diesem Ordner schon.
      <button class="btn sm" onclick={replaceClashes}>Ersetzen</button>
      <button class="lnk" onclick={() => (clashes = null)}>Überspringen</button>
    </div>
  {/if}
  {#if listing?.error}<div class="banner err">{listing.error}</div>{/if}

  <div class="flist">
    {#if listing && !listing.error}
      <div class="fcols"><span>Name</span><span class="num">Größe</span><span>Geändert</span><span>Rechte</span><span>Besitzer</span><span></span></div>
      {#each listing.entries as e (e.name)}
        {@const p = join(path, e.name)}
        <div class="frow" class:dim={e.name.startsWith('.')} data-entry={e.name}>
          <button class="fname" onclick={() => onpick(p, e)}><FileEntryLabel entry={e} /></button>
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
        <p class="faint fpad">Der Ordner ist leer.{locked ? '' : ' Dateien hierher ziehen, um sie hochzuladen.'}</p>
      {/each}
      {#if listing.truncated}<p class="faint fpad">Es werden nur die ersten 5000 Einträge gezeigt.</p>{/if}
    {:else if loading}
      <p class="faint fpad">lädt …</p>
    {/if}
  </div>
</section>
