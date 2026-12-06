<script lang="ts">
  // Cluster-Browser: links die Namespaces, rechts Pods, Services, Konfiguration, Logs und Vergleich.
  // Pods und Services werden alle paar Sekunden neu gelesen, solange die Ansicht sichtbar ist.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Compare from './Compare.svelte';
  import Config from './Config.svelte';
  import { draftForwardFor } from './draft';
  import { attempt, errorText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import { Newest } from './latest';
  import Logs from './Logs.svelte';
  import PodPanel from './PodPanel.svelte';
  import Pods from './Pods.svelte';
  import {
    findForward,
    isFavorite,
    openExternal,
    selectProfile,
    toggleFavorite,
    ui,
    type ExplorerTab,
  } from './state.svelte';
  import type { PodInfo, RouteInfo, ServiceInfo, WorkloadInfo } from './types';

  const REFRESH_MS = 5000;
  const LAST_KEY = 'ocdeck-last-namespace';

  /** Was im gewählten Namespace liegt. */
  type Content = { pods: PodInfo[]; services: ServiceInfo[]; routes: RouteInfo[]; workloads: WorkloadInfo[] };
  const NOTHING: Content = { pods: [], services: [], routes: [], workloads: [] };

  let namespaces = $state<string[]>([]);
  let nsProblem = $state<string | null>(null);
  let nsLoading = $state(false);
  let filter = $state('');

  let data = $state.raw<Content>(NOTHING);
  let dataProblem = $state<string | null>(null);
  /** Kam für den Namespace schon eine Antwort, auch ein Fehler? Vorher zeigen die Reiter keine Zahlen. */
  let dataLoaded = $state(false);
  let loading = $state(false);
  let now = $state(Date.now());
  let refresh = $state(0);
  // Es zählt nur die Antwort auf den letzten Abruf; ein Wechsel von Cluster oder Namespace sagt ihn ab.
  const nsRequest = new Newest();
  const dataRequest = new Newest();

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

  const isFav = (ns: string) => isFavorite(ui.context, ns);

  const visible = $derived(
    namespaces
      .filter((n) => n.includes(filter.trim().toLowerCase()))
      .toSorted((a, b) => Number(isFav(b)) - Number(isFav(a)) || a.localeCompare(b)),
  );

  const tabs = $derived<[ExplorerTab, string, number | null][]>([
    ['pods', 'Pods', dataLoaded ? data.pods.length : null],
    ['services', 'Services', dataLoaded ? data.services.length : null],
    ...(data.routes.length > 0 ? ([['routes', 'Routes', data.routes.length]] as [ExplorerTab, string, number][]) : []),
    ['config', 'Konfiguration', null],
    ['logs', 'Logs', null],
    ['compare', 'Vergleich', null],
  ]);

  function loadNamespaces(context: string) {
    nsLoading = true;
    nsProblem = null;
    void nsRequest.run(
      () => api.namespaces(context),
      (r) => {
        namespaces = r.namespaces;
        const last = readJson<Record<string, string>>(LAST_KEY, {})[context];
        const fromKubeconfig = ui.contexts.find((c) => c.name === context)?.namespace;
        ui.namespace = [ui.namespace, last, fromKubeconfig].find((n) => n && namespaces.includes(n)) ?? null;
        nsLoading = false;
      },
      {
        fail: (e) => {
          namespaces = [];
          ui.namespace = null;
          nsProblem = errorText(e);
          nsLoading = false;
        },
      },
    );
  }

  function choose(ns: string) {
    ui.pod = null;
    ui.namespace = ns;
    writeJson(LAST_KEY, { ...readJson<Record<string, string>>(LAST_KEY, {}), [ui.context]: ns });
  }

  function load(context: string, namespace: string) {
    loading = true;
    const settle = () => {
      loading = false;
      dataLoaded = true;
      now = Date.now();
    };
    void dataRequest.run(
      () =>
        Promise.all([
          api.pods(context, namespace),
          api.services(context, namespace),
          // Workloads sind Beiwerk: Fehlt das Recht dafür, zeigt die Liste die Pods eben ungruppiert.
          api.workloads(context, namespace).catch(() => ({ workloads: [] as WorkloadInfo[] })),
        ]),
      ([p, s, w]) => {
        data = { pods: p.pods, services: s.services, routes: s.routes, workloads: w.workloads };
        dataProblem = null;
        if (ui.tab === 'routes' && s.routes.length === 0) ui.tab = 'pods';
        settle();
      },
      {
        fail: (e) => {
          dataProblem = errorText(e);
          settle();
        },
      },
    );
  }

  function reload() {
    refresh += 1;
    if (ui.namespace) load(ui.context, ui.namespace);
  }

  // Beim Öffnen und nach jedem Clusterwechsel die Namespaces laden; ein schon gewählter, etwa aus der
  // Schnellsuche, bleibt, wenn es ihn gibt.
  $effect(() => {
    const context = ui.context;
    namespaces = [];
    if (context) loadNamespaces(context);
    return () => nsRequest.cancel();
  });

  // Namespace gewählt: Inhalt laden und regelmäßig auffrischen.
  $effect(() => {
    const context = ui.context;
    const namespace = ui.namespace;
    untrack(() => {
      data = NOTHING;
      dataProblem = null;
      dataLoaded = false;
      loading = false;
    });
    if (!context || !namespace) return;
    untrack(() => load(context, namespace));
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible' && !loading) load(context, namespace);
    }, REFRESH_MS);
    return () => {
      clearInterval(timer);
      dataRequest.cancel();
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
        <span class="err">{nsProblem}</span>
        <button class="lnk" onclick={() => void loadNamespaces(ui.context)}><Icon name="refresh" size={13} />Erneut versuchen</button>
      </div>
    {:else if !nsLoading && namespaces.length === 0}
      <div class="note faint">Keine Namespaces</div>
    {/if}
    {#each visible as n (n)}
      <div class="nsrow" class:on={n === ui.namespace}>
        <button class="nav grow" onclick={() => choose(n)}><span class="ell">{n}</span></button>
        <button
          class="star"
          class:fav={isFav(n)}
          aria-label={isFav(n) ? 'Favorit entfernen' : 'Als Favorit merken'}
          onclick={() => attempt(() => toggleFavorite(ui.context, n))}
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
        <div class="banner err">{dataProblem}</div>
      {/if}

      {#if ui.tab === 'pods'}
        {#if dataLoaded && data.pods.length === 0 && data.workloads.length === 0 && !dataProblem}
          <p class="faint">Keine Pods</p>
        {:else if dataLoaded}
          <Pods pods={data.pods} workloads={data.workloads} context={ui.context} namespace={ui.namespace} {now} {reload} />
        {/if}
      {:else if ui.tab === 'services'}
        {#if dataLoaded && data.services.length === 0 && !dataProblem}
          <p class="faint">Keine Services</p>
        {/if}
        <div class="rows">
          {#each data.services as s (s.name)}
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
          {#each data.routes as r (r.name)}
            <div class="svc">
              <code>{r.name}</code>
              <a class="grow ell" href={r.url} target="_blank" rel="noopener noreferrer" onclick={(e) => openExternal(e, r.url)}>{r.url}</a>
            </div>
          {/each}
        </div>
      {:else if ui.tab === 'config'}
        <Config context={ui.context} namespace={ui.namespace} {refresh} />
      {:else if ui.tab === 'logs'}
        <Logs context={ui.context} namespace={ui.namespace} pods={data.pods} workloads={data.workloads} />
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

<style>
  .explorer {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .nslist {
    width: 236px;
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 14px 10px;
    border-right: 1px solid var(--line);
    overflow: auto;
  }
  .nslist .search {
    margin-bottom: 8px;
  }
  .nsrow {
    display: flex;
    align-items: center;
    flex: none;
    border-radius: var(--r-md);
  }
  .nsrow:hover {
    background: var(--hover);
  }
  .nsrow.on {
    background: var(--active);
    font-weight: 550;
  }
  .nsrow .nav,
  .nsrow .nav:hover {
    background: none;
    font-weight: inherit;
  }
  .star {
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    flex: none;
    border: 0;
    background: none;
    color: var(--fg3);
    opacity: 0;
  }
  .nsrow:hover .star,
  .star:focus-visible,
  .star.fav {
    opacity: 1;
  }
  .star.fav {
    color: var(--warn);
  }
  .star.fav :global(svg) {
    fill: currentColor;
  }
  .tabs {
    display: flex;
    gap: 22px;
    margin-bottom: 6px;
    border-bottom: 1px solid var(--line);
  }
  .tabs button {
    display: flex;
    align-items: baseline;
    gap: 6px;
    margin-bottom: -1px;
    padding: 0 0 9px;
    border: 0;
    border-bottom: 2px solid transparent;
    background: none;
    color: var(--fg2);
  }
  .tabs button:hover {
    color: var(--fg);
  }
  .tabs [aria-selected='true'] {
    border-color: var(--fg);
    color: var(--fg);
    font-weight: 550;
  }
  .rows {
    padding-top: 8px;
  }
  .svc {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 8px;
    min-height: 46px;
    padding: 9px 0;
    border-bottom: 1px solid var(--line);
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 26px;
    padding: 0 10px 0 7px;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
    background: none;
    font-family: var(--mono);
    font-size: var(--fs-sm);
  }
  .chip:hover {
    border-color: var(--fg3);
    background: var(--hover);
  }
  .chip :global(svg) {
    color: var(--fg3);
  }
  .chip.done {
    border-color: transparent;
    background: color-mix(in srgb, var(--ok) 13%, transparent);
  }
  .chip.done :global(svg) {
    color: var(--ok);
  }
</style>
