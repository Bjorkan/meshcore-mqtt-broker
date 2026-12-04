# Historical Rust migration checklist

The migration replaced the Bun/Aedes implementation with one long-lived Rust
process embedding RMQTT. It remains a single, stateless broker: sessions,
retained packets, observer ownership, connection limits and forwarding queues
live only in process memory.

## Historical implementation checklist

This file preserves the migration record and historical verification evidence. For current supported behavior and maintenance instructions, see [architecture](docs/architecture.md), [development](docs/development.md) and [migration](docs/migration.md). Checked items describe completed migration work, not a guarantee of current deployment status.

- [x] Compile named subscriber policies, retain numeric role compatibility, and
      authorize each destination session before live, retained or resumed PUBLISH.
      Reset session state on cross-username client-ID takeover in MQTT 3.1.1 and 5.
- [x] Bound resource exhaustion: limit topics and filters to 32 levels and
      sessions to 128 unique subscriptions on the production and test
      listeners, with the same checks before routing, retained storage and
      session restoration; skip unauthorized retained publications before they
      reach a delivery queue without touching stored data. Verify the vendored
      RMQTT source against the registry archive plus patch in CI.
- [x] Keep registry credentials out of pull-request jobs; PR images receive a
      token-free high/critical Trivy scan, while authenticated digest scanning
      and publishing run only for trusted repository events.
- [x] Build immutable AMD64/ARM64 release images once, scan each exact digest,
      and promote only those verified digests into release manifests.
- [x] Gate every image build and release on the reusable RustSec, license and
      source-policy check, and run it weekly with pinned `cargo-deny` 0.20.2.
- [x] Exercise integrations over real network boundaries: Target MQTT against
      an embedded broker and MeshCore.io against an HTTP wire mock.
- [x] Smoke-test the actual AMD64 and ARM64 image digests, including the
      direct binary entrypoint, non-root runtime, Docker healthcheck,
      authenticated MQTT CONNECT/SUBSCRIBE/PUBLISH over WebSocket, HTTP and
      SIGTERM.
- [x] Ship a scratch runtime containing only the broker, its linked runtime
      libraries and CA certificates; unused OS utilities cannot enter the
      deployed CVE surface.
- [x] Attach max-mode provenance and SBOMs to release images, preserve SARIF
      reports, and block all high/critical CVEs rather than only fixable ones.
- [x] Run explicit all-target `cargo check` and Rust documentation tests in CI.
- [x] Cache Cargo work and use isolated BuildKit cache scopes for PR, AMD64
      release and ARM64 release builds.
- [x] Cancel superseded PR runs, limit push/image triggers, and enforce job
      timeouts without cancelling an in-progress main release.
- [x] Limit autofix.ci to pull requests; `main` only runs read-only formatting
      verification in the normal Rust CI workflow.
- [x] Fail CI unless the active compiler is exactly Rust 1.99.0 and avoid
      non-deterministic blanket `apt-get upgrade` during image builds.
- [x] Use one reusable Rust verification workflow from the image pipeline;
      preserve all host and container smoke coverage without duplicate suites.
- [x] Trigger that reusable Rust workflow when its own CI definition changes,
      as well as for broker, test, deployment and smoke-test changes.
- [x] Remove obsolete retained-message LRU/capacity tracking for standard
      RAM-only MQTT retention. Keep bounded transient integration caches and
      deterministic performance tests without shared-runner time budgets.
- [x] Replace Target integration `String` failures with typed configuration,
      readiness, timeout, publish, callback and shutdown errors.
- [x] Require certificate-chain and hostname validation for every Target
      `mqtts://` connection and reject attempts to disable either check.

- [x] Create the `rust-migration-rmqtt-foundation` branch.
- [x] Remove the TypeScript source, JavaScript tests and Node/Bun build files.
- [x] Replace `.gitignore` with Rust/Cargo rules and track `Cargo.lock`.
- [x] Add the Cargo application and pin the Rust toolchain.
- [x] Add RMQTT with its in-process retained-message and WebSocket features.
- [x] Port YAML parsing for the active MQTT, auth, subscriber and IATA settings.
- [x] Keep deployment compatibility: `MESHCORE_*` environment overrides,
      hostname listeners, list-form `allowed_iata`, legacy `allowed_regions`/
      `IATA_whitelist`, and the `secondary_region`/`maxConnections` aliases,
      with fixtures loading the legacy shapes.
