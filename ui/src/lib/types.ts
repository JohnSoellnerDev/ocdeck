// Mirrors the JSON shapes that the core (src/) and the UI exchange over the local API.

/** The kind of error the core reports (`ErrorKind` in src/error.rs). */
export type ErrorKind =
  | 'not_installed'
  | 'unauthorized'
  | 'forbidden'
  | 'unreachable'
  | 'unknown_resource'
  | 'not_found'
  | 'no_pod'
  | 'conflict'
  | 'other'
  | 'invalid'
  | 'token'
  | 'protected'
  | 'missing'
  | 'io';

export type ContextInfo = {
  name: string;
  cluster: string;
  server: string;
  user: string;
  namespace: string | null;
  current: boolean;
};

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

export type Termination = { reason: string; exit_code: number | null; finished: string | null; message: string | null };

export type ContainerDetail = {
  name: string;
  image: string;
  init: boolean;
  ready: boolean;
  restarts: number;
  /** For display, for example “running” or “waiting: CrashLoopBackOff”. `severity` says whether that is fine. */
  state: string;
  severity: Severity;
  last: Termination | null;
};

export type PodDetail = PodInfo & { node: string | null; containers: ContainerDetail[] };

export type EventInfo = { warning: boolean; reason: string; message: string; count: number; time: string | null };

/** Likely cause of why a pod is not running. */
export type Diagnosis = {
  cause: string;
  hint: string | null;
  /** Message from the cluster, if the cause doesn't already say it. */
  detail: string | null;
  /** Container whose last log lines likely show the reason. */
  logs: { container: string; previous: boolean } | null;
};

/** A workload as the core names it in requests and responses. `target` is, for example, `deployment/orders-api`. */
export type WorkloadRef = { context: string; namespace: string; target: string };

export type WorkloadInfo = {
  kind: 'deploy' | 'sts' | 'dc';
  name: string;
  /** What a `WorkloadRef` calls it. */
  target: string;
  replicas: number;
  ready: number;
  images: string[];
  /** Is ocdeck's debug agent in the pod template? The running pods may still be the old ones. */
  debug: boolean;
  /** Has ocdeck exposed `/actuator/loggers`? */
  loggers_exposed: boolean;
  /** Is the service running on a developer's machine right now? */
  local: LocalMark | null;
  /** Why no new pods are created. */
  problem: Diagnosis | null;
};

/** Who redirected a service to their machine. `since` is in milliseconds. */
export type LocalMark = { user: string; since: number; stopped_only: boolean };

/**
 * A service in the cluster that the local app reaches through a forward.
 * `pod` is a single pod (a Kafka broker). `service` is then its headless Service.
 */
export type LocalLink = { namespace: string; service: string; port: number; local_port: number; pod?: string };

/** A name from the cluster that the app keeps (Kafka). ocdeck forwards it to `link`. */
export type LocalHost = { host: string; port: number; link: LocalLink };

/**
 * Where a variable comes from. The workload's `env`, a ConfigMap, a Secret, pod details
 * (`fieldRef`, `resourceFieldRef`), or ocdeck creates it. `why` then says what for.
 */
export type LocalOrigin = { kind: 'workload' | 'pod' } | { kind: 'config_map' | 'secret'; name: string } | { kind: 'ocdeck'; why: string };

/** `pod_value` is the value in the pod, if ocdeck adjusted it for your machine. */
export type LocalVar = { name: string; value: string; origin: LocalOrigin; secret: boolean; changed: boolean; pod_value?: string };

/** What ocdeck doesn't take over from the pod. */
export type LocalSkipped = { name: string; reason: string };

/** A note. `about` is a variable, a file in the pod or a source like `ConfigMap app-env`. */
export type LocalNote = { about: string; text: string };

/** A remembered local run. `ports` are the app's ports in the pod that are different locally. */
export type LocalSetup = WorkloadRef & {
  project: string;
  main_class: string;
  module: string;
  intercept: boolean;
  ports: Record<string, number>;
};

/** A folder on your machine. `short` is for display, with `~` for the home folder. */
export type Folder = { path: string; short: string };

/** What a local run would take over. */
export type LocalPreview = {
  id: string;
  setup: LocalSetup | null;
  vars: LocalVar[];
  files: { pod_path: string; secret: boolean }[];
  /** `vars` are the variables whose addresses go through the forward. */
  links: (LocalLink & { vars: string[] })[];
  hosts: LocalHost[];
  skipped: LocalSkipped[];
  notes: LocalNote[];
  /** The app's ports. `local` is the port on your machine. */
  ports: { port: number; name: string | null; local: number }[];
  redirected: LocalMark | null;
  debug: boolean;
  protected: boolean;
  /** Projects recently opened in IntelliJ. */
  projects: string[];
  env_file: string;
  /** The folder of the local run. */
  dir: Folder;
  /** Inside it, the copies of the files from the pod. */
  files_dir: Folder;
};

