// Wie die Umgebungsvariablen eines lokalen Starts gelesen und verglichen werden: gruppiert nach Herkunft,
// Listen wie JVM-Optionen einzeln, Änderungen gegenüber dem Wert im Pod markiert.

import { KIND_LABEL } from './format';
import type { LocalVar, WorkloadInfo } from './types';

export type Group = { key: string; label: string; name: string | null; order: number; vars: LocalVar[] };

/**
 * Woher eine Variable kommt, als Gruppe: der Workload, eine ConfigMap, ein Secret, der Pod, ocdeck.
 * Der Kern schickt die Herkunft nur als Anzeigetext (`source`); diese Funktion liest ihn zurück.
 */
export function groupOf(source: string, kind: WorkloadInfo['kind']): Omit<Group, 'vars'> {
  if (source === 'Wert im Deployment') return { key: 'own', label: KIND_LABEL[kind], name: null, order: 0 };
  const ref = /^(ConfigMap|Secret) ([^/]+)/.exec(source);
  if (ref) return { key: source.split('/')[0], label: ref[1], name: ref[2], order: ref[1] === 'ConfigMap' ? 1 : 2 };
  if (source.startsWith('Pod: ') || source.startsWith('Ressourcen: ')) return { key: 'pod', label: 'Angaben zum Pod', name: null, order: 3 };
  return { key: source, label: source, name: null, order: 4 };
}

/** Wörter wie die JVM sie liest: Anführungszeichen halten zusammen und fallen weg. */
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

/** Ein Eintrag einer Liste: eine JVM-Option oder eine Spring-Property. `key` paart alten und neuen Wert. */
export type Item = { key: string; text: string; prop?: [string, string] };

/** JVM-Optionen oder die Spring-Properties aus SPRING_APPLICATION_JSON einzeln, sonst null. */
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
 * Eine Liste neben der im Pod: Neue Einträge sind markiert (`was`: der alte Wert desselben Schlüssels),
 * `gone` ist, was es nur im Pod gibt. `raw`: Der Wert im Pod ist keine solche Liste. Pfade in den Ordner
 * der Kopien (`filesDir`) zählen wie die Pfade im Pod, aus denen sie kopiert sind.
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
  const label = gone.some((g) => now.some((it) => it.key === g.key)) ? 'im Pod' : 'nur im Pod';
  return { items, gone, label, raw: false };
}

const word = /[\p{L}\p{N}_]/u;

/** Was sich an einem Wert geändert hat, auf ganze Wörter gerundet: davor, geändert, danach. */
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

/** `label` steht im Wert statt `path`; `copy`: der Ordner der Kopien aus dem Pod. */
export type Place = { path: string; label: string; copy: boolean; title: string };

export type Seg = { text: string; mark: boolean; copy?: boolean; title?: string };

/** Ordner von ocdeck, die in Werten kurz dastehen: die Kopien aus dem Pod und daneben etwa der Agent für Kafka. */
export function placesOf(filesDir: string, filesLabel: string): Place[] {
  if (!filesDir) return [];
  const label = filesLabel || filesDir;
  return [
    { path: filesDir, label, copy: true, title: `Kopie der Datei aus dem Pod, unter ${filesDir}` },
    { path: filesDir.replace(/\/files$/, ''), label: label.replace(/\/files$/, ''), copy: false, title: 'Ordner von ocdeck für diesen lokalen Start' },
  ].filter((p, i) => i === 0 || p.path !== filesDir);
}

/** Teile eines Werts zum Anzeigen: Ordner von ocdeck stehen kurz da, Geändertes ist markiert. */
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
