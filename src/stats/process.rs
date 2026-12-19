use std::time::Duration;
#[derive(Default)]
pub(super) struct Sample {
    pub cpu: Option<Duration>,
    pub rss: Option<usize>,
    pub heap: Option<usize>,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) fn measure() -> Sample {
    let mut clock = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: the live, aligned timespec is fully initialized on success.
    let cpu = if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, clock.as_mut_ptr()) }
        == 0
    {
        // SAFETY: clock_gettime returned success above.
        let ts = unsafe { clock.assume_init() };
        Some(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    } else {
        None
    };
    let rss = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            let mut fields = text
                .lines()
                .find_map(|s| s.strip_prefix("VmRSS:"))?
                .split_whitespace();
            let kb = fields.next()?.parse::<usize>().ok()?;
            if fields.next()? != "kB" {
                return None;
            }
            kb.checked_mul(1024)
        });
    // SAFETY: glibc returns a value snapshot, with no pointer or lifetime preconditions.
    let arena = unsafe { libc::mallinfo2() };
    Sample {
        cpu,
        rss,
        heap: arena.uordblks.checked_add(arena.hblkhd),
    }
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(super) fn measure() -> Sample {
    Sample::default()
}

#[test]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn production_sampler() {
    let first = measure();
    assert!(first.rss.unwrap() > 0 && first.heap.unwrap() > 0);
    assert!(measure().cpu.unwrap() >= first.cpu.unwrap());
}
