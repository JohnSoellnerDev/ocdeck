<script lang="ts">
  // Dateien in einem Container: links der Baum, rechts der gewählte Ordner oder die gewählte Datei.
  // Lesen und Herunterladen geht immer, Ändern, Hochladen und Löschen nur außerhalb
  // schreibgeschützter Cluster.
  import { onMount, untrack } from 'svelte';
  import { api, files, inApp, type FileTarget } from './api';
  import { attempt, notify } from './feedback.svelte';
  import FileEditor from './FileEditor.svelte';
  import FileEntryLabel from './FileEntryLabel.svelte';
  import { ancestors, baseName, join, parent } from './filepath';
  import { FileTree } from './filetree.svelte';
  import FolderView from './FolderView.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import { isProtected, type PodSession } from './state.svelte';
  import type { FileEntry } from './types';
  import { Uploads } from './uploads.svelte';

  let { session, onclose }: { session: PodSession; onclose: () => void } = $props();

  // Der Pod bleibt, solange der Dialog offen ist; gewechselt wird nur der Container.
  let container = $state(untrack(() => session.containers[0] ?? ''));
  const target = $derived<FileTarget>({ context: session.context, namespace: session.namespace, name: session.pod, container });
  const locked = $derived(isProtected(session.context));

  const tree = new FileTree({
    target: () => target,
    list: (t, paths) => files.list(t, paths),
    onError: (msg) => notify(msg, 'err'),
  });
  let editor = $state<ReturnType<typeof FileEditor>>();
  /** Was nach einer Rückfrage zu ungespeicherten Änderungen geschehen soll. */
  let pending = $state<(() => void) | null>(null);
  let jump = $state('');

  const uploads = new Uploads((at, dir) => {
    // Ein Upload in einen Container, der nicht mehr gezeigt wird, ändert am Baum nichts.
    if (at.container === container) void tree.reload([dir]);
  });

  void tree.begin();
  // Nach dem Schließen ändert kein Abruf mehr etwas.
  onMount(() => () => tree.cancel());

  /** Fragt nach, bevor ungespeicherte Änderungen verloren gingen. */
  function guard(action: () => void) {
    if (editor?.hasChanges()) pending = action;
    else action();
  }

  function pick(path: string, entry: FileEntry, toggle = false) {
    if (entry.kind === 'dir') guard(() => tree.openDir(path, toggle));
    else guard(() => tree.openFile(path));
  }

  /** Springt zu einem eingetippten Pfad, Ordner oder Datei. */
  async function go(e: SubmitEvent) {
    e.preventDefault();
    const res = await tree.resolve(jump);
    if (!res) return;
    if (res.kind === 'root') return guard(() => tree.openDir('/'));
    jump = '';
    pick(res.path, res.entry);
  }

  async function saveAndContinue() {
    const next = pending;
    if (await editor?.save()) {
      pending = null;
      next?.();
    }
  }

  function discardAndContinue() {
    const next = pending;
    pending = null;
    editor?.discard();
    next?.();
  }

  async function download(path: string, dir: boolean) {
    await attempt(async () => {
      const { url } = await files.link(target, path, dir);
      if (inApp) {
        // Die Fenster-Hülle speichert keine Downloads; der Standardbrowser übernimmt.
        await api.openUrl(location.origin + url);
        return;
      }
      const a = document.createElement('a');
      a.href = url;
      a.download = '';
      document.body.append(a);
      a.click();
      a.remove();
      notify('Download gestartet');
    });
  }

  async function remove(path: string, dir: boolean) {
    if (!(await attempt(() => files.remove(target, path, dir)))) return;
    notify(dir ? 'Ordner gelöscht' : 'Datei gelöscht');
    await tree.afterRemove(path);
  }

  function refresh() {
    return tree.refresh(async () => {
      if (!editor?.hasChanges()) await editor?.reload();
    });
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (pending) pending = null;
      else guard(onclose);
    } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's' && editor) {
      e.preventDefault();
      if (editor.hasChanges()) void editor.save();
    }
  }

  function changeContainer(e: Event) {
    const select = e.currentTarget as HTMLSelectElement;
    const next = select.value;
    // Erst nach der Rückfrage wechseln.
    select.value = container;
    guard(() => {
      container = next;
      void tree.begin();
    });
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet branch(dir: string, depth: number)}
  {@const l = tree.dirs[dir]}
  {#if l?.error}
    <div class="hint err" style:padding-left="{depth * 14 + 24}px">{l.error}</div>
  {:else if l}
    {#each l.entries as e (e.name)}
      {@const p = join(dir, e.name)}
      <div class="node" class:on={tree.selection.path === p} style:padding-left="{depth * 14}px">
        {#if e.kind === 'dir'}
          <button class="toggle" class:open={tree.open[p]} tabindex="-1" aria-label={tree.open[p] ? 'Zuklappen' : 'Aufklappen'} onclick={() => tree.toggle(p)}>
            <Icon name="chevron" size={12} />
          </button>
        {:else}
          <span class="toggle"></span>
        {/if}
        <button class="name" data-path={p} title={p} onclick={() => pick(p, e, true)}><FileEntryLabel entry={e} /></button>
      </div>
      {#if e.kind === 'dir' && tree.open[p]}{@render branch(p, depth + 1)}{/if}
    {/each}
    {#if l.entries.length === 0}
      <div class="hint faint" style:padding-left="{depth * 14 + 24}px">leer</div>
    {/if}
  {:else if tree.loading[dir]}
    <div class="hint faint" style:padding-left="{depth * 14 + 24}px">lädt …</div>
  {/if}
{/snippet}

{#snippet crumbs(path: string)}
  <nav class="crumbs" aria-label="Pfad">
    {#each ancestors(path) as p, i (p)}
      {#if i > 1}<span class="faint">/</span>{/if}
      <button onclick={() => guard(() => tree.openDir(p))}>{i === 0 ? '/' : baseName(p)}</button>
    {/each}
  </nav>
{/snippet}

<!-- Escape und Schließen regelt `onKey`: erst Rückfragen schließen, und Ungespeichertes nicht verwerfen. -->
<Modal top="5vh">
  <div class="win filewin" role="dialog" aria-label="Dateien" tabindex="-1">
    <header class="row">
      <Icon name="folder" />
      <code class="grow ell">{session.pod}</code>
      {#if locked}<span class="lock" title="Schreibgeschützter Cluster: nur lesen"><Icon name="lock" size={13} /></span>{/if}
      {#if session.containers.length > 1}
        <select class="in sm fit" aria-label="Container" value={container} onchange={changeContainer}>
          {#each session.containers as c (c)}<option value={c}>{c}</option>{/each}
        </select>
      {/if}
      <button class="icon" class:spin={tree.refreshing} aria-label="Aktualisieren" title="Aktualisieren" onclick={refresh}>
        <Icon name="refresh" />
      </button>
      <button class="icon" aria-label="Dateien schließen" onclick={() => guard(onclose)}><Icon name="x" /></button>
    </header>

    {#if pending}
      <div class="bar">
        <span class="grow">Änderungen an <code>{baseName(tree.selection.path)}</code> sind nicht gespeichert.</span>
        <button class="btn sm pri" disabled={editor?.isSaving()} onclick={saveAndContinue}>Speichern</button>
        <button class="btn sm" onclick={discardAndContinue}>Verwerfen</button>
        <button class="lnk" onclick={() => (pending = null)}>Abbrechen</button>
      </div>
    {/if}

    {#if tree.problem}
      <div class="empty fempty">
        <span class="err">{tree.problem}</span>
        <button class="btn sm" onclick={() => void tree.begin()}>Erneut versuchen</button>
      </div>
    {:else if tree.starting}
      <div class="empty fempty">lädt …</div>
    {:else}
      <div class="body">
        <div class="treepane">
          <form class="jump" onsubmit={go}>
            <input class="in" bind:value={jump} placeholder="Gehe zu /pfad" aria-label="Pfad öffnen" spellcheck="false" />
          </form>
          <div class="tree" role="tree" aria-label="Ordner">
            <div class="node" class:on={tree.selection.path === '/'}>
              <button class="toggle" class:open={tree.open['/']} tabindex="-1" aria-label="Wurzel aufklappen" onclick={() => tree.toggle('/')}>
                <Icon name="chevron" size={12} />
              </button>
              <button class="name" data-path="/" onclick={() => guard(() => tree.openDir('/', true))}>
                <FileEntryLabel entry={{ name: '/', kind: 'dir', link: false }} />
              </button>
            </div>
            {#if tree.open['/']}{@render branch('/', 1)}{/if}
          </div>
        </div>

        {#key tree.selection}
          {#if tree.selection.dir}
            <FolderView
              {target}
              path={tree.selection.path}
              listing={tree.dirs[tree.selection.path]}
              loading={!!tree.loading[tree.selection.path]}
              {locked}
              {crumbs}
              onpick={pick}
              ondownload={download}
              onremove={remove}
              {uploads}
              onchanged={(dir) => tree.reload([dir])}
            />
          {:else}
            <FileEditor
              bind:this={editor}
              {target}
              path={tree.selection.path}
              {locked}
              {crumbs}
              ondownload={() => download(tree.selection.path, false)}
              onremove={() => remove(tree.selection.path, false)}
              onsaved={(path) => void tree.reload([parent(path)])}
            />
          {/if}
        {/key}
      </div>
    {/if}
  </div>
</Modal>

<style>
  .filewin {
    display: flex;
    flex-direction: column;
    width: min(1180px, calc(100vw - 48px));
    height: min(780px, 90vh);
    overflow: hidden;
  }
  .filewin > header {
    padding: 8px 10px 8px 14px;
    border-bottom: 1px solid var(--line);
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 14px;
    border-bottom: 1px solid var(--line);
    background: color-mix(in srgb, var(--warn) 12%, var(--bg));
  }
  .body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 280px minmax(0, 1fr);
  }
  .treepane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-right: 1px solid var(--line);
    background: var(--side);
  }
  .jump {
    padding: 10px 10px 6px;
  }
  .jump .in {
    height: 30px;
    font-family: var(--mono);
    font-size: var(--fs-sm);
  }
  .tree {
    flex: 1;
    min-height: 0;
    padding: 2px 6px 14px;
    overflow: auto;
  }
  .node {
    display: flex;
    align-items: center;
    height: 26px;
    border-radius: var(--r-sm);
  }
  .node:hover {
    background: var(--hover);
  }
  .node.on {
    background: var(--active);
  }
  .toggle {
    display: grid;
    place-items: center;
    width: 18px;
    height: 22px;
    flex: none;
    padding: 0;
    border: 0;
    background: none;
    color: var(--fg3);
  }
  .toggle :global(svg) {
    transform: rotate(-90deg);
    transition: transform 0.12s;
  }
  .toggle.open :global(svg) {
    transform: none;
  }
  .name {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: 1;
    min-width: 0;
    height: 100%;
    padding: 0 6px 0 2px;
    border: 0;
    background: none;
    font-size: var(--fs-md);
    text-align: left;
  }
  .node.on .name {
    font-weight: 550;
  }
  .hint {
    padding: 3px 8px;
    font-size: var(--fs-sm);
  }
  .crumbs {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    min-width: 0;
    font-family: var(--mono);
    font-size: var(--fs-md);
  }
  .crumbs button {
    padding: 2px 4px;
    border: 0;
    border-radius: var(--r-xs);
    background: none;
    color: var(--fg2);
  }
  .crumbs button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  .crumbs button:last-of-type {
    color: var(--fg);
    font-weight: 600;
  }
</style>
