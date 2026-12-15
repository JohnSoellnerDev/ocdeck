// What the UI remembers across a reload. If localStorage is blocked or full, a choice
// only lasts until the next reload.

export function readText(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function writeText(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // See above.
  }
}

/** A remembered JSON value. If it is missing or can't be read, `fallback` applies. */
export function readJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(readText(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

export const writeJson = (key: string, value: unknown) => writeText(key, JSON.stringify(value));
