# Broker statistics

By default the reporter writes one [STATS] line to stdout per minute. Set `broker.stats_log` to `false` to disable it. Ingress owns the counters shared by the frontend and MQTT hooks. Each event counter rotates independently using a relaxed atomic swap. Socket guards count successful upgrades until transport drop. Read current roles from the generation table and retained entries from the broker store.

Keep [operations](../../docs/operations.md) synchronized with the emitted fields. Use the existing WebSocket copy path and original payloads in both modes. Keep file access and stdout writes off Tokio workers. Never log client identifiers or credentials in statistics.