- [x] Port the stable observer error codes and bounded JSON error payloads.
- [x] Port subscriber password authentication and process-local connection limits.
- [x] Port MeshCore Ed25519 JWT-style observer authentication.
- [x] Require `auth.expected_audience` explicitly: a missing key is a config
      error, an explicit empty string disables audience validation, and
      whitespace-only values are rejected.
- [x] Complete and unit-test the RMQTT authentication/ACL hook adapter.
- [x] Route denial JSON through ordinary topic matching: observers receive it
      via their own `/error` subscription, admins on `meshcore/#` keep full
      visibility, and limited/full roles stay protected.
- [x] Normalize primary, secondary and opt-in test IATA routing consistently.
- [x] Port topic routing for public traffic and private `/internal`, `/serial`
      and observer-owned `/error` traffic.
- [x] Port admin, full-access and limited subscriber roles, including the
      limited JSON field projection used when forwarding packets and neighbors.
- [x] Port the broker `heartbeat/` publish with the legacy topic, payload and
      30 s interval, delivered immediately at start and then periodically.
- [x] Port the stale-status guard: per-public-key device timestamps reject
      older status messages with `PUBLISH_STALE_STATUS`, accept equal
      timestamps and skip missing/unparseable values, in bounded process memory.
- [x] Port denial IATA recovery for observer error routing: prefer the denial's
      own IATA, then the denied topic's IATA, then the XXX placeholder.
- [x] Route denial notifications through ordinary topic matching so observers
      receive them via their own error subscription and admin meshcore/#
      subscribers keep full visibility, while limited/full roles stay
      protected; closing denials defer the disconnect behind a flush window.
- [x] Port process-local observer session ownership: the newest established
      (handshake-completed) connection owns the public key and replaces the
      older connection; verified credentials alone never transfer ownership.
- [x] Add MQTT-over-WebSocket integration tests against the Rust process for
      accepted, denied, filtered and private messages.
- [x] Migrate GitHub Actions from Bun to locked Cargo checks and preserve a
      smoke boot that verifies the Rust MQTT-over-WebSocket handshake.
- [x] Replace the Docker build with a minimal Rust runtime that starts the
      broker directly as numeric non-root UID/GID 65532:65532.
- [x] Restore unauthenticated `GET /status` on the shared external listener,
      the built-in Docker HEALTHCHECK and Compose health settings.
- [x] Implement standard MQTT retained messages in process RAM for all
      authorized topics. No arbitrary 10,000-topic limit or 48-hour TTL:
      the incoming RETAIN bit controls storage, replacement and explicit
      zero-byte clearing; data disappears after broker restart. Honor MQTT 5
      explicit Message Expiry Interval and role-filtered retained replay.
- [x] Port target MQTT forwarding for exact observer-owned `status`, `packets`
      and `neighbors` topics, including QoS 0 write callbacks, offline/timeout/
      bounded forwarding queue and unmodified MQTT RETAIN flags. No synthetic
      retention TTL or capacity eviction is applied at the target.
- [x] Serialize target MQTT publishes through one bounded FIFO worker queue so
      retained neighbor publishes reach the target in offer order.
- [x] Pin target QoS 0 callbacks to their publish: submissions are serialized
      and the eventloop completes callbacks in strict FIFO, with failed
      channel submissions removed by id.
- [x] Make target publish timeouts cancellation-safe: abandoned callbacks stay
      queued and are consumed by their own Outgoing event, so a later event
      can never complete a wrong callback; timeouts drop the message and the
      worker continues.
- [x] Port the stateless MeshCore.io ingress/upload runtime with bounded
      deduplication and queues, verified adverts, 32-byte seed and 64-byte
      expanded-key signatures, response classification, exponential retries,
      drops and queue counters.
- [x] Restore the ~1 s ingress retry backoff between failed attempts and drop
      permanently unparseable ingress topics immediately.
- [x] Replace the README with Rust build, configuration and operations guidance.
- [x] Handle SIGINT/SIGTERM with bounded shutdown of listeners, MQTT sessions,
      MeshCore.io workers and target MQTT forwarding.
- [x] Close the migration-review identity and boundary gaps: subscriber names
      cannot shadow `v1_` observers or collide by case, JWT time arithmetic is
      saturating across all `i64` values, and zero payload limits are rejected.
- [x] Decode target URL credentials as URL components without treating `+` as
      a form-space, and redact subscriber, target and signing secrets from all
      configuration `Debug` output.
- [x] Keep deterministic bounded eviction for transient integration state.
      MQTT retained values have no implicit eviction or expiry and are held
      in RAM until explicitly replaced, cleared or broker restart.
- [x] Enforce Last Will ACL and payload validation explicitly around RMQTT's
      Will path and black-hole denied Wills. Allowed Last Wills preserve their
      original RETAIN flag locally and on target MQTT.
