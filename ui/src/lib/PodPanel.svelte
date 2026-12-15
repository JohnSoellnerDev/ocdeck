<script lang="ts">
  // Details of a pod. At the top the likely cause if it is not running, below that the containers with
  // their state and the end of the previous run, and the events last.
  import { api, ApiError } from './api';
  import ConfirmButton from './ConfirmButton.svelte';
  import { attempt, errorText, notify } from './feedback.svelte';
  import { age, imageTag, SEVERITY_TONE, statusClass } from './format';
  import Icon from './Icon.svelte';
  import { isProtected, showLogs, ui } from './state.svelte';
  import type { Diagnosis, EventInfo, PodDetail } from './types';

  let { context, namespace, name, reload }: { context: string; namespace: string; name: string; reload: () => void } = $props();

  const REFRESH_MS = 5000;

  let detail = $state<PodDetail | null>(null);
  let events = $state<EventInfo[]>([]);
  let diagnosis = $state<Diagnosis | null>(null);
  /** Last log lines of the container the diagnosis names. */
  let tail = $state<string[]>([]);
  let problem = $state<string | null>(null);
  let now = $state(Date.now());

  const locked = $derived(isProtected(context));
  const tone = $derived(detail ? SEVERITY_TONE[detail.severity] : 'mut');

  $effect(() => {
    const pod = name;
    let current = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // The lines of an ended run don't change any more. They are only fetched again when the run changes.
    let tailFor = '';
    const loadTail = async (want: NonNullable<Diagnosis['logs']>, key: string) => {
      try {
        const r = await api.logTail(context, namespace, pod, want.container, want.previous);
        if (current && tailFor === key) tail = r.lines;
      } catch {
        // Without lines the cause stays. The logs are still available through the button.
      }
    };
    const load = async () => {
      try {
        const r = await api.pod(context, namespace, pod);
        if (!current) return;
        detail = r.pod;
        events = r.events;
        diagnosis = r.diagnosis;
        problem = null;
        now = Date.now();
        const want = r.diagnosis?.logs ?? null;
        const key = want ? `${want.container}|${want.previous}|${r.pod.restarts}` : '';
        if (key !== tailFor) {
          tailFor = key;
          tail = [];
          if (want) await loadTail(want, key);
        } else if (want && !want.previous) {
          // The container is still running and keeps writing.
          await loadTail(want, key);
        }
      } catch (e) {
        if (!current) return;
        problem = e instanceof ApiError && e.kind === 'not_found' ? 'This pod no longer exists.' : errorText(e);
      }
    };
    // Only ask again after the response. On a slow cluster the requests would overtake each other otherwise.
    const poll = async () => {
      await load();
      if (current) timer = setTimeout(poll, REFRESH_MS);
    };
    void poll();
    return () => {
      current = false;
      clearTimeout(timer);
    };
  });

  function open(view: 'files' | 'shell') {
    if (!detail) return;
    const containers = detail.containers.filter((c) => !c.init).map((c) => c.name);
    ui.dialog = { kind: view, session: { context, namespace, pod: name, containers } };
  }

  async function remove() {
    if (await attempt(() => api.deletePod(context, namespace, name))) {
      notify('Deleting pod');
      ui.pod = null;
      reload();
    }
  }
</script>

<aside class="panel" aria-label="Pod details">
  <header class="row">
    <code class="grow wrap">{name}</code>
    <button class="icon" aria-label="Close details" onclick={() => (ui.pod = null)}><Icon name="x" /></button>
  </header>

  {#if problem}<div class="banner err">{problem}</div>{/if}

  {#if detail}
    <div class="sub">
      <span class={tone}>{detail.status}</span> · {detail.ready} ready · {age(detail.created, now)} old
    </div>
    {#if diagnosis}
      <div class="why {tone}" data-why>
        <div class="cause">{diagnosis.cause}</div>
        {#if diagnosis.hint}<div class="mut">{diagnosis.hint}</div>{/if}
        {#if diagnosis.detail}<pre class="code">{diagnosis.detail}</pre>{/if}
        {#if tail.length > 0}
          <div class="faint">Last log lines</div>
          <pre class="code">{tail.join('\n')}</pre>
        {/if}
      </div>
    {/if}
    <div class="row actions">
      <button class="btn sm" onclick={() => showLogs(name)}>Logs</button>
      {#if detail.restarts > 0}
        <button class="btn sm" onclick={() => showLogs(name, name)}>Previous run</button>
      {/if}
      <button class="btn sm" onclick={() => open('files')}>Files</button>
      {#if !locked}
        <button class="btn sm" onclick={() => open('shell')}>Shell</button>
        <span class="sp"></span>
        <ConfirmButton icon="trash" label="Delete pod" confirm="Confirm delete" danger onconfirm={remove} />
      {/if}
    </div>

    {#each detail.containers as c (c.name)}
      <div class="cont" data-container={c.name}>
        <div class="row">
          <b>{c.name}</b>
          {#if c.init}<span class="faint">init</span>{/if}
          <span class="faint ell" title={c.image}>{imageTag(c.image)}</span>
          <span class="sp"></span>
          <span class={statusClass(c.severity)}>{c.state}</span>
        </div>
        {#if c.last}
          <div class="last">
            <span class="err">
              Last: {c.last.reason}{c.last.exit_code !== null ? `, exit code ${c.last.exit_code}` : ''}
            </span>
            <span class="faint">{age(c.last.finished, now)} ago</span>
          </div>
          {#if c.last.message}<pre class="code">{c.last.message}</pre>{/if}
        {/if}
      </div>
    {/each}

    {#if events.length > 0}
      <div class="label">Events</div>
      {#each events as e, i (i)}
        <div class="ev">
          <span class={e.warning ? 'warn' : 'mut'}>{e.reason}</span>
          <span class="faint">{e.count > 1 ? `${e.count}× · ` : ''}{age(e.time, now)}</span>
          <div class="evmsg">{e.message}</div>
        </div>
      {/each}
    {/if}
  {/if}
</aside>

<style>
  .panel {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    z-index: 10;
    display: flex;
    flex-direction: column;
    gap: 12px;
    width: min(440px, 100%);
    padding: 22px 22px 28px;
    border-left: 1px solid var(--line);
    background: var(--bg);
    box-shadow: -14px 0 34px rgba(0, 0, 0, 0.1);
    overflow: auto;
  }
  .wrap {
    font-size: var(--fs-base);
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .actions {
    flex-wrap: wrap;
  }
  .cont {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
  .last {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 8px;
  }
  .panel .code {
    max-height: 170px;
    font-size: var(--fs-xs);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .panel > .label {
    padding-top: 8px;
  }
  .why {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 10px 12px;
    border-left: 3px solid currentColor;
    border-radius: 0 var(--r-lg) var(--r-lg) 0;
    background: color-mix(in srgb, currentColor 8%, transparent);
  }
  .why > * {
    color: var(--fg);
  }
  .why > .mut {
    color: var(--fg2);
  }
  .why > .faint {
    margin-top: 4px;
    color: var(--fg3);
    font-size: var(--fs-sm);
  }
  .why .code {
    background: var(--bg);
  }
  .ev {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 2px 8px;
  }
  .evmsg {
    flex-basis: 100%;
    color: var(--fg2);
    overflow-wrap: anywhere;
  }
</style>
