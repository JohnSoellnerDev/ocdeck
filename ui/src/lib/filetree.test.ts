import { describe, expect, it, vi } from 'vitest';
import type { FileTarget } from './api';
import { FileTree } from './filetree.svelte';
import type { FileEntry, FileKind, Listing } from './types';

/** A fetch that the test answers from outside, in any order. */
type Call = {
  target: FileTarget;
  paths: string[];
  answer: (...listings: Listing[]) => void;
  fail: (e: unknown) => void;
};

function setup() {
  const calls: Call[] = [];
  const errors: string[] = [];
  let container = 'app';
  const tree = new FileTree({
    target: () => ({ context: 'ctx', namespace: 'ns', name: 'pod', container }),
    list: (target, paths) =>
      new Promise((resolve, reject) => {
        calls.push({ target, paths, answer: (...listings) => resolve({ listings }), fail: reject });
      }),
    onError: (message) => errors.push(message),
  });
  return {
    tree,
    calls,
    errors,
    switchTo: (c: string) => {
      container = c;
    },
  };
}

/** Runs all pending microtasks. */
const settle = () => new Promise<void>((r) => setTimeout(r, 0));

const entry = (name: string, kind: FileKind = 'dir'): FileEntry => ({
  name,
  kind,
  link: false,
  size: null,
  modified: null,
  mode: null,
  user: null,
  group: null,
});

const listing = (path: string, entries: FileEntry[] = [], error: string | null = null): Listing => ({
  path,
  entries,
  error,
  truncated: false,
});

const names = (l: Listing | undefined) => l?.entries.map((e) => e.name);

/** Starts in the working directory `/srv`, which is right below the root. */
async function started() {
  const s = setup();
  const begun = s.tree.begin();
  s.calls[0].answer(listing('/srv', [entry('app.conf', 'file'), entry('sub')]), listing('/', [entry('srv'), entry('etc')]));
  await begun;
  s.calls.length = 0;
  return s;
}

describe('begin', () => {
  it('reads the working directory, the root and the path between them, and expands it', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    expect(tree.starting).toBe(true);
    expect(calls[0].paths).toEqual(['.', '/']);
    calls[0].answer(listing('/app/data'), listing('/', [entry('app')]));
    await settle();
    expect(calls[1].paths).toEqual(['/app']);
    expect(calls[1].target.container).toBe('app');
    calls[1].answer(listing('/app', [entry('data')]));
    await begun;

    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/app', '/app/data']);
    expect(tree.open).toEqual({ '/': true, '/app': true, '/app/data': true });
    expect(tree.selection).toEqual({ path: '/app/data', dir: true });
    expect(tree.starting).toBe(false);
    expect(tree.problem).toBeNull();
    expect(errors).toEqual([]);
  });

  it('does not ask for the path when the working directory is right below the root', async () => {
    const { tree, calls } = await started();
    expect(calls).toEqual([]);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });

  it('starts anyway when the path to it fails, and reports that', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    calls[0].answer(listing('/app/data'), listing('/', [entry('app')]));
    await settle();
    calls[1].fail(new Error('No permission for /app'));
    await begun;

    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/app/data']);
    expect(tree.selection).toEqual({ path: '/app/data', dir: true });
    expect(tree.starting).toBe(false);
    expect(tree.problem).toBeNull();
    expect(errors).toEqual(['No permission for /app']);
  });

  it('shows a problem when the working directory and root already fail', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    calls[0].fail(new Error('Container is not running'));
    await begun;

    expect(tree.problem).toBe('Container is not running');
    expect(tree.starting).toBe(false);
    expect(tree.dirs).toEqual({});
    expect(errors).toEqual([]);
  });

  it('starts over from scratch and forgets the old tree', async () => {
    const { tree, calls } = await started();
    tree.openDir('/etc');
    const again = tree.begin();
    expect(tree.dirs).toEqual({});
    expect(tree.open).toEqual({});
    expect(tree.loading).toEqual({});
    expect(tree.selection).toEqual({ path: '/', dir: true });
    expect(tree.starting).toBe(true);
    calls[1].answer(listing('/srv'), listing('/'));
    await again;
    expect(tree.starting).toBe(false);
  });
});

