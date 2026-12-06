// Der Ordnerbaum einer Dateiansicht: was gelesen ist, was aufgeklappt, was gewählt. Abrufe können sich
// überholen (Container gewechselt, Ordner neu gelesen); es gilt immer nur der neueste, ein älterer ändert
// nichts mehr und meldet auch keinen Fehler.
import type { FileTarget } from './api';
import { errorText } from './feedback.svelte';
import { ancestors, baseName, parent } from './filepath';
import { Newest } from './latest';
import type { FileEntry, Listing } from './types';

/** Gewählter Ordner oder gewählte Datei. */
export type Selection = { path: string; dir: boolean };

/** Wohin „Gehe zu“ führt: zur Wurzel oder zu einem Eintrag, den es im Ordner darüber gibt. */
export type JumpResult = { kind: 'root' } | { kind: 'entry'; path: string; entry: FileEntry };

export type FileTreeDeps = {
  /** Der Container, der gerade gezeigt wird. */
  target: () => FileTarget;
  list: (target: FileTarget, paths: string[]) => Promise<{ listings: Listing[] }>;
  onError: (message: string) => void;
};

export class FileTree {
  dirs = $state<Record<string, Listing>>({});
  open = $state<Record<string, boolean>>({});
  /** Ordner, die gerade gelesen werden, mit dem Abruf, auf den man warten kann. Er sagt, ob er geklappt hat. */
  loading = $state<Record<string, Promise<boolean> | undefined>>({});
  problem = $state<string | null>(null);
  starting = $state(true);
  refreshing = $state(false);
  /**
   * Jede Wahl ist ein neues Objekt; die Ansicht rechts entsteht dafür neu (`{#key}`), auch wenn dieselbe
   * Datei noch einmal gewählt wird.
   */
  selection = $state.raw<Selection>({ path: '/', dir: true });

  // Jeder Neubeginn (anderer Container, erneuter Versuch) sagt den vorigen ab.
  #beginRequest = new Newest();
  // Nur das letzte Aktualisieren nimmt die Anzeige zurück, dass es läuft.
  #refreshToken = 0;
  #deps: FileTreeDeps;

  constructor(deps: FileTreeDeps) {
    this.#deps = deps;
  }

  /** Liest Ordner ein, alle in einem Aufruf; wird einer schon gelesen, gilt dieser Abruf. */
  load(paths: string[]): Promise<boolean> {
    return this.#read(
      paths.filter((p) => !this.loading[p]),
      paths,
    );
  }

  /** Liest Ordner auf jeden Fall neu, etwa nach einer Änderung, die ein laufender Abruf nicht mehr sieht. */
  reload(paths: string[]): Promise<boolean> {
    return this.#read(paths, paths);
  }

  /**
   * Fragt `wanted` ab und wartet, bis alle `paths` gelesen sind; sagt, ob dabei kein Abruf scheiterte.
   * Für jeden Ordner gilt nur der letzte Abruf; nach einem Neubeginn (`loading = {}`) keiner der alten mehr.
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

  /** Beginnt im Arbeitsverzeichnis des Containers, mit dem Weg dorthin aufgeklappt. */
  begin(): Promise<void> {
    this.dirs = {};
    this.open = {};
    this.loading = {};
    this.problem = null;
    this.starting = true;
    this.selection = { path: '/', dir: true };
    // Abgesagt wird nur das Anwenden. Bis dahin fragt der Abruf nur, und zwar den Container, mit dem er begann.
    const at = this.#deps.target();
    return this.#beginRequest.run(
      async () => {
        const [work, root] = (await this.#deps.list(at, ['.', '/'])).listings;
        const between = ancestors(work.path).filter((p) => p !== '/' && p !== work.path);
        let rest: Listing[] = [];
        let failed: string | null = null;
        // Scheitert der Weg dorthin, beginnt die Ansicht trotzdem; der Baum bleibt dort leer.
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

  /** Wählt einen Ordner; ist er schon gewählt, klappt `toggle` ihn stattdessen auf oder zu. */
  openDir(path: string, toggle = false): void {
    if (toggle && this.selection.dir && this.selection.path === path) {
      this.open[path] = !this.open[path];
      return;
    }
    this.selection = { path, dir: true };
    for (const p of ancestors(path)) this.open[p] = true;
    // Der gewählte Ordner kommt immer frisch, der Weg dorthin aus dem, was schon geladen ist.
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

  /** Findet einen eingetippten Pfad, Ordner oder Datei; `null`, wenn es ihn nicht gibt (das ist dann gemeldet). */
  async resolve(raw: string): Promise<JumpResult | null> {
    let path = raw.trim();
    if (!path.startsWith('/')) {
      this.#deps.onError('Bitte einen Pfad ab „/“ angeben');
      return null;
    }
    if (path.length > 1) path = path.replace(/\/+$/, '');
    if (path === '/') return { kind: 'root' };
    const dir = parent(path);
    // Den Fehler hat `#read` schon gemeldet; eine Meldung hier verdrängte ihn. Eine ältere Liste des Ordners
    // gilt dann nicht mehr.
    if (!(await this.load([dir]))) return null;
    const listing = this.dirs[dir];
    // Fehlt sie trotzdem, hat die Ansicht inzwischen neu begonnen oder ein neuerer Abruf den Ordner übernommen.
    if (!listing) return null;
    const entry = listing.entries.find((x) => x.name === baseName(path));
    if (!entry) {
      this.#deps.onError(listing.error ?? `${path} gibt es nicht`);
      return null;
    }
    return { kind: 'entry', path, entry };
  }

  /** Nach dem Löschen: Was darunter gelesen war, gilt nicht mehr, und gewählt ist dann der Ordner darüber. */
  afterRemove(path: string): Promise<boolean> {
    for (const p of Object.keys(this.dirs)) if (p === path || p.startsWith(path + '/')) delete this.dirs[p];
    if (this.selection.path === path || this.selection.path.startsWith(path + '/')) {
      this.selection = { path: parent(path), dir: true };
    }
    return this.reload([parent(path)]);
  }

  /** Liest alles Sichtbare neu; `after` kommt danach dran, etwa die geöffnete Datei. */
  async refresh(after?: () => Promise<void>): Promise<void> {
    const token = ++this.#refreshToken;
    this.refreshing = true;
    try {
      const folder = this.selection.dir ? this.selection.path : parent(this.selection.path);
      const visible = Object.keys(this.dirs).filter((p) => this.open[p] || p === folder);
      // Zugeklappte Ordner werden beim nächsten Aufklappen frisch gelesen.
      for (const p of Object.keys(this.dirs)) if (!visible.includes(p)) delete this.dirs[p];
      await this.reload(visible);
      await after?.();
    } finally {
      if (token === this.#refreshToken) this.refreshing = false;
    }
  }

  /** Beim Schließen: Kein laufender Abruf ändert danach noch etwas. */
  cancel(): void {
    this.#beginRequest.cancel();
    this.loading = {};
    this.#refreshToken += 1;
  }
}
