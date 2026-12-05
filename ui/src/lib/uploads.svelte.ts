// Hochladen in einen Ordner eines Containers. Das gehört zur ganzen Dateiansicht, nicht zum gezeigten
// Ordner: Ein Upload läuft weiter, und die Frage nach schon vorhandenen Namen wartet in ihrem Ordner,
// wenn man inzwischen einen anderen gewählt hat.
import { SvelteMap } from 'svelte/reactivity';
import { ApiError, files, type FileTarget } from './api';
import { errorText, notify } from './feedback.svelte';
import { join } from './filepath';

/** Pod und Cluster sind für eine Dateiansicht fest; nur der Container wechselt. */
const folderKey = (target: FileTarget, dir: string) => `${target.container}:${dir}`;

export class Uploads {
  /** Dateien, die noch hochgeladen werden. */
  running = $state(0);
  /** Je Ordner die hochgeladenen Dateien, deren Namen es dort schon gab. */
  readonly #clashes = new SvelteMap<string, File[]>();
  readonly #changed: (target: FileTarget, dir: string) => void;

  /** `changed` liest einen Ordner neu, nachdem etwas hineingekommen ist. */
  constructor(changed: (target: FileTarget, dir: string) => void) {
    this.#changed = changed;
  }

  clashesIn(target: FileTarget, dir: string): File[] | null {
    return this.#clashes.get(folderKey(target, dir)) ?? null;
  }

  /** Lädt Dateien nach `dir` hoch; vorhandene Namen ersetzt es nur mit `replace`. */
  async put(target: FileTarget, dir: string, list: File[], replace = false) {
    if (list.length === 0) return;
    const clashed: File[] = [];
    let done = 0;
    this.running += list.length;
    for (const f of list) {
      try {
        await files.write(target, join(dir, f.name), f, { create: !replace });
        done += 1;
      } catch (e) {
        if (e instanceof ApiError && e.kind === 'conflict' && !replace) clashed.push(f);
        else notify(`${f.name}: ${errorText(e)}`, 'err');
      } finally {
        this.running -= 1;
      }
    }
    if (done > 0) notify(done === 1 ? 'Hochgeladen' : `${done} Dateien hochgeladen`);
    if (clashed.length > 0) {
      // Eine Frage, die dort noch offen ist, wird ergänzt; derselbe Name zählt mit der neueren Datei.
      const open = (this.clashesIn(target, dir) ?? []).filter((f) => !clashed.some((c) => c.name === f.name));
      this.#clashes.set(folderKey(target, dir), [...open, ...clashed]);
    }
    this.#changed(target, dir);
  }

  replaceClashes(target: FileTarget, dir: string) {
    const list = this.clashesIn(target, dir);
    this.skipClashes(target, dir);
    if (list) void this.put(target, dir, list, true);
  }

  skipClashes(target: FileTarget, dir: string) {
    this.#clashes.delete(folderKey(target, dir));
  }
}
