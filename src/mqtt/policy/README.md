# Authorization policy internals

[MQTT implementation](../README.md) · [Subscriber policies](../../../docs/policies.md) · [Wire contract](../../../docs/protocol.md)

This module contains synchronous decisions. It receives `Config`, `Principal`, an ownership boolean and message data; it does not own RMQTT sessions, queues, network I/O or background tasks.

| File | Responsibility |
| --- | --- |
| [topics.rs](topics.rs) | `MeshcoreTopic`, `parse_meshcore_topic`, `normalized_topic`, protected root classification |
| [publish.rs](publish.rs) | `AllowedPublish`, `authorize_publish_with_retain`, observer and command checks |
| [subscribe.rs](subscribe.rs) | `authorize_subscribe` |
| [delivery.rs](delivery.rs) | `delivery_allows` and `recipient_allows` |
| [mod.rs](mod.rs) | Public API, denial helpers and policy tests |

## Ingress

`parse_meshcore_topic` accepts the lowercase meshcore namespace, nonempty levels and a 64-hex key. It normalizes IATA and key while preserving subtopic spelling. The caller must enforce additional protocol/resource limits.

`authorize_publish_with_retain` first enforces topic depth, then dispatches by Principal. `Subscriber` commands require an allowed primary IATA, serial/commands shape, 4096-byte limit and matching policy grant against the canonical topic. Observer traffic checks IATA, key binding, current ownership, reserved roots, serial response shape or JSON origin_id. Exact packets may omit origin_id (authenticated topic identity is authoritative); if present it must match. Signed polling and other telemetry retain the origin requirement. An authorized empty clear (RETAIN=1, empty payload) is accepted as a no-op without JSON/response-body validation, not authorization; nothing is stored.

Retained messages are disabled: `AllowedPublish` returns a normalized topic and always `retain: false`; denial returns `ObserverError` with stable code, optional context and close flag. Integrations are adapter concerns, not part of this pure result. Application freshness is a consumer concern.

## Subscription versus concrete delivery

`authorize_subscribe` permits ordinary valid filters for subscribers with a read grant. It restricts observers to own error/command filters and checks ownership. Successful SUBACK does not establish a data entitlement.

`recipient_allows` applies full concrete-topic checks (canonical shape, configured IATA, broker source for errors, protected roots, actual principal and current observer ownership). Earlier `delivery_allows` omits source/config information unavailable at that stage. Always supply the actual observer ownership boolean. Never use early routing as the final gate. The incoming RETAIN bit is dropped by publish authorization; always expect `retain: false`.

Compiled `AccessPolicy` and `Projection` are owned by [config](../../config/README.md). Payload redaction is applied by the broker adapter only after recipient authorization. Errors drop the recipient copy rather than falling back to original bytes.

See [policy invariants](AGENTS.md) and [broker tests](../../../tests/broker_core.rs) for malformed input, canonicalization, reserved topics, wildcards, no retained delivery, and isolation.
