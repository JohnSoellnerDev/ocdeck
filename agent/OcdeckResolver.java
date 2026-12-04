import java.net.InetAddress;
import java.net.UnknownHostException;
import java.net.spi.InetAddressResolver;
import java.net.spi.InetAddressResolverProvider;
import java.util.stream.Stream;

/**
 * Ab Java 18: die Namen aus dem Cluster über die offizielle Schnittstelle (JEP 418). Der
 * ServiceLoader findet die Klasse im Jar des Agenten (siehe OcdeckHosts); alle anderen Namen
 * gehen an die eingebaute Auflösung der JVM. Übersetzt mit `javac --release 18`.
 */
public final class OcdeckResolver extends InetAddressResolverProvider {
    @Override
    public InetAddressResolver get(Configuration configuration) {
        final InetAddressResolver builtin = configuration.builtinResolver();
        return new InetAddressResolver() {
            @Override
            public Stream<InetAddress> lookupByName(String host, LookupPolicy policy) throws UnknownHostException {
                byte[] ip = OcdeckHosts.lookup(host);
                if (ip != null && (policy.characteristics() & LookupPolicy.IPV4) != 0) {
                    return Stream.of(InetAddress.getByAddress(host, ip));
                }
                return builtin.lookupByName(host, policy);
            }

            @Override
            public String lookupByAddress(byte[] addr) throws UnknownHostException {
                return builtin.lookupByAddress(addr);
            }
        };
    }

    @Override
    public String name() {
        return "ocdeck";
    }
}
