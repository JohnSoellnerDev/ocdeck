# ocdeck

ocdeck ist eine lokale Oberfläche für `oc`, das Kommandozeilen-Werkzeug von OpenShift.
Du siehst Namespaces, Pods, Logs und Konfiguration eines Clusters, schaust dir die Dateien
in einem Pod an und startest Port-Forwards als gespeicherte Profile, damit deine lokalen
Tests an die Dienste im Cluster kommen.

ocdeck meldet sich nie selbst an. Es ruft das `oc` auf, mit dem du angemeldet bist, und
zeigt jeden Befehl, den es ausführt. Es läuft nur auf deinem Rechner.

![Pods eines Namespace, nach Dienst gruppiert](docs/screenshots/pods.png)

## Was es kann

**Port-Forwards als Profile**

- Ein Profil fasst mehrere Forwards zusammen, jeder lässt sich einzeln schalten.
- Ein Forward hängt an einem Pod. Endet der Pod, wechselt der Forward sofort auf einen anderen.
- Forwards auf Adressen außerhalb des Clusters, die nur ein Pod erreicht (eine Datenbank im
  Firmennetz, ein Partner-System).
- Ist ein lokaler Port belegt, nennt ocdeck das Programm, das ihn hält.
- Zu jedem Profil ein Block für die `application.properties`, auf Wunsch direkt in eine Datei geschrieben.
- Beim Start laufen die Forwards wieder, die zuletzt an waren (abschaltbar).
- Profile lassen sich einzeln mit Kollegen teilen, als Zeile für den Chat oder als Datei.

**Cluster**

- Namespaces (auf OpenShift: Projekte) mit Suche und Favoriten.
- Pods nach Dienst gruppiert, mit Skalieren, Neustart und Löschen.
- Läuft ein Pod nicht, steht der Grund in einem Satz darüber: fehlendes Secret, Image nicht
  da, zu wenig Speicher, fehlschlagende Probe, kein Platz im Cluster, Quota erschöpft. Bei
  einem Absturz mit den letzten Log-Zeilen.
- Details zu einem Pod: Zustand der Container, Ende des letzten Laufs, Ereignisse.
- Live-Logs mehrerer Pods in einer Ansicht, mit Filter, dazu die Logs des vorherigen Laufs.
- Dateien in einem Pod: als Baum durchsehen, lesen, bearbeiten, hoch- und herunterladen.
- Terminal im Pod.
- ConfigMaps und Secrets; Secret-Werte erst auf Klick.
- Vergleich zweier Namespaces: Versionen der Dienste und Unterschiede in den ConfigMaps.
- Schreibschutz je Cluster: Dann verändert ocdeck dort nichts.

**Java und Spring Boot**

- **Log-Level zur Laufzeit ändern**, in allen Pods eines Dienstes auf einmal, ohne Neustart.
  DEBUG für ein Paket an, Fehler finden, wieder aus. Gibt der Dienst `/actuator/loggers` nicht
  frei, holt ocdeck das mit einem Klick nach.
- **Im Pod debuggen, ab dem Start**: Ein Klick startet den Dienst mit Debug-Agent neu, die JVM
  wartet auf IntelliJ, und ocdeck verbindet beide von selbst, auch nach jedem Neustart des Pods.
  Breakpoints halten im Code, der im Cluster läuft, auch im Startcode. Die Logs laufen daneben mit.
- **Lokal starten wie im Cluster**: ocdeck liest die Konfiguration des Deployments (Variablen,
  ConfigMaps, Secrets, eingebundene Dateien) und legt in IntelliJ eine Run-Konfiguration an. Run
  oder Debug startet den Dienst auf deinem Rechner; Adressen anderer Dienste zeigen auf Forwards.
- **Anfragen aus dem Cluster umleiten**: Auf Wunsch gehen alle Anfragen an den Dienst an deine
  App auf dem Rechner, statt an seine Pods. Die anderen Dienste merken davon nichts.

**Drumherum**

- Schnellsuche mit ⌘K bzw. Strg+K.
- Anmelden per Knopf (`oc login --web`), wenn die Anmeldung abgelaufen ist.
- Benachrichtigung, wenn ein Forward dauerhaft abbricht oder ein Pod in einem
  Favoriten-Namespace wiederholt abstürzt.
- Verlauf aller `oc`-Befehle.
- Befehle für Skripte und die IDE: `ocdeck up <profil>` wartet, bis alle Forwards stehen.

## Installation

Du brauchst `oc` im PATH und eine Anmeldung an deinem Cluster (`oc login`). Ein gewöhnliches
Kubernetes geht auch, solange `oc` mit ihm spricht.

### Mit cargo (empfohlen)

