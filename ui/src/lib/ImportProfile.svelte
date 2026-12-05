<script lang="ts">
  // Nimmt ein geteiltes Profil an: die Zeile aus dem Chat oder die Profildatei.
  // Danach öffnet sich der Editor; gespeichert wird erst, wenn der Empfänger das Profil gesehen hat.
  import { onMount } from 'svelte';
  import { importShared } from './draft';
  import { dropzone } from './dropzone';
  import Modal from './Modal.svelte';
  import { parseShared } from './share';

  let { onclose }: { onclose: () => void } = $props();

  let text = $state('');
  let problem = $state<string | null>(null);
  let area = $state<HTMLTextAreaElement>();
  let picker = $state<HTMLInputElement>();
  let dragging = $state(false);

  onMount(() => area?.focus());

  function take(input: string) {
    try {
      importShared(parseShared(input));
      onclose();
    } catch (e) {
      problem = e instanceof Error ? e.message : String(e);
    }
  }

  async function fromFile(file: File | undefined) {
    if (!file) return;
    // Ein Profil ist wenige Kilobyte groß; alles darüber ist sicher etwas anderes.
    if (file.size > 256 * 1024) {
      problem = `„${file.name}“ ist zu groß für ein Profil.`;
      return;
    }
    take(await file.text());
  }
</script>

<Modal {onclose}>
  <div
    class="importwin"
    class:drag={dragging}
    role="dialog"
    aria-label="Profil importieren"
    tabindex="-1"
    {@attach dropzone({ over: (on) => (dragging = on), drop: (data) => void fromFile(data.files[0]) })}
  >
    <form
      onsubmit={(e) => {
        e.preventDefault();
        take(text);
      }}
    >
      <h2>Profil importieren</h2>
      <p class="mut">
        Füge den Text ein, den du bekommen hast, oder wähle die Profildatei. Danach siehst du das Profil im Editor und
        speicherst es selbst.
      </p>
      <textarea
        class="in mono"
        rows="4"
        bind:this={area}
        bind:value={text}
        oninput={() => (problem = null)}
        placeholder="ocdeck-profil:…"
        aria-label="Geteiltes Profil"
        spellcheck="false"
      ></textarea>
      {#if problem}<div class="banner err">{problem}</div>{/if}
      <div class="row">
        <button type="button" class="btn" onclick={() => picker?.click()}>Datei wählen …</button>
        <input
          type="file"
          accept=".json,.txt,application/json,text/plain"
          hidden
          bind:this={picker}
          onchange={(e) => void fromFile(e.currentTarget.files?.[0])}
        />
        <span class="sp"></span>
        <button type="button" class="btn" onclick={onclose}>Abbrechen</button>
        <button class="btn pri" disabled={!text.trim()}>Weiter</button>
      </div>
    </form>
  </div>
</Modal>

<style>
  .importwin {
    width: min(560px, calc(100vw - 32px));
    padding: 18px 20px;
    border: 1px dashed transparent;
    border-radius: 12px;
    background: var(--bg);
    box-shadow: var(--shadow);
  }
  .importwin form {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .importwin.drag {
    border-color: var(--accent);
  }
  .importwin h2 {
    margin: 0;
    font-size: 15px;
  }
  .importwin p {
    margin: 0;
    line-height: 1.45;
  }
  .importwin textarea {
    height: auto;
    padding: 8px 10px;
    resize: vertical;
    word-break: break-all;
  }
  .importwin .banner {
    margin: 0;
  }
</style>
