# MQTT implementation

[Source map](../README.md) · [MQTT protocol](../../docs/protocol.md) · [Subscriber policies](../../docs/policies.md)

The MQTT code separates credential verification, pure policy decisions and the adapter that applies those decisions to RMQTT's asynchronous session lifecycle.

| Module | Responsibility |
| --- | --- |
| [auth](auth/README.md) | `AuthService`, `Principal`, JWT verification and subscriber connection reservations |
| [policy](policy/README.md) | Topic parsing, publish/subscribe authorization, concrete delivery checks |
| [broker](broker/README.md) | `MeshcoreHandler` hooks, routing, established observer registry, retention, heartbeat and notifications |
| [errors.rs](errors.rs) | `ObserverErrorCode`, `ObserverError` and bounded JSON notification |

## How to trace a message

CONNECT reaches `AuthService`; it returns a `Principal` or ObserverError. A subscriber principal carries `Arc<AccessPolicy>`; a publisher principal carries the normalized observer key. Observer ownership is activated separately by the broker adapter after CONNACK.

SUBSCRIBE is checked for admission, not treated as a grant for every matching topic. PUBLISH passes pure authorization, canonicalization and status checks before normal routing/retention and independent integration offers. The adapter uses the registry to resolve the current owner rather than treating a verified key as permanent ownership.

Routing filters candidate destinations; retained replay is disabled (the early check always yields nothing). The vendored RMQTT `BeforeDelivery` hook is the mandatory last decision before writing each actual recipient PUBLISH. It can drop, keep or replace the recipient copy. This separation is necessary for queued messages, QoS retransmissions and session reuse.

When changing a contract, update the relevant [protocol guide](../../docs/protocol.md), [policy guide](../../docs/policies.md) and real [broker wire tests](../../tests/broker_core.rs). Follow [MQTT invariants](AGENTS.md).
