//! Client log fields and bounded repeat suppression for denial log lines.
use crate::mqtt::errors::{ObserverError, ObserverErrorCode};
use rmqtt::types::Id;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A client that keeps repeating the same denied action gets one line per window.
/// Observer firmware publishes per received packet and never backs off after a
/// denial, so only a settings change by its owner ends the repeats.
const WINDOW: Duration = Duration::from_secs(3600);
/// When the table is full, entries not logged for this long are dropped.
const RETENTION: Duration = Duration::from_secs(24 * 3600);
const MAX: usize = 4096;

/// Log an event with the same separate, greppable client fields everywhere.
/// Client-supplied text is quoted and escaped, so it cannot forge log lines.
macro_rules! client_event {
    ($level:ident, $id:expr, $($rest:tt)+) => {{
        let id: &rmqtt::types::Id = $id;
        tracing::$level!(
            ip = id.remote_addr.map(|a| tracing::field::display(a.ip().to_canonical())),
            user = ?id.username_ref(),
            client_id = ?AsRef::<str>::as_ref(&id.client_id),
            $($rest)+
        )
    }};
}
pub(super) use client_event;

/// Action, username and code. The connection and client ID are left out on
/// purpose: observers reconnect often, and a reconnect must not start over.
type Key = (&'static str, String, ObserverErrorCode);

struct Entry {
    logged: Instant,
    repeated: u64,
}

#[derive(Default)]
pub(super) struct DenialLog(Mutex<HashMap<Key, Entry>>);

impl DenialLog {
    /// The first denial per action, username and code is logged at `warn`.
    /// Repeats inside the window are logged at `debug` and counted; the next
    /// `warn` line reports how many there were.
    pub(super) fn log(&self, action: &'static str, id: &Id, error: &ObserverError, topic: &str) {
        let user = id.username_ref();
        match self.record(action, user, error.code, Instant::now()) {
            Some(repeated) => client_event!(
                warn,
                id,
                code = %error.code,
                reason = ?error.message,
                topic = ?topic,
                repeated = (repeated > 0).then_some(repeated),
                "{action} denied"
            ),
            None => client_event!(
                debug,
                id,
                code = %error.code,
                reason = ?error.message,
                topic = ?topic,
                "{action} denied (repeat)"
            ),
        }
    }

    /// `Some(repeats since the last line)` when this denial should be logged.
    fn record(
        &self,
        action: &'static str,
        user: &str,
        code: ObserverErrorCode,
        now: Instant,
    ) -> Option<u64> {
        let mut entries = self.0.lock().expect("denial log");
        let key = (action, user.to_owned(), code);
        if let Some(entry) = entries.get_mut(&key) {
            if now.saturating_duration_since(entry.logged) < WINDOW {
                entry.repeated += 1;
                return None;
            }
            entry.logged = now;
            return Some(std::mem::take(&mut entry.repeated));
        }
        if entries.len() >= MAX {
            entries.retain(|_, e| now.saturating_duration_since(e.logged) < RETENTION);
        }
        // A full table must never hide a new problem: log it unsuppressed.
        if entries.len() < MAX {
            entries.insert(
                key,
                Entry {
                    logged: now,
                    repeated: 0,
                },
            );
        }
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;

    const RESERVED: ObserverErrorCode = ObserverErrorCode::PublishReservedSubtopic;

    #[test]
    fn repeats_are_counted_and_reported_once_per_window() {
        let log = DenialLog::default();
        let t = Instant::now();
        assert_eq!(log.record("publish", "a", RESERVED, t), Some(0));
        for s in 1..=5 {
            let now = t + Duration::from_secs(s);
            assert_eq!(log.record("publish", "a", RESERVED, now), None);
        }
        assert_eq!(log.record("publish", "a", RESERVED, t + WINDOW), Some(5));
        let later = t + WINDOW + Duration::from_secs(1);
        assert_eq!(log.record("publish", "a", RESERVED, later), None);
        assert_eq!(
            log.record("publish", "a", RESERVED, t + WINDOW * 2),
            Some(1)
        );
    }

    #[test]
    fn users_codes_and_actions_are_independent() {
        let log = DenialLog::default();
        let t = Instant::now();
        let iata = ObserverErrorCode::PublishUnknownIata;
        assert_eq!(log.record("publish", "a", RESERVED, t), Some(0));
        assert_eq!(log.record("publish", "b", RESERVED, t), Some(0));
        assert_eq!(log.record("publish", "a", iata, t), Some(0));
        assert_eq!(log.record("subscribe", "a", RESERVED, t), Some(0));
        assert_eq!(log.record("publish", "a", RESERVED, t), None);
    }

    #[test]
    fn a_full_table_stays_bounded_and_never_hides_a_new_client() {
        let log = DenialLog::default();
        let t = Instant::now();
        for i in 0..MAX {
            log.record("publish", &i.to_string(), RESERVED, t);
        }
        for _ in 0..2 {
            assert_eq!(log.record("publish", "new", RESERVED, t), Some(0));
        }
        assert_eq!(log.0.lock().unwrap().len(), MAX);
        let later = t + RETENTION;
        assert_eq!(log.record("publish", "new", RESERVED, later), Some(0));
        assert_eq!(log.record("publish", "new", RESERVED, later), None);
        assert_eq!(log.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_reconnect_continues_the_same_count() {
        let log = DenialLog::default();
        let error = ObserverError::new(RESERVED, "Reserved subtopic.");
        for port in 1000..1003 {
            let id = Id::new(
                0,
                0,
                None,
                Some(([192, 0, 2, 1], port).into()),
                format!("ESP32_{port}").into(),
                Some("v1_KEY".into()),
            );
            log.log("publish", &id, &error, "meshcore/ORB/KEY/raw");
        }
        let entries = log.0.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.values().next().unwrap().repeated, 2);
    }

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);
    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_have_separate_fields_and_escape_client_text() {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        let id = Id::new(
            0,
            0,
            None,
            Some("192.0.2.1:1000".parse().unwrap()),
            "ESP32\nforged".into(),
            Some("viewer".into()),
        );
        let error = ObserverError::new(RESERVED, "Reserved subtopic.");
        tracing::subscriber::with_default(subscriber, || {
            let log = DenialLog::default();
            for _ in 0..3 {
                log.log("publish", &id, &error, "meshcore/ORB/KEY/raw");
            }
        });
        let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(
            text.trim_end().ends_with(concat!(
                r#"publish denied ip=192.0.2.1 user="viewer" client_id="ESP32\nforged" "#,
                r#"code=PUBLISH_RESERVED_SUBTOPIC reason="Reserved subtopic." "#,
                r#"topic="meshcore/ORB/KEY/raw""#
            )),
            "{text}"
        );
    }
}
