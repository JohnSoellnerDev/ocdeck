# Command line

| Command | What it does |
| --- | --- |
| `ocdeck` | Starts ocdeck and opens the UI. |
| `ocdeck up <profile>` | Starts the profile and waits until all forwards are up. |
| `ocdeck down <profile>` | Stops the profile. |
| `ocdeck status` | Shows the profiles and their forwards. |
| `ocdeck local <name>` | Prepares a local run. It writes the env file, opens the forwards and redirects if you chose that. IntelliJ runs it before the start. |
| `ocdeck local <name> --stop` | Ends the local run and brings a redirected service back to the cluster. |
| `ocdeck open` | Opens the UI of the running ocdeck. |
| `ocdeck quit` | Quits the running ocdeck and stops its forwards. |

`ocdeck up` fails if not all forwards come up or the properties file can't be written. It waits
60 seconds at most, and `--timeout` changes that. If `up` or `local` started ocdeck in the
background, it keeps running until you call `ocdeck quit`.

## Options

| Option | Meaning |
| --- | --- |
| `--port N` | Port of the UI. The default is 4780, and `0` picks a free one. |
| `--no-open` | Doesn't open the browser and only prints the link. |
| `--oc PATH` | Uses another `oc`. |
| `--config-dir DIR` | Where profiles and settings are kept. The default is the folder `ocdeck` in your system's config folder. |

The environment variables `OCDECK_PORT`, `OCDECK_OC` and `OCDECK_CONFIG_DIR` work in place of
the options.

## After an update

After an update, `ocdeck up` and `ocdeck local` refuse to work with an ocdeck of the old version
that is still running. Quit it with `ocdeck quit`, and the next command starts the new version.
`status`, `down`, `local <name> --stop` and `open` keep talking to the old one, and `ocdeck`
without a command opens its UI.