- [x] Apply the stale-status guard to accepted status Last Wills before broker
      routing, target forwarding or MeshCore.io ingress.
- [x] Match deployed JavaScript status-date inputs: RFC 3339, RFC 2822,
      date-only and offset-less ISO datetimes are accepted, with naive values
      explicitly interpreted as UTC.
- [x] Bound stale-status history with deterministic legacy insertion-order
      eviction instead of `HashMap` iteration order.
- [x] Bound the shared HTTP/WebSocket frontend to 4,096 concurrent connections
      and eliminate its internal ephemeral-port TOCTOU by retaining a
      `SO_REUSEPORT` reservation until RMQTT has bound the same address.
- [x] Enforce `mqtt.ws_max_payload_bytes` on the complete incoming WebSocket
      message, including fragmented messages and messages containing several
      individually valid MQTT packets.
- [x] Make MeshCore.io shutdown cooperative: in-flight HTTP work is cancelled,
      workers are joined, and full-map cleanup runs in a dedicated periodic task
      instead of on every ingress attempt while holding the synchronous
      state lock.
- [x] Replace public string-only MeshCore.io startup and healthcheck failures
      with typed errors that preserve their source and distinguish invalid
      signing keys, HTTP client setup, requests, status responses and bodies.
- [x] Split configuration, MQTT auth/policy/broker adapters, MeshCore.io,
      Target MQTT and the HTTP/WebSocket frontend into responsibility-based
      modules with local invariants, while preserving wire behavior and
      process-local ownership.
- [x] Version the legacy TS/Aedes compatibility expectations as a deterministic
      fixture consumed by the real MQTT-over-WebSocket test, with every
      deliberate RETAIN, MQTT 5 and Target difference identified explicitly.
- [x] Run the actual Eclipse Paho Go client against the Rust broker with a
      synthetic firmware observer, QoS 0/1, reconnect and retained replay.
- [x] Exercise Target `mqtts://` from the built nonroot `scratch` image with a
      synthetic CA: valid CA/hostname connects, while wrong hostname and
      untrusted CA are rejected.
- [x] Replace the remaining generic MeshCore.io ADVERT/signing/ingress errors
      with typed errors, preserving source errors and existing diagnostics.

## Verification commands and coverage

