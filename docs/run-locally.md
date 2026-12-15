# Running a service locally

ocdeck runs a service on your machine with the same config as in the cluster. You start it with
Run or Debug in IntelliJ, and its addresses of other services point to forwards. If you want,
the cluster's requests for the service go to your machine too.

## What ocdeck takes over

Hover over the service in ocdeck and click the laptop icon. The dialog shows what ocdeck takes
over from the deployment.

- **Variables** from `env` and `envFrom`, with the values from ConfigMaps and Secrets and with
  `$(VAR)` resolved. Values from the pod (`fieldRef`, `resourceFieldRef`) come along too.
- **`-D` options** from `JAVA_TOOL_OPTIONS`, `JAVA_OPTS` and the container's command. Program
  arguments like `--spring.profiles.active=dev` go through `SPRING_APPLICATION_JSON`.
- **Files** from ConfigMap and Secret volumes, like `/config/application.yml`. ocdeck puts copies
  in its own folder, and paths to these files point to the copies. Spring loads a mounted
  `application.yml` that nothing refers to through `SPRING_CONFIG_ADDITIONAL_LOCATION`.
- **Addresses of other services** like `http://shipping-api/` or
  `redis.payments.svc.cluster.local:6379` become `localhost:<port>`, with a forward there. So does
  a pair like `DB_HOST=postgres` and `DB_PORT=5432`. Each service keeps its local port.
