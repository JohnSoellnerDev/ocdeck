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
  {#each segmentsOf(text, before) as p, i (i)}{#if p.copy}<ins class="lsins lscopy" title={p.title}>{p.text}</ins>{:else if p.mark}<ins class="lsins" title={p.title}>{p.text}</ins>{:else}{p.text}{/if}{/each}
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
        {@const d = list ? listDiff(v, list, filesDir) : null}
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