describe('switching containers while the first one is still loading', () => {
  it('a late response of the first container changes nothing any more', async () => {
    const { tree, calls, errors, switchTo } = setup();
    const first = tree.begin();
    switchTo('side');
    const second = tree.begin();
    expect(calls[1].target.container).toBe('side');
    // The first one is cancelled and so settled.
    await first;

    // The first one answers before the second is done. Its fetch keeps running, but nothing is applied.
    calls[0].answer(listing('/app/data'), listing('/', [entry('app')]));
    await settle();
    expect(calls[2].paths).toEqual(['/app']);
    expect(calls[2].target.container).toBe('app');
    calls[2].answer(listing('/app'));
    await settle();
    expect(tree.dirs).toEqual({});
    expect(tree.starting).toBe(true);

    calls[1].answer(listing('/srv'), listing('/', [entry('srv')]));
    await second;
    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/srv']);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
    expect(errors).toEqual([]);
  });

  it('a response of the first after the second has finished changes nothing any more', async () => {
    const { tree, calls, errors, switchTo } = setup();
    void tree.begin();
    switchTo('side');
    const second = tree.begin();
    calls[1].answer(listing('/srv'), listing('/', [entry('srv')]));
    await second;

    calls[0].answer(listing('/app/data'), listing('/', [entry('app')]));
    await settle();
    calls[2].answer(listing('/app'));
    await settle();
    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/srv']);
    expect(names(tree.dirs['/'])).toEqual(['srv']);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
    expect(errors).toEqual([]);
  });

  it('a late error of the first shows no problem and reports nothing', async () => {
    const { tree, calls, errors, switchTo } = setup();
    void tree.begin();
    switchTo('side');
    const second = tree.begin();
    calls[1].answer(listing('/srv'), listing('/'));
    await second;

    calls[0].fail(new Error('Container is not running'));
    await settle();
    expect(tree.problem).toBeNull();
    expect(tree.starting).toBe(false);
    expect(errors).toEqual([]);
  });

  it('a later error on the path of the first reports nothing', async () => {
    const { tree, calls, errors, switchTo } = setup();
    void tree.begin();
    calls[0].answer(listing('/app/data'), listing('/'));
    await settle();
    switchTo('side');
    const second = tree.begin();
    calls[1].fail(new Error('No permission for /app'));
    calls[2].answer(listing('/srv'), listing('/'));
    await second;
    expect(errors).toEqual([]);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });
});

describe('reload', () => {
  it('a slower older response does not overwrite the newer one', async () => {
    const { tree, calls } = await started();
    const older = tree.reload(['/srv']);
    const newer = tree.reload(['/srv']);
    expect(calls).toHaveLength(2);

    calls[1].answer(listing('/srv', [entry('new', 'file')]));
    calls[0].answer(listing('/srv', [entry('old', 'file')]));
    expect(await newer).toBe(true);
    expect(await older).toBe(true);
    expect(names(tree.dirs['/srv'])).toEqual(['new']);
    expect(tree.loading['/srv']).toBeUndefined();
  });

  it('a late error of the overtaken request reports nothing and lets the newer one run', async () => {
    const { tree, calls, errors } = await started();
    const older = tree.reload(['/srv']);
    const newer = tree.reload(['/srv']);

    calls[0].fail(new Error('Timed out'));
    expect(await older).toBe(false);
    expect(errors).toEqual([]);
    expect(tree.loading['/srv']).toBeDefined();

    calls[1].answer(listing('/srv', [entry('new', 'file')]));
    expect(await newer).toBe(true);
    expect(names(tree.dirs['/srv'])).toEqual(['new']);
    expect(tree.loading['/srv']).toBeUndefined();
  });

  it('reports the error of the newest request', async () => {
    const { tree, calls, errors } = await started();
    const done = tree.reload(['/srv']);
    calls[0].fail(new Error('Timed out'));
    expect(await done).toBe(false);
    expect(errors).toEqual(['Timed out']);
    // The old listing stays.
    expect(names(tree.dirs['/srv'])).toEqual(['app.conf', 'sub']);
  });

  it('only takes the folders the request still counts for', async () => {
    const { tree, calls } = await started();
    void tree.reload(['/srv', '/etc']);
    void tree.reload(['/etc']);
    calls[1].answer(listing('/etc', [entry('new', 'file')]));
    calls[0].answer(listing('/srv', [entry('fresh', 'file')]), listing('/etc', [entry('old', 'file')]));
    await settle();
    expect(names(tree.dirs['/srv'])).toEqual(['fresh']);
    expect(names(tree.dirs['/etc'])).toEqual(['new']);
  });
});

