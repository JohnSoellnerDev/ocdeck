type Options = {
  /** Without `fail` the request must not fail. */
  fail?: (e: unknown) => void;
  /** How long to wait before asking, for example so that not every keystroke becomes a request. */
  delay?: number;
};

/**
 * Fetches something where only the newest response counts. The returned function cancels the fetch.
 * A response that still arrives after that is dropped, and a delayed fetch never starts. Returned from
 * an `$effect`, this happens as soon as something the effect reads changes.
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

/** Like `latest`, for fetches outside an effect. Each new one cancels the previous one. */
export class Newest {
  #cancel = () => {};

  /**
   * Resolves as soon as the response is applied, the error is reported or the fetch is cancelled. That
   * is why `fail` is required here. An error with no one to receive it would leave the promise open.
   */
  run<T>(request: () => Promise<T>, apply: (value: T) => void, { fail, delay }: Options & { fail: (e: unknown) => void }): Promise<void> {
    this.#cancel();
    return new Promise((settled) => {
      const after = (f: () => void) => {
        try {
          f();
        } finally {
          settled();
        }
      };
      const cancel = latest(request, (value) => after(() => apply(value)), { fail: (e) => after(() => fail(e)), delay });
      this.#cancel = () => after(cancel);
    });
  }

  cancel() {
    this.#cancel();
  }
}
