<script lang="ts">
  // ConfigMaps und Secrets eines Namespace. Secret-Werte holt erst ein Klick auf das Auge.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Icon from './Icon.svelte';
  import { attempt, copyText, errorText } from './state.svelte';
  import type { ConfigMapInfo, SecretInfo } from './types';

  let { context, namespace, refresh }: { context: string; namespace: string; refresh: number } = $props();

  let configmaps = $state<ConfigMapInfo[]>([]);
  let secrets = $state<SecretInfo[]>([]);
  let problems = $state<string[]>([]);
  let loaded = $state(false);
  let open = $state<Record<string, boolean>>({});
  let revealed = $state<Record<string, string>>({});

  $effect(() => {
    const [c, n] = [context, namespace];
    // Steigt bei jedem Neuladen des Namespace (`reload` im Explorer); gelesen, damit dann auch die
    // Konfiguration neu kommt.
    void refresh;
    let current = true;
    untrack(() => (revealed = {}));
    Promise.allSettled([api.configmaps(c, n), api.secrets(c, n)]).then(([maps, secs]) => {
      if (!current) return;
      const failed: string[] = [];
      if (maps.status === 'fulfilled') configmaps = maps.value.configmaps;
      else failed.push(`ConfigMaps: ${errorText(maps.reason)}`);
      if (secs.status === 'fulfilled') secrets = secs.value.secrets;
      else failed.push(`Secrets: ${errorText(secs.reason)}`);
      problems = failed;
      loaded = true;
    });
    return () => (current = false);
  });

  async function reveal(name: string, key: string) {
    const id = `${name}/${key}`;
    if (revealed[id] !== undefined) {
      delete revealed[id];
      return;
    }
    await attempt(async () => {
      const value = await api.secret(context, namespace, name, key);
      revealed[id] = value.text ?? `(binär, ${value.bytes} Bytes)`;
    });
  }
</script>

{#each problems as p (p)}<div class="banner err">{p}</div>{/each}

{#if loaded}
  <div class="label">ConfigMaps</div>
  {#each configmaps as c (c.name)}
    {@const id = `cm/${c.name}`}
    <div class="cfg" data-config={c.name}>
      <button class="chead" aria-expanded={!!open[id]} onclick={() => (open[id] = !open[id])}>
        <span class="chev"><Icon name="chevron" size={14} /></span>
        <code class="grow ell">{c.name}</code>
        <span class="count">{Object.keys(c.data).length}</span>
      </button>
      {#if open[id]}
        {#each Object.entries(c.data) as [key, value] (key)}
          <div class="kv">
            <code class="k">{key}</code>
            <button class="v" title="Wert kopieren" onclick={() => copyText(value)}>{value}</button>
          </div>
        {/each}
      {/if}
    </div>
  {:else}
    <p class="faint">Keine ConfigMaps</p>
  {/each}

  <div class="label">Secrets</div>
  {#each secrets as s (s.name)}
    {@const id = `secret/${s.name}`}
    <div class="cfg" data-secret={s.name}>
      <button class="chead" aria-expanded={!!open[id]} onclick={() => (open[id] = !open[id])}>
        <span class="chev"><Icon name="chevron" size={14} /></span>
        <code class="grow ell">{s.name}</code>
        <span class="count">{s.keys.length}</span>
      </button>
      {#if open[id]}
        {#each s.keys as key (key)}
          {@const value = revealed[`${s.name}/${key}`]}
          <div class="kv">
            <code class="k">{key}</code>
            {#if value !== undefined}
              <button class="v" title="Wert kopieren" onclick={() => copyText(value)}>{value}</button>
            {:else}
              <span class="v faint">••••••••</span>
            {/if}
            <button
              class="icon"
              aria-label={value !== undefined ? `${key} verbergen` : `${key} anzeigen`}
              onclick={() => reveal(s.name, key)}
            >
              <Icon name="eye" size={14} />
            </button>
          </div>
        {/each}
      {/if}
    </div>
  {:else}
    <p class="faint">Keine Secrets</p>
  {/each}
{/if}
