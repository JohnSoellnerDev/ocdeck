<script lang="ts">
  // Cluster-Browser: Namespaces des gewählten Kontexts, darin Pods, Services und Routes.
  // Die Inhalte eines Namespace werden alle paar Sekunden neu gelesen, solange die Ansicht sichtbar ist.
  import { untrack } from 'svelte';
  import { api } from './api';
  import { age, describe, draftForwardFor, imageTag, ui, type Problem } from './state.svelte';
  import type { NamespaceInfo, PodInfo, RouteInfo, ServiceInfo } from './types';

  const REFRESH_MS = 5000;
  const FAV_KEY = 'ocdeck-favorites';
  const LAST_KEY = 'ocdeck-last-namespace';

  let namespaces = $state<NamespaceInfo[]>([]);
  let nsProblem = $state<Problem | null>(null);
  let nsLoading = $state(false);
  let filter = $state('');
  let selected = $state<string | null>(null);

  let pods = $state<PodInfo[]>([]);
  let services = $state<ServiceInfo[]>([]);
  let routes = $state<RouteInfo[]>([]);
  let dataProblem = $state<Problem | null>(null);
  let dataLoaded = $state(false);
  let now = $state(Date.now());

  function readJson<T>(key: string, fallback: T): T {
    try {
      return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
    } catch {
      return fallback;
    }
  }
  function writeJson(key: string, value: unknown) {
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch {
      // Dann gilt es nur bis zum Neuladen.
    }
  }

  let favorites = $state<string[]>(readJson(FAV_KEY, []));
  const favKey = (ns: string) => `${ui.context}|${ns}`;
  const isFav = (ns: string) => favorites.includes(favKey(ns));
  function toggleFav(ns: string) {
    favorites = isFav(ns) ? favorites.filter((f) => f !== favKey(ns)) : [...favorites, favKey(ns)];
    writeJson(FAV_KEY, favorites);
  }

  const visible = $derived(
    namespaces
      .filter((n) => n.name.includes(filter.trim().toLowerCase()))
      .toSorted((a, b) => Number(isFav(b.name)) - Number(isFav(a.name)) || a.name.localeCompare(b.name)),
  );

  async function loadNamespaces(context: string) {
    nsLoading = true;
    nsProblem = null;
    try {
      const r = await api.namespaces(context);
      if (ui.context !== context) return;
      namespaces = r.namespaces;
      const last = readJson<Record<string, string>>(LAST_KEY, {})[context];
      const fromKubeconfig = ui.contexts.find((c) => c.name === context)?.namespace;
      const wanted = [selected, last, fromKubeconfig].find((n) => n && namespaces.some((x) => x.name === n));
      selected = wanted ?? null;
    } catch (e) {
      if (ui.context !== context) return;
      namespaces = [];
      selected = null;
      nsProblem = describe(e);
    } finally {
      if (ui.context === context) nsLoading = false;
    }
  }

  function choose(ns: string) {
    selected = ns;
    writeJson(LAST_KEY, { ...readJson<Record<string, string>>(LAST_KEY, {}), [ui.context]: ns });
  }

  // Kontext gewechselt: Namespaces neu laden.
  $effect(() => {
    const context = ui.context;
    untrack(() => {
      selected = null;
      namespaces = [];
      if (context) void loadNamespaces(context);
    });
  });

  // Namespace gewählt: Inhalt laden und regelmäßig auffrischen.
  $effect(() => {
    const context = ui.context;
    const namespace = selected;
    untrack(() => {
      pods = [];
      services = [];
      routes = [];
      dataProblem = null;
      dataLoaded = false;
    });
    if (!context || !namespace) return;
    let current = true;
    let running = false;
    const load = async () => {
      if (running) return;
      running = true;
      try {
        const [p, s] = await Promise.all([api.pods(context, namespace), api.services(context, namespace)]);
        if (!current) return;
        pods = p.pods;
        services = s.services;
        routes = s.routes;
        dataProblem = null;
      } catch (e) {
        if (current) dataProblem = describe(e);
      } finally {
        running = false;
        if (current) {
          dataLoaded = true;
          now = Date.now();
        }
      }
    };
    void load();
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') void load();
    }, REFRESH_MS);
    return () => {
      current = false;
      clearInterval(timer);
    };
  });
