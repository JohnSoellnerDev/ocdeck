<script lang="ts">
  // Cluster-Browser: Namespaces des gewählten Clusters, darin Pods, Services und Routes.
  // Der Inhalt wird alle paar Sekunden neu gelesen, solange die Ansicht sichtbar ist.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Icon from './Icon.svelte';
  import { age, describe, draftForwardFor, findForward, imageTag, selectProfile, ui, type Problem } from './state.svelte';
  import type { NamespaceInfo, PodInfo, RouteInfo, ServiceInfo } from './types';

  const REFRESH_MS = 5000;
  const FAV_KEY = 'ocdeck-favorites';
  const LAST_KEY = 'ocdeck-last-namespace';

  let namespaces = $state<NamespaceInfo[]>([]);
  let nsProblem = $state<Problem | null>(null);
  let nsLoading = $state(false);
  let filter = $state('');

  let tab = $state<'pods' | 'services' | 'routes'>('pods');
  let pods = $state<PodInfo[]>([]);
  let services = $state<ServiceInfo[]>([]);
  let routes = $state<RouteInfo[]>([]);
  let dataProblem = $state<Problem | null>(null);
  let dataLoaded = $state(false);
  let loading = $state(false);
  let now = $state(Date.now());
  let request = 0;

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
      const wanted = [ui.namespace, last, fromKubeconfig].find((n) => n && namespaces.some((x) => x.name === n));
      ui.namespace = wanted ?? null;
      ui.namespaceFor = context;
    } catch (e) {
      if (ui.context !== context) return;
      namespaces = [];
      ui.namespace = null;
      nsProblem = describe(e);
    } finally {
      if (ui.context === context) nsLoading = false;
    }
  }

  function choose(ns: string) {
    ui.namespace = ns;
    ui.namespaceFor = ui.context;
    writeJson(LAST_KEY, { ...readJson<Record<string, string>>(LAST_KEY, {}), [ui.context]: ns });
  }

  async function load(context: string, namespace: string) {
    const mine = ++request;
    loading = true;
    try {
      const [p, s] = await Promise.all([api.pods(context, namespace), api.services(context, namespace)]);
      if (mine !== request) return;
      pods = p.pods;
      services = s.services;
      routes = s.routes;
      dataProblem = null;
      if (tab === 'routes' && routes.length === 0) tab = 'pods';
    } catch (e) {
      if (mine === request) dataProblem = describe(e);
    } finally {
      if (mine === request) {
        loading = false;
        dataLoaded = true;
        now = Date.now();
      }
    }
  }

  // Cluster gewechselt: Namespaces neu laden. Ein Namespace aus der Schnellsuche bleibt gewählt.
  $effect(() => {
    const context = ui.context;
    untrack(() => {
      if (ui.namespaceFor !== context) ui.namespace = null;
      namespaces = [];
      if (context) void loadNamespaces(context);
    });
  });

  // Namespace gewählt: Inhalt laden und regelmäßig auffrischen.
  $effect(() => {
    const context = ui.context;
    const namespace = ui.namespace;
    untrack(() => {
      request += 1;
      pods = [];
      services = [];
      routes = [];
      dataProblem = null;
      dataLoaded = false;
      loading = false;
    });
    if (!context || !namespace) return;
    untrack(() => void load(context, namespace));
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible' && !loading) void load(context, namespace);
    }, REFRESH_MS);
    return () => {
      clearInterval(timer);
      request += 1;
    };
  });
</script>

