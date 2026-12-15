<script lang="ts">
  // What is left to do after setting up a local run. With IntelliJ, start the run configuration.
  // Without IntelliJ, start the app with the values from the env file.
  import { copyText } from './feedback.svelte';
  import Icon from './Icon.svelte';
  import Info from './Info.svelte';
  import type { LocalSetupResult } from './types';

  /** `ide` means set up for IntelliJ. Otherwise the forwards are already open. */
  let { result, ide, onclose }: { result: LocalSetupResult; ide: boolean; onclose: () => void } = $props();
</script>

<div class="done" data-local-done>
  <div class="donehead">
    <span class="tick"><Icon name="check" size={17} /></span>
    <b>{ide ? 'Set up' : 'Started'}</b>
    <Info label="What ocdeck set up">
      {#if ide}
        <p>The project now contains:</p>
        <ul class="written">
          {#each result.written as file (file)}<li><code>{file}</code></li>{/each}
        </ul>
        <p>Git ignores them (through <code>.git/info/exclude</code>). Needs IntelliJ 2023.3 or newer. If the configuration doesn't show up, use File › Reload All from Disk.</p>
      {:else}
        <p>The env file holds all variables for your app. Only you can read it. Values from Secrets are in it as plain text.</p>
      {/if}
    </Info>
  </div>
  <ol class="steps">
    {#if ide}
      <li><span>1</span>Pick <code>{result.run_config}</code> in IntelliJ</li>
      <li>
        <span>2</span>Press Run or Debug. ocdeck first fetches the values and opens the forwards{result.setup.intercept
          ? ', then requests from the cluster go to your app'
          : ''}.
      </li>
    {:else}
      <li><span>1</span>The forwards are open{result.setup.intercept ? ', the redirect is starting' : ''}.</li>
      <li><span>2</span>Start your app with the values from the env file.</li>
    {/if}
  </ol>
  <div class="env">
    <span class="faint">Env file</span>
    <code class="grow ell" title={result.env_file}>{result.env_file}</code>
    <button class="icon" aria-label="Copy path of the env file" onclick={() => copyText(result.env_file, 'Path copied')}><Icon name="copy" size={14} /></button>
  </div>
</div>
<footer class="row">
  <span class="sp"></span>
  <button class="btn sm pri" onclick={onclose}>Done</button>
</footer>

<style>
  .done {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .donehead {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: var(--fs-lg);
  }
  .tick {
    display: inline-flex;
    color: var(--ok);
  }
  .written {
    margin: 0;
    padding-left: 18px;
  }
  .steps {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .steps li {
    display: flex;
    align-items: baseline;
    gap: 10px;
  }
  .steps li > span {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    flex: none;
    border-radius: 50%;
    background: var(--active);
    font-size: var(--fs-2xs);
    font-weight: 700;
    transform: translateY(-1px);
  }
  .env {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 6px 5px 10px;
    border-radius: var(--r-md);
    background: var(--code);
  }
  .env .faint {
    font-size: var(--fs-sm);
    white-space: nowrap;
  }
</style>
