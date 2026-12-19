# Broker statistics

The main loop owns the reporter and 20 ms scheduler probe. Keep the stdout contract in [operations](../../docs/operations.md) and its byte-for-byte test synchronized. Never include identifiers. Rotate interval events under one short lock. Keep process sampling and output off Tokio workers.

Process measurements target the glibc Linux production image. Test queue sampling with a stalled transport, retain clone-aware byte accounting, and never convert missing measurements to zero. A slow-client event is observational and does not change delivery or termination policy.
