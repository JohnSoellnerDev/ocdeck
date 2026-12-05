// Hochladen in einen Ordner eines Containers. Das gehört zur ganzen Dateiansicht, nicht zum gezeigten
// Ordner: Ein Upload läuft weiter, und die Frage nach schon vorhandenen Namen bleibt stehen, wenn man
// inzwischen einen anderen Ordner gewählt hat.
import { ApiError, files, type FileTarget } from './api';
import { errorText, notify } from './feedback.svelte';
import { join } from './filepath';

/** Dateien, deren Namen es im Zielordner schon gab, mit dem Ziel, in das sie gehören. */
type Clashes = { target: FileTarget; dir: string; files: File[] };

export class Uploads {
  /** Dateien, die noch hochgeladen werden. */
  running = $state(0);
  clashes = $state<Clashes | null>(null);
  readonly #changed: (dir: string) => Promise<void>;

  /** `changed` liest einen Ordner neu, nachdem etwas hineingekommen ist. */
  constructor(changed: (dir: string) => Promise<void>) {
    this.#changed = changed;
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
    this.clashes = clashed.length > 0 ? { target, dir, files: clashed } : null;
    await this.#changed(dir);
  }

  replaceClashes() {
    if (!this.clashes) return;
    const { target, dir, files: list } = this.clashes;
    this.clashes = null;
    void this.put(target, dir, list, true);
  }

  skipClashes() {
    this.clashes = null;
  }
}
