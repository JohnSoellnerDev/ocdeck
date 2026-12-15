// The folder tree of a file view. What is read, what is expanded, what is selected. Fetches can overtake
// each other (container switched, folder read again). Only the newest one counts. An older one changes
// nothing any more and reports no error either.
import type { FileTarget } from './api';
import { errorText } from './feedback.svelte';
import { ancestors, baseName, parent } from './filepath';
import { Newest } from './latest';
import type { FileEntry, Listing } from './types';

/** Selected folder or selected file. */
export type Selection = { path: string; dir: boolean };

/** Where “Go to” leads. To the root, or to an entry that exists in the folder above. */
export type JumpResult = { kind: 'root' } | { kind: 'entry'; path: string; entry: FileEntry };

export type FileTreeDeps = {
  /** The container shown right now. */
  target: () => FileTarget;
  list: (target: FileTarget, paths: string[]) => Promise<{ listings: Listing[] }>;
  onError: (message: string) => void;
};

export class FileTree {
  dirs = $state<Record<string, Listing>>({});
  open = $state<Record<string, boolean>>({});
  /** Folders being read right now, with the fetch you can wait for. It says whether it worked. */
  loading = $state<Record<string, Promise<boolean> | undefined>>({});
  problem = $state<string | null>(null);
  starting = $state(true);
  refreshing = $state(false);
  /**
   * Each selection is a new object. The view on the right is created anew for it (`{#key}`), even when
   * the same file is selected again.
   */
  selection = $state.raw<Selection>({ path: '/', dir: true });

  // Each fresh start (another container, another attempt) cancels the previous one.
  #beginRequest = new Newest();
  // Only the last refresh turns off the indicator that it is running.
  #refreshToken = 0;
  #deps: FileTreeDeps;

  constructor(deps: FileTreeDeps) {
    this.#deps = deps;
  }

