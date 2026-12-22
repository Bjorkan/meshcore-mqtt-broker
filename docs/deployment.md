# Deploy the broker

[Home](../README.md) · [All documentation](README.md)

Use the local quick start to verify your installation. When you are ready to expose the broker publicly, follow the production section below.

## Quick start with Docker Compose

This is the easiest way to try the broker locally. You will need **Docker with Docker Compose** and a copy of this repository.

### 1. Download the project

Either download and extract the [repository ZIP](https://github.com/Bjorkan/meshcore-mqtt-broker/archive/refs/heads/main.zip), or use Git:

```bash
git clone https://github.com/Bjorkan/meshcore-mqtt-broker.git
cd meshcore-mqtt-broker
```

If you downloaded the ZIP instead, open a terminal in the extracted project folder.

### 2. Set up your configuration

Open **`config.yaml`** in a text editor. The repository includes a starting configuration, including a list of allowed Swedish IATA area codes.

For a first test on a fresh installation, replace the example `subscribers:` section with the following read-only account. If you already have accounts or custom policies, add this user to your existing configuration instead of replacing the section:

```yaml
subscribers:
  default_max_connections: 2
  users:
    - username: viewer
      password: "replace-this-with-a-long-unique-password"
      policy: 3
```

Change the sample password before starting the broker. The built-in policies are explained in the [subscriber policy guide](policies.md).

If you are connecting an actual MeshCore observer, also set `auth.expected_audience` to the audience expected by that observer's authentication token. The included `mqtt.yourdomain.com` value is only a placeholder. The `auth.expected_audience` setting must be present.

### 3. Prepare Docker Compose

Make a local copy of the supplied example:

```bash
cp compose.yaml.example compose.yaml
```

The example publishes the broker on **`127.0.0.1:443`**, but the broker itself does **not** provide HTTPS or TLS. For a clearer and safer local test, change the `ports:` section in `compose.yaml` to:

```yaml
ports:
  - "127.0.0.1:8883:8883"
```

This makes the service accessible **from the Docker host only**, using plain HTTP/WebSocket. Do not expose this unencrypted endpoint directly to the internet.

### 4. Start the broker

```bash
docker compose up -d
```

Docker Compose uses the published `bjorkan/meshcore-mqtt-broker:latest` image specified in the example file, which is the newest release (see [image tags](#image-tags)). If you prefer to build from the source you downloaded, change the service's `image:` line to a local image name and add `build: .`, then run `docker compose up -d --build`.

The image runs as a nonroot user (`65532:65532`). If startup reports permission denied, check that this user can read the mounted configuration; do not make a secret-bearing file world-readable just to fix permissions.

Check that the container is running:

```bash
docker compose ps
docker compose logs --tail=50
```

Then open <http://127.0.0.1:8883/status> or run:

```bash
curl http://127.0.0.1:8883/status
```

You should receive JSON containing `"status": "ok"` and `"storage": "stateless"`.

> [!NOTE]
> A healthy broker means the service is running. It does **not** mean a MeshCore observer has connected or started sending data yet.

**Next:** [Connect a client](protocol.md#connect-a-client) to receive a heartbeat. For other settings, see [configuration](configuration.md).

## Production deployment

Production uses one stateless broker behind a trusted TLS proxy; no database, clustering or durable broker volume. Do not expose its plaintext listener directly.

### Docker and proxy

A reverse proxy accepts encrypted traffic from clients and forwards it to the broker over a private connection. You can use Traefik or another proxy with WebSocket support. The following steps assume you manage your own proxy and domain; they are not a complete proxy configuration.

1. Copy [compose.yaml.example](../compose.yaml.example) to compose.yaml. Pin a reviewed release tag or digest for controlled upgrades.
2. Keep the listener bound to an appropriate container interface (template 0.0.0.0:8883) and published host port loopback-only for a host-local reverse proxy. The supplied 127.0.0.1:443:8883 mapping is plaintext, not TLS; change the host port if proxy uses 443.
3. For a containerized proxy, attach proxy and broker to a private Docker network; route to container port 8883 and omit host port publication if unnecessary.
4. Configure HTTPS/WSS termination, certificate renewal and WebSocket forwarding for /mqtt and / as needed. For Traefik use a TLS HTTP router and HTTP service pointing to plaintext port 8883, not a TCP MQTT router. Restrict /status to private clients if desired.
5. Apply edge access/rate limits (Traefik/CrowdSec or equivalent). Set mqtt.trusted_proxies only to actual trusted proxy addresses or controlled CIDRs. X-Forwarded-For is walked right to left until an untrusted hop; untrusted headers are ignored.
6. Mount `config.yaml` read-only at `/run/configs/meshcore-mqtt-broker-config.yaml` (the default path; every setting comes from this file and none from environment variables) and restrict host permissions. The image runs as UID/GID `65532:65532`; ensure that the container can read the mounted file (accounting for user-namespace mapping, if used), without making it broadly readable. Use strong unique passwords, an exact observer audience and least privilege. Keep secrets out of git, logs and support tickets.

Internet WSS:443 → TLS proxy → private HTTP/WS:8883 → broker.

### Preflight

```sh
docker compose config --quiet
docker compose pull
docker compose up -d
docker compose ps
docker compose logs --tail=100
docker compose exec meshcore-mqtt-broker meshcore-mqtt-broker healthcheck
```

Verify real WSS CONNECT/SUBSCRIBE with read-only subscriber, heartbeat, permitted observer publication and an unauthorized-topic negative control. If enabled, test Target TLS/forwarding and MeshCore.io dry-run before public uploads. Healthy process does not guarantee data flow. The runtime image is nonroot scratch; do not assume shell or curl inside. For private outbound CA trust mount an appropriate bundle and set SSL_CERT_FILE; never disable certificate/hostname checks.

## Image tags

Images are published to Docker Hub (`bjorkan/meshcore-mqtt-broker`) and GHCR (`ghcr.io/bjorkan/meshcore-mqtt-broker`) for AMD64 and ARM64. Every tag below points at a multi-architecture manifest whose per-architecture digests passed the vulnerability scan and container smoke test.

| Tag | Points at | Use it for |
| --- | --- | --- |
| `latest` | the newest release | the default for production |
| `1.0.0` | exactly that release, never moved | pinning a release |
| `1.0`, `1` | the newest release in that minor or major line | receiving patch or minor releases only |
| `edge` | the newest build of `main`, before release | testing unreleased changes; not for production |
| `sha-<12 hex>` | one exact commit's build | reproducing or rolling back a specific build |

`latest`, `1.0` and `1` only move forward: a patch to an older line updates its own tags but never moves `latest` backwards. For a fully fixed deployment, pin a digest (`image: bjorkan/meshcore-mqtt-broker@sha256:...`).

## Upgrades and rollback

Save previous private config and exact image reference. Review release security reports, [configuration requirements](configuration.md), [policy compatibility](policies.md) and [protocol behavior](protocol.md). Change image to desired verified tag/digest, pull and recreate, then repeat preflight. If verification fails restore previous compatible configuration and pinned image and recreate.

Retained messages are disabled; ordinary MQTT session queues and retransmissions still apply. Every restart clears local sessions, ownership, status history and integration queues/counters. Clients reconnect/resubscribe and observers republish state. Remote target retention is independent; neither rollout nor rollback clears existing remote retained data. If needed, clear stale retained values on the remote broker before rollout. No retained command replay occurs.

Monitor memory, CPU, proxy connections, restarts and integration drops. Retained storage counters must remain zero; monitor process RSS. Do not advertise HA or durable delivery as supported. Example uses 30-second stop grace period and bounded JSON-file logs. See [operations](operations.md) and [security](../SECURITY.md).

## Production release gate

Use an isolated staging instance, synthetic observer credentials and a private Target broker/HTTP test endpoint. Never send test adverts to the live public map. Do not treat successful CI or /status alone as proof of production readiness.

Before promotion:

- Pin the candidate image digest and save the previous digest/configuration. Validate the candidate with the actual redacted deployment settings, including queue limits, target export scope and any plaintext opt-in. Prefer TLS; keep the plaintext frontend private.
- Exercise real WSS sessions from supported firmware, Packet Capture and OffbandMesh, MQTT 3.1.1 and MQTT 5, plus Beacon and remote serial clients. Verify offline Wills, generation takeover, original payloads and recipient projection. Confirm reconnecting observers send current radio status.
- Check external Target ACLs and retained state. Verify no private roots are exported, outbound RETAIN is always zero, and extension forwarding is enabled only where intended. Exercise TLS failure, slow/unavailable target and recovery without replay.
- For MeshCore.io, start with dry-run. Use a private test HTTP endpoint for transport failures, 429/5xx, permanent rejection and accepted responses. Check accepted/rejected/dry-run and ingress counters. Investigate rising aggregate ingress drops and confirm real clients provide the supported `raw` and `radio` fields.
- Run a representative load test against the intended hardware and a 24-hour soak. Ramp toward the 4096 frontend slots and expected observer publish rate; record peak/steady RSS, CPU, ingress and target queue depths, retained usage, disconnects, latency and drop deltas. Increase only to the actual operating envelope. Require memory to stabilize and define acceptable latency/loss from local SLOs before rollout.
- Exercise RETAIN=0/1 equivalence, MQTT 5 RAP, empty payload validation and absence of retained replay. Test reconnect storms, unavailable integrations and SIGTERM with queued traffic. Require the candidate to exit within the Compose grace period.
- Run the documented locked Rust suite, dependency policy and image scans/smoke tests for the final commit. Record results. Validate rollback by restoring the prior image and compatible private configuration. Remote retained values are independent and are not removed by rollback.

Promote only after all applicable checks have evidence. Roll back on ACL violations, unexpected data export, memory growth, repeated process crashes or unaccepted data loss. For a public service, restrict unauthenticated status access to trusted monitoring clients at the proxy.

The broker now has a total 4096-session limit including offline state, a bounded RMQTT session mailbox and a five-minute maximum offline lifetime. Include slow subscribers and offline-session churn in the load test; record memory at steady state. A count bound is not a measured RSS limit.

With a universal trusted proxy range, any peer can choose the address these budgets count, so list explicit controlled peers and consider mqtt.reject_universal_trusted_proxies. IPv4-mapped IPv6 addresses and mapped proxy ranges use their IPv4 identity. Check the largest shared gateway and reconnect burst before enforcing publication quotas.
