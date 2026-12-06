import { describe, expect, it } from 'vitest';
import { ancestors, baseName, join, parent, validName } from './filepath';

describe('join', () => {
  it('hängt an die Wurzel ohne doppelten Schrägstrich an', () => {
    expect(join('/', 'etc')).toBe('/etc');
  });

  it('hängt an einen Ordner mit Schrägstrich an', () => {
    expect(join('/app/data', 'x.json')).toBe('/app/data/x.json');
  });
});

describe('parent', () => {
  it('nennt den Ordner darüber', () => {
    expect(parent('/app/data/x.json')).toBe('/app/data');
    expect(parent('/app')).toBe('/');
  });

  it('bleibt an der Wurzel', () => {
    expect(parent('/')).toBe('/');
  });
});

describe('baseName', () => {
  it('nennt den letzten Teil', () => {
    expect(baseName('/app/data/x.json')).toBe('x.json');
    expect(baseName('/app')).toBe('app');
  });

  it('nennt die Wurzel selbst', () => {
    expect(baseName('/')).toBe('/');
  });
});

describe('ancestors', () => {
  it('nennt den Weg von der Wurzel bis zum Pfad selbst', () => {
    expect(ancestors('/app/data')).toEqual(['/', '/app', '/app/data']);
  });

  it('nennt für die Wurzel nur sie', () => {
    expect(ancestors('/')).toEqual(['/']);
  });

  it('nennt für einen Ordner unter der Wurzel beide', () => {
    expect(ancestors('/etc')).toEqual(['/', '/etc']);
  });
});

describe('validName', () => {
  it('nimmt gewöhnliche Namen, auch mit Punkt am Anfang', () => {
    expect(validName('notes.md')).toBe(true);
    expect(validName('.env')).toBe(true);
    expect(validName('...')).toBe(true);
  });

  it('lehnt leere Namen, Punkte und Pfade ab', () => {
    expect(validName('')).toBe(false);
    expect(validName('.')).toBe(false);
    expect(validName('..')).toBe(false);
    expect(validName('a/b')).toBe(false);
    expect(validName('/')).toBe(false);
  });
});
