<script lang="ts">
  // Run a service on your own machine, with the configuration from the cluster. Shows what ocdeck
  // takes over and sets up the run configuration in IntelliJ. If you want, requests from the cluster
  // then go to the app on your machine. Explanations are behind ⓘ.
  import { onMount } from 'svelte';
  import { api, workloadRef } from './api';
  import { Busy, errorText, notify } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import { Newest } from './latest';
  import LocalDone from './LocalDone.svelte';
  import LocalTaken from './LocalTaken.svelte';
  import Modal from './Modal.svelte';
  import { loadLocalRuns, ui } from './state.svelte';
  import type { LocalPreview, LocalProject, LocalSetupResult, WorkloadInfo } from './types';

  let {
    context,
    namespace,
    workload,
    onclose,
  }: { context: string; namespace: string; workload: WorkloadInfo; onclose: () => void } = $props();

  const target = $derived(workloadRef(context, namespace, workload));

  let preview = $state<LocalPreview | null>(null);
  let problem = $state<string | null>(null);
  let project = $state('');
  let found = $state<LocalProject | null>(null);
  let projectProblem = $state<string | null>(null);
  let intercept = $state(false);
  /** Port on your machine for each of the app's ports in the pod. */
  let ports = $state<Record<string, number>>({});
  const busy = new Busy();
  /** The result of the setup. `ide` means with a run configuration for IntelliJ. */
  let done = $state<{ result: LocalSetupResult; ide: boolean } | null>(null);
  // Only the response to the last input counts.
  const previewRequest = new Newest();
  const projectRequest = new Newest();

  /** For comparing folder and service names. `Payment_API` matches `payment-api`. */
  const simple = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');
  /** Only the ports that are different locally. */
  const moved = $derived(Object.fromEntries(Object.entries(ports).filter(([p, l]) => Number(p) !== l)));
  const otherUser = $derived(preview?.redirected && preview.redirected.user !== ui.user ? preview.redirected.user : null);
  /** Why redirecting isn't possible. null if it is. */
  const blocked = $derived(
    preview?.protected
      ? 'Not possible. The cluster is read-only.'
      : preview?.debug
        ? 'Not possible while the debugger is running.'
        : otherUser
          ? `Not possible. ${otherUser} has already redirected it.`
          : null,
  );
  const canIntercept = $derived(!!preview && blocked === null);
  const appPorts = $derived(preview?.ports ?? []);
  const shortClass = (c: string) => c.split('.').pop() ?? c;

  /** Fetch the preview. The first time it also takes over what is already set up. */
  function load(delay: number, first = false) {
    previewRequest.run(
      () => api.localPreview(target, moved),
      (p) => {
        preview = p;
        problem = null;
        if (!first) return;
        ports = Object.fromEntries(p.ports.map((x) => [String(x.port), x.local]));
        intercept = p.setup?.intercept ?? false;
        project = p.setup?.project || p.projects.find((dir) => simple(dir.split('/').pop() ?? '') === simple(workload.name)) || '';
        if (project) checkProject();
      },
      { fail: (e) => (problem = errorText(e)), delay },
    );
  }

  function checkProject() {
    projectRequest.cancel();
    found = null;
    projectProblem = null;
    const path = project.trim();
    if (!path) return;
    // Wait briefly while typing, so not every letter becomes a request.
    projectRequest.run(
      () => api.localProject(path, workload.name),
      (f) => (found = f),
      { fail: (e) => (projectProblem = errorText(e)), delay: 350 },
    );
  }

  function setPort(port: number, value: string) {
    const n = Number(value);
    if (!Number.isInteger(n) || n < 1 || n > 65535) return;
    ports[String(port)] = n;
    // Only once typing pauses briefly. Otherwise every digit would send a request.
    load(500);
  }

  /** `intellij` is the project found, for which ocdeck creates a run configuration. */
  async function setup(intellij: LocalProject | null) {
    // Without IntelliJ, a run configuration that is already set up stays.
    const from = intellij ? { project: project.trim(), ...intellij } : (preview?.setup ?? { project: '', main_class: '', module: '' });
    await busy.run(async () => {
      const result = await api.localSetup(target, {
        project: from.project,
        main_class: from.main_class,
        module: from.module,
        intercept: intercept && canIntercept,
        ports: moved,
      });
      done = { result, ide: !!intellij };
      await loadLocalRuns();
      if (!intellij) {
        await api.localPrepare(result.id);
        await loadLocalRuns();
        notify(`${workload.name}: forwards open${result.setup.intercept ? ', redirect starting' : ''}`);
      }
    });
  }

  async function remove() {
    if (!preview?.setup) return;
    const { id } = preview;
    const removed = await busy.run(async () => {
      await api.localRemove(id);
      await loadLocalRuns();
    }, `Local run of ${workload.name} removed`);
    if (removed) onclose();
  }

  onMount(() => {
    load(0, true);
    return () => {
      previewRequest.cancel();
      projectRequest.cancel();
    };
  });
</script>

