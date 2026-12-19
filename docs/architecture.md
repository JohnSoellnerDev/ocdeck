# Architecture

ocdeck is one Rust program that runs on the developer's machine. It starts `oc` for everything
that touches the cluster and serves a web UI on 127.0.0.1. This page shows how the parts fit
together and how the larger features work. The [module map](#module-map) at the end says where
each part lives in the code.

## Overview

```mermaid
flowchart LR
  subgraph machine["Your machine"]
    browser["UI in the browser<br/>(Svelte, ui/)"]
    cli["Command line<br/>ocdeck up, local, status"]
    desktop["Desktop window<br/>(Tauri, app/)"]
    subgraph core["ocdeck core (src/)"]
      api["Local API<br/>127.0.0.1 with token"]
      state["Running ocdeck<br/>profiles, forwards,<br/>debug sessions, local runs"]
      runner["oc runner<br/>and command log"]
    end
    disk[("Config folder<br/>profiles, settings,<br/>runtime.json, env files")]
    ide["IntelliJ"]
    localapp["Your app,<br/>run locally"]
  end
  cluster[("OpenShift or<br/>Kubernetes cluster")]

  browser -- "HTTP, events,<br/>terminal" --> api
  cli -- "finds it through<br/>runtime.json" --> api
  desktop -- "same API" --> api
  api --> state
  state --> runner
  state <--> disk
  runner -- "oc get, exec, logs,<br/>port-forward, patch" --> cluster
  ide -- "debugger" --> state
  localapp -- "forwards" --> state
```

- **ocdeck never logs in by itself** and reads no tokens. Every access to the cluster is an `oc`
  process with the user's kubeconfig. Each one lands in the command log, which the UI shows.
- **The API listens on 127.0.0.1 only** and wants the start token in the header
  `x-ocdeck-token`. A foreign web page in the browser can't set that header, so it can't make
  ocdeck run commands. The terminal runs over a WebSocket, which can't carry the header. It gets
  the token as a parameter, and the server checks the origin. Downloads use a link with a ticket
  that works once.
- **The command line and the desktop window are clients of the same API.** At start, ocdeck writes
  its port, token and version to `runtime.json` in the config folder, readable only by the user.
  `ocdeck up` and `ocdeck local` start an ocdeck in the background if none runs. The desktop
  window starts the core in its own process or attaches to a running one.
- **The core pushes changes to the UI** as server-sent events on `/api/events`. There are events
  for commands, forward states, profiles, settings, debug sessions, local runs and notices. If the
  UI falls behind, it gets a resync event and reloads everything.

## Port forwards

Each forward has its own supervisor. It doesn't hand a Service to `oc port-forward` and hope for
the best. It picks one ready pod behind the target, forwards to exactly that pod and watches it.
When the pod ends, the supervisor moves the forward to another pod right away, before anyone
notices a failed request.

```mermaid
stateDiagram-v2
  [*] --> PickPod
  PickPod --> Forwarding: a pod is ready
  PickPod --> WaitForPod: no pod is ready
  WaitForPod --> PickPod: check again
  Forwarding --> PickPod: the pod ends or is replaced
  Forwarding --> Retry: oc port-forward exits
  Retry --> PickPod: after a pause
  PickPod --> PortBusy: local port in use
  PortBusy --> PickPod: port is free again
  PickPod --> Failed: an error only the user can fix
  Forwarding --> [*]: stopped
  Failed --> [*]
```

- **Forwarding** means one `oc port-forward pod/NAME LOCAL:REMOTE` process plus one watcher
  (`oc get --watch`) on that pod. The watcher reports as soon as the pod is terminating.
- **A Service as target** only serves to find its pods. ocdeck maps the Service port to the
  container port and forwards to the pod directly.
- **Every forward belongs to an owner**, which is a profile, a debug session or a local run.
  Only profile forwards are remembered for the next start.
- **The properties block** of a profile is built from the forwards' local ports. Placeholders for
  Secrets and ConfigMaps get filled in through `oc` each time ocdeck builds the block.

### Addresses outside the cluster

Some systems can only be reached from the cluster. For these, the connection goes through a pod.
How depends on the tools the pod has.

```mermaid
flowchart LR
  subgraph withsocat["Pod has socat"]
    direction LR
    t1["Your test"] --> l1["localhost:PORT"]
    l1 -- "oc port-forward" --> s1["socat in the pod<br/>on 127.0.0.1"]
    s1 --> x1["External address"]
  end
  subgraph withoutsocat["Pod has only bash or nc"]
    direction LR
    t2["Your test"] --> l2["ocdeck listens<br/>on localhost:PORT"]
    l2 -- "one oc exec<br/>per connection" --> s2["bash /dev/tcp<br/>or nc in the pod"]
    s2 --> x2["External address"]
  end
```

The address goes into the commands for the pod, so ocdeck checks it before every attempt.

## Changing a workload and bringing it back

Three features change a workload in the cluster. Debugging, redirecting traffic and exposing
`/actuator/loggers` all work the same way, and `src/rework.rs` holds what they share.

```mermaid
sequenceDiagram
  participant ocdeck
  participant D as Deployment
  ocdeck->>D: read the current state
  ocdeck->>D: one patch with the change<br/>and the old state as annotation
  Note over D: pods restart once
  Note over ocdeck,D: later, possibly from another ocdeck
  ocdeck->>D: read the annotation
  ocdeck->>D: one patch that restores the old state<br/>and removes the annotation
  Note over D: pods restart once more
```

- **One patch per step.** The change and the record of the old state go into the same strategic
  merge patch, so the workload never has the change without the record.
- **The record lives in the cluster**, in the annotations `ocdeck/debug-before`,
  `ocdeck/local-before` and `ocdeck/exposure-before`. So the way back works after ocdeck
  restarted, from someone else's ocdeck, and when someone changed the workload in the meantime.

## Debugging in the pod

The JVM's debug agent listens in the pod on 127.0.0.1 only, and IntelliJ waits on the
developer's machine. ocdeck connects the two.

```mermaid
sequenceDiagram
  participant IDE as IntelliJ
  participant ocdeck
  participant D as Deployment
  participant JVM as JVM in the pod
  IDE->>IDE: listen on localhost:5005
  ocdeck->>D: patch with the debug agent in JAVA_TOOL_OPTIONS,<br/>suspend=y, no liveness or startup probe, one pod
  D->>JVM: restart
  JVM->>JVM: agent listens on 127.0.0.1:5005<br/>and holds the app before the first line
  ocdeck->>JVM: oc port-forward to port 5005
  ocdeck->>IDE: connect to localhost:5005
  ocdeck->>ocdeck: pass bytes between the two
  IDE->>JVM: debugger handshake, breakpoints, resume
  Note over JVM: the app starts
  Note over ocdeck,JVM: after a pod restart, ocdeck connects again by itself
```

- **ocdeck checks the greeting.** A debugger starts with a fixed handshake. If something else
  listens on the IDE port, ocdeck says so instead of passing bytes to it.
- **Each service keeps its IDE port.** The first gets 5005, the next 5006, and the ports are kept
  in the settings.

## Running a service locally

A local run has two halves. Setting it up happens once in the UI. Preparing it happens before
every start, as a step that IntelliJ runs.

```mermaid
sequenceDiagram
  participant UI
  participant ocdeck
  participant C as Cluster
  participant IDE as IntelliJ
  UI->>ocdeck: set up a local run for a service
  ocdeck->>C: read the Deployment, ConfigMaps, Secrets, Services
  ocdeck->>ocdeck: build the plan with variables, -D options,<br/>files and addresses to rewrite
  ocdeck->>IDE: write two run configurations to .run/
  Note over IDE: later, the developer clicks Run or Debug
  IDE->>IDE: build the project
  IDE->>ocdeck: ocdeck local ID (the prepare configuration)
  ocdeck->>C: read the values again
  ocdeck->>ocdeck: write the env file and copies of mounted files
  ocdeck->>C: open forwards to the other services
  opt redirect is on
    ocdeck->>C: start the redirect
  end
  ocdeck-->>IDE: exit code 0
  IDE->>IDE: start the main class with the env file
```

- **The plan** comes from `src/local/`. It resolves `env` and `envFrom`, reads `-D` options and
  Spring arguments, copies files from ConfigMap and Secret volumes, and rewrites addresses of
  other services to `localhost` with a forward.
- **The env file** lives in ocdeck's config folder under `local/`, readable only by the user,
  because it holds values from Secrets. The run configurations hold no values.
- **If preparing fails**, `ocdeck local` exits with an error, and IntelliJ doesn't start the app.

### Kafka

Kafka clients connect to the brokers by the names the cluster gives them, so ocdeck can't rewrite
those addresses. Instead, a small Java agent changes how the app's JVM resolves exactly these
names.

```mermaid
flowchart LR
  app["Your app's JVM<br/>with agent/OcdeckHosts"]
  hosts["hosts file<br/>written by ocdeck"]
  listen["ocdeck listens on<br/>127.x.y.z:9093"]
  fwd["forward"]
  broker["pod kafka-0<br/>in the cluster"]
  app -- "reads" --> hosts
  app -- "kafka-0.kafka-brokers.ns.svc:9093<br/>resolves to 127.x.y.z" --> listen
  listen -- "bytes unchanged,<br/>TLS end to end" --> fwd
  fwd -- "oc port-forward" --> broker
```

- **Every target gets its own loopback address** under 127.0.0.0/8, so several brokers can use
  the same port. macOS only has 127.0.0.1 without extra setup. There all targets share it, and
  ocdeck picks the target by the name in the TLS handshake (SNI).
- **The agent only answers for the names ocdeck listed.** All other names resolve as usual.

### Redirecting cluster traffic

For a redirect, the service's pod runs ocdeck's relay instead of the app. Everything that calls the
service reaches the relay, and the relay hands each connection through a tunnel to the app on the
developer's machine.

```mermaid
flowchart LR
  other["Other pods,<br/>routes"] --> svc["Service<br/>checkout-api"]
  subgraph pod["Pod with the same image, labels and ports"]
    relay["Relay<br/>relay/OcdeckRelay.java<br/>listens on the app ports"]
    tunnelport["Tunnel port<br/>on 127.0.0.1"]
    relay --- tunnelport
  end
  svc --> relay
  subgraph machine["Developer's machine"]
    deck["ocdeck<br/>src/takeover/tunnel.rs"]
    app["Your app<br/>localhost:8080"]
  end
  deck -- "oc port-forward,<br/>a few waiting connections" --> tunnelport
  deck --> app
```

- **The relay is a single Java class** that comes into the pod through a ConfigMap and runs with
  the Java from the image. No other image is needed.
- **The tunnel protocol is small.** ocdeck keeps a few connections to the tunnel port open. On a
  waiting connection, the relay sends one byte for a sign of life, a new connection to a port, or a
  question whether the app is reachable. ocdeck answers with one byte for yes or no. After a yes,
  the data flows in both directions.
- **Readiness follows your app.** The pod's readiness probe asks the relay, which asks ocdeck
  whether your app answers. Until then the old pod keeps serving, so the switch has no gap.
- **ocdeck brings the service back by itself** when your app doesn't answer for ten minutes,
  when the relay doesn't start, and when ocdeck quits.

## Module map

### Talking to the cluster

- `src/oc.rs` starts `oc` and keeps the command log. `src/error.rs` is the error type. Its kind
  tells the UI what to do (log in again, for example) and sets the HTTP status.
- `src/kube/` gets Kubernetes objects through `oc` and reads their JSON (`mod.rs`). `names.rs`
  checks names and builds the `oc` arguments for workloads and containers. Everything else builds
  on these two.
- `src/cluster/` turns that into what the UI shows. `mod.rs` has login, contexts, namespaces and
  workloads, `pods.rs` the pods, `network.rs` Services and routes, and `config.rs` ConfigMaps and
  Secrets. `diagnose.rs` says why a pod doesn't run.

### Profiles and forwards

- `src/profiles.rs` stores and checks the profiles, and `src/settings.rs` the settings.
  `src/disk.rs` writes files so that a half-written one never stays behind.
- `src/forward/` manages the forwards. `supervisor/` is the supervisor of each forward, and
  `supervisor/outside.rs` the way through a pod to addresses outside the cluster.
  `src/ports.rs` finds free local ports and tells who holds one that is in use.
- `src/props.rs` fills in the placeholders and writes the properties file.

### Pods

- `src/logs.rs` streams logs and `src/shell.rs` runs the terminal.
- `src/files.rs` reads and writes the files in a container.

### Java and Spring Boot

- `src/rework.rs` is what debugging, redirecting and exposing `/loggers` share (see
  [Changing a workload](#changing-a-workload-and-bringing-it-back)).
- `src/debug/` turns on the debug agent (`mod.rs`) and connects the waiting IDE to it
  (`session.rs`).
- `src/actuator.rs` reads and sets log levels through Spring Boot Actuator and exposes `/loggers`.
  `src/http.rs` is the small HTTP client for that and for talking to the running ocdeck.
- `src/local/` builds the plan for a local run. It covers variables and files from the pod
  (`pod.rs`), JVM options and Spring arguments (`jvm.rs`), addresses of other services
  (`addresses.rs`) and paths (`paths.rs`). `src/intellij.rs` writes the run configurations.
  `src/localrun/` sets up local runs (`setup.rs`) and keeps them going (`mod.rs`).
- `src/takeover/` redirects the cluster's requests. `mod.rs` builds the patch, `live.rs` runs a
  redirect and brings it back, and `tunnel.rs` is the relay's other end. `relay/` holds the relay.
- `src/hosts.rs` makes Kafka in the cluster reachable, and `agent/` holds the Java agent for it.

The relay and the agent are committed as compiled classes. [CONTRIBUTING.md](../CONTRIBUTING.md)
says how to rebuild them.

### The running program

- `src/watch.rs` and `src/notify.rs` find problems in the background and notify the user.
  `src/events.rs` holds the events sent to the UI.
- `src/server/` is the local API. `mod.rs` holds the routes, the access check and the two
  endpoints that check access themselves (terminal and downloads). `scope.rs` checks what a
  request refers to before any of it goes to `oc`. The other files are the handlers, one per area.
- `src/app.rs` is the running ocdeck, with what the API and the background tasks share.
  `src/lib.rs` wires everything together.
- `src/runtime.rs` and `src/main.rs` are the command line.
- `ui/` is the UI. Its build gets embedded into the program.
- `app/` is the desktop window.

### Checks

- `dev/check.sh` runs every check, for the Git hooks in `.githooks/`, the Claude Code hooks in
  `dev/hooks/` and CI. [CONTRIBUTING.md](../CONTRIBUTING.md#checks) lists its steps.
- `src/fuzz.rs` holds what the fuzz targets in `fuzz/` call. `src/strategies.rs` holds the inputs
  the property tests draw from.
- `tests/unit/` and `tests/property/` mirror the Rust module folders. For example,
  `tests/unit/local/jvm.tests.rs` and `tests/property/local/jvm.proptests.rs` belong to
  `src/local/jvm.rs`. Each source file loads its test modules with `#[cfg(test)]` and `#[path]`
  so they can call private functions.
- The scripts in `tests/` run integration tests. `tests/fixtures/` holds data from past releases.
