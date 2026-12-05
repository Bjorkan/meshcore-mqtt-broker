# Test and fixture instructions

These instructions apply under `tests/`; also follow the root `AGENTS.md`.

- `broker_core.rs` tests actual RMQTT behavior over MQTT-over-WebSocket: authentication, denied messages and codes, private routes, subscriber policies, retained replay, Last Will, takeover, heartbeat and valid offline Wills registered before newer online status. Test missing packet origin_id using authenticated topic identity and reject conflicting identities. Preserve signed polling payload bytes and public-extension forwarding.
- Use real firmware-style Ed25519-JWT observers and Beacon/Paho-style FULL_ACCESS (policy 2) subscribers where behavior depends on client details. Include **QoS 1 status PUBLISH/PUBACK**, packets/neighbors QoS 0, `meshcore/#` SUBSCRIBE at QoS 1 and relevant WebSocket paths `/` and `/mqtt`. A mere HTTP 101 upgrade is not sufficient.
- Retention follows **incoming RETAIN**: test status/packets/neighbors replay, replacement, nonretained updates leaving previous retained values unchanged, zero-byte retained clears, recipient-policy retained projection, explicit MQTT 5 expiry, and empty retained state after a freshly started broker. Do **not** expect a 10,000-topic eviction or automatic 48-hour clear.
- `target_network.rs` starts a real target MQTT broker. Request RETAIN=1 explicitly for any retained replay expectation. Test original retain flag, FIFO ordering, clears, and the distinction between local RAM and independently persistent Target MQTT.
- Keep `fixtures/` deterministic and synthetic. Assert actual wire behavior, not historical fixture metadata or exact historical commit IDs. Generate test passwords at runtime, scoped to the isolated broker; no production credentials or reusable literal secrets. Cover old YAML config shapes, wire payload boundaries, JWT timing, retries and reconnects without production services or credentials.
- Test named policy bounds, protected roots, case-sensitive grants, duplicate/malformed JSON, MQTT 5 property stripping, and 32/33-level boundaries using otherwise valid payloads and Wills. Test 128 subscriptions, resubscribe at capacity, unsubscribe and normal bounded session restoration. The existing synthetic over-limit restoration test specifically verifies a vendored RMQTT guard; do not expand such injected-state tests into speculative recovery machinery. Preserve cross-username session reset and same-user resumption (including QoS 1/2).
- Test retained pre-enqueue rejection independently of final `BeforeDelivery`; a wire test that only observes no denied messages cannot prove the queue was protected. Use controlled backpressure or enqueue observation and keep original storage intact. Preserve generation-aware tests for real post-auth handshake failures, pending takeovers, established callbacks and stale disconnects in both MQTT versions. Use barriers/channels/held locks to control ordering rather than sequential churn or arbitrary sleeps.
- Avoid arbitrary wall-clock performance thresholds on shared runners. Clean up sockets, spawned broker tasks and listeners after each test; avoid inter-test port and state dependencies.

Run the root locked validation suite when modifying integration tests; see [development](../docs/development.md) and [external integration checks](external/README.md). Do not treat skipped or unexecuted tests as successful.

## Adversarial tests for AI-generated Rust

- For every new parser/auth/ACL path, include a malformed input and a
  boundary case; assert a denial or typed error rather than a panic or
  an arbitrary default. Do not test only the accepted publish.
- For stateful/async changes, exercise cancellation, lock/queue contention,
  delayed callbacks, disconnect/reconnect and shutdown as applicable. Assert
  **observable** ordering and counters, not microbenchmark time budgets.
- If a production function gains a fallible operation, test its failure
  path and ensure state remains usable afterward (particularly Target MQTT
  callbacks and MeshCore.io retry/dedup state). Do not replace failing
  regressions with `#[ignore]` or weaker assertions.
- Test `unwrap()`/`expect()` may be appropriate when a failure should
  fail the test immediately. Do not generalize that convenience to
  untrusted runtime inputs or deliberately trigger an unhandled panic
  as the expected production error response.
- For security regressions, where practical prove the test fails with the targeted guard disabled or on the prior implementation. Restore the guard before committing. Prefer deterministic inputs and targeted unit tests; keep real MQTT
  and HTTP wire tests for contracts that cannot be verified by a mock.

Retained expiry and quota tests must send real MQTT 5 PUBLISH packets (negative Quota Exceeded ACK, successful clear and retry). Test session capacity including a confirmed offline session, mailbox saturation across sender clones and rejection of nonzero observer Will Delay.

Cover strict weak-key rejection, remaining MQTT 5 retained expiry on replay, a kick with a saturated data mailbox, and real same-identity resumption with a reduced MQTT 5 Receive Maximum. Preserve old packet IDs and wait for credit before sending another resumed message.
