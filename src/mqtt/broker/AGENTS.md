# MQTT broker-runtime instructions

Follow the parent [MQTT instructions](../AGENTS.md) and [broker implementation guide](README.md). This directory adapts RMQTT sessions, hooks, routing and retained storage to the synchronous auth and policy modules.

## Lifecycle and generation identity

- Register security hooks before the listener starts. `ClientAuthenticate` verifies credentials and reserves subscriber capacity; `ClientEstablished` activates observer ownership only after successful CONNACK transmission and before normal traffic. `HandshakeFailed`, `ClientDisconnected` and `SessionTerminated` release the exact generation idempotently. Never restore an older owner on a failed pending handshake.
- `observer.rs` owns the single `ObserverRegistry`. Activation atomically returns the displaced generation; counts and authorization derive from this same registry. `Id` is the full generation identity, not just a client ID. Never kick or release a replacement based on an old client-ID-only reference.
- Keep generation verification and activation synchronized with RMQTT session replacement. The current nonblocking entry lock can skip activation on contention; see [known limitation](../../../docs/architecture.md#limitations). Do not assume contention proves replacement or claim all interleavings are safe. Preserve exact-generation checks, avoid lock-order deadlocks, and release locks before awaiting a kick.
- Cross-username client-ID reuse clears protocol state. Preserve same-username resumption and generation-pinned router relations, replay and delayed callbacks.

## Message processing and delivery

- Ordinary `MessagePublish` is pure canonicalization; RMQTT invokes it before ACL. Authorize once in `MessagePublishCheckAcl`, then offer accepted originals to integrations. Last Wills bypass ordinary ACL and must pass equivalent topic, key, ownership, payload and integration checks. Preserve denial codes and protocol-specific handling. Denied Wills go to the inaccessible sink and must not reach retention, routing or integrations.
- `router.rs` performs early relation filtering. Retained replay bypasses ordinary routing, so `RetainAuthorize` checks the actual destination before enqueue; do not enqueue denied retained messages and rely on a later drop.
- `BeforeDelivery` is mandatory before packet-ID allocation and inflight registration for each actual destination, including queued/resumed/retransmitted publishes. Return an explicit `Drop` on unknown principal, topic denial or projection error; never fall back to unfiltered data. Apply matching redaction and strip MQTT 5 User Properties, Response Topic and Correlation Data even if no selected payload field was present. Keep original queued/inflight content for future reauthorization. Preserve this gate through shutdown.
- `retained.rs` is a no-op store; protocol-level enable stays true for client compatibility. Normalize RETAIN before ACL and routing for PUBLISH and Last Wills; do not special-case empty payloads. Do not interpret device timestamps or reintroduce a status timestamp cache. Preserve valid offline Wills even when their timestamp precedes online status.
- Integrations receive accepted original observer input, not a recipient copy. Error publications must retain broker source identity. Stale observers can receive their own error notification, not commands.
- Denial notification and delayed-close tasks must be tracked, aborted and joined on shutdown. No synchronous mutex across an await and no detached session-kick tasks.
- Never await a kick while iterating the shared peer map: its iterator holds a shard read lock and a kick removes from that shard. Snapshot IDs first (see `close_all_sessions`) and close only the current generation.

## Verification

Run the locked unit suite and real `tests/broker_core.rs` tests. Preserve MQTT 3.1.1 and 5 handshake failures, generation takeover, denied Wills, cross-account QoS 1/2 session state, RETAIN normalization, absence of retained replay, explicit expiry, resource limits, named policies, property stripping and fail-closed redaction. Test pre-enqueue filtering separately from the final gate. If vendor behavior changes, regenerate and verify the RMQTT patch as described in the root instructions.

Pass the authenticated exact connection generation to MeshCore.io on both ordinary PUBLISH and accepted Last Wills; the integration must not reuse radio settings across connections or IATAs.

Compare exact `Id` values directly for observer ownership; schedule at most one denial-close task per generation. Keep the listener's implicit expiry disabled and preserve explicit MQTT 5 expiry, bounded RMQTT sessions/mailbox. Nonzero observer Will Delay is rejected at CONNECT; zero is immediate. Do not retain historical ownership for delayed Wills.

No retained replay or detached per-SUBSCRIBE replay tasks.

Keep one reserved kick control slot independent of data saturation. Close mailbox admission before draining for takeover; restore pending inflight entries and offline backlog in existing queues, not in the mailbox.

Charge observer PUBLISH and Wills once, before payload validation and integration offers. Reconnects do not reset credit. Exhaustion in enforce mode rejects the publication and closes the sender. An over-budget Will is suppressed. Subscriber commands and outbound delivery are exempt. Keep one refill deadline per bucket and bound cleanup work per debit.

Use the RMQTT generation’s effective PROXY address for the shared IP publication budget. Apply it before observer credit, including on Wills.

Check registration before verification and recheck after Will Delay policy. Never reserve a key on a credential failure or activate ownership here.

Only credential errors and pre-ID ConnectAbandoned events count as failed attempts. HandshakeFailed releases reservations only.

revocation.rs pins the policy revision while marking exact generations, including pending handshakes. Revocation is permanent until release. Retry busy exact-ID closes outside locks. Discard a pending file read if shutdown has begun.

Track live roles in the exact-generation revocation map. Count denied decisions including Wills once, and outbound delivery only on BeforeDelivery Unchanged or Replace. Queue-full events are separate diagnostics.
