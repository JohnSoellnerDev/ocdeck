import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.net.InetAddress;
import java.net.UnknownHostException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Lässt Namen aus dem Cluster in der lokalen App auf ocdeck zeigen, etwa die Broker von Kafka
 * (kafka-0.kafka-brokers.ns.svc). Alle anderen Namen löst die JVM wie immer auf.
 *
 * Aufruf: -javaagent:ocdeck-hosts.jar=DATEI, die Datei mit Zeilen wie in /etc/hosts
 * ("127.0.0.1 name1 name2"). Die Verbindungen bleiben, wie sie sind: TLS mit Prüfung des Namens,
 * denn die App verbindet sich mit dem echten Namen; ocdeck reicht sie an den richtigen Pod weiter.
 *
 * Ab Java 18 über die offizielle Schnittstelle (OcdeckResolver, per ServiceLoader). Davor gibt es
 * keine; dort setzt der Agent einen Vermittler vor den Namensdienst der JVM (Java 9 bis 17) oder
 * reiht sich in dessen Liste ein (Java 8).
 *
 * Läuft mit Java 8 und neuer, ohne weitere Bibliotheken; übersetzt mit `javac --release 8`.
 */
public final class OcdeckHosts {
    /** Name (klein, ohne Punkt am Ende) auf Adresse. */
    static final Map<String, byte[]> HOSTS = new HashMap<String, byte[]>();

    public static void premain(String args, Instrumentation inst) {
        try {
            load(args);
        } catch (Exception e) {
            System.err.println("ocdeck: Die Namen aus dem Cluster ließen sich nicht lesen (" + args + "): " + e);
            return;
        }
        int feature = feature();
        if (feature >= 18) {
            return;
        }
        try {
            if (feature >= 9) {
                java9(inst);
            } else {
                java8();
            }
        } catch (Throwable t) {
            System.err.println("ocdeck: Namen aus dem Cluster lassen sich in dieser JVM nicht umleiten: " + t);
        }
    }

    /** Die Adresse für einen Namen aus dem Cluster, sonst null. */
    static byte[] lookup(String host) {
        if (host == null) return null;
        String key = host.toLowerCase(Locale.ROOT);
        if (key.endsWith(".")) key = key.substring(0, key.length() - 1);
        synchronized (HOSTS) {
            return HOSTS.get(key);
        }
    }

    static void load(String file) throws Exception {
        if (file == null || file.isEmpty()) return;
        BufferedReader in = new BufferedReader(new InputStreamReader(Files.newInputStream(Paths.get(file)), StandardCharsets.UTF_8));
        try {
            String line;
            while ((line = in.readLine()) != null) {
                int hash = line.indexOf('#');
                if (hash >= 0) line = line.substring(0, hash);
                String[] parts = line.trim().split("\\s+");
                if (parts.length < 2) continue;
                byte[] ip = ipv4(parts[0]);
                if (ip == null) continue;
                synchronized (HOSTS) {
                    for (int i = 1; i < parts.length; i++) HOSTS.put(parts[i].toLowerCase(Locale.ROOT), ip);
                }
            }
        } finally {
            in.close();
        }
    }

    static byte[] ipv4(String text) {
        String[] parts = text.split("\\.");
        if (parts.length != 4) return null;
        byte[] ip = new byte[4];
        try {
            for (int i = 0; i < 4; i++) {
                int n = Integer.parseInt(parts[i]);
                if (n < 0 || n > 255) return null;
                ip[i] = (byte) n;
            }
        } catch (NumberFormatException e) {
            return null;
        }
        return ip;
    }

    static int feature() {
        String v = System.getProperty("java.specification.version", "1.8");
        if (v.startsWith("1.")) v = v.substring(2);
        int dot = v.indexOf('.');
        try {
            return Integer.parseInt(dot >= 0 ? v.substring(0, dot) : v);
        } catch (NumberFormatException e) {
            return 8;
        }
    }

    /** Java 9 bis 17: ein Vermittler vor dem Namensdienst (InetAddress.nameService). */
    static void java9(Instrumentation inst) throws Exception {
        // java.net für den Agenten öffnen (Instrumentation.redefineModule, über Reflexion: übersetzt für Java 8).
        Method getModule = Class.class.getMethod("getModule");
        Object base = getModule.invoke(InetAddress.class);
        Object mine = getModule.invoke(OcdeckHosts.class);
        Class<?> module = Class.forName("java.lang.Module");
        Method redefine = Instrumentation.class.getMethod("redefineModule", module, java.util.Set.class, Map.class, Map.class, java.util.Set.class, Map.class);
        redefine.invoke(inst, base, Collections.emptySet(), Collections.emptyMap(),
                Collections.singletonMap("java.net", Collections.singleton(mine)), Collections.emptySet(), Collections.emptyMap());

        final Class<?> service = Class.forName("java.net.InetAddress$NameService");
        final Field field = InetAddress.class.getDeclaredField("nameService");
        field.setAccessible(true);
        final Object original = field.get(null);
        Object proxy = Proxy.newProxyInstance(service.getClassLoader(), new Class<?>[] {service}, new InvocationHandler() {
            public Object invoke(Object p, Method m, Object[] a) throws Throwable {
                if (m.getName().equals("lookupAllHostAddr") && a != null && a.length == 1) {
                    byte[] ip = lookup((String) a[0]);
                    if (ip != null) return new InetAddress[] {InetAddress.getByAddress((String) a[0], ip)};
                }
                m.setAccessible(true);
                try {
                    return m.invoke(original, a);
                } catch (InvocationTargetException e) {
                    throw e.getCause();
                }
            }
        });
        field.set(null, proxy);
    }

    /** Java 8: vorn in die Liste der Namensdienste (InetAddress.nameServices). */
    @SuppressWarnings("unchecked")
    static void java8() throws Exception {
        Class<?> service = Class.forName("sun.net.spi.nameservice.NameService");
        Field field = InetAddress.class.getDeclaredField("nameServices");
        field.setAccessible(true);
        List<Object> services = (List<Object>) field.get(null);
        Object mine = Proxy.newProxyInstance(OcdeckHosts.class.getClassLoader(), new Class<?>[] {service}, new InvocationHandler() {
            public Object invoke(Object p, Method m, Object[] a) throws Throwable {
                if (m.getName().equals("lookupAllHostAddr") && a != null && a.length == 1) {
                    byte[] ip = lookup((String) a[0]);
                    if (ip != null) return new InetAddress[] {InetAddress.getByAddress((String) a[0], ip)};
                    throw new UnknownHostException((String) a[0]); // So fragt InetAddress den nächsten Namensdienst.
                }
                if (m.getName().equals("getHostByAddr")) throw new UnknownHostException(); // ebenso
                return m.invoke(this, a); // Übrig sind equals, hashCode und toString des Proxys.
            }
        });
        services.add(0, mine);
    }
}
