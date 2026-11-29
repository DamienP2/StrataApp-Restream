//! What Restream keeps of its health: whether the previous run stopped unexpectedly (an alert tells
//! it), a clean stop within the service's time, and the disks' space. The journal, the crash
//! reports and the support export are the Core's (Santé): it keeps what Restream writes on its
//! output.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::Duration,
};

use crate::util::now_ms;

const VERSION: &str = crate::VERSION;

struct Health {
    dir: PathBuf,
    started_at: i64,
    write: Mutex<()>,
}

static HEALTH: OnceLock<Health> = OnceLock::new();
/// A clean stop: the heartbeat no longer writes the marker.
static STOPPED: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Running {
    pid: u32,
    version: String,
    started_at: i64,
}

/// The previous run stopped without saying so (the alerts tell it once).
static CRASHED: AtomicBool = AtomicBool::new(false);

pub fn crashed_before() -> bool {
    CRASHED.load(Ordering::SeqCst)
}

/// Looks whether the previous run stopped cleanly, and marks this one as running.
pub fn start(data_dir: &Path) {
    let dir = data_dir.join("health");
    let _ = std::fs::create_dir_all(&dir);
    let h = HEALTH.get_or_init(|| Health {
        dir: dir.clone(),
        started_at: now_ms(),
        write: Mutex::new(()),
    });
    // A marker left by the previous run: it stopped without saying so.
    let marker = dir.join("running.json");
    if let Some(prev) = crate::paths::read_json::<Running>(&marker) {
        CRASHED.store(true, Ordering::SeqCst);
        tracing::warn!("the previous run (process {}, version {}) did not stop by itself: killed, out of memory, power cut or crash", prev.pid, prev.version);
    }
    let running = Running {
        pid: std::process::id(),
        version: VERSION.into(),
        started_at: h.started_at,
    };
    let _ = crate::paths::write_json(&marker, &running, false);
    // Heartbeat: the marker's date tells when an unexpected stop happened.
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(30));
        let Some(h) = HEALTH.get() else { return };
        let _g = h.write.lock().unwrap_or_else(|p| p.into_inner());
        if STOPPED.load(Ordering::SeqCst) {
            return;
        }
        let _ = crate::paths::write_json(&marker, &running, false);
    });
}

/// What the stop waits for now (said if it lasts).
static WAITING: Mutex<String> = Mutex::new(String::new());
/// The web server listens: the start is over.
static STARTED: AtomicBool = AtomicBool::new(false);

/// The start was already over (the web server listens again after new settings).
pub fn started_once() -> bool {
    STARTED.load(Ordering::SeqCst)
}

/// The start is over (a stop asked before ends at once: nothing is recorded yet).
pub fn started() {
    STARTED.store(true, Ordering::SeqCst);
}

/// The stop now waits for this.
pub fn waiting_for(what: impl Into<String>) {
    *WAITING.lock().unwrap_or_else(|p| p.into_inner()) = what.into();
}

/// A stop asked: should it last more than `secs` (a source or a connection that does not end),
/// what it waits for is said and the process ends cleanly before the Core kills it.
pub fn stop_within(secs: u64) {
    // Still starting (its sources loading): a few seconds are enough.
    let secs = if STARTED.load(Ordering::SeqCst) {
        secs
    } else {
        secs.min(3)
    };
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs));
        if STOPPED.load(Ordering::SeqCst) {
            return;
        }
        let what = WAITING.lock().unwrap_or_else(|p| p.into_inner()).clone();
        tracing::warn!(
            "stopping: still waiting after {secs} s for {}: stopped now",
            if what.is_empty() {
                "the start to end"
            } else {
                what.as_str()
            }
        );
        stopped();
        std::process::exit(0);
    });
}

/// Marks a clean stop (not counted as a crash).
pub fn stopped() {
    if let Some(h) = HEALTH.get() {
        let _g = h.write.lock().unwrap_or_else(|p| p.into_inner());
        STOPPED.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(h.dir.join("running.json"));
    }
}

/// Total and free bytes of the disk holding `path`.
pub fn disk(path: &Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid C string, st a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let frsize = st.f_frsize as u64;
    (st.f_blocks as u64 * frsize, st.f_bavail as u64 * frsize)
}
