//! Streaming (Streamer page): a source sent live to the destinations Strata Core reserves for
//! Restream (network streams, NDI, SDI, ST 2110: set in the Core, where each destination says
//! what feeds it; Restream neither makes nor removes one). The source's programme (the
//! Streamer's image, overlay and sound, `program.rs`) is written in MXL (`engine::program_flow`);
//! each live starts the destination with it (`/api/apps/<id>/destinations/<dest>/start`), the
//! Core encodes it and sends it, and tries again by itself when the link falls: starting or
//! stopping one never touches the recording.
//!
//! An operator sees only a destination's name, its type and its server's host. A key given for
//! a live (a destination without one in the Core) is kept for that live only: in memory, and in
//! `lives.json` (readable by the service alone) until it stops.
//!
//! The lives under way are written in `lives.json`: after a restart of the server (an update, a
//! reboot, a crash) they start again by themselves. Only a stop asked for (or a live that never
//! started) takes one out.
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    extract::{Path as UrlPath, State},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::{
    api::{bad, require, ApiResult},
    auth::CurrentUser,
    recorder::{now_ms, Manager, MASKED},
    state::{Audience, Events, Shared},
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Destination {
    pub id: String,
    pub name: String,
    /// "rtmp", "rtmps" or "srt".
    pub protocol: String,
    /// The server: rtmp(s)://host/app, or srt://host:port.
    pub url: String,
    /// RTMP: the stream key (secret), unless given for each live.
    pub key: String,
    /// The key is given by the operator for each live (a platform gives one per live).
    pub key_live: bool,
    /// SRT: latency (ms) and passphrase (secret).
    pub latency: u32,
    pub passphrase: String,
    /// "copy" (the programme as it is) or "h264" (encoded again: picture height, bitrates).
    pub encode: String,
    pub height: u32,
    pub video_kbps: u32,
    pub audio_kbps: u32,
    /// Encoded again: a variable rate (VBR: the quality kept, the bitrate a ceiling), else
    /// constant (CBR, what platforms and SRT receivers ask).
    pub vbr: bool,
    /// What the operator may change in the Streamer: the server's address, the video bitrate.
    pub expose_url: bool,
    pub expose_bitrate: bool,
}

impl Destination {
    fn srt(&self) -> bool {
        self.protocol == "srt"
    }
    /// The server's host, all an operator sees of its address.
    fn host(&self) -> String {
        let rest = self.url.split_once("://").map(|(_, r)| r).unwrap_or(&self.url);
        rest.split(['/', '?']).next().unwrap_or("").to_string()
    }
    /// For an admin: everything but the secrets.
    fn public(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if !self.key.is_empty() {
            v["key"] = json!(MASKED);
        }
        if !self.passphrase.is_empty() {
            v["passphrase"] = json!(MASKED);
        }
        v["host"] = json!(self.host());
        v
    }
    /// For an operator: what the Streamer shows, and what the admin handed over.
    fn for_operator(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "protocol": self.protocol, "host": self.host(),
            "keyLive": self.key_live, "exposeUrl": self.expose_url, "exposeBitrate": self.expose_bitrate,
            "encode": self.encode, "height": self.height,
            "url": if self.expose_url { json!(self.url) } else { Value::Null },
            "videoKbps": if self.expose_bitrate || self.encode == "h264" { json!(self.video_kbps) } else { Value::Null },
        })
    }
}

/// What a live gives: the stream key of this live (a destination without one in the Core).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overrides {
    pub key: String,
}

/// The destination as it is sent to: set in the Core, with the key given for this live when it
/// has none there.
fn effective(d: &Destination, o: &Overrides) -> Result<Destination, String> {
    let mut d = d.clone();
    if d.key_live {
        if o.key.trim().is_empty() {
            return Err("give the stream key of this live".into());
        }
        d.key = o.key.trim().to_string();
    }
    Ok(d)
}

/// The address the Core sends to, with the key (for hiding it in what is said).
fn target(d: &Destination) -> String {
    if d.srt() || d.key.is_empty() {
        d.url.clone()
    } else {
        format!("{}/{}", d.url.trim_end_matches('/'), d.key)
    }
}

/// The Core's destinations, as last read (when, what).
static CORE_DESTS: Mutex<Option<(std::time::Instant, Option<Vec<Value>>)>> = Mutex::new(None);

/// The Core said what it sets changed: its destinations are read again at the next use (the last
/// ones kept if it does not answer).
pub fn forget_core_destinations() {
    if let Some(x) = CORE_DESTS.lock().unwrap().as_mut() {
        x.0 = std::time::Instant::now().checked_sub(Duration::from_secs(3600)).unwrap_or_else(std::time::Instant::now);
    }
}

/// The Core's destinations reserved for Restream, read again after 2 s; None: a Core too old to
/// list them.
fn core_destinations() -> Option<Vec<Value>> {
    if let Some((t, v)) = CORE_DESTS.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(2) {
            return v.clone();
        }
    }
    let path = format!("/api/apps/{}/destinations", crate::core::encode(&crate::core::app_id()));
    let v = match crate::core::core().get(&path) {
        Ok(v) => v["destinations"].as_array().cloned(),
        // A Core without this list: none, and said.
        Err(e) if e.contains("404") => {
            tracing::warn!("Strata Core does not list the destinations of the apps: update it");
            None
        }
        // The Core not answering now: what it last said, else none.
        Err(_) => Some(CORE_DESTS.lock().unwrap().as_ref().and_then(|(_, v)| v.clone()).unwrap_or_default()),
    };
    *CORE_DESTS.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    v
}

