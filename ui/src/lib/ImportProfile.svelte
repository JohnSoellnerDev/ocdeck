<script lang="ts">
  // Nimmt ein geteiltes Profil an: die Zeile aus dem Chat oder die Profildatei.
  // Danach öffnet sich der Editor; gespeichert wird erst, wenn der Empfänger das Profil gesehen hat.
  import { onMount } from 'svelte';
  import { parseShared } from './share';
  import { importShared, ui } from './state.svelte';

  let text = $state('');
  let problem = $state<string | null>(null);
  let area = $state<HTMLTextAreaElement>();
  let picker = $state<HTMLInputElement>();
  let dragging = $state(false);

  onMount(() => area?.focus());

  const close = () => (ui.importing = false);

  function take(input: string) {
    try {
      importShared(parseShared(input));
      close();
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

<svelte:window onkeydown={(e) => e.key === 'Escape' && close()} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={(e) => e.target === e.currentTarget && close()}>
  <div
    class="importwin"
    class:drag={dragging}
    role="dialog"
    aria-label="Profil importieren"
    tabindex="-1"
    ondragover={(e) => {
      e.preventDefault();
      dragging = true;
    }}
    ondragleave={(e) => {
      // Auch der Wechsel auf ein Element im Fenster meldet sich hier; weg ist die Datei erst
      // außerhalb. Gemessen an der Position, denn wohin es geht, nennt nicht jeder Browser.
      const box = e.currentTarget.getBoundingClientRect();
      const inside = e.clientX > box.left && e.clientX < box.right && e.clientY > box.top && e.clientY < box.bottom;
      if (!inside) dragging = false;
    }}
    ondrop={(e) => {
      e.preventDefault();
      dragging = false;
      void fromFile(e.dataTransfer?.files[0]);
    }}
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
        <button type="button" class="btn" onclick={close}>Abbrechen</button>
        <button class="btn pri" disabled={!text.trim()}>Weiter</button>
      </div>
    </form>
  </div>
</div>
