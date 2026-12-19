# ocdeck

ocdeck is a local UI for `oc`, the OpenShift command line tool. It shows the namespaces, pods,
logs and config of a cluster and lets you look at the files inside a pod. It also saves port
forwards as profiles, so your local tests can reach the services in the cluster.

ocdeck never logs in by itself. It calls the `oc` you are logged in with and shows every command
it runs. It runs only on your machine.

![Pods of a namespace, grouped by service](docs/screenshots/pods.png)

## What it does

- **Port forwards as profiles.** A profile groups the forwards your app or your tests need, and
  you can switch each one on and off. When a pod goes away, its forward moves to another pod. A
  forward can also reach an address that only the cluster can reach.
  [More](docs/port-forwards.md)
- **A view of your cluster.** Pods grouped by service, live logs of several pods, a terminal, a
  file browser, ConfigMaps and Secrets. When a pod doesn't run, ocdeck tells you why in one
  sentence. [More](docs/cluster.md)
- **Log levels at runtime.** Turn on DEBUG for a package in all pods of a Spring Boot service,
  without a restart. [More](docs/log-levels.md)
- **Debugging in the pod.** One click restarts a service with the debug agent, and ocdeck
  connects IntelliJ to it. Breakpoints work from the first line of startup code.
  [More](docs/debugging.md)
- **Run a service locally with the cluster's config.** ocdeck reads a deployment's config and
  creates an IntelliJ run configuration from it. If you want, the cluster's requests for that
  service go to your machine. [More](docs/run-locally.md)

## Install

You need `oc` on your PATH and a login to your cluster (`oc login`). A plain Kubernetes cluster
works too, as long as `oc` can talk to it.

The recommended way is to build ocdeck with cargo. This also works on machines that block
unsigned downloads. You need Rust from [rustup](https://rustup.rs), and on Windows the
Visual Studio Build Tools.

```sh
cargo install --git https://github.com/JohnSoellnerDev/ocdeck --locked ocdeck
```

[Install](docs/install.md) has the prebuilt binaries, updates and building from source.

## Quick start

Log in as usual and start ocdeck.

```sh
oc login --web --server=https://api.my-cluster.example:6443
ocdeck
```

ocdeck opens its UI in your browser. The link holds a token that is new on every start, and
ocdeck answers no request without it. If you close the tab, `ocdeck open` brings it back.

1. Pick your cluster at the top left. A green dot means your login is valid.
2. Click **Cluster** at the bottom left and pick a namespace.
3. Open the **Services** tab and click a port of a service, for example `8080`. ocdeck puts a
   forward into a profile and suggests a free local port.
4. Save the profile and click **Start**.

To start the profile from a script or your IDE, run `ocdeck up "My profile"`. It returns once
all forwards are up.

## Documentation

- [Install](docs/install.md)
- [Port forwards and profiles](docs/port-forwards.md)
- [Working with a cluster](docs/cluster.md)
- [Log levels at runtime](docs/log-levels.md)
- [Debugging in the pod](docs/debugging.md)
- [Running a service locally](docs/run-locally.md)
- [Command line](docs/cli.md)
- [Changelog](CHANGELOG.md)
- [Security](SECURITY.md)
- [Contributing](CONTRIBUTING.md)
- [Roadmap](ROADMAP.md)

## What leaves your machine

ocdeck itself opens no connection to the outside. It has no update check and no telemetry, and
it loads no fonts or scripts from elsewhere. The UI and all forwards listen on 127.0.0.1 only.
Only your `oc` talks to the cluster, with the target from your kubeconfig. The **Log in** button
and links to routes open your browser on addresses of the cluster. The tests check all of this.

## Known limits

- When you quit ocdeck (Ctrl+C, closing the terminal, `ocdeck quit`), it stops its forwards. If
  it gets killed hard (`kill -9`), its `oc port-forward` processes stay and keep their ports.
  ocdeck then shows at the forward which process holds the port.
- On macOS, notifications come through `osascript` and show up under the name of Script Editor.
  Linux needs `notify-send`. On Windows they come through PowerShell and show up as "Windows
  PowerShell". Where PowerShell is blocked, there are none.
- The Windows build is built and tested automatically, but it has seen little daily use yet. The
  terminal, notifications and the note about ports in use work differently there (ConPTY,
  PowerShell, `netstat`). Feedback helps.
- **Log in** runs `oc login --web`, which needs `oc` 4.14 or newer.

Each page of the documentation lists the limits of its feature.

## License

© 2026 John Söllner. ocdeck is under the MIT license. See [LICENSE](LICENSE).
