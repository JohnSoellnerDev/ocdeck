// A Kafka client as in a Spring Boot service. It reads the settings from the variables that
// Spring Boot reads for `spring.kafka.*`, writes a message and reads it back.
// Prints "OK <message>" or "ERROR <reason>".
//
// Spring Boot binds SPRING_KAFKA_SSL_KEY_STORE_LOCATION to spring.kafka.ssl.key-store-location,
// SPRING_KAFKA_PROPERTIES_A_B to spring.kafka.properties[a.b], and the keys from
// SPRING_APPLICATION_JSON like properties (SPRING_APPLICATION_JSON wins). This client copies that
// without Spring, so the test checks the real Kafka client against the real broker.
import java.time.Duration;
import java.util.*;
import java.util.regex.*;
import org.apache.kafka.clients.consumer.*;
import org.apache.kafka.clients.producer.*;
import org.apache.kafka.common.serialization.*;

public class KafkaCheck {
    static final String PROPERTIES_PREFIX = "SPRING_KAFKA_PROPERTIES_";

    static String env(String name) {
        String v = System.getenv(name);
        return v == null || v.isEmpty() ? null : v;
    }

    static void put(Properties p, String key, String value) {
        if (value != null) p.put(key, value.startsWith("file:") ? value.substring(5) : value);
    }

    public static void main(String[] args) throws Exception {
        Properties p = new Properties();
        put(p, "bootstrap.servers", env("SPRING_KAFKA_BOOTSTRAP_SERVERS"));
        put(p, "security.protocol", env("SPRING_KAFKA_SECURITY_PROTOCOL"));
        put(p, "ssl.keystore.type", env("SPRING_KAFKA_SSL_KEY_STORE_TYPE"));
        put(p, "ssl.keystore.location", env("SPRING_KAFKA_SSL_KEY_STORE_LOCATION"));
        put(p, "ssl.keystore.password", env("SPRING_KAFKA_SSL_KEY_STORE_PASSWORD"));
        put(p, "ssl.key.password", env("SPRING_KAFKA_SSL_KEY_PASSWORD"));
        put(p, "ssl.truststore.type", env("SPRING_KAFKA_SSL_TRUST_STORE_TYPE"));
        put(p, "ssl.truststore.location", env("SPRING_KAFKA_SSL_TRUST_STORE_LOCATION"));
        put(p, "ssl.truststore.password", env("SPRING_KAFKA_SSL_TRUST_STORE_PASSWORD"));
        // spring.kafka.properties.* from variables (map keys are lower case, _ becomes .) ...
        for (Map.Entry<String, String> e : System.getenv().entrySet()) {
            if (e.getKey().startsWith(PROPERTIES_PREFIX)) {
                p.put(e.getKey().substring(PROPERTIES_PREFIX.length()).toLowerCase(Locale.ROOT).replace('_', '.'), e.getValue());
            }
        }
        // ... and from SPRING_APPLICATION_JSON (flat keys with string values are enough here).
        String json = System.getenv("SPRING_APPLICATION_JSON");
        if (json != null) {
            Matcher m = Pattern.compile("\"spring\\.kafka\\.properties\\.([^\"]+)\"\\s*:\\s*\"((?:[^\"\\\\]|\\\\.)*)\"").matcher(json);
            while (m.find()) p.put(m.group(1), m.group(2));
        }
        p.put("max.block.ms", "20000");
        p.put("request.timeout.ms", "10000");
        p.put("delivery.timeout.ms", "25000");
        p.put("reconnect.backoff.max.ms", "2000");
        System.err.println("Settings: " + new TreeMap<>(p).toString().replaceAll("password=[^,}]*", "password=***"));

        String topic = "probe";
        String message = "local " + UUID.randomUUID();
        try {
            Properties pp = new Properties();
            pp.putAll(p);
            pp.put("key.serializer", StringSerializer.class.getName());
            pp.put("value.serializer", StringSerializer.class.getName());
            try (KafkaProducer<String, String> producer = new KafkaProducer<>(pp)) {
                // The brokers as Kafka names them after the bootstrap. The client connects to them afterwards.
                for (org.apache.kafka.common.PartitionInfo info : producer.partitionsFor(topic)) {
                    org.apache.kafka.common.Node leader = info.leader();
                    if (leader == null) continue;
                    String resolved;
                    try {
                        resolved = java.net.InetAddress.getByName(leader.host()).getHostAddress();
                    } catch (java.net.UnknownHostException e) {
                        resolved = "can't be resolved";
                    }
                    System.err.println("Broker: " + leader.host() + ":" + leader.port() + " -> " + resolved);
                }
                producer.send(new ProducerRecord<>(topic, message)).get();
            }
            Properties cp = new Properties();
            cp.putAll(p);
            cp.put("group.id", "check-" + UUID.randomUUID());
            cp.put("auto.offset.reset", "earliest");
            cp.put("key.deserializer", StringDeserializer.class.getName());
            cp.put("value.deserializer", StringDeserializer.class.getName());
            try (KafkaConsumer<String, String> consumer = new KafkaConsumer<>(cp)) {
                consumer.subscribe(Collections.singletonList(topic));
                long end = System.currentTimeMillis() + 30000;
                while (System.currentTimeMillis() < end) {
                    for (ConsumerRecord<String, String> r : consumer.poll(Duration.ofSeconds(1))) {
                        if (r.value().equals(message)) {
                            System.out.println("OK " + message);
                            return;
                        }
                    }
                }
            }
            System.out.println("ERROR the message did not come back");
        } catch (Exception e) {
            Throwable t = e;
            StringBuilder why = new StringBuilder();
            while (t != null) {
                why.append(" | ").append(t.getClass().getSimpleName()).append(": ").append(t.getMessage());
                t = t.getCause();
            }
            System.out.println("ERROR" + why);
        }
        System.exit(1);
    }
}
