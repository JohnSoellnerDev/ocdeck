// Pfade in einem Container. Sie sind absolut und ohne `/` am Ende, nur die Wurzel ist `/` selbst.

export const join = (dir: string, name: string) => (dir === '/' ? '/' : dir + '/') + name;

export const parent = (path: string) => path.slice(0, path.lastIndexOf('/')) || '/';

export const baseName = (path: string) => path.slice(path.lastIndexOf('/') + 1) || '/';

/** `/app/data` → `/`, `/app`, `/app/data`. */
export function ancestors(path: string): string[] {
  const out = ['/'];
  let at = 0;
  while ((at = path.indexOf('/', at + 1)) > 0) out.push(path.slice(0, at));
  if (path !== '/') out.push(path);
  return out;
}

/** Ein Name für einen neuen Eintrag im Ordner, kein Pfad. */
export const validName = (name: string) => name !== '' && name !== '.' && name !== '..' && !name.includes('/');
