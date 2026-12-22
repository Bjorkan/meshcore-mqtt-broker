# Rust implementation

[Project home](../README.md) · [Architecture](../docs/architecture.md) · [Development](../docs/development.md)

This directory implements one stateless broker process. The application owns the MeshCore-specific rules, integrations and external HTTP/WebSocket frontend; vendored RMQTT owns the MQTT protocol machinery. Read the module guide matching the behavior you want to understand.

## Module map

| Module | Responsibility |
| --- | --- |
| [config](config/README.md) | YAML input from the fixed config path, validation and compiled access policies |
| [mqtt](mqtt/README.md) | Credentials, authorization, RMQTT adapter and observer ownership |
| [frontend](frontend/README.md) | HTTP status, trusted proxy handling and WebSocket transport |
| [target_mqtt](target_mqtt/README.md) | Optional ordered outbound MQTT forwarding |
| [meshcore_io](meshcore_io/README.md) | Optional verified ADVERT processing and signed HTTP uploads |

## Entry points and startup

[`lib.rs`](lib.rs) exports the modules for the binary and integration tests. [`main.rs`](main.rs) loads the configuration, starts logging and passes the shutdown signal to [`runtime.rs`](runtime.rs), the composition root that constructs and connects those modules.

1. Tokio starts the async runtime. `main` reads and validates the config file (`/run/configs/meshcore-mqtt-broker-config.yaml`, or the path in the optional `MESHCORE_CONFIG`; the only source of settings) and the result is shared as `Arc<Config>`. Tracing then starts at `broker.log_level`; the loaded path, `Config::startup_warnings` and one warning per ignored `MESHCORE_*` override or `RUST_LOG` are logged. The healthcheck CLI path probes HTTP and exits without starting a broker.
2. `runtime::run` binds the external listener and reserves a loopback address for RMQTT. `SO_REUSEPORT` allows RMQTT to bind before the reservation is dropped, avoiding an ephemeral-port close/rebind race.
3. One `ServerContext`, `ObserverRegistry`, `PolicyRouter` and `MemoryRetainStorage` are created. Optional integrations start. `MeshcoreHandler` registers security hooks before the MQTT server runs.
4. The RMQTT listener disables anonymous access, enables PROXY protocol, and applies packet, topic-level and subscription-count limits. A `JoinSet` owns external connection tasks; a `Semaphore` limits them to 4096, with 8 extra loopback-only slots, and `PendingHeaders` caps header-phase connections per address.
5. The main `tokio::select!` loop handles accepts, completed tasks, shutdown signals and unexpected MQTT server termination. Accept errors are logged and retried after a short pause instead of stopping the broker.

## Ownership and shutdown

Arc clones share immutable configuration or shared runtime handles, not copies of broker state. Synchronous mutexes protect short registry operations; asynchronous I/O runs after releasing those locks. Integration workers own their task handles and queues.

Shutdown stops admission, aborts/joins heartbeat and listener tasks, disconnects sessions, shuts down frontend tasks, stops delayed-close tasks, then stops integrations. Individual session/integration shutdown steps have five-second deadlines. No database or durable recovery exists.

For exact wire behavior, see [protocol](../docs/protocol.md). Follow [source maintenance rules](AGENTS.md) when modifying the implementation.
