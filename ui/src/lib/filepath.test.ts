import { describe, expect, it } from 'vitest';
import { ancestors, baseName, join, parent, validName } from './filepath';

describe('join', () => {
  it('appends to the root without a double slash', () => {
    expect(join('/', 'etc')).toBe('/etc');
  });

  it('appends to a folder with a slash', () => {
    expect(join('/app/data', 'x.json')).toBe('/app/data/x.json');
  });
});

describe('parent', () => {
  it('names the folder above', () => {
    expect(parent('/app/data/x.json')).toBe('/app/data');
    expect(parent('/app')).toBe('/');
  });

  it('stays at the root', () => {
    expect(parent('/')).toBe('/');
  });
});

describe('baseName', () => {
  it('names the last part', () => {
    expect(baseName('/app/data/x.json')).toBe('x.json');
    expect(baseName('/app')).toBe('app');
  });

  it('names the root itself', () => {
    expect(baseName('/')).toBe('/');
  });
});

describe('ancestors', () => {
  it('names the way from the root to the path itself', () => {
    expect(ancestors('/app/data')).toEqual(['/', '/app', '/app/data']);
  });

  it('names only the root for the root', () => {
    expect(ancestors('/')).toEqual(['/']);
  });

  it('names both for a folder below the root', () => {
    expect(ancestors('/etc')).toEqual(['/', '/etc']);
  });
});

describe('validName', () => {
  it('accepts ordinary names, also with a leading dot', () => {
    expect(validName('notes.md')).toBe(true);
    expect(validName('.env')).toBe(true);
    expect(validName('...')).toBe(true);
  });

  it('rejects empty names, dots and paths', () => {
    expect(validName('')).toBe(false);
    expect(validName('.')).toBe(false);
    expect(validName('..')).toBe(false);
    expect(validName('a/b')).toBe(false);
    expect(validName('/')).toBe(false);
  });
});
