//! Edit-age clocks. Linux uses `CLOCK_BOOTTIME` and the boot id.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
    fn boot_id(&self) -> String;
    fn boot_ms(&self) -> u64;
    fn wall_ms(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct BootClock;

impl Clock for BootClock {
    fn boot_id(&self) -> String {
        read_boot_id()
    }

    fn boot_ms(&self) -> u64 {
        boot_ms_now()
    }

    fn wall_ms(&self) -> i64 {
        wall_ms_now()
    }
}

/// Simulator clock. Tests step boot and wall time independently.
#[derive(Debug, Clone)]
pub struct FrozenClock {
    pub boot_id: String,
    pub boot_ms: u64,
    pub wall_ms: i64,
}

impl Clock for FrozenClock {
    fn boot_id(&self) -> String {
        self.boot_id.clone()
    }

    fn boot_ms(&self) -> u64 {
        self.boot_ms
    }

    fn wall_ms(&self) -> i64 {
        self.wall_ms
    }
}

#[must_use]
pub fn wall_ms_now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(i64::MAX)
}

fn read_boot_id() -> String {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_or_else(|_| "unknown".into(), |text| text.trim().to_string())
    }
    #[cfg(target_os = "macos")]
    {
        macos_boot_session()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        "unknown".into()
    }
}

fn boot_ms_now() -> u64 {
    #[cfg(target_os = "linux")]
    {
        linux_boottime_ms()
    }
    #[cfg(target_os = "macos")]
    {
        macos_continuous_ms()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

#[cfg(target_os = "linux")]
fn linux_boottime_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut ts) };
    if rc != 0 {
        return 0;
    }
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nsec = u64::try_from(ts.tv_nsec).unwrap_or(0);
    secs.saturating_mul(1000).saturating_add(nsec / 1_000_000)
}

#[cfg(target_os = "macos")]
fn macos_boot_session() -> String {
    let mut buf = [0_u8; 64];
    let mut size = buf.len();
    let name = c"kern.bootsessionuuid";
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return "unknown".into();
    }
    String::from_utf8_lossy(&buf[..size.saturating_sub(1)])
        .trim()
        .to_string()
}

#[cfg(target_os = "macos")]
fn macos_continuous_ms() -> u64 {
    let ticks = unsafe { libc::mach_continuous_time() };
    let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
    let rc = unsafe { libc::mach_timebase_info(&raw mut info) };
    if rc != 0 || info.denom == 0 {
        return 0;
    }
    let nanos = ticks.saturating_mul(u64::from(info.numer)) / u64::from(info.denom);
    nanos / 1_000_000
}

/// Age of an edit. Prefer boot time from this boot; otherwise wall minus mtime/ctime.
#[must_use]
pub fn edit_age_ms(
    clock: &dyn Clock,
    stamp: Option<&crate::journal::EditStamp>,
    mtime_ms: i64,
    ctime_ms: i64,
) -> u64 {
    if let Some(stamp) = stamp {
        if stamp.boot_id == clock.boot_id() && clock.boot_ms() >= stamp.boot_ms {
            return clock.boot_ms() - stamp.boot_ms;
        }
    }
    fallback_age_ms(clock.wall_ms(), mtime_ms, ctime_ms)
}

#[must_use]
pub fn fallback_age_ms(now_ms: i64, mtime_ms: i64, ctime_ms: i64) -> u64 {
    let stamp = if mtime_ms > ctime_ms || mtime_ms > now_ms {
        ctime_ms
    } else {
        mtime_ms
    };
    u64::try_from(now_ms.saturating_sub(stamp).max(0)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::EditStamp;

    #[test]
    fn same_boot_uses_boot_delta() {
        let clock = FrozenClock {
            boot_id: "boot-a".into(),
            boot_ms: 5_000,
            wall_ms: 10_000,
        };
        let stamp = EditStamp {
            boot_id: "boot-a".into(),
            boot_ms: 4_000,
            wall_ms: 9_000,
        };
        assert_eq!(edit_age_ms(&clock, Some(&stamp), 1, 1), 1_000);
    }

    #[test]
    fn reboot_falls_back_to_wall() {
        let clock = FrozenClock {
            boot_id: "boot-b".into(),
            boot_ms: 100,
            wall_ms: 8_000,
        };
        let stamp = EditStamp {
            boot_id: "boot-a".into(),
            boot_ms: 4_000,
            wall_ms: 1_000,
        };
        assert_eq!(edit_age_ms(&clock, Some(&stamp), 3_000, 3_000), 5_000);
    }

    #[test]
    fn future_mtime_uses_ctime() {
        assert_eq!(fallback_age_ms(10_000, 12_000, 7_000), 3_000);
    }
}
