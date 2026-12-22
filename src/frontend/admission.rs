//! Admission before the HTTP request header has been read.
//!
//! Per-address limits in `ingress` apply only once the header (and any
//! `X-Forwarded-For`) is known, which can take up to the header timeout.
//! `PendingHeaders` caps how many connections one transport address may
//! hold in that phase, so a single slow-header client cannot occupy every
//! frontend slot.

use super::proxy::is_trusted_proxy;
use crate::config::IpNetwork;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// Connections one transport address (IPv6 grouped by /64) may have waiting
/// for their HTTP header at once. Real clients send it immediately.
pub const MAX_PENDING_HEADERS_PER_PEER: u32 = 16;

/// Counts header-phase connections per transport address.
#[derive(Clone, Default)]
pub struct PendingHeaders(Arc<Mutex<HashMap<IpAddr, u32>>>);

/// One header-phase slot; dropping it frees the slot. `None` inside means
/// nothing was counted (trusted proxy or loopback peer).
pub struct HeaderPermit(Option<(PendingHeaders, IpAddr)>);

impl PendingHeaders {
    /// Admit a new connection from `peer` into the header phase, or `None`
    /// when that address already has `MAX_PENDING_HEADERS_PER_PEER`. Trusted
    /// proxies (which carry many clients) and loopback peers (the local
    /// healthcheck) are not counted.
    pub fn admit(&self, peer: IpAddr, trusted_proxies: &[IpNetwork]) -> Option<HeaderPermit> {
        let peer = peer.to_canonical();
        if peer.is_loopback() || is_trusted_proxy(peer, trusted_proxies) {
            return Some(HeaderPermit(None));
        }
        let address = crate::ingress::group(peer);
        let mut counts = self.0.lock().expect("pending header counts");
        let count = counts.entry(address).or_default();
        if *count >= MAX_PENDING_HEADERS_PER_PEER {
            return None;
        }
        *count += 1;
        Some(HeaderPermit(Some((self.clone(), address))))
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.lock().expect("pending header counts").is_empty()
    }
}

impl HeaderPermit {
    /// A permit that counts nothing, for callers without header admission.
    pub fn unlimited() -> Self {
        Self(None)
    }
}

impl Drop for HeaderPermit {
    fn drop(&mut self) {
        let Some((pending, address)) = self.0.take() else {
            return;
        };
        let mut counts = pending.0.lock().expect("pending header counts");
        if let Some(count) = counts.get_mut(&address) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&address);
            }
        }
    }
}
