# Documentation

[Project home](../README.md)

Start here if you want to learn the broker from the beginning, or jump straight to the guide you need. The documentation is organized by task, not by source-code layout.

## Running and using the broker

| Guide | What you will learn |
| --- | --- |
| [Getting started](deployment.md#quick-start-with-docker-compose) | Start a local Docker installation and verify it is running |
| [Connecting clients](protocol.md#connect-a-client) | Connect a subscriber or MeshCore observer and understand MQTT topics |
| [Configuration](configuration.md) | Set up the listener, IATA codes, credentials and environment variables |
| [Subscriber policies](policies.md) | Control topic access, delegate commands and remove sensitive fields |
| [Production deployment](deployment.md#production-deployment) | Secure public access, configure a proxy, upgrade and roll back |
| [Integrations](integrations.md) | Forward telemetry or upload verified adverts |
| [Operations and troubleshooting](operations.md) | Read status counters, diagnose errors and recover from incidents |

Suggested order for a new self-hosted installation: **Getting started → Connecting clients → Configuration → Subscriber policies → Production deployment → Operations.** Enable integrations only if needed.

If you only consume data from an existing broker, start with [Connecting clients](protocol.md#connect-a-client), then [Subscriber policies](policies.md) to understand what your account can receive.

## Developing the broker

| Guide | What you will learn |
| --- | --- |
| [Architecture](architecture.md) | Runtime components, message flow, authorization and ownership |
| [Development and verification](development.md) | Build, test, CI and vendored RMQTT maintenance |
| [Source module map](../src/README.md) | Navigate the implementation and module-specific READMEs |
| [External integration tests](../tests/external/README.md) | Exercise real network and container boundaries |
| [Agent instructions](../AGENTS.md) | Maintenance rules for coding agents and contributors |

## Security and project information

[Security policy](../SECURITY.md) · [License](../LICENSE.md) · [Third-party notices](../THIRD_PARTY_NOTICES.md).

The guides are the authoritative human-facing references. Module READMEs describe code responsibilities; scoped AGENTS.md files prescribe maintenance invariants. Update the relevant guide with each behavior change.
