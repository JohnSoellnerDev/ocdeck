<script lang="ts">
  // Eine Datei in der Dateiansicht: lesen, bearbeiten, speichern. Für jede gewählte Datei entsteht eine
  // neue Instanz; was zur vorigen gehörte, ist damit weg.
  import { onMount, type Snippet } from 'svelte';
  import { ApiError, files, type FileTarget } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import { errorText, notify } from './feedback.svelte';
  import { baseName } from './filepath';
  import { byteSize, dateTime } from './format';
  import Icon from './Icon.svelte';
  import { Newest } from './latest';
  import type { FileContent } from './types';

  type Props = {
    target: FileTarget;
    path: string;
    locked: boolean;
    crumbs: Snippet<[string]>;
    ondownload: () => void;
    onremove: () => void;
    /** Nach dem Speichern, damit der Ordner Größe und Zeit neu zeigt. */
    onsaved: (path: string) => void;
  };

  let { target, path, locked, crumbs, ondownload, onremove, onsaved }: Props = $props();

  let file = $state<FileContent | null>(null);
  let problem = $state<string | null>(null);
  let loading = $state(false);
  let draft = $state('');
  let saving = $state(false);
  let conflict = $state(false);
  const reading = new Newest();

  const dirty = $derived(file?.text != null && draft !== file.text);
  const editable = $derived(!locked && !!file?.writable && file.text != null);

  export function hasChanges() {
    return dirty;
  }

  export function isSaving() {
    return saving;
  }

  export function discard() {
    draft = file?.text ?? '';
  }

  /** Liest die Datei neu, etwa nachdem sie im Container geändert wurde. */
  export function reload(): Promise<void> {
    file = null;
    problem = null;
    conflict = false;
    loading = true;
    return reading.run(
      () => files.read(target, path),
      (content) => {
        file = content;
        draft = content.text ?? '';
        loading = false;
      },
      {
        fail: (e) => {
          problem = errorText(e);
          loading = false;
        },
      },
    );
  }

  export async function save(force = false): Promise<boolean> {
    const saved = file;
    if (!saved || !editable || saving) return false;
    saving = true;
    const text = draft;
    // Gilt dieser Datei, auch wenn die Auswahl bis zur Antwort schon weiter ist.
    const at = path;
    try {
      const written = await files.write(target, at, text, { expect: force ? null : saved.modified });
      saved.text = text;
      saved.size = written.size;
      saved.modified = written.modified;
      conflict = false;
      notify('Gespeichert');
      onsaved(at);
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.kind === 'conflict') conflict = true;
      else notify(errorText(e), 'err');
      return false;
    } finally {
      saving = false;
    }
  }

  onMount(() => {
    void reload();
    return () => reading.cancel();
  });
</script>

<section class="fmain" aria-label="Datei {path}">
  <div class="fhead">
    {@render crumbs(path)}
    {#if file}
      <span class="fmeta">{byteSize(file.size)}{file.modified !== null ? ` · ${dateTime(file.modified)}` : ''}</span>
    {/if}
    <span class="sp"></span>
    {#if dirty}
      <button class="lnk" onclick={discard}>Verwerfen</button>
      <button class="btn sm pri" disabled={saving} onclick={() => save()}>{saving ? 'Speichert …' : 'Speichern'}</button>
    {/if}
    <button class="icon" aria-label="Herunterladen" title="Herunterladen" onclick={ondownload}>
      <Icon name="down" size={15} />
    </button>
    {#if !locked}
      <ConfirmButton icon="trash" label="Datei löschen" confirm="Wirklich löschen?" danger onconfirm={onremove} />
    {/if}
  </div>

  {#if conflict}
    <div class="banner warn">
      Die Datei wurde inzwischen im Container geändert.
      <button class="btn sm" onclick={reload}>Neu laden</button>
      <button class="lnk" onclick={() => save(true)}>Trotzdem überschreiben</button>
    </div>
  {/if}
  {#if problem}<div class="banner err">{problem}</div>{/if}

  {#if file}
    {#if file.text !== null}
      {#if !editable}
        <div class="locknote">
          <Icon name="lock" size={12} />
          {locked ? 'Schreibgeschützter Cluster: nur lesen.' : 'Nur lesbar: Der Benutzer im Container darf diese Datei nicht ändern.'}
        </div>
      {/if}
      <textarea
        class="editor"
        bind:value={draft}
        readonly={!editable}
        spellcheck="false"
        autocomplete="off"
        wrap="off"
        aria-label="Inhalt von {baseName(path)}"
      ></textarea>
    {:else}
      <div class="empty fempty">
        <Icon name="file" size={28} />
        <p>{file.too_large ? `Die Datei ist zu groß für die Ansicht (${byteSize(file.size)}).` : 'Die Datei enthält keinen Text.'}</p>
        <button class="btn" onclick={ondownload}><Icon name="down" size={13} />Herunterladen</button>
      </div>
    {/if}
  {:else if loading}
    <div class="empty fempty faint">lädt …</div>
  {/if}
</section>

<style>
  .locknote {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 16px;
    border-bottom: 1px solid var(--line);
    font-size: var(--fs-sm);
    color: var(--fg2);
  }
  .editor {
    flex: 1;
    min-height: 0;
    width: 100%;
    margin: 0;
    padding: 12px 16px;
    border: 0;
    outline: 0;
    resize: none;
    background: var(--code);
    color: var(--fg);
    font-family: var(--mono);
    font-size: var(--fs-md);
    line-height: 1.55;
    tab-size: 4;
    white-space: pre;
  }
  .editor[readonly] {
    color: var(--fg2);
  }
</style>
