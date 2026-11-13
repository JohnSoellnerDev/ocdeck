<script lang="ts">
  // Fußzeile mit dem zuletzt ausgeführten oc-Befehl; ein Klick klappt den ganzen Verlauf auf.
  import { ui } from './state.svelte';
  import type { CommandRecord } from './types';

  let open = $state(false);
  let copiedId = $state<number | null>(null);

  const last = $derived(ui.commands[0] ?? null);

  const time = (ms: number) => new Date(ms).toLocaleTimeString('de-DE');

  function outcome(c: CommandRecord): { text: string; tone: string } {
    if (c.duration_ms == null) return { text: 'läuft', tone: 'ok' };
    if (c.exit_code === 0) return { text: `${c.duration_ms} ms`, tone: 'mut' };
    if (c.exit_code == null && !c.error) return { text: 'beendet', tone: 'mut' };
    return { text: c.exit_code == null ? 'Fehler' : `Fehler ${c.exit_code}`, tone: 'err' };
  }

  async function copy(c: CommandRecord) {
    try {
      await navigator.clipboard.writeText(c.command);
      copiedId = c.id;
      setTimeout(() => (copiedId = null), 1200);
    } catch {
      // Ohne Zwischenablage bleibt der Text markierbar.
    }
  }
</script>

<div class="bottom">
{#if open}
  <div class="history">
    {#each ui.commands as c (c.id)}
      {@const o = outcome(c)}
      <div class="hrow">
        <span class="mut">{time(c.started_ms)}</span>
        <code title={c.error ?? ''}>{c.command}</code>
        <span class={o.tone}>{o.text}</span>
        <button class="lnk" onclick={() => void copy(c)}>{copiedId === c.id ? 'Kopiert' : 'Kopieren'}</button>
        {#if c.error && c.exit_code !== 0}<div class="detail sm mut">{c.error}</div>{/if}
      </div>
    {:else}
      <p class="mut sm">Noch kein Befehl ausgeführt.</p>
    {/each}
  </div>
{/if}
<footer class="strip">
  <span class="mut">Letzter Befehl</span>
  <code>{last?.command ?? 'noch keiner'}</code>
  <span class="sp"></span>
  <button class="lnk" onclick={() => (open = !open)}>
    {open ? 'Verlauf schließen' : `Verlauf (${ui.commands.length})`}
  </button>
</footer>
</div>
