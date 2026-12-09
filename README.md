# MeshCore MQTT Broker

**A lightweight, self-hostable MQTT broker for MeshCore observers and the applications that listen to them.**

Collect device status, packets and neighbor information from authenticated MeshCore observers. Give dashboards and tools controlled access to that data, or forward it to other services.

You can run your own instance on a server or home lab using Docker. No database is required.

## Projects using this broker

- [Meshat.se](https://meshat.se/) ([MeshCore MQTT instance](https://meshcore-mqtt.meshat.se))
- [Greater Boston Mesh](https://bostonme.sh/)

## How it works

```mermaid
flowchart LR
    O[MeshCore observers] --> B[MeshCore MQTT Broker]
    B --> S[MQTT subscribers]
    B --> T[Other MQTT broker - optional]
    B --> M[MeshCore.io - optional]
```

- **Observers** send MeshCore telemetry using their signed device identity.
- **Subscribers** receive the topics and payload fields permitted by their assigned policy.
- **Optional integrations** forward telemetry to another MQTT broker or verified node adverts to MeshCore.io.

The broker is a service, not a dashboard or firmware replacement. It supports MQTT 3.1.1 and MQTT 5 over WebSocket. See [MQTT protocol](docs/protocol.md) for the interface.

## Where to start

Choose what you want to do. Each guide explains its subject independently and links to the relevant next steps.

| I want to… | Read |
| --- | --- |
| Run a broker on my own machine | [Getting started](docs/deployment.md#quick-start-with-docker-compose) |
| Connect an observer, dashboard or MQTT client | [Connecting clients](docs/protocol.md#connect-a-client) |
| Understand and change configuration settings | [Configuration reference](docs/configuration.md) |
| Give users access to specific topics and fields | [Subscriber policies](docs/policies.md) |
| Put the broker online securely | [Production deployment](docs/deployment.md#production-deployment) |
| Forward data or upload node adverts | [Integrations](docs/integrations.md) |
| Monitor the broker or troubleshoot a problem | [Operations and errors](docs/operations.md) |
| Understand how the broker is built | [Architecture](docs/architecture.md) |
| Build, test or contribute code | [Development](docs/development.md) |

See the [complete documentation index](docs/README.md) for a reading order and source documentation.

## Things to know before deploying

- The broker listens on **plain HTTP/WebSocket**, not ordinary TCP MQTT or native TLS. Use a trusted reverse proxy for public HTTPS/WSS.
- Configuration is loaded at startup. Restarting clears local sessions, retained messages and other runtime state.
- Subscriber access is controlled by one policy per account. Public wildcard grants do not automatically expose private routes.
- Target MQTT and MeshCore.io are optional and have independent data-access and retention behavior.

Read the [security policy](SECURITY.md) before exposing the service publicly.

## Support

Report bugs or request features through [GitHub Issues](https://github.com/Bjorkan/meshcore-mqtt-broker/issues). For vulnerabilities, follow [private reporting instructions](SECURITY.md). Never include passwords, tokens, private keys or sensitive configuration.

## AI-generated code disclaimer

The source code in this project was **created using OpenAI GPT-6, with light human guidance and oversight**. While care has been taken to test and verify the implementation, AI-generated code can contain mistakes, bugs, or security vulnerabilities. Review and evaluate the code and its configuration carefully before using it in a production environment. The software is provided **as is**, without warranty, as described in the license below.

## License

Released under the [MIT License](LICENSE.md). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for additional attribution.
