<script lang="ts">
  // Was ein lokaler Start aus dem Cluster übernimmt, in Reitern mit Zahlen: Variablen, Dienste, Dateien,
  // was nicht übernommen wird, und Hinweise. Ein zweiter Klick auf einen Reiter klappt ihn wieder zu.
  import Icon from './Icon.svelte';
  import LocalVars from './LocalVars.svelte';
  import type { LocalLink, LocalPreview, WorkloadInfo } from './types';

  let { preview, namespace, kind }: { preview: LocalPreview; namespace: string; kind: WorkloadInfo['kind'] } = $props();

  type Tab = 'vars' | 'links' | 'files' | 'skipped' | 'notes';
  let tab = $state<Tab | null>(null);
  const toggle = (which: Tab) => (tab = tab === which ? null : which);

  const changedVars = $derived(preview.vars.filter((v) => v.changed).length);
  /** Hinweise, die zu keiner Variablen und keiner Datei gehören. */
  const looseNotes = $derived(
    preview.notes.filter((n) => !preview.vars.some((v) => v.name === n.about) && !preview.files.some((f) => f.pod_path === n.about)),
  );

  /** Namen, die die App für einen Dienst behält (Kafka). */
  const keptNames = (l: LocalLink) => preview.hosts.filter((h) => h.link.local_port === l.local_port).map((h) => h.host);
</script>

<div class="tabs">
  <button class="tab" class:on={tab === 'vars'} aria-expanded={tab === 'vars'} onclick={() => toggle('vars')}>
    <Icon name="list" size={14} /><b>{preview.vars.length}</b> Variablen
    {#if changedVars}<span class="lsbadge acc">{changedVars} angepasst</span>{/if}
  </button>
  {#if preview.links.length > 0}
    <button class="tab" class:on={tab === 'links'} aria-expanded={tab === 'links'} onclick={() => toggle('links')}>
      <Icon name="link" size={14} /><b>{preview.links.length}</b>
      {preview.links.length === 1 ? 'Dienst' : 'Dienste'}
    </button>
  {/if}
  {#if preview.files.length > 0}
    <button class="tab" class:on={tab === 'files'} aria-expanded={tab === 'files'} onclick={() => toggle('files')}>
      <Icon name="file" size={14} /><b>{preview.files.length}</b>
      {preview.files.length === 1 ? 'Datei' : 'Dateien'}
    </button>
  {/if}
  {#if preview.skipped.length > 0}
    <button class="tab warn" class:on={tab === 'skipped'} aria-expanded={tab === 'skipped'} data-local-skipped onclick={() => toggle('skipped')}>
      <Icon name="warn" size={14} /><b>{preview.skipped.length}</b> nicht übernommen
    </button>
  {/if}
  {#if looseNotes.length > 0}
    <button class="tab warn" class:on={tab === 'notes'} aria-expanded={tab === 'notes'} onclick={() => toggle('notes')}>
      <Icon name="info" size={14} /><b>{looseNotes.length}</b>
      {looseNotes.length === 1 ? 'Hinweis' : 'Hinweise'}
    </button>
  {/if}
</div>

{#if tab === 'vars'}
  <LocalVars {preview} {kind} />
{:else if tab === 'skipped'}
  <LocalVars {preview} {kind} skippedOnly />
{:else if tab === 'links'}
  <div class="box links" data-local-links>
    {#each preview.links as l (`${l.namespace}/${l.pod ?? ''}/${l.service}:${l.port}`)}
      {@const kept = keptNames(l)}
      <code class="svc">{l.pod ? `${l.pod}.` : ''}{l.service}{l.namespace !== namespace ? `.${l.namespace}` : ''}:{l.port}</code>
      <span class="line" aria-label="über einen Forward nach"></span>
      {#if kept.length > 0}
        <code class="local" title={kept.join('\n')} data-kept>Name bleibt</code>
      {:else}
        <code class="local">localhost:{l.local_port}</code>
      {/if}
      <span class="used">
        {#each l.vars as name (name)}<span class="lsbadge">{name}</span>{/each}
        {#if l.pod && l.vars.length === 0}<span class="lsbadge">Broker</span>{/if}
      </span>
    {/each}
  </div>
{:else if tab === 'files'}
  <div class="box" data-local-files>
    {#each preview.files as f (f.pod_path)}
      {@const fileNotes = preview.notes.filter((n) => n.about === f.pod_path)}
      <div class="file">
        <Icon name={f.secret ? 'lock' : 'file'} size={13} />
        <code class="grow">{f.pod_path}</code>
        {#if f.secret}<span class="lsbadge">Secret</span>{/if}
        {#each fileNotes as n (n.text)}<span class="iconnote filenote"><Icon name="warn" size={12} />{n.text}</span>{/each}
      </div>
    {/each}
    <div class="foot faint">Kopien unter <code title={preview.files_dir.path}>{preview.files_dir.short}</code></div>
  </div>
{:else if tab === 'notes'}
  <div class="box" data-local-notes>
    {#each looseNotes as n (`${n.about} ${n.text}`)}
      <div class="file"><Icon name="warn" size={13} /><code>{n.about}</code><span>{n.text}</span></div>
    {/each}
  </div>
{/if}

<style>
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    background: none;
    font-size: var(--fs-md);
  }
  .tab :global(svg) {
    color: var(--fg3);
  }
  .tab b {
    font-weight: 650;
  }
  .tab:hover {
    border-color: var(--fg3);
    background: var(--hover);
  }
  .tab.on {
    border-color: var(--accent);
    background: var(--active);
  }
  .tab.warn {
    border-color: color-mix(in srgb, var(--warn) 45%, transparent);
  }
  .tab.warn :global(svg) {
    color: var(--warn);
  }
  .tab.warn.on {
    border-color: var(--warn);
  }
  .filenote {
    flex-basis: 100%;
    padding-left: 19px;
    color: var(--warn);
  }
  .links {
    display: grid;
    grid-template-columns: auto minmax(28px, 1fr) auto minmax(0, auto);
    gap: 8px 10px;
    align-items: center;
    padding: 10px 12px;
  }
  .svc,
  .local {
    padding: 2px 7px;
    border-radius: var(--r-sm);
    white-space: nowrap;
  }
  .svc {
    border: 1px solid var(--line);
  }
  .local {
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    color: var(--accent);
  }
  .line {
    position: relative;
    height: 1px;
    background: linear-gradient(90deg, var(--line), var(--accent));
  }
  .line::after {
    content: '';
    position: absolute;
    top: -3.5px;
    right: -1px;
    border: 4px solid transparent;
    border-left: 6px solid var(--accent);
    border-right: 0;
  }
  .used {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .file {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 7px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--line);
  }
  .file > :global(svg) {
    color: var(--fg3);
  }
  .file code {
    overflow-wrap: anywhere;
  }
  .foot {
    padding: 7px 12px;
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  @media (max-width: 560px) {
    .links {
      grid-template-columns: auto minmax(20px, 1fr) auto;
    }
    .used {
      grid-column: 1 / -1;
    }
  }
</style>
