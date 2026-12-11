# MQTT module instructions

This directory owns authentication, topic/payload policy and broker adapters.
Follow `src/AGENTS.md`; wire-level tests remain under `tests/`.

- Authentication verifies credentials and establishes principals; only the
  broker's post-CONNACK `ClientEstablished` handler activates observer ownership.
  Policy decides publish, subscribe and delivery access. Broker hooks compose
  these decisions and must not duplicate or weaken them.
- Preserve stable `AUTH_*`/`PUBLISH_*` codes, MQTT 3.1.1 rejection code 5 and MQTT 5 Not Authorized (0x87),
  QoS behavior, Last Will checks, incoming RETAIN semantics and private topic
  visibility.
- Preserve exact-generation routing and cleanup in both protocol versions. Same exact authenticated username may resume; cross-username client-ID takeover must discard old subscriptions, queues and inflight state. Treat pending authentication and established ownership as distinct.
- A valid subscription filter is not authorization for every matching publication. `RetainAuthorize` and routing are early checks; `BeforeDelivery` is the authoritative per-recipient check before send and inflight handling. Never fall back to original bytes after a projection failure.
- Keep dependencies directed from broker adapters toward auth/policy. Auth and
  pure policy must not depend on RMQTT session/router implementation details.
- Any cross-directory MQTT change requires the real wire tests in
  `tests/broker_core.rs`, including both MQTT versions for handshake/session changes, takeover, no retained replay, policy-filtered live delivery and retransmission.
