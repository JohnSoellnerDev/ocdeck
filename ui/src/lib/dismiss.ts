import type { Attachment } from 'svelte/attachments';

/**
 * Für etwas Offenes an einem Element, etwa ein Menü, eine Rückfrage oder eine Erklärung: Ein Klick
 * oder der Fokus außerhalb schließt es, ebenso Escape. Angehängt wird es nur, solange etwas offen
 * ist: `{@attach open && dismiss(close)}`. `also` nennt weitere Elemente, die als innen zählen.
 *
 * Auf den Fokus allein ist kein Verlass: Safari gibt Knöpfen beim Klick keinen, dann kommt auch kein `blur`.
 */
export function dismiss(close: () => void, also: () => (Element | undefined)[] = () => []): Attachment<HTMLElement> {
  return (node) => {
    const outside = (e: Event) => {
      const inside = [node, ...also()].some((el) => el?.contains(e.target as Node));
      if (!inside) close();
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      // Escape schließt erst das Offene, nicht gleich den Dialog dahinter.
      e.stopPropagation();
      close();
    };
    window.addEventListener('pointerdown', outside, true);
    window.addEventListener('focusin', outside, true);
    window.addEventListener('keydown', escape, true);
    return () => {
      window.removeEventListener('pointerdown', outside, true);
      window.removeEventListener('focusin', outside, true);
      window.removeEventListener('keydown', escape, true);
    };
  };
}
