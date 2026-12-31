# RMQTT broker adapter

[MQTT implementation](../README.md) · [Architecture](../../../docs/architecture.md)

This module binds the synchronous auth/policy/config modules to RMQTT's asynchronous sessions and hooks. It owns established observer identity, ingress side effects and recipient-specific delivery, but does not implement MQTT packet encoding or socket protocol state itself.

## Files

| File | Responsibility |
| --- | --- |
| [hooks.rs](hooks.rs) | `MeshcoreHandler` and RMQTT Handler registration |
| [observer.rs](observer.rs) | `ObserverRegistry` and exact-generation lifecycle |
| [router.rs](router.rs) | `PolicyRouter` wraps `DefaultRouter`, filters candidate relations |
| [retained.rs](retained.rs) | `MemoryRetainStorage` implements `RetainStorage` |
| [denials.rs](denials.rs) | Shared client log fields and `DenialLog`, bounded repeat suppression for denial lines |
| [notifications.rs](notifications.rs) | Denial publication and tracked delayed closes |
| [heartbeat.rs](heartbeat.rs) | Broker-originated periodic message |

## Hook lifecycle

| Hook | Decision |
| --- | --- |
| `ClientAuthenticate` | Verify credentials; reserve subscriber slot; no observer activation |
| `ClientEstablished` | After CONNACK send, check session generation and `activate` observer registry; a busy entry lock is retried (`with_entry_lock`), and the session is closed if it stays busy |
| `HandshakeFailed` | Release exact generation, no restoration of older ownership |
| `ClientSubscribeCheckAcl` | Check subscription admission |
| `MessagePublishCheckAcl` | Authorize ordinary ingress once, then offer accepted originals to integrations |
| `MessagePublish` | Pure canonicalization for ordinary publishes; authorize/validate/forward Last Wills separately |
| `RetainAuthorize` | Check exact retained destination before enqueue; never project storage |
| `BeforeDelivery` | Mandatory final authorization and recipient projection/drop |
| `ClientDisconnected` / `SessionTerminated` | Idempotent exact-generation `release` |

`MeshcoreHandler` shares `Arc<Config>`, `AuthService`, `ServerContext`, `ObserverRegistry` and optional integration handles. `register` installs the hooks before listener startup. RMQTT calls `MessagePublish` before ACL. Normal publishes canonicalize and clear RETAIN at that hook; `MessagePublishCheckAcl` checks ownership and payload before calling `forward_accepted`. Last Wills bypass ordinary ACL, so `transform_and_forward` performs equivalent validation and returns their canonical publication with `RETAIN` always dropped to false. Only accepted observer input reaches the integration offer paths, and test ingress is excluded from MeshCore.io. Denied Wills are redirected to the inaccessible sink.

## Established ownership

`ObserverRegistry` uses `Arc<Mutex<HashMap<String, Id>>>`. `Id` represents an exact connection generation, not merely client ID. `activate` atomically replaces/returns the displaced owner; `release` compares the full generation before removing. Routing, authorization and `observer_count` all derive from the same registry. Displaced sessions are kicked only after releasing locks, with exact-generation targeting.

The post-CONNACK handler currently uses the RMQTT per-client `try_lock`, checks `id_same` and updates the registry inside its scope. It skips activation on contention. That is a known potential availability edge case, not evidence that every interleaving is safe; see [architecture limitations](../../../docs/architecture.md#limitations). Do not add a second ownership map or hold a synchronous lock across await.

## Routing, retained storage and delivery

`PolicyRouter` delegates relation management to `DefaultRouter` and filters matching relations by the actual principal and ownership; the denied-Will sink has no matches. Relations carry exact session IDs. RMQTT retained replay bypasses ordinary router matching, so `RetainAuthorize` is a separate early check.

Retained messages are disabled: `MemoryRetainStorage` keeps no entries. `set` is a no-op, `get`/`get_all_paginated` return empty, and `count`/`max` return zero. The store still accepts the RMQTT interface (protocol-level `enable` stays true so wills with RETAIN=1 are not rejected) but never stores or replays.

`BeforeDelivery` calls `delivery_decision` with the destination `Id` and publication source. The result is a `DeliveryDecision`: `Drop` for an unknown principal, denied topic or projection error; `Unchanged` for an authorized observer or unmatched redaction rule; `Replace` for a matched rule (possibly unchanged payload bytes, but User Properties, Response Topic and Correlation Data stripped). The vendored engine applies this gate before packet ID/inflight handling, including retransmissions. Original queued input is preserved; nothing is retained.

## Other runtime state

Status payload timestamps are opaque. An authenticated observer can legitimately register an offline Will before it publishes online status; the older device timestamp must not suppress the Will. Consumers own application-specific freshness rules.

`HeartbeatPublisher` uses a Tokio interval and system From identity. Notification tasks send bounded observer errors and may schedule an exact-generation close; they are owned and stopped on shutdown. No application state survives restart.

Read [broker invariants](AGENTS.md), [wire tests](../../../tests/broker_core.rs) and [vendor verification](../../../docs/development.md#vendor-maintenance-and-release) before changing hooks or session semantics.

The same (always empty) retained store is shared with the status endpoint, which therefore reports zero entries, bytes and rejections.

The same RMQTT shared map limits online plus offline sessions to 4096; each session mailbox is bounded independently of the delivery queue. Direct `Id` equality is used for ownership. Observer Will Delay greater than zero is rejected at authentication and zero is immediate. One denial-close task per exact generation is sufficient. The listener disables implicit message expiry, while explicit MQTT 5 expiry remains supported. There are no retained quota failures; integration offers remain independent.

There is no retained replay; subscription handling has no detached per-SUBSCRIBE tasks.

A dedicated one-slot kick lane remains available when the data mailbox is full. On takeover, mailbox admission closes before the bounded backlog is drained. Inflight entries reserve their old packet IDs and resume within the new receive window.

Charge observer PUBLISH and Wills once, before payload validation and integration offers. Reconnects do not reset credit. Exhaustion in enforce mode rejects the publication and closes the sender. An over-budget Will is suppressed. Subscriber commands and outbound delivery are exempt. Keep one refill deadline per bucket and bound cleanup work per debit.

Use the RMQTT generation’s effective PROXY address for the shared IP publication budget. Apply it before observer credit, including on Wills.

Check registration before verification and recheck after Will Delay policy. Never reserve a key on a credential failure or activate ownership here.

Only credential errors and pre-ID ConnectAbandoned events count as failed attempts. HandshakeFailed releases reservations only.

revocation.rs pins the policy revision while marking exact generations, including pending handshakes. Revocation is permanent until release. Retry busy exact-ID closes outside locks. Discard a pending file read if shutdown has begun.

Track live roles in the exact-generation revocation map. Count denied decisions including Wills once, and outbound delivery only on BeforeDelivery Unchanged or Replace. Queue-full events are separate diagnostics.
