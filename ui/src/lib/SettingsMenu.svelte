<script lang="ts">
  // Die wenigen Einstellungen, als Aufklappmenü in der Seitenleiste.
  import { dismiss } from './dismiss';
  import { attempt } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import { isProtected, saveSettings, ui } from './state.svelte';

  let open = $state(false);
  let wrap = $state<HTMLElement>();
  // Das Menü ist breiter als die Seitenleiste und würde von ihr abgeschnitten;
  // deshalb hängt es frei im Fenster, unter dem Knopf.
  let place = $state('');

  function toggle() {
    const box = wrap?.getBoundingClientRect();
    if (box) place = `left:${Math.round(box.left)}px;top:${Math.round(box.bottom + 6)}px`;
    open = !open;
  }

  const locked = $derived(isProtected(ui.context));

  function toggleLock() {
    const rest = ui.settings.protected_contexts.filter((c) => c !== ui.context);
    return saveSettings({ protected_contexts: locked ? rest : [...rest, ui.context] });
  }
</script>

<div class="menuwrap" bind:this={wrap} {@attach open && dismiss(() => (open = false))}>
  <button class="icon" aria-label="Einstellungen" aria-expanded={open} title="Einstellungen" onclick={toggle}>
    <Icon name="sliders" />
  </button>
  {#if open}
    <div class="menu floating" role="menu" style={place}>
      <label class="opt">
        <span class="grow">Benachrichtigungen</span>
        <button
          class="switch"
          role="switch"
          aria-checked={ui.settings.notifications}
          aria-label="Benachrichtigungen"
          onclick={() => attempt(() => saveSettings({ notifications: !ui.settings.notifications }))}><span></span></button
        >
      </label>
      <label class="opt">
        <span class="grow">Beim Start fortsetzen</span>
        <button
          class="switch"
          role="switch"
          aria-checked={ui.settings.restore}
          aria-label="Beim Start fortsetzen"
          onclick={() => attempt(() => saveSettings({ restore: !ui.settings.restore }))}><span></span></button
        >
      </label>
      {#if ui.context}
        <label class="opt">
          <span class="grow">Schreibschutz für diesen Cluster</span>
          <button class="switch" role="switch" aria-checked={locked} aria-label="Schreibschutz" onclick={() => attempt(toggleLock)}
            ><span></span></button
          >
        </label>
      {/if}
    </div>
  {/if}
</div>

<style>
  .menu.floating {
    position: fixed;
    right: auto;
    min-width: 280px;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 7px 9px;
    font-weight: 400;
  }
</style>
