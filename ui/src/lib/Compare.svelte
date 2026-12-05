<script lang="ts">
  // Vergleich zweier Namespaces: welche Version läuft wo, und worin unterscheiden sich die ConfigMaps.
  import { untrack } from 'svelte';
  import { api } from './api';
  import Icon from './Icon.svelte';
  import { describe, imageTag, ui } from './state.svelte';
  import type { ConfigMapInfo, WorkloadInfo } from './types';

  let { context, namespace }: { context: string; namespace: string } = $props();

  type Side = { workloads: WorkloadInfo[]; configmaps: ConfigMapInfo[] };

  let otherContext = $state(untrack(() => context));
  let otherNamespace = $state('');
  let choices = $state<string[]>([]);
  let left = $state<Side | null>(null);
  let right = $state<Side | null>(null);
  let problem = $state<string | null>(null);
  let open = $state<Record<string, boolean>>({});

  // Naheliegendes Gegenstück: derselbe Name mit anderer Stufe.
  function sibling(name: string, all: string[]): string {
    const stages = ['dev', 'test', 'int', 'stage', 'staging', 'uat', 'prod'];
    for (const from of stages) {
      if (!name.endsWith(`-${from}`)) continue;
      for (const to of stages) {
        const candidate = name.slice(0, -from.length) + to;
        if (to !== from && all.includes(candidate)) return candidate;
      }
    }
    return all.find((n) => n !== name) ?? '';
  }

  $effect(() => {
    const [c, base] = [otherContext, namespace];
    let current = true;
    api.namespaces(c).then(
      (r) => {
        if (!current) return;
        choices = r.namespaces.map((n) => n.name).filter((n) => c !== context || n !== base);
        if (!choices.includes(untrack(() => otherNamespace))) otherNamespace = sibling(base, choices);
      },
      (e) => current && ((choices = []), (problem = describe(e).title)),
    );
    return () => (current = false);
  });

  const load = async (c: string, n: string): Promise<Side> => {
    const [w, cm] = await Promise.all([api.workloads(c, n), api.configmaps(c, n)]);
    return { workloads: w.workloads, configmaps: cm.configmaps };
  };

  $effect(() => {
    const [c, n, oc, on] = [context, namespace, otherContext, otherNamespace];
    untrack(() => {
      left = right = null;
      problem = null;
    });
    if (!on) return;
    let current = true;
    Promise.all([load(c, n), load(oc, on)]).then(
      ([a, b]) => current && ((left = a), (right = b)),
      (e) => current && (problem = describe(e).title),
    );
    return () => (current = false);
  });

  const version = (side: Side, name: string) => {
    const w = side.workloads.find((x) => x.name === name);
    return w ? w.images.map(imageTag).join(', ') : null;
  };

  const versions = $derived.by(() => {
    const [l, r] = [left, right];
    if (!l || !r) return [];
    const names = [...new Set([...l.workloads, ...r.workloads].map((w) => w.name))].sort();
    return names.map((name) => {
      const [a, b] = [version(l, name), version(r, name)];
      return { name, a, b, same: a === b };
    });
  });

  const configs = $derived.by(() => {
    const [l, r] = [left, right];
    if (!l || !r) return [];
    const names = [...new Set([...l.configmaps, ...r.configmaps].map((c) => c.name))].sort();
    return names.map((name) => {
      const a = l.configmaps.find((c) => c.name === name)?.data;
      const b = r.configmaps.find((c) => c.name === name)?.data;
      const keys = [...new Set([...Object.keys(a ?? {}), ...Object.keys(b ?? {})])].sort();
      const diffs = keys.filter((k) => a?.[k] !== b?.[k]).map((key) => ({ key, a: a?.[key] ?? null, b: b?.[key] ?? null }));
      const summary = !a ? `fehlt in ${namespace}` : !b ? `fehlt in ${otherNamespace}` : diffs.length === 0 ? 'gleich' : `${diffs.length} anders`;
      return { name, diffs, summary, same: !!a && !!b && diffs.length === 0 };
    });
  });
</script>

<div class="row pick">
  <span class="mut">Vergleichen mit</span>
  {#if ui.contexts.length > 1}
    <select class="in" aria-label="Cluster zum Vergleich" bind:value={otherContext}>
      {#each ui.contexts as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
    </select>
  {/if}
  <select class="in" aria-label="Namespace zum Vergleich" bind:value={otherNamespace}>
    {#each choices as n (n)}<option value={n}>{n}</option>{/each}
  </select>
</div>

{#if problem}<div class="banner err">{problem}</div>{/if}

{#if left && right}
  <table class="cmp">
    <thead>
      <tr><th>Dienst</th><th>{namespace}</th><th>{otherNamespace}</th></tr>
    </thead>
    <tbody>
      {#each versions as v (v.name)}
        <tr data-compare={v.name} class:diff={!v.same}>
          <td><span class="name"><span class="dot {v.same ? 'off' : 'warn still'}"></span><code>{v.name}</code></span></td>
          <td class:faint={v.a === null}>{v.a ?? 'fehlt'}</td>
          <td class:faint={v.b === null}>{v.b ?? 'fehlt'}</td>
        </tr>
      {:else}
        <tr><td colspan="3" class="faint">Keine Dienste</td></tr>
      {/each}
    </tbody>
  </table>

  <div class="label">ConfigMaps</div>
  {#each configs as c (c.name)}
    <div class="cfg" data-compare-config={c.name}>
      <button class="chead" aria-expanded={!!open[c.name]} disabled={c.diffs.length === 0} onclick={() => (open[c.name] = !open[c.name])}>
        <span class="chev"><Icon name="chevron" size={14} /></span>
        <code class="grow ell">{c.name}</code>
        <span class={c.same ? 'faint' : 'warn'}>{c.summary}</span>
      </button>
      {#if open[c.name]}
        {#each c.diffs as d (d.key)}
          <div class="kv three">
            <code class="k">{d.key}</code>
            <span class="v" class:faint={d.a === null}>{d.a ?? 'fehlt'}</span>
            <span class="v" class:faint={d.b === null}>{d.b ?? 'fehlt'}</span>
          </div>
        {/each}
      {/if}
    </div>
  {:else}
    <p class="faint">Keine ConfigMaps</p>
  {/each}
{/if}