  /** Reads folders, all in one call. If one is already being read, that fetch applies. */
  load(paths: string[]): Promise<boolean> {
    return this.#read(
      paths.filter((p) => !this.loading[p]),
      paths,
    );
  }

  /** Reads folders again in any case, for example after a change that a running fetch no longer sees. */
  reload(paths: string[]): Promise<boolean> {
    return this.#read(paths, paths);
  }

  /**
   * Fetches `wanted` and waits until all `paths` are read. Says whether no fetch failed along the way.
   * For each folder only the last fetch counts. After a fresh start (`loading = {}`), none of the old ones do.
   */
  async #read(wanted: string[], paths: string[]): Promise<boolean> {
    if (wanted.length > 0) {
      const job: Promise<boolean> = this.#deps
        .list(this.#deps.target(), [...new Set(wanted)])
        .then(
          (r) => {
            for (const l of r.listings) if (this.loading[l.path] === job) this.dirs[l.path] = l;
            return true;
          },
          (e) => {
            if (wanted.some((p) => this.loading[p] === job)) this.#deps.onError(errorText(e));
            return false;
          },
        )
        .finally(() => {
          for (const p of wanted) if (this.loading[p] === job) delete this.loading[p];
        });
      for (const p of wanted) this.loading[p] = job;
    }
    const done = await Promise.all(paths.map((p) => this.loading[p]));
    return !done.includes(false);
  }

  /** Starts in the container's working directory, with the path to it expanded. */
  begin(): Promise<void> {
    this.dirs = {};
    this.open = {};
    this.loading = {};
    this.problem = null;
    this.starting = true;
    this.selection = { path: '/', dir: true };
    // Only applying the result is cancelled. Until then the fetch only asks, and it asks the container it started with.
    const at = this.#deps.target();
    return this.#beginRequest.run(
      async () => {
        const [work, root] = (await this.#deps.list(at, ['.', '/'])).listings;
        const between = ancestors(work.path).filter((p) => p !== '/' && p !== work.path);
        let rest: Listing[] = [];
        let failed: string | null = null;
        // If the path to it fails, the view starts anyway. The tree stays empty there.
        if (between.length > 0) {
          try {
            rest = (await this.#deps.list(at, between)).listings;
          } catch (e) {
            failed = errorText(e);
          }
        }
        return { work, listings: [root, work, ...rest], failed };
      },
      ({ work, listings, failed }) => {
        for (const l of listings) this.dirs[l.path] = l;
        for (const p of ancestors(work.path)) this.open[p] = true;
        this.selection = { path: work.path, dir: true };
        this.starting = false;
        if (failed) this.#deps.onError(failed);
      },
      {
        fail: (e) => {
          this.problem = errorText(e);
          this.starting = false;
        },
      },
    );
  }

  /** Selects a folder. If it is already selected, `toggle` expands or collapses it instead. */
  openDir(path: string, toggle = false): void {
    if (toggle && this.selection.dir && this.selection.path === path) {
      this.open[path] = !this.open[path];
      return;
    }
    this.selection = { path, dir: true };
    for (const p of ancestors(path)) this.open[p] = true;
    // The selected folder is always fetched fresh. The path to it comes from what is already loaded.
    void this.load([...ancestors(path).filter((p) => !this.dirs[p]), path]);
  }

  openFile(path: string): void {
    this.selection = { path, dir: false };
    const dir = parent(path);
    for (const p of ancestors(dir)) this.open[p] = true;
    void this.load(ancestors(dir).filter((p) => !this.dirs[p]));
  }

  toggle(path: string): void {
    this.open[path] = !this.open[path];
    if (this.open[path] && !this.dirs[path]) void this.load([path]);
  }

  /** Finds a typed path, folder or file. `null` if it does not exist (which has been reported then). */
  async resolve(raw: string): Promise<JumpResult | null> {
    let path = raw.trim();
    if (!path.startsWith('/')) {
      this.#deps.onError('Enter a path that starts with “/”');
      return null;
    }
    if (path.length > 1) path = path.replace(/\/+$/, '');
    if (path === '/') return { kind: 'root' };
    const dir = parent(path);
    // `#read` has already reported the error. A message here would push it out. An older listing of the
    // folder no longer counts then.
    if (!(await this.load([dir]))) return null;
    const listing = this.dirs[dir];
    // If it is still missing, the view has started over in the meantime, or a newer fetch has taken over the folder.
    if (!listing) return null;
    const entry = listing.entries.find((x) => x.name === baseName(path));
    if (!entry) {
      this.#deps.onError(listing.error ?? `${path} does not exist`);
      return null;
    }
    return { kind: 'entry', path, entry };
  }

  /** After deleting. What was read below it no longer counts, and the folder above becomes the selection. */
  afterRemove(path: string): Promise<boolean> {
    for (const p of Object.keys(this.dirs)) if (p === path || p.startsWith(path + '/')) delete this.dirs[p];
    if (this.selection.path === path || this.selection.path.startsWith(path + '/')) {
      this.selection = { path: parent(path), dir: true };
    }
    return this.reload([parent(path)]);
  }

  /** Reads everything visible again. `after` runs next, for example for the open file. */
  async refresh(after?: () => Promise<void>): Promise<void> {
    const token = ++this.#refreshToken;
    this.refreshing = true;
    try {
      const folder = this.selection.dir ? this.selection.path : parent(this.selection.path);
      const visible = Object.keys(this.dirs).filter((p) => this.open[p] || p === folder);
      // Collapsed folders are read fresh the next time they are expanded.
      for (const p of Object.keys(this.dirs)) if (!visible.includes(p)) delete this.dirs[p];
      await this.reload(visible);
      await after?.();
    } finally {
      if (token === this.#refreshToken) this.refreshing = false;
    }
  }

  /** On close. No running fetch changes anything after this. */
  cancel(): void {
    this.#beginRequest.cancel();
    this.loading = {};
    this.#refreshToken += 1;
  }
}
