<script lang="ts">
  // A file in the file view. Read, edit, save. Each selected file gets a new instance,
  // so whatever belonged to the previous one is gone.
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
    /** After saving, so the folder shows the new size and time. */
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

  /** Reads the file again, for example after it was changed in the container. */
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
    // Applies to this file, even if the selection has moved on by the time the response arrives.
    const at = path;
    try {
      const written = await files.write(target, at, text, { expect: force ? null : saved.modified });
      saved.text = text;
      saved.size = written.size;
      saved.modified = written.modified;
      conflict = false;
      notify('Saved');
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

<section class="fmain" aria-label="File {path}">
  <div class="fhead">
    {@render crumbs(path)}
    {#if file}
      <span class="fmeta">{byteSize(file.size)}{file.modified !== null ? ` · ${dateTime(file.modified)}` : ''}</span>
    {/if}
    <span class="sp"></span>
    {#if dirty}
      <button class="lnk" onclick={discard}>Discard</button>
      <button class="btn sm pri" disabled={saving} onclick={() => save()}>{saving ? 'Saving …' : 'Save'}</button>
    {/if}
    <button class="icon" aria-label="Download" title="Download" onclick={ondownload}>
      <Icon name="down" size={15} />
    </button>
    {#if !locked}
      <ConfirmButton icon="trash" label="Delete file" confirm="Confirm delete" danger onconfirm={onremove} />
    {/if}
  </div>

  {#if conflict}
    <div class="banner warn">
      The file was changed in the container in the meantime.
      <button class="btn sm" onclick={reload}>Reload</button>
      <button class="lnk" onclick={() => save(true)}>Overwrite anyway</button>
    </div>
  {/if}
  {#if problem}<div class="banner err">{problem}</div>{/if}

  {#if file}
    {#if file.text !== null}
      {#if !editable}
        <div class="locknote">
          <Icon name="lock" size={12} />
          {locked ? 'Read-only cluster. You can only read.' : 'Read-only. The user in the container may not change this file.'}
        </div>
      {/if}
      <textarea
        class="editor"
        bind:value={draft}
        readonly={!editable}
        spellcheck="false"
        autocomplete="off"
        wrap="off"
        aria-label="Content of {baseName(path)}"
      ></textarea>
    {:else}
      <div class="empty fempty">
        <Icon name="file" size={28} />
        <p>{file.too_large ? `The file is too large to show (${byteSize(file.size)}).` : 'The file contains no text.'}</p>
        <button class="btn" onclick={ondownload}><Icon name="down" size={13} />Download</button>
      </div>
    {/if}
  {:else if loading}
    <div class="empty fempty">loading …</div>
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
