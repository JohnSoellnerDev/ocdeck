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
