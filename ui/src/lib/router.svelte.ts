// Minimaler Hash-Router: #/sensor/12, #/sensors?status=down
export interface Route {
  name: string;
  id: number;
  params: URLSearchParams;
}

function parse(): Route {
  const h = location.hash.replace(/^#\/?/, '');
  const [path, query] = h.split('?');
  const [name, id] = path.split('/');
  return { name: name || 'dashboard', id: Number(id) || 0, params: new URLSearchParams(query ?? '') };
}

export const route = $state<{ r: Route }>({ r: parse() });

window.addEventListener('hashchange', () => (route.r = parse()));

export function go(path: string) {
  location.hash = '#/' + path.replace(/^\//, '');
}

export const link = (path: string) => '#/' + path.replace(/^\//, '');
