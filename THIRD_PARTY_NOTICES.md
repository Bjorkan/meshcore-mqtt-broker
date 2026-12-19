# Third-Party Notices

Rust dependency licenses are recorded by their Cargo package metadata and
source distributions. RMQTT is distributed under MIT or Apache-2.0. Swedish
IATA ingress configuration attribution remains as documented in `config.yaml`.

The broker builds a local patch of the crates.io `rmqtt` 0.24.0 package.
The published archive has SHA-256 `cfcb1b8c14ed8f7111a1a5abdf059b4fd42f11b2c3feceadb386f2aca7b27fc8`
and records upstream commit `0bcef5df967441e6fe7ab587fdc2ceb5e788e5df`.
The upstream repository's MIT license accompanies the vendored source.
[Upstream license](vendor/rmqtt/LICENSE) · [Local changes against the registry archive](vendor/rmqtt.patch)

## Local RMQTT patch

The patch adds a recipient-aware delivery decision before packet-ID allocation,
preserves original inflight content for reauthorization, pins router and retained
senders to the matched session, and isolates client-ID takeover by exact
authenticated username. It reports failed handshakes for admission cleanup,
preserves the original retained-clear indicator on live deliveries, and aligns
topic matching for empty levels and the leading dollar-sign rule. It bounds
recursive trie processing with listener-checked topic depth (resubscribing a
held filter does not consume capacity, deep unsubscribes are ignored, and
persistent-session restoration applies the same limits), and it adds a
recipient-aware retained pre-enqueue check so unauthorized retained topics never
consume delivery-queue capacity; the final delivery gate still applies at send
time. It also removes redundant explicit username logging from one authentication
debug statement. Connection identities may still include usernames; never
include passwords, JWTs or signing secrets in logs. It adds a `PostAuthenticate`
hook that fires after credential verification but before the entry lock is
taken, the previous session is kicked, or any session state is stored, so a
pending handshake can be observed without disturbing the established owner;
and a `ClientEstablished` hook that fires after the CONNACK bytes have been
accepted by the transport and before the session task starts processing
normal traffic, which is the single point where established observer
ownership activates.

The local patch also bounds the session mailbox (one shared bounded sender, 1024 buffered messages plus its reserved slot), limits online and offline peers in the existing shared map, refuses a kick if it cannot be enqueued, reports retained quota failures with MQTT 5 negative PUBACK/PUBREC when available, and treats a zero Will Delay as immediate.

Retained replay admission runs in the owning session task rather than a detached per-SUBSCRIBE task, and preserves original publication timestamps for MQTT 5 expiry.

The patch additionally reserves one dedicated kick control slot, stops mailbox admission before transferring accepted backlog, restores inflight and offline messages directly in the existing queues under the new connection's receive credit, and refuses to detach a peer on kick timeout.

The optional ConnectAbandoned hook reports a failed WS protocol detection or failed CONNECT read before an identified handshake. The two paths are mutually exclusive. Local overload and failed WebSocket upgrades bypass it.

An MQTT 5 PUBREC with a reason code of 0x80 or greater ends an outbound QoS 2 exchange: the inflight entry, its packet identifier and its delivery credit are released without sending PUBREL or scheduling a retry.

An MQTT 5 DISCONNECT with reason code 0x04 (Disconnect with Will Message) keeps the Last Will instead of suppressing it; every other DISCONNECT reason still discards it.

Inbound QoS 2 packet identifiers awaiting PUBREL are kept with the session object and carried to the session that resumes it, so a retransmitted PUBLISH after a resume is acknowledged without a second delivery. An identifier stays tracked even if its PUBREC write fails, and a repeated PUBLISH for a tracked identifier gets the same success PUBREC rather than an error code. A clean session starts with none.

MQTT 5 Message Expiry discards only publications whose onward delivery has not started. A retransmission of a PUBLISH already sent to the recipient (QoS 1 before PUBACK, QoS 2 before PUBREC) is still sent after expiry, with DUP, the original packet identifier and a one-second expiry, so the exchange can complete; per-recipient delivery checks still apply.

Client takeover transfers the previous session's state only when that session was persistent. A live temporary session (MQTT 3.1.1 Clean Session=1, or MQTT 5 Session Expiry Interval 0) is discarded, so the replacement gets Session Present=0 even when it asks to resume.

The optional Linux process CPU gauge uses rustix 1.1.6 (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT), already in Cargo.lock.
