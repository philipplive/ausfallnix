// Sensortypen aus /sensor-types (einmal geladen)
import { api } from './api';

export interface SensorType {
  type: string;
  description: string;
  config: Record<string, string>;
}

export const catalog = $state<{ types: SensorType[] }>({ types: [] });
let loading: Promise<void> | null = null;

export function loadCatalog() {
  loading ??= api.get<SensorType[]>('/sensor-types').then((t) => {
    catalog.types = t;
  });
  return loading;
}

export const LABELS: Record<string, string> = {
  ping: 'Ping',
  http: 'HTTP(S)',
  tcp: 'TCP-Port',
  dns: 'DNS',
  ssl_cert: 'SSL-Zertifikat',
  snmp_traffic: 'SNMP Traffic',
  snmp_cpu: 'SNMP CPU',
  snmp_storage: 'SNMP Speicher',
  snmp_uptime: 'SNMP Uptime',
  snmp_custom: 'SNMP benutzerdefiniert',
  mysql: 'MySQL / MariaDB',
  mssql: 'Microsoft SQL Server',
  smtp: 'SMTP',
  imap: 'IMAP',
  pop3: 'POP3',
  heartbeat: 'Heartbeat (Push)',
  system: 'Ausfallnix-System',
};
export const typeLabel = (t: string) => LABELS[t] ?? t;

/** Icon-Name (Icon.svelte) je Sensortyp */
export function sensorIcon(t: string): string {
  switch (t) {
    case 'ping':
      return 'pulse';
    case 'http':
      return 'globe';
    case 'tcp':
      return 'plug';
    case 'dns':
      return 'signpost';
    case 'ssl_cert':
      return 'lock';
    case 'mysql':
    case 'mssql':
      return 'database';
    case 'smtp':
    case 'imap':
    case 'pop3':
      return 'mail';
    case 'snmp_cpu':
      return 'cpu';
    case 'snmp_storage':
      return 'disk';
    case 'snmp_traffic':
      return 'network';
    case 'snmp_uptime':
      return 'clock';
    case 'heartbeat':
      return 'heart';
    case 'system':
      return 'gauge';
    default:
      return 'sensor';
  }
}
