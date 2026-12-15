# Log levels at runtime

ocdeck changes the log level of a Spring Boot service in all its pods at once, without a restart.
Turn on DEBUG for a package, find the bug, turn it off again.

## Change a level

Hover over a service in the pod list and click the icon with the three lines. ocdeck asks the
service's Spring Boot Actuator for its loggers. Search for a package like `com.example.orders`
and set it to `DEBUG`. This applies right away in all pods of the service, without a restart. The
× next to it resets the logger. When a pod restarts, it uses the level from its config again.

![Log levels of a service](screenshots/log-levels.png)

ocdeck finds the Actuator on the container's ports. This includes a separate management port
(`MANAGEMENT_SERVER_PORT`) and a context path (`SERVER_SERVLET_CONTEXT_PATH`). It talks to the
Actuator through a short `oc port-forward`.

## When the service doesn't expose /loggers

If the service doesn't expose `/actuator/loggers`, the dialog says so and offers **Expose and
restart**. ocdeck then sets `MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE` on the deployment. Its
value is what the service already exposes (from `GET /actuator`) plus `loggers`. In Spring Boot
this variable wins over `application.yml`. The pods restart once with it. After that, changing a
level needs no restart.

**Stop exposing** writes the old value back and restarts the pods once more. ocdeck keeps the old
value in the annotation `ocdeck/exposure-before` on the deployment.

![Exposing /loggers](screenshots/log-levels-expose.png)

While `/loggers` is exposed, anyone who reaches the Actuator's port can set log levels. That is
every pod in the cluster, and anyone outside if a route or ingress leads to the port. Someone who
turns on `TRACE` there can make the service write requests with their tokens to the log. If a
route or ingress leads to the port, the dialog tells you before you expose it. Only expose
`/loggers` in dev environments.

## Limits

- An Actuator that only speaks HTTPS or needs a login doesn't work.
- Exposing `/loggers` doesn't work when the service sets its exposure on the command line or
  through a config server. The dialog tells you when this is the case.
- Exposing needs the overview at `/actuator`.
