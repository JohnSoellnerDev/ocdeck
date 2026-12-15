// Paths in a container. They are absolute and have no `/` at the end. Only the root is `/` itself.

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

/** A name for a new entry in the folder, not a path. */
export const validName = (name: string) => name !== '' && name !== '.' && name !== '..' && !name.includes('/');
