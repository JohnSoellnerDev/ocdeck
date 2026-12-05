<script lang="ts" module>
  export type VarFilter = 'all' | 'changed' | 'secret' | 'skipped';
</script>

<script lang="ts">
  // Die Umgebungsvariablen eines lokalen Starts, nach Herkunft gruppiert. Angepasste Werte zeigen
  // den Wert im Pod darunter, der geänderte Teil ist markiert (beim Ordner der Kopien kurz mit `~`).
  // JVM-Optionen und Spring-Properties stehen einzeln. Was ocdeck nicht übernimmt, steht am Ende mit Grund.
  import { copyText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import { groupOf, itemsOf, listDiff, parts, placesOf, type Group, type Item } from './localvars';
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
      const g = groupOf(v.source, kind);
      if (!byKey.has(g.key)) byKey.set(g.key, { ...g, vars: [] });
      byKey.get(g.key)!.vars.push(v);
    }
    return [...byKey.values()].sort((a, b) => a.order - b.order || a.label.localeCompare(b.label));
  });

  const left = $derived(filter === 'all' || filter === 'skipped' ? skipped.filter((s) => matches(s.name, s.reason)) : []);

  const places = $derived(placesOf(filesDir, filesLabel));
  const segmentsOf = (text: string, before?: string) => parts(places, text, before);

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
  {#each segmentsOf(text, before) as p, i (i)}{#if p.copy}<ins class="mark copied" title={p.title}>{p.text}</ins>{:else if p.mark}<ins class="mark" title={p.title}>{p.text}</ins>{:else}{p.text}{/if}{/each}
{/snippet}

{#snippet chip(it: Item, was?: string)}
  {#if it.prop}{it.prop[0]}<i> = </i>{@render value(it.prop[1], was)}{:else if it.text.startsWith('-D')}<i>-D</i>{@render value(it.text.slice(2), was?.slice(2))}{:else}{@render value(it.text, was)}{/if}
{/snippet}

<div class="box" data-local-vars>
  <div class="bar">
    <label class="search sm">
      <Icon name="search" size={13} />
      <input bind:value={query} placeholder="Filtern …" aria-label="Variablen filtern" />
    </label>
    <div class="seg" role="group" aria-label="Welche Variablen">
      {#each segments as [key, text] (key)}
        {#if key === 'all' || counts[key] > 0}
          <button class:on={filter === key} aria-pressed={filter === key} onclick={() => (filter = key)}>
            {text} <span>{counts[key]}</span>
          </button>
        {/if}
      {/each}
    </div>
  </div>

  <div class="list">
    {#each groups as g (g.key)}
      <div class="group">
        {g.label}
        {#if g.name}<code>{g.name}</code>{/if}
        <span>· {g.vars.length}</span>
      </div>
      {#each g.vars as v (v.name)}
        {@const list = v.secret ? null : itemsOf(v.name, v.value)}
        {@const d = list ? listDiff(v, list, filesDir) : null}
        <div class="var" class:changed={v.changed} data-var={v.name}>
          <div class="name">
            <code>{v.name}</code>
            {#if v.secret}<span class="secret" title="Aus einem Secret, hier verdeckt"><Icon name="lock" size={12} /></span>{/if}
            {#if v.changed}<span class="lsbadge acc">{v.pod_value === undefined ? 'neu' : 'angepasst'}</span>{/if}
          </div>
          <div class="val">
            {#if v.secret}
              <span class="faint">{v.value}</span>
            {:else if d}
              <span class="opts">
                {#each d.items as x, i (i)}
                  <span class="opt" class:ins={x.added} title={x.added ? 'Neu auf dem Rechner' : undefined}>{@render chip(x.it, x.was)}</span>
                {/each}
              </span>
              {#if d.raw}
                <span class="old">im Pod: <s>{v.pod_value}</s></span>
              {:else if d.gone.length > 0}
                <span class="old">{d.label}: {#each d.gone as g, i (i)}{#if i > 0}{' '}{/if}<s class="opt">{@render chip(g)}</s>{/each}</span>
              {/if}
            {:else if v.value === ''}
              <span class="faint">(leer)</span>
              {#if v.pod_value !== undefined}<span class="old">im Pod: <s>{v.pod_value}</s></span>{/if}
            {:else if v.changed && v.pod_value === undefined}
              <span class="new">{@render value(v.value)}</span>
            {:else}
              <span>{@render value(v.value, v.pod_value)}</span>
              {#if v.pod_value !== undefined}
                <span class="old">im Pod: <s>{v.pod_value === '' ? '(leer)' : v.pod_value}</s></span>
              {/if}
            {/if}
            {#each notesFor(v.name) as n (n.text)}
              <span class="iconnote hint"><Icon name="info" size={12} />{n.text}</span>
            {/each}
          </div>
          {#if !v.secret && v.value !== ''}
            <button class="icon copy" aria-label="Wert von {v.name} kopieren" onclick={() => copyText(v.value, `${v.name} kopiert`)}>
              <Icon name="copy" size={13} />
            </button>
          {/if}
        </div>
      {/each}
    {/each}

    {#if left.length > 0}
      <div class="group warn">
        Nicht übernommen <span>· {left.length}</span>
        <Info label="Warum nicht übernommen">
          Dafür gilt auf dem Rechner die Konfiguration deiner App, etwa aus ihrer application.yml. Dateien fehlen meist, weil
          sie aus einem Secret kommen, das du nicht lesen darfst. Was nur im Pod gilt (etwa <code>JAVA_HOME</code> oder
          <code>-Duser.dir</code>), würde auf dem Rechner stören.
        </Info>
      </div>
      {#each left as s (s.name)}
        <div class="var skip" data-skipped={s.name}>
          <div class="name"><code>{s.name}</code></div>
          <div class="val">{s.reason}</div>
        </div>
      {/each}
    {/if}

    {#if groups.length === 0 && left.length === 0}
      <div class="nomatch faint">Keine Variable passt.</div>
    {/if}
  </div>
</div>

<style>
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border-bottom: 1px solid var(--line);
  }
  .bar .search {
    flex: 1 1 160px;
  }
  .seg {
    display: flex;
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
  }
  .seg button {
    height: 26px;
    padding: 0 9px;
    border: 0;
    border-right: 1px solid var(--line);
    background: none;
    color: var(--fg2);
    font-size: var(--fs-sm);
    white-space: nowrap;
  }
  .seg button:last-child {
    border-right: 0;
  }
  .seg button span {
    color: var(--fg3);
  }
  .seg button:hover {
    background: var(--hover);
  }
  .seg button.on {
    background: var(--active);
    color: var(--fg);
  }
  .list {
    max-height: 46vh;
    overflow: auto;
    padding-bottom: 6px;
  }
  .group {
    position: sticky;
    top: 0;
    z-index: 1;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 9px 12px 4px;
    background: var(--bg);
    color: var(--fg2);
    font-size: var(--fs-2xs);
    font-weight: 650;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }
  .group code {
    color: var(--fg);
    font-size: var(--fs-2xs);
    font-weight: 500;
    letter-spacing: 0;
    text-transform: none;
  }
  .group span {
    font-weight: 500;
    letter-spacing: 0;
  }
  .group.warn {
    color: var(--warn);
  }
  .var {
    display: grid;
    grid-template-columns: minmax(130px, 34%) minmax(0, 1fr) 24px;
    gap: 10px;
    align-items: start;
    padding: 5px 8px 5px 12px;
  }
  .var:hover {
    background: var(--hover);
  }
  .name {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 6px;
    min-width: 0;
    padding-top: 1px;
  }
  .name code {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .secret {
    display: inline-flex;
    color: var(--fg3);
  }
  .val {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    padding-top: 1px;
    font-family: var(--mono);
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .new {
    color: var(--accent);
  }
  .old {
    color: var(--fg2);
    font-size: var(--fs-xs);
  }
  .old s {
    text-decoration-color: color-mix(in srgb, var(--fg2) 60%, transparent);
  }
  /* Was ocdeck an einem Wert geändert hat */
  .mark {
    padding: 0 2px;
    border-radius: var(--r-2xs);
    background: color-mix(in srgb, var(--accent) 16%, transparent);
    color: var(--accent);
    text-decoration: none;
  }
  .opts {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .opt {
    padding: 1px 6px;
    border: 1px solid var(--line);
    border-radius: var(--r-xs);
    background: var(--code);
    font-size: var(--fs-xs);
  }
  .opt i {
    font-style: normal;
    color: var(--fg3);
  }
  .opt.ins {
    border-color: color-mix(in srgb, var(--accent) 55%, var(--line));
    background: color-mix(in srgb, var(--accent) 8%, var(--code));
  }
  .old .opt {
    display: inline-block;
    margin-top: 1px;
    background: transparent;
    color: var(--fg2);
    text-decoration: line-through;
    text-decoration-color: color-mix(in srgb, var(--fg2) 60%, transparent);
  }
  /* Ein Hinweis ist Text, kein Wert: Er steht zwar im Wert (Monospace), aber in normaler Schrift. */
  .hint {
    color: var(--fg2);
    font-family: var(--sans);
  }
  .copy {
    width: 24px;
    height: 22px;
    opacity: 0;
  }
  .var:hover .copy,
  .copy:focus-visible {
    opacity: 1;
  }
  .var.skip .name code {
    color: var(--fg2);
    font-weight: 500;
    text-decoration: line-through;
  }
  .var.skip .val {
    color: var(--warn);
    font-family: inherit;
  }
  .nomatch {
    padding: 14px 12px 8px;
  }
  @media (max-width: 560px) {
    .var {
      grid-template-columns: minmax(0, 1fr) 24px;
    }
    .val {
      grid-column: 1;
    }
  }
</style>
