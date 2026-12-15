# Port forwards and profiles

A profile groups the forwards that your local app or your tests need. Each forward has its own
switch.

![A running profile with two forwards](screenshots/profile.png)

## Create a profile

1. In a namespace, open the **Services** tab.
2. Click a port of a service, for example `8080`. ocdeck creates a profile, or adds to the one
   you have, and suggests a free local port.
3. If you need one, add a property line like `payment.api.url=http://localhost:{port}`.
4. Save and click **Start**.

The dot in front of a forward shows whether it is up. A forward is bound to a pod. When the pod
ends or gets replaced, the forward moves to another pod right away. If a local port is in use,
ocdeck names the program that holds it.

When ocdeck starts, it starts the forwards that were on last time. You can turn this off with
**Resume on start** in the settings.

## Properties for your tests

Below the forwards is a block for your `application.properties`, with the real local ports.
**Copy** puts it on the clipboard.

Each forward can add one line to this block. These placeholders work in it.

| Placeholder | becomes |
| --- | --- |
| `{port}` | the local port of the forward |
| `{secret:name/key}` | the value from a Secret in the profile's namespace |
| `{configmap:name/key}` | the value from a ConfigMap |

If you enter a properties file in the profile, ocdeck writes the block there each time the
profile starts. The path is absolute (`/…`, on Windows `C:\…`) or starts with `~/` for your home
folder. ocdeck only replaces a file that it wrote itself, which it knows by the first line
`# ocdeck:`. This way it can't overwrite your own `application.properties` by mistake. If the
block holds values from Secrets, only you can read the file. Use a file of its own like
`application-local.properties` and keep it out of your repository.

## Start a profile from your IDE or a script

```sh
ocdeck up "My profile"
```

`up` starts the profile and returns once all forwards are up. If no ocdeck runs yet, it starts
one in the background. In IntelliJ, add this to the run configuration of your test under
**Before launch** as an **External tool**. The program is the path to `ocdeck`, and the arguments
are `up "My profile"`. Your test then starts only once the forwards are up.

`ocdeck up` fails if a forward doesn't come up or the properties file can't be written. The
other commands are in [Command line](cli.md).

## Addresses outside the cluster

Some systems can only be reached from the cluster and not from your machine, like a database in
a private network or an external API. For these, the profile editor has the button
**External address**. You enter the address and port and the pod that the connection goes
through (`deploy/…`, `svc/…` or `pod/…`). On your machine it looks like any other forward, with
`localhost:PORT` and `{port}` in the property.

How the connection runs depends on what the pod has.

| In the pod | How it works |
| --- | --- |
| `socat` | ocdeck starts `socat TCP-LISTEN:…,bind=127.0.0.1,fork TCP:ADDRESS:PORT` in the pod and forwards to it with `oc port-forward`. Two processes serve any number of connections. |
| `bash` without `socat` | ocdeck listens on the local port itself and starts one `oc exec` per connection, which connects through `/dev/tcp` in the pod. |
| only `nc` | Like with `bash`, through `nc ADDRESS PORT`. |

With `socat` and `bash`, ocdeck checks at the start whether the address answers from the pod. If
it doesn't, ocdeck tells you why. The listener in the pod only listens on the pod's 127.0.0.1.
It ends as soon as ocdeck stops the forward or quits. When the pod gets replaced, the forward
moves to the new one. Read-only mode allows these forwards, because they change nothing in the
cluster.

## Share a profile

In a profile's menu (the three dots at the top right), **Share** copies a line that starts with
`ocdeck-profile:`. Send it in a chat. **Save as file** saves the same thing as a file, for an
email for example.

To import it, click **Import profile** next to **Profiles** in the sidebar. Paste the line or
pick the file. ocdeck opens the profile in the editor and saves it only when you click **Save**.

A shared profile holds its name, its namespace, its forwards with their property lines and the
address of the cluster. It leaves out these things.

- **Your context name**, because it contains your user name. ocdeck picks the receiver's context
  for the same cluster address. If there is none, ocdeck shows the address for `oc login`.
- **The properties file.** It is a path on your machine. The receiver enters their own.
- **Values from Secrets.** Placeholders like `{secret:name/key}` stay placeholders. ocdeck reads
  the values on the receiver's side, from the cluster and with the receiver's permissions.

## Limits

- External addresses need `socat`, `bash` or `nc` in the pod. IPv6 addresses don't work.
  Without `socat`, each new connection costs one `oc exec` call, which is noticeably slower with
  many short connections.
- With HTTPS, the certificate of the other side doesn't match `localhost`. Your client has to
  resolve the host name to 127.0.0.1, or your test profile has to relax the check.
