type Options = {
  /** Ohne `fail` darf die Anfrage nicht scheitern. */
  fail?: (e: unknown) => void;
  /** So lange warten, bevor gefragt wird, etwa damit nicht jeder Tastendruck eine Anfrage wird. */
  delay?: number;
};

/**
 * Holt etwas, wovon nur die neueste Antwort zählt. Die Rückgabe sagt den Abruf ab: Eine Antwort, die
 * danach noch kommt, fällt weg, und ein verzögerter Abruf beginnt gar nicht erst. Aus einem `$effect`
 * zurückgegeben, geschieht das, sobald sich etwas ändert, das der Effekt liest.
 */
export function latest<T>(request: () => Promise<T>, apply: (value: T) => void, { fail, delay = 0 }: Options = {}): () => void {
  let current = true;
  const start = () => {
    void request().then(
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

/** Wie `latest`, für Abrufe außerhalb eines Effekts: Jeder neue sagt den vorigen ab. */
export class Newest {
  #cancel = () => {};

  /**
   * Erfüllt sich, sobald die Antwort angewandt ist, der Fehler gemeldet oder der Abruf abgesagt. Darum
   * ist `fail` hier Pflicht: Ein Fehler ohne Empfänger ließe das Versprechen offen.
   */
  run<T>(request: () => Promise<T>, apply: (value: T) => void, { fail, delay }: { fail: (e: unknown) => void; delay?: number }): Promise<void> {
    this.#cancel();
    return new Promise((settled) => {
      const settling =
        <A extends unknown[]>(f: (...args: A) => void) =>
        (...args: A) => {
          try {
            f(...args);
          } finally {
            settled();
          }
        };
      const cancel = latest(request, settling(apply), { fail: settling(fail), delay });
      this.#cancel = settling(cancel);
    });
  }

  cancel() {
    this.#cancel();
  }
}
