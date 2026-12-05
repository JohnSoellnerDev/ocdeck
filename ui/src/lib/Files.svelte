<script lang="ts">
  // Dateien in einem Container: links der Baum, rechts der gewählte Ordner oder die gewählte Datei.
  // Lesen und Herunterladen geht immer, Ändern, Hochladen und Löschen nur außerhalb
  // schreibgeschützter Cluster.
  import { untrack } from 'svelte';
  import { api, ApiError, files, inApp, type FileTarget } from './api';
  import { dropzone } from './dropzone';
  import { attempt, errorText, notify } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import { isProtected, ui, type PodSession } from './state.svelte';
  import type { FileContent, FileEntry, Listing } from './types';

  let { session }: { session: PodSession } = $props();

  // Der Pod bleibt, solange der Dialog offen ist; gewechselt wird nur der Container.
  let container = $state(untrack(() => session.containers[0] ?? ''));
  const target = $derived<FileTarget>({ context: session.context, namespace: session.namespace, name: session.pod, container });
  const locked = $derived(isProtected(session.context));

  let dirs = $state<Record<string, Listing>>({});
  let open = $state<Record<string, boolean>>({});
  /** Ordner, die gerade gelesen werden, mit dem Abruf, auf den man warten kann. */
  let loading = $state<Record<string, Promise<void> | undefined>>({});
  let problem = $state<string | null>(null);
  let starting = $state(true);
  let refreshing = $state(false);

  /** Gewählter Ordner oder gewählte Datei. */
  let current = $state('/');
  let currentIsDir = $state(true);
  let file = $state<FileContent | null>(null);
  let fileProblem = $state<string | null>(null);
  let fileLoading = $state(false);
  let draft = $state('');
  let saving = $state(false);
  let conflict = $state(false);
  /** Was nach einer Rückfrage zu ungespeicherten Änderungen geschehen soll. */
  let pending = $state<(() => void) | null>(null);
  let confirmDelete = $state<string | null>(null);
  let newFolder = $state<string | null>(null);
  let uploading = $state(0);
  /** Hochgeladene Dateien, deren Namen es im Ordner schon gab. */
  let clashes = $state<{ dir: string; files: File[] } | null>(null);
  let dragging = $state(false);
  let jump = $state('');
  let picker = $state<HTMLInputElement>();
  // Zählen jeden Neubeginn (anderer Container) und jede andere Auswahl; eine Antwort, die danach noch
  // kommt, gehört zum alten Stand und fällt weg.
  let generation = 0;
  let fileGeneration = 0;

  const dirty = $derived(file?.text != null && draft !== file.text);
  const editable = $derived(!locked && !!file?.writable && file.text != null);
  const folder = $derived(currentIsDir ? current : parent(current));
  const listing = $derived(dirs[folder]);

  const join = (dir: string, name: string) => (dir === '/' ? '/' : dir + '/') + name;
  function parent(path: string): string {
    return path.slice(0, path.lastIndexOf('/')) || '/';
  }
  const baseName = (path: string) => path.slice(path.lastIndexOf('/') + 1) || '/';
  /** `/app/data` → `/`, `/app`, `/app/data`. */
  function ancestors(path: string): string[] {
    const out = ['/'];
    let at = 0;
    while ((at = path.indexOf('/', at + 1)) > 0) out.push(path.slice(0, at));
    if (path !== '/') out.push(path);
    return out;
  }
  const validName = (name: string) => name !== '' && name !== '.' && name !== '..' && !name.includes('/');

  function size(bytes: number | null): string {
    if (bytes === null) return '';
    if (bytes < 1024) return `${bytes} B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let value = bytes / 1024;
    let i = 0;
    while (value >= 1024 && i < units.length - 1) {
      value /= 1024;
      i += 1;
    }
    return `${value.toLocaleString('de-DE', { maximumFractionDigits: value < 10 ? 1 : 0 })} ${units[i]}`;
  }
  const when = (seconds: number | null) =>
    seconds === null ? '' : new Date(seconds * 1000).toLocaleString('de-DE', { dateStyle: 'short', timeStyle: 'short' });
  const owner = (e: FileEntry) => [e.user, e.group].filter(Boolean).join(':');

  /** Liest Ordner ein, alle in einem Aufruf; wird einer schon gelesen, gilt dieser Abruf. */
  const load = (paths: string[]) => read(paths.filter((p) => !loading[p]), paths);

  /** Liest Ordner auf jeden Fall neu, etwa nach einer Änderung, die ein laufender Abruf nicht mehr sieht. */
  const reload = (paths: string[]) => read(paths, paths);

  /**
   * Fragt `wanted` ab und wartet, bis alle `paths` gelesen sind. Für jeden Ordner gilt nur der letzte
   * Abruf; nach einem Neubeginn (`loading = {}`) keiner der alten mehr.
   */
  async function read(wanted: string[], paths: string[]) {
    if (wanted.length > 0) {
      const job: Promise<void> = files
        .list(target, [...new Set(wanted)])
        .then(
          (r) => {
            for (const l of r.listings) if (loading[l.path] === job) dirs[l.path] = l;
          },
          (e) => {
            if (wanted.some((p) => loading[p] === job)) notify(errorText(e), 'err');
          },
        )
        .finally(() => {
          for (const p of wanted) if (loading[p] === job) delete loading[p];
        });
      for (const p of wanted) loading[p] = job;
    }
    await Promise.all(paths.map((p) => loading[p]));
  }

  /** Beginnt im Arbeitsverzeichnis des Containers, mit dem Weg dorthin aufgeklappt. */
  async function begin(t: FileTarget) {
    const mine = ++generation;
    dirs = {};
    open = {};
    loading = {};
    problem = null;
    starting = true;
    file = null;
    current = '/';
    currentIsDir = true;
    try {
      const r = await files.list(t, ['.', '/']);
      if (mine !== generation) return;
      const [work, root] = r.listings;
      dirs['/'] = root;
      dirs[work.path] = work;
      const chain = ancestors(work.path);
      const missing = chain.filter((p) => !dirs[p]);
      if (missing.length > 0) await load(missing);
      if (mine !== generation) return;
      for (const p of chain) open[p] = true;
      current = work.path;
    } catch (e) {
      if (mine === generation) problem = errorText(e);
    } finally {
      if (mine === generation) starting = false;
    }
  }

  $effect(() => {
    const t = target;
    untrack(() => void begin(t));
  });

  /** Fragt nach, bevor ungespeicherte Änderungen verloren gingen. */
  function guard(action: () => void) {
    if (dirty) pending = action;
    else action();
  }

  function clearSelection() {
    file = null;
    fileProblem = null;
    conflict = false;
    confirmDelete = null;
    newFolder = null;
  }

  function openDir(path: string, toggle = false) {
    if (toggle && current === path && currentIsDir) {
      open[path] = !open[path];
      return;
    }
    fileGeneration += 1;
    clearSelection();
    current = path;
    currentIsDir = true;
    for (const p of ancestors(path)) open[p] = true;
    // Der gewählte Ordner kommt immer frisch, der Weg dorthin aus dem, was schon geladen ist.
    void load([...ancestors(path).filter((p) => !dirs[p]), path]);
  }

  async function openFile(path: string) {
    clearSelection();
    current = path;
    currentIsDir = false;
    const dir = parent(path);
    for (const p of ancestors(dir)) open[p] = true;
    void load(ancestors(dir).filter((p) => !dirs[p]));
    const mine = ++fileGeneration;
    fileLoading = true;
    try {
      const content = await files.read(target, path);
      if (mine !== fileGeneration) return;
      file = content;
      draft = content.text ?? '';
    } catch (e) {
      if (mine === fileGeneration) fileProblem = errorText(e);
    } finally {
      if (mine === fileGeneration) fileLoading = false;
    }
  }

  function pick(path: string, entry: FileEntry, toggle = false) {
    if (entry.kind === 'dir') guard(() => openDir(path, toggle));
    else guard(() => void openFile(path));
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
    await load([dir]);
    const entry = dirs[dir]?.entries.find((x) => x.name === baseName(path));
    if (!entry) {
      notify(dirs[dir]?.error ?? `${path} gibt es nicht`, 'err');
      return;
    }
    jump = '';
    pick(path, entry);
  }

  async function save(force = false): Promise<boolean> {
    if (!file || !editable || saving) return false;
    saving = true;
    const path = file.path;
    const text = draft;
    try {
      const written = await files.write(target, path, text, { expect: force ? null : file.modified });
      if (file?.path === path) {
        file.text = text;
        file.size = written.size;
        file.modified = written.modified;
      }
      conflict = false;
      notify('Gespeichert');
      void reload([parent(path)]);
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.kind === 'conflict') conflict = true;
      else notify(errorText(e), 'err');
      return false;
    } finally {
      saving = false;
    }
  }

  async function saveAndContinue() {
    const next = pending;
    if (await save()) {
      pending = null;
      next?.();
    }
  }

  function discardAndContinue() {
    const next = pending;
    pending = null;
    draft = file?.text ?? '';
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
    confirmDelete = null;
    if (!(await attempt(() => files.remove(target, path, dir)))) return;
    notify(dir ? 'Ordner gelöscht' : 'Datei gelöscht');
    delete dirs[path];
    if (current === path || current.startsWith(path + '/')) {
      fileGeneration += 1;
      clearSelection();
      current = parent(path);
      currentIsDir = true;
    }
    await reload([parent(path)]);
  }

  async function makeFolder(e: SubmitEvent) {
    e.preventDefault();
    const name = (newFolder ?? '').trim();
    if (!validName(name)) {
      notify('Bitte einen Namen ohne „/“ angeben', 'err');
      return;
    }
    const dir = folder;
    if (await attempt(() => files.mkdir(target, join(dir, name)))) {
      newFolder = null;
      notify('Ordner angelegt');
      await reload([dir]);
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
    await reload([dir]);
  }

  function replaceClashes() {
    if (!clashes) return;
    const { dir, files: list } = clashes;
    clashes = null;
    void upload(list, dir, true);
  }

  function pickFiles(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    void upload([...(input.files ?? [])], folder);
    input.value = '';
  }

  function drop(data: DataTransfer) {
    if ([...data.items].some((i) => i.webkitGetAsEntry?.()?.isDirectory)) {
      notify('Ordner lassen sich nicht hochladen, nur einzelne Dateien', 'err');
      return;
    }
    void upload([...data.files], folder);
  }

  async function refresh() {
    refreshing = true;
    const visible = Object.keys(dirs).filter((p) => open[p] || p === folder);
    // Zugeklappte Ordner werden beim nächsten Aufklappen frisch gelesen.
    for (const p of Object.keys(dirs)) if (!visible.includes(p)) delete dirs[p];
    await reload(visible);
    if (!currentIsDir && !dirty) await openFile(current);
    refreshing = false;
  }

  function close() {
    ui.dialog = null;
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (pending) pending = null;
      else if (confirmDelete || newFolder !== null) {
        confirmDelete = null;
        newFolder = null;
      } else guard(close);
    } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's' && !currentIsDir) {
      e.preventDefault();
      if (dirty) void save();
    }
  }

  function changeContainer(e: Event) {
    const select = e.currentTarget as HTMLSelectElement;
    const next = select.value;
    // Erst nach der Rückfrage wechseln.
    select.value = container;
    guard(() => (container = next));
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet entryIcon(e: FileEntry)}
  <span class={e.kind === 'dir' ? 'fico dir' : e.kind === 'broken' ? 'fico err' : 'fico'}>
    <Icon name={e.kind === 'dir' ? 'folder' : 'file'} size={14} />
  </span>
{/snippet}

{#snippet branch(dir: string, depth: number)}
  {@const l = dirs[dir]}
  {#if l?.error}
    <div class="tnote err" style:padding-left="{depth * 14 + 24}px">{l.error}</div>
  {:else if l}
    {#each l.entries as e (e.name)}
      {@const p = join(dir, e.name)}
      <div class="tnode" class:on={current === p} class:dim={e.name.startsWith('.')} style:padding-left="{depth * 14}px">
        {#if e.kind === 'dir'}
          <button class="tchev" class:open={open[p]} tabindex="-1" aria-label={open[p] ? 'Zuklappen' : 'Aufklappen'} onclick={() => toggle(p)}>
            <Icon name="chevron" size={12} />
          </button>
        {:else}
          <span class="tchev"></span>
        {/if}
        <button class="tname" data-path={p} title={p} onclick={() => pick(p, e, true)}>
          {@render entryIcon(e)}
          <span class="ell">{e.name}</span>
          {#if e.link}<span class="tlink" title="Verweis"><Icon name="link" size={11} /></span>{/if}
        </button>
      </div>
      {#if e.kind === 'dir' && open[p]}{@render branch(p, depth + 1)}{/if}
    {/each}
    {#if l.entries.length === 0}
      <div class="tnote faint" style:padding-left="{depth * 14 + 24}px">leer</div>
    {/if}
  {:else if loading[dir]}
    <div class="tnote faint" style:padding-left="{depth * 14 + 24}px">lädt …</div>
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
<Modal>
  <div class="filewin" role="dialog" aria-label="Dateien">
    <header class="row">
      <Icon name="folder" />
      <code class="grow ell">{session.pod}</code>
      {#if locked}<span class="lock" title="Schreibgeschützter Cluster: nur lesen"><Icon name="lock" size={13} /></span>{/if}
      {#if session.containers.length > 1}
        <select class="in" aria-label="Container" value={container} onchange={changeContainer}>
          {#each session.containers as c (c)}<option value={c}>{c}</option>{/each}
        </select>
      {/if}
      <button class="icon" class:spin={refreshing} aria-label="Aktualisieren" title="Aktualisieren" onclick={refresh}>
        <Icon name="refresh" />
      </button>
      <button class="icon" aria-label="Dateien schließen" onclick={() => guard(close)}><Icon name="x" /></button>
    </header>

    {#if pending}
      <div class="fbar">
        <span class="grow">Änderungen an <code>{baseName(current)}</code> sind nicht gespeichert.</span>
        <button class="btn sm pri" disabled={saving} onclick={saveAndContinue}>Speichern</button>
        <button class="btn sm" onclick={discardAndContinue}>Verwerfen</button>
        <button class="lnk" onclick={() => (pending = null)}>Abbrechen</button>
      </div>
    {/if}

    {#if problem}
      <div class="fempty">
        <span class="err">{problem}</span>
        <button class="btn sm" onclick={() => begin(target)}>Erneut versuchen</button>
      </div>
    {:else if starting}
      <div class="fempty faint">lädt …</div>
    {:else}
      <div class="fbody">
        <div class="ftree">
          <form class="fjump" onsubmit={go}>
            <input class="in" bind:value={jump} placeholder="Gehe zu /pfad" aria-label="Pfad öffnen" spellcheck="false" />
          </form>
          <div class="tree" role="tree" aria-label="Ordner">
            <div class="tnode" class:on={current === '/'}>
              <button class="tchev" class:open={open['/']} tabindex="-1" aria-label="Wurzel aufklappen" onclick={() => toggle('/')}>
                <Icon name="chevron" size={12} />
              </button>
              <button class="tname" data-path="/" onclick={() => guard(() => openDir('/', true))}>
                <span class="fico dir"><Icon name="folder" size={14} /></span><span>/</span>
              </button>
            </div>
            {#if open['/']}{@render branch('/', 1)}{/if}
          </div>
        </div>

        {#if currentIsDir}
          <section
            class="fmain"
            class:drop={dragging}
            aria-label="Ordner {current}"
            {@attach !locked && dropzone({ over: (on) => (dragging = on), drop })}
          >
            <div class="fhead">
              {@render crumbs(current)}
              <span class="sp"></span>
              {#if uploading > 0}<span class="fmeta">lädt hoch …</span>{/if}
              {#if !locked}
                <input bind:this={picker} type="file" multiple hidden onchange={pickFiles} />
                <button class="btn sm" disabled={!!listing?.error} onclick={() => picker?.click()}><Icon name="up" size={13} />Hochladen</button>
                <button class="icon" aria-label="Neuer Ordner" title="Neuer Ordner" disabled={!!listing?.error} onclick={() => (newFolder = '')}>
                  <Icon name="folderplus" size={15} />
                </button>
              {/if}
              {#if current !== '/'}
                <button class="icon" aria-label="Ordner als .tar herunterladen" title="Als .tar herunterladen" onclick={() => download(current, true)}>
                  <Icon name="down" size={15} />
                </button>
                {#if !locked}
                  {#if confirmDelete === current}
                    <button class="btn sm danger" onclick={() => remove(current, true)}>Ordner samt Inhalt löschen?</button>
                  {:else}
                    <button class="icon" aria-label="Ordner löschen" title="Ordner löschen" onclick={() => (confirmDelete = current)}>
                      <Icon name="trash" size={14} />
                    </button>
                  {/if}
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
                  {@const p = join(current, e.name)}
                  <div class="frow" class:dim={e.name.startsWith('.')} data-entry={e.name}>
                    <button class="fname" onclick={() => pick(p, e)}>
                      {@render entryIcon(e)}
                      <span class="ell">{e.name}</span>
                      {#if e.link}<span class="tlink" title="Verweis"><Icon name="link" size={11} /></span>{/if}
                    </button>
                    <span class="num mut">{e.kind === 'dir' ? '' : size(e.size)}</span>
                    <span class="mut">{when(e.modified)}</span>
                    <code class="mut">{e.mode ?? ''}</code>
                    <span class="mut ell">{owner(e)}</span>
                    <span class="tools" class:show={confirmDelete === p}>
                      {#if e.kind === 'file'}
                        <button class="icon" aria-label="{e.name} herunterladen" title="Herunterladen" onclick={() => download(p, false)}>
                          <Icon name="down" size={14} />
                        </button>
                      {/if}
                      {#if !locked && e.kind !== 'dir'}
                        {#if confirmDelete === p}
                          <button class="btn sm danger" onclick={() => remove(p, false)}>Löschen?</button>
                        {:else}
                          <button class="icon" aria-label="{e.name} löschen" title="Löschen" onclick={() => (confirmDelete = p)}>
                            <Icon name="trash" size={14} />
                          </button>
                        {/if}
                      {/if}
                    </span>
                  </div>
                {:else}
                  <p class="faint fpad">Der Ordner ist leer.{locked ? '' : ' Dateien hierher ziehen, um sie hochzuladen.'}</p>
                {/each}
                {#if listing.truncated}<p class="faint fpad">Es werden nur die ersten 5000 Einträge gezeigt.</p>{/if}
              {:else if loading[current]}
                <p class="faint fpad">lädt …</p>
              {/if}
            </div>
          </section>
        {:else}
          <section class="fmain" aria-label="Datei {current}">
            <div class="fhead">
              {@render crumbs(current)}
              {#if file}
                <span class="fmeta">{size(file.size)}{file.modified !== null ? ` · ${when(file.modified)}` : ''}</span>
              {/if}
              <span class="sp"></span>
              {#if dirty}
                <button class="lnk" onclick={() => (draft = file?.text ?? '')}>Verwerfen</button>
                <button class="btn sm pri" disabled={saving} onclick={() => save()}>{saving ? 'Speichert …' : 'Speichern'}</button>
              {/if}
              <button class="icon" aria-label="Herunterladen" title="Herunterladen" onclick={() => download(current, false)}>
                <Icon name="down" size={15} />
              </button>
              {#if !locked}
                {#if confirmDelete === current}
                  <button class="btn sm danger" onclick={() => remove(current, false)}>Wirklich löschen?</button>
                {:else}
                  <button class="icon" aria-label="Datei löschen" title="Datei löschen" onclick={() => (confirmDelete = current)}>
                    <Icon name="trash" size={14} />
                  </button>
                {/if}
              {/if}
            </div>

            {#if conflict}
              <div class="banner warn">
                Die Datei wurde inzwischen im Container geändert.
                <button class="btn sm" onclick={() => openFile(current)}>Neu laden</button>
                <button class="lnk" onclick={() => save(true)}>Trotzdem überschreiben</button>
              </div>
            {/if}
            {#if fileProblem}<div class="banner err">{fileProblem}</div>{/if}

            {#if file}
              {#if file.text !== null}
                {#if !editable}
                  <div class="fnote">
                    <Icon name="lock" size={12} />
                    {locked ? 'Schreibgeschützter Cluster: nur lesen.' : 'Nur lesbar: Der Benutzer im Container darf diese Datei nicht ändern.'}
                  </div>
                {/if}
                <textarea
                  class="fedit"
                  bind:value={draft}
                  readonly={!editable}
                  spellcheck="false"
                  autocomplete="off"
                  wrap="off"
                  aria-label="Inhalt von {baseName(current)}"
                ></textarea>
              {:else}
                <div class="fempty">
                  <Icon name="file" size={28} />
                  <p>{file.too_large ? `Die Datei ist zu groß für die Ansicht (${size(file.size)}).` : 'Die Datei enthält keinen Text.'}</p>
                  <button class="btn" onclick={() => download(current, false)}><Icon name="down" size={13} />Herunterladen</button>
                </div>
              {/if}
            {:else if fileLoading}
              <div class="fempty faint">lädt …</div>
            {/if}
          </section>
        {/if}
      </div>
    {/if}
  </div>
</Modal>
