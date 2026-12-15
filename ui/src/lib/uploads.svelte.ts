// Uploading into a folder of a container. This belongs to the whole file view, not to the folder shown.
// An upload keeps running, and the question about names that already exist waits in its folder,
// even if you have picked another one in the meantime.
import { SvelteMap } from 'svelte/reactivity';
import { ApiError, files, type FileTarget } from './api';
import { errorText, notify } from './feedback.svelte';
import { join } from './filepath';

/** Pod and cluster are fixed for a file view. Only the container changes. */
const folderKey = (target: FileTarget, dir: string) => `${target.container}:${dir}`;

export class Uploads {
  /** Files that are still being uploaded. */
  running = $state(0);
  /** Per folder, the uploaded files whose names already existed there. */
  readonly #clashes = new SvelteMap<string, File[]>();
  readonly #changed: (target: FileTarget, dir: string) => void;

  /** `changed` reads a folder again after something was added to it. */
  constructor(changed: (target: FileTarget, dir: string) => void) {
    this.#changed = changed;
  }

  clashesIn(target: FileTarget, dir: string): File[] | null {
    return this.#clashes.get(folderKey(target, dir)) ?? null;
  }

  /** Uploads files to `dir`. It only replaces existing names with `replace`. */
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
    if (done > 0) notify(done === 1 ? 'Uploaded' : `${done} files uploaded`);
    if (clashed.length > 0) {
      // A question still open there gets extended. For the same name, the newer file counts.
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
