//! One process-local interval and a plain stdout record for operators.
mod process;
mod transport;
use crate::mqtt::broker::{MemoryRetainStorage, MeshcoreHandler};
use bytes::Bytes;
use process::Sample;
use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
pub(crate) use transport::Output;

#[derive(Default, Debug)]
pub(crate) struct Events {
    pub incoming: u64,
    pub bytes: u64,
    pub outgoing: u64,
    pub denied: u64,
    pub logins: u64,
    pub failed: u64,
    pub slow: u64,
    pub address: u64,
    pub new_keys: u64,
    pub ahead: u64,
    pub blocked: u64,
    pub pause: Duration,
    pub queue_full: u64,
    pub simulated: u64,
    pub capacity: u64,
    pub socket_error: bool,
}
#[derive(Default)]
struct Counters {
    events: Mutex<Events>,
    buffers: AtomicUsize,
    sockets: AtomicUsize,
}
#[derive(Default, Clone)]
pub(crate) struct Stats(Arc<Counters>);
pub(crate) struct Socket(Stats);
impl Drop for Socket {
    fn drop(&mut self) {
        self.0.0.sockets.fetch_sub(1, Ordering::Relaxed);
    }
}
pub(crate) struct Allocation {
    stats: Stats,
    size: usize,
}
impl Drop for Allocation {
    fn drop(&mut self) {
        self.stats.0.buffers.fetch_sub(self.size, Ordering::Relaxed);
    }
}
struct Payload {
    data: Bytes,
    _allocation: Allocation,
}
impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}
impl Stats {
    pub(crate) fn update(&self, f: impl FnOnce(&mut Events)) {
        f(&mut self.0.events.lock().expect("statistics"));
    }
    pub(crate) fn socket(&self) -> Socket {
        self.0.sockets.fetch_add(1, Ordering::Relaxed);
        Socket(self.clone())
    }
    pub(crate) fn reserve(&self, size: usize) -> Allocation {
        self.0.buffers.fetch_add(size, Ordering::Relaxed);
        Allocation {
            stats: self.clone(),
            size,
        }
    }
    pub(crate) fn track(&self, data: Bytes) -> Bytes {
        if data.is_empty() {
            return data;
        }
        let allocation = self.reserve(data.len());
        Bytes::from_owner(Payload {
            data,
            _allocation: allocation,
        })
    }
    fn snapshot_interval(&self, now: Instant, previous: &mut Instant) -> Snapshot {
        let elapsed = now.saturating_duration_since(*previous);
        *previous = now;
        Snapshot {
            events: std::mem::take(&mut *self.0.events.lock().expect("statistics")),
            elapsed,
            sockets: self.0.sockets.load(Ordering::Relaxed),
            buffers: self.0.buffers.load(Ordering::Relaxed),
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct Snapshot {
    elapsed: Duration,
    events: Events,
    publishers: usize,
    subscribers: usize,
    sockets: usize,
    tracked: usize,
    retained: usize,
    buffers: usize,
    rss: Option<usize>,
    heap: Option<usize>,
    cpu: Option<Duration>,
}
fn decimal(n: f64) -> String {
    // Only odd quarter units can be exact binary ties at one decimal.
    if n.fract() == 0.25 {
        format!("{:.1}", n + 0.05)
    } else {
        format!("{n:.1}")
    }
}
fn mb(bytes: usize) -> usize {
    bytes.saturating_add(524288) / 1048576
}
fn memory(value: Option<usize>) -> String {
    value.map_or_else(|| "NA".into(), |v| format!("{}MB", mb(v)))
}
fn format_stats(s: &Snapshot) -> String {
    let t = s.elapsed.as_secs_f64();
    let rate = |n: u64| decimal(n as f64 / t);
    let e = &s.events;
    let cpu = s.cpu.map_or_else(
        || "NA".into(),
        |v| format!("{}%", decimal(v.as_secs_f64() * 100.0 / t)),
    );
    let slow = if e.socket_error {
        "NA".into()
    } else {
        e.slow.to_string()
    };
    format!(
        "[STATS] publishers={} subscribers={} sockets={} in={}/s ({}KB/s) out={}/s denied={} logins={} failedLogins={} slowClients={} addressLimited={} newKeysRefused={} clockAhead={} blocked={} tracked={} retained={} cpu={} rss={} heap={} buffers={}MB maxPause={}ms\n",
        s.publishers,
        s.subscribers,
        s.sockets,
        rate(e.incoming),
        decimal(e.bytes as f64 / 1024.0 / t),
        rate(e.outgoing),
        e.denied,
        e.logins,
        e.failed,
        slow,
        e.address,
        e.new_keys,
        e.ahead,
        e.blocked,
        s.tracked,
        s.retained,
        cpu,
        memory(s.rss),
        memory(s.heap),
        mb(s.buffers),
        (e.pause.as_nanos() + 500_000) / 1_000_000
    )
}

fn report(mut writer: impl Write, s: &Snapshot) -> io::Result<()> {
    writer.write_all(format_stats(s).as_bytes())?;
    writer.flush()
}

async fn sample(sampler: fn() -> Sample) -> Sample {
    tokio::task::spawn_blocking(sampler)
        .await
        .unwrap_or_default()
}

async fn probe(stats: Stats) {
    let mut timer = tokio::time::interval(Duration::from_millis(20));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = Instant::now();
    loop {
        timer.tick().await;
        let now = Instant::now();
        stats.update(|e| e.pause = e.pause.max(now.duration_since(last)));
        last = now;
    }
}

async fn reporter(
    handler: &MeshcoreHandler,
    retained: &MemoryRetainStorage,
    sampler: fn() -> Sample,
) {
    let stats = handler.ingress().stats();
    let mut last = Instant::now();
    let mut timer = tokio::time::interval_at(
        tokio::time::Instant::from_std(last + Duration::from_secs(60)),
        Duration::from_secs(60),
    );
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut baseline = sample(sampler).await.cpu;
    loop {
        timer.tick().await;
        let current = sample(sampler).await;
        let now = Instant::now();
        let mut s = stats.snapshot_interval(now, &mut last);
        (s.publishers, s.subscribers) = handler.roles();
        s.tracked = handler.ingress().tracked(now);
        s.retained = retained.stats().await.entries;
        s.rss = current.rss;
        s.heap = current.heap;
        s.cpu = baseline
            .zip(current.cpu)
            .and_then(|(old, new)| new.checked_sub(old));
        baseline = current.cpu;
        if s.cpu.is_none() || s.rss.is_none() || s.heap.is_none() || s.events.socket_error {
            tracing::warn!("one or more broker process measurements unavailable");
        }
        let e = &s.events;
        if e.simulated + e.capacity + e.queue_full > 0 {
            tracing::info!(
                simulated = e.simulated,
                capacity = e.capacity,
                queue_full = e.queue_full,
                "broker interval diagnostics"
            );
        }
        if !matches!(
            tokio::task::spawn_blocking(move || report(io::stdout().lock(), &s)).await,
            Ok(Ok(()))
        ) {
            let _ = writeln!(io::stderr(), "broker statistics write failed");
        }
    }
}

/// Both futures belong to the broker select loop and stop when it exits.
pub async fn run(handler: &MeshcoreHandler, retained: &MemoryRetainStorage) {
    tokio::join!(
        probe(handler.ingress().stats()),
        reporter(handler, retained, process::measure)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn golden_and_rotation() {
        let stats = Stats::default();
        let mut at = Instant::now();
        let _sockets: Vec<_> = (0..16).map(|_| stats.socket()).collect();
        let _allocation = stats.reserve(4 * 1048576);
        stats.update(|e| {
            *e = Events {
                incoming: 750,
                bytes: 380928,
                outgoing: 1440,
                denied: 4,
                logins: 7,
                failed: 2,
                slow: 1,
                address: 2,
                new_keys: 1,
                ahead: 1,
                blocked: 3,
                pause: Duration::from_millis(23),
                ..Default::default()
            }
        });
        let mut s = stats.snapshot_interval(at + Duration::from_secs(60), &mut at);
        s.publishers = 12;
        s.subscribers = 3;
        s.tracked = 28;
        s.cpu = Some(Duration::from_millis(2100));
        s.rss = Some(42 << 20);
        s.heap = Some(16 << 20);
        let mut captured = vec![];
        report(&mut captured, &s).unwrap();
        assert_eq!(
            String::from_utf8(captured).unwrap(),
            "[STATS] publishers=12 subscribers=3 sockets=16 in=12.5/s (6.2KB/s) out=24.0/s denied=4 logins=7 failedLogins=2 slowClients=1 addressLimited=2 newKeysRefused=1 clockAhead=1 blocked=3 tracked=28 retained=0 cpu=3.5% rss=42MB heap=16MB buffers=4MB maxPause=23ms\n"
        );
        let idle = stats.snapshot_interval(at + Duration::from_secs(60), &mut at);
        assert!(format_stats(&idle).contains("sockets=16 in=0.0/s (0.0KB/s) out=0.0/s denied=0"));
        assert!(format_stats(&idle).ends_with("buffers=4MB maxPause=0ms\n"));
        assert_eq!(decimal(1.25), "1.3");
        assert_eq!(decimal(1.75), "1.8");
        assert_eq!(decimal(2.55), "2.5");
    }
    #[test]
    fn concurrent_events_and_shared_buffers() {
        let stats = Stats::default();
        let mut at = Instant::now();
        let data = stats.track(Bytes::from_static(b"content"));
        let clone = data.clone();
        drop(data);
        assert_eq!(stats.0.buffers.load(Ordering::Relaxed), 7);
        drop(clone);
        std::thread::scope(|scope| {
            for _ in 0..5 {
                scope.spawn(|| {
                    for _ in 0..150 {
                        stats.update(|e| e.incoming += 1);
                    }
                });
            }
        });
        let mut s = stats.snapshot_interval(at + Duration::from_secs(75), &mut at);
        assert_eq!(s.buffers, 0);
        s.cpu = Some(Duration::from_secs(150));
        assert!(format_stats(&s).contains("in=10.0/s"));
        assert!(format_stats(&s).contains("cpu=200.0% rss=NA"));
    }
}
