/**
 * Holt etwas, wovon nur die neueste Antwort zählt. Die Rückgabe sagt den Abruf ab: Eine Antwort, die
 * danach noch kommt, fällt weg, und ein verzögerter Abruf (`delay`, etwa gegen eine Abfrage je
 * Tastendruck) beginnt gar nicht erst. Aus einem `$effect` zurückgegeben, geschieht das, sobald sich
 * etwas ändert, das der Effekt liest. Ohne `fail` darf `fetch` nicht scheitern.
 */
export function latest<T>(fetch: () => Promise<T>, apply: (value: T) => void, fail?: (e: unknown) => void, delay = 0): () => void {
  let current = true;
  const start = () => {
    void fetch().then(
      (value) => current && apply(value),
      fail && ((e: unknown) => current && fail(e)),
    );
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  if (delay > 0) timer = setTimeout(start, delay);
  else start();
  return () => {
    current = false;
    clearTimeout(timer);
  };
}