/// A destination of the Core, as the Streamer uses it.
fn from_core(v: &Value) -> Destination {
    let url = v["url"].as_str().unwrap_or("").to_string();
    // Une sortie NDI, SDI ou ST 2110 du Core : pas d'adresse ni de clé, le Core l'envoie telle quelle.
    let kind = v["kind"].as_str().unwrap_or("stream");
    if kind == "ndi" || kind == "sdi" || kind == "2110" {
        return Destination {
            id: v["id"].as_str().unwrap_or("").to_string(),
            name: v["name"].as_str().unwrap_or("").to_string(),
            protocol: kind.to_string(),
            url,
            encode: "copy".into(),
            ..Destination::default()
        };
    }
    let protocol = url.split("://").next().unwrap_or("").to_ascii_lowercase();
    // RTMP without a key set in the Core: given for each live.
    let key_live = protocol.starts_with("rtmp") && !v["hasKey"].as_bool().unwrap_or(false);
    Destination {
        id: v["id"].as_str().unwrap_or("").to_string(),
        name: v["name"].as_str().unwrap_or("").to_string(),
        protocol: if matches!(protocol.as_str(), "rtmp" | "rtmps" | "srt") { protocol } else { "rtmp".into() },
        url,
        key_live,
        encode: if v["format"].as_str().unwrap_or("").is_empty() { "copy".into() } else { "h264".into() },
        video_kbps: v["videoKbps"].as_u64().unwrap_or(0) as u32,
        audio_kbps: v["audioKbps"].as_u64().unwrap_or(0) as u32,
        ..Destination::default()
    }
}

/// What the Core says of a destination reserved for Restream (None: it no longer is).
fn core_status(dest: &str) -> Result<Option<Value>, String> {
    let path = format!("/api/apps/{}/destinations", crate::core::encode(&crate::core::app_id()));
    let list = crate::core::core().get(&path)?;
    Ok(list["destinations"].as_array().and_then(|a| a.iter().find(|o| o["id"].as_str() == Some(dest)).cloned()))
}

/// Stops a destination of the Core (given back: it waits for Restream to start it again).
fn core_stop(dest: &str) {
    let app = crate::core::app_id();
    let path = format!("/api/apps/{}/destinations/{}/stop", crate::core::encode(&app), crate::core::encode(dest));
    if let Err(e) = crate::core::core().post(&path, &json!({})) {
        tracing::debug!("{e}");
    }
}

/// A live under way, as written in `lives.json` (started again after a restart).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Live {
    destination: String,
    source: String,
    #[serde(default)]
    overrides: Overrides,
    #[serde(default)]
    by: String,
    /// Who started it (the account's id): "start and stop their streams" goes by it.
    #[serde(default)]
    by_id: String,
    /// Tells this live from the next one to the same destination.
    token: u64,
}

/// A live to one destination.
struct Session {
    dest: String,
    source: String,
    /// Who started it (account id, name).
    by_id: String,
    by: String,
    started: i64,
    token: u64,
    /// Started again after a restart of the server: it was live, and is made again until stopped.
    resumed: bool,
    stop: watch::Sender<bool>,
    /// What it is expected to send (kb/s), counted by the guard until it really sends.
    planned_kbps: f64,
    /// True once its last FFmpeg has ended (a live started again waits for it: the destination
    /// takes one link per stream key).
    finished: watch::Sender<bool>,
    stats: Mutex<Stats>,
}

#[derive(Default)]
struct Stats {
    /// "connecting", "live" or "retrying".
    state: &'static str,
    message: String,
    note: String,
    /// Since when it is live (server ms), bytes sent, kb/s now and its last 10 minutes (one a second).
    live_since: Option<i64>,
    bytes: u64,
    kbps: f64,
    history: VecDeque<f32>,
    /// Since when the destination's server no longer takes it, once it was live (server ms):
    /// `DOWN_LIMIT` later, the live is stopped.
    down_since: Option<i64>,
}

/// A live whose destination's server cut the link this long (ms) is stopped: a person sees why,
/// and starts it again when that server is back.
const DOWN_LIMIT: i64 = 120_000;

pub struct Streams {
    data_dir: PathBuf,
    recorders: Arc<Manager>,
    /// The sources' programmes (image, overlay, sound) the lives send.
    pub programs: Arc<crate::program::Programs>,
    events: Events,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Lives that could not start (the destination never took them), by destination: shown
    /// with their reason until another start, a stop, or 10 minutes.
    failed: Mutex<HashMap<String, Failed>>,
    /// The server is stopping: its lives stay in `lives.json`, to start again.
    closing: AtomicBool,
    /// The broadcasts programmed in the Control Room, and what each destination sent.
    pub plan: crate::broadcasts::Plan,
}

