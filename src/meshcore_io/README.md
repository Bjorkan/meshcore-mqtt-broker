# MeshCore.io implementation

[Source map](../README.md) · [Operator guide](../../docs/integrations.md#meshcoreio)

The integration processes accepted observer status and packet traffic into signed, verified node-advert uploads. It is independent of subscriber payload projection and has no persistent queue.

| File | Responsibility |
| --- | --- |
| [runtime.rs](runtime.rs) | `MeshcoreIoRuntime`, `RuntimeState`, ingress and upload worker loops |
| [ingress.rs](ingress.rs) | `IngressEntry` and bounded raw-byte extraction |
| [advert.rs](advert.rs) | ADVERT parsing and signature verification |
| [radio.rs](radio.rs) | Radio parameter normalization |
| [queue.rs](queue.rs) | `JobRow`, `JobStatus`, `JobAdmission` and `QueueStats` |
| [signing.rs](signing.rs) | `SigningIdentity`, `SignedRequest`, seed/expanded-key signing |
| [poster.rs](poster.rs) | `HttpMeshcorePoster` and HTTP response classification |
| [types.rs](types.rs) | `UploadJob`, `RadioParams`, `MeshcorePoster` and `PosterResult` |

## Pipeline

```text
accepted MQTT → offer_publish → bounded ingress
    status → remembered radio state
    packets → raw ADVERT → verified signature + radio state
            → admit_job → Pending / Processing / Retry
            → signed HTTP request → completion or drop
```

`MeshcoreIoRuntime::start` returns None if disabled. Otherwise it constructs an `HttpMeshcorePoster` and shared `Arc<RuntimeInner>`; `RuntimeState` is behind a synchronous Mutex, `Notify` wakes workers and owned task handles coordinate shutdown. `MeshcorePoster` is the network interface used by tests to inject outcomes.

`offer_publish` performs bounded admission only. The single ingress worker moves a ready entry out of the queue under the lock and processes it outside the lock. A single in-flight flag reserves its slot so retrying cannot exceed capacity. The caches are size-bounded; there is no expiry timer or cleanup sweep. Status updates observer radio cache from `radio` CSV (four numbers: frequency MHz, bandwidth kHz, SF, CR; older CSV units still normalized). The worker associates packets with the already-authorized topic key; `packet_candidate` only extracts JSON `raw` bytes (upper/lowercase hex and ASCII spaces). The broker ACL checks any supplied packet origin_id and requires it for status. Keepalives, clears and envelopes without usable raw bytes do not create upload work. Do not interpret decoded payload aliases, standalone text, hex prefixes, separate radio fields or labeled radio strings. ADVERT verification, supported type checks and coordinate-length validation must happen before job admission. The original verified packet is uploaded, not separately decoded name or coordinate fields. Packet-candidate parsing enforces a 16 KiB MQTT payload limit and 1024-character raw packet hex limit. Ingress is limited to 1024 entries including the active entry, each at most 16 KiB, and exact non-test status/packets topics. The upload queue limit is independently configured (1–4096, default 250). Missing radio state can retry briefly; upload capacity pressure, invalid ADVERT signatures and invalid structure are terminal.

## Queue and worker state

`RuntimeState` contains a `VecDeque` of ingress entries, an observer radio cache, job rows and last terminal advert timestamps. The radio cache (10000 entries) and node timestamp history (50000 entries) evict their oldest entries at capacity. A terminal advert watermark stops suppressing uploads after 72 hours of monotonic time, checked on admission rather than by a cleanup worker. The radio cache has no expiry timer. There is no separate MQTT-payload deduplication cache or ingress lifetime timer. Only verified node timestamps and outstanding jobs suppress duplicate uploads. Repeated status is processed in order so a change back to a previous radio profile is not suppressed.

`admit_job` checks terminal timestamp history, one outstanding job per node and configured capacity; `JobAdmission` distinguishes Enqueued, Duplicate and CapacityRejected. The one-job-per-node invariant replaces the redundant cooldown. `claim_job` atomically marks eligible work Processing; workers call the poster outside the state lock, then complete or reschedule the unique row for that node. Retry scheduling respects attempt limits and delay. Terminal HTTP rejections and dry-run also advance the last processed timestamp; transient exhausted jobs do not. `QueueStats` is the operational snapshot; completed jobs include terminal rejection, not just remote acceptance.

`UploadJob` carries only advert timestamp, node public key, raw packet hex and radio parameters. The runtime reads the retry allowance from its configuration rather than copying it into every job. The node public key identifies the unique outstanding job. No extra UUID, decoded advert metadata or observer name is stored; the signed payload does not use them.

## Signing and HTTP

`SigningIdentity` accepts a seed or valid expanded private key; empty config generates a fresh identity. `SignedRequest` carries data, signature and publicKey. Upload data contains radio parameters and links; signing uses Ed25519 over SHA-256(data). Preserve the tested wire encoding for both key representations. Never log private signing material.

`HttpMeshcorePoster` owns reqwest Client with configured timeout. It bounds the response body and reports only HTTP status/API code for response diagnostics, classifies accepted/permanently rejected/retryable results and supports dry-run. The response classifier first accepts `NODES_INSERTED`, then treats `ERR_ADVERT_*`, `ERR_COORDS_*`, other successful HTTP responses and other 4xx responses as terminal rejections. Transport/read failures, oversized responses and remaining HTTP failures (including 408, 429 and 5xx without terminal codes) can retry. Dry-run signs locally and returns a terminal result without HTTP. Retries use the configured fixed delay and Tokio monotonic time.

`stop` stops admission, aborts and joins owned tasks; no lock is held across HTTP I/O. Restart clears caches, jobs, counters and generated signing identity. See [external checks](../../tests/external/README.md) and [AGENTS.md](AGENTS.md) for invariants.

Operational status separates accepted, rejected and dry-run completions, plus one ingress loss counter. Completed uploads is the sum of those terminal completion outcomes. HTTP redirects are not followed. Repeated ingress/upload drop warnings are emitted at powers of two rather than for every dropped item.

Radio cache keys incorporate canonical IATA, observer public key and exact RMQTT connection generation. A reconnect needs its own status sample; other IATAs and displaced generations cannot supply it. Missing same-generation status may arrive late during the bounded retry window. Upload capacity pressure drops the entry rather than retrying. Each upload carries its own radio parameters. See the [reference map uploader](https://github.com/recrof/map.meshcore.io-uploader/blob/dc88b71f45e0b900ba35d3e14b270bc4c4a8d536/index.mjs) for the original verified ADVERT / per-node timestamp / signed request flow.

The two bounded stages deliberately remain separate: slow HTTP cannot block processing later observer radio/status messages or verifying incoming ADVERTs. No new scheduler or cleanup worker is required.

ADVERT signature verification uses strict Ed25519 verification and rejects weak keys.
