//! Real time for the pacing threads (the one that writes each frame in MXL at its instant, the
//! one that reads a source's grains as they are written): `SCHED_FIFO` at the priority the Core
//! allows (`STRATA_RT_PRIORITY`, given to an app that declares `[outputs]`), so that they do not
//! wait their turn behind the encoders. Only threads that wait between two frames and do little
//! in between. Not allowed, or not given: the thread stays as it is; said once.
use std::sync::atomic::{AtomicBool, Ordering};

/// The priority the Core allows; none: not given (the app is not run by a Core that gives one),
/// or turned off (`STRATA_NO_REALTIME`).
fn allowed() -> Option<i32> {
    if std::env::var("STRATA_NO_REALTIME").is_ok_and(|v| !v.is_empty() && v != "0") {
        return None;
    }
    priority_of(std::env::var("STRATA_RT_PRIORITY").ok().as_deref())
}

/// `STRATA_RT_PRIORITY` as a `SCHED_FIFO` priority (1 to 99).
fn priority_of(v: Option<&str>) -> Option<i32> {
    v.and_then(|v| v.trim().parse::<i32>().ok()).filter(|p| (1..=99).contains(p))
}

/// Makes the calling thread a real-time one. True: it is. The threads it starts are not
/// (`SCHED_RESET_ON_FORK`).
pub fn realtime() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let Some(priority) = allowed() else {
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!("pacing threads: no real-time priority given (STRATA_RT_PRIORITY), they stay at the app's priority");
        }
        return false;
    };
    let p = libc::sched_param { sched_priority: priority };
    // SAFETY: a system call on the calling thread (0: itself), its argument initialized.
    let ok = unsafe { libc::sched_setscheduler(0, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &p) == 0 };
    if !SAID.swap(true, Ordering::Relaxed) {
        if ok {
            tracing::info!("pacing threads: real time (SCHED_FIFO, priority {priority})");
        } else {
            tracing::warn!("pacing threads: real-time priority {priority} refused ({}), they stay at the app's priority", std::io::Error::last_os_error());
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_priority_the_core_gives() {
        assert_eq!(priority_of(Some("5")), Some(5));
        assert_eq!(priority_of(Some(" 12 ")), Some(12));
        // Not given, not a priority: the thread stays as it is.
        assert_eq!(priority_of(None), None);
        assert_eq!(priority_of(Some("")), None);
        assert_eq!(priority_of(Some("0")), None);
        assert_eq!(priority_of(Some("100")), None);
        assert_eq!(priority_of(Some("high")), None);
    }
}
