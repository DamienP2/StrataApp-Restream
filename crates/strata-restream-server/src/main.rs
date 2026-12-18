//! Strata Restream: records streams in loops, cuts clips at the frame, sends them live. An app of
//! Strata Core: the Core runs it, says who is connected (`X-Strata-*`), gives it its sources
//! (MXL, network streams) and sends what it streams (`docs/APPLIS.md` of the Core).
use clap::Parser;
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

mod alerts;
mod api;
mod auth;
mod broadcasts;
mod clips;
mod config;
mod core;
mod engine;
mod groups;
mod guard;
mod health;
mod limits;
mod meter;
mod mixer;
mod pace;
mod pages;
mod paths;
mod perf;
mod prefs;
mod procs;
mod program;
mod recorder;
mod resources;
mod roles;
mod rt;
mod sends;
mod slates;
mod state;
mod storage;
mod strata;
mod streams;
mod system;
mod ts;
mod util;
mod web;
mod ws;

use state::{AppState, Events, Shared};

/// Where it listens when the Core does not say (`STRATA_APP_BIND`): the port of its sheet.
pub const DEFAULT_BIND: &str = "127.0.0.1:8102";
pub const BIN: &str = "strata-restream";
/// The version: the release's (set by the release workflow), else Cargo.toml's.
pub const VERSION: &str = match option_env!("STRATA_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Parser, Clone, Default)]
#[command(name = "strata-restream", version = VERSION)]
pub struct RunArgs {
    /// Where to listen (the Core gives it).
    #[arg(long, env = "STRATA_APP_BIND")]
    pub bind: Option<SocketAddr>,
    /// Its data folder (the Core gives it).
    #[arg(long, env = "STRATA_APP_DATA")]
    pub data_dir: Option<PathBuf>,
    /// The web app from a folder (development), else the one built in.
    #[arg(long, env = "SC_WEB_DIR")]
    pub web_dir: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    run(RunArgs::parse())
}

fn run(args: RunArgs) -> anyhow::Result<()> {
    let data_dir = args.data_dir.clone().unwrap_or_else(paths::user_data_dir);
    std::fs::create_dir_all(&data_dir)?;
    // Absolute: FFmpeg runs in each run's folder.
    let data_dir = data_dir.canonicalize()?;
    init_logging();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let done = rt.block_on(async move {
        let (stop_tx, stop_rx) = watch::channel(false);
        tokio::spawn(async move {
            shutdown_signal().await;
            tracing::info!("stopping");
            // The Core kills it after a while: before that, it ends by itself.
            health::waiting_for("the web server (connections still open)");
            health::stop_within(10);
            let _ = stop_tx.send(true);
        });
        serve(
            RunArgs {
                data_dir: Some(data_dir),
                ..args
            },
            stop_rx,
        )
        .await
    });
    // The recorders are stopped and their files closed: a task still running in the
    // background (a still being made, a probe, a check asleep) no longer holds the exit back.
    rt.shutdown_timeout(Duration::from_millis(500));
    tracing::info!("stopped");
    done
}

/// The log on the standard error: the Core keeps it (Santé › Journaux, the app's page).
fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,tower_http=warn"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr())),
        )
        .init();
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM");
        tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
}

/// Binds, retrying while the old process frees the port (a restart).
async fn bind_retry(wanted: SocketAddr) -> anyhow::Result<tokio::net::TcpListener> {
    for _ in 0..40 {
        match tokio::net::TcpListener::bind(wanted).await {
            Ok(l) => return Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                tokio::time::sleep(Duration::from_millis(250)).await
            }
            Err(e) => anyhow::bail!("cannot listen on {wanted}: {e}"),
        }
    }
    anyhow::bail!("{wanted} is in use")
}

