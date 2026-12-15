import { describe, expect, it } from 'vitest';
import { parseShared, toFile, toLine, type SharedProfile } from './share';

const profile: SharedProfile = {
  name: 'Payments',
  server: 'https://api.cluster.example:6443',
  cluster: 'api-cluster:6443',
  namespace: 'payments-dev',
  forwards: [{ target: 'svc/postgres', remote_port: 5432, local_port: 15432, property: 'db.url', host: '' }],
};

/** Builds a line the way ocdeck wrote it before it switched to English. */
function oldLine(data: unknown): string {
  let binary = '';
  for (const byte of new TextEncoder().encode(JSON.stringify(data))) binary += String.fromCharCode(byte);
  return 'ocdeck-profil:' + btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

describe('share', () => {
  it('writes lines with the prefix ocdeck-profile: and reads them back', () => {
    const line = toLine(profile);
    expect(line).toMatch(/^ocdeck-profile:[A-Za-z0-9_-]+$/);
    expect(parseShared(line)).toEqual(profile);
  });

  it('finds the line in the middle of a chat message', () => {
    expect(parseShared(`here you go: ${toLine(profile)} have fun`)).toEqual(profile);
  });

  it('writes files with the format ocdeck-profile and reads them back', () => {
    const file = toFile(profile);
    expect(JSON.parse(file).format).toBe('ocdeck-profile');
    expect(parseShared(file)).toEqual(profile);
  });

  it('still reads a line shared with the old prefix ocdeck-profil:', () => {
    const line = oldLine({ format: 'ocdeck-profil', version: 1, ...profile });
    expect(parseShared(`my profile: ${line}`)).toEqual(profile);
  });

  it('still reads a file with the old format value ocdeck-profil', () => {
    expect(parseShared(JSON.stringify({ format: 'ocdeck-profil', version: 1, ...profile }))).toEqual(profile);
  });

  it('rejects anything else', () => {
    expect(() => parseShared('{"format":"something-else","version":1}')).toThrow(/not a shared ocdeck profile/);
    expect(() => parseShared('hello')).toThrow(/not a shared ocdeck profile/);
  });
});