<Modal {onclose} top="6vh">
  <div class="win localwin" role="dialog" aria-label="Run {workload.name} locally" tabindex="-1">
    <header class="row">
      <h2 class="grow ell">Run {workload.name} locally</h2>
      <button class="icon" aria-label="Close" onclick={onclose}><Icon name="x" /></button>
    </header>

    {#if problem}
      <div class="banner err">{problem}</div>
    {:else if !preview}
      <div class="mut">Reading the configuration from the cluster …</div>
    {:else if done}
      <LocalDone {...done} {onclose} />
    {:else}
      {#if otherUser}
        <div class="banner warn" data-other-user>The service is running on {otherUser}'s machine right now.</div>
      {/if}

      <section class="sec">
        <div class="head">
          <h3>Taken from the cluster</h3>
          <Info label="What ocdeck takes over">
            The pod's configuration, meaning variables, ConfigMaps, Secrets and mounted files. Addresses of other services point
            to forwards to <code>localhost</code>, paths point to copies of the files. Values from Secrets are hidden here. In the
            env file they are in plain text, readable only by you.
          </Info>
        </div>
        <LocalTaken {preview} {namespace} kind={workload.kind} />
      </section>

      <section class="sec">
        <div class="head">
          <h3>IntelliJ project</h3>
          <Info label="What ends up in the project">
            ocdeck creates a run configuration in the project under <code>.run/</code>. Before each start it fetches the values
            from the cluster. Git ignores the files. Needs IntelliJ 2023.3 or newer.
          </Info>
        </div>
        <input
          class="in"
          list="local-projects"
          bind:value={project}
          oninput={checkProject}
          placeholder="/Users/you/projects/{workload.name}"
          aria-label="Folder of the IntelliJ project"
        />
        <datalist id="local-projects">
          {#each preview.projects as dir (dir)}<option value={dir}></option>{/each}
        </datalist>
        {#if found}
          <span class="found" data-project-found title={found.main_class}>
            <span class="tick"><Icon name="check" size={13} /></span>
            <code>{shortClass(found.main_class)}</code>
            <span class="faint">· module</span>
            <code>{found.module}</code>
          </span>
        {:else if projectProblem}
          <span class="err">{projectProblem}</span>
        {/if}
      </section>

      {#if appPorts.length > 0}
        <section class="sec">
          <div class="head">
            <h3>Your app's ports</h3>
            <Info label="What the ports are for">
              Your app listens on these ports on your machine. ocdeck sets <code>SERVER_PORT</code> and matching variables.
              If a port is already in use on your machine, pick another one.
            </Info>
          </div>
          <div class="ports">
            {#each appPorts as p (p.port)}
              <span class="ell">{p.name ?? 'Port'}</span>
              <code class="faint">Pod {p.port}</code>
              <span class="faint">→</span>
              <label class="port">
                <code class="faint">localhost:</code>
                <input
                  class="in sm"
                  type="number"
                  min="1"
                  max="65535"
                  value={ports[String(p.port)] ?? p.port}
                  aria-label="Local port for {p.port}"
                  onchange={(e) => setPort(p.port, e.currentTarget.value)}
                />
              </label>
            {/each}
          </div>
        </section>
      {/if}

      <section class="sec">
        <div class="intercept">
          <!-- The <label for> next to it gives the name. The check doesn't recognise that for buttons. -->
          <!-- svelte-ignore a11y_consider_explicit_label -->
          <button
            id="local-intercept"
            class="switch"
            role="switch"
            aria-checked={intercept}
            disabled={!canIntercept}
            onclick={() => (intercept = !intercept)}
            data-intercept><span></span></button
          >
          <div class="grow">
            <div class="row title">
              <label for="local-intercept"><b>{appPorts.length === 0 ? 'Stop the pods while my app runs' : 'Redirect cluster traffic to me'}</b></label>
              <Info label="How redirecting works">
                {#if appPorts.length === 0}
                  <p>The service has no ports. ocdeck stops its pods so that only your app does the work, for example on a queue.</p>
                {:else}
                  <p>
                    Instead of the pods, a small ocdeck relay runs and sends every request to your app. Until your app
                    responds, the old pod keeps serving requests.
                  </p>
                {/if}
                <p>If your app doesn't respond for 10 minutes, or ocdeck ends, the service runs in the cluster again by itself.</p>
              </Info>
            </div>
            <span class="faint hint">{blocked ?? 'Affects everyone in the namespace, including other developers.'}</span>
          </div>
        </div>
      </section>

      <footer class="row">
        {#if preview.setup}
          <button class="btn sm" disabled={busy.on} onclick={remove}>Remove setup</button>
        {/if}
        <span class="sp"></span>
        <button
          class="btn sm"
          disabled={busy.on || !!otherUser}
          title="Open the forwards and write the env file, without a run configuration"
          onclick={() => setup(null)}>Start without IntelliJ</button
        >
        <button class="btn sm pri" disabled={busy.on || !found} onclick={() => setup(found)}>Set up in IntelliJ</button>
      </footer>
    {/if}
  </div>
</Modal>

<style>
  .localwin {
    display: flex;
    flex-direction: column;
    gap: 16px;
    width: min(700px, calc(100vw - 32px));
    max-height: 82vh;
    padding: 18px 20px;
    overflow: auto;
  }
  .localwin > header {
    position: sticky;
    top: -18px;
    z-index: 1;
    margin: -18px -20px -6px;
    padding: 18px 20px 8px;
    background: var(--bg);
  }
  .localwin h3 {
    margin: 0;
    font-size: var(--fs-sm);
    font-weight: 600;
    color: var(--fg2);
  }
  .sec {
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .found {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-sm);
  }
  .tick {
    display: inline-flex;
    color: var(--ok);
  }
  .ports {
    display: grid;
    grid-template-columns: auto auto auto 1fr;
    gap: 6px 10px;
    align-items: center;
  }
  .port {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .port .in {
    width: 88px;
    font-family: var(--mono);
    font-size: var(--fs-sm);
  }
  .intercept {
    display: flex;
    align-items: flex-start;
    gap: 10px;
  }
  .intercept label {
    cursor: pointer;
  }
  .title {
    gap: 4px;
  }
  .hint {
    font-size: var(--fs-sm);
  }
  /* In line with the first line of text next to it. */
  .intercept .switch {
    margin-top: 1px;
  }
  @media (max-width: 560px) {
    .ports {
      grid-template-columns: auto auto;
    }
  }
</style>
