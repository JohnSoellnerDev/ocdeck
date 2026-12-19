# Debugging in the pod

One click restarts a service with the JVM's debug agent. The JVM waits for IntelliJ, and ocdeck
connects the two, again after every restart of the pod. Breakpoints stop in the code that runs
in the cluster, startup code included. The logs run alongside.

## Set up IntelliJ

IntelliJ waits and ocdeck connects. Set this up once per project.

1. Run › Edit Configurations › + › Remote JVM Debug.
2. Set the debugger mode to **Listen to remote JVM**, the port to `5005`, and turn on
   **Auto restart**.
3. Start it with the bug icon. IntelliJ now waits for the JVM.

## Start debugging

In ocdeck, hover over the Java service, click the bug icon and confirm **Restart with debugger?**.
Debugging starts at the first line, like it does locally.

- The pod restarts. The JVM stops before the first line and waits for IntelliJ.
- ocdeck shows the logs of the service with "Waiting for IntelliJ on port 5005" above them.
- Once ocdeck has connected IntelliJ to the JVM, the app starts. ocdeck shows "Debugger
  connected", and the startup appears in the logs. Breakpoints in startup code work too.
- When the pod restarts, ocdeck connects again by itself.

![Debugger on a service](screenshots/debugger.png)

Set breakpoints as usual by clicking next to the line number. To reach code that doesn't run at
startup, send the service a request, for example through a forward. The code in IntelliJ has to
match the code in the pod. Otherwise breakpoints stop at the wrong line.

Each service keeps its port. The first one gets 5005, the next 5006 and so on. The line below the
service shows the port, and IntelliJ needs one configuration per port. If a program other than a
debugger listens on the port, the line says so.

## What ocdeck changes

For the session, ocdeck changes the deployment in one step.

- `JAVA_TOOL_OPTIONS` gets the JVM's debug agent with `suspend=y`.
- The liveness and startup probes come out. Otherwise OpenShift would restart the pod while the
  JVM waits or stands at a breakpoint. The readiness probe stays, so the old pod serves the
  requests until the new one runs.
- One pod runs. Each additional pod would wait for its own debugger.

ocdeck keeps the previous state in the annotation `ocdeck/debug-before`. **Stop** restores it,
and the pods restart once more. Until then everything stays as it is, even when ocdeck quits. In
read-only mode, **Disconnect** only ends the connection.

The agent in the pod listens on 127.0.0.1 only. Other pods can't reach it. Only `oc
port-forward` (for anyone with the `pods/portforward` permission) and containers in the same pod
can. Whoever connects can run any code in the JVM. Only debug in dev environments.

## Limits

- The IDE has to wait for ocdeck (**Listen to remote JVM**). IntelliJ and Eclipse can do that.
  An IDE that only connects by itself can't.
- ocdeck uses the first container in the pod template.
- If `JAVA_TOOL_OPTIONS` is set somewhere other than `env` (a ConfigMap, a Secret, `envFrom`,
  the image), ocdeck leaves it alone, so that nothing gets hidden. It checks the image with
  `printenv` in the running pod. Without `printenv`, a value from the image goes unnoticed.
- If the container starts several JVMs, every JVM after the first fails because port 5005 is in use.
- If a HorizontalPodAutoscaler raises the number of pods again, each additional pod waits for a
  debugger.
