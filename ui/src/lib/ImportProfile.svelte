<script lang="ts">
  // Takes a shared profile, either the line from the chat or the profile file.
  // The editor opens after that. Nothing is saved until the recipient has seen the profile.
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
    // A profile is a few kilobytes. Anything larger is surely something else.
    if (file.size > 256 * 1024) {
      problem = `“${file.name}” is too large for a profile.`;
      return;
    }
    take(await file.text());
  }
</script>

<Modal {onclose}>
  <div
    class="win importwin"
    class:drag={dragging}
    role="dialog"
    aria-label="Import profile"
    tabindex="-1"
    {@attach dropzone({ over: (on) => (dragging = on), drop: (data) => void fromFile(data.files[0]) })}
  >
    <form
      onsubmit={(e) => {
        e.preventDefault();
        take(text);
      }}
    >
      <h2>Import profile</h2>
      <p class="mut">
        Paste the text you received, or pick the profile file. You then see the profile in the editor and
        save it yourself.
      </p>
      <textarea
        class="in mono"
        rows="4"
        bind:this={area}
        bind:value={text}
        oninput={() => (problem = null)}
        placeholder="ocdeck-profile:…"
        aria-label="Shared profile"
        spellcheck="false"
      ></textarea>
      {#if problem}<div class="banner err">{problem}</div>{/if}
      <div class="row">
        <button type="button" class="btn" onclick={() => picker?.click()}>Choose file …</button>
        <input
          type="file"
          accept=".json,.txt,application/json,text/plain"
          hidden
          bind:this={picker}
          onchange={(e) => void fromFile(e.currentTarget.files?.[0])}
        />
        <span class="sp"></span>
        <button type="button" class="btn" onclick={onclose}>Cancel</button>
        <button class="btn pri" disabled={!text.trim()}>Continue</button>
      </div>
    </form>
  </div>
</Modal>

<style>
  .importwin {
    width: min(560px, calc(100vw - 32px));
    padding: 18px 20px;
    border: 1px dashed transparent;
  }
  .importwin form {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .importwin.drag {
    border-color: var(--accent);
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
</style>
