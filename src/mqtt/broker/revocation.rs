use super::MeshcoreHandler;
use crate::ingress::Rules;
use rmqtt::types::Id;
use std::{
    collections::HashMap,
    io,
    net::IpAddr,
    ops::Deref,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub(super) struct Session {
    revoked: bool,
    pub(super) subscriber: bool,
}
/// Authenticated generations. `revoked` counts entries whose flag is set,
/// so the per-delivery check can skip the shared lock when nothing is
/// revoked. Both are changed together under the map lock.
#[derive(Default)]
pub(super) struct SessionTable {
    map: Mutex<HashMap<Id, Session>>,
    pub(super) revoked: AtomicUsize,
}
impl Deref for SessionTable {
    type Target = Mutex<HashMap<Id, Session>>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}
pub(super) type Sessions = Arc<SessionTable>;

impl MeshcoreHandler {
    pub(super) fn blocked_login(&self, ip: IpAddr, key: Option<&str>, rules: &Rules) -> bool {
        if rules.ip(ip) {
            return true;
        }
        if rules.key(key) {
            self.ingress.stats().update(|e| e.blocked.add(1));
            return true;
        }
        false
    }
    fn key_blocked(&self, id: &Id, rules: &Rules) -> bool {
        if !rules.has_keys() {
            return false;
        }
        let user = id.username_ref();
        !self.config.subscribers.contains_key(user)
            && rules.key(crate::mqtt::auth::observer_key(user).as_deref())
    }
    /// Runs for every recipient of every message: no allocation and no
    /// shared lock unless a key rule or a revoked generation exists.
    pub(super) fn revoked(&self, id: &Id, rules: &Rules) -> bool {
        id.remote_addr.is_some_and(|a| rules.ip(a.ip()))
            || self.key_blocked(id, rules)
            || self.sessions.revoked.load(Ordering::Acquire) > 0
                && self
                    .sessions
                    .lock()
                    .expect("sessions")
                    .get(id)
                    .is_some_and(|s| s.revoked)
    }
    /// Drop one generation's entry, keeping the revoked count exact.
    pub(super) fn forget_session(&self, id: &Id) {
        let mut map = self.sessions.lock().expect("sessions");
        if map.remove(id).is_some_and(|s| s.revoked) {
            self.sessions.revoked.fetch_sub(1, Ordering::Release);
        }
    }

    /// Build the entire replacement off the runtime. Never publish a partial file.
    pub async fn reload_blocklist(&self, path: &Path) -> io::Result<()> {
        let path = path.to_owned();
        let rules = tokio::task::spawn_blocking(move || Rules::load(&path)).await??;
        if self.ingress.stopping() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.ingress.install(rules, |rules| {
            // Lock order is policy then generations. A successful login is either
            // in this snapshot or sees the replacement before it can commit.
            for (id, s) in self.sessions.lock().expect("sessions").iter_mut() {
                if !s.revoked
                    && (id.remote_addr.is_some_and(|a| rules.ip(a.ip()))
                        || self.key_blocked(id, rules))
                {
                    if !id.remote_addr.is_some_and(|a| rules.ip(a.ip())) {
                        self.ingress.stats().update(|e| e.blocked.add(1));
                    }
                    s.revoked = true;
                    self.sessions.revoked.fetch_add(1, Ordering::Release);
                }
            }
        });
        self.close_revoked().await;
        Ok(())
    }

    async fn close_revoked(&self) {
        if self.sessions.revoked.load(Ordering::Acquire) == 0 {
            return;
        }
        let pending: Vec<_> = self
            .sessions
            .lock()
            .expect("sessions")
            .iter()
            .filter(|(_, s)| s.revoked)
            .map(|(id, _)| id.clone())
            .collect();
        use futures_util::{StreamExt, stream};
        stream::iter(pending)
            .for_each_concurrent(16, |id| async move {
                // A busy or still pending handshake stays revoked for the next sweep.
                let _ = super::super::kick_session(&self.scx, id).await;
            })
            .await;
    }

    pub async fn maintain_blocklist(&self) {
        let path = Path::new(&self.config.ingress.blocklist_path);
        if path.as_os_str().is_empty() {
            return std::future::pending().await;
        }
        let mut ticks = tokio::time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = tokio::time::Instant::now();
        loop {
            ticks.tick().await;
            if last.elapsed() >= Duration::from_secs(60) {
                last = tokio::time::Instant::now();
                if let Err(error) = self.reload_blocklist(path).await {
                    tracing::warn!(%error,"blocklist reload failed, keeping last valid revision");
                }
            } else {
                self.close_revoked().await;
            }
        }
    }
}
