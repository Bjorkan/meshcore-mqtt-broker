# Production deployment

First complete the [local quick start](../README.md#quick-start-with-docker-compose). Production uses one stateless broker behind a trusted TLS proxy; no database, clustering or durable broker volume.

## Docker and proxy

1. Copy [compose.yaml.example](../compose.yaml.example) to compose.yaml. Pin a reviewed release tag or digest for controlled upgrades.
2. Keep the listener bound to an appropriate container interface (template 0.0.0.0:8883) and published host port loopback-only for a host-local reverse proxy. The supplied 127.0.0.1:443:8883 mapping is plaintext, not TLS; change the host port if proxy uses 443.
3. For a containerized proxy, attach proxy and broker to a private Docker network; route to container port 8883 and omit host port publication if unnecessary.
4. Configure HTTPS/WSS termination, certificate renewal and WebSocket forwarding for /mqtt and / as needed. For Traefik use a TLS HTTP router and HTTP service pointing to plaintext port 8883, not a TCP MQTT router. Restrict /status to private clients if desired.
5. Apply edge access/rate limits (Traefik/CrowdSec or equivalent). Set mqtt.trusted_proxies only to actual trusted proxy addresses or controlled CIDRs. X-Forwarded-For is walked right to left until an untrusted hop; untrusted headers are ignored.
6. Mount config.yaml read-only and restrict host permissions. Use strong unique passwords, exact observer audience and least privilege. Keep secrets out of git, logs and support tickets.

Internet WSS:443 → TLS proxy → private HTTP/WS:8883 → broker.

## Preflight

```sh
docker compose config --quiet
docker compose pull
docker compose up -d
docker compose ps
docker compose logs --tail=100
docker compose exec meshcore-mqtt-broker meshcore-mqtt-broker healthcheck
```

Verify real WSS CONNECT/SUBSCRIBE with read-only subscriber, heartbeat, permitted observer publication and an unauthorized-topic negative control. If enabled, test Target TLS/forwarding and MeshCore.io dry-run before public uploads. Healthy process does not guarantee data flow. The runtime image is nonroot scratch; do not assume shell or curl inside. For private outbound CA trust mount an appropriate bundle and set SSL_CERT_FILE; never disable certificate/hostname checks.

## Upgrades and rollback

Save previous private config and exact image reference. Review release security reports, [configuration requirements](configuration.md), [policy compatibility](policies.md) and [protocol behavior](protocol.md). Change image to desired verified tag/digest, pull and recreate, then repeat preflight. If verification fails restore previous compatible configuration and pinned image and recreate.

Every restart clears local sessions, retained messages, ownership, status history and integration queues/counters. Clients reconnect/resubscribe and observers republish state. Remote target retention is independent; rollback does not clear remote retained data. Avoid retained commands unless replay is intended.

Monitor memory, CPU, proxy connections, restarts and integration drops. Retained topics have no fixed cap or implicit TTL. Do not advertise HA or durable delivery as supported. Example uses 30-second stop grace period and bounded JSON-file logs. See [operations](operations.md) and [security](../SECURITY.md).