</script>

<div class="explorer">
  <div class="nslist">
    <input class="in" bind:value={filter} placeholder="Namespace suchen" aria-label="Namespace suchen" />
    {#if nsProblem}
      <p class="sm err">{nsProblem.title}</p>
      {#if nsProblem.detail}<p class="sm mut">{nsProblem.detail}</p>{/if}
      <button class="btn" onclick={() => void loadNamespaces(ui.context)}>Erneut versuchen</button>
    {:else if nsLoading && namespaces.length === 0}
      <p class="sm mut">Lädt …</p>
    {:else if namespaces.length === 0}
      <p class="sm mut">Keine Namespaces sichtbar.</p>
    {/if}
    {#each visible as n (n.name)}
      <div class="nsrow" class:on={n.name === selected}>
        <button class="it grow" onclick={() => choose(n.name)} title={n.display_name ?? n.name}>{n.name}</button>
        <button
          class="star"
          class:fav={isFav(n.name)}
          aria-label={isFav(n.name) ? 'Favorit entfernen' : 'Als Favorit merken'}
          onclick={() => toggleFav(n.name)}>★</button
        >
      </div>
    {/each}
  </div>

  <div class="nsbody">
    {#if !selected}
      <div class="empty"><p class="mut">Links einen Namespace wählen.</p></div>
    {:else}
      <div class="row head">
        <b class="ttl">{selected}</b>
        <span class="mut sm">auf {ui.context}</span>
      </div>
      <div class="pane">
        {#if dataProblem}
          <div class="banner err">
            {dataProblem.title}{#if dataProblem.detail}. {dataProblem.detail}{/if}
          </div>
        {/if}

        <div class="h">Pods</div>
        {#if !dataLoaded}
          <p class="mut">Lädt …</p>
        {:else if pods.length === 0}
          <p class="mut">Keine Pods in diesem Namespace.</p>
        {:else}
          <table class="pods">
            <thead>
              <tr><th>Pod</th><th>Status</th><th>Bereit</th><th title="Neustarts">↻</th><th>Alter</th><th>Image</th></tr>
            </thead>
            <tbody>
              {#each pods as p (p.name)}
                <tr data-pod={p.name}>
                  <td title={p.name}><code>{p.name}</code></td>
                  <td><span class="bdg {p.severity === 'error' ? 'err' : p.severity}">{p.status}</span></td>
                  <td>{p.ready}</td>
                  <td>{p.restarts}</td>
                  <td>{age(p.created, now)}</td>
                  <td title={p.images.join('\n')}>{p.images[0] ? imageTag(p.images[0]) : ''}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}

        <div class="h">Services</div>
        {#if dataLoaded && services.length === 0}
          <p class="mut">Keine Services in diesem Namespace.</p>
        {/if}
        {#each services as s (s.name)}
          <div class="svc" data-service={s.name}>
            <code>svc/{s.name}</code>
            {#each s.ports as port (port.port)}
              <button
                class="btn sm"
                title="Als Forward in einen Arbeitsplatz übernehmen"
                onclick={() => draftForwardFor(ui.context, selected!, s.name, port.port)}
              >
                {port.port}{port.name ? ` ${port.name}` : ''} · Forward anlegen
              </button>
            {/each}
            {#if s.ports.length === 0}<span class="mut sm">ohne Ports</span>{/if}
          </div>
        {/each}

        {#if routes.length > 0}
          <div class="h">Routes</div>
          {#each routes as r (r.name)}
            <div class="svc">
              <code>{r.name}</code>
              <a href={r.url} target="_blank" rel="noopener noreferrer">{r.url}</a>
            </div>
          {/each}
        {/if}
      </div>
    {/if}
  </div>
</div>