struct Failed {
    source: String,
    message: String,
    at: i64,
}

fn lives_path(data_dir: &Path) -> PathBuf {
    data_dir.join("lives.json")
}

static LIVES: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Streams {
    pub fn start(data_dir: &Path, recorders: Arc<Manager>, programs: Arc<crate::program::Programs>, events: Events) -> Arc<Streams> {
        let plan = crate::broadcasts::Plan::load(data_dir);
        Arc::new(Streams { data_dir: data_dir.to_path_buf(), recorders, programs, events, sessions: Mutex::new(HashMap::new()), failed: Mutex::new(HashMap::new()), closing: AtomicBool::new(false), plan })
    }

    /// The server's time zone (the Core's).
    pub fn tz(&self) -> jiff::tz::TimeZone {
        self.recorders.tz()
    }

    /// The source a destination sends now (not one being stopped).
    pub fn source_of(&self, dest_id: &str) -> Option<String> {
        self.sessions.lock().unwrap().get(dest_id).filter(|s| !*s.stop.borrow()).map(|s| s.source.clone())
    }

    /// A live that could not start, shown with why (as a live that never started).
    pub fn fail(&self, dest_id: &str, source: &str, message: String) {
        self.failed.lock().unwrap().insert(dest_id.to_string(), Failed { source: source.to_string(), message, at: now_ms() });
        self.changed();
    }

    /// Changes the lives written: `f` gets them, and changes them.
    fn lives(&self, f: impl FnOnce(&mut Vec<Live>)) {
        let _g = LIVES.lock().unwrap();
        let path = lives_path(&self.data_dir);
        let mut all: Vec<Live> = crate::paths::read_json(&path).unwrap_or_default();
        f(&mut all);
        if let Err(e) = crate::paths::write_json(&path, &all, true) {
            tracing::warn!("{}: {e}", path.display());
        }
    }

    /// The lives under way when the server stopped: started again (their destination and their
    /// source still there; the resources' guard does not hold back what already ran).
    pub fn resume(self: &Arc<Self>) {
        let all: Vec<Live> = crate::paths::read_json(&lives_path(&self.data_dir)).unwrap_or_default();
        for l in all {
            if let Err(e) = self.begin_live(&l, true) {
                tracing::warn!("streaming to {}: not started again after the restart: {e}", self.name_of(&l.destination));
                self.lives(|all| all.retain(|x| x.token != l.token));
                self.failed.lock().unwrap().insert(l.destination.clone(), Failed { source: l.source.clone(), message: e, at: now_ms() });
                self.changed();
            }
        }
    }

    pub fn list(&self) -> Vec<Destination> {
        // The Core's destinations reserved for Restream (set there, not here).
        let mut all: Vec<Destination> = core_destinations().unwrap_or_default().iter().map(from_core).filter(|d| !d.id.is_empty()).collect();
        all.sort_by_key(|d| d.name.to_lowercase());
        all
    }

    pub(crate) fn get(&self, id: &str) -> Option<Destination> {
        self.list().into_iter().find(|d| d.id == id)
    }

    fn changed(&self) {
        self.events.send(Audience::All, json!({"type": "changed", "what": "streams"}));
    }

    /// What the streams send out now, kb/s.
    pub fn out_kbps(&self) -> f64 {
        // A live still connecting sends nothing yet: what it will send is counted, so that several
        // started at once cannot all pass the limit.
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| {
                let st = s.stats.lock().unwrap();
                if st.kbps > 0.0 || st.state == "live" { st.kbps } else { s.planned_kbps }
            })
            .sum::<f64>()
            // An empty sum is -0.0: shown "-0".
            .max(0.0)
    }

    /// What sending this source to this destination would take (the resources' guard); None
    /// when it already does.
    fn cost(&self, dest_id: &str, source: &str, o: &Overrides) -> Result<Option<crate::limits::Cost>, String> {
        if self.sessions.lock().unwrap().get(dest_id).is_some_and(|s| s.source == source) {
            return Ok(None);
        }
        let dest = self.get(dest_id).ok_or("no such destination")?;
        let rec = self.recorders.get(source).ok_or("no such source")?;
        let d = effective(&dest, o)?;
        let (height, bits) = {
            let st = rec.status.lock().unwrap();
            (st.media.as_ref().map(|m| m.height).unwrap_or(1080), st.bitrate)
        };
        // The programme is encoded once for all the lives of its source (H.264): counted with the first.
        let again = d.encode == "h264" || !self.programs.is_running(source);
        let kbps = if d.encode != "h264" {
            if bits > 0 { (bits as f64 / 1000.0).clamp(4000.0, 12000.0) } else { 8000.0 }
        } else if again {
            (if d.video_kbps > 0 { d.video_kbps } else { 6000 } + if d.audio_kbps > 0 { d.audio_kbps } else { 160 }) as f64
        } else if bits > 0 {
            bits as f64 / 1000.0
        } else {
            rec.config().bitrate.max(8.0) * 1000.0
        };
        let mut cost = crate::limits::stream(format!("{} → {}", rec.config().name, dest.name), again, d.height, height, kbps);
        // A source not received yet is started by the stream: its receiver and preview count too.
        if !rec.running() {
            cost.cores += crate::limits::recording(&rec.config()).cores;
        }
        Ok(Some(cost))
    }

    /// The lives under way.
    pub fn json(&self) -> Value {
        let sessions: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        let now = now_ms();
        Value::Array(
            sessions
                .iter()
                .map(|s| {
                    let st = s.stats.lock().unwrap();
                    json!({
                        "destination": s.dest, "source": s.source, "byId": s.by_id, "by": s.by, "started": s.started, "state": st.state,
                        "message": st.message, "note": st.note, "liveSince": st.live_since,
                        "duration": st.live_since.map(|t| now - t), "bytes": st.bytes, "kbps": st.kbps.round(),
                        "history": st.history.iter().map(|k| k.round()).collect::<Vec<_>>(),
                        "stopAt": st.down_since.map(|t| t + DOWN_LIMIT),
                        // What is counted of its programme's fluidity (null: no programme made).
                        "fluidity": self.programs.fluidity(&s.source),
                    })
                })
                .chain({
                    let mut f = self.failed.lock().unwrap();
                    f.retain(|_, x| now - x.at < 600_000);
                    f.iter()
                        .map(|(dest, x)| json!({ "destination": dest, "source": x.source, "started": x.at, "state": "failed", "message": x.message, "note": "", "liveSince": null, "duration": null, "bytes": 0, "kbps": 0, "history": [], "stopAt": null, "fluidity": null }))
                        .collect::<Vec<_>>()
                })
                .collect(),
        )
    }

    /// Sends a source to a destination (a destination sends one source at a time).
    pub fn begin(self: &Arc<Self>, dest_id: &str, source: &str, o: &Overrides, who: &crate::auth::User) -> Result<(), String> {
        self.begin_as(dest_id, source, o, &who.username, &who.id)
    }

    /// Sends a source to a destination in someone's name (a programmed broadcast: in the name of
    /// who programmed it), replacing what it sends.
    pub fn begin_as(self: &Arc<Self>, dest_id: &str, source: &str, o: &Overrides, by: &str, by_id: &str) -> Result<(), String> {
        if self.source_of(dest_id).is_some_and(|x| x != source) {
            self.end(dest_id);
        }
        self.begin_live(&Live { destination: dest_id.into(), source: source.into(), overrides: o.clone(), by: by.into(), by_id: by_id.into(), token: rand_key() }, false)
    }

    /// Who started the live to this destination (account id), if one is under way.
    pub fn started_by(&self, dest_id: &str) -> Option<String> {
        self.sessions.lock().unwrap().get(dest_id).map(|x| x.by_id.clone())
    }

    /// The lives of a source: their destination and who started them.
    pub fn of_source(&self, source: &str) -> Vec<(String, String)> {
        self.sessions.lock().unwrap().values().filter(|x| x.source == source).map(|x| (x.dest.clone(), x.by_id.clone())).collect()
    }

    fn begin_live(self: &Arc<Self>, live: &Live, resumed: bool) -> Result<(), String> {
        let (dest_id, source, o, who) = (live.destination.as_str(), live.source.as_str(), &live.overrides, live.by.as_str());
        let dest = self.get(dest_id).ok_or("no such destination")?;
        let rec = self.recorders.get(source).ok_or("no such source")?;
        let d = effective(&dest, o)?;
        let planned_kbps = self.cost(dest_id, source, o).ok().flatten().map(|c| c.kbps).unwrap_or(0.0);
        // Looked at and taken in one go: two starts at once make one live. A live being stopped
        // (its FFmpeg ends within a second) does not count: the new one starts after it.
        let (session, previous) = {
            let mut sessions = self.sessions.lock().unwrap();
            let previous = match sessions.get(dest_id) {
                Some(s) if !*s.stop.borrow() => {
                    return if s.source == source { Ok(()) } else { Err("this destination already sends another source".into()) };
                }
                Some(s) => Some(s.clone()),
                None => None,
            };
            let session = Arc::new(Session { dest: dest_id.to_string(), source: source.to_string(), by_id: live.by_id.clone(), by: live.by.clone(), started: now_ms(), token: live.token, resumed, planned_kbps, stop: watch::channel(false).0, finished: watch::channel(false).0, stats: Mutex::new(Stats { state: "connecting", ..Default::default() }) });
            sessions.insert(dest_id.to_string(), session.clone());
            (session, previous)
        };
        self.failed.lock().unwrap().remove(dest_id);
        self.lives(|all| {
            all.retain(|x| x.destination != dest_id);
            all.push(live.clone());
        });
        // The source is received while it is sent (recorded meanwhile, whatever its programme).
        rec.streams.fetch_add(1, Ordering::Relaxed);
        rec.wake.notify_one();
        if resumed {
            tracing::info!("streaming to {} again after the restart (started by {who}): {}", dest.name, rec.config().name);
        } else {
            tracing::info!("{who} sends {} to {}", rec.config().name, dest.name);
        }
        let me = self.clone();
        tokio::spawn(async move {
            if let Some(p) = previous {
                let mut done = p.finished.subscribe();
                let _ = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
            }
            me.run(session.clone(), d).await;
            // What it sent, for the Control Room.
            let since = session.stats.lock().unwrap().live_since;
            if let Some(from) = since {
                me.plan.aired(&session.dest, &session.source, from, now_ms());
            }
            // Stopped, or never started: not to start again. The server stopping: it stays.
            if !me.closing.load(Ordering::Relaxed) {
                me.lives(|all| all.retain(|x| x.token != session.token));
            }
            let _ = session.finished.send(true);
            rec.streams.fetch_sub(1, Ordering::Relaxed);
            me.sessions.lock().unwrap().retain(|_, s| !Arc::ptr_eq(s, &session));
            me.changed();
        });
        self.changed();
        Ok(())
    }

    /// A destination's name (its id when it is gone).
    pub fn name_of(&self, id: &str) -> String {
        self.get(id).map(|d| d.name).unwrap_or_else(|| id.to_string())
    }

    /// Every live of a source stopped (the source deleted, or "Tout arrêter").
    pub fn end_source(&self, source: &str) {
        let dests: Vec<String> = self.sessions.lock().unwrap().values().filter(|x| x.source == source).map(|x| x.dest.clone()).collect();
        for d in dests {
            self.end(&d);
        }
    }

    pub fn end(&self, dest_id: &str) -> bool {
        if self.failed.lock().unwrap().remove(dest_id).is_some() {
            self.changed();
        }
        match self.sessions.lock().unwrap().get(dest_id) {
            Some(s) => {
                let _ = s.stop.send(true);
                true
            }
            None => false,
        }
    }

    pub async fn shutdown(&self) {
        self.closing.store(true, Ordering::Relaxed);
        let all: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        for s in &all {
            let _ = s.stop.send(true);
        }
        for _ in 0..50 {
            if self.sessions.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until the source is received (however long). False: the live was stopped.
    async fn source_ready(&self, s: &Session, rec: &crate::recorder::Rec, stop: &mut watch::Receiver<bool>) -> bool {
        let since = std::time::Instant::now();
        let mut said = "";
        loop {
            if *stop.borrow() {
                return false;
            }
            if rec.flowing() {
                return true;
            }
            // Long waited: said, and waited on (a person stops the live).
            let now = if since.elapsed() > Duration::from_secs(120) { "the source does not answer: waiting for it" } else { "waiting for the source" };
            if said != now {
                said = now;
                self.set(s, |st| st.message = now.into());
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// Waits until the programme comes (however long, said with why it fails). False: the live
    /// was stopped.
    async fn program_ready(&self, s: &Session, r: &crate::program::Runner, stop: &mut watch::Receiver<bool>) -> bool {
        let since = std::time::Instant::now();
        let mut said = false;
        loop {
            if *stop.borrow() {
                return false;
            }
            // No longer made (it could not be): another is taken.
            if r.ended() {
                return true;
            }
            // Its first picture of the source too: nothing is sent to the destination before (a
            // server that receives a stream without a picture may refuse it, or show black).
            if r.flowing() && r.pictured() {
                self.set(s, |st| {
                    if st.message == "waiting for the source" || st.message.starts_with("the programme is being made") || st.message.starts_with("waiting for the source's first picture") {
                        st.message.clear();
                    }
                });
                return true;
            }
            // The source is here: what is waited for now is the programme (said, with why it failed,
            // else where its making is).
            if !said || since.elapsed() > Duration::from_secs(5) {
                said = true;
                let why = r.why();
                let now = if !why.is_empty() {
                    format!("the programme does not start: {why}")
                } else if r.flowing() {
                    format!("waiting for the source's first picture: {}", r.stage())
                } else if r.epoch() == 0 {
                    format!("the programme is being made: {}", r.stage())
                } else {
                    "the programme is being made: its encoder gives nothing yet".to_string()
                };
                self.set(s, |st| st.message = now);
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// A live that cannot go on, for a reason of the server's own: said, kept with the failed.
    fn give_up(&self, s: &Session, d: &Destination, why: String) {
        tracing::warn!("streaming to {}: {why}", d.name);
        self.failed.lock().unwrap().insert(s.dest.clone(), Failed { source: s.source.clone(), message: why, at: now_ms() });
    }

    /// Said, and 5 s before trying again. False: the live was stopped meanwhile.
    async fn wait_again(&self, s: &Session, d: &Destination, why: String, stop: &mut watch::Receiver<bool>) -> bool {
        tracing::warn!("streaming to {}: {why}", d.name);
        self.set(s, |st| {
            st.state = "retrying";
            st.message = why;
        });
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            _ = stop.changed() => {}
        }
        !*stop.borrow()
    }

    async fn run(&self, s: Arc<Session>, d: Destination) {
        let mut stop = s.stop.subscribe();
        // Live at least once (or before the restart): a link lost on the way is made again.
        let ever_live = s.resumed;
        // After a restart the sources start too: their first seconds, before the programme's.
        if s.resumed {
            let since = std::time::Instant::now();
            while !*stop.borrow() && since.elapsed() < Duration::from_secs(30) && !self.recorders.get(&s.source).is_some_and(|r| r.flowing()) {
                if since.elapsed() > Duration::from_secs(1) {
                    self.set(&s, |st| st.message = "waiting for the source".into());
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    _ = stop.changed() => {}
                }
            }
        }
        // The programme, made while this live reads it.
        let mut runner = self.programs.acquire(&s.source);
        loop {
            if *stop.borrow() {
                break;
            }
            if runner.ended() {
                self.programs.release(&s.source, &runner);
                runner = self.programs.acquire(&s.source);
            }
            let Some(rec) = self.recorders.get(&s.source) else {
                self.give_up(&s, &d, "the source was deleted".into());
                break;
            };
            // The source first, the first time: woken by this live it takes a few seconds (a web
            // page, an encoder that has to call, longer). Then the programme goes on whatever the
            // source does (its last picture, the slate): the live never waits for it again.
            if !ever_live && !self.source_ready(&s, &rec, &mut stop).await {
                break;
            }
            if !self.program_ready(&s, &runner, &mut stop).await {
                break;
            }
            if runner.ended() {
                continue;
            }
            // The Core sends the programme (its MXL flow) to the destination: started, then followed.
            let flow = crate::engine::program_flow(&s.source);
            let app = crate::core::app_id();
            let body = json!({ "source": flow, "key": if d.key_live { d.key.clone() } else { String::new() } });
            let path = format!("/api/apps/{}/destinations/{}/start", crate::core::encode(&app), crate::core::encode(&s.dest));
            let declared =
                tokio::task::spawn_blocking(move || crate::core::core().post(&path, &body))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = declared {
                if !self
                    .wait_again(
                        &s,
                        &d,
                        format!("the core does not take the stream: {}", hide(&e, &d)),
                        &mut stop,
                    )
                    .await
                {
                    break;
                }
                continue;
            }
            self.set(&s, |st| {
                st.state = "connecting";
                if st.message == "waiting for the source" {
                    st.message.clear();
                }
            });
            let ended = self
                .follow(&s, &d, &flow, &mut stop, &runner, ever_live)
                .await;
            let dest = s.dest.clone();
            let _ = tokio::task::spawn_blocking(move || core_stop(&dest)).await;
            // Given up (the destination's server cut it too long, or it is no longer Restream's):
            // said, kept with the failed.
            if let Some(why) = ended {
                if !*stop.borrow() {
                    self.give_up(&s, &d, why);
                }
            }
            break;
        }
        self.programs.release(&s.source, &runner);
    }

    /// Follows the Core's destination until the live is stopped (None) or given up (why: its
    /// server cut the link `DOWN_LIMIT` after it was live, or it is no longer reserved for
    /// Restream). The Core makes the link again by itself; what it says is shown.
    async fn follow(
        &self,
        s: &Arc<Session>,
        d: &Destination,
        flow: &str,
        stop: &mut watch::Receiver<bool>,
        runner: &crate::program::Runner,
        mut ever_live: bool,
    ) -> Option<String> {
        let mut look = tokio::time::interval(Duration::from_secs(1));
        let mut missing = 0u32;
        loop {
            tokio::select! {
                _ = stop.changed() => return None,
                _ = look.tick() => {}
            }
            if *stop.borrow() {
                return None;
            }
            let o = s.dest.clone();
            let status = tokio::task::spawn_blocking(move || core_status(&o))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let now = now_ms();
            let (state, kbps, error, running) = match &status {
                // NDI, SDI, ST 2110: no link to make; on air while the Core sends the programme.
                Ok(Some(v)) if v["kind"].as_str().is_some_and(|k| k != "stream") => {
                    missing = 0;
                    let on = v["enabled"].as_bool().unwrap_or(false) && v["source"].as_str() == Some(flow);
                    (if on { "running" } else { "starting" }.to_string(), 0.0, String::new(), on)
                }
                Ok(Some(v)) => {
                    let st = &v["status"];
                    // The destination's own state when the Core gives it, else the output's.
                    let dest = st["destinations"]
                        .as_array()
                        .and_then(|a| a.first())
                        .cloned()
                        .unwrap_or(Value::Null);
                    let state = dest["state"]
                        .as_str()
                        .or(st["state"].as_str())
                        .unwrap_or("starting")
                        .to_string();
                    let kbps = dest["kbps"].as_f64().or(st["kbps"].as_f64()).unwrap_or(0.0);
                    let error = dest["error"]
                        .as_str()
                        .or(st["error"].as_str())
                        .map(|e| hide(e, d))
                        .unwrap_or_default();
                    missing = 0;
                    let running = state == "running" && kbps > 0.0;
                    (state, kbps, error, running)
                }
                Ok(None) => {
                    // No longer reserved for Restream (changed in the Core, or removed there).
                    missing += 1;
                    if missing >= 3 {
                        return Some("the destination is no longer reserved for Restream".into());
                    }
                    ("starting".to_string(), 0.0, String::new(), false)
                }
                Err(e) => (
                    "error".to_string(),
                    0.0,
                    format!("the core does not answer: {e}"),
                    false,
                ),
            };
            let first = self.set(s, |st| {
                let first = running && st.live_since.is_none();
                if running {
                    if first {
                        st.live_since = Some(now);
                    }
                    st.state = "live";
                    // Taken again for a while (not a link that falls again at once).
                    if st.live_since.is_some_and(|t| now - t >= 5_000) {
                        st.down_since = None;
                    }
                    // Live, but without the source's picture: why, on its card.
                    st.message = if runner.pictured() {
                        String::new()
                    } else {
                        let why = runner.why();
                        if why.is_empty() {
                            "no picture of the source in the programme".into()
                        } else {
                            format!("no picture of the source in the programme: {why}")
                        }
                    };
                    st.bytes += (kbps * 1000.0 / 8.0) as u64;
                } else {
                    st.state = if st.live_since.is_some() || ever_live || !error.is_empty() {
                        "retrying"
                    } else {
                        "connecting"
                    };
                    st.live_since = None;
                    if !error.is_empty() {
                        st.message = explain(&error, &error);
                    }
                }
                st.kbps = kbps;
                st.history.push_back(kbps as f32);
                while st.history.len() > 600 {
                    st.history.pop_front();
                }
                first
            });
            if first {
                ever_live = true;
                self.changed();
            }
            // Live once, and the destination's server cut the link: `DOWN_LIMIT` without it taking
            // the stream again, the live is stopped.
            if ever_live && !running && state == "error" {
                let since = self.set(s, |st| *st.down_since.get_or_insert(now));
                if now - since >= DOWN_LIMIT {
                    return Some("the destination's server cut the link for 2 minutes: the live was stopped".into());
                }
            }
        }
    }

    fn set<T>(&self, s: &Session, f: impl FnOnce(&mut Stats) -> T) -> T {
        f(&mut s.stats.lock().unwrap())
    }
}

use crate::util::rand_key;

/// FFmpeg's message without the secrets (its address holds the key).
fn hide(msg: &str, d: &Destination) -> String {
    let mut m = msg.to_string();
    for secret in [&d.key, &d.passphrase] {
        if secret.len() >= 3 {
            m = m.replace(secret.as_str(), "••••");
        }
    }
    let target = target(d);
    m.replace(&target, &d.host()).chars().take(200).collect()
}

fn explain(all: &str, why: &str) -> String {
    let w = all.to_ascii_lowercase();
    let link_failed = w.contains("connection to") && w.contains("failed");
    if link_failed || w.contains("connection refused") || w.contains("timed out") || w.contains("no route") || w.contains("failed to resolve") || w.contains("name or service") || w.contains("connection setup failure") {
        "no answer from the server (address or firewall)".into()
    } else if w.contains("badname") || w.contains("already publishing") || w.contains("already in use") {
        "the server still holds the previous link (same stream key): trying again".into()
    } else if ["unauthorized", "forbidden", "returned 401", "returned 403", "wrong passphrase", "authentication"].iter().any(|k| w.contains(k)) {
        "the server refuses the stream: check the stream key".into()
    } else if ["closed by the server", "connection reset", "broken pipe", "end of file"].iter().any(|k| w.contains(k)) {
        "the server closed the link: connecting again".into()
    } else if w.contains("timed out") || w.contains("timeout") {
        "the server stopped taking the stream: connecting again".into()
    } else if w.contains("protocol not found") {
        "this server's ffmpeg cannot send there (rtmps / srt not built in)".into()
    } else if why.is_empty() {
        "the server refused the stream".into()
    } else {
        // FFmpeg's line without its "[srt @ 0x…]".
        why.split_once("] ").filter(|_| why.starts_with('[')).map(|(_, r)| r).unwrap_or(why).to_string()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartBody {
    destination: String,
    source: String,
    #[serde(flatten)]
    overrides: Overrides,
}

#[derive(Deserialize)]
struct StopSource {
    source: String,
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/destinations", get(list))
        .route("/api/streams", get(streams).post(start))
        .route("/api/streams/{destination}", delete(stop))
        .route("/api/streams/stop", post(stop_source))
}

/// Admins: the destinations (their secrets masked). Operators: what the Streamer shows.
async fn list(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Value>> {
    require(me.can("stream.access"))?;
    if core_destinations().is_none() {
        return Err(bad("update Strata Core: it does not give the destinations reserved for Restream"));
    }
    let all = s.streams.list();
    Ok(Json(Value::Array(all.iter().filter(|d| crate::groups::may_stream_to(&me, &d.id)).map(|d| if me.is_admin() { d.public() } else { d.for_operator() }).collect())))
}

/// May this account stream: at all, and to this destination (its groups say which).
fn may_stream(me: &crate::auth::User, dest: &str) -> bool {
    (me.can("stream.run.own") || me.can("stream.run.all")) && crate::groups::may_stream_to(me, dest)
}

/// May this account stop this live: any, or its own.
fn may_stop(me: &crate::auth::User, by: &str) -> bool {
    me.can("stream.run.all") || (me.can("stream.run.own") && by == me.id)
}

async fn streams(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Value>> {
    require(me.can("stream.access"))?;
    Ok(Json(crate::ws::only_seen(&me, s.streams.json(), "source")))
}

async fn start(State(s): State<Shared>, CurrentUser(me): CurrentUser, Json(b): Json<StartBody>) -> ApiResult<Json<Value>> {
    require(may_stream(&me, &b.destination) && crate::groups::sees_source(&me, &b.source))?;
    // A live under way there: replaced only by who may stop it.
    if let Some(by) = s.streams.started_by(&b.destination) {
        require(may_stop(&me, &by))?;
    }
    if let Some(cost) = s.streams.cost(&b.destination, &b.source, &b.overrides).map_err(bad)? {
        crate::limits::check(&s, &cost)?;
    }
    s.streams.begin(&b.destination, &b.source, &b.overrides, &me).map_err(bad)?;
    Ok(Json(crate::ws::only_seen(&me, s.streams.json(), "source")))
}

async fn stop(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(dest): UrlPath<String>) -> ApiResult<Json<Value>> {
    match s.streams.started_by(&dest) {
        Some(by) => require(may_stop(&me, &by))?,
        // A live that could not start: cleared by who may stream.
        None => require(me.can("stream.run.own") || me.can("stream.run.all"))?,
    }
    if s.streams.end(&dest) {
        tracing::info!("{} stops the stream to {dest}", me.username);
    }
    Ok(Json(json!({"ok": true})))
}

/// Every stream of a source ("Tout arrêter") this account may stop.
async fn stop_source(State(s): State<Shared>, CurrentUser(me): CurrentUser, Json(b): Json<StopSource>) -> ApiResult<Json<Value>> {
    require((me.can("stream.run.own") || me.can("stream.run.all")) && crate::groups::sees_source(&me, &b.source))?;
    for (dest, by) in s.streams.of_source(&b.source) {
        if may_stop(&me, &by) {
            s.streams.end(&dest);
        }
    }
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest(protocol: &str, url: &str) -> Destination {
        Destination { id: "d".into(), name: "D".into(), protocol: protocol.into(), url: url.into(), encode: "copy".into(), latency: 500, ..Default::default() }
    }

    #[test]
    fn targets() {
        let mut d = dest("rtmps", "rtmps://a.example.com/live2/");
        d.key = "abcd-1234".into();
        assert_eq!(target(&d), "rtmps://a.example.com/live2/abcd-1234");
        assert_eq!(d.host(), "a.example.com");
        let mut s = dest("srt", "srt://regie.example.net:9000");
        s.passphrase = "secret pass&1".into();
        assert_eq!(target(&s), "srt://regie.example.net:9000");
    }

    #[test]
    fn a_key_for_each_live() {
        let mut d = dest("rtmp", "rtmp://live.example.com/app");
        d.key_live = true;
        assert!(effective(&d, &Overrides::default()).is_err());
        let e = effective(&d, &Overrides { key: " k1 ".into() }).unwrap();
        assert_eq!(target(&e), "rtmp://live.example.com/app/k1");
        // A key set in the Core: the live gives none.
        let d = dest("rtmp", "rtmp://live.example.com/app");
        assert!(effective(&d, &Overrides::default()).unwrap().key.is_empty());
    }

    #[test]
    fn from_the_core() {
        let d = from_core(&json!({ "id": "o1", "name": "YouTube", "kind": "stream", "url": "rtmp://a.example.com/live2", "hasKey": false, "format": "720p50", "videoKbps": 4000 }));
        assert_eq!((d.protocol.as_str(), d.key_live, d.encode.as_str(), d.host()), ("rtmp", true, "h264", "a.example.com".to_string()));
        let d = from_core(&json!({ "id": "ndi:a", "name": "Régie", "kind": "ndi", "url": "NDI · Régie" }));
        assert_eq!((d.protocol.as_str(), d.key_live), ("ndi", false));
        let d = from_core(&json!({ "id": "o2", "name": "Retour", "kind": "stream", "url": "udp://239.1.1.1:5000", "hasKey": false }));
        assert!(!d.key_live);
    }

    #[test]
    fn reasons() {
        // A port holding "401" is not a refused key.
        assert_eq!(explain("[tcp @ 0x1] Connection to tcp://127.0.0.1:19401?tcp_nodelay=0 failed: Connection refused", ""), "no answer from the server (address or firewall)");
        assert_eq!(
            explain(
                "[srt @ 0x5] Connection to 127.0.0.1:19501 failed: Input/output error",
                ""
            ),
            "no answer from the server (address or firewall)"
        );
        assert_eq!(
            explain("Error in the pull function. NetStream.Publish.BadName", ""),
            "the server still holds the previous link (same stream key): trying again"
        );
        assert_eq!(
            explain("[rtmp @ 0x1] Server error: Unauthorized", ""),
            "the server refuses the stream: check the stream key"
        );
        assert_eq!(
            explain("av_interleaved_write_frame(): Broken pipe", ""),
            "the server closed the link: connecting again"
        );
        assert_eq!(explain("x", "[flv @ 0x2] Something odd"), "Something odd");
    }

    #[test]
    fn secrets_hidden() {
        let mut d = dest("rtmp", "rtmp://live.example.com/app");
        d.key = "supersecret".into();
        let m = hide("Error opening output rtmp://live.example.com/app/supersecret: I/O error", &d);
        assert!(!m.contains("supersecret"));
        assert!(d.public()["key"] == MASKED && d.for_operator().get("key").is_none());
    }
}
