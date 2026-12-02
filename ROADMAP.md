# Ideen für später

Alles hier geht allein mit `oc`. Aufwand grob: klein, mittel, groß.

## Fehlersuche

- **Shell in einem Pod, der sofort abstürzt** – `oc debug deployment/x` startet eine Kopie, die
  wartet statt die App zu starten. Klein.
- **Thread- und Heap-Dump per Klick** – `oc exec -- jcmd 1 Thread.print` bzw. `GC.heap_dump`,
  danach `oc cp` auf den Rechner. Klein, wenn `jcmd` im Image ist.
- **Erreicht der Pod X?** – DNS, TCP und HTTP aus dem Pod heraus prüfen; die Werkzeuge dafür nutzt
  `relay.rs` schon. Klein.
- **Liveness-Probe während des Debuggens aussetzen** – sonst beendet sie den Pod, wenn ein
  Breakpoint alle Threads anhält. Original in einer Annotation merken und danach zurückspielen.
  Mittel.

## Lokale Entwicklung

- **Lokal starten wie im Cluster** – Env-Variablen, ConfigMaps und Secrets eines Deployments
  (`oc set env --list`, `oc extract`) als IntelliJ-Run-Configuration oder `.env`, Hostnamen auf die
  eigenen Forwards umgeschrieben. Mittel.
- **Live-Sync** – `oc rsync --watch ./target pod:/deployments`. Klein, hilft nur mit Hot-Reload.
- **Lokalen Stand in den Dev-Namespace** – `oc start-build bc/x --from-dir=. --follow`, danach
  Rollout. Mittel, nur mit BuildConfigs.
- **Cluster-Verkehr auf den eigenen Rechner** – ein Relay-Pod übernimmt den Service, die
  Verbindungen laufen über `oc exec` zurück auf `localhost:8080`. Groß.

## Deployen und Versionen

- **Rollout-Verlauf mit Rückweg** – `oc rollout history`, `oc rollout undo --to-revision`. Klein bis mittel.
- **Promotion per Klick** – im Vergleich „SIT auf DEV-Stand“ über `oc tag` oder `oc set image`,
  mit Vorschau. Mittel.
- **Was hat sich seit gestern geändert?** – regelmäßige Schnappschüsse (`oc get -o yaml`) als
  Zeitleiste mit Diff. Mittel.
- **Eigene Umgebung je Feature-Branch** – `oc new-project`, Deployments aus Dev kopieren, eigenes
  Image, nach dem Merge wieder weg. Groß.

## Überblick

- **CPU und Speicher je Pod** – `oc adm top pods` als kleine Kurve, Warnung vor dem Limit. Braucht
  die Metrics-API.
- **Routes als Links** mit Ablaufdatum des TLS-Zertifikats. Klein.
- **CronJobs** – letzter Lauf, Logs, „jetzt ausführen“ (`oc create job --from=cronjob/x`). Klein.
- **Was darf ich hier?** – `oc auth can-i --list`; Knöpfe, die scheitern würden, ausgrauen. Klein.
- **Anmeldung läuft bald ab** – `oc get useroauthaccesstokens`, vorher warnen. Klein, nur OpenShift.

## Logs

- **Einen Request über alle Dienste verfolgen** – JSON-Logs erkennen, Klick auf eine `traceId`
  zeigt die Zeilen aller Pods dazu. Mittel.
- **Log-Wächter** – Benachrichtigung, wenn ein Muster auftaucht. Klein.

## Konfiguration

- **ConfigMap bearbeiten mit Diff** und danach die Deployments neu starten, die sie nutzen. Mittel.

## Werkzeuge

- **ocdeck als MCP-Server** – KI-Agenten lesen Logs, Pod-Status und Ereignisse über ocdeck, mit
  Schreibschutz und Befehlsverlauf. Mittel.
- **`ocdeck up` wartet auf Health** – bis `/actuator/health` `UP` meldet, nicht nur bis der Forward
  steht. Klein.