export type LocalProject = { main_class: string; module: string };

export type LocalSetupResult = { id: string; setup: LocalSetup; written: string[]; env_file: string; run_config: string };

/** A prepared local run in this ocdeck. */
export type LocalRun = WorkloadRef & {
  id: string;
  env_file: string;
  links: (LocalLink & { forward_id: string })[];
  hosts: LocalHost[];
  redirect: {
    phase: 'starting' | 'waiting' | 'active';
    /** [port in the pod, port on your machine] */
    ports: [number, number][];
    stopped_only: boolean;
    forward_id: string;
    /** Who redirected. */
    user: string;
    since_ms: number;
    app_seen_ms: number | null;
    served: number;
    gone_after_secs: number;
    /** Switching back to the cluster right now. Until the pods are ready, everything keeps arriving. */
    returning_ms: number | null;
  } | null;
};

/** A debug session. A forward to the agent, and the IDE waits on `port`. */
export type DebugSession = WorkloadRef & {
  port: number;
  forward_id: string;
  /** `foreign` means a program that is not a debugger is listening on the port. */
  ide: 'waiting' | 'connected' | 'foreign';
};

export type LoggerInfo = { name: string; configured: string | null; effective: string | null; group: boolean };

/** `exposed` means ocdeck's exposure of `/loggers` is in effect. */
export type LoggersReply =
  | { state: 'ready'; exposed: boolean; pods: number; levels: string[]; loggers: LoggerInfo[] }
  /** `outside` lists Routes and Ingresses through which an exposure would be reachable from outside. */
  | { state: 'hidden'; exposed: boolean; outside: string[] }
  | { state: 'starting'; exposed: true }
  /** Only after an exposure, so it can still be stopped. */
  | { state: 'error'; exposed: true; message: string };

export type ConfigMapInfo = { name: string; data: Record<string, string> };
export type SecretInfo = { name: string; keys: string[] };
export type SecretValue = { text: string | null; bytes: number };

export type LogLine = { pod: string; container: string; time: string | null; text: string };
export type LogMessage = ({ type: 'line' } & LogLine) | { type: 'end'; pod: string; error: string | null };

export type Favorite = { context: string; namespace: string };
export type Settings = { protected_contexts: string[]; favorites: Favorite[]; notifications: boolean; restore: boolean };

export type ServicePort = { name: string | null; port: number };
export type ServiceInfo = { name: string; ports: ServicePort[] };
export type RouteInfo = { name: string; url: string; service: string | null };

export type Forward = {
  id: string;
  target: string;
  remote_port: number;
  local_port: number;
  property: string;
  /** Address outside. Then `target` names the pod it runs through, and `remote_port` the port at the address. */
  host?: string;
};

export type Profile = {
  id: string;
  name: string;
  context: string;
  namespace: string;
  forwards: Forward[];
  /** Block for application.properties. Placeholders for Secrets and ConfigMaps are still in it. */
  properties: string;
  /** File the block is written to on start (empty means none). */
  properties_file: string;
  /** Does the block contain placeholders that only the cluster fills in? */
  needs_cluster: boolean;
};

/** Response to starting a profile. */
export type Started = Profile & { written?: string; warning?: string };

export type ForwardInput = Omit<Forward, 'id'> & { id?: string | null };
export type ProfileInput = {
  name: string;
  context: string;
  namespace: string;
  forwards: ForwardInput[];
  properties_file: string;
};

export type FwState = 'stopped' | 'starting' | 'active' | 'reconnecting' | 'port_busy' | 'failed';

export type ForwardStatus = {
  profile_id: string;
  forward_id: string;
  state: FwState;
  detail: string | null;
  /** The pod currently being forwarded to. */
  pod: string | null;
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
  runs: number;
};

export type FileKind = 'dir' | 'file' | 'other' | 'broken';
export type FileEntry = {
  name: string;
  /** For a link, the kind of its target. `broken` if the target doesn't exist. */
  kind: FileKind;
  link: boolean;
  size: number | null;
  /** Seconds since 1970. */
  modified: number | null;
  /** Permissions like in `ls -l`, for example `rw-r--r--`. */
  mode: string | null;
  user: string | null;
  group: string | null;
};
export type Listing = { path: string; entries: FileEntry[]; error: string | null; truncated: boolean };
export type FileContent = {
  path: string;
  size: number | null;
  modified: number | null;
  writable: boolean;
  too_large: boolean;
  binary: boolean;
  text: string | null;
};
export type Written = { size: number | null; modified: number | null };

export type ServerEvent =
  | { type: 'command'; data: CommandRecord }
  | { type: 'forward'; data: ForwardStatus }
  | { type: 'profiles' }
  | { type: 'settings' }
  | { type: 'debug' }
  | { type: 'local' }
  | { type: 'notice'; data: { text: string } }
  | { type: 'resync' };
