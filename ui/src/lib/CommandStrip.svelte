<script lang="ts">
  // Fußzeile mit dem zuletzt ausgeführten oc-Befehl; ein Klick klappt den Verlauf auf.
  import { copyText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import { ui } from './state.svelte';
  import type { CommandRecord } from './types';

  let open = $state(false);

  const last = $derived(ui.commands[0] ?? null);

  const time = (ms: number) => new Date(ms).toLocaleTimeString('de-DE');

  function outcome(c: CommandRecord): { text: string; tone: string } {
    if (c.duration_ms == null) return { text: 'läuft', tone: 'ok' };
    if (c.exit_code === 0) return { text: `${c.duration_ms} ms`, tone: 'faint' };
    if (c.exit_code == null && !c.error) return { text: 'beendet', tone: 'faint' };
    return { text: 'Fehler', tone: 'err' };
  }
</script>

<div class="bottom">
  {#if open}
    <div class="history">
      {#each ui.commands as c (c.id)}
        {@const o = outcome(c)}
        <button class="hrow" title="Befehl kopieren" onclick={() => copyText(c.command)}>
          <span class="faint">{time(c.started_ms)}</span>
          <code>{c.command}</code>
          <span class={o.tone}>{c.runs > 1 ? `${c.runs}× · ` : ''}{o.text}</span>
          {#if c.error && c.exit_code !== 0 && c.duration_ms != null}<span class="detail">{c.error}</span>{/if}
        </button>
      {/each}
    </div>
  {/if}
  <button class="strip" aria-label="Befehlsverlauf" aria-expanded={open} onclick={() => (open = !open)}>
    <Icon name="terminal" size={14} />
    <code>{last?.command ?? 'oc'}</code>
    <span class="sp"></span>
    <span class="count">{ui.commands.length}</span>
    <span class="chev"><Icon name="chevron" size={14} /></span>
  </button>
</div>

<style>
  .bottom {
    grid-column: 1 / -1;
    min-width: 0;
    border-top: 1px solid var(--line);
  }
  .strip {
    display: flex;
    align-items: center;
    gap: 9px;
    width: 100%;
    height: 30px;
    padding: 0 12px;
    border: 0;
    background: var(--side);
    color: var(--fg2);
    text-align: left;
  }
  .strip:hover {
    color: var(--fg);
  }
  .strip code {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--fs-xs);
  }
  .strip :global(svg) {
    color: var(--fg3);
  }
  .strip[aria-expanded='false'] .chev {
    transform: rotate(180deg);
  }
  .history {
    max-height: 40vh;
    padding: 6px;
    border-bottom: 1px solid var(--line);
    overflow: auto;
  }
  .hrow {
    display: grid;
    grid-template-columns: 58px minmax(0, 1fr) auto;
    gap: 0 12px;
    align-items: baseline;
    width: 100%;
    padding: 4px 8px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    font-size: var(--fs-sm);
    text-align: left;
  }
  .hrow:hover {
    background: var(--hover);
  }
  .hrow code {
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
</style>
