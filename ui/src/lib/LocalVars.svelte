<script lang="ts" module>
  export type VarFilter = 'all' | 'changed' | 'secret' | 'skipped';
</script>

<script lang="ts">
  // Die Umgebungsvariablen eines lokalen Starts, nach Herkunft gruppiert. Angepasste Werte zeigen
  // den Wert im Pod darunter, der geänderte Teil ist markiert (beim Ordner der Kopien kurz mit `~`).
  // JVM-Optionen und Spring-Properties stehen einzeln. Was ocdeck nicht übernimmt, steht am Ende mit Grund.
  import { copyText } from './feedback.svelte';
  import { KIND_LABEL } from './format';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import type { LocalNote, LocalSkipped, LocalVar, WorkloadInfo } from './types';

  let {
    vars,
    skipped,
    notes,
    filesDir,
    filesLabel = '',
    kind,
    filter = $bindable('all'),
  }: {
    vars: LocalVar[];
    skipped: LocalSkipped[];
    notes: LocalNote[];
    filesDir: string;
    filesLabel?: string;
    kind: WorkloadInfo['kind'];
    filter?: VarFilter;
  } = $props();

  let query = $state('');

  type Group = { key: string; label: string; name: string | null; order: number; vars: LocalVar[] };

  /** Woher eine Variable kommt, als Gruppe: der Workload, eine ConfigMap, ein Secret, der Pod, ocdeck. */
  function groupOf(source: string): Omit<Group, 'vars'> {
    if (source === 'Wert im Deployment') return { key: 'own', label: KIND_LABEL[kind], name: null, order: 0 };
    const ref = /^(ConfigMap|Secret) ([^/]+)/.exec(source);
    if (ref) return { key: source.split('/')[0], label: ref[1], name: ref[2], order: ref[1] === 'ConfigMap' ? 1 : 2 };
    if (source.startsWith('Pod: ') || source.startsWith('Ressourcen: ')) return { key: 'pod', label: 'Angaben zum Pod', name: null, order: 3 };
    return { key: source, label: source, name: null, order: 4 };
  }

  const counts = $derived({
    all: vars.length,
    changed: vars.filter((v) => v.changed).length,
    secret: vars.filter((v) => v.secret).length,
    skipped: skipped.length,
  });

  const needle = $derived(query.trim().toLowerCase());
  const matches = (...texts: string[]) => !needle || texts.some((t) => t.toLowerCase().includes(needle));

  const groups = $derived.by(() => {
    if (filter === 'skipped') return [];
    const shown = vars.filter(
      (v) =>
        (filter === 'all' || (filter === 'changed' && v.changed) || (filter === 'secret' && v.secret)) &&
        matches(v.name, v.secret ? '' : v.value, v.source),
    );
    const byKey = new Map<string, Group>();
    for (const v of shown) {
      const g = groupOf(v.source);
      if (!byKey.has(g.key)) byKey.set(g.key, { ...g, vars: [] });
      byKey.get(g.key)!.vars.push(v);
    }
    return [...byKey.values()].sort((a, b) => a.order - b.order || a.label.localeCompare(b.label));
  });

  const left = $derived(filter === 'all' || filter === 'skipped' ? skipped.filter((s) => matches(s.name, s.reason)) : []);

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
  type Item = { key: string; text: string; prop?: [string, string] };

  /** JVM-Optionen oder die Spring-Properties aus SPRING_APPLICATION_JSON einzeln, sonst null. */
  function itemsOf(name: string, value: string): Item[] | null {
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

  /** Ohne den Ordner der Kopien: So stand ein Pfad im Pod. */
  const unlocal = (s: string) => (filesDir ? s.split(filesDir).join('') : s);

  /**
   * Eine Liste neben der im Pod: Neue Einträge sind markiert (`was`: der alte Wert desselben Schlüssels),
   * `gone` ist, was es nur im Pod gibt. `raw`: Der Wert im Pod ist keine solche Liste.
   */
  function listDiff(v: LocalVar, now: Item[]) {
    if (v.pod_value === undefined) return { items: now.map((it) => ({ it, added: false, was: undefined })), gone: [], label: '', raw: false };
    const before = itemsOf(v.name, v.pod_value);
    if (!before) return { items: now.map((it) => ({ it, added: false, was: undefined })), gone: [], label: '', raw: true };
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

  type Seg = { text: string; mark: boolean; copy?: boolean; title?: string };

  /** Ordner von ocdeck, die in Werten kurz dastehen: die Kopien aus dem Pod und daneben etwa der Agent für Kafka. */
  const places = $derived.by(() => {
    if (!filesDir) return [];
    const label = filesLabel || filesDir;
    return [
      { path: filesDir, label, copy: true, title: `Kopie der Datei aus dem Pod, unter ${filesDir}` },
      { path: filesDir.replace(/\/files$/, ''), label: label.replace(/\/files$/, ''), copy: false, title: 'Ordner von ocdeck für diesen lokalen Start' },
    ].filter((p, i) => i === 0 || p.path !== filesDir);
  });

  /** Teile eines Werts zum Anzeigen: Ordner von ocdeck stehen kurz da, Geändertes ist markiert. */
  function parts(text: string, before?: string): Seg[] {
    for (const p of places) {
      if (!text.includes(p.path)) continue;
      return text
        .split(p.path)
        .flatMap((t, i) => [...(i > 0 ? [{ text: p.label, mark: true, copy: p.copy, title: p.title }] : []), ...parts(t)])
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

  const notesFor = (name: string) => notes.filter((n) => n.about === name);
  const segments: [VarFilter, string][] = [
    ['all', 'Alle'],
    ['changed', 'Angepasst'],
    ['secret', 'Secrets'],
    ['skipped', 'Nicht übernommen'],
  ];
</script>

<!-- Die beiden Snippets stehen bewusst auf einer Zeile: Jeder Umbruch würde zwischen den Teilen eines Werts ein Leerzeichen einfügen. -->
{#snippet value(text: string, before?: string)}
  {#each parts(text, before) as p, i (i)}{#if p.copy}<ins class="lsins lscopy" title={p.title}>{p.text}</ins>{:else if p.mark}<ins class="lsins" title={p.title}>{p.text}</ins>{:else}{p.text}{/if}{/each}
{/snippet}

{#snippet chip(it: Item, was?: string)}
  {#if it.prop}{it.prop[0]}<i> = </i>{@render value(it.prop[1], was)}{:else if it.text.startsWith('-D')}<i>-D</i>{@render value(it.text.slice(2), was?.slice(2))}{:else}{@render value(it.text, was)}{/if}
{/snippet}

<div class="lsvars" data-local-vars>
  <div class="lsvtools">
    <label class="lsfilter">
      <Icon name="search" size={13} />
      <input bind:value={query} placeholder="Filtern …" aria-label="Variablen filtern" />
    </label>
    <div class="lsseg" role="group" aria-label="Welche Variablen">
      {#each segments as [key, text] (key)}
        {#if key === 'all' || counts[key] > 0}
          <button class:on={filter === key} aria-pressed={filter === key} onclick={() => (filter = key)}>
            {text} <span>{counts[key]}</span>
          </button>
        {/if}
      {/each}
    </div>
  </div>

  <div class="lsvlist">
    {#each groups as g (g.key)}
      <div class="lsgroup">
        {g.label}
        {#if g.name}<code>{g.name}</code>{/if}
        <span>· {g.vars.length}</span>
      </div>
      {#each g.vars as v (v.name)}
        {@const list = v.secret ? null : itemsOf(v.name, v.value)}
        {@const d = list ? listDiff(v, list) : null}
        <div class="lsvar" class:changed={v.changed} data-var={v.name}>
          <div class="lsname">
            <code>{v.name}</code>
            {#if v.secret}<span class="lslock" title="Aus einem Secret, hier verdeckt"><Icon name="lock" size={12} /></span>{/if}
            {#if v.changed}<span class="lsbadge acc">{v.pod_value === undefined ? 'neu' : 'angepasst'}</span>{/if}
          </div>
          <div class="lsval">
            {#if v.secret}
              <span class="faint">{v.value}</span>
            {:else if d}
              <span class="lsopts">
                {#each d.items as x, i (i)}
                  <span class="lsopt" class:ins={x.added} title={x.added ? 'Neu auf dem Rechner' : undefined}>{@render chip(x.it, x.was)}</span>
                {/each}
              </span>
              {#if d.raw}
                <span class="lsold">im Pod: <s>{v.pod_value}</s></span>
              {:else if d.gone.length > 0}
                <span class="lsold">{d.label}: {#each d.gone as g, i (i)}{#if i > 0}{' '}{/if}<s class="lsopt">{@render chip(g)}</s>{/each}</span>
              {/if}
            {:else if v.value === ''}
              <span class="faint">(leer)</span>
              {#if v.pod_value !== undefined}<span class="lsold">im Pod: <s>{v.pod_value}</s></span>{/if}
            {:else if v.changed && v.pod_value === undefined}
              <span class="lsnew">{@render value(v.value)}</span>
            {:else}
              <span>{@render value(v.value, v.pod_value)}</span>
              {#if v.pod_value !== undefined}
                <span class="lsold">im Pod: <s>{v.pod_value === '' ? '(leer)' : v.pod_value}</s></span>
              {/if}
            {/if}
            {#each notesFor(v.name) as n (n.text)}
              <span class="lsnote"><Icon name="info" size={12} />{n.text}</span>
            {/each}
          </div>
          {#if !v.secret && v.value !== ''}
            <button class="icon lscp" aria-label="Wert von {v.name} kopieren" onclick={() => copyText(v.value, `${v.name} kopiert`)}>
              <Icon name="copy" size={13} />
            </button>
          {/if}
        </div>
      {/each}
    {/each}

    {#if left.length > 0}
      <div class="lsgroup warn">
        Nicht übernommen <span>· {left.length}</span>
        <Info label="Warum nicht übernommen">
          Dafür gilt auf dem Rechner die Konfiguration deiner App, etwa aus ihrer application.yml. Dateien fehlen meist, weil
          sie aus einem Secret kommen, das du nicht lesen darfst. Was nur im Pod gilt (etwa <code>JAVA_HOME</code> oder
          <code>-Duser.dir</code>), würde auf dem Rechner stören.
        </Info>
      </div>
      {#each left as s (s.name)}
        <div class="lsvar skip" data-skipped={s.name}>
          <div class="lsname"><code>{s.name}</code></div>
          <div class="lsval">{s.reason}</div>
        </div>
      {/each}
    {/if}

    {#if groups.length === 0 && left.length === 0}
      <div class="lsempty faint">Keine Variable passt.</div>
    {/if}
  </div>
</div>
