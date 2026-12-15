import type { Attachment } from 'svelte/attachments';

/**
 * For something open on an element, like a menu, a confirmation or an explanation. A click or focus
 * outside closes it, and so does Escape. Attach it only while something is open:
 * `{@attach open && dismiss(close)}`. `also` names more elements that count as inside.
 *
 * Focus alone can't be relied on. Safari gives buttons no focus on click, so no `blur` comes either.
 */
export function dismiss(close: () => void, also: () => (Element | undefined)[] = () => []): Attachment<HTMLElement> {
  return (node) => {
    const outside = (e: Event) => {
      const inside = [node, ...also()].some((el) => el?.contains(e.target as Node));
      if (!inside) close();
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      // Escape closes the open thing first, not the dialog behind it right away.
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
