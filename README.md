# MeshCore MQTT Broker

A self-hosted MQTT broker that collects status, packets and neighbor information from MeshCore observers and delivers them to dashboards and other MQTT clients. Run it with Docker; no database required.

[Quick start](#quick-start) · [Connect a client](docs/protocol.md#connect-a-client) · [Production deployment](docs/deployment.md#production-deployment) · [Documentation](docs/README.md)

## Currently in use by:

- [Meshat.se](https://meshat.se/) ([MeshCore MQTT instance](https://meshcore-mqtt.meshat.se))
- [Greater Boston Mesh](https://bostonme.sh/)

## Quick start

You'll need Docker with Compose. The [Docker Compose guide](docs/deployment.md#quick-start-with-docker-compose) walks through configuring a local subscriber, starting the broker and checking `/status`. Then [connect an MQTT client](docs/protocol.md#connect-a-client) and subscribe to `heartbeat/` to confirm that the connection works. Receiving telemetry also requires a publishing observer and a policy that permits access.

> [!IMPORTANT]
> Clients connect using **MQTT 3.1.1 or MQTT 5 over WebSocket**. The broker does not accept plain MQTT over TCP or terminate TLS. For public access, use a [trusted TLS reverse proxy](docs/deployment.md#production-deployment) and keep the unencrypted listener private.

## How it works

```mermaid
flowchart LR
    O[MeshCore observers] --> B[MeshCore MQTT Broker]
    B --> S[Dashboards and MQTT clients]
    B -.-> T[Another MQTT broker]
    B -.-> M[MeshCore.io]
```

- **Observer authentication:** Firmware-generated, signed MeshCore credentials identify publishers.
- **Subscriber policies:** Each account has a policy that controls topic access and can redact payload fields.
- **Optional forwarding:** Send allowed telemetry to another MQTT broker or upload verified node adverts to MeshCore.io. The external services manage their own retention separately.
- **Local state:** Sessions live in memory and are cleared on restart. Incoming MQTT RETAIN is ignored; retained messages are never stored. Configuration is read at startup.

## Documentation

| Task | Guide |
| --- | --- |
| Connect a MeshCore observer | [Observer setup](docs/protocol.md#connect-a-meshcore-observer) |
| Configure the broker | [Configuration reference](docs/configuration.md) |
| Manage topic access or redact fields | [Subscriber policies](docs/policies.md) |
| Forward telemetry or upload verified adverts | [Integrations](docs/integrations.md) |
| Monitor the broker or troubleshoot | [Operations](docs/operations.md) |
| Understand, build or test the broker | [Architecture](docs/architecture.md) · [Development](docs/development.md) |

## Support and security

Report bugs and request features in [GitHub Issues](https://github.com/Bjorkan/meshcore-mqtt-broker/issues). Report vulnerabilities privately as described in the [security policy](SECURITY.md). Keep passwords, tokens, private keys and sensitive configuration out of reports.

## AI-generated code disclosure

The source code was created using OpenAI GPT-6 with light human guidance and oversight. Review the code and your configuration before deploying to production. The software is provided as is, without warranty.

## License

[MIT License](LICENSE.md) · [Third-party notices](THIRD_PARTY_NOTICES.md)