- **Kafka** keeps its names, also with TLS and client certificates (mTLS). See [Kafka](#kafka).
- **Your app's ports.** If 8080 or 8081 is in use on your machine, move them in the dialog.
  `SERVER_PORT` and `MANAGEMENT_SERVER_PORT` follow.

Some values stay as they are or are left out.

- If a value points to a file ocdeck doesn't have, ocdeck leaves the value out. This happens with
  a Secret you aren't allowed to read, for example. In an `application.yml` from the pod, ocdeck
  comments out the line. The config of your app then applies.
- Relative paths like `file:ssl/cert.p12` and resources like `classpath:/ssl/cert.p12` stay as
  they are.
- Options that are only right inside the pod (`-Duser.dir`, `-Duser.home`, `-Djava.io.tmpdir`)
  aren't taken over.

![Run locally](screenshots/run-locally.png)

At first the dialog shows only counts. Click one to see the details. The variables are grouped
by where they come from (deployment, ConfigMap, Secret, pod), and you can filter and copy them.
Values from Secrets stay hidden, also where they show up inside another variable. When ocdeck
changed a value, the changed part is marked, and the value in the pod is below it. What ocdeck
doesn't take over is at the end, with the reason. The ⓘ icons explain more.

![Variables by source, changed ones with the value in the pod](screenshots/run-locally-variables.png)

## Set it up in IntelliJ

Pick the folder of your IntelliJ project (the dialog suggests the ones you opened last) and click
**Set up in IntelliJ**. ocdeck finds the class with `@SpringBootApplication` and the Maven
module. It writes two run configurations to `.run/`.

- **`checkout-api (ocdeck)`** starts the main class with the variables from an env file. Pick
  this one in IntelliJ, then click Run or Debug.
- **`ocdeck: prepare checkout-api`** runs before it by itself. It calls `ocdeck local
  checkout-api`, which gets fresh values from the cluster, opens the forwards and redirects if you
  chose that. If ocdeck isn't running, it starts ocdeck in the background. If something fails,
  IntelliJ doesn't start the app and shows the message.

The env file lives in ocdeck's folder under `local/`. Only you can read it, because it holds
values from Secrets. The run configurations hold no values, but they hold paths on your machine,
so ocdeck adds them to `.git/info/exclude`. IntelliJ reads env files from version 2023.3 on. If
IntelliJ doesn't show the new configuration right away, use File › Reload All from Disk.

## Kafka

After the first contact, Kafka tells the client its brokers by their names in the cluster
(`kafka-0.kafka-brokers.ns.svc:9093`), and the client connects to them directly. So rewriting the
address to `localhost` doesn't help. With TLS it fails even earlier, at the certificate check
(`No subject alternative DNS name matching localhost`). Turning that check off
(`ssl.endpoint.identification.algorithm=`) gets the first contact through, but then the client
gets stuck on the broker names.

That is why ocdeck keeps the names.

```
App: kafka-bootstrap.ns.svc:9093 → (agent: name → 127.x.y.z) → ocdeck → forward → Service
App: kafka-0.kafka-brokers.ns.svc:9093 → (agent) → ocdeck → forward → pod kafka-0
```

- An address belongs to Kafka when its variable or property says so (`…KAFKA…`,
  `bootstrap-servers`, `brokers`) or its Service does. The brokers are the pods behind the
  Service that have names of their own (a StatefulSet with a headless Service, like with Strimzi
  and AMQ Streams).
- A small Java agent (`agent/`, loaded through `JAVA_TOOL_OPTIONS`) makes the JVM of your app
  point exactly these names to ocdeck. It resolves all other names as usual. It works with Java 8
  up to 21 and newer, and from Java 18 on it uses the official interface for this.
- ocdeck accepts connections on the broker port and passes each one on to the forward unchanged.
  TLS stays end to end. The certificate gets checked like in the cluster, and the keystore and
  truststore come from the Secret.
- On Linux and Windows, each target gets its own address in `127.0.0.0/8`. Without extra setup,
  macOS only knows `127.0.0.1`, so there ocdeck tells the targets apart by the name in the TLS
  handshake (SNI). Kafka without TLS and with several brokers doesn't work on macOS for this
  reason.
- The broker port (like 9093) has to be free on your machine. If a local Kafka already runs
  there, ocdeck tells you before the start.

## Redirect cluster traffic to your machine

With **Redirect cluster traffic to me**, all requests to the service go to the app on your
machine. Other services, routes and users keep calling `checkout-api` and end up at your
app. This way you can reproduce a bug that only shows up when the services work together, with
breakpoints and hot swap.

```
other pod → Service checkout-api → relay in the pod ⇢ oc port-forward ⇢ ocdeck → localhost:8080
```

- Instead of the app, a small relay from ocdeck (`relay/OcdeckRelay.java`) runs in the pod, with
  the image, labels and ports of the service. It gets into the pod through a ConfigMap and runs
  with the Java from the image, so no other image is needed.
- The relay hands each connection to ocdeck through `oc port-forward`, and ocdeck passes it on to
  your app. The relay's end of the tunnel listens on the pod's 127.0.0.1 only.
- The pod is ready only when your app answers. Until then the old pod serves the requests, so the
  switch has no gap.
- The liveness and startup probes come out, so a breakpoint doesn't cause a restart. One pod
  runs.
- If the service has no ports (a queue consumer, for example), ocdeck only stops its pods. Then
  your app alone works through the queue.

![Cluster traffic goes to the app on your machine](screenshots/run-locally-redirected.png)

**Back to the cluster** below the service ends the redirect. ocdeck also brings the service back
by itself when your app doesn't answer for 10 minutes and when ocdeck quits, because otherwise
nobody in the namespace could reach the service. If bringing it back fails (because your login
expired, for example), ocdeck tells you and keeps trying. The tunnel stays up until the app's pods
are ready again and the relay's pod is gone.

ocdeck keeps the previous state in the annotation `ocdeck/local-before`, together with your
name. Everyone with ocdeck sees "Running on …'s machine" at the service and can bring it back
with **Bring back** as well.

A redirect changes the service for everyone in the namespace. Only do it in dev environments,
and tell your team. In read-only mode you can run locally, but you can't redirect.

## Limits

- ocdeck doesn't know variables from the image itself (`ENV` in the Dockerfile).
- The env file can't hold values with several lines.
- An address only gets rewritten when it clearly points to a Service (with `http://`, a port or a
  namespace). With HTTPS, the certificate doesn't match `localhost`.
- The run configuration needs a shell (macOS, Linux).
- The relay needs Java in the image. If there is none, ocdeck brings the service back right away
  and tells you.
- A HorizontalPodAutoscaler or a GitOps tool like Argo CD can undo the change to the deployment.
- Only TCP gets forwarded.
