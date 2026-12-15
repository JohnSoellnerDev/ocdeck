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
 * Makes names from the cluster point to ocdeck in the local app, like the Kafka brokers
 * (kafka-0.kafka-brokers.ns.svc). The JVM resolves all other names as usual.
 *
 * Usage: -javaagent:ocdeck-hosts.jar=FILE, where the file has lines like /etc/hosts
 * ("127.0.0.1 name1 name2"). The connections stay as they are, TLS with a check of the name
 * included, because the app connects with the real name. ocdeck passes them on to the right pod.
 *
 * From Java 18 on this goes through the official interface (OcdeckResolver, found by the
 * ServiceLoader). Older versions have none. There the agent puts a proxy in front of the JVM's name
 * service (Java 9 to 17) or adds itself to its list (Java 8).
 *
 * Runs with Java 8 and newer, without other libraries. Compiled with `javac --release 8`.
 */
public final class OcdeckHosts {
    /** Name (lowercase, without a trailing dot) to address. */
    static final Map<String, byte[]> HOSTS = new HashMap<String, byte[]>();

    public static void premain(String args, Instrumentation inst) {
        try {
            load(args);
        } catch (Exception e) {
            System.err.println("ocdeck: The names from the cluster could not be read (" + args + "): " + e);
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
            System.err.println("ocdeck: Names from the cluster can't be redirected in this JVM: " + t);
        }
    }

    /** The address for a name from the cluster, otherwise null. */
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

    /** Java 9 to 17: a proxy in front of the name service (InetAddress.nameService). */
    static void java9(Instrumentation inst) throws Exception {
        // Open java.net to the agent (Instrumentation.redefineModule, through reflection because this is compiled for Java 8).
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

    /** Java 8: first in the list of name services (InetAddress.nameServices). */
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
                    throw new UnknownHostException((String) a[0]); // That way InetAddress asks the next name service.
                }
                if (m.getName().equals("getHostByAddr")) throw new UnknownHostException(); // same here
                return m.invoke(this, a); // What is left are the proxy's equals, hashCode and toString.
            }
        });
        services.add(0, mine);
    }
}