describe('load', () => {
  it('does not ask again for a folder that is already being read', async () => {
    const { tree, calls } = await started();
    const a = tree.load(['/etc']);
    const b = tree.load(['/etc', '/srv/sub']);
    expect(calls.map((c) => c.paths)).toEqual([['/etc'], ['/srv/sub']]);
    calls[0].answer(listing('/etc'));
    calls[1].answer(listing('/srv/sub'));
    expect(await a).toBe(true);
    expect(await b).toBe(true);
    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/etc', '/srv', '/srv/sub']);
  });

  it('waits for the running fetch and says whether it failed', async () => {
    const { tree, calls, errors } = await started();
    const a = tree.load(['/etc']);
    const b = tree.load(['/etc']);
    expect(calls).toHaveLength(1);
    calls[0].fail(new Error('No permission'));
    expect(await a).toBe(false);
    expect(await b).toBe(false);
    expect(errors).toEqual(['No permission']);
  });

  it('`reload` asks again despite a running fetch', async () => {
    const { tree, calls } = await started();
    void tree.load(['/etc']);
    void tree.reload(['/etc']);
    expect(calls).toHaveLength(2);
  });

  it('asks only once for folders named twice', async () => {
    const { tree, calls } = await started();
    void tree.reload(['/etc', '/etc']);
    expect(calls[0].paths).toEqual(['/etc']);
  });

  it('after a fresh start, a late response changes nothing', async () => {
    const { tree, calls } = await started();
    const old = tree.load(['/etc']);
    void tree.begin();
    calls[0].answer(listing('/etc', [entry('old', 'file')]));
    await old;
    expect(tree.dirs['/etc']).toBeUndefined();
    expect(tree.loading).toEqual({});
  });

  it('after a fresh start, a late error reports nothing', async () => {
    const { tree, calls, errors } = await started();
    const old = tree.load(['/etc']);
    void tree.begin();
    calls[0].fail(new Error('Timed out'));
    expect(await old).toBe(false);
    expect(errors).toEqual([]);
  });
});

describe('resolve (“Go to”)', () => {
  it('requires a path that starts with “/”', async () => {
    const { tree, calls, errors } = await started();
    expect(await tree.resolve('etc/hosts')).toBeNull();
    expect(errors).toEqual(['Enter a path that starts with “/”']);
    expect(calls).toEqual([]);
  });

  it('takes “/” and “/” with spaces to the root without asking', async () => {
    const { tree, calls } = await started();
    expect(await tree.resolve('/')).toEqual({ kind: 'root' });
    expect(await tree.resolve('  /  ')).toEqual({ kind: 'root' });
    expect(calls).toEqual([]);
  });

  it('finds an entry in the freshly read folder above, without trailing slashes', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve(' /srv/sub// ');
    expect(calls[0].paths).toEqual(['/srv']);
    calls[0].answer(listing('/srv', [entry('sub')]));
    expect(await found).toEqual({ kind: 'entry', path: '/srv/sub', entry: entry('sub') });
    expect(errors).toEqual([]);
  });

  it('reports an entry that does not exist', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/missing.txt');
    calls[0].answer(listing('/srv', [entry('app.conf', 'file')]));
    expect(await found).toBeNull();
    expect(errors).toEqual(['/srv/missing.txt does not exist']);
  });

  it('reports the folder error instead of “does not exist”', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/root/.ssh');
    calls[0].answer(listing('/root', [], 'Permission denied'));
    expect(await found).toBeNull();
    expect(errors).toEqual(['Permission denied']);
  });

  it('only reports the fetch error when the folder cannot be read', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/app.conf');
    calls[0].fail(new Error('Timed out'));
    expect(await found).toBeNull();
    expect(errors).toEqual(['Timed out']);
  });

  it('finds nothing and reports nothing when the view has started over in the meantime', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/app.conf');
    void tree.begin();
    calls[0].answer(listing('/srv', [entry('app.conf', 'file')]));
    expect(await found).toBeNull();
    expect(errors).toEqual([]);
  });
});

