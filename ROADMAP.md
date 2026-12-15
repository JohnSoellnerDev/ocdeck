# Ideas for later

Everything here works with `oc` alone. The effort is a rough guess of small, medium or large.

## Troubleshooting

- **A shell in a pod that crashes right away.** `oc debug deployment/x` starts a copy that waits
  instead of starting the app. Small.
- **Thread and heap dumps with one click.** Run `oc exec -- jcmd 1 Thread.print` or
  `GC.heap_dump`, then `oc cp` the result to your machine. Small, if `jcmd` is in the image.
- **Does the pod reach X?** Check DNS, TCP and HTTP from inside the pod. `src/forward/supervisor/outside.rs`
  already uses the tools for this. Small.

## Local development

- **Live sync.** `oc rsync --watch ./target pod:/deployments`. Small, and it only helps with hot
  reload.
- **Local code in the dev namespace.** `oc start-build bc/x --from-dir=. --follow`, then a
  rollout. Medium, and only with BuildConfigs.

## Deploying and versions

- **Rollout history with a way back.** `oc rollout history` and `oc rollout undo --to-revision`.
  Small to medium.
- **Promotion with one click.** In the comparison, bring SIT to the state of DEV with `oc tag` or
  `oc set image`, with a preview. Medium.
- **What changed since yesterday?** Regular snapshots (`oc get -o yaml`) as a timeline with a
  diff. Medium.
- **An environment for each feature branch.** `oc new-project`, copy the deployments from dev,
  use a separate image, and remove it all after the merge. Large.

## Overview

- **CPU and memory per pod.** `oc adm top pods` as a small chart, with a warning before the limit.
  Needs the metrics API.
- **Routes as links**, with the expiry date of the TLS certificate. Small.
- **CronJobs.** Last run, logs and "run now" (`oc create job --from=cronjob/x`). Small.
- **What am I allowed to do here?** `oc auth can-i --list`, and gray out buttons that would fail.
  Small.
- **Login expires soon.** Read `oc get useroauthaccesstokens` and warn before it happens. Small,
  OpenShift only.

## Logs

- **Follow one request through all services.** Recognize JSON logs, and a click on a `traceId`
  shows the lines of all pods for it. Medium.
- **Log watcher.** A notification when a pattern shows up. Small.

## Config

- **Edit a ConfigMap with a diff**, then restart the deployments that use it. Medium.

## Tools

- **ocdeck as an MCP server.** AI agents read logs, pod states and events through ocdeck, with
  read-only mode and the command history. Medium.
- **`ocdeck up` waits for health.** Wait until `/actuator/health` reports `UP`, not only until the
  forward is up. Small.
