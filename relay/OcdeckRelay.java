import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingDeque;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Der Weiterleiter von ocdeck. Er läuft im Pod an Stelle der App, lauscht auf ihren Ports und gibt
 * jede Verbindung an ocdeck auf dem Rechner des Entwicklers weiter, der sie an die lokal laufende
 * App reicht. Andere Pods und der Service merken davon nichts.
 *
 * Aufruf: java -cp ORDNER OcdeckRelay TUNNEL HEALTH READY PORT...
 *
 * TUNNEL: Hier verbindet sich ocdeck über `oc port-forward`, nur auf 127.0.0.1; andere Pods kommen
 * nicht heran. ocdeck hält einige Verbindungen offen. Jede dient einer Verbindung zur App, danach
 * wird sie geschlossen. Auf einer wartenden Verbindung schickt der Weiterleiter:
 *   0x00          Lebenszeichen, damit nichts unterwegs die ruhende Verbindung schließt,
 *   0x01 HI LO    neue Verbindung für Port HI*256+LO der App,
 *   0x02 HI LO    Frage, ob die App auf diesem Port erreichbar ist.
 * ocdeck antwortet mit einem Byte: 0x01 ja (bei 0x01 folgen dann die Daten in beide Richtungen),
 * 0x00 nein. Nach einer Frage (0x02) wartet die Verbindung weiter.
 *
 * HEALTH: Die Readiness-Probe des Pods fragt GET /ocdeck/ready. Bereit ist der Pod nur, wenn ocdeck
 * verbunden ist und die lokale App auf Port READY antwortet. So bedient der alte Pod die Anfragen,
 * bis die App auf dem Rechner läuft, und ein Pod ohne erreichbare App bekommt keine Anfragen.
 *
 * Läuft mit Java 8 und neuer, ohne weitere Bibliotheken; übersetzt mit `javac --release 8`.
 */
public final class OcdeckRelay {
    /** Was der Weiterleiter auf einer wartenden Verbindung schickt, wie in `takeover/tunnel.rs`. */
    static final int PING = 0, CONNECT = 1, PROBE = 2;
    /** Die Antwort von ocdeck, wie in `takeover/tunnel.rs`. */
    static final int NO = 0, YES = 1;
    /** So lange wartet der Weiterleiter auf die Antwort zu einer neuen Verbindung. */
    static final long CONNECT_WAIT_MS = 10000;
    /**
     * So lange wartet der Weiterleiter auf die Antwort zu einer Probe, danach schließt er den Tunnel.
     * Länger als ocdeck versucht, die App zu erreichen (`CONNECT_LOCAL` in `takeover/tunnel.rs`).
     */
    static final long PROBE_WAIT_MS = 2500;
    /** Verbindungen von ocdeck, die auf eine Aufgabe warten. */
    static final LinkedBlockingDeque<OcdeckRelay> IDLE = new LinkedBlockingDeque<OcdeckRelay>();
    /** Offene Verbindungen von ocdeck, wartend oder in Gebrauch. */
    static final AtomicInteger LIVE = new AtomicInteger();
    /**
     * So lange nimmt der Weiterleiter nach dem Signal zum Beenden noch Anfragen an: länger, als die
     * Knoten meist brauchen, um den Pod aus dem Service zu nehmen, und deutlich unter der Frist, die
     * Kubernetes einem Pod ohne eigene Angabe bis zum Abbruch lässt (30 s).
     */
    static final long LINGER_MS = 8000;
    static volatile int readyPort;

    public static void main(String[] args) throws Exception {
        if (args.length < 4) {
            System.err.println("Aufruf: OcdeckRelay TUNNEL HEALTH READY PORT...");
            System.exit(2);
        }
        int tunnelPort = Integer.parseInt(args[0]);
        int healthPort = Integer.parseInt(args[1]);
        readyPort = Integer.parseInt(args[2]);
        List<Integer> ports = new ArrayList<Integer>();
        for (int i = 3; i < args.length; i++) ports.add(Integer.parseInt(args[i]));

        final ServerSocket tunnels = new ServerSocket(tunnelPort, 64, InetAddress.getByName("127.0.0.1"));
        final ServerSocket health = new ServerSocket(healthPort, 16);
        List<ServerSocket> apps = new ArrayList<ServerSocket>();
        for (int port : ports) apps.add(new ServerSocket(port, 128));

        start("tunnel", () -> acceptTunnels(tunnels));
        start("health", () -> acceptHealth(health));
        for (final ServerSocket app : apps) start("port-" + app.getLocalPort(), () -> acceptClients(app));
        // Beim Beenden des Pods noch weiterarbeiten (siehe LINGER_MS).
        Runtime.getRuntime().addShutdownHook(new Thread(OcdeckRelay::linger, "ocdeck-linger"));
        log("lauscht auf Port " + join(ports) + " und wartet auf ocdeck.");
        while (true) {
            Thread.sleep(20000);
            for (OcdeckRelay t : IDLE.toArray(new OcdeckRelay[0])) t.ping();
        }
    }

