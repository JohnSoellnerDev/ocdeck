// How the environment variables of a local run are read and compared. They are grouped by origin,
// lists like JVM options are split into single items, and changes against the value in the pod are marked.

import { KIND_LABEL } from './format';
import type { LocalOrigin, LocalPreview, LocalVar, WorkloadInfo } from './types';

export type Group = { key: string; label: string; name: string | null; order: number; vars: LocalVar[] };

/** The group for a variable's origin. `kind` is the kind of workload. */
export function groupOf(origin: LocalOrigin, kind: WorkloadInfo['kind']): Omit<Group, 'vars'> {
  switch (origin.kind) {
    case 'workload':
      return { key: 'workload', label: KIND_LABEL[kind], name: null, order: 0 };
    case 'config_map':
      return { key: `config_map/${origin.name}`, label: 'ConfigMap', name: origin.name, order: 1 };
    case 'secret':
      return { key: `secret/${origin.name}`, label: 'Secret', name: origin.name, order: 2 };
    case 'pod':
      return { key: 'pod', label: 'Pod details', name: null, order: 3 };
    case 'ocdeck':
      return { key: `ocdeck/${origin.why}`, label: origin.why, name: null, order: 4 };
  }
}

/** Words the way the JVM reads them. Quotes keep text together and are dropped. */
function words(s: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quote = '';
  let quoted = false;
  for (const c of s) {
    if (quote) {
      if (c === quote) quote = '';
      else cur += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      quoted = true;
    } else if (/\s/.test(c)) {
      if (cur || quoted) out.push(cur);
      cur = '';
      quoted = false;
    } else {
      cur += c;
    }
  }
  if (cur || quoted) out.push(cur);
  return out;
}

/** An entry of a list, a JVM option or a Spring property. `key` pairs the old and new value. */
export type Item = { key: string; text: string; prop?: [string, string] };

/** JVM options or the Spring properties from SPRING_APPLICATION_JSON as single items, otherwise null. */
export function itemsOf(name: string, value: string): Item[] | null {
  if (name === 'SPRING_APPLICATION_JSON') {
    try {
      const json = JSON.parse(value);
      if (!json || typeof json !== 'object' || Array.isArray(json)) return null;
      return Object.entries(json).map(([k, x]) => {
        const text = typeof x === 'string' ? x : JSON.stringify(x);
        return { key: k, text: `${k}=${text}`, prop: [k, text] };
      });
    } catch {
      return null;
    }
  }
  if (!/OPTIONS|OPTS/.test(name)) return null;
  const list = words(value);
  if (list.length === 0 || !list.every((w) => w.startsWith('-'))) return null;
  return list.map((w) => ({ key: w.startsWith('-D') ? w.split('=')[0] : w, text: w }));
}

/**
 * A list next to the one in the pod. New entries are marked (`was` is the old value of the same key).
 * `gone` is what only exists in the pod. `raw` means the value in the pod is not such a list. Paths into
 * the folder of copies (`filesDir`) count like the paths in the pod they were copied from.
 */
export function listDiff(v: LocalVar, now: Item[], filesDir: string) {
  if (v.pod_value === undefined) return { items: now.map((it) => ({ it, added: false, was: undefined })), gone: [], label: '', raw: false };
  const before = itemsOf(v.name, v.pod_value);
  if (!before) return { items: now.map((it) => ({ it, added: false, was: undefined })), gone: [], label: '', raw: true };
  const unlocal = (s: string) => (filesDir ? s.split(filesDir).join('') : s);
  const kept = new Set(now.map((it) => unlocal(it.text)));
  const gone = before.filter((b) => !kept.has(b.text));
  const had = new Set(before.map((b) => b.text));
  const items = now.map((it) => {
    const old = gone.find((g) => g.key === it.key);
    return { it, added: !had.has(unlocal(it.text)), was: old ? (old.prop ? old.prop[1] : old.text) : undefined };
  });
  const label = gone.some((g) => now.some((it) => it.key === g.key)) ? 'in the pod' : 'only in the pod';
  return { items, gone, label, raw: false };
}

const word = /[\p{L}\p{N}_]/u;

/** What changed in a value, rounded to whole words. Returns before, changed, after. */
function changedPart(now: string, before: string): [string, string, string] {
  let a = 0;
  while (a < now.length && a < before.length && now[a] === before[a]) a++;
  let b = 0;
  while (b < now.length - a && b < before.length - a && now[now.length - 1 - b] === before[before.length - 1 - b]) b++;
  while (a > 0 && a < now.length && word.test(now[a - 1]) && word.test(now[a])) a--;
  let end = now.length - b;
  while (end > a && end < now.length && word.test(now[end - 1]) && word.test(now[end])) end++;
  return [now.slice(0, a), now.slice(a, end), now.slice(end)];
}

/** `label` stands in the value instead of `path`. `copy` marks the folder of copies from the pod. */
export type Place = { path: string; label: string; copy: boolean; title: string };

export type Seg = { text: string; mark: boolean; copy?: boolean; title?: string };

/**
 * ocdeck's folders that appear in short form in values. The copies from the pod, and next to them, for example, the agent for Kafka.
 * The copies come first, because they are inside the run's folder.
 */
export function placesOf({ dir, files_dir }: Pick<LocalPreview, 'dir' | 'files_dir'>): Place[] {
  return [
    { path: files_dir.path, label: files_dir.short, copy: true, title: `Copy of the file from the pod, in ${files_dir.path}` },
    { path: dir.path, label: dir.short, copy: false, title: 'ocdeck folder for this local run' },
  ];
}

/** Parts of a value to show. ocdeck's folders appear in short form, and what changed is marked. */
export function parts(places: Place[], text: string, before?: string): Seg[] {
  for (const p of places) {
    if (!text.includes(p.path)) continue;
    return text
      .split(p.path)
      .flatMap((t, i) => [...(i > 0 ? [{ text: p.label, mark: true, copy: p.copy, title: p.title }] : []), ...parts(places, t)])
      .filter((s) => s.text !== '');
  }
  if (before === undefined || before === text) return [{ text, mark: false }];
  const [head, mid, tail] = changedPart(text, before);
  return [
    { text: head, mark: false },
    { text: mid, mark: true },
    { text: tail, mark: false },
  ].filter((s) => s.text !== '');
}