describe('selecting and expanding', () => {
  it('`openDir` with `toggle` expands and collapses the selected folder instead of reading it again', async () => {
    const { tree, calls } = await started();
    expect(tree.open['/srv']).toBe(true);
    tree.openDir('/srv', true);
    expect(tree.open['/srv']).toBe(false);
    tree.openDir('/srv', true);
    expect(tree.open['/srv']).toBe(true);
    expect(calls).toEqual([]);
  });

  it('`openDir` selects another folder, expands the path and reads it fresh', async () => {
    const { tree, calls } = await started();
    const before = tree.selection;
    tree.openDir('/srv/sub', true);
    expect(tree.selection).toEqual({ path: '/srv/sub', dir: true });
    expect(tree.selection).not.toBe(before);
    expect(tree.open['/srv/sub']).toBe(true);
    // The root and /srv are already read.
    expect(calls.map((c) => c.paths)).toEqual([['/srv/sub']]);
  });

  it('`openDir` also reads an already read folder again, and missing ones on the path', async () => {
    const { tree, calls } = await started();
    tree.openDir('/srv');
    tree.openDir('/opt/tools');
    expect(calls.map((c) => c.paths)).toEqual([['/srv'], ['/opt', '/opt/tools']]);
  });

  it('`openFile` selects the file and only reads what is missing on the path', async () => {
    const { tree, calls } = await started();
    tree.openFile('/srv/app.conf');
    expect(tree.selection).toEqual({ path: '/srv/app.conf', dir: false });
    expect(calls).toEqual([]);
    tree.openFile('/var/log/app.log');
    expect(tree.open).toMatchObject({ '/var': true, '/var/log': true });
    expect(calls.map((c) => c.paths)).toEqual([['/var', '/var/log']]);
  });

  it('selecting the same file again is a new selection', async () => {
    const { tree } = await started();
    tree.openFile('/srv/app.conf');
    const first = tree.selection;
    tree.openFile('/srv/app.conf');
    expect(tree.selection).toEqual(first);
    expect(tree.selection).not.toBe(first);
  });

  it('`toggle` reads a folder only when expanding it, and only once', async () => {
    const { tree, calls } = await started();
    tree.toggle('/srv/sub');
    expect(tree.open['/srv/sub']).toBe(true);
    expect(calls.map((c) => c.paths)).toEqual([['/srv/sub']]);
    tree.toggle('/srv/sub');
    expect(tree.open['/srv/sub']).toBe(false);
    tree.toggle('/srv/sub');
    // The first fetch is still running.
    expect(calls).toHaveLength(1);
    calls[0].answer(listing('/srv/sub'));
    await settle();
    tree.toggle('/srv/sub');
    tree.toggle('/srv/sub');
    expect(calls).toHaveLength(1);
  });

  it('`toggle` collapses a read folder without changing the selection', async () => {
    const { tree, calls } = await started();
    tree.toggle('/');
    expect(tree.open['/']).toBe(false);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
    expect(calls).toEqual([]);
  });
});

