// Was sich die Oberfläche über ein Neuladen hinaus merkt. Ist localStorage gesperrt oder voll, gilt eine
// Wahl eben nur bis zum Neuladen.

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
    // Siehe oben.
  }
}

/** Ein gemerkter JSON-Wert; fehlt er oder lässt er sich nicht lesen, gilt `fallback`. */
export function readJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(readText(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

export const writeJson = (key: string, value: unknown) => writeText(key, JSON.stringify(value));
