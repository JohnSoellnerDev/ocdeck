<script lang="ts">
  // Terminal in einem Pod. Die Verbindung läuft über einen WebSocket zu `oc exec`.
  import { FitAddon } from '@xterm/addon-fit';
  import { Terminal } from '@xterm/xterm';
  import '@xterm/xterm/css/xterm.css';
  import { untrack } from 'svelte';
  import { shellUrl } from './api';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import type { PodSession } from './state.svelte';

  let { session, onclose }: { session: PodSession; onclose: () => void } = $props();
  let host = $state<HTMLElement>();
  // Der Pod bleibt, solange der Dialog offen ist; gewechselt wird nur der Container.
  let container = $state(untrack(() => session.containers[0] ?? ''));

  $effect(() => {
    const target = container;
    if (!host) return;
    const css = getComputedStyle(document.documentElement);
    const color = (name: string) => css.getPropertyValue(name).trim();
    const term = new Terminal({
      fontFamily: 'ui-monospace, "SF Mono", Menlo, Consolas, monospace',
      fontSize: 12.5,
      cursorBlink: true,
      theme: { background: color('--code'), foreground: color('--fg'), cursor: color('--fg'), selectionBackground: color('--fg3') },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    fit.fit();
    term.focus();

    const socket = new WebSocket(shellUrl(session.context, session.namespace, session.pod, target));
    socket.binaryType = 'arraybuffer';
    const send = (message: object) => socket.readyState === WebSocket.OPEN && socket.send(JSON.stringify(message));
    socket.onopen = () => send({ t: 'r', c: term.cols, r: term.rows });
    socket.onmessage = (e) => term.write(typeof e.data === 'string' ? e.data : new Uint8Array(e.data));
    socket.onclose = () => term.write('\r\n\x1b[2mSitzung beendet\x1b[0m\r\n');
    const typed = term.onData((d) => send({ t: 'i', d }));
    const resized = term.onResize(({ cols, rows }) => send({ t: 'r', c: cols, r: rows }));
    const observer = new ResizeObserver(() => fit.fit());
    observer.observe(host);
    return () => {
      observer.disconnect();
      typed.dispose();
      resized.dispose();
      socket.onclose = null;
      socket.close();
      term.dispose();
    };
  });
</script>

<!-- Schließt nur über den Knopf: Escape braucht das Terminal selbst (etwa für vi), und ein Klick daneben soll keine Sitzung beenden. -->
<Modal>
  <div class="termwin" role="dialog" aria-label="Terminal" tabindex="-1">
    <header class="row">
      <Icon name="terminal" />
      <code class="grow ell">{session.pod}</code>
      {#if session.containers.length > 1}
        <select class="in" aria-label="Container" bind:value={container}>
          {#each session.containers as c (c)}<option value={c}>{c}</option>{/each}
        </select>
      {/if}
      <button class="icon" aria-label="Terminal schließen" onclick={onclose}><Icon name="x" /></button>
    </header>
    <div class="term" bind:this={host}></div>
  </div>
</Modal>

<style>
  .termwin {
    display: flex;
    flex-direction: column;
    width: min(1040px, calc(100vw - 48px));
    height: min(660px, calc(100vh - 12vh));
    border-radius: 12px;
    background: var(--code);
    box-shadow: var(--shadow);
    overflow: hidden;
  }
  .termwin header {
    padding: 8px 10px 8px 14px;
    border-bottom: 1px solid var(--line);
    background: var(--bg);
  }
  .termwin header .in {
    width: auto;
  }
  .term {
    flex: 1;
    min-height: 0;
    padding: 8px 4px 8px 12px;
  }
  :global(.backdrop):has(.termwin) {
    padding-top: 6vh;
  }
</style>
