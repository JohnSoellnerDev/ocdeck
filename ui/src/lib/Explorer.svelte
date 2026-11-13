<script lang="ts">
  // Cluster-Browser: links die Namespaces, rechts Pods, Services, Konfiguration, Logs und Vergleich.
  // Pods und Services werden alle paar Sekunden neu gelesen, solange die Ansicht sichtbar ist.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Compare from './Compare.svelte';
  import Config from './Config.svelte';
  import Icon from './Icon.svelte';
  import Logs from './Logs.svelte';
  import PodPanel from './PodPanel.svelte';
  import Pods from './Pods.svelte';
  import {
    attempt,
    describe,
    draftForwardFor,
    findForward,
    isFavorite,
    openExternal,
    saveSettings,
    selectProfile,
    toggleFavorite,
    ui,
    type ExplorerTab,
    type Problem,
  } from './state.svelte';
  import type { NamespaceInfo, PodInfo, RouteInfo, ServiceInfo, WorkloadInfo } from './types';

  const REFRESH_MS = 5000;
  const OLD_FAV_KEY = 'ocdeck-favorites';
  const LAST_KEY = 'ocdeck-last-namespace';

  let namespaces = $state<NamespaceInfo[]>([]);
  let nsProblem = $state<Problem | null>(null);
  let nsLoading = $state(false);
  let filter = $state('');

  let pods = $state<PodInfo[]>([]);
  let services = $state<ServiceInfo[]>([]);
  let routes = $state<RouteInfo[]>([]);
  let workloads = $state<WorkloadInfo[]>([]);
  let dataProblem = $state<Problem | null>(null);
  let dataLoaded = $state(false);
  let loading = $state(false);
  let now = $state(Date.now());
  let refresh = $state(0);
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

  // Favoriten lagen früher nur im Browser. Einmalig zu den Einstellungen umziehen.
  const old = readJson<string[]>(OLD_FAV_KEY, []);
  if (old.length > 0) {
    const moved = old.map((f) => f.split('|')).filter((p) => p.length === 2).map(([context, namespace]) => ({ context, namespace }));
    void attempt(() => saveSettings({ favorites: [...ui.settings.favorites, ...moved] })).then((ok) => {
      if (ok) localStorage.removeItem(OLD_FAV_KEY);
    });
  }

  const isFav = (ns: string) => isFavorite(ui.context, ns);

  const visible = $derived(
    namespaces
      .filter((n) => n.name.includes(filter.trim().toLowerCase()))
      .toSorted((a, b) => Number(isFav(b.name)) - Number(isFav(a.name)) || a.name.localeCompare(b.name)),
  );

  const tabs = $derived<[ExplorerTab, string, number | null][]>([
    ['pods', 'Pods', dataLoaded ? pods.length : null],
    ['services', 'Services', dataLoaded ? services.length : null],
    ...(routes.length > 0 ? ([['routes', 'Routes', routes.length]] as [ExplorerTab, string, number][]) : []),
    ['config', 'Konfiguration', null],
    ['logs', 'Logs', null],
    ['compare', 'Vergleich', null],
  ]);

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
    ui.pod = null;
    ui.namespace = ns;
    ui.namespaceFor = ui.context;
    writeJson(LAST_KEY, { ...readJson<Record<string, string>>(LAST_KEY, {}), [ui.context]: ns });
  }

  async function load(context: string, namespace: string) {
    const mine = ++request;
    loading = true;
    try {
      // Workloads sind Beiwerk: Fehlt das Recht dafür, zeigt die Liste die Pods eben ungruppiert.
      const [p, s, w] = await Promise.all([
        api.pods(context, namespace),
        api.services(context, namespace),
        api.workloads(context, namespace).catch(() => ({ workloads: [] as WorkloadInfo[] })),
      ]);
      if (mine !== request) return;
      pods = p.pods;
      services = s.services;
      routes = s.routes;
      workloads = w.workloads;
      dataProblem = null;
      if (ui.tab === 'routes' && routes.length === 0) ui.tab = 'pods';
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

  function reload() {
    refresh += 1;
    if (ui.namespace) void load(ui.context, ui.namespace);
  }

  // Cluster gewechselt: Namespaces neu laden. Ein Namespace aus der Schnellsuche bleibt gewählt.
  $effect(() => {
    const context = ui.context;
    untrack(() => {
      if (ui.namespaceFor !== context) {
        ui.namespace = null;
        ui.pod = null;
      }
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
      workloads = [];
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
          onclick={() => attempt(() => toggleFavorite(ui.context, n.name))}
        >
          <Icon name="star" size={14} />
        </button>
      </div>
    {/each}
  </div>

  {#if !ui.namespace}
    <div class="empty faint">{nsLoading ? '' : 'Namespace wählen'}</div>
  {:else}
    <div class="page wide" class:fill={ui.tab === 'logs'}>
      <header class="top">
        <h1 class="grow ell">{ui.namespace}</h1>
        <button class="icon" class:spin={loading} aria-label="Aktualisieren" title="Aktualisieren" onclick={reload}>
          <Icon name="refresh" />
        </button>
      </header>

      <div class="tabs" role="tablist">
        {#each tabs as [id, label, count] (id)}
          <button role="tab" aria-selected={ui.tab === id} onclick={() => (ui.tab = id)}>
            {label}{#if count !== null}<span class="count">{count}</span>{/if}
          </button>
        {/each}
      </div>

      {#if dataProblem && ui.tab !== 'config' && ui.tab !== 'compare'}
        <div class="banner err">
          {dataProblem.title}{#if dataProblem.detail}. {dataProblem.detail}{/if}
        </div>
      {/if}

      {#if ui.tab === 'pods'}
        {#if dataLoaded && pods.length === 0 && workloads.length === 0 && !dataProblem}
          <p class="faint">Keine Pods</p>
        {:else if dataLoaded}
          <Pods {pods} {workloads} context={ui.context} namespace={ui.namespace} {now} {reload} />
        {/if}
      {:else if ui.tab === 'services'}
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
      {:else if ui.tab === 'routes'}
        <div class="rows">
          {#each routes as r (r.name)}
            <div class="svc">
              <code>{r.name}</code>
              <a class="grow ell" href={r.url} target="_blank" rel="noopener noreferrer" onclick={(e) => openExternal(e, r.url)}>{r.url}</a>
            </div>
          {/each}
        </div>
      {:else if ui.tab === 'config'}
        <Config context={ui.context} namespace={ui.namespace} {refresh} />
      {:else if ui.tab === 'logs'}
        <Logs context={ui.context} namespace={ui.namespace} {pods} {workloads} />
      {:else}
        <Compare context={ui.context} namespace={ui.namespace} />
      {/if}
    </div>
    {#if ui.pod}
      {#key ui.pod}
        <PodPanel context={ui.context} namespace={ui.namespace} name={ui.pod} {reload} />
      {/key}
    {/if}
  {/if}
</div>