cargo baut ocdeck auf deinem Rechner aus dem Quelltext. Das klappt auch auf Rechnern, die
heruntergeladene Programme ohne Signatur blockieren, wie es auf Firmenrechnern oft der Fall ist.
Du brauchst dafür Rust (über [rustup](https://rustup.rs)), unter Windows zusätzlich die
[Visual Studio Build Tools](https://visualstudio.microsoft.com/de/visual-cpp-build-tools/) mit
„Desktopentwicklung mit C++“. Node.js brauchst du nicht.

```sh
cargo install --git https://github.com/JohnSoellnerDev/ocdeck --locked ocdeck
```

ocdeck landet in `~/.cargo/bin` (unter Windows `%USERPROFILE%\.cargo\bin`); rustup hat diesen
Ordner schon in den PATH aufgenommen. Für eine bestimmte Version hängst du zum Beispiel
`--tag v0.9.0` an. Zum Aktualisieren beendest du ein laufendes ocdeck mit `ocdeck quit` und führst
denselben Befehl noch einmal aus. Unter Windows lässt sich die Datei eines laufenden Programms nicht
ersetzen, und auch sonst lehnten `ocdeck up` und `ocdeck local` das alte ab (siehe [Befehlszeile](#befehlszeile)).

### Fertiges Programm

Auf der Seite [Releases](../../releases) liegt zu jeder Version ein Archiv je System:

| System | Datei |
| --- | --- |
| Linux (x86_64) | `ocdeck-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux (ARM) | `ocdeck-<version>-aarch64-unknown-linux-gnu.tar.gz` |
| macOS mit Apple-Chip | `ocdeck-<version>-aarch64-apple-darwin.tar.gz` |
| macOS mit Intel-Chip | `ocdeck-<version>-x86_64-apple-darwin.tar.gz` |
| Windows | `ocdeck-<version>-x86_64-pc-windows-msvc.zip` |

Im Archiv steckt ein einzelnes Programm. Leg es in einen Ordner, der im PATH liegt.

Linux und macOS:

```sh
tar -xzf ocdeck-*.tar.gz
mkdir -p ~/.local/bin && mv ocdeck ~/.local/bin/
```

Auf macOS ist das Programm nicht von Apple beglaubigt. Damit es startet, entferne einmal
die Markierung, die der Browser beim Herunterladen setzt:

```sh
xattr -d com.apple.quarantine ~/.local/bin/ocdeck
```

Auf Windows packst du `ocdeck.exe` aus der ZIP-Datei in einen Ordner im PATH. Weil das
Programm nicht signiert ist, warnt Windows beim ersten Start („Weitere Informationen“, dann
„Trotzdem ausführen“). Lässt dein Rechner das nicht zu, installiere ocdeck mit cargo (siehe oben). ocdeck braucht Windows 10 ab Version 1809 und `oc.exe` im PATH
(oder `--oc C:\Pfad\zu\oc.exe`).

Die Linux-Programme sind auf Ubuntu 22.04 gebaut und laufen auf aktuellen Distributionen.
Für sehr alte Systeme wie RHEL 8 baust du ocdeck am besten selbst.

Neben den Archiven liegt `SHA256SUMS.txt` mit den Prüfsummen, falls du die Dateien prüfen willst.

### Selbst bauen

Mit Rust (über [rustup](https://rustup.rs)):

```sh
git clone https://github.com/JohnSoellnerDev/ocdeck.git
cd ocdeck
cargo build --release
./target/release/ocdeck
```

Die gebaute Oberfläche (`ui/dist`) liegt mit im Repository. Zum Bauen brauchst du deshalb
nur Rust, kein Node.js.

## Erste Schritte

Diese Anleitung führt einmal durch die wichtigsten Teile. Sie dauert etwa zehn Minuten.

### 1. Anmelden und starten

Melde dich wie gewohnt an und starte ocdeck:

```sh
oc login --web --server=https://api.mein-cluster.example:6443
ocdeck
```

ocdeck öffnet die Oberfläche im Browser. Der Link enthält ein Token, das bei jedem Start
neu ist. Ohne dieses Token beantwortet ocdeck keine Anfrage, auch nicht von anderen
Webseiten in deinem Browser. Schließt du den Tab, holt `ocdeck open` ihn zurück.

Links oben wählst du den Cluster. Der Punkt davor ist grün, wenn die Anmeldung gilt. Ist sie
abgelaufen, erscheint dort ein Knopf „Anmelden“.

### 2. Einen Namespace ansehen

Klick unten links auf „Cluster“ und wähle einen Namespace. Mit dem Stern merkst du ihn dir
als Favoriten; Favoriten stehen oben, und ocdeck meldet dir, wenn dort ein Pod wiederholt
abstürzt.

Im Reiter „Pods“ siehst du die Pods nach Dienst gruppiert. Ein Klick auf einen Pod öffnet
seine Details: Zustand der Container, wie der letzte Lauf endete, Ereignisse. Von dort aus
kommst du zu Logs, Dateien und Terminal.

Läuft der Pod nicht, steht oben in den Details, warum. Stürzt er ab, folgen die letzten
Log-Zeilen vor dem Absturz. Entsteht gar kein Pod, etwa weil die Quota des Namespace
erschöpft ist, steht der Grund direkt unter dem Namen des Dienstes.

![Warum der Pod nicht läuft](docs/screenshots/diagnose.png)

### 3. Ein Profil für Port-Forwards anlegen

Ein Profil sammelt die Dienste, die deine lokale Anwendung oder deine Tests brauchen.

1. Öffne im Namespace den Reiter „Services“.
2. Klick bei einem Dienst auf den Port, zum Beispiel `8080`. ocdeck legt ein Profil an
   (oder ergänzt das vorhandene) und schlägt einen freien lokalen Port vor.
3. Trag bei Bedarf eine Property ein, etwa `payment.api.url=http://localhost:{port}`.
4. Speichere und klick auf „Starten“.

![Ein laufendes Profil mit zwei Forwards](docs/screenshots/profil.png)

Jeder Forward hat einen eigenen Schalter. Der Punkt davor zeigt, ob er steht. Wird ein
Pod ersetzt, zieht der Forward von selbst auf den neuen um.

### 4. Properties für deine Tests

Unter den Forwards steht der Block für die `application.properties`, mit den echten lokalen
Ports. „Kopieren“ legt ihn in die Zwischenablage. Trägst du im Profil eine Datei ein,
schreibt ocdeck den Block bei jedem Start dorthin. Mehr dazu unter [Properties](#properties).

### 5. Aus der IDE oder einem Skript starten

```sh
ocdeck up "Mein Profil"
```

`up` startet das Profil und kehrt erst zurück, wenn alle Forwards stehen. Läuft noch kein
ocdeck, startet es eines im Hintergrund. In IntelliJ trägst du das in der Run-Konfiguration
deines Tests unter „Before launch“ als „External tool“ ein: Programm ist der Pfad zu
`ocdeck`, Argumente sind `up "Mein Profil"`. Der Test startet dann erst, wenn die Forwards stehen.

### 6. Dateien in einem Pod ansehen und ändern

Öffne die Details eines Pods und klick auf „Dateien“.

![Dateien in einem Pod](docs/screenshots/dateien.png)

- Die Ansicht beginnt im Arbeitsverzeichnis des Containers. Links ist der Baum, rechts der
  gewählte Ordner mit Größe, Änderungsdatum, Rechten und Besitzer.
- Oben links tippst du einen Pfad ein, um direkt dorthin zu springen.
- Ein Klick auf eine Textdatei öffnet sie. Du kannst sie direkt bearbeiten und mit
  „Speichern“ oder Strg+S (⌘S) zurückschreiben.
- „Herunterladen“ speichert eine Datei auf deinem Rechner; ein Ordner kommt als `.tar`-Archiv.
- „Hochladen“ oder Dateien in die Ansicht ziehen legt sie im gewählten Ordner ab.
  Gibt es den Namen schon, fragt ocdeck nach.
- Hat ein Pod mehrere Container, wählst du oben rechts, in welchen du schaust.

![Eine Datei im Pod bearbeiten](docs/screenshots/datei-bearbeiten.png)

Wurde die Datei im Pod geändert, während du sie offen hattest, speichert ocdeck nicht
einfach darüber, sondern fragt. Ungespeicherte Änderungen gehen beim Wechsel zu einer anderen
Datei nicht verloren; ocdeck fragt auch hier nach.

Was nicht geht, sagt ocdeck mit Grund: Dateien aus einer ConfigMap oder einem Secret sind im
Pod schreibgeschützt, und oft läuft der Container mit einem Benutzer, der nur in bestimmte
Ordner schreiben darf. Wie das funktioniert und wo die Grenzen liegen, steht unter
[Dateien in Pods](#dateien-in-pods).

### 7. Schreibschutz für heikle Cluster

Im Menü mit den Reglern (oben links) schaltest du für den gewählten Cluster den
Schreibschutz ein. Dann gibt es dort kein Löschen, Skalieren, Neustarten, kein Terminal und
keine Änderungen an Dateien. Ansehen, Logs lesen, Dateien herunterladen und Port-Forwards
gehen weiter.

### 8. Ein Profil mit Kollegen teilen

Im Menü eines Profils (die drei Punkte oben rechts) kopiert „Teilen“ eine Zeile, die mit
`ocdeck-profil:` beginnt. Die schickst du im Chat weiter. „Als Datei speichern“ legt dasselbe
als Datei ab, etwa für eine Mail.

Wer das Profil bekommt, klickt in der Seitenleiste neben „Profile“ auf „Profil importieren“ und
fügt die Zeile ein oder wählt die Datei. ocdeck öffnet das Profil im Editor. Gespeichert wird
es erst, wenn er auf „Speichern“ klickt.

Im geteilten Profil stehen der Name, der Namespace, die Forwards mit ihren Property-Zeilen und
die Adresse des Clusters. Nicht darin stehen:

- **dein Kontextname**, denn darin steht dein Benutzer. ocdeck nimmt beim Empfänger den
  Kontext, der zur selben Cluster-Adresse gehört. Gibt es keinen, nennt ocdeck die Adresse für
  `oc login`.
- **die Properties-Datei**. Das ist ein Pfad auf deinem Rechner; der Empfänger trägt seinen
  eigenen ein.
- **Werte aus Secrets**. Platzhalter wie `{secret:name/schlüssel}` bleiben Platzhalter. ocdeck
  liest die Werte erst beim Empfänger aus dem Cluster, mit dessen Rechten.

### 9. Log-Level zur Laufzeit ändern

Fahr in der Pod-Liste über einen Dienst und klick auf das Symbol mit den drei Strichen.
ocdeck fragt den Spring Boot Actuator des Dienstes nach seinen Loggern. Such ein Paket, etwa
`com.example.orders`, und stell es auf `DEBUG`. Das gilt sofort in allen Pods des Dienstes, ohne
Neustart. Mit dem × daneben setzt du den Logger zurück. Startet ein Pod neu, gilt wieder der
Level aus seiner Konfiguration.

![Log-Level eines Dienstes](docs/screenshots/log-level.png)

Gibt der Dienst `/actuator/loggers` nicht frei, steht das im Dialog, daneben „Freigeben und neu
starten“. ocdeck setzt dann `MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE` am Deployment: was der
Dienst schon freigibt (laut `GET /actuator`) und `loggers`. Die Variable geht in Spring Boot vor
`application.yml`. Die Pods starten damit einmal neu, danach geht alles ohne Neustart.
„Freigabe beenden“ schreibt den alten Stand zurück und startet die Pods noch einmal neu. Den
merkt sich ocdeck in der Annotation `ocdeck/exposure-before` am Deployment.

Solange die Freigabe gilt, kann jeder Log-Level setzen, der den Port des Actuators erreicht:
jeder Pod im Cluster und, wenn eine Route oder ein Ingress auf den Port führt, auch jeder von
außen. Wer dort `TRACE` einschaltet, kann Anfragen samt Tokens ins Log schreiben lassen. Führt
eine Route oder ein Ingress auf den Port, sagt der Dialog das vor dem Freigeben. Gib `/loggers`
deshalb nur in Dev-Umgebungen frei.

![Freigabe von /loggers](docs/screenshots/log-level-freigabe.png)

ocdeck findet den Actuator auf den Ports des Containers, auch auf einem eigenen
Management-Port (`MANAGEMENT_SERVER_PORT`) und hinter einem Kontextpfad
(`SERVER_SERVLET_CONTEXT_PATH`). Es spricht ihn über einen kurzen `oc port-forward` an.

### 10. Im Pod debuggen

IntelliJ wartet, ocdeck verbindet. Einmal je Projekt in IntelliJ einrichten:

1. Run › Edit Configurations › + › Remote JVM Debug.
2. Debugger mode „Listen to remote JVM“, Port `5005`, „Auto restart“ an.
3. Mit dem Käfer starten. IntelliJ wartet jetzt auf die JVM.

Dann in ocdeck über den Java-Dienst fahren, auf den Käfer klicken und „Mit Debugger neu
starten?“ bestätigen. Debuggt wird ab dem Start, wie lokal:

- Der Pod startet neu, die JVM hält vor der ersten Zeile an und wartet auf IntelliJ.
- ocdeck zeigt die Logs des Dienstes, darüber „Warte auf IntelliJ auf Port 5005“.
- Sobald ocdeck IntelliJ mit der JVM verbunden hat, läuft die App los: „Debugger verbunden“,
  und in den Logs erscheint der Start. Breakpoints im Startcode halten auch.
- Startet der Pod neu, verbindet ocdeck wieder von selbst.

![Debugger an einem Dienst](docs/screenshots/debugger.png)

Breakpoints setzt du wie sonst auch: links neben die Zeilennummer klicken. Code, der nicht beim
Start läuft, löst du aus, etwa mit einer Anfrage an den Dienst über einen Forward. Der Code in
IntelliJ muss dem Stand im Pod entsprechen, sonst halten die Breakpoints an der falschen Zeile.

Dafür ändert ocdeck während der Sitzung am Deployment, in einem Schritt:

- `JAVA_TOOL_OPTIONS` bekommt den Debug-Agenten der JVM, mit `suspend=y`.
- Liveness- und Startup-Probe kommen heraus. Sonst startete OpenShift den Pod neu, während die
  JVM wartet oder an einem Breakpoint steht. Die Readiness-Probe bleibt: Bis der neue Pod
  läuft, bedient der alte die Anfragen.
- Es läuft ein Pod. Jeder weitere würde auf einen eigenen Debugger warten.

Den Stand von vorher merkt sich ocdeck in der Annotation `ocdeck/debug-before`. „Beenden“
stellt ihn wieder her; die Pods starten dabei noch einmal neu. Bis dahin bleibt alles so, auch
wenn ocdeck beendet wird. Im Schreibschutz trennt „Trennen“ nur die Verbindung.

Jeder Dienst behält seinen Port: der erste 5005, der nächste 5006 und so weiter. Die Zeile
unter dem Dienst nennt ihn; in IntelliJ gehört dazu je eine Konfiguration. Lauscht auf dem Port
ein anderes Programm als ein Debugger, sagt die Zeile das.

Der Agent lauscht im Pod nur auf 127.0.0.1. Andere Pods kommen nicht an ihn heran, nur
`oc port-forward` (wer das Recht `pods/portforward` hat) und Container im selben Pod. Wer sich
verbindet, kann in der JVM beliebigen Code ausführen. Debugge deshalb nur in Dev-Umgebungen.

### 11. Lokal starten wie im Cluster

Ein Dienst läuft auf deinem Rechner, mit derselben Konfiguration wie im Cluster, und du startest
ihn mit Run oder Debug in IntelliJ. In ocdeck über den Dienst fahren und auf das Laptop-Symbol
klicken. Der Dialog zeigt, was ocdeck übernimmt:

- **Variablen** aus `env` und `envFrom`, mit den Werten aus ConfigMaps und Secrets, `$(VAR)`
  aufgelöst, dazu Angaben aus dem Pod (`fieldRef`, `resourceFieldRef`).
- **`-D`-Optionen** aus `JAVA_TOOL_OPTIONS`, `JAVA_OPTS` und dem Befehl des Containers.
  Programm-Argumente wie `--spring.profiles.active=dev` gehen über `SPRING_APPLICATION_JSON`.
- **Dateien** aus ConfigMap- und Secret-Volumes, etwa `/config/application.yml`. ocdeck legt
  Kopien in seinen Ordner, und Pfade darauf zeigen auf die Kopien. Eine eingebundene
  `application.yml`, auf die nichts verweist, lädt Spring über `SPRING_CONFIG_ADDITIONAL_LOCATION`.
  Zeigt ein Wert auf eine Datei, die ocdeck nicht hat (etwa aus einem Secret, das du nicht lesen
  darfst), lässt es ihn weg, in einer `application.yml` aus dem Pod kommentiert es die Zeile aus;
  dann gilt die Konfiguration deiner App. Relative Pfade wie
  `file:ssl/zertifikat.p12` und Ressourcen wie `classpath:/ssl/zertifikat.p12` bleiben, wie sie sind. Optionen, die nur im Pod stimmen
  (`-Duser.dir`, `-Duser.home`, `-Djava.io.tmpdir`), übernimmt ocdeck nicht.
- **Adressen anderer Dienste** wie `http://shipping-api/` oder
  `redis.payments.svc.cluster.local:6379` werden zu `localhost:<Port>`, mit einem Forward
  dorthin. Ein Paar wie `DB_HOST=postgres` und `DB_PORT=5432` auch. Jeder Dienst behält seinen
  lokalen Port.
- **Kafka** behält seine Namen, auch mit TLS und Client-Zertifikat (mTLS). Siehe unten.
- **Ports deiner App**: Sind 8080 oder 8081 auf deinem Rechner belegt, legst du sie im Dialog
  woanders hin; `SERVER_PORT` und `MANAGEMENT_SERVER_PORT` folgen.

![Lokal starten](docs/screenshots/lokal-starten.png)

Oben stehen nur die Zahlen; ein Klick klappt die Einzelheiten auf. Die Variablen stehen nach
Herkunft (Deployment, ConfigMap, Secret, Pod), lassen sich filtern und kopieren. Werte aus
Secrets bleiben verdeckt, auch wenn sie über `$(VAR)`, JVM-Optionen oder Spring-Argumente in
einer anderen Variablen stehen. Bei einem angepassten Wert ist der geänderte Teil markiert, etwa
die Adresse auf `localhost` oder der Ordner mit den Kopien der Dateien aus dem Pod; darunter
steht der Wert im Pod. JVM-Optionen und Spring-Properties stehen einzeln. Was ocdeck nicht
übernimmt, steht mit dem Grund am Ende. Wer mehr wissen will, findet die Erklärung hinter dem ⓘ
an der jeweiligen Stelle.

![Variablen nach Herkunft, angepasste mit dem Wert im Pod](docs/screenshots/lokal-variablen.png)

Dann den Ordner des IntelliJ-Projekts wählen (der Dialog schlägt die zuletzt geöffneten vor) und
„In IntelliJ einrichten“. ocdeck findet die Klasse mit `@SpringBootApplication` und das
Maven-Modul und legt zwei Run-Konfigurationen in `.run/`:

- **`checkout-api (ocdeck)`**: startet die Hauptklasse, die Variablen kommen aus einer Env-Datei.
  Diese wählst du in IntelliJ aus, dann Run oder Debug.
- **`ocdeck: checkout-api vorbereiten`**: läuft vorher von selbst. Sie ruft `ocdeck local
  checkout-api` auf: Werte frisch aus dem Cluster holen, Forwards öffnen, auf Wunsch umleiten.
  Startet ocdeck nicht, startet sie es im Hintergrund. Schlägt etwas fehl, startet IntelliJ die
  App nicht und zeigt die Meldung.

Die Env-Datei liegt im Ordner von ocdeck (unter `local/`), nur für dich lesbar, weil sie Werte
aus Secrets enthält. Die Run-Konfigurationen enthalten keine Werte, aber Pfade deines Rechners;
ocdeck trägt sie deshalb in `.git/info/exclude` ein. IntelliJ liest Env-Dateien ab Version
2023.3. Zeigt IntelliJ die neue Konfiguration nicht gleich: File › Reload All from Disk.

#### Kafka

Kafka nennt dem Client nach dem ersten Kontakt seine Broker mit ihrem Namen im Cluster
(`kafka-0.kafka-brokers.ns.svc:9093`), und der Client verbindet sich direkt dorthin. Ein
Umschreiben auf `localhost` hilft deshalb nicht, und mit TLS scheitert es schon vorher an der
Prüfung des Zertifikats (`No subject alternative DNS name matching localhost`). Diese Prüfung
abzuschalten (`ssl.endpoint.identification.algorithm=`) bringt den ersten Kontakt durch, danach
hängt der Client an den Namen der Broker.

ocdeck lässt die Namen deshalb stehen:

```
App: kafka-bootstrap.ns.svc:9093 → (Agent: Name → 127.x.y.z) → ocdeck → Forward → Service
App: kafka-0.kafka-brokers.ns.svc:9093 → (Agent) → ocdeck → Forward → Pod kafka-0
```

- Eine Adresse gehört zu Kafka, wenn ihre Variable oder Property danach heißt (`…KAFKA…`,
  `bootstrap-servers`, `brokers`) oder der Service. Die Broker sind die Pods hinter dem Service
  mit eigenem Namen (StatefulSet mit Headless-Service, so wie bei Strimzi und AMQ Streams).
- Ein kleiner Java-Agent (`agent/`, über `JAVA_TOOL_OPTIONS`) lässt die JVM deiner App genau
  diese Namen auf ocdeck zeigen; alle anderen löst sie wie immer auf. Er läuft mit Java 8 bis 21
  und neuer, ab Java 18 über die offizielle Schnittstelle dafür.
- ocdeck nimmt am Port der Broker an und reicht jede Verbindung unverändert an den Forward weiter.
  TLS bleibt Ende zu Ende, das Zertifikat wird wie im Cluster geprüft, und Keystore und Truststore
  kommen aus dem Secret.
- Unter Linux und Windows hat jedes Ziel eine eigene Adresse unter `127.0.0.0/8`. macOS kennt ohne
  Einrichtung nur `127.0.0.1`; dort erkennt ocdeck das Ziel am Namen im TLS-Handshake (SNI). Kafka
  ohne TLS mit mehreren Brokern geht deshalb unter macOS nicht.
- Der Port der Broker (etwa 9093) muss auf deinem Rechner frei sein. Läuft dort schon ein lokales
  Kafka, sagt ocdeck es vor dem Start.

#### Anfragen aus dem Cluster umleiten

Mit „Anfragen aus dem Cluster zu mir umleiten“ gehen alle Anfragen an den Dienst an deine App
auf dem Rechner. Andere Dienste, Routes und Kollegen sprechen weiter `checkout-api` an und
landen bei dir. So lässt sich ein Fehler nachstellen, der nur im Zusammenspiel auftritt, mit
Breakpoints und Hot-Swap.

```
anderer Pod → Service checkout-api → Weiterleiter im Pod ⇢ oc port-forward ⇢ ocdeck → localhost:8080
```

- Statt der App läuft im Pod ein kleiner Weiterleiter von ocdeck (`relay/OcdeckRelay.java`), mit
  dem Image, den Labels und den Ports des Dienstes. Er kommt über eine ConfigMap in den Pod und
  läuft mit dem Java aus dem Image; ein fremdes Image braucht es nicht.
- Der Weiterleiter gibt jede Verbindung über `oc port-forward` an ocdeck, ocdeck reicht sie an
  deine App weiter. Seine Gegenstelle lauscht im Pod nur auf 127.0.0.1.
- Bereit ist der Pod nur, wenn deine App antwortet. Bis dahin bedient der alte Pod die Anfragen,
  der Wechsel geht ohne Lücke.
- Liveness- und Startup-Probe sind draußen, damit ein Breakpoint keinen Neustart auslöst. Es
  läuft ein Pod. `JAVA_TOOL_OPTIONS` und Co. stehen für den Weiterleiter leer, damit ein GC oder
  Agent der App ihn nicht stört.
- Hat der Dienst keine Ports (etwa ein Consumer einer Queue), stoppt ocdeck nur seine Pods.
  Dann arbeitet allein deine App die Queue ab.

![Anfragen aus dem Cluster gehen an die App auf dem Rechner](docs/screenshots/lokal-umgeleitet.png)

Zurück geht es mit „Zurück in den Cluster“ unter dem Dienst. Von selbst holt ocdeck den Dienst
zurück, wenn deine App 10 Minuten lang nicht antwortet, und wenn ocdeck beendet wird; sonst wäre
der Dienst für alle im Namespace unerreichbar. Scheitert das Zurückholen (etwa weil die Anmeldung
abgelaufen ist), sagt ocdeck es und versucht es weiter. Beim Zurückholen steht der Tunnel noch,
bis die Pods der App bereit sind und der Pod mit dem Weiterleiter weg ist; der arbeitet beim
Beenden noch 8 Sekunden weiter (höchstens bis zum Ende seiner Frist), bis ihn alle Knoten aus
dem Service genommen haben. Den alten Stand merkt sich ocdeck in der
Annotation `ocdeck/local-before`, mit deinem Namen. Wer ocdeck hat, sieht „Läuft lokal bei …“
am Dienst und kann ihn mit „Zurückholen“ ebenfalls zurückholen.

Umleiten ändert den Dienst für alle im Namespace. Mach es nur in Dev-Umgebungen und sag dem Team
Bescheid. Im Schreibschutz geht nur das lokale Starten ohne Umleiten.

## Befehlszeile

| Befehl | Wirkung |
| --- | --- |
| `ocdeck` | startet ocdeck und öffnet die Oberfläche |
| `ocdeck up <profil>` | startet das Profil und wartet, bis alle Forwards stehen |
| `ocdeck down <profil>` | stoppt es |
| `ocdeck status` | zeigt Profile und Forwards |
| `ocdeck local <name>` | bereitet einen lokalen Start vor: Env-Datei, Forwards, auf Wunsch umleiten (läuft in IntelliJ vor dem Start) |
| `ocdeck local <name> --stop` | beendet ihn und holt einen umgeleiteten Dienst zurück in den Cluster |
| `ocdeck open` | öffnet die Oberfläche des laufenden ocdeck |
| `ocdeck quit` | beendet das laufende ocdeck samt Forwards |

`ocdeck up` endet mit einem Fehler, wenn nicht alle Forwards stehen oder die
Properties-Datei nicht geschrieben werden konnte. Ein im Hintergrund gestartetes ocdeck
bleibt bestehen, bis du `ocdeck quit` aufrufst.

Nach einem Update lehnen `ocdeck up` und `ocdeck local` ein noch laufendes ocdeck der alten
Version ab, bis `ocdeck quit` es beendet; erst der nächste Befehl startet die neue. `status`,
`down`, `local <name> --stop` und `open` sprechen das alte weiter an, und auch `ocdeck` ohne
Befehl öffnet dessen Oberfläche.

| Option | Bedeutung |
| --- | --- |
| `--port N` | Port der Oberfläche (Standard 4780, `0` wählt einen freien) |
| `--no-open` | Browser nicht öffnen, nur den Link ausgeben |
| `--oc PFAD` | anderes `oc` verwenden |
| `--config-dir ORDNER` | Ablage von Profilen und Einstellungen (Standard: Einstellungsordner des Systems, Unterordner `ocdeck`) |

Statt der Optionen gehen auch die Umgebungsvariablen `OCDECK_PORT`, `OCDECK_OC` und
`OCDECK_CONFIG_DIR`.

## Properties

Jeder Forward kann eine Zeile für die `application.properties` tragen. Darin gilt:

| Platzhalter | wird ersetzt durch |
| --- | --- |
| `{port}` | den lokalen Port des Forwards |
| `{secret:name/schlüssel}` | den Wert aus einem Secret im Namespace des Profils |
| `{configmap:name/schlüssel}` | den Wert aus einer ConfigMap |

Trägst du im Profil eine Properties-Datei ein, schreibt ocdeck den Block bei jedem
Start des Profils dorthin. Der Pfad ist vollständig (`/…`, auf Windows `C:\…`) oder beginnt
mit `~/` für deinen Benutzerordner. Eine vorhandene Datei wird nur ersetzt, wenn sie von
ocdeck stammt (erste Zeile `# ocdeck:`). So kann eine eigene `application.properties`
nicht versehentlich verloren gehen. Enthält der Block Secret-Werte, ist die Datei nur
für dich lesbar. Nimm eine eigene Datei wie `application-local.properties` und halte
sie aus dem Repository heraus.

## Adressen außerhalb des Clusters

Manche Gegenstellen erreicht nur der Cluster, nicht dein Rechner. Dafür gibt es im Profil
die Zeile „Externe Adresse“: Adresse und Port der Gegenstelle, dazu der Pod, über den die
Verbindung laufen soll (`deploy/…`, `svc/…` oder `pod/…`). Lokal sieht das aus wie jeder
andere Forward: `localhost:PORT`, mit `{port}` in der Property.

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

## Dateien in Pods

ocdeck liest und schreibt Dateien über `oc exec` mit einem kurzen `sh`-Skript im Container,
so wie du es auch von Hand tun würdest. Die Pfade gehen dabei als Argumente an das Skript,
nie in den Skripttext; ein Dateiname wird also nie als Befehl ausgeführt. Jeder Aufruf steht
im Befehlsverlauf.

- Gebraucht werden `sh` und die üblichen Werkzeuge (`stat`, `head`, `cat`). Die gibt es in
  Images auf Basis von Alpine (busybox), Debian, Ubuntu oder Red Hat UBI. Für das Herunterladen
  eines Ordners braucht der Container außerdem `tar`.
- Container ohne Shell, etwa aus distroless-Images, lassen sich nicht ansehen. ocdeck sagt
  das, statt eine leere Liste zu zeigen.
- Die Ansicht zeigt Textdateien bis 2 MB. Größere Dateien und Binärdateien gibt es zum
  Herunterladen, ohne Größengrenze.
- Ein Ordner zeigt höchstens 5000 Einträge.
- ocdeck handelt mit den Rechten des Benutzers im Container. Was der nicht darf, darf ocdeck
  auch nicht. Auf OpenShift ist das meist ein Benutzer ohne Root-Rechte.
- Änderungen an Dateien gelten nur für diesen einen Pod. Wird er neu gestartet, ist alles
  weg, was nicht auf einem Volume liegt. Für dauerhafte Änderungen gehört die Datei in das
  Image, eine ConfigMap oder ein Volume.

## Was den Rechner verlässt

ocdeck selbst baut keine Verbindung nach außen auf: kein Update-Abruf, keine Telemetrie,
keine nachgeladenen Schriften oder Skripte. Oberfläche und Forwards hören nur auf
127.0.0.1. Zum Cluster spricht allein dein `oc`, mit dem Ziel aus deiner kubeconfig.
„Anmelden“ und Route-Links öffnen den Browser auf Adressen des Clusters. Für die Log-Level
schickt ocdeck HTTP-Anfragen an localhost, durch einen `oc port-forward` zum Pod.

Beim Umleiten laufen die Anfragen aus dem Cluster über deinen `oc port-forward` zu deinem
Rechner; der Weiterleiter im Pod spricht nur mit ocdeck. Seine Klasse liegt im Repository, als
Quelltext und übersetzt.

Die Tests halten das fest: `tests/e2e.cjs` schlägt fehl, sobald die Oberfläche etwas
anderes als das lokale ocdeck anspricht, `tests/api.cjs`, sobald ein Port über eine
Netzwerk-Adresse des Rechners erreichbar ist.

Beim Bauen lädt `cargo` die Abhängigkeiten von crates.io (nur beim ersten Mal und wenn
sich `Cargo.lock` ändert). Danach geht es mit `cargo build --release --offline`.

## Bekannte Grenzen

- Beim Beenden (Strg+C, Terminal schließen, `ocdeck quit`) nimmt ocdeck seine Forwards
  mit. Wird es hart abgeschossen (`kill -9`), bleiben die `oc port-forward`-Prozesse
  übrig und halten ihre Ports; ocdeck zeigt dann am Forward, welcher Prozess den Port belegt.
- Benachrichtigungen kommen auf macOS über `osascript` und erscheinen unter dem Namen
  des Skript-Editors. Auf Linux braucht es `notify-send`. Auf Windows kommen sie über
  PowerShell und erscheinen als „Windows PowerShell“; wo PowerShell gesperrt ist, bleiben sie aus.
- Windows: Der Windows-Build wird automatisch gebaut und geprüft, ist aber noch wenig im
  Alltag erprobt. Terminal, Benachrichtigungen und der Hinweis auf belegte Ports nutzen dort
  eigene Wege (ConPTY, PowerShell, `netstat`). Rückmeldungen dazu helfen.
- „Anmelden“ ruft `oc login --web` auf; das verlangt ein `oc` ab Version 4.14.
- Externe Adressen: Der Pod braucht `socat`, `bash` oder `nc`. IPv6-Adressen gehen nicht.
  Ohne socat kostet jede neue Verbindung einen `oc exec`-Aufruf, das ist bei vielen kurzen
  Verbindungen spürbar langsamer.
- Bei HTTPS-Gegenstellen passt das Zertifikat nicht zu `localhost`. Der Client muss dafür
  den Hostnamen der Gegenstelle auf 127.0.0.1 auflösen oder die Prüfung im Testprofil lockern.
- Dateien: siehe [Dateien in Pods](#dateien-in-pods).
- Debuggen: ocdeck nimmt den ersten Container im Pod-Template. Steht `JAVA_TOOL_OPTIONS` dort
  schon anderswo als in `env` (ConfigMap, Secret, `envFrom`, Image), lässt ocdeck die Finger
  davon, damit nichts verdeckt wird. Das Image prüft es mit `printenv` im laufenden Pod; fehlt
  das, bleibt ein Wert aus dem Image unbemerkt. Startet der Container mehrere JVMs, scheitert
  jede weitere am belegten Port 5005.
- Log-Level: Ein Actuator nur über HTTPS oder hinter einer Anmeldung geht nicht. Die Freigabe
  von `/loggers` greift nicht, wenn der Dienst die Freigabe über die Kommandozeile oder einen
  Config-Server setzt; das sagt der Dialog dann. Sie braucht die Übersicht unter `/actuator`.
- Debuggen: Die IDE muss auf ocdeck warten („Listen to remote JVM“). IntelliJ und Eclipse
  können das; eine IDE, die sich nur selbst verbindet, nicht. Setzt ein HorizontalPodAutoscaler
  die Anzahl der Pods wieder hoch, wartet jeder weitere Pod auf einen Debugger.

- Lokal starten: Variablen aus dem Image selbst (`ENV` im Dockerfile) kennt ocdeck nicht;
  mehrzeilige Werte kann die Env-Datei nicht tragen. Eine Adresse wird nur umgeschrieben, wenn
  sie eindeutig auf einen Service zeigt (mit `http://`, Port oder Namespace). Bei HTTPS passt
  das Zertifikat nicht zu `localhost`. Die Run-Konfiguration setzt eine Shell voraus (macOS,
  Linux).
- Umleiten: Der Weiterleiter braucht Java im Image. Fehlt es, holt ocdeck den Dienst gleich
  zurück und sagt das. Ein HorizontalPodAutoscaler oder ein GitOps-Werkzeug wie Argo CD kann
  die Änderung am Deployment wieder zurückdrehen. Nur TCP wird weitergeleitet.

## Fenster mit Icon in der Menüleiste

Unter `app/` liegt eine Hülle, die dieselbe Oberfläche in einem eigenen Fenster zeigt
und die Profile in der Menüleiste zum An- und Ausschalten anbietet:

```sh
cargo run --release -p ocdeck-app
```

Die Hülle ist noch nicht Teil der Releases. Ihr Code besteht die Kompilierprüfung für macOS,
gelaufen ist sie aber noch auf keinem Mac. Downloads aus Pods öffnet sie im Standardbrowser.
Der erprobte Weg ist `ocdeck` mit der Oberfläche im Browser.

## Entwickeln

Ideen für später stehen in [ROADMAP.md](ROADMAP.md).

### Aufbau

- `src/oc.rs` startet `oc` und führt das Befehlsprotokoll. `src/error.rs` ist der Fehlertyp; seine
  Art sagt der Oberfläche, was zu tun ist (etwa neu anmelden), und bestimmt den HTTP-Status.
- `src/kube/` holt Kubernetes-Objekte über `oc` und liest ihr JSON (`mod.rs`); `names.rs` prüft
  Namen und baut die `oc`-Argumente für Workloads und Container. Alles Weitere steht darauf.
- `src/cluster/` baut daraus, was die Oberfläche zeigt: Anmeldung, Kontexte, Namespaces und
  Workloads in `mod.rs`, Pods in `pods.rs`, Services und Routes in `network.rs`, ConfigMaps und
  Secrets in `config.rs`. `diagnose.rs` sagt, warum ein Pod nicht läuft.
- `src/profiles.rs` speichert und prüft die Profile, `src/settings.rs` die Einstellungen;
  `src/disk.rs` schreibt Dateien so, dass nie eine halbe liegen bleibt.
- `src/forward/` überwacht die `oc port-forward`-Prozesse; `supervisor/` ist der Aufpasser je
  Forward, `supervisor/outside.rs` der Weg über einen Pod zu Adressen außerhalb. `src/ports.rs`
  findet freie lokale Ports und sagt, wer einen belegten hält.
- `src/props.rs` füllt die Platzhalter und schreibt die Properties-Datei.
- `src/logs.rs` und `src/shell.rs` sind Logs und Terminal.
- `src/files.rs` sind die Dateien in einem Container.
- `src/rework.rs` ist das Gemeinsame von Debuggen, Umleiten und der Freigabe von `/loggers`: Jedes
  ändert den Workload mit einem Patch und merkt sich den Stand davor in einer Annotation
  (`ocdeck/debug-before`, `ocdeck/local-before`, `ocdeck/exposure-before`); daraus entsteht der
  Patch zum Zurückholen.
- `src/debug/` schaltet den Debug-Agenten ein (`mod.rs`) und verbindet die wartende IDE mit ihm
  (`session.rs`).
- `src/actuator.rs` liest und setzt Log-Level über Spring Boot Actuator und gibt `/loggers` frei.
  `src/http.rs` ist der kleine HTTP-Client dafür und für das laufende ocdeck.
- `src/local/` rechnet die Konfiguration eines Deployments für den Rechner um: Variablen und
  Dateien aus dem Pod (`pod.rs`), JVM-Optionen und Spring-Argumente (`jvm.rs`), Adressen anderer
  Dienste (`addresses.rs`), Pfade (`paths.rs`). `src/intellij.rs` schreibt die
  Run-Konfigurationen, `src/localrun/` richtet die lokalen Starts ein (`setup.rs`) und hält sie.
- `src/takeover/` leitet die Anfragen aus dem Cluster um; `relay/OcdeckRelay.java` ist der
  Weiterleiter im Pod, `tunnel.rs` seine Gegenstelle auf dem Rechner. Nach einer Änderung neu übersetzen:
  `javac --release 8 -d relay relay/OcdeckRelay.java` (die Prüfung in GitHub Actions vergleicht).
- `src/hosts.rs` macht Kafka aus dem Cluster erreichbar; `agent/` ist der Java-Agent dafür. Nach
  einer Änderung neu übersetzen: `javac --release 8 -d agent agent/OcdeckHosts.java` und
  `javac --release 18 -cp agent -d agent agent/OcdeckResolver.java`.
- `src/watch.rs` und `src/notify.rs` melden Probleme, `src/events.rs` sind die Ereignisse an die
  Oberfläche.
- `src/server/` ist die lokale Schnittstelle (nur 127.0.0.1, mit Token): `mod.rs` hält die Routen,
  die Zugangsprüfung und die beiden Wege, die ihren Zugang selbst prüfen (Terminal und
  Herunterladen). `scope.rs` prüft, worauf sich eine Anfrage bezieht, bevor etwas davon an `oc`
  geht; die übrigen Dateien sind die Handler je Bereich.
- `src/app.rs` ist das laufende ocdeck: was die Schnittstelle und die Abläufe im Hintergrund
  gemeinsam brauchen. `src/lib.rs` verdrahtet alles.
- `src/runtime.rs` und `src/main.rs` sind die Befehlszeile.
- `ui/` ist die Oberfläche (Svelte); ihr Build wird in das Programm eingebettet.
- `app/` ist die Fenster-Hülle (Tauri).

### Oberfläche ändern

Für Änderungen unter `ui/` brauchst du Node.js:

```sh
cd ui && npm install && npm run check && npm run build
```

Danach `ui/dist` mit committen. Die Prüfung in GitHub Actions baut die Oberfläche neu und
schlägt fehl, wenn `ui/dist` nicht zum Quelltext passt.

### Testen

Die Tests laufen gegen einen kleinen Übungs-Cluster (kind in Docker) mit Demo-Diensten.
Alles dafür landet unter `.dev/`; deine `~/.kube/config` bleibt unberührt.

```sh
dev/cluster-up.sh        # Übungs-Cluster anlegen oder wieder starten
cargo test               # Tests des Kerns
node tests/api.cjs       # Schnittstelle und Befehlszeile gegen den Übungs-Cluster
node tests/local.cjs     # Lokal starten und Umleiten, mit einer echten JVM auf dem Rechner
node tests/kafka.cjs     # Kafka mit mTLS im Cluster, ein echter Kafka-Client auf dem Rechner
node tests/e2e.cjs       # bedient die echte Oberfläche gegen den Übungs-Cluster
dev/cluster-stop.sh      # Übungs-Cluster anhalten
dev/cluster-down.sh      # Übungs-Cluster ganz entfernen
```

Der Oberflächen-Test braucht `playwright-core` (Pfad in `PLAYWRIGHT_CORE`) und einen
Chromium (Pfad in `CHROMIUM_BIN`). Er legt Bildschirmfotos ab (Ordner in `SHOTS`).
Der Kafka-Test erzeugt seine Zertifikate selbst (`openssl`, `keytool`) und prüft mit Docker
zusätzlich Java 11 und 17.
`dev/make-icons.py` erzeugt die Icons der Fenster-Hülle.

### Eine Version veröffentlichen

1. Version in `Cargo.toml`, `app/Cargo.toml` und `app/tauri.conf.json` erhöhen, einmal
   `cargo build` (damit `Cargo.lock` mitzieht) und committen.
2. Nach `main` pushen.

Den Rest erledigen die Abläufe: Gitea legt den Tag `v<Version>` an (`.gitea/workflows/tag.yml`),
der Spiegel bringt ihn zu GitHub, und GitHub Actions baut ocdeck für Linux, macOS und Windows
und legt ein Release mit den Archiven und ihren Prüfsummen an. Passen die Versionen in den vier
Dateien nicht zusammen, legt Gitea keinen Tag an.

Gebaut wird erst, wenn alle Prüfungen aus `.github/workflows/ci.yml` für genau diesen Stand
bestehen. Scheitert eine, bleibt der Tag ohne Release stehen, und Gitea legt ihn nicht neu an.
War es ein Aussetzer, startest du den Ablauf „Release“ auf GitHub neu; muss der Code geändert
werden, erhöhst du die Version und fängst bei Schritt 1 an.

## Lizenz

© 2026 John Söllner. ocdeck steht unter der MIT-Lizenz, siehe [LICENSE](LICENSE).
