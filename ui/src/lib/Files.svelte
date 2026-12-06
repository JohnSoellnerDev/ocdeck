<script lang="ts">
  // Dateien in einem Container: links der Baum, rechts der gewählte Ordner oder die gewählte Datei.
  // Lesen und Herunterladen geht immer, Ändern, Hochladen und Löschen nur außerhalb
  // schreibgeschützter Cluster.
  import { untrack } from 'svelte';
  import { api, files, inApp, type FileTarget } from './api';
  import { attempt, errorText, notify } from './feedback.svelte';
  import FileEditor from './FileEditor.svelte';
  import FileEntryLabel from './FileEntryLabel.svelte';
  import { ancestors, baseName, join, parent } from './filepath';
  import FolderView from './FolderView.svelte';
  import Icon from './Icon.svelte';
  import { Newest } from './latest';
  import Modal from './Modal.svelte';
  import { isProtected, type PodSession } from './state.svelte';
  import type { FileEntry, Listing } from './types';
  import { Uploads } from './uploads.svelte';

  let { session, onclose }: { session: PodSession; onclose: () => void } = $props();

  // Der Pod bleibt, solange der Dialog offen ist; gewechselt wird nur der Container.
  let container = $state(untrack(() => session.containers[0] ?? ''));
  const target = $derived<FileTarget>({ context: session.context, namespace: session.namespace, name: session.pod, container });
  const locked = $derived(isProtected(session.context));

  let dirs = $state<Record<string, Listing>>({});
  let open = $state<Record<string, boolean>>({});
  /** Ordner, die gerade gelesen werden, mit dem Abruf, auf den man warten kann. Er sagt, ob er geklappt hat. */
  let loading = $state<Record<string, Promise<boolean> | undefined>>({});
  let problem = $state<string | null>(null);
  let starting = $state(true);
  let refreshing = $state(false);

  /**
   * Gewählter Ordner oder gewählte Datei. Jede Wahl ist ein neues Objekt; die Ansicht rechts entsteht
   * dafür neu (`{#key}`), auch wenn dieselbe Datei noch einmal gewählt wird.
   */
  let selection = $state.raw({ path: '/', dir: true });
  let editor = $state<ReturnType<typeof FileEditor>>();
  /** Was nach einer Rückfrage zu ungespeicherten Änderungen geschehen soll. */
  let pending = $state<(() => void) | null>(null);
  let jump = $state('');
  // Jeder Neubeginn (anderer Container, erneuter Versuch) sagt den vorigen ab.
  const beginRequest = new Newest();

  const uploads = new Uploads((at, dir) => {
    // Ein Upload in einen Container, der nicht mehr gezeigt wird, ändert am Baum nichts.
    if (at.container === container) void reload([dir]);
  });

  /** Liest Ordner ein, alle in einem Aufruf; wird einer schon gelesen, gilt dieser Abruf. */
  const load = (paths: string[]) => read(paths.filter((p) => !loading[p]), paths);

  /** Liest Ordner auf jeden Fall neu, etwa nach einer Änderung, die ein laufender Abruf nicht mehr sieht. */
  const reload = (paths: string[]) => read(paths, paths);

  /**
   * Fragt `wanted` ab und wartet, bis alle `paths` gelesen sind; sagt, ob dabei kein Abruf scheiterte.
   * Für jeden Ordner gilt nur der letzte Abruf; nach einem Neubeginn (`loading = {}`) keiner der alten mehr.
   */
  async function read(wanted: string[], paths: string[]): Promise<boolean> {
    if (wanted.length > 0) {
      const job: Promise<boolean> = files
        .list(target, [...new Set(wanted)])
        .then(
          (r) => {
            for (const l of r.listings) if (loading[l.path] === job) dirs[l.path] = l;
            return true;
          },
          (e) => {
            if (wanted.some((p) => loading[p] === job)) notify(errorText(e), 'err');
            return false;
          },
        )
        .finally(() => {
          for (const p of wanted) if (loading[p] === job) delete loading[p];
        });
      for (const p of wanted) loading[p] = job;
    }
    const done = await Promise.all(paths.map((p) => loading[p]));
    return !done.includes(false);
  }

  /** Beginnt im Arbeitsverzeichnis des Containers, mit dem Weg dorthin aufgeklappt. */
  function begin() {
    dirs = {};
    open = {};
    loading = {};
    problem = null;
    starting = true;
    selection = { path: '/', dir: true };
    // Abgesagt wird nur das Anwenden. Bis dahin fragt der Abruf nur, und zwar den Container, mit dem er begann.
    const at = target;
    void beginRequest.run(
      async () => {
        const [work, root] = (await files.list(at, ['.', '/'])).listings;
        const between = ancestors(work.path).filter((p) => p !== '/' && p !== work.path);
        let rest: Listing[] = [];
        let failed: string | null = null;
        // Scheitert der Weg dorthin, beginnt die Ansicht trotzdem; der Baum bleibt dort leer.
        if (between.length > 0) {
          try {
            rest = (await files.list(at, between)).listings;
          } catch (e) {
            failed = errorText(e);
          }
        }
        return { work, listings: [root, work, ...rest], failed };
      },
      ({ work, listings, failed }) => {
        for (const l of listings) dirs[l.path] = l;
        for (const p of ancestors(work.path)) open[p] = true;
        selection = { path: work.path, dir: true };
        starting = false;
        if (failed) notify(failed, 'err');
      },
      {
        fail: (e) => {
          problem = errorText(e);
          starting = false;
        },
      },
    );
  }

  begin();

  /** Fragt nach, bevor ungespeicherte Änderungen verloren gingen. */
  function guard(action: () => void) {
    if (editor?.hasChanges()) pending = action;
    else action();
  }

  function openDir(path: string, toggle = false) {
    if (toggle && selection.dir && selection.path === path) {
      open[path] = !open[path];
      return;
    }
    selection = { path, dir: true };
    for (const p of ancestors(path)) open[p] = true;
    // Der gewählte Ordner kommt immer frisch, der Weg dorthin aus dem, was schon geladen ist.
    void load([...ancestors(path).filter((p) => !dirs[p]), path]);
  }

  function openFile(path: string) {
    selection = { path, dir: false };
    const dir = parent(path);
    for (const p of ancestors(dir)) open[p] = true;
    void load(ancestors(dir).filter((p) => !dirs[p]));
  }

  function pick(path: string, entry: FileEntry, toggle = false) {
    if (entry.kind === 'dir') guard(() => openDir(path, toggle));
    else guard(() => openFile(path));
  }

  function toggle(path: string) {
    open[path] = !open[path];
    if (open[path] && !dirs[path]) void load([path]);
  }

  /** Springt zu einem eingetippten Pfad, Ordner oder Datei. */
  async function go(e: SubmitEvent) {
    e.preventDefault();
    let path = jump.trim();
    if (!path.startsWith('/')) {
      notify('Bitte einen Pfad ab „/“ angeben', 'err');
      return;
    }
    if (path.length > 1) path = path.replace(/\/+$/, '');
    if (path === '/') return guard(() => openDir('/'));
    const dir = parent(path);
    // Den Fehler hat `read` schon gemeldet; eine Meldung hier verdrängte ihn. Eine ältere Liste des Ordners
    // gilt dann nicht mehr.
    if (!(await load([dir]))) return;
    const listing = dirs[dir];
    // Fehlt sie trotzdem, hat die Ansicht inzwischen neu begonnen oder ein neuerer Abruf den Ordner übernommen.
    if (!listing) return;
    const entry = listing.entries.find((x) => x.name === baseName(path));
    if (!entry) {
      notify(listing.error ?? `${path} gibt es nicht`, 'err');
      return;
    }
    jump = '';
    pick(path, entry);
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
    delete dirs[path];
    if (selection.path === path || selection.path.startsWith(path + '/')) selection = { path: parent(path), dir: true };
    await reload([parent(path)]);
  }

  async function refresh() {
    refreshing = true;
    const folder = selection.dir ? selection.path : parent(selection.path);
    const visible = Object.keys(dirs).filter((p) => open[p] || p === folder);
    // Zugeklappte Ordner werden beim nächsten Aufklappen frisch gelesen.
    for (const p of Object.keys(dirs)) if (!visible.includes(p)) delete dirs[p];
    await reload(visible);
    if (!editor?.hasChanges()) await editor?.reload();
    refreshing = false;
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
      begin();
    });
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet branch(dir: string, depth: number)}
  {@const l = dirs[dir]}
  {#if l?.error}
    <div class="hint err" style:padding-left="{depth * 14 + 24}px">{l.error}</div>
  {:else if l}
    {#each l.entries as e (e.name)}
      {@const p = join(dir, e.name)}
      <div class="node" class:on={selection.path === p} style:padding-left="{depth * 14}px">
        {#if e.kind === 'dir'}
          <button class="toggle" class:open={open[p]} tabindex="-1" aria-label={open[p] ? 'Zuklappen' : 'Aufklappen'} onclick={() => toggle(p)}>
            <Icon name="chevron" size={12} />
          </button>
        {:else}
          <span class="toggle"></span>
        {/if}
        <button class="name" data-path={p} title={p} onclick={() => pick(p, e, true)}><FileEntryLabel entry={e} /></button>
      </div>
      {#if e.kind === 'dir' && open[p]}{@render branch(p, depth + 1)}{/if}
    {/each}
    {#if l.entries.length === 0}
      <div class="hint faint" style:padding-left="{depth * 14 + 24}px">leer</div>
    {/if}
  {:else if loading[dir]}
    <div class="hint faint" style:padding-left="{depth * 14 + 24}px">lädt …</div>
  {/if}
{/snippet}

{#snippet crumbs(path: string)}
  <nav class="crumbs" aria-label="Pfad">
    {#each ancestors(path) as p, i (p)}
      {#if i > 1}<span class="faint">/</span>{/if}
      <button onclick={() => guard(() => openDir(p))}>{i === 0 ? '/' : baseName(p)}</button>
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
      <button class="icon" class:spin={refreshing} aria-label="Aktualisieren" title="Aktualisieren" onclick={refresh}>
        <Icon name="refresh" />
      </button>
      <button class="icon" aria-label="Dateien schließen" onclick={() => guard(onclose)}><Icon name="x" /></button>
    </header>

    {#if pending}
      <div class="bar">
        <span class="grow">Änderungen an <code>{baseName(selection.path)}</code> sind nicht gespeichert.</span>
        <button class="btn sm pri" disabled={editor?.isSaving()} onclick={saveAndContinue}>Speichern</button>
        <button class="btn sm" onclick={discardAndContinue}>Verwerfen</button>
        <button class="lnk" onclick={() => (pending = null)}>Abbrechen</button>
      </div>
    {/if}

    {#if problem}
      <div class="empty fempty">
        <span class="err">{problem}</span>
        <button class="btn sm" onclick={begin}>Erneut versuchen</button>
      </div>
    {:else if starting}
      <div class="empty fempty">lädt …</div>
    {:else}
      <div class="body">
        <div class="treepane">
          <form class="jump" onsubmit={go}>
            <input class="in" bind:value={jump} placeholder="Gehe zu /pfad" aria-label="Pfad öffnen" spellcheck="false" />
          </form>
          <div class="tree" role="tree" aria-label="Ordner">
            <div class="node" class:on={selection.path === '/'}>
              <button class="toggle" class:open={open['/']} tabindex="-1" aria-label="Wurzel aufklappen" onclick={() => toggle('/')}>
                <Icon name="chevron" size={12} />
              </button>
              <button class="name" data-path="/" onclick={() => guard(() => openDir('/', true))}>
                <FileEntryLabel entry={{ name: '/', kind: 'dir', link: false }} />
              </button>
            </div>
            {#if open['/']}{@render branch('/', 1)}{/if}
          </div>
        </div>

        {#key selection}
          {#if selection.dir}
            <FolderView
              {target}
              path={selection.path}
              listing={dirs[selection.path]}
              loading={!!loading[selection.path]}
              {locked}
              {crumbs}
              onpick={pick}
              ondownload={download}
              onremove={remove}
              {uploads}
              onchanged={async (dir) => {
                await reload([dir]);
              }}
            />
          {:else}
            <FileEditor
              bind:this={editor}
              {target}
              path={selection.path}
              {locked}
              {crumbs}
              ondownload={() => download(selection.path, false)}
              onremove={() => remove(selection.path, false)}
              onsaved={(path) => void reload([parent(path)])}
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
