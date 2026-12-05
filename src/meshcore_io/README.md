# MeshCore.io implementation

[Source map](../README.md) · [Operator guide](../../docs/integrations.md#meshcoreio)

The integration processes accepted observer status and packet traffic into signed, verified node-advert uploads. It is independent of subscriber payload projection and has no persistent queue.

| File | Responsibility |
| --- | --- |
| [runtime.rs](runtime.rs) | `MeshcoreIoRuntime`, `RuntimeState`, ingress/worker/cleanup loops |
| [ingress.rs](ingress.rs) | `IngressEntry`, `ObserverState`, `PacketCandidate` and input bounds |
| [advert.rs](advert.rs) | ADVERT parsing and signature verification |
| [radio.rs](radio.rs) | Radio parameter normalization |
| [queue.rs](queue.rs) | `JobRow`, `JobStatus`, `NodeState`, `JobAdmission` and `QueueStats` |
| [signing.rs](signing.rs) | `SigningIdentity`, `SignedRequest`, seed/expanded-key signing |
| [poster.rs](poster.rs) | `HttpMeshcorePoster` and HTTP response classification |
| [types.rs](types.rs) | `UploadJob`, `RadioParams`, `MeshcorePoster` and `PosterResult` |

## Pipeline

```text
accepted MQTT → offer_publish → bounded ingress / dedup
    status → remembered radio state
    packets → raw ADVERT → verified signature + radio state
            → admit_job → Pending / Processing / Retry
            → signed HTTP request → completion or drop
```

`MeshcoreIoRuntime::start` returns None if disabled. Otherwise it constructs an `HttpMeshcorePoster` and shared `Arc<RuntimeInner>`; `RuntimeState` is behind a synchronous Mutex, `Notify` wakes workers and owned task handles coordinate shutdown. `MeshcorePoster` is the network interface used by tests to inject outcomes.

`offer_publish` performs bounded admission/deduplication. The ingress loop claims work under the lock and processes outside it. Status updates observer radio cache; `packet_candidate` requires a JSON object with a string `origin_id` matching the topic's observer key, and extracts hex bytes from the first supported string field (`raw`, `packet`, `payload`, `data`). Standalone strings, raw text and missing-identity fallback are outside the authorized broker contract. ADVERT verification, supported type checks and coordinate-length validation must happen before job admission. The original verified packet is uploaded, not separately decoded name or coordinate fields. Packet-candidate parsing enforces a 16 KiB MQTT payload limit and 1024-character raw packet hex limit. Ingress admission is bounded by the greater of 10000 entries and twenty times max_queued_uploads. Missing radio state or upload queue capacity can retry ingress; malformed input is terminal.

## Queue and worker state

`RuntimeState` contains a `VecDeque` of ingress entries, `IndexMap` caches for deduplication and observer radio state, job rows and node state. Cleanup is periodic and bounds caches (50000 dedup entries, 10000 observer entries, 50000 node entries). Ingress and observer state have 24-hour retention; seen-advert history 72 hours. These are transient cache lifetimes, not MQTT retained expiry.

`admit_job` checks duplicate/cooldown and configured capacity; `JobAdmission` distinguishes Enqueued, Duplicate, Cooldown and CapacityRejected. `claim_job` atomically marks eligible work Processing; workers call the poster outside the state lock, then update the exact row. Retry scheduling respects attempt limits and delay. Node state tracks cooldown and accepted timestamps. `QueueStats` is the operational snapshot; completed jobs include terminal rejection, not just remote acceptance.

`UploadJob` carries only retry allowance, advert timestamp, node public key, raw packet hex and radio parameters. The queue allocates its own numeric row ID. No extra UUID, decoded advert metadata or observer name is stored; the signed payload does not use them.

## Signing and HTTP

`SigningIdentity` accepts a seed or valid expanded private key; empty config generates a fresh identity. `SignedRequest` carries data, signature and publicKey. Upload data contains radio parameters and links; signing uses Ed25519 over SHA-256(data). Preserve the tested wire encoding for both key representations. Never log private signing material.

`HttpMeshcorePoster` owns reqwest Client with configured timeout. It bounds response body and diagnostic text, classifies accepted/permanently rejected/retryable results and supports dry-run. The response classifier first accepts `NODES_INSERTED`, then treats `ERR_ADVERT_*`, `ERR_COORDS_*`, other successful HTTP responses and other 4xx responses as terminal rejections. Transport/read failures, oversized responses and remaining HTTP failures (including 408, 429 and 5xx without terminal codes) can retry. Dry-run signs locally and returns a terminal result without HTTP. Retry backoff is exponential with bounded jitter.

`stop` signals workers and joins owned tasks; no lock is held across HTTP I/O. Restart clears caches, jobs, counters and generated signing identity. See [external checks](../../tests/external/README.md) and [AGENTS.md](AGENTS.md) for invariants.