describe('afterRemove', () => {
  it('selects the folder above when the selection was in the deleted folder, and reads it again', async () => {
    const { tree, calls } = await started();
    tree.dirs['/srv/sub'] = listing('/srv/sub', [entry('deep')]);
    tree.dirs['/srv/sub/deep'] = listing('/srv/sub/deep', [entry('x.txt', 'file')]);
    tree.openFile('/srv/sub/deep/x.txt');

    const done = tree.afterRemove('/srv/sub');
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
    expect(tree.dirs['/srv/sub']).toBeUndefined();
    expect(tree.dirs['/srv/sub/deep']).toBeUndefined();
    expect(calls.map((c) => c.paths)).toEqual([['/srv']]);
    calls[0].answer(listing('/srv', [entry('app.conf', 'file')]));
    expect(await done).toBe(true);
    expect(names(tree.dirs['/srv'])).toEqual(['app.conf']);
  });

  it('leaves a selection outside and folders with a similar name alone', async () => {
    const { tree, calls } = await started();
    tree.dirs['/srv/sub2'] = listing('/srv/sub2');
    tree.openDir('/srv/sub2');
    calls.length = 0;
    const before = tree.selection;

    void tree.afterRemove('/srv/sub');
    expect(tree.selection).toBe(before);
    expect(tree.dirs['/srv/sub2']).toBeDefined();
    expect(calls.map((c) => c.paths)).toEqual([['/srv']]);
  });

  it('selects the folder above when the selected file was deleted', async () => {
    const { tree } = await started();
    tree.openFile('/srv/app.conf');
    void tree.afterRemove('/srv/app.conf');
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });
});

describe('refresh', () => {
  it('reads the visible folders again and forgets the collapsed ones', async () => {
    const { tree, calls } = await started();
    tree.dirs['/etc'] = listing('/etc');
    tree.dirs['/srv/sub'] = listing('/srv/sub');
    tree.open['/srv/sub'] = false;
    const after = vi.fn(async () => {});

    const done = tree.refresh(after);
    expect(tree.refreshing).toBe(true);
    expect(tree.dirs['/etc']).toBeUndefined();
    expect(tree.dirs['/srv/sub']).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect([...calls[0].paths].sort()).toEqual(['/', '/srv']);
    expect(after).not.toHaveBeenCalled();

    calls[0].answer(listing('/', [entry('srv')]), listing('/srv', [entry('new', 'file')]));
    await done;
    expect(after).toHaveBeenCalledTimes(1);
    expect(tree.refreshing).toBe(false);
    expect(names(tree.dirs['/srv'])).toEqual(['new']);
  });

  it('also reads the folder of the selected file when it is collapsed', async () => {
    const { tree, calls } = await started();
    tree.dirs['/etc'] = listing('/etc', [entry('hosts', 'file')]);
    tree.openFile('/etc/hosts');
    tree.open['/etc'] = false;
    void tree.refresh();
    expect([...calls[0].paths].sort()).toEqual(['/', '/etc', '/srv']);
  });

  it('only the last of two overlapping refreshes turns off the indicator', async () => {
    const { tree, calls } = await started();
    const first = tree.refresh();
    const second = tree.refresh();
    calls[0].answer(listing('/'), listing('/srv'));
    await first;
    expect(tree.refreshing).toBe(true);
    calls[1].answer(listing('/'), listing('/srv'));
    await second;
    expect(tree.refreshing).toBe(false);
  });

  it('also turns off the indicator when `after` fails', async () => {
    const { tree, calls } = await started();
    const done = tree.refresh(() => Promise.reject(new Error('broken')));
    calls[0].answer(listing('/'), listing('/srv'));
    await expect(done).rejects.toThrow('broken');
    expect(tree.refreshing).toBe(false);
  });
});

describe('cancel', () => {
  it('after closing, no running fetch changes anything any more', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    tree.cancel();
    await begun;
    calls[0].answer(listing('/srv'), listing('/'));
    await settle();
    expect(tree.dirs).toEqual({});
    expect(tree.starting).toBe(true);

    const { tree: other, calls: otherCalls, errors: otherErrors } = await started();
    const loaded = other.load(['/etc']);
    other.cancel();
    otherCalls[0].fail(new Error('too late'));
    expect(await loaded).toBe(false);
    expect(otherErrors).toEqual([]);
    expect(errors).toEqual([]);
  });
});
