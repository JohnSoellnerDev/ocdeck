# ocdeck

Lokale Oberfläche für `oc`: Namespaces und Pods durchsehen und Port-Forwards als
gespeicherte Profile starten, damit lokale Integrationstests an Dienste im Cluster
kommen.

ocdeck meldet sich nie selbst an. Es ruft das `oc` auf, mit dem du angemeldet bist,
und zeigt jeden ausgeführten Befehl an.

## Was es kann

**Profile und Forwards**

- Profile mit mehreren Forwards, jeder einzeln schaltbar
- Ein Forward hängt an einem ausgesuchten Pod und wird beobachtet: Endet der Pod,
  wechselt der Forward sofort auf einen anderen
- Forwards auf Adressen außerhalb des Clusters, die nur von einem Pod aus erreichbar sind
- Meldung bei belegtem lokalem Port, mit dem Programm, das ihn hält
- Block für die `application.properties`, auf Wunsch direkt in eine Datei geschrieben
- Beim Start laufen die Forwards wieder, die zuletzt an waren (abschaltbar)

**Cluster**

- Namespaces (auf OpenShift: Projekte) mit Suche und Favoriten
- Pods nach Dienst gruppiert, mit Skalieren, Neustart und Löschen
- Details zu einem Pod: Zustand der Container, Ende des letzten Laufs, Ereignisse
- Live-Logs mehrerer Pods in einer Ansicht, mit Filter, dazu die Logs des vorherigen Laufs
- Terminal im Pod
- ConfigMaps und Secrets; Secret-Werte erst auf Klick
- Vergleich zweier Namespaces: Versionen der Dienste und Unterschiede in den ConfigMaps
- Schreibschutz je Cluster: dann gibt es kein Löschen, Skalieren, Neustarten und kein Terminal

**Drumherum**

- Schnellsuche mit ⌘K bzw. Strg+K
- Anmelden per Knopf (`oc login --web`), wenn die Anmeldung abgelaufen ist
- Benachrichtigung, wenn ein Forward dauerhaft abbricht oder ein Pod in einem
  Favoriten-Namespace wiederholt abstürzt
- Verlauf aller `oc`-Befehle

Noch offen: ArgoCD-Sync.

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
| `--config-dir ORDNER` | Ablage von Profilen und Einstellungen (Standard: Einstellungsordner des Systems, Unterordner `ocdeck`) |

## Aus Skripten und der IDE

| Befehl | Wirkung |
| --- | --- |
| `ocdeck up <profil>` | startet das Profil und wartet, bis alle Forwards stehen |
| `ocdeck down <profil>` | stoppt es |
| `ocdeck status` | zeigt Profile und Forwards |
| `ocdeck open` | öffnet die Oberfläche des laufenden ocdeck |
| `ocdeck quit` | beendet das laufende ocdeck samt Forwards |

`ocdeck up` endet mit einem Fehler, wenn nicht alle Forwards stehen oder die
Properties-Datei nicht geschrieben werden konnte. Läuft noch kein ocdeck, startet
`up` eines im Hintergrund; es bleibt bestehen, bis du `ocdeck quit` aufrufst.

In IntelliJ: Run-Konfiguration des Tests öffnen, unter „Before launch“ ein
„External tool“ hinzufügen, als Programm den Pfad zu `ocdeck` und als Argumente
`up "Name des Profils"` eintragen. Der Test startet dann erst, wenn die Forwards stehen.

## Properties

Jeder Forward kann eine Zeile für die `application.properties` tragen. Darin gilt:

| Platzhalter | wird ersetzt durch |
| --- | --- |
| `{port}` | den lokalen Port des Forwards |
| `{secret:name/schlüssel}` | den Wert aus einem Secret im Namespace des Profils |
| `{configmap:name/schlüssel}` | den Wert aus einer ConfigMap |

Trägst du im Profil eine Properties-Datei ein, schreibt ocdeck den Block bei jedem
Start des Profils dorthin. Eine vorhandene Datei wird nur ersetzt, wenn sie von
ocdeck stammt (erste Zeile `# ocdeck:`); so kann eine eigene `application.properties`
nicht versehentlich verloren gehen. Enthält der Block Secret-Werte, ist die Datei nur
für dich lesbar. Nimm eine eigene Datei wie `application-local.properties` und halte
sie aus dem Repo heraus.

## Adressen außerhalb des Clusters

Manche Gegenstellen (eine Datenbank in einem privaten Netz, eine externe API) erreicht nur der
Cluster, nicht dein Rechner. Dafür gibt es im Profil die Zeile „Externe Adresse“: Adresse
und Port der Gegenstelle, dazu der Pod, über den die Verbindung laufen soll
(`deploy/…`, `svc/…` oder `pod/…`). Lokal sieht das aus wie jeder andere Forward:
`localhost:PORT`, mit `{port}` in der Property.

Was im Pod geschieht, hängt davon ab, was er mitbringt:

| Im Pod vorhanden | Weg |
| --- | --- |
| `socat` | ocdeck startet im Pod `socat TCP-LISTEN:…,bind=127.0.0.1,fork TCP:ADRESSE:PORT` und leitet mit `oc port-forward` darauf weiter. Zwei Prozesse für beliebig viele Verbindungen. |
| `bash` (ohne socat) | ocdeck lauscht selbst auf dem lokalen Port und startet je Verbindung ein `oc exec`, das im Pod über `/dev/tcp` verbindet. |
| nur `nc` | wie bei bash, mit `nc ADRESSE PORT` |

