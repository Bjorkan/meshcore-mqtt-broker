use super::MeshcoreHandler;
use crate::ingress::Rules;
use rmqtt::types::Id;
use std::{
    collections::HashMap,
    io,
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Session {
    revoked: bool,
}
pub(super) type Sessions = Arc<Mutex<HashMap<Id, Session>>>;

impl MeshcoreHandler {
    pub(super) fn blocked_login(&self, ip: IpAddr, key: Option<&str>, rules: &Rules) -> bool {
        rules.ip(ip) || rules.key(key)
    }
    fn key_blocked(&self, id: &Id, rules: &Rules) -> bool {
        let user = id.username_ref();
        !self.config.subscribers.contains_key(user)
            && rules.key(crate::mqtt::auth::observer_key(user).as_deref())
    }
    pub(super) fn revoked(&self, id: &Id, rules: &Rules) -> bool {
        id.remote_addr.is_some_and(|a| rules.ip(a.ip()))
            || self.key_blocked(id, rules)
            || self
                .sessions
                .lock()
                .expect("sessions")
                .get(id)
                .is_some_and(|s| s.revoked)
    }

    /// Build the entire replacement off the runtime. Never publish a partial file.
    pub async fn reload_blocklist(&self, path: &Path) -> io::Result<()> {
        let path = path.to_owned();
        let rules = tokio::task::spawn_blocking(move || Rules::load(&path)).await??;
        self.ingress.install(rules, |rules| {
            // Lock order is policy then generations. A successful login is either
            // in this snapshot or sees the replacement before it can commit.
            for (id, s) in self.sessions.lock().expect("sessions").iter_mut() {
                if !s.revoked
                    && (id.remote_addr.is_some_and(|a| rules.ip(a.ip()))
                        || self.key_blocked(id, rules))
                {
                    s.revoked = true;
                }
            }
        });
        self.close_revoked().await;
        Ok(())
    }

    async fn close_revoked(&self) {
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
