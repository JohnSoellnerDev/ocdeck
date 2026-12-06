import { afterEach, describe, expect, it, vi } from 'vitest';
import { latest, Newest } from './latest';

/** Ein Versprechen, das der Test von außen erfüllt oder scheitern lässt. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Lässt alle anstehenden Mikroaufgaben laufen. */
const settle = () => new Promise<void>((r) => setTimeout(r, 0));

describe('latest', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('wendet die Antwort an', async () => {
    const apply = vi.fn();
    latest(() => Promise.resolve(42), apply);
    await settle();
    expect(apply).toHaveBeenCalledWith(42);
  });

  it('verwirft eine Antwort, die nach der Absage kommt', async () => {
    const d = deferred<number>();
    const apply = vi.fn();
    const cancel = latest(() => d.promise, apply);
    cancel();
    d.resolve(1);
    await settle();
    expect(apply).not.toHaveBeenCalled();
  });

  it('meldet einen Fehler an `fail`, aber nicht mehr nach der Absage', async () => {
    const fail = vi.fn();
    latest(() => Promise.reject(new Error('kaputt')), vi.fn(), { fail });
    await settle();
    expect(fail).toHaveBeenCalledWith(new Error('kaputt'));

    const d = deferred<number>();
    const lateFail = vi.fn();
    const cancel = latest(() => d.promise, vi.fn(), { fail: lateFail });
    cancel();
    d.reject(new Error('zu spät'));
    await settle();
    expect(lateFail).not.toHaveBeenCalled();
  });

  it('fragt mit `delay` erst nach der Wartezeit, und nach einer Absage gar nicht', async () => {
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
  it('erfüllt sich, sobald die Antwort angewandt ist', async () => {
    const newest = new Newest();
    const seen: number[] = [];
    await newest.run(
      () => Promise.resolve(7),
      (v) => seen.push(v),
      { fail: vi.fn() },
    );
    expect(seen).toEqual([7]);
  });

  it('erfüllt sich auch, wenn der Abruf scheitert', async () => {
    const newest = new Newest();
    const fail = vi.fn();
    await newest.run(() => Promise.reject(new Error('kaputt')), vi.fn(), { fail });
    expect(fail).toHaveBeenCalledWith(new Error('kaputt'));
  });

  it('lässt nur den neuesten Abruf gelten, auch wenn der ältere später antwortet', async () => {
    const newest = new Newest();
    const first = deferred<string>();
    const second = deferred<string>();
    const seen: string[] = [];
    const fail = vi.fn();
    const a = newest.run(() => first.promise, (v) => seen.push(v), { fail });
    const b = newest.run(() => second.promise, (v) => seen.push(v), { fail });
    // Der abgesagte Abruf ist erledigt, ohne dass etwas angewandt wurde.
    await a;
    expect(seen).toEqual([]);
    second.resolve('neu');
    await b;
    first.resolve('alt');
    await settle();
    expect(seen).toEqual(['neu']);
    expect(fail).not.toHaveBeenCalled();
  });

  it('meldet den Fehler eines abgesagten Abrufs nicht', async () => {
    const newest = new Newest();
    const first = deferred<string>();
    const fail = vi.fn();
    const a = newest.run(() => first.promise, vi.fn(), { fail });
    const b = newest.run(() => Promise.resolve('neu'), vi.fn(), { fail });
    await Promise.all([a, b]);
    first.reject(new Error('zu spät'));
    await settle();
    expect(fail).not.toHaveBeenCalled();
  });

  it('`cancel` erledigt den laufenden Abruf, ohne etwas anzuwenden', async () => {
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
