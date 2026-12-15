import { afterEach, describe, expect, it, vi } from 'vitest';
import { latest, Newest } from './latest';

/** A promise that the test resolves or rejects from outside. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Runs all pending microtasks. */
const settle = () => new Promise<void>((r) => setTimeout(r, 0));

describe('latest', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('applies the response', async () => {
    const apply = vi.fn();
    latest(() => Promise.resolve(42), apply);
    await settle();
    expect(apply).toHaveBeenCalledWith(42);
  });

  it('drops a response that arrives after cancelling', async () => {
    const d = deferred<number>();
    const apply = vi.fn();
    const cancel = latest(() => d.promise, apply);
    cancel();
    d.resolve(1);
    await settle();
    expect(apply).not.toHaveBeenCalled();
  });

  it('reports an error to `fail`, but not after cancelling', async () => {
    const fail = vi.fn();
    latest(() => Promise.reject(new Error('broken')), vi.fn(), { fail });
    await settle();
    expect(fail).toHaveBeenCalledWith(new Error('broken'));

    const d = deferred<number>();
    const lateFail = vi.fn();
    const cancel = latest(() => d.promise, vi.fn(), { fail: lateFail });
    cancel();
    d.reject(new Error('too late'));
    await settle();
    expect(lateFail).not.toHaveBeenCalled();
  });

  it('with `delay`, asks only after the wait, and not at all after cancelling', async () => {
    vi.useFakeTimers();
    const request = vi.fn(() => Promise.resolve('x'));
    const apply = vi.fn();
    latest(request, apply, { delay: 200 });
    vi.advanceTimersByTime(199);
    expect(request).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(request).toHaveBeenCalledTimes(1);
    await vi.runAllTimersAsync();
    expect(apply).toHaveBeenCalledWith('x');

    const never = vi.fn(() => Promise.resolve('y'));
    const cancel = latest(never, vi.fn(), { delay: 200 });
    vi.advanceTimersByTime(100);
    cancel();
    vi.advanceTimersByTime(500);
    expect(never).not.toHaveBeenCalled();
  });
});

describe('Newest', () => {
  it('resolves as soon as the response is applied', async () => {
    const newest = new Newest();
    const seen: number[] = [];
    await newest.run(
      () => Promise.resolve(7),
      (v) => seen.push(v),
      { fail: vi.fn() },
    );
    expect(seen).toEqual([7]);
  });

  it('also resolves when the fetch fails', async () => {
    const newest = new Newest();
    const fail = vi.fn();
    await newest.run(() => Promise.reject(new Error('broken')), vi.fn(), { fail });
    expect(fail).toHaveBeenCalledWith(new Error('broken'));
  });

  it('only lets the newest fetch count, even if the older one answers later', async () => {
    const newest = new Newest();
    const first = deferred<string>();
    const second = deferred<string>();
    const seen: string[] = [];
    const fail = vi.fn();
    const a = newest.run(() => first.promise, (v) => seen.push(v), { fail });
    const b = newest.run(() => second.promise, (v) => seen.push(v), { fail });
    // The cancelled fetch is settled without anything being applied.
    await a;
    expect(seen).toEqual([]);
    second.resolve('new');
    await b;
    first.resolve('old');
    await settle();
    expect(seen).toEqual(['new']);
    expect(fail).not.toHaveBeenCalled();
  });

  it('does not report the error of a cancelled fetch', async () => {
    const newest = new Newest();
    const first = deferred<string>();
    const fail = vi.fn();
    const a = newest.run(() => first.promise, vi.fn(), { fail });
    const b = newest.run(() => Promise.resolve('new'), vi.fn(), { fail });
    await Promise.all([a, b]);
    first.reject(new Error('too late'));
    await settle();
    expect(fail).not.toHaveBeenCalled();
  });

  it('`cancel` settles the running fetch without applying anything', async () => {
    const newest = new Newest();
    const d = deferred<number>();
    const apply = vi.fn();
    const fail = vi.fn();
    const run = newest.run(() => d.promise, apply, { fail });
    newest.cancel();
    await run;
    d.resolve(1);
    await settle();
    expect(apply).not.toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
  });
});
