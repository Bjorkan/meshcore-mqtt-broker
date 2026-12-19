# Broker statistics

The main loop polls the optional reporter once per minute. Ingress owns the counters shared by the frontend and MQTT hooks. Each event counter rotates independently using a relaxed atomic swap. Socket guards count successful upgrades until transport drop. Read current roles from the generation table and retained entries from the broker store.

Keep [operations](../../docs/operations.md) synchronized with the emitted fields. Use the existing WebSocket copy path and original payloads in both modes. Keep file access and stdout writes off Tokio workers. Never log client identifiers or credentials in statistics.