    static void acceptTunnels(ServerSocket server) {
        while (true) {
            try {
                Socket s = server.accept();
                s.setTcpNoDelay(true);
                OcdeckRelay t = new OcdeckRelay(s);
                if (LIVE.getAndIncrement() == 0) log("ocdeck ist verbunden. Anfragen gehen an die App auf dem Rechner des Entwicklers.");
                IDLE.addLast(t);
                start("tunnel-reader", t::read);
            } catch (IOException e) {
                pause();
            }
        }
    }

    static void acceptClients(ServerSocket server) {
        final int port = server.getLocalPort();
        while (true) {
            try {
                final Socket client = server.accept();
                start("client", () -> serve(client, port));
            } catch (IOException e) {
                pause();
            }
        }
    }

    /** Eine Verbindung aus dem Cluster: über einen freien Tunnel zur App auf dem Rechner. */
    static void serve(Socket client, int port) {
        try {
            client.setTcpNoDelay(true);
            for (int attempt = 0; attempt < 3; attempt++) {
                OcdeckRelay t = IDLE.pollFirst(3, TimeUnit.SECONDS);
                if (t == null) break;
                int answer = t.ask(CONNECT, port, CONNECT_WAIT_MS);
                if (answer < 0) continue;
                // Die Verbindung dient jetzt dieser einen Anfrage oder wird geschlossen; ocdeck öffnet eine neue.
                if (answer == YES) {
                    pipe(client, t.socket, t::close);
                    return;
                }
                t.close();
                break;
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } catch (IOException e) {
            // Der Client ist schon weg.
        }
        closeQuietly(client);
    }

    /**
     * Warum der Pod nicht bereit ist, oder null, wenn die App auf dem Rechner antwortet. Fragt über
     * einen freien Tunnel, der danach weiter wartet. Das dauert meist Millisekunden; nur wenn Tunnel
     * gerade abbrechen, kann es länger dauern, als die Readiness-Probe wartet (`timeoutSeconds` in
     * `takeover/mod.rs`). Das zählt dann als ein Fehlschlag.
     */
    static String notReady() throws InterruptedException {
        for (int attempt = 0; attempt < 2; attempt++) {
            OcdeckRelay t = IDLE.pollFirst(2, TimeUnit.SECONDS);
            if (t == null) break;
            int answer = t.ask(PROBE, readyPort, PROBE_WAIT_MS);
            if (answer < 0) continue;
            t.release();
            IDLE.addFirst(t);
            return answer == YES ? null : "Die App antwortet nicht\n";
        }
        return LIVE.get() == 0 ? "ocdeck ist nicht verbunden\n" : "Alle Verbindungen von ocdeck sind belegt\n";
    }

    static void acceptHealth(ServerSocket server) {
        while (true) {
            try {
                final Socket s = server.accept();
                start("health-check", () -> answerHealth(s));
            } catch (IOException e) {
                pause();
            }
        }
    }

    static void answerHealth(Socket s) {
        try {
            s.setSoTimeout(5000);
            String request = readHead(s.getInputStream());
            String problem = request.startsWith("GET /ocdeck/ready") ? notReady() : "Unbekannte Anfrage\n";
            boolean ready = problem == null;
            byte[] bytes = (ready ? "bereit\n" : problem).getBytes(StandardCharsets.UTF_8);
            String head = "HTTP/1.1 " + (ready ? "200 OK" : "503 Service Unavailable") + "\r\nContent-Type: text/plain; charset=utf-8\r\n"
                    + "Content-Length: " + bytes.length + "\r\nConnection: close\r\n\r\n";
            OutputStream out = s.getOutputStream();
            out.write(head.getBytes(StandardCharsets.US_ASCII));
            out.write(bytes);
            out.flush();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } catch (IOException e) {
            // Die Probe hat aufgegeben.
        }
        closeQuietly(s);
    }

    static String readHead(InputStream in) throws IOException {
        StringBuilder sb = new StringBuilder();
        while (sb.length() < 4096) {
            int b = in.read();
            if (b < 0) break;
            sb.append((char) b);
            if (sb.length() >= 4 && sb.substring(sb.length() - 4).equals("\r\n\r\n")) break;
        }
        return sb.toString();
    }

    /** Daten in beide Richtungen, bis beide Seiten fertig sind; dann `done`. */
    static void pipe(final Socket a, final Socket b, final Runnable done) {
        final AtomicInteger open = new AtomicInteger(2);
        start("pipe", () -> copy(a, b, open, done));
        copy(b, a, open, done);
    }

    static void copy(Socket from, Socket to, AtomicInteger open, Runnable done) {
        byte[] buffer = new byte[16384];
        try {
            InputStream in = from.getInputStream();
            OutputStream out = to.getOutputStream();
            int n;
            while ((n = in.read(buffer)) >= 0) {
                out.write(buffer, 0, n);
                out.flush();
            }
            to.shutdownOutput();
        } catch (IOException e) {
            closeQuietly(from);
            closeQuietly(to);
        }
        if (open.decrementAndGet() == 0) {
            closeQuietly(from);
            closeQuietly(to);
            done.run();
        }
    }

    // Eine Instanz ist eine Verbindung von ocdeck (ein Tunnel). Alles steht in einer Klasse, damit
    // eine einzige .class-Datei genügt: Namen mit `$` sind in einer ConfigMap nicht erlaubt.

    final Socket socket;
    private BlockingQueue<Integer> waiting;
    private int waitingFor;
    /** Die Verbindung hat eine Aufgabe; kein Lebenszeichen darf mehr hinein. */
    private boolean assigned;
    private boolean dead;

    OcdeckRelay(Socket socket) {
        this.socket = socket;
    }

    /** Der Leser merkt, wenn ocdeck die Verbindung schließt, und liefert die Antworten. */
    void read() {
        try {
            InputStream in = socket.getInputStream();
            while (true) {
                int b = in.read();
                BlockingQueue<Integer> answer;
                int kind;
                synchronized (this) {
                    answer = waiting;
                    kind = waitingFor;
                    waiting = null;
                }
                if (b < 0 || answer == null) throw new IOException("Tunnel zu");
                answer.offer(b);
                // Ab hier lesen die Daten der Verbindung selbst.
                if (kind == CONNECT) return;
            }
        } catch (IOException e) {
            close();
        }
    }

    /** Schickt eine Aufgabe und wartet auf die Antwort: YES, NO oder -1, wenn der Tunnel weg ist. */
    int ask(int kind, int port, long timeoutMs) throws InterruptedException {
        BlockingQueue<Integer> answer = new ArrayBlockingQueue<Integer>(1);
        boolean sent;
        synchronized (this) {
            if (dead) return -1;
            assigned = true;
            waiting = answer;
            waitingFor = kind;
            try {
                OutputStream out = socket.getOutputStream();
                out.write(new byte[] {(byte) kind, (byte) (port >> 8), (byte) port});
                out.flush();
                sent = true;
            } catch (IOException e) {
                waiting = null;
                sent = false;
            }
        }
        if (!sent) {
            close();
            return -1;
        }
        Integer got = answer.poll(timeoutMs, TimeUnit.MILLISECONDS);
        if (got == null || got < 0) {
            close();
            return -1;
        }
        return got == YES ? YES : NO;
    }

    /** Nach einer Frage wartet die Verbindung wieder auf eine Aufgabe. */
    synchronized void release() {
        assigned = false;
    }

    synchronized void ping() {
        if (dead || assigned) return;
        try {
            OutputStream out = socket.getOutputStream();
            out.write(PING);
            out.flush();
        } catch (IOException e) {
            closeQuietly(socket);
        }
    }

    /** Die Verbindung ist zu Ende: abgebrochen oder nach ihrer Aufgabe. */
    void close() {
        if (!finish()) return;
        closeQuietly(socket);
        if (LIVE.decrementAndGet() == 0) log("ocdeck ist nicht mehr verbunden. Anfragen scheitern, bis es sich wieder verbindet.");
    }

    private boolean finish() {
        BlockingQueue<Integer> answer;
        synchronized (this) {
            if (dead) return false;
            dead = true;
            answer = waiting;
            waiting = null;
        }
        if (answer != null) answer.offer(-1);
        IDLE.remove(this);
        return true;
    }

    static void start(String name, Runnable task) {
        Thread t = new Thread(task, "ocdeck-" + name);
        t.setDaemon(true);
        t.start();
    }

    static void linger() {
        try {
            Thread.sleep(LINGER_MS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    static void pause() {
        try {
            Thread.sleep(200);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    static void closeQuietly(Socket s) {
        try {
            s.close();
        } catch (IOException e) {
            // Schon zu.
        }
    }

    static String join(List<Integer> ports) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < ports.size(); i++) sb.append(i == 0 ? "" : ", ").append(ports.get(i));
        return sb.toString();
    }

    static void log(String message) {
        System.out.println("ocdeck-relay: " + message);
        System.out.flush();
    }
}
