<script lang="ts">
  // Was nach dem Einrichten eines lokalen Starts zu tun bleibt: mit IntelliJ die Run-Konfiguration
  // starten, ohne IntelliJ die App mit den Werten aus der Env-Datei.
  import { copyText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import type { LocalSetupResult } from './types';

  /** `ide`: für IntelliJ eingerichtet; sonst sind die Forwards schon offen. */
  let { result, ide, onclose }: { result: LocalSetupResult; ide: boolean; onclose: () => void } = $props();
</script>

<div class="done" data-local-done>
  <div class="donehead">
    <span class="tick"><Icon name="check" size={17} /></span>
    <b>{ide ? 'Eingerichtet' : 'Gestartet'}</b>
    <Info label="Was ocdeck eingerichtet hat">
      {#if ide}
        <p>Im Projekt liegen jetzt:</p>
        <ul class="written">
          {#each result.written as file (file)}<li><code>{file}</code></li>{/each}
        </ul>
        <p>Git sieht sie nicht (über <code>.git/info/exclude</code>). Braucht IntelliJ 2023.3 oder neuer; taucht die Konfiguration nicht auf: File › Reload All from Disk.</p>
      {:else}
        <p>Die Env-Datei enthält alle Variablen für deine App. Nur du kannst sie lesen; Werte aus Secrets stehen darin im Klartext.</p>
      {/if}
    </Info>
  </div>
  <ol class="steps">
    {#if ide}
      <li><span>1</span>In IntelliJ <code>{result.run_config}</code> wählen</li>
      <li>
        <span>2</span>Run oder Debug drücken. ocdeck holt vorher die Werte und öffnet die Forwards{result.setup.intercept
          ? ', danach gehen die Anfragen aus dem Cluster an deine App'
          : ''}.
      </li>
    {:else}
      <li><span>1</span>Die Forwards sind offen{result.setup.intercept ? ', die Umleitung startet' : ''}.</li>
      <li><span>2</span>Starte deine App mit den Werten aus der Env-Datei.</li>
    {/if}
  </ol>
  <div class="env">
    <span class="faint">Env-Datei</span>
    <code class="grow ell" title={result.env_file}>{result.env_file}</code>
    <button class="icon" aria-label="Pfad der Env-Datei kopieren" onclick={() => copyText(result.env_file, 'Pfad kopiert')}><Icon name="copy" size={14} /></button>
  </div>
</div>
<footer class="row">
  <span class="sp"></span>
  <button class="btn sm pri" onclick={onclose}>Fertig</button>
</footer>

<style>
  .done {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .donehead {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: var(--fs-lg);
  }
  .tick {
    display: inline-flex;
    color: var(--ok);
  }
  .written {
    margin: 0;
    padding-left: 18px;
  }
  .steps {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .steps li {
    display: flex;
    align-items: baseline;
    gap: 10px;
  }
  .steps li > span {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    flex: none;
    border-radius: 50%;
    background: var(--active);
    font-size: var(--fs-2xs);
    font-weight: 700;
    transform: translateY(-1px);
  }
  .env {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 6px 5px 10px;
    border-radius: var(--r-md);
    background: var(--code);
  }
  .env .faint {
    font-size: var(--fs-sm);
    white-space: nowrap;
  }
</style>
