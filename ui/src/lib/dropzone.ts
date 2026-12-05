import type { Attachment } from 'svelte/attachments';

/**
 * Macht ein Element zur Ablage für Dateien: `{@attach dropzone({ … })}`. `over` meldet, ob gerade etwas
 * darüber gezogen wird. Ohne `enabled` nimmt das Element nichts an.
 */
export function dropzone(opts: { enabled?: boolean; over: (on: boolean) => void; drop: (data: DataTransfer) => void }): Attachment<HTMLElement> {
  const enabled = opts.enabled ?? true;
  return (node) => {
    const dragover = (e: DragEvent) => {
      if (!enabled) return;
      e.preventDefault();
      opts.over(true);
    };
    const dragleave = (e: DragEvent) => {
      // Auch der Wechsel auf ein inneres Element meldet sich hier; weg ist die Datei erst außerhalb.
      // Gemessen an der Position, denn wohin es geht, nennt nicht jeder Browser.
      const box = node.getBoundingClientRect();
      const inside = e.clientX > box.left && e.clientX < box.right && e.clientY > box.top && e.clientY < box.bottom;
      if (!inside) opts.over(false);
    };
    const drop = (e: DragEvent) => {
      e.preventDefault();
      opts.over(false);
      if (enabled && e.dataTransfer) opts.drop(e.dataTransfer);
    };
    node.addEventListener('dragover', dragover);
    node.addEventListener('dragleave', dragleave);
    node.addEventListener('drop', drop);
    return () => {
      node.removeEventListener('dragover', dragover);
      node.removeEventListener('dragleave', dragleave);
      node.removeEventListener('drop', drop);
    };
  };
}