The [issue #273 deployment report](tests/external/deployment-273.md) records
public WSS/Paho observations and isolated tests of the exact deployed AMD64
scratch image through Traefik, Target TLS failure/recovery, and signed
MeshCore.io HTTP failure/recovery/shutdown. Physical firmware and real ARM64
deployment checks remain separate from that evidence.

- `cargo fmt --all -- --check`
- `cargo check --all-targets --locked`
- `cargo test --all-targets --locked`
- `cargo clippy --all-targets --locked -- -D warnings`
- `cargo test --doc --locked`
- `cargo build --release --locked`
- MQTT-over-WebSocket integration tests exercise IATA normalization,
  subscriber-role delivery, secondary-IATA denial, private serial routing and
  observer session takeover. A legacy wire matrix additionally covers
  CONNACK-5 auth denial, firmware-style observer auth, QoS 0 telemetry,
  observer denial JSON, FULL_ACCESS delivery and reconnect/resubscribe with
  retained replay.
- Heartbeat integration tests exercise the immediate-at-start and periodic
  `heartbeat/` publishes, per-role visibility and observer subscription denial.
- Stale-status integration and unit tests exercise newer/equal/older device
  timestamps, skipped missing/invalid values, per-key isolation, TTL expiry
  and the `PUBLISH_STALE_STATUS` denial reaching only the observer error topic.
- Retained-message tests cover retain flag semantics across status, packets
  and neighbors, replacement and explicit clearing, unlimited topic count,
  MQTT 5 message expiry, RAM-only restart and per-role payload views.
- Target integration tests exercise the exact forwarding policy, offline and
  queue drops, recovery when the remote broker comes online, write-success
  counters and standard pass-through RETAIN behavior (without synthetic target
  eviction or clears).
- MeshCore.io tests verify both signing-key formats, retry/completion/drop
  accounting, real HTTP handling for terminal 400 and retryable 408/429/5xx,
  recovery to a successful response, server-side signature verification,
  bounded deterministic deduplication, normalized radio state and cancellation
  of an in-flight HTTP upload during shutdown.
- Boundary tests cover exact/+1 JSON and serial payload sizes, JWT `i64`
  extremes/expiry/future skew, target credentials containing `+`, `%2B`, `%20`
  and Unicode, case-insensitive subscriber identity collisions, and exact/+1
  WebSocket-message limits across composite MQTT packets and fragmented frames.
- Last Will broker tests cover reserved-topic denial, takeover suppression,
  ordinary live delivery and retained replay/target forwarding.
- The production smoke test probes `/status`, runs the image healthcheck,
  performs authenticated MQTT CONNECT/SUBSCRIBE/PUBLISH over WebSocket and
  verifies clean SIGTERM exit.
- Manual WebSocket upgrade against the running RMQTT listener returned
  `101 Switching Protocols` with the `mqtt` subprotocol.
- `tests/fixtures/legacy-wire-matrix.json` records the frozen TypeScript/Aedes
  expectation, Rust result, owning regression test and rationale for each
  intentional difference. `tests/broker_core.rs` consumes its wire fixtures.
- `tests/external/run-local-beacon-paho.sh` starts the broker with synthetic
  credentials and runs the actual Eclipse Paho Go client through `/mqtt`.
- `tests/external/run-target-tls.sh` builds and validates the production
  `scratch` image against positive and negative CA/hostname combinations.
  These external checks are reproducible supplements, not substitutes for CI;
  physical firmware and public-service checks require their own test access.

## Ownership audit

The remaining shared state is intentional process-local coordination, not
unowned background work:

| Runtime area | State/task owner | Stop admission/cancellation | Join evidence |
| --- | --- | --- | --- |
| RMQTT | `ServerContext` and the broker task | frontend admission closes, authorization stays active through session disconnect | `main` awaits the broker shutdown step with a bound |
| Target MQTT | one FIFO worker owns its receiver; network sink owns its event loop | dropping the sender stops admission; shutdown drains to a deadline | worker and sink handles are joined or explicitly aborted after the deadline |
| MeshCore.io | runtime owns ingress/upload workers and cleanup task | `stopping` rejects offers and `Notify` cancels waits/in-flight work | every stored task handle is joined by `stop()` |
| Heartbeat/notifications | owning runtime stores each task handle | shutdown notification or explicit task stop | handles are awaited during broker shutdown |

The cancellation, timeout and delayed-callback tests found no reproducible task
leak, callback misassociation or lock held across an `.await`. The audit
therefore keeps the existing shared state rather than introducing a speculative
actor or persistence layer.

- RMQTT owns sockets, sessions, subscriptions, routing and retained packets
  through `ServerContext`; shutdown stops admission, keeps ACL hooks active, stops
  the broker task and explicitly disconnects the remaining sessions.
- `ObserverRegistry` is the single authoritative registry of established
  observer ownership: one map from public key to exact RMQTT connection
  generation behind one lock, shared by activation, publish/subscribe ACL,
  delivery authorization, route filtering and the observer count so no two
  of them can diverge. Activation atomically replaces and returns the
  displaced generation (disconnected only after the lock is released);
  release removes only the exact generation. Its synchronous critical
  sections contain no `.await`.
- Target MQTT has one FIFO worker that owns its receiver and publish order.
  Producers hold only a bounded sender; `stop()` closes it, drains with a
  deadline, joins or aborts the owned task, then stops the network sink.
- MeshCore.io workers share the bounded in-memory ingress/job/radio state with
  the cleanup task because all four workflows update the same counters and
  deduplication decisions. Task handles are stored by the runtime and joined
  during cooperative shutdown; no state or task survives process restart.
- The status timestamp guard and retained store are short-lived synchronous or
  Tokio mutexes respectively because RMQTT invokes them concurrently. Neither
  lock is held across unrelated network work.

This audit deliberately keeps necessary cross-task coordination instead of
adding speculative actors, databases or durability abstractions. New mutable
state must identify its owner, cancellation path and shutdown join point here
or next to the implementation.

## Compatibility target for this phase

The current runnable milestone covers RMQTT, MQTT 3.1.1 over WebSocket,
authentication, publish/subscribe ACLs and machine-readable observer errors.
Authentication failures continue to use CONNACK return code 5; MQTT 3.1.1
cannot carry the textual error code. Publish failures retain their stable
`PUBLISH_*` code and are delivered as bounded JSON on the observer-owned error
topic.

Accepted publishes from the current observer session owner now feed the two
optional integrations. Target MQTT remains at-most-once with no retry queue;
MeshCore.io retries only transient network, 408/429 and 5xx failures in bounded
process memory. Both integrations and every counter reset on restart.

The legacy JavaScript runtime is intentionally absent from the current project. Consult the current release workflow and deployment guide for release readiness, not this historical checklist.
