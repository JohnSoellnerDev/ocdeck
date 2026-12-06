// Spiegelt die JSON-Formen, die Kern (src/) und Oberfläche über die lokale Schnittstelle austauschen.

/** Die Art eines Fehlers, den der Kern meldet (`ErrorKind` in src/error.rs). */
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

export type Termination = { reason: string; exit_code: number | null; finished: string | null; message: string | null };

export type ContainerDetail = {
  name: string;
  image: string;
  init: boolean;
  ready: boolean;
  restarts: number;
  /** Zum Anzeigen, z. B. „läuft“ oder „wartet: CrashLoopBackOff“; `severity` sagt, ob das in Ordnung ist. */
  state: string;
  severity: Severity;
  last: Termination | null;
};

export type PodDetail = {
  name: string;
  status: string;
  severity: Severity;
  ready: string;
  restarts: number;
  created: string | null;
  node: string | null;
  workload: string | null;
  containers: ContainerDetail[];
};

export type EventInfo = { warning: boolean; reason: string; message: string; count: number; time: string | null };

/** Wahrscheinliche Ursache, warum ein Pod nicht läuft. */
export type Diagnosis = {
  cause: string;
  hint: string | null;
  /** Meldung des Clusters, wenn die Ursache sie nicht schon wiedergibt. */
  detail: string | null;
  /** Container, dessen letzte Log-Zeilen den Grund zeigen dürften. */
  logs: { container: string; previous: boolean } | null;
};

/** Ein Workload, wie der Kern ihn in Anfragen und Antworten nennt; `target` etwa `deployment/orders-api`. */
export type WorkloadRef = { context: string; namespace: string; target: string };

export type WorkloadInfo = {
  kind: 'deploy' | 'sts' | 'dc';
  name: string;
  /** So nennt ihn ein `WorkloadRef`. */
  target: string;
  replicas: number;
  ready: number;
  images: string[];
  /** Steht der Debug-Agent von ocdeck im Pod-Template? Die laufenden Pods können noch die alten sein. */
  debug: boolean;
  /** Hat ocdeck `/actuator/loggers` freigegeben? */
  loggers_exposed: boolean;
  /** Läuft der Dienst gerade auf dem Rechner eines Entwicklers? */
  local: LocalMark | null;
  /** Warum keine neuen Pods entstehen. */
  problem: Diagnosis | null;
};

/** Wer einen Dienst auf seinen Rechner umgeleitet hat. `since` in Millisekunden. */
export type LocalMark = { user: string; since: number; stopped_only: boolean };

/**
 * Ein Dienst im Cluster, den die lokale App über einen Forward erreicht.
 * `pod`: ein einzelner Pod (Broker von Kafka); `service` ist dann sein Headless-Service.
 */
export type LocalLink = { namespace: string; service: string; port: number; local_port: number; pod?: string };

/** Ein Name aus dem Cluster, den die App behält (Kafka); ocdeck leitet ihn an `link` weiter. */
export type LocalHost = { host: string; port: number; link: LocalLink };

/**
 * Woher eine Variable kommt: `env` des Workloads, eine ConfigMap, ein Secret, Angaben zum Pod
 * (`fieldRef`, `resourceFieldRef`), oder ocdeck legt sie an; `why` sagt dann wofür.
 */
export type LocalOrigin = { kind: 'workload' | 'pod' } | { kind: 'config_map' | 'secret'; name: string } | { kind: 'ocdeck'; why: string };

/** `pod_value`: der Wert im Pod, wenn ocdeck ihn für den Rechner angepasst hat. */
export type LocalVar = { name: string; value: string; origin: LocalOrigin; secret: boolean; changed: boolean; pod_value?: string };

/** Was ocdeck aus dem Pod nicht übernimmt. */
export type LocalSkipped = { name: string; reason: string };

/** Ein Hinweis; `about` ist eine Variable, eine Datei im Pod oder eine Quelle wie `ConfigMap app-env`. */
export type LocalNote = { about: string; text: string };

/** Ein gemerkter lokaler Start. `ports`: Ports der App im Pod, die lokal anders liegen. */
export type LocalSetup = WorkloadRef & {
  project: string;
  main_class: string;
  module: string;
  intercept: boolean;
  ports: Record<string, number>;
};

/** Ein Ordner auf dem Rechner; `short` zum Anzeigen, mit `~` für den Benutzerordner. */
export type Folder = { path: string; short: string };

