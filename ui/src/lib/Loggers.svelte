<script lang="ts">
  // Log levels of a service at runtime, through Spring Boot Actuator. A change applies in all
  // ready pods until they restart. If the service doesn't expose /loggers, ocdeck can expose it
  // on request. The pods restart for that.
  import { onMount } from 'svelte';
  import { api, workloadRef } from './api';
  import { attempt, Busy, errorText, notify } from './feedback.svelte';
  import { KIND_LABEL } from './format';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import { isProtected } from './state.svelte';
  import type { LoggersReply, WorkloadInfo } from './types';

  let {
    context,
    namespace,
    workload,
    onclose,
  }: { context: string; namespace: string; workload: WorkloadInfo; onclose: () => void } = $props();

  /** Nobody reads more rows at once. The search narrows it down. */
  const LIMIT = 60;
  /** Which names the core accepts as loggers (`valid_logger` in src/actuator.rs). */
  const VALID = /^[A-Za-z0-9_.$-]{1,300}$/;
  /** How often, and for how long, to check after exposing whether a new pod is ready. */
  const RESTART_POLL = 2000;
  const RESTART_WAIT = 180_000;

  /** The core's last response. It stays when a later request fails. */
  let reply = $state<LoggersReply | null>(null);
  /** The last request failed. */
  let failure = $state<string | null>(null);
  /** Checks continue until then. It applies from the moment the dialog opens, in case exposing started a moment ago. */
  let pollUntil = Date.now() + RESTART_WAIT;
  /** The pods did not become ready in time. */
  let gaveUp = $state(false);
  let filter = $state('');
  const busy = new Busy();
  let search = $state<HTMLInputElement>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;

  const target = $derived(workloadRef(context, namespace, workload));
  const locked = $derived(isProtected(context));
  const loggers = $derived(reply?.state === 'ready' ? reply.loggers : []);

  async function load() {
    clearTimeout(timer);
    try {
      reply = await api.loggers(target);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
    // After exposing, the pods restart and the actuator needs a moment. Until then it answers
    // with an error or not at all.
    const waiting = !!reply?.exposed && (failure !== null || reply.state === 'starting' || reply.state === 'error');
    if (waiting && !closed) {
      if (Date.now() < pollUntil) timer = setTimeout(() => void load(), RESTART_POLL);
      else gaveUp = true;
    }
  }

  onMount(() => {
    void load().then(() => search?.focus());
    return () => {
      closed = true;
      clearTimeout(timer);
    };
  });

  // Without a search, show ROOT, the groups and everything that is set explicitly.
  const matches = $derived.by(() => {
    const f = filter.trim().toLowerCase();
    return f
      ? loggers.filter((l) => l.name.toLowerCase().includes(f))
      : loggers.filter((l) => l.name === 'ROOT' || l.group || l.configured !== null);
  });
  // A package that doesn't exist as a logger yet. Spring creates it when it is set.
  const fresh = $derived.by(() => {
    const name = filter.trim();
    return VALID.test(name) && !loggers.some((l) => l.name === name) ? name : null;
  });

  const set = (name: string, level: string | null) =>
    busy.run(async () => {
      await attempt(async () => {
        const r = await api.setLogger(target, name, level);
        if (r.failed.length > 0) notify(`${name}: not set in ${r.failed.length} of ${r.pods} pods. ${r.failed[0].message}`, 'err');
        else notify(level ? `${name} set to ${level}` : `${name} reset`);
      });
      // Even after an error. The selection should show what applies in the service right now.
      await load();
    });

  const expose = () =>
    busy.run(async () => {
      if (await attempt(() => api.exposeLoggers(target))) {
        notify(`${workload.name} restarts with /loggers exposed`);
        pollUntil = Date.now() + RESTART_WAIT;
        gaveUp = false;
      }
      await load();
    });

  async function conceal() {
    if (await busy.run(() => api.concealLoggers(target), `${workload.name} restarts without exposing /loggers`)) onclose();
  }
</script>

<Modal {onclose}>
  <div class="win logwin" role="dialog" aria-label="Log levels of {workload.name}" tabindex="-1">
    <header class="row">
      <h2 class="grow ell">Log levels · {workload.name}</h2>
      <button class="icon" aria-label="Close" onclick={onclose}><Icon name="x" /></button>
    </header>
    {#if failure}
      <div class="banner err">{failure}</div>
    {:else if !reply}
      <div class="mut">Looking for the actuator …</div>
    {:else if reply.state === 'error'}
      <div class="banner err">{reply.message}</div>
    {:else if reply.state === 'starting'}
      <div class="mut" data-phase="starting">
        {gaveUp ? 'No new pod is ready yet. The pod list shows why.' : 'Pods are restarting …'}
      </div>
    {:else if reply.state === 'hidden'}
      {#if reply.exposed}
        <div class="banner err">/actuator/loggers does not respond even though it is exposed.</div>
      {:else}
        <div data-phase="hidden">The service does not expose /actuator/loggers.</div>
        {#if !locked}
          {#if reply.outside.length > 0}
            <div class="warn" data-outside>
              Through {reply.outside.join(', ')}, /actuator/loggers would then also be reachable from outside the cluster.
            </div>
          {/if}
          <div class="row">
            <button class="btn pri" disabled={busy.on} onclick={expose}>Expose and restart</button>
          </div>
          <div class="faint">
            Sets MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE on the {KIND_LABEL[workload.kind]} until you stop exposing it.
          </div>
        {/if}
      {/if}
    {:else}
      {@const { levels, pods } = reply}
      <input class="in" bind:this={search} bind:value={filter} placeholder="Logger or package" aria-label="Search loggers" />
      <div class="list">
        {#each matches.slice(0, LIMIT) as l (`${l.group}:${l.name}`)}
          <div class="logger" data-logger={l.name}>
            <code class="grow ell" title={l.name}>{l.name}</code>
            {#if l.group}<span class="faint">Group</span>{/if}
            <select
              class="in sm"
              class:inherited={!l.configured}
              value={l.configured ?? ''}
              disabled={busy.on}
              aria-label="Level of {l.name}"
              onchange={(e) => set(l.name, e.currentTarget.value || null)}
            >
              {#if !l.configured}<option value="">{l.effective ?? '–'}</option>{/if}
              {#each levels as level (level)}<option value={level}>{level}</option>{/each}
            </select>
            {#if l.configured && l.name !== 'ROOT'}
              <button class="icon" aria-label="Reset {l.name}" title="Reset" disabled={busy.on} onclick={() => set(l.name, null)}>
                <Icon name="x" size={13} />
              </button>
            {:else}
              <span class="gap"></span>
            {/if}
          </div>
        {/each}
        {#if fresh}
          <div class="logger" data-logger={fresh}>
            <code class="grow ell" title={fresh}>{fresh}</code>
            <select class="in sm inherited" value="" disabled={busy.on} aria-label="Level of {fresh}" onchange={(e) => set(fresh, e.currentTarget.value)}>
              <option value="" disabled>Level</option>
              {#each levels as level (level)}<option value={level}>{level}</option>{/each}
            </select>
            <span class="gap"></span>
          </div>
        {/if}
        {#if matches.length > LIMIT}
          <div class="faint">{matches.length - LIMIT} more, narrow the search</div>
        {/if}
      </div>
      <div class="faint">
        {pods === 1 ? 'Applies until the pod restarts next.' : `Applies in all ${pods} pods until they restart next.`}
      </div>
    {/if}
    {#if reply?.exposed && !locked}
      <footer class="row">
        <span class="sp"></span>
        <button class="btn sm" disabled={busy.on} onclick={conceal}>Stop exposing</button>
      </footer>
    {/if}
  </div>
</Modal>

<style>
  .logwin {
    display: flex;
    flex-direction: column;
    gap: 12px;
    width: min(560px, calc(100vw - 32px));
    max-height: 70vh;
    padding: 18px 20px;
  }
  .list {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: auto;
  }
  .logger {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 36px;
    border-bottom: 1px solid var(--line);
  }
  .logger select.in {
    width: 104px;
    padding: 0 6px;
  }
  .logger select.inherited {
    color: var(--fg2);
  }
  .logger .gap {
    width: 28px;
    flex: none;
  }
</style>
