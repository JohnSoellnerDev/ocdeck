# ocdeck

Lokale Oberfläche für `oc`: Namespaces und Pods durchsehen und Port-Forwards als
gespeicherte Profile starten, damit lokale Integrationstests an Dienste im Cluster
kommen.

ocdeck meldet sich nie selbst an. Es ruft das `oc` auf, mit dem du angemeldet bist,
und zeigt jeden ausgeführten Befehl an.

## Stand

Fertig und getestet:

- Cluster-Kontexte aus der kubeconfig, Prüfung der Anmeldung
- Namespaces (auf OpenShift: Projekte) mit Suche und Favoriten, Pods, Services, Routes
- Profile mit mehreren Forwards, gespeichert als JSON; jeder Forward einzeln schaltbar
- Überwachung: Neuaufbau nach Pod-Neustart, Meldung bei belegtem Port
- Block für die `application.properties` je Profil, Adressen per Klick kopieren
- Schnellsuche mit ⌘K bzw. Strg+K: Profile, Namespaces, Cluster, Aktionen
- Verlauf aller `oc`-Befehle

Noch offen: Fenster mit Menüleisten-Icon (Tauri), ArgoCD-Sync, Logs, Shell,
ConfigMaps und Secrets.

## Bauen und starten

Voraussetzungen: Rust (rustup) und `oc` im PATH.

```sh
cargo build --release
./target/release/ocdeck
```

Die gebaute Oberfläche (`ui/dist`) liegt mit im Repo, damit zum Bauen nur Rust nötig
ist. Node.js brauchst du erst, wenn du unter `ui/` etwas änderst:

```sh
cd ui && npm install && npm run build
```

Danach `ui/dist` mit committen.

ocdeck öffnet die Oberfläche im Browser. Der Link enthält ein Token, das bei jedem
Start neu ist; ohne ihn nimmt die lokale Schnittstelle keine Anfragen an.

| Option | Bedeutung |
| --- | --- |
| `--port N` | Port der Oberfläche (Standard 4780, `0` wählt einen freien) |
| `--no-open` | Browser nicht öffnen, nur den Link ausgeben |
| `--oc PFAD` | anderes `oc` verwenden |
| `--config-dir ORDNER` | Ablage der Profile (Standard: Einstellungsordner des Systems, Unterordner `ocdeck`) |

## Bekannte Grenzen

- `oc port-forward` bemerkt einen Pod-Neustart erst, wenn jemand den Forward benutzt.
  Die erste Verbindung danach schlägt fehl, ocdeck baut den Forward dann binnen etwa
  einer Sekunde neu auf.
- Beim Beenden (Strg+C, Terminal schließen) nimmt ocdeck seine Forwards mit. Wird es
  hart abgeschossen (`kill -9`), bleiben die `oc port-forward`-Prozesse übrig und
  halten ihre Ports; ocdeck zeigt dann am Forward, welcher Prozess den Port belegt.

## Aufbau

- `src/oc.rs` startet `oc` und führt das Befehlsprotokoll.
- `src/cluster.rs` liest Kontexte, Namespaces, Pods, Services und Routes.
- `src/profiles.rs` speichert und prüft die Profile.
- `src/forward.rs` überwacht die `oc port-forward`-Prozesse.
- `src/server.rs` ist die lokale Schnittstelle (nur 127.0.0.1, mit Token).
- `ui/` ist die Oberfläche (Svelte); der Build wird in das Programm eingebettet.

## Entwickeln und testen

```sh
dev/cluster-up.sh        # Übungs-Cluster (kind in Docker) mit Demo-Diensten, alles unter .dev/
cargo test               # Tests des Kerns
node tests/e2e.cjs       # bedient die echte Oberfläche gegen den Übungs-Cluster
dev/cluster-stop.sh      # Übungs-Cluster anhalten (cluster-up.sh startet ihn wieder)
dev/cluster-down.sh      # Übungs-Cluster ganz entfernen
```

Der End-to-End-Test braucht `playwright-core` (Pfad in `PLAYWRIGHT_CORE`) und einen
Chromium (Pfad in `CHROMIUM_BIN`).
