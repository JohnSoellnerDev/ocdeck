import { describe, expect, it, vi } from 'vitest';
import type { FileTarget } from './api';
import { FileTree } from './filetree.svelte';
import type { FileEntry, FileKind, Listing } from './types';

/** Ein Abruf, den der Test von außen beantwortet, in beliebiger Reihenfolge. */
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

/** Lässt alle anstehenden Mikroaufgaben laufen. */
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

/** Beginnt im Arbeitsverzeichnis `/srv`, das direkt unter der Wurzel liegt. */
async function started() {
  const s = setup();
  const begun = s.tree.begin();
  s.calls[0].answer(listing('/srv', [entry('app.conf', 'file'), entry('sub')]), listing('/', [entry('srv'), entry('etc')]));
  await begun;
  s.calls.length = 0;
  return s;
}

describe('begin', () => {
  it('liest Arbeitsverzeichnis, Wurzel und den Weg dazwischen und klappt ihn auf', async () => {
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

  it('fragt nicht nach dem Weg, wenn das Arbeitsverzeichnis direkt unter der Wurzel liegt', async () => {
    const { tree, calls } = await started();
    expect(calls).toEqual([]);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });

  it('beginnt trotzdem, wenn der Weg dorthin scheitert, und meldet das', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    calls[0].answer(listing('/app/data'), listing('/', [entry('app')]));
    await settle();
    calls[1].fail(new Error('Keine Rechte für /app'));
    await begun;

    expect(Object.keys(tree.dirs).sort()).toEqual(['/', '/app/data']);
    expect(tree.selection).toEqual({ path: '/app/data', dir: true });
    expect(tree.starting).toBe(false);
    expect(tree.problem).toBeNull();
    expect(errors).toEqual(['Keine Rechte für /app']);
  });

  it('zeigt ein Problem, wenn schon Arbeitsverzeichnis und Wurzel scheitern', async () => {
    const { tree, calls, errors } = setup();
    const begun = tree.begin();
    calls[0].fail(new Error('Container läuft nicht'));
    await begun;

    expect(tree.problem).toBe('Container läuft nicht');
    expect(tree.starting).toBe(false);
    expect(tree.dirs).toEqual({});
    expect(errors).toEqual([]);
  });

  it('beginnt neu von vorn und vergisst den alten Baum', async () => {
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

describe('Container wechseln, während der erste noch lädt', () => {
  it('eine späte Antwort des ersten Containers ändert nichts mehr', async () => {
    const { tree, calls, errors, switchTo } = setup();
    const first = tree.begin();
    switchTo('side');
    const second = tree.begin();
    expect(calls[1].target.container).toBe('side');
    // Der erste ist abgesagt und damit erledigt.
    await first;

    // Der erste antwortet, bevor der zweite fertig ist: Sein Abruf läuft weiter, angewandt wird nichts.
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

  it('eine Antwort des ersten nach dem Ende des zweiten ändert nichts mehr', async () => {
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

  it('ein später Fehler des ersten zeigt kein Problem und meldet nichts', async () => {
    const { tree, calls, errors, switchTo } = setup();
    void tree.begin();
    switchTo('side');
    const second = tree.begin();
    calls[1].answer(listing('/srv'), listing('/'));
    await second;

    calls[0].fail(new Error('Container läuft nicht'));
    await settle();
    expect(tree.problem).toBeNull();
    expect(tree.starting).toBe(false);
    expect(errors).toEqual([]);
  });

  it('ein späterer Fehler auf dem Weg des ersten meldet nichts', async () => {
    const { tree, calls, errors, switchTo } = setup();
    void tree.begin();
    calls[0].answer(listing('/app/data'), listing('/'));
    await settle();
    switchTo('side');
    const second = tree.begin();
    calls[1].fail(new Error('Keine Rechte für /app'));
    calls[2].answer(listing('/srv'), listing('/'));
    await second;
    expect(errors).toEqual([]);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });
});

describe('reload', () => {
  it('eine langsamere ältere Antwort überschreibt die neuere nicht', async () => {
    const { tree, calls } = await started();
    const older = tree.reload(['/srv']);
    const newer = tree.reload(['/srv']);
    expect(calls).toHaveLength(2);

    calls[1].answer(listing('/srv', [entry('neu', 'file')]));
    calls[0].answer(listing('/srv', [entry('alt', 'file')]));
    expect(await newer).toBe(true);
    expect(await older).toBe(true);
    expect(names(tree.dirs['/srv'])).toEqual(['neu']);
    expect(tree.loading['/srv']).toBeUndefined();
  });

  it('ein später Fehler der überholten Abfrage meldet nichts und lässt die neuere laufen', async () => {
    const { tree, calls, errors } = await started();
    const older = tree.reload(['/srv']);
    const newer = tree.reload(['/srv']);

    calls[0].fail(new Error('Zeitüberschreitung'));
    expect(await older).toBe(false);
    expect(errors).toEqual([]);
    expect(tree.loading['/srv']).toBeDefined();

    calls[1].answer(listing('/srv', [entry('neu', 'file')]));
    expect(await newer).toBe(true);
    expect(names(tree.dirs['/srv'])).toEqual(['neu']);
    expect(tree.loading['/srv']).toBeUndefined();
  });

  it('meldet den Fehler der neuesten Abfrage', async () => {
    const { tree, calls, errors } = await started();
    const done = tree.reload(['/srv']);
    calls[0].fail(new Error('Zeitüberschreitung'));
    expect(await done).toBe(false);
    expect(errors).toEqual(['Zeitüberschreitung']);
    // Die alte Liste bleibt stehen.
    expect(names(tree.dirs['/srv'])).toEqual(['app.conf', 'sub']);
  });

  it('übernimmt nur die Ordner, für die die Abfrage noch gilt', async () => {
    const { tree, calls } = await started();
    void tree.reload(['/srv', '/etc']);
    void tree.reload(['/etc']);
    calls[1].answer(listing('/etc', [entry('neu', 'file')]));
    calls[0].answer(listing('/srv', [entry('frisch', 'file')]), listing('/etc', [entry('alt', 'file')]));
    await settle();
    expect(names(tree.dirs['/srv'])).toEqual(['frisch']);
    expect(names(tree.dirs['/etc'])).toEqual(['neu']);
  });
});

describe('load', () => {
  it('fragt einen Ordner, der schon gelesen wird, nicht noch einmal', async () => {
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

  it('wartet auf den laufenden Abruf und sagt, ob er scheiterte', async () => {
    const { tree, calls, errors } = await started();
    const a = tree.load(['/etc']);
    const b = tree.load(['/etc']);
    expect(calls).toHaveLength(1);
    calls[0].fail(new Error('Keine Rechte'));
    expect(await a).toBe(false);
    expect(await b).toBe(false);
    expect(errors).toEqual(['Keine Rechte']);
  });

  it('`reload` fragt trotz laufendem Abruf neu', async () => {
    const { tree, calls } = await started();
    void tree.load(['/etc']);
    void tree.reload(['/etc']);
    expect(calls).toHaveLength(2);
  });

  it('fragt doppelt genannte Ordner nur einmal', async () => {
    const { tree, calls } = await started();
    void tree.reload(['/etc', '/etc']);
    expect(calls[0].paths).toEqual(['/etc']);
  });

  it('nach einem Neubeginn ändert eine späte Antwort nichts', async () => {
    const { tree, calls } = await started();
    const old = tree.load(['/etc']);
    void tree.begin();
    calls[0].answer(listing('/etc', [entry('alt', 'file')]));
    await old;
    expect(tree.dirs['/etc']).toBeUndefined();
    expect(tree.loading).toEqual({});
  });

  it('nach einem Neubeginn meldet ein später Fehler nichts', async () => {
    const { tree, calls, errors } = await started();
    const old = tree.load(['/etc']);
    void tree.begin();
    calls[0].fail(new Error('Zeitüberschreitung'));
    expect(await old).toBe(false);
    expect(errors).toEqual([]);
  });
});

describe('resolve („Gehe zu“)', () => {
  it('verlangt einen Pfad ab „/“', async () => {
    const { tree, calls, errors } = await started();
    expect(await tree.resolve('etc/hosts')).toBeNull();
    expect(errors).toEqual(['Bitte einen Pfad ab „/“ angeben']);
    expect(calls).toEqual([]);
  });

  it('führt „/“ und „/“ mit Leerzeichen zur Wurzel, ohne zu fragen', async () => {
    const { tree, calls } = await started();
    expect(await tree.resolve('/')).toEqual({ kind: 'root' });
    expect(await tree.resolve('  /  ')).toEqual({ kind: 'root' });
    expect(calls).toEqual([]);
  });

  it('findet einen Eintrag im frisch gelesenen Ordner darüber, ohne Schrägstriche am Ende', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve(' /srv/sub// ');
    expect(calls[0].paths).toEqual(['/srv']);
    calls[0].answer(listing('/srv', [entry('sub')]));
    expect(await found).toEqual({ kind: 'entry', path: '/srv/sub', entry: entry('sub') });
    expect(errors).toEqual([]);
  });

  it('meldet einen Eintrag, den es nicht gibt', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/fehlt.txt');
    calls[0].answer(listing('/srv', [entry('app.conf', 'file')]));
    expect(await found).toBeNull();
    expect(errors).toEqual(['/srv/fehlt.txt gibt es nicht']);
  });

  it('meldet den Fehler des Ordners statt „gibt es nicht“', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/root/.ssh');
    calls[0].answer(listing('/root', [], 'Keine Berechtigung'));
    expect(await found).toBeNull();
    expect(errors).toEqual(['Keine Berechtigung']);
  });

  it('meldet nur den Fehler des Abrufs, wenn der Ordner nicht gelesen werden kann', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/app.conf');
    calls[0].fail(new Error('Zeitüberschreitung'));
    expect(await found).toBeNull();
    expect(errors).toEqual(['Zeitüberschreitung']);
  });

  it('findet nichts und meldet nichts, wenn die Ansicht inzwischen neu begonnen hat', async () => {
    const { tree, calls, errors } = await started();
    const found = tree.resolve('/srv/app.conf');
    void tree.begin();
    calls[0].answer(listing('/srv', [entry('app.conf', 'file')]));
    expect(await found).toBeNull();
    expect(errors).toEqual([]);
  });
});

describe('Auswahl und Aufklappen', () => {
  it('`openDir` mit `toggle` klappt den gewählten Ordner auf und zu, statt ihn neu zu lesen', async () => {
    const { tree, calls } = await started();
    expect(tree.open['/srv']).toBe(true);
    tree.openDir('/srv', true);
    expect(tree.open['/srv']).toBe(false);
    tree.openDir('/srv', true);
    expect(tree.open['/srv']).toBe(true);
    expect(calls).toEqual([]);
  });

  it('`openDir` wählt einen anderen Ordner, klappt den Weg auf und liest ihn frisch', async () => {
    const { tree, calls } = await started();
    const before = tree.selection;
    tree.openDir('/srv/sub', true);
    expect(tree.selection).toEqual({ path: '/srv/sub', dir: true });
    expect(tree.selection).not.toBe(before);
    expect(tree.open['/srv/sub']).toBe(true);
    // Wurzel und /srv sind schon gelesen.
    expect(calls.map((c) => c.paths)).toEqual([['/srv/sub']]);
  });

  it('`openDir` liest auch einen schon gelesenen Ordner neu und fehlende auf dem Weg', async () => {
    const { tree, calls } = await started();
    tree.openDir('/srv');
    tree.openDir('/opt/tools');
    expect(calls.map((c) => c.paths)).toEqual([['/srv'], ['/opt', '/opt/tools']]);
  });

  it('`openFile` wählt die Datei und liest nur, was auf dem Weg fehlt', async () => {
    const { tree, calls } = await started();
    tree.openFile('/srv/app.conf');
    expect(tree.selection).toEqual({ path: '/srv/app.conf', dir: false });
    expect(calls).toEqual([]);
    tree.openFile('/var/log/app.log');
    expect(tree.open).toMatchObject({ '/var': true, '/var/log': true });
    expect(calls.map((c) => c.paths)).toEqual([['/var', '/var/log']]);
  });

  it('dieselbe Datei noch einmal gewählt ist eine neue Auswahl', async () => {
    const { tree } = await started();
    tree.openFile('/srv/app.conf');
    const first = tree.selection;
    tree.openFile('/srv/app.conf');
    expect(tree.selection).toEqual(first);
    expect(tree.selection).not.toBe(first);
  });

  it('`toggle` liest einen Ordner erst beim Aufklappen und nur einmal', async () => {
    const { tree, calls } = await started();
    tree.toggle('/srv/sub');
    expect(tree.open['/srv/sub']).toBe(true);
    expect(calls.map((c) => c.paths)).toEqual([['/srv/sub']]);
    tree.toggle('/srv/sub');
    expect(tree.open['/srv/sub']).toBe(false);
    tree.toggle('/srv/sub');
    // Der erste Abruf läuft noch.
    expect(calls).toHaveLength(1);
    calls[0].answer(listing('/srv/sub'));
    await settle();
    tree.toggle('/srv/sub');
    tree.toggle('/srv/sub');
    expect(calls).toHaveLength(1);
  });

  it('`toggle` klappt einen gelesenen Ordner zu, ohne die Auswahl zu ändern', async () => {
    const { tree, calls } = await started();
    tree.toggle('/');
    expect(tree.open['/']).toBe(false);
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
    expect(calls).toEqual([]);
  });
});

describe('afterRemove', () => {
  it('wählt den Ordner darüber, wenn die Auswahl im gelöschten Ordner lag, und liest ihn neu', async () => {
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

  it('lässt eine Auswahl außerhalb und Ordner mit ähnlichem Namen stehen', async () => {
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

  it('wählt den Ordner darüber, wenn die gewählte Datei gelöscht wurde', async () => {
    const { tree } = await started();
    tree.openFile('/srv/app.conf');
    void tree.afterRemove('/srv/app.conf');
    expect(tree.selection).toEqual({ path: '/srv', dir: true });
  });
});

describe('refresh', () => {
  it('liest die sichtbaren Ordner neu und vergisst die zugeklappten', async () => {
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

    calls[0].answer(listing('/', [entry('srv')]), listing('/srv', [entry('neu', 'file')]));
    await done;
    expect(after).toHaveBeenCalledTimes(1);
    expect(tree.refreshing).toBe(false);
    expect(names(tree.dirs['/srv'])).toEqual(['neu']);
  });

  it('liest den Ordner der gewählten Datei auch, wenn er zugeklappt ist', async () => {
    const { tree, calls } = await started();
    tree.dirs['/etc'] = listing('/etc', [entry('hosts', 'file')]);
    tree.openFile('/etc/hosts');
    tree.open['/etc'] = false;
    void tree.refresh();
    expect([...calls[0].paths].sort()).toEqual(['/', '/etc', '/srv']);
  });

  it('nur das letzte von zwei überlappenden Aktualisieren beendet die Anzeige', async () => {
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

  it('beendet die Anzeige auch, wenn `after` scheitert', async () => {
    const { tree, calls } = await started();
    const done = tree.refresh(() => Promise.reject(new Error('kaputt')));
    calls[0].answer(listing('/'), listing('/srv'));
    await expect(done).rejects.toThrow('kaputt');
    expect(tree.refreshing).toBe(false);
  });
});

describe('cancel', () => {
  it('nach dem Schließen ändert kein laufender Abruf mehr etwas', async () => {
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
    otherCalls[0].fail(new Error('zu spät'));
    expect(await loaded).toBe(false);
    expect(otherErrors).toEqual([]);
    expect(errors).toEqual([]);
  });
});