<div class="explorer">
  <div class="nslist">
    <label class="search">
      <Icon name="search" size={14} />
      <input bind:value={filter} placeholder="Namespace" aria-label="Namespace suchen" />
    </label>
    {#if nsProblem}
      <div class="note">
        <span class="err">{nsProblem.title}</span>
        <button class="lnk" onclick={() => void loadNamespaces(ui.context)}><Icon name="refresh" size={13} />Erneut versuchen</button>
      </div>
    {:else if !nsLoading && namespaces.length === 0}
      <div class="note faint">Keine Namespaces</div>
    {/if}
    {#each visible as n (n.name)}
      <div class="nsrow" class:on={n.name === ui.namespace}>
        <button class="nav grow" onclick={() => choose(n.name)}><span class="ell">{n.name}</span></button>
        <button
          class="star"
          class:fav={isFav(n.name)}
          aria-label={isFav(n.name) ? 'Favorit entfernen' : 'Als Favorit merken'}
          onclick={() => toggleFav(n.name)}
        >
          <Icon name="star" size={14} />
        </button>
      </div>
    {/each}
  </div>

  {#if !ui.namespace}
    <div class="empty faint">{nsLoading ? '' : 'Namespace wählen'}</div>
  {:else}
    <div class="page wide">
      <header class="top">
        <h1 class="grow ell">{ui.namespace}</h1>
        <button
          class="icon"
          class:spin={loading}
          aria-label="Aktualisieren"
          title="Aktualisieren"
          onclick={() => ui.namespace && void load(ui.context, ui.namespace)}
        >
          <Icon name="refresh" />
        </button>
      </header>

      <div class="tabs" role="tablist">
        <button role="tab" aria-selected={tab === 'pods'} onclick={() => (tab = 'pods')}>
          Pods<span class="count">{dataLoaded ? pods.length : ''}</span>
        </button>
        <button role="tab" aria-selected={tab === 'services'} onclick={() => (tab = 'services')}>
          Services<span class="count">{dataLoaded ? services.length : ''}</span>
        </button>
        {#if routes.length > 0}
          <button role="tab" aria-selected={tab === 'routes'} onclick={() => (tab = 'routes')}>
            Routes<span class="count">{routes.length}</span>
          </button>
        {/if}
      </div>

      {#if dataProblem}
        <div class="banner err">
          {dataProblem.title}{#if dataProblem.detail}. {dataProblem.detail}{/if}
        </div>
      {/if}

      {#if tab === 'pods'}
        {#if dataLoaded && pods.length === 0 && !dataProblem}
          <p class="faint">Keine Pods</p>
        {:else if pods.length > 0}
          <table class="pods">
            <thead>
              <tr>
                <th>Pod</th><th>Status</th><th class="num">Bereit</th><th class="num" title="Neustarts">↻</th>
                <th class="num">Alter</th><th>Version</th>
              </tr>
            </thead>
            <tbody>
              {#each pods as p (p.name)}
                {@const tone = p.severity === 'error' ? 'err' : p.severity}
                <tr data-pod={p.name}>
                  <td title={p.name}>
                    <span class="name"><span class="dot {tone}"></span><code class="ell">{p.name}</code></span>
                  </td>
                  <td class="status {tone === 'ok' ? 'mut' : tone}">{p.status}</td>
                  <td class="num">{p.ready}</td>
                  <td class="num mut">{p.restarts}</td>
                  <td class="num mut">{age(p.created, now)}</td>
                  <td class="mut" title={p.images.join('\n')}>{p.images[0] ? imageTag(p.images[0]) : ''}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      {:else if tab === 'services'}
        {#if dataLoaded && services.length === 0 && !dataProblem}
          <p class="faint">Keine Services</p>
        {/if}
        <div class="rows">
          {#each services as s (s.name)}
            <div class="svc" data-service={s.name}>
              <code class="grow ell">{s.name}</code>
              {#each s.ports as port (port.port)}
                {@const existing = findForward(ui.context, ui.namespace, s.name, port.port)}
                {#if existing}
                  <button class="chip done" title="Zum Profil „{existing.profile.name}“" onclick={() => selectProfile(existing.profile.id)}>
                    <Icon name="check" size={13} />{port.port}
                    <span class="faint">→ {existing.forward.local_port}</span>
                  </button>
                {:else}
                  <button
                    class="chip"
                    title="Forward anlegen"
                    aria-label="Forward für {s.name}:{port.port} anlegen"
                    onclick={() => ui.namespace && draftForwardFor(ui.context, ui.namespace, s.name, port.port)}
                  >
                    <Icon name="plus" size={13} />{port.port}
                    {#if port.name}<span class="faint">{port.name}</span>{/if}
                  </button>
                {/if}
              {/each}
            </div>
          {/each}
        </div>
      {:else}
        <div class="rows">
          {#each routes as r (r.name)}
            <div class="svc">
              <code>{r.name}</code>
              <a class="grow ell" href={r.url} target="_blank" rel="noopener noreferrer">{r.url}</a>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</div>