/** Was ein lokaler Start übernähme. */
export type LocalPreview = {
  id: string;
  setup: LocalSetup | null;
  vars: LocalVar[];
  files: { pod_path: string; secret: boolean }[];
  /** `vars`: die Variablen, deren Adressen über den Forward gehen. */
  links: (LocalLink & { vars: string[] })[];
  hosts: LocalHost[];
  skipped: LocalSkipped[];
  notes: LocalNote[];
  /** Ports der App; `local` ist der Port auf dem Rechner. */
  ports: { port: number; name: string | null; local: number }[];
  redirected: LocalMark | null;
  debug: boolean;
  protected: boolean;
  /** Zuletzt in IntelliJ geöffnete Projekte. */
  projects: string[];
  env_file: string;
  /** Der Ordner des lokalen Starts. */
  dir: Folder;
  /** Darin die Kopien der Dateien aus dem Pod. */
  files_dir: Folder;
};

export type LocalProject = { main_class: string; module: string };

export type LocalSetupResult = { id: string; setup: LocalSetup; written: string[]; env_file: string; run_config: string };

/** Ein vorbereiteter lokaler Start in diesem ocdeck. */
export type LocalRun = WorkloadRef & {
  id: string;
  env_file: string;
  links: (LocalLink & { forward_id: string })[];
  hosts: LocalHost[];
  redirect: {
    phase: 'starting' | 'waiting' | 'active';
    /** [Port im Pod, Port auf dem Rechner] */
    ports: [number, number][];
    stopped_only: boolean;
    forward_id: string;
    /** Wer umgeleitet hat. */
    user: string;
    since_ms: number;
    app_seen_ms: number | null;
    served: number;
    gone_after_secs: number;
    /** Wechselt gerade zurück in den Cluster; bis die Pods bereit sind, kommt weiter alles an. */
    returning_ms: number | null;
  } | null;
};

/** Eine Debug-Sitzung: Forward zum Agenten, die IDE wartet auf `port`. */
export type DebugSession = WorkloadRef & {
  port: number;
  forward_id: string;
  /** `foreign`: Auf dem Port lauscht ein Programm, das kein Debugger ist. */
  ide: 'waiting' | 'connected' | 'foreign';
};

export type LoggerInfo = { name: string; configured: string | null; effective: string | null; group: boolean };

/** `exposed`: Die Freigabe von `/loggers` durch ocdeck gilt. */
export type LoggersReply =
  | { state: 'ready'; exposed: boolean; pods: number; levels: string[]; loggers: LoggerInfo[] }
  /** `outside`: Routes und Ingresses, über die eine Freigabe von außerhalb erreichbar wäre. */
  | { state: 'hidden'; exposed: boolean; outside: string[] }
  | { state: 'starting'; exposed: true }
  /** Nur nach einer Freigabe, damit sie sich trotzdem beenden lässt. */
  | { state: 'error'; exposed: true; message: string };

export type ConfigMapInfo = { name: string; data: Record<string, string> };
export type SecretInfo = { name: string; kind: string; keys: string[] };
export type SecretValue = { text: string | null; bytes: number };

export type LogLine = { pod: string; container: string; time: string | null; text: string };
export type LogMessage = ({ type: 'line' } & LogLine) | { type: 'end'; pod: string; error: string | null };

export type Favorite = { context: string; namespace: string };
export type Settings = { protected_contexts: string[]; favorites: Favorite[]; notifications: boolean; restore: boolean };

export type ServicePort = { name: string | null; port: number; target_port: string; protocol: string };
export type ServiceInfo = { name: string; kind: string; ports: ServicePort[] };
export type RouteInfo = { name: string; url: string; service: string | null };

export type Forward = {
  id: string;
  target: string;
  remote_port: number;
  local_port: number;
  property: string;
  /** Adresse außerhalb; dann nennt `target` den Pod, über den es läuft, und `remote_port` den Port an der Adresse. */
  host?: string;
};

export type Profile = {
  id: string;
  name: string;
  context: string;
  namespace: string;
  forwards: Forward[];
  /** Block für die application.properties; Platzhalter für Secrets und ConfigMaps stehen noch darin. */
  properties: string;
  /** Datei, in die der Block beim Start geschrieben wird (leer = keine). */
  properties_file: string;
  /** Enthält der Block Platzhalter, die erst der Cluster füllt? */
  needs_cluster: boolean;
};

/** Antwort auf das Starten eines Profils. */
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
  /** Der Pod, auf den gerade weitergeleitet wird. */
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
  /** Bei einem Verweis die Art seines Ziels; `broken`, wenn es das Ziel nicht gibt. */
  kind: FileKind;
  link: boolean;
  size: number | null;
  /** Sekunden seit 1970. */
  modified: number | null;
  /** Rechte wie bei `ls -l`, etwa `rw-r--r--`. */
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
