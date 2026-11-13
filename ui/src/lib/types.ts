// Spiegelt die JSON-Formen der lokalen Schnittstelle (src/server.rs).

export type ContextInfo = {
  name: string;
  cluster: string;
  server: string;
  user: string;
  namespace: string | null;
  current: boolean;
};

export type NamespaceInfo = { name: string; display_name: string | null; phase: string };

export type Severity = 'ok' | 'warn' | 'error';

export type PodInfo = {
  name: string;
  status: string;
  severity: Severity;
  ready: string;
  restarts: number;
  created: string | null;
  images: string[];
  workload: string | null;
};

export type ServicePort = { name: string | null; port: number; target_port: string; protocol: string };
export type ServiceInfo = { name: string; kind: string; ports: ServicePort[] };
export type RouteInfo = { name: string; url: string; service: string | null };

export type Forward = { id: string; target: string; remote_port: number; local_port: number; property: string };

export type Profile = {
  id: string;
  name: string;
  context: string;
  namespace: string;
  forwards: Forward[];
  /** Fertiger Block für die application.properties. */
  properties: string;
};

export type ForwardInput = Omit<Forward, 'id'> & { id?: string | null };
export type ProfileInput = { name: string; context: string; namespace: string; forwards: ForwardInput[] };

export type FwState = 'stopped' | 'starting' | 'active' | 'reconnecting' | 'port_busy' | 'failed';

export type ForwardStatus = {
  profile_id: string;
  forward_id: string;
  state: FwState;
  detail: string | null;
  since_ms: number;
  restarts: number;
};

export type CommandRecord = {
  id: number;
  started_ms: number;
  command: string;
  exit_code: number | null;
  duration_ms: number | null;
  error: string | null;
};

export type ServerEvent =
  | { type: 'command'; data: CommandRecord }
  | { type: 'forward'; data: ForwardStatus }
  | { type: 'profiles' }
  | { type: 'resync' };
