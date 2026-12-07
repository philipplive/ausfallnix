// Anmeldung an der Weboberfläche: Login mit API-Key, danach Session-Cookie (HttpOnly, vom Server gesetzt).
import { api, ApiError, onUnauthorized } from './api';

export type Role = 'read' | 'write' | 'admin';
const RANK: Record<Role, number> = { read: 0, write: 1, admin: 2 };

interface SessionInfo {
  auth: 'key' | 'none';
  key_id: number | null;
  name: string | null;
  role: Role;
  ui_read_only: boolean;
  version: string;
}

export const session = $state({
  /** Session-Status ist bekannt (sonst: Ladeanzeige) */
  checked: false,
  loggedIn: false,
  /** Login nötig, weil die Session abgelaufen ist oder widerrufen wurde */
  expired: false,
  auth: 'key' as 'key' | 'none',
  keyId: null as number | null,
  name: null as string | null,
  role: 'read' as Role,
  uiReadOnly: false,
  /** Versionsnummer der Anwendung (vom Server) */
  version: '',
  /** Server nicht erreichbar */
  error: null as string | null,
});

function apply(s: SessionInfo) {
  session.loggedIn = true;
  session.expired = false;
  session.auth = s.auth;
  session.keyId = s.key_id;
  session.name = s.name;
  session.role = s.role;
  session.uiReadOnly = s.ui_read_only;
  session.version = s.version;
}

/** Darf die aktuelle Session das? (Der Server prüft ohnehin; das hier blendet nur Bedienelemente aus.) */
export const can = (r: Role) => session.loggedIn && RANK[session.role] >= RANK[r];

/** Beim Start: Ist schon eine Session da? */
export async function initSession(): Promise<boolean> {
  try {
    apply(await api.get<SessionInfo>('/session'));
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 401)) session.error = e instanceof Error ? e.message : String(e);
  }
  session.checked = true;
  return session.loggedIn;
}

export async function login(key: string) {
  await api.post<SessionInfo>('/login', { key: key.trim() });
  // Sauberer Neustart der Oberfläche mit der neuen Session (Snapshot, Live-Verbindung)
  location.reload();
}

export async function logout() {
  try {
    await api.post('/logout');
  } finally {
    location.reload();
  }
}

// 401 aus irgendeinem Request (Session abgelaufen, Key widerrufen): Login anzeigen
onUnauthorized(() => {
  if (session.loggedIn) session.expired = true;
  session.loggedIn = false;
});
