//! Broker process counters for the per-minute statistics log.
mod process;

use crate::mqtt::broker::{MemoryRetainStorage, MeshcoreHandler};
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Counter(AtomicU64);

impl Counter {
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Relaxed)
    }
}

#[derive(Default)]
pub(crate) struct Events {
    pub incoming: Counter,
    pub bytes: Counter,
    pub outgoing: Counter,
    pub denied: Counter,
    pub logins: Counter,
    pub failed: Counter,
    pub address: Counter,
    pub new_keys: Counter,
    pub ahead: Counter,
    pub blocked: Counter,
    pub queue_full: Counter,
    pub simulated: Counter,
    pub capacity: Counter,
    sockets: AtomicU64,
}

pub(crate) struct Stats(Option<Box<Events>>);
pub(crate) struct Socket<'a>(&'a AtomicU64);

impl Drop for Socket<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Stats {
    pub fn new(enabled: bool) -> Self {
        Self(enabled.then(Box::default))
    }

    pub fn update(&self, record: impl FnOnce(&Events)) {
        if let Some(events) = &self.0 {
            record(events);
        }
    }

    pub fn socket(&self) -> Option<Socket<'_>> {
        let sockets = &self.0.as_ref()?.sockets;
        sockets.fetch_add(1, Ordering::Relaxed);
        Some(Socket(sockets))
    }
}

#[derive(Default)]
struct Gauges {
    publishers: usize,
    subscribers: usize,
    tracked: usize,
    retained: usize,
    cpu: Option<Duration>,
    rss: Option<u64>,
}

impl Events {
    // Each event belongs to exactly one window. Related counters can straddle
    // a rotation, so no worker needs to wait for the reporter or another client.
    fn rotate(&self, elapsed: Duration, g: Gauges) -> String {
        let seconds = elapsed.as_secs_f64();
        let rate = |n: u64| n as f64 / seconds;
        let cpu = g.cpu.map_or_else(
            || "NA".into(),
            |d| format!("{:.1}%", d.as_secs_f64() * 100.0 / seconds),
        );
        let rss = g.rss.map_or_else(|| "NA".into(), |kb| format!("{kb}KiB"));
        format!(
            concat!(
                "[STATS] publishers={} subscribers={} sockets={} ",
                "in={:.1}/s ({:.1}KB/s) out={:.1}/s denied={} logins={} failedLogins={} ",
                "queueFull={} addressLimited={} newKeysRefused={} clockAhead={} blocked={} ",
                "tracked={} retained={} simulated={} capacity={} cpu={} rss={}"
            ),
            g.publishers,
            g.subscribers,
            self.sockets.load(Ordering::Relaxed),
            rate(self.incoming.take()),
            rate(self.bytes.take()) / 1024.0,
            rate(self.outgoing.take()),
            self.denied.take(),
            self.logins.take(),
            self.failed.take(),
            self.queue_full.take(),
            self.address.take(),
            self.new_keys.take(),
            self.ahead.take(),
            self.blocked.take(),
            g.tracked,
            g.retained,
            self.simulated.take(),
            self.capacity.take(),
            cpu,
            rss,
        )
    }
}

/// Polled by the main loop only with broker.stats_log enabled.
pub async fn run(handler: &MeshcoreHandler, retained: &MemoryRetainStorage) {
    let ingress = handler.ingress();
    let Some(events) = &ingress.stats().0 else {
        return;
    };
    let period = Duration::from_secs(60);
    let mut timer = tokio::time::interval(period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer.tick().await;
    let mut last = Instant::now();
    let mut baseline = process::cpu();
    loop {
        timer.tick().await;
        let rss = process::rss().await;
        let retained = retained.stats().await.entries;
        let (publishers, subscribers) = handler.roles();
        let now = Instant::now();
        let current = process::cpu();
        let cpu = baseline
            .zip(current)
            .and_then(|(old, new)| new.checked_sub(old));
        let gauges = Gauges {
            publishers,
            subscribers,
            tracked: ingress.tracked(now),
            retained,
            cpu,
            rss,
        };
        let line = events.rotate(now.duration_since(last), gauges);
        last = now;
        baseline = current;
        let write = tokio::task::spawn_blocking(move || writeln!(io::stdout().lock(), "{line}"));
        if !matches!(write.await, Ok(Ok(()))) {
            tracing::warn!("could not write broker statistics");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_collection_skips_updates_and_socket_tracking() {
        let stats = Stats::new(false);
        stats.update(|_| panic!("disabled"));
        assert!(stats.socket().is_none());
    }

    #[test]
    fn interval_rates_use_elapsed_time_and_keep_live_sockets() {
        let stats = Stats::new(true);
        let socket = stats.socket().unwrap();
        let events = stats.0.as_ref().unwrap();
        events.incoming.add(750);
        events.bytes.add(768_000);
        events.outgoing.add(1500);
        events.queue_full.add(2);
        let gauges = Gauges {
            cpu: Some(Duration::from_secs(3)),
            rss: Some(4096),
            ..Default::default()
        };
        let line = events.rotate(Duration::from_secs(75), gauges);
        assert!(line.contains("sockets=1 in=10.0/s (10.0KB/s) out=20.0/s"));
        assert!(line.contains("queueFull=2"));
        assert!(line.ends_with("cpu=4.0% rss=4096KiB"));
        let idle = events.rotate(Duration::from_secs(60), Gauges::default());
        assert!(idle.contains("sockets=1 in=0.0/s (0.0KB/s) out=0.0/s"));
        assert!(idle.contains("queueFull=0"));
        assert!(idle.ends_with("cpu=NA rss=NA"));
        drop(socket);
        assert_eq!(events.sockets.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn rotation_preserves_concurrent_updates() {
        let counter = Counter::default();
        let during = std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..1000 {
                        counter.add(1);
                    }
                });
            }
            counter.take()
        });
        assert_eq!(during + counter.take(), 4000);
    }
}
