//! Time that goes on while the machine sleeps.
//!
//! `std::time::Instant` stands still in sleep on Linux and macOS: a laptop
//! or tablet that dozed off for an hour would show a person in the water an
//! hour too short. The clock on the wall cannot stand in for it, because a
//! Pi sets that when it finds the network.

use std::time::Duration;

/// Time since the machine started, sleep included. Only differences mean
/// anything.
#[cfg(unix)]
pub fn since_boot() -> Duration {
    use std::ffi::{c_int, c_long};
    // Linux and Android; the same clock on Apple's systems is this number.
    #[cfg(target_vendor = "apple")]
    const CLOCK: c_int = 6; // CLOCK_MONOTONIC, which there counts sleep
    #[cfg(not(target_vendor = "apple"))]
    const CLOCK: c_int = 7; // CLOCK_BOOTTIME
    #[repr(C)]
    struct Timespec {
        sec: c_long,
        nsec: c_long,
    }
    extern "C" {
        fn clock_gettime(clock: c_int, out: *mut Timespec) -> c_int;
    }
    let mut t = Timespec { sec: 0, nsec: 0 };
    // SAFETY: `t` is a timespec as these systems lay it out, and outlives
    // the call, which only writes to it.
    unsafe { clock_gettime(CLOCK, &mut t) };
    Duration::new(t.sec.max(0) as u64, t.nsec.clamp(0, 999_999_999) as u32)
}

/// Windows counts sleep in `Instant` itself.
#[cfg(not(unix))]
pub fn since_boot() -> Duration {
    use std::{sync::OnceLock, time::Instant};
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the kernel's own figure, which counts sleep too.
    #[test]
    #[cfg(target_os = "linux")]
    fn it_is_the_kernels_uptime() {
        let text = std::fs::read_to_string("/proc/uptime").unwrap();
        let up: f64 = text.split_whitespace().next().unwrap().parse().unwrap();
        assert!((since_boot().as_secs_f64() - up).abs() < 5.0);
    }

    #[test]
    fn it_runs_at_the_rate_of_time() {
        let a = since_boot();
        std::thread::sleep(Duration::from_millis(50));
        let d = since_boot() - a;
        assert!(d >= Duration::from_millis(45) && d < Duration::from_secs(20), "{d:?}");
    }
}