/// Other Strata Restream servers running on the same data folder (same program, `run`).
fn others(data_dir: &std::path::Path) -> Vec<i32> {
    let me = std::process::id() as i32;
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let strip = |p: std::path::PathBuf| {
        std::path::PathBuf::from(p.to_string_lossy().trim_end_matches(" (deleted)"))
    };
    let exe = strip(exe);
    let data = data_dir.to_string_lossy().into_owned();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|&pid| pid != me)
        .filter(|&pid| {
            std::fs::read_link(format!("/proc/{pid}/exe"))
                .map(strip)
                .is_ok_and(|p| p == exe)
        })
        .filter(|&pid| {
            let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let args: Vec<String> = cmd
                .split(|&b| b == 0)
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            // A server (not `--version`) on this very folder.
            let server = !args.iter().skip(1).any(|a| a == "--version" || a == "-V");
            let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
            let env_dir = env.split(|&b| b == 0).find_map(|v| {
                v.strip_prefix(b"STRATA_APP_DATA=")
                    .map(|d| String::from_utf8_lossy(d).into_owned())
            });
            server && (args.contains(&data) || env_dir.as_deref() == Some(data.as_str()))
        })
        .collect()
}

/// Stops them (cleanly, then by force after 10 s).
fn stop_others(data_dir: &std::path::Path) {
    let pids = others(data_dir);
    if pids.is_empty() {
        return;
    }
    for &pid in &pids {
        tracing::warn!(
            "another Strata Restream (pid {pid}) was still running on {}: stopped",
            data_dir.display()
        );
        // SAFETY: kill has no memory effects.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    for _ in 0..100 {
        if others(data_dir).is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    for pid in others(data_dir) {
        tracing::warn!("pid {pid} did not stop: killed");
        // SAFETY: as above.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Recorders' FFmpeg left by a Strata Restream that died without stopping them (a receiver goes on
/// writing an old run, a preview waits for a stream that no longer comes). Adopted by init,
/// they are known by their command line.
fn stop_orphan_ffmpeg() {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return;
    };
    for pid in dir
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
    {
        // "pid (name) state ppid …": the name may hold spaces and brackets.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let ppid = stat
            .rsplit_once(')')
            .and_then(|(_, r)| r.split_whitespace().nth(1)?.parse::<i32>().ok());
        if ppid != Some(1) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let cmd = cmd
            .split(|&b| b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        if cmd.contains("ffmpeg")
            && (cmd.contains("/master/list.csv") || cmd.contains("/video/p%08d.m4s"))
        {
            tracing::warn!("a recorder's FFmpeg left by an earlier run (pid {pid}): stopped");
            // SAFETY: kill has no memory effects.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

async fn until_true(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

pub async fn serve(args: RunArgs, stop_rx: watch::Receiver<bool>) -> anyhow::Result<()> {
    let boot = Instant::now();
    let data_dir = args.data_dir.clone().unwrap_or_else(paths::user_data_dir);
    // One Strata Restream per data folder: an older one still running (an update or a restart
    // that did not end it) would go on recording with its old list of recorders.
    stop_others(&data_dir);
    stop_orphan_ffmpeg();
    health::start(&data_dir);
    // The accounts and the groups are the Core's; what each group gives here is Restream's.
    let auth = Arc::new(auth::Auth);
    groups::load(&data_dir);
    let started_at = Instant::now();
    // Outside the loop too: recording never stops when the settings change.
    let events = Events::new(256);
    let first = config::ServerConfig::load(&data_dir);
    let recorders = recorder::Manager::start(&data_dir, &first, events.clone());
    let clips = clips::Clips::start(&data_dir, &first, events.clone(), recorders.clone());
    {
        // Clips of an older version without their maker's account: given it (the Core's accounts).
        let (c, a) = (clips.clone(), auth.clone());
        tokio::task::spawn_blocking(move || c.adopt(&a.users()));
    }
    let sends = sends::Sends::start(&data_dir, events.clone(), clips.clone());
    {
        // A clip made: sent to the places that take them all, and to those chosen for it.
        let (to, users) = (sends.clone(), auth.clone());
        let _ = clips.made.set(Box::new(move |clip, chosen, by| {
            let maker = users.get(by);
            to.clip_made(clip, chosen, maker.as_ref());
        }));
        let gone = sends.clone();
        let _ = clips.gone.set(Box::new(move |id| gone.clip_gone(id)));
    }
    let programs = program::Programs::start(&data_dir, recorders.clone(), events.clone());
    let streams = streams::Streams::start(&data_dir, recorders.clone(), programs, events.clone());
    // The lives under way before the restart start again.
    streams.resume();
    alerts::start(data_dir.clone(), recorders.clone(), streams.clone());
    // The broadcasts programmed in the Control Room.
    broadcasts::start(streams.clone());
    {
        // The sources of the Core, taken as they come and go.
        let recs = recorders.clone();
        tokio::spawn(async move {
            let own = format!("{}-prog-", core::app_id());
            loop {
                if let Ok(Ok(list)) = tokio::task::spawn_blocking(|| core::core().sources()).await {
                    recs.sync_core(&list, &own);
                }
                // The guides the Core reads in the network streams (the Control Room).
                let r2 = recs.clone();
                let _ = tokio::task::spawn_blocking(move || r2.core_epg()).await;
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        });
    }
    loop {
        let mut config = config::ServerConfig::load(&data_dir);
        // The server's time zone: the Core's.
        if let Ok(Some(tz)) = tokio::task::spawn_blocking(|| {
            core::core()
                .shared()
                .ok()
                .and_then(|v| v["clock"]["timezone"].as_str().map(str::to_string))
        })
        .await
        {
            if jiff::tz::TimeZone::get(&tz).is_ok() {
                config.timezone = tz;
            }
        }
        recorders.set_config(&config);
        clips.set_config(&config);
        sends.set_config(&config);
        recorder::web::configure(&data_dir, &config.youtube);
        let wanted = args.bind.unwrap_or(DEFAULT_BIND.parse()?);
        let listener = bind_retry(wanted).await?;
        let bind = listener.local_addr()?;
        tracing::info!("listening on http://{bind}");
        if !health::started_once() {
            let took = boot.elapsed().as_secs_f64();
            if took > 3.0 {
                tracing::info!("start: ready in {took:.0} s");
            }
        }
        health::started();
        let _ = paths::write_json(
            &data_dir.join("runtime.json"),
            &serde_json::json!({"bind": bind, "version": VERSION, "pid": std::process::id()}),
            false,
        );
        let shared: Shared = Arc::new(AppState {
            data_dir: data_dir.clone(),
            auth: auth.clone(),
            config: arc_swap::ArcSwap::from_pointee(config),
            events: events.clone(),
            bind,
            started_at,
            restart: Notify::new(),
            closing: watch::channel(false).0,
            recorders: recorders.clone(),
            clips: clips.clone(),
            sends: sends.clone(),
            streams: streams.clone(),
        });
        // What each source, Streamer, clip… costs, sampled every 2 s.
        resources::start(shared.clone());
        let mut app = api::router();
        app = match &args.web_dir {
            Some(dir) => app.fallback_service(
                tower_http::services::ServeDir::new(dir)
                    .fallback(tower_http::services::ServeFile::new(dir.join("index.html"))),
            ),
            None => app.fallback(web::embedded),
        };
        let app = app
            .layer(axum::middleware::from_fn(web::compress))
            .layer(axum::middleware::from_fn_with_state(
                shared.clone(),
                guard::csrf,
            ))
            .layer(axum::middleware::from_fn(guard::every_answer))
            .with_state(shared.clone());
        let (cycle, stop) = (shared.clone(), until_true(stop_rx.clone()));
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            tokio::select! { _ = stop => {}, _ = cycle.restart.notified() => {} }
            let _ = cycle.closing.send(true);
        })
        .await?;
        if *stop_rx.borrow() {
            break;
        }
        tracing::info!("settings changed: restarting the web server");
    }
    tracing::info!("stopping: web server closed, the streams and the recorders stop");
    health::waiting_for("the lives");
    streams.shutdown().await;
    recorders.shutdown().await;
    tracing::info!("stopping: recorders stopped");
    health::stopped();
    Ok(())
}