Mit socat und bash prüft ocdeck beim Start, ob die Adresse vom Pod aus antwortet, und
nennt sonst den Grund. Der Lauscher im Pod hört nur auf dessen 127.0.0.1 und beendet
sich, sobald ocdeck den Forward stoppt oder selbst endet. Wird der Pod ersetzt, zieht
der Forward auf den neuen um. Der Schreibschutz lässt diese Forwards zu, weil sie im
Cluster nichts verändern.

## Fenster mit Icon in der Menüleiste

Unter `app/` liegt eine Hülle, die dieselbe Oberfläche in einem eigenen Fenster zeigt
und die Profile in der Menüleiste zum An- und Ausschalten anbietet:

```sh
cargo run --release -p ocdeck-app
```

Stand: Der Code besteht die Kompilierprüfung für macOS, gelaufen ist die Hülle aber
noch auf keinem Mac. Läuft sie nicht, bleibt `./target/release/ocdeck` mit der
Oberfläche im Browser der erprobte Weg.

## Was den Rechner verlässt

ocdeck selbst baut keine Verbindung nach außen auf: kein Update-Abruf, keine Telemetrie,
keine nachgeladenen Schriften oder Skripte. Oberfläche und Forwards hören nur auf
127.0.0.1. Zum Cluster spricht allein dein `oc`, mit dem Ziel aus deiner kubeconfig;
„Anmelden“ und Route-Links öffnen den Browser auf Adressen des Clusters.

Die Tests halten das fest: `tests/e2e.cjs` schlägt fehl, sobald die Oberfläche etwas
anderes als das lokale ocdeck anspricht, `tests/api.cjs`, sobald ein Port über eine
Netzwerk-Adresse des Rechners erreichbar ist.

Beim Bauen lädt `cargo` die Abhängigkeiten von crates.io (nur beim ersten Mal und wenn
sich `Cargo.lock` ändert); danach geht es mit `cargo build --release --offline`.

## Bekannte Grenzen

- Beim Beenden (Strg+C, Terminal schließen, `ocdeck quit`) nimmt ocdeck seine Forwards
  mit. Wird es hart abgeschossen (`kill -9`), bleiben die `oc port-forward`-Prozesse
  übrig und halten ihre Ports; ocdeck zeigt dann am Forward, welcher Prozess den Port belegt.
- Benachrichtigungen kommen auf macOS über `osascript` und erscheinen unter dem Namen
  des Skript-Editors. Auf Linux braucht es `notify-send`.
- „Anmelden“ ruft `oc login --web` auf; das verlangt ein `oc` ab Version 4.14.
- Externe Adressen: Der Pod braucht `socat`, `bash` oder `nc`; ohne Shell geht es über
  ihn nicht. IPv6-Adressen gehen nicht. Ohne socat kostet jede neue Verbindung einen
  `oc exec`-Aufruf, das ist bei vielen kurzen Verbindungen spürbar langsamer.
- Bei HTTPS-Gegenstellen passt das Zertifikat nicht zu `localhost`; der Client muss
  dafür den Hostnamen der Gegenstelle auf 127.0.0.1 auflösen oder die Prüfung im
  Testprofil lockern.

## Aufbau

- `src/oc.rs` startet `oc` und führt das Befehlsprotokoll.
- `src/cluster.rs` liest Kontexte, Namespaces, Pods, Workloads, Konfiguration.
- `src/profiles.rs` speichert und prüft die Profile, `src/settings.rs` die Einstellungen.
- `src/forward.rs` überwacht die `oc port-forward`-Prozesse und ihre Pods.
- `src/relay.rs` ist der Weg über einen Pod zu Adressen außerhalb.
- `src/props.rs` füllt die Platzhalter und schreibt die Properties-Datei.
- `src/logs.rs` und `src/shell.rs` sind Logs und Terminal.
- `src/watch.rs` und `src/notify.rs` melden Probleme.
- `src/server.rs` ist die lokale Schnittstelle (nur 127.0.0.1, mit Token).
- `src/runtime.rs` und `src/main.rs` sind die Befehlszeile.
- `ui/` ist die Oberfläche (Svelte); der Build wird in das Programm eingebettet.
- `app/` ist die Fenster-Hülle (Tauri).

## Entwickeln und testen

```sh
dev/cluster-up.sh        # Übungs-Cluster (kind in Docker) mit Demo-Diensten, alles unter .dev/
cargo test               # Tests des Kerns
node tests/api.cjs       # Schnittstelle und Befehlszeile gegen den Übungs-Cluster
node tests/e2e.cjs       # bedient die echte Oberfläche gegen den Übungs-Cluster
dev/cluster-stop.sh      # Übungs-Cluster anhalten (cluster-up.sh startet ihn wieder)
dev/cluster-down.sh      # Übungs-Cluster ganz entfernen
```

Der Oberflächen-Test braucht `playwright-core` (Pfad in `PLAYWRIGHT_CORE`) und einen
Chromium (Pfad in `CHROMIUM_BIN`). `dev/make-icons.py` erzeugt die Icons der Fenster-Hülle.
