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
 * ocdeck's relay. It runs in the pod in place of the app, listens on the app's ports and hands every
 * connection to ocdeck on the developer's machine, which passes it on to the app running locally.
 * Other pods and the Service notice nothing of this.
 *
 * Usage: java -cp FOLDER OcdeckRelay TUNNEL HEALTH READY PORT...
 *
 * TUNNEL: ocdeck connects here through `oc port-forward`, only on 127.0.0.1, so other pods can't
 * reach it. ocdeck keeps a few connections open. Each one serves one connection to the app and is
 * closed afterwards. On a waiting connection the relay sends:
 *   0x00          sign of life, so nothing on the way closes the idle connection
 *   0x01 HI LO    new connection for port HI*256+LO of the app
 *   0x02 HI LO    question whether the app can be reached on this port
 * ocdeck answers with one byte, 0x01 for yes (after 0x01 the data follows in both directions) or
 * 0x00 for no. After a question (0x02) the connection keeps waiting.
 *
 * HEALTH: The pod's readiness probe asks GET /ocdeck/ready. The pod is only ready when ocdeck is
 * connected and the local app answers on port READY. So the old pod serves the requests until the
 * app runs on the machine, and a pod without a reachable app gets no requests.
 *
 * Runs with Java 8 and newer, without other libraries. Compiled with `javac --release 8`.
 */
public final class OcdeckRelay {
    /** What the relay sends on a waiting connection, as in `takeover/tunnel.rs`. */
    static final int PING = 0, CONNECT = 1, PROBE = 2;
    /** ocdeck's answer, as in `takeover/tunnel.rs`. */
    static final int NO = 0, YES = 1;
    /** How long the relay waits for the answer to a new connection. */
    static final long CONNECT_WAIT_MS = 10000;
    /**
     * How long the relay waits for the answer to a probe before it closes the tunnel. Longer than
     * ocdeck tries to reach the app (`CONNECT_LOCAL` in `takeover/tunnel.rs`).
     */
    static final long PROBE_WAIT_MS = 2500;
    /** Connections from ocdeck that wait for a task. */
    static final LinkedBlockingDeque<OcdeckRelay> IDLE = new LinkedBlockingDeque<OcdeckRelay>();
    /** Open connections from ocdeck, waiting or in use. */
    static final AtomicInteger LIVE = new AtomicInteger();
    /**
     * How long the relay still accepts requests after the signal to stop. That is longer than the
     * nodes usually need to take the pod out of the Service, and well under the time Kubernetes gives
     * a pod without its own setting before it kills it (30 s).
     */
    static final long LINGER_MS = 8000;
    static volatile int readyPort;

    public static void main(String[] args) throws Exception {
        if (args.length < 4) {
            System.err.println("Usage: OcdeckRelay TUNNEL HEALTH READY PORT...");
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
        // Keep working for a while when the pod stops (see LINGER_MS).
        Runtime.getRuntime().addShutdownHook(new Thread(OcdeckRelay::linger, "ocdeck-linger"));
        log("listening on port " + join(ports) + " and waiting for ocdeck.");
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
                if (LIVE.getAndIncrement() == 0) log("ocdeck is connected. Requests go to the app on the developer's machine.");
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

    /** A connection from the cluster. It goes through a free tunnel to the app on the machine. */
    static void serve(Socket client, int port) {
        try {
            client.setTcpNoDelay(true);
            for (int attempt = 0; attempt < 3; attempt++) {
                OcdeckRelay t = IDLE.pollFirst(3, TimeUnit.SECONDS);
                if (t == null) break;
                int answer = t.ask(CONNECT, port, CONNECT_WAIT_MS);
                if (answer < 0) continue;
                // The connection now serves this one request or gets closed. ocdeck opens a new one.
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
            // The client is gone already.
        }
        closeQuietly(client);
    }

    /**
     * Why the pod is not ready, or null if the app on the machine answers. Asks through a free
     * tunnel, which keeps waiting afterwards. That usually takes milliseconds. Only while tunnels are
     * breaking off can it take longer than the readiness probe waits (`timeoutSeconds` in
     * `takeover/mod.rs`). That then counts as one failure.
     */
    static String notReady() throws InterruptedException {
        for (int attempt = 0; attempt < 2; attempt++) {
            OcdeckRelay t = IDLE.pollFirst(2, TimeUnit.SECONDS);
            if (t == null) break;
            int answer = t.ask(PROBE, readyPort, PROBE_WAIT_MS);
            if (answer < 0) continue;
            t.release();
            IDLE.addFirst(t);
            return answer == YES ? null : "The app doesn't answer\n";
        }
        return LIVE.get() == 0 ? "ocdeck is not connected\n" : "All connections from ocdeck are busy\n";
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
            String problem = request.startsWith("GET /ocdeck/ready") ? notReady() : "Unknown request\n";
            boolean ready = problem == null;
            byte[] bytes = (ready ? "ready\n" : problem).getBytes(StandardCharsets.UTF_8);
            String head = "HTTP/1.1 " + (ready ? "200 OK" : "503 Service Unavailable") + "\r\nContent-Type: text/plain; charset=utf-8\r\n"
                    + "Content-Length: " + bytes.length + "\r\nConnection: close\r\n\r\n";
            OutputStream out = s.getOutputStream();
            out.write(head.getBytes(StandardCharsets.US_ASCII));
            out.write(bytes);
            out.flush();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } catch (IOException e) {
            // The probe gave up.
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

    /** Data in both directions until both sides are done, then `done`. */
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

    // An instance is one connection from ocdeck (one tunnel). Everything is in one class so that a
    // single .class file is enough. Names with `$` are not allowed in a ConfigMap.

    final Socket socket;
    private BlockingQueue<Integer> waiting;
    private int waitingFor;
    /** The connection has a task. No sign of life may go into it anymore. */
    private boolean assigned;
    private boolean dead;

    OcdeckRelay(Socket socket) {
        this.socket = socket;
    }

    /** The reader notices when ocdeck closes the connection, and delivers the answers. */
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
                if (b < 0 || answer == null) throw new IOException("Tunnel closed");
                answer.offer(b);
                // From here on the pipe reads the connection's data.
                if (kind == CONNECT) return;
            }
        } catch (IOException e) {
            close();
        }
    }

    /** Sends a task and waits for the answer. Returns YES, NO, or -1 if the tunnel is gone. */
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

    /** After a question the connection waits for a task again. */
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

    /** The connection is over, because it broke off or finished its task. */
    void close() {
        if (!finish()) return;
        closeQuietly(socket);
        if (LIVE.decrementAndGet() == 0) log("ocdeck is no longer connected. Requests fail until it connects again.");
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
            // Already closed.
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
