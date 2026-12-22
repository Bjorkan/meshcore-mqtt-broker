# Security policy

[Project home](README.md) · [Deployment guide](docs/deployment.md) · [Subscriber policies](docs/policies.md)

## Reporting a vulnerability

Use GitHub private vulnerability reporting for
`Bjorkan/meshcore-mqtt-broker`. Do not publish subscriber credentials,
JWTs, signing keys, target-MQTT passwords or sensitive configuration.

## Subscriber access

Give each account only the access it needs. Public wildcard grants include public observer extension topics; use explicit, narrow grants for private serial, internal and error topics. Redaction removes configured JSON fields and three publisher-controlled MQTT 5 properties from the recipient copy. It does not remove all sensitive information, including data embedded in raw radio packets. Review [outbound integrations](docs/integrations.md) separately, because they consume original accepted observer data.

Restrict command grants to intended operators. The broker ignores incoming RETAIN, so commands are never replayed from retained storage. Normal MQTT session queues and QoS retransmissions can still deliver commands after reconnect. Empty payloads follow the ordinary authorization and validation rules.

The broker verifies the destination session on every outbound PUBLISH. Session takeover under another authenticated username discards subscriptions and all queued and inflight state. Clients still need distinct client IDs to avoid disconnecting each other.

## Deployment considerations

- The broker listens for **plain MQTT-over-WebSocket**. Terminate public
  `wss://` TLS at Traefik or another trusted proxy. CrowdSec/Traefik
  handle network-edge blocking and rate limiting; the broker still enforces
  MQTT authentication, authorization, payload limits and subscriber limits.
- **`GET /status` is implemented and unauthenticated** on the shared listener
  and is used by the container healthcheck. Restrict it at the reverse proxy
  if you do not want process metadata and counters publicly available.
  Never include credentials or signing keys in this response.
- Protect the read-only `config.yaml` and use unique, strong subscriber and
  optional Target MQTT credentials. No application state or instance ID is
  written to the config file; there is no durable broker data volume.
- MQTT sessions, wills, observer ownership and integration queues live only
  in RAM. Retained storage is disabled; incoming RETAIN is ignored.
  Plan and monitor session and queue resource usage accordingly.
- Target MQTT always sends RETAIN=0. Existing retained values on a separate
  Target broker may persist independently. Review its credentials, retention
  policy and topic access; clear stale values there if needed.
- Outgoing `mqtts://` Target connections validate both certificate
  chains and hostnames. The minimal `scratch` runtime ships
  Debian's CA bundle at `/etc/ssl/certs/ca-certificates.crt` and points
  OpenSSL at it via `SSL_CERT_FILE`; verify CA certificate discovery with a
  real `mqtts://` target before production, and mount a private CA explicitly
  when the Target uses one. Certificate and hostname validation cannot be
  disabled; `target_mqtt.reject_unauthorized: false` is a startup error.
- Treat `meshcore_io.private_key` as a secret. Review outbound
  MeshCore.io uploads and request-signing behavior before enabling them.
  Test with synthetic keys and do not log private signing material.

## Release image posture

- Multi-architecture images are built per-architecture, pushed as
  immutable `sha-...-amd64`/`sha-...-arm64` tags, and CVE-scanned and
  smoke-tested by their digest before the human-facing manifests are
  promoted: `sha-...` and `edge` for main, and `X.Y.Z`, `X.Y`, `X` and
  `latest` for a `vX.Y.Z` release tag on a main commit. The per-arch tags
  are a deliberate staging exposure (a failing image is still addressable by
  its platform tag), while no human-facing tag ever points at an unapproved
  image. Use `latest` or a pinned release for production; `edge` is
  unreleased. See [image tags](docs/deployment.md#image-tags). Verify the digest-gated promotion in
  `.github/workflows/build-image-broker.yml` before changing it.
