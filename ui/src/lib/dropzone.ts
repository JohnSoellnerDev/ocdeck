import type { Attachment } from 'svelte/attachments';

/**
 * Turns an element into a drop target for files, used as `{@attach dropzone({ … })}`. `over` reports whether
 * something is being dragged over it right now.
 */
export function dropzone(opts: { over: (on: boolean) => void; drop: (data: DataTransfer) => void }): Attachment<HTMLElement> {
  return (node) => {
    const dragover = (e: DragEvent) => {
      e.preventDefault();
      opts.over(true);
    };
    const dragleave = (e: DragEvent) => {
      // Moving onto an inner element also fires here. The file has only left once it is outside.
      // Measured by position, because not every browser says where it is going.
      const box = node.getBoundingClientRect();
      const inside = e.clientX > box.left && e.clientX < box.right && e.clientY > box.top && e.clientY < box.bottom;
      if (!inside) opts.over(false);
    };
    const drop = (e: DragEvent) => {
      e.preventDefault();
      opts.over(false);
      if (e.dataTransfer) opts.drop(e.dataTransfer);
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
