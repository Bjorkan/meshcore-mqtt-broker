use std::time::Duration;

#[cfg(target_os = "linux")]
pub(super) fn cpu() -> Option<Duration> {
    use rustix::time::{ClockId, clock_gettime};
    clock_gettime(ClockId::ProcessCPUTime).try_into().ok()
}

#[cfg(target_os = "linux")]
pub(super) async fn rss() -> Option<u64> {
    tokio::task::spawn_blocking(|| {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let row = status.lines().find_map(|s| s.strip_prefix("VmRSS:"))?;
        let mut fields = row.split_whitespace();
        let value = fields.next()?.parse().ok()?;
        (fields.next()? == "kB").then_some(value)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn cpu() -> Option<Duration> {
    None
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn rss() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_gauges() {
    let first = cpu().unwrap();
    assert!(rss().await.unwrap() > 0);
    assert!(cpu().unwrap() >= first);
}
