//! Streamer: the programme of a source — what its lives send. The source, or an image; a PNG
//! overlay placed anywhere over both; each put on air or taken off by its own CUT (at once) or
//! AUTO (a fade of its length), an overlay moved on air coming over its old place; the sound of the tracks
//! chosen, at their level, on the channels chosen (none under the image); the source gone, its
//! last picture (what goes out never stops). Its settings are the source's, shared by all its
//! lives (`program.json`).
//!
//! Made from the first live that takes it to the last: the source's decoder (`crate::engine`) and
//! the mixer (a frame synchronizer: `crate::mixer`), which writes it in MXL, a frame in the grain
//! of its instant; the Core reads it there and sends it.
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use axum::{
    extract::{Path as UrlPath, State},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    process::Command,
    sync::{mpsc, watch},
};

use crate::{
    api::{bad, not_found, require, ApiResult},
    auth::CurrentUser,
    engine::{rand_key, Ends, Untap, Watch},
    meter::Meters,
    mixer::{Inputs, Mixer, Outlet, Pics, Rate, TRACKS},
    pace::Fluidity,
    recorder::{now_ms, Manager, Rec},
    state::{Audience, Events, Shared},
};

/// Where a sound track's two channels go: as they are, the left or the right on both, or both
/// mixed on both.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    #[default]
    Stereo,
    Left,
    Right,
    Mono,
}

impl Route {
    /// Both channels heard (each may then have its own level).
    pub fn both(self) -> bool {
        matches!(self, Route::Stereo | Route::Mono)
    }
}

/// A track's two channels to the two out (factors: left from left, left from right, right from
/// left, right from right). `split`: each channel at its own level (`left`, `right`, dB), else
/// both at `gain` (dB).
pub fn matrix(route: Route, split: bool, gain: f64, left: f64, right: f64) -> [f64; 4] {
    let db = |v: f64| 10f64.powf(v / 20.0);
    let (l, r) = if split && route.both() { (db(left), db(right)) } else { (db(gain), db(gain)) };
    match route {
        Route::Stereo => [l, 0.0, 0.0, r],
        Route::Left => [l, 0.0, l, 0.0],
        Route::Right => [0.0, r, 0.0, r],
        Route::Mono => [l * 0.5, r * 0.5, l * 0.5, r * 0.5],
    }
}

/// A sound track of the source in the programme.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Track {
    pub on: bool,
    /// dB.
    pub gain: f64,
    /// Its channels.
    pub route: Route,
    /// Its left and right each at its own level (dB).
    pub split: bool,
    pub gain_l: f64,
    pub gain_r: f64,
}

impl Default for Track {
    fn default() -> Self {
        Track { on: true, gain: 0.0, route: Route::Stereo, split: false, gain_l: 0.0, gain_r: 0.0 }
    }
}

impl Track {
    pub fn matrix(&self) -> [f64; 4] {
        matrix(self.route, self.split, self.gain, self.gain_l, self.gain_r)
    }
}

/// A source's programme.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Program {
    /// The image (one of the Streamer's pictures), or none: the source's name on a dark picture.
    pub image: Option<String>,
    /// The image is on air (rather than the source).
    pub image_on: bool,
    /// The image's AUTO, s.
    pub fade_secs: f64,
    /// The overlay's AUTO, s.
    pub overlay_fade_secs: f64,
    /// The overlay (a PNG of the Streamer's overlays), and whether it is on air.
    pub overlay: Option<String>,
    pub overlay_on: bool,
    /// Its top left corner, a share of the picture's width and height (0 to 1).
    pub x: f64,
    pub y: f64,
    /// Its width, % of the picture's; its opacity, %.
    pub size: f64,
    pub opacity: f64,
    /// The source's tracks, in order (a track not said: the first on, the others off).
    pub tracks: Vec<Track>,
    /// "lr" (as they are), "l" or "r" (that one on both), "mono".
    pub channels: String,
    /// The level of what goes out, dB (after the tracks' own).
    pub master: f64,
}

impl Default for Program {
    fn default() -> Self {
        Program {
            image: None,
            image_on: false,
            fade_secs: 1.0,
            overlay_fade_secs: 1.0,
            overlay: None,
            overlay_on: false,
            x: 0.79,
            y: 0.05,
            size: 18.0,
            opacity: 100.0,
            tracks: Vec::new(),
            channels: "lr".into(),
            master: 0.0,
        }
    }
}

impl Program {
    fn normalize(&mut self) -> Result<(), String> {
        if !matches!(self.channels.as_str(), "lr" | "l" | "r" | "mono") {
            return Err("the channels are lr, l, r or mono".into());
        }
        let ok = |v: f64| v.is_finite();
        if ![self.x, self.y, self.size, self.opacity, self.master, self.fade_secs, self.overlay_fade_secs].into_iter().all(ok) || self.tracks.iter().any(|t| ![t.gain, t.gain_l, t.gain_r].into_iter().all(ok)) {
            return Err("a value is not a number".into());
        }
        self.master = self.master.clamp(-40.0, 12.0);
        self.fade_secs = self.fade_secs.clamp(0.2, 5.0);
        self.overlay_fade_secs = self.overlay_fade_secs.clamp(0.2, 5.0);
        self.x = self.x.clamp(0.0, 1.0);
        self.y = self.y.clamp(0.0, 1.0);
        self.size = self.size.clamp(2.0, 100.0);
        self.opacity = self.opacity.clamp(0.0, 100.0);
        self.tracks.truncate(8);
        for t in &mut self.tracks {
            t.gain = t.gain.clamp(-40.0, 12.0);
            t.gain_l = t.gain_l.clamp(-40.0, 12.0);
            t.gain_r = t.gain_r.clamp(-40.0, 12.0);
            // One channel heard: one level.
            t.split &= t.route.both();
        }
        Ok(())
    }

    pub(crate) fn track(&self, k: usize) -> Track {
        self.tracks.get(k).cloned().unwrap_or(Track { on: k == 0, ..Default::default() })
    }

    /// The overlay's opacity on air (0 when it is not).
    pub(crate) fn overlay_alpha(&self) -> f64 {
        if self.overlay_on && self.overlay.is_some() { self.opacity / 100.0 } else { 0.0 }
    }

    pub(crate) fn overlay_look(&self) -> (Option<&String>, u64, u64, u64) {
        (self.overlay.as_ref(), (self.x * 10_000.0) as u64, (self.y * 10_000.0) as u64, (self.size * 100.0) as u64)
    }
}

/// What the programme is made of: its size and rate, its tracks, its bitrate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shape {
    pub w: u32,
    pub h: u32,
    /// Its rate: the source's instants of motion, exactly. A progressive source: its frame rate
    /// (29.97: 30000/1001). An interlaced one: its field rate (1080i50: 50 pictures a second, one
    /// for each field), so that the programme moves as finely as the source does.
    pub rate: Rate,
    pub tracks: usize,
    pub kbps: u32,
}

/// The programme's rate for a source of `num / den` frames a second: its field rate when it is
/// interlaced (`fields`), else its frame rate; 25 when the source's is not known (or not one of
/// a programme: 10 to 61 a second).
fn rate_of(num: u32, den: u32, fields: bool) -> Rate {
    if den == 0 || !(10.0..=61.0).contains(&(num as f64 / den as f64)) {
        return Rate { num: 25, den: 1 };
    }
    // Twice the frames: only up to 60 a second (1080i50, 1080i59.94; never a 50p said interlaced).
    if fields && num as f64 / den as f64 <= 30.5 {
        Rate { num: num * 2, den }
    } else {
        Rate { num, den }
    }
}

impl Shape {
    /// From what the recorder knows of the source (its relay's description). `fields`: an
    /// interlaced source gives a picture a field (not a source in segments, whose ten seconds of
    /// pictures waiting would be twice as many).
    fn of(rec: &Rec, fields: bool) -> Shape {
        let st = rec.status.lock().unwrap();
        let m = st.media.as_ref();
        let even = |v: u32| v & !1;
        Shape {
            w: m.map(|m| even(m.width)).filter(|w| (64..=4096).contains(w)).unwrap_or(1920),
            h: m.map(|m| even(m.height)).filter(|h| (64..=2160).contains(h)).unwrap_or(1080),
            rate: m.map_or(Rate { num: 25, den: 1 }, |m| rate_of(m.fps_num, m.fps_den, fields && m.interlaced)),
            tracks: m.map(|m| m.audio_tracks as usize).unwrap_or(1).min(TRACKS),
            kbps: if st.bitrate > 0 { ((st.bitrate / 1000) as u32).clamp(4000, 12000) } else { 8000 },
        }
    }

    /// The same for a source read raw in MXL: its picture as it is there.
    fn raw(self, v: &strata_mxl::Video) -> Shape {
        let even = |v: u32| v & !1;
        let ok = (64..=4096).contains(&even(v.width)) && (64..=2160).contains(&even(v.height));
        Shape { w: if ok { even(v.width) } else { self.w }, h: if ok { even(v.height) } else { self.h }, rate: rate_of(v.rate.0, v.rate.1, v.interlaced), ..self }
    }

    /// The bytes of one picture (UYVY 4:2:2).
    pub fn picture_bytes(&self) -> usize {
        (self.w * self.h) as usize * 2
    }

    /// The bytes of one overlay (YUVA 4:2:2, planar).
    pub fn overlay_bytes(&self) -> usize {
        (self.w * self.h) as usize * 3
    }
}

/// The filter that places the overlay on a transparent picture of the programme's size.
fn overlay_filter(p: &Program, sh: &Shape) -> String {
    let (w, h) = (sh.w, sh.h);
    let bw = ((w as f64 * p.size / 100.0).round() as u32).clamp(2, w) & !1;
    // Where it was put, kept inside the picture.
    let x = format!("min({}\\,ow-iw)", (w as f64 * p.x).round() as u32);
    let y = format!("min({}\\,oh-ih)", (h as f64 * p.y).round() as u32);
    format!("scale=w={bw}:h={h}:force_original_aspect_ratio=decrease,format=rgba,pad={w}:{h}:{x}:{y}:color=black@0,format=yuva422p")
}

/// The default image (no image chosen): on a dark ground, « Le direct reprend dans un instant »
/// spaced out between two rules, the source's name big (two lines at most), three dots under it.
/// FFmpeg's input and filter, and the text files it reads (to remove after).
fn default_slate(dir: &Path, name: &str, w: u32, h: u32) -> (Vec<String>, String, Vec<PathBuf>) {
    let (wf, hf) = (w as f64, h as f64);
    // The name: one line, else two smaller (cut at a space), cut short beyond.
    let lines = name_lines(name);
    let size = (wf * if lines.len() > 1 { 0.055 } else { 0.07 }).round();
    let line_h = size * 1.12;
    let block = line_h * lines.len() as f64;
    let top = hf * 0.51 - block / 2.0;
    let small = (wf * 0.017).round().max(10.0);
    let gap = hf * 0.045;
    // The phrase in spaced capitals; the rules around it (the same width each side: it stays centred).
    let spaced = "LE DIRECT REPREND DANS UN INSTANT".split(' ').map(|word| word.chars().map(String::from).collect::<Vec<_>>().join("\u{2009}")).collect::<Vec<_>>().join("   ");
    let rule = "\u{2500}".repeat(7);
    let mut files = Vec::new();
    let mut file = |text: &str| {
        let f = dir.join(format!("program-{}.txt", rand_key()));
        let _ = std::fs::write(&f, text);
        let s = f.to_string_lossy().replace('\\', "/").replace(':', "\\\\:").replace('\'', "");
        files.push(f);
        s
    };
    let ruled = file(&format!("{rule}    {spaced}    {rule}"));
    let phrase = file(&spaced);
    let named = file(&lines.join("\n"));
    let dot = file("\u{25CF}");
    let py = top - gap - small;
    let dy = top + block + gap;
    let ds = (wf * 0.012).round().max(6.0);
    let step = wf * 0.021;
    // The bold one by its file (a font's name cannot say its weight to FFmpeg); else the regular one.
    let regular = "font='DejaVu Sans'".to_string();
    let bold = Some(Path::new(BOLD)).filter(|p| p.is_file()).map_or_else(|| regular.clone(), |p| format!("fontfile='{}'", p.display()));
    let text = |f: &str, font: &str, color: &str, size: f64, x: &str, y: f64| format!("drawtext=textfile='{f}':{font}:fontcolor={color}:fontsize={size}:x={x}:y={y:.0}");
    let filter = [
        text(&ruled, &regular, "0x3a4058", small, "(w-tw)/2", py),
        text(&phrase, &regular, "0x9aa1bb", small, "(w-tw)/2", py),
        format!("{}:text_align=C:line_spacing={:.0}", text(&named, &bold, "white", size, "(w-tw)/2", top), line_h - size),
        text(&dot, &regular, "0x8fa3ff@0.9", ds, &format!("(w-tw)/2-{step:.0}"), dy),
        text(&dot, &regular, "0x8fa3ff@0.55", ds, "(w-tw)/2", dy),
        text(&dot, &regular, "0x8fa3ff@0.25", ds, &format!("(w-tw)/2+{step:.0}"), dy),
    ]
    .join(",");
    let input = ["-f", "lavfi", "-i", &format!("gradients=s={w}x{h}:c0=0x111420:c1=0x07080d:x0=0:y0=0:x1=0:y1={h}:nb_colors=2:speed=0.00001")].map(String::from).to_vec();
    (input, filter, files)
}

/// DejaVu Sans Bold (fonts-dejavu-core, as the install script puts it).
const BOLD: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf";

/// The source's name on one line, or two (cut at a space), cut short beyond.
fn name_lines(name: &str) -> Vec<String> {
    const ONE: usize = 19;
    const TWO: usize = 23;
    let name = name.trim();
    if name.chars().count() <= ONE {
        return vec![name.to_string()];
    }
    let mut first = String::new();
    let mut rest = Vec::new();
    for word in name.split_whitespace() {
        if rest.is_empty() && first.chars().count() + word.chars().count() + usize::from(!first.is_empty()) <= TWO {
            if !first.is_empty() {
                first.push(' ');
            }
            first.push_str(word);
        } else {
            rest.push(word);
        }
    }
    // A first word too long: cut.
    if first.is_empty() {
        let all: Vec<char> = name.chars().collect();
        let second: String = all[TWO..].iter().collect();
        return vec![all[..TWO].iter().collect(), cut(&second, TWO)];
    }
    let second = rest.join(" ");
    if second.is_empty() { vec![first] } else { vec![first, cut(&second, TWO)] }
}

/// A text cut to `n` characters, an ellipsis ending it when cut.
fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>().trim_end())
    }
}

/// A raw picture made by FFmpeg (one frame): opaque (UYVY 4:2:2, as the mixer's pictures are),
/// or with its alpha (YUVA 4:2:2, planar: an overlay). None: not made.
async fn render(ffmpeg: &str, input: &[String], filter: &str, sh: &Shape, opaque: bool) -> Option<Vec<u8>> {
    let (pixels, bytes) = if opaque { ("uyvy422", sh.picture_bytes()) } else { ("yuva422p", sh.overlay_bytes()) };
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"]).args(input).args(["-vf", filter, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", pixels, "-"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output()).await.ok()?.ok()?;
    if out.stdout.len() == bytes {
        Some(out.stdout)
    } else {
        tracing::warn!("programme: a picture was not made: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(""));
        None
    }
}

/// A plain picture: the dark ground (UYVY), or a transparent one (YUVA 4:2:2, planar: the
/// overlay without one).
pub(crate) fn plain(sh: &Shape, opaque: bool) -> Vec<u8> {
    let n = (sh.w * sh.h) as usize;
    if opaque {
        return [128u8, 18, 128, 18].repeat(n / 2);
    }
    let mut v = Vec::with_capacity(sh.overlay_bytes());
    v.resize(n, 16);
    v.resize(2 * n, 128);
    v.resize(3 * n, 0);
    v
}

// ---------------------------------------------------------------- the programmes

/// A change for a running programme, and how it is shown.
pub(crate) struct Change {
    pub program: Program,
    /// What was passed (the image, the overlay): by a fade of this many seconds (0: cut).
    pub fade: f64,
}

/// A programme being made.
pub struct Runner {
    /// Its source (the recorder's id).
    pub source: String,
    pub(crate) last_packet: AtomicI64,
    /// What is counted of its fluidity (frames late, repeated, skipped, holes, what waits).
    pub(crate) fluidity: Arc<Fluidity>,
    users: AtomicUsize,
    tx: mpsc::UnboundedSender<Change>,
    stop: watch::Sender<bool>,
    /// Why its decoder or its encoder stopped last (said to the lives).
    pub(crate) failed: Mutex<String>,
    /// A picture of the source went in (before: the live waits for it).
    pub(crate) pictured: AtomicBool,
    /// The times its flows were opened in MXL (0: not yet).
    pub(crate) epoch: AtomicU64,
    /// Where its making is (said to the lives while they wait for it).
    pub(crate) stage: Mutex<&'static str>,
    /// It is no longer made (it could not be): the lives take another.
    ended: AtomicBool,
}

impl Runner {
    /// Why the programme could not be made, the last time (empty: it was not refused).
    pub fn why(&self) -> String {
        self.failed.lock().unwrap().clone()
    }
    /// It comes now (packets in the last 2 s).
    pub fn flowing(&self) -> bool {
        now_ms() - self.last_packet.load(Ordering::Relaxed) < 2000
    }
    /// The source's picture is in it.
    pub fn pictured(&self) -> bool {
        self.pictured.load(Ordering::Relaxed)
    }
    /// Where its making is.
    pub fn stage(&self) -> &'static str {
        *self.stage.lock().unwrap()
    }
    pub(crate) fn at_stage(&self, s: &'static str) {
        *self.stage.lock().unwrap() = s;
    }
    /// The times its flows were opened in MXL.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }
    /// It is no longer made: a live takes another (`Programs::acquire`).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }
}

/// The end of a programme's making, however it ends: it is no longer the source's.
struct Ended(Arc<Programs>, String, Arc<Runner>);
impl Drop for Ended {
    fn drop(&mut self) {
        self.2.ended.store(true, Ordering::Relaxed);
        let mut running = self.0.running.lock().unwrap();
        if running.get(&self.1).is_some_and(|x| Arc::ptr_eq(x, &self.2)) {
            running.remove(&self.1);
        }
    }
}

pub struct Programs {
    data_dir: PathBuf,
    recorders: Arc<Manager>,
    events: Events,
    all: Mutex<BTreeMap<String, Program>>,
    running: Mutex<HashMap<String, Arc<Runner>>>,
    /// The levels of the sources' sound, for the Streamer's meters.
    pub meters: Arc<Meters>,
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("program.json")
}

impl Programs {
    pub fn start(data_dir: &Path, recorders: Arc<Manager>, events: Events) -> Arc<Programs> {
        let all = crate::paths::read_json(&path(data_dir)).unwrap_or_default();
        let meters = Meters::new(recorders.clone());
        Arc::new(Programs { data_dir: data_dir.to_path_buf(), recorders, events, all: Mutex::new(all), running: Mutex::new(HashMap::new()), meters })
    }

    pub fn get(&self, source: &str) -> Program {
        self.all.lock().unwrap().get(source).cloned().unwrap_or_default()
    }

    /// A picture deleted: the programmes that had it go on without (their default picture, no overlay).
    pub fn forget_picture(&self, id: &str) {
        let had: Vec<(String, Program)> = self.all.lock().unwrap().iter().filter_map(|(source, p)| without(p, id).map(|p| (source.clone(), p))).collect();
        for (source, p) in had {
            if let Err(e) = self.put(&source, p, 0.0) {
                tracing::warn!("{source}: its programme could not be saved without the picture deleted: {e}");
            }
        }
    }

    pub fn is_running(&self, source: &str) -> bool {
        self.running.lock().unwrap().contains_key(source)
    }

    /// What is counted of a running programme's fluidity (null: it does not run).
    pub fn fluidity(&self, source: &str) -> Value {
        self.running.lock().unwrap().get(source).map_or(Value::Null, |r| r.fluidity.json())
    }

    /// Saves a programme, and gives it to its mixer if it runs.
    fn put(&self, source: &str, p: Program, fade: f64) -> Result<(), String> {
        {
            // Written while held: two changes at once are saved in the order they were made.
            let mut all = self.all.lock().unwrap();
            all.insert(source.to_string(), p.clone());
            crate::paths::write_json(&path(&self.data_dir), &*all, false).map_err(|e| e.to_string())?;
        }
        if let Some(r) = self.running.lock().unwrap().get(source) {
            let _ = r.tx.send(Change { program: p, fade });
        }
        self.events.send(Audience::All, json!({"type": "changed", "what": "program"}));
        Ok(())
    }

    /// The programme of a source, made while a live reads it (`release` after).
    pub fn acquire(self: &Arc<Self>, source: &str) -> Arc<Runner> {
        let mut running = self.running.lock().unwrap();
        if let Some(r) = running.get(source) {
            r.users.fetch_add(1, Ordering::Relaxed);
            return r.clone();
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let r = Arc::new(Runner {
            source: source.to_string(),
            last_packet: AtomicI64::new(0),
            fluidity: Default::default(),
            users: AtomicUsize::new(1),
            failed: Mutex::new(String::new()),
            pictured: Default::default(),
            epoch: AtomicU64::new(0),
            stage: Mutex::new("waiting for the source's description"),
            ended: AtomicBool::new(false),
            tx,
            stop: watch::channel(false).0,
        });
        running.insert(source.to_string(), r.clone());
        let (me, source, runner) = (self.clone(), source.to_string(), r.clone());
        tokio::spawn(async move { me.run(source, runner, rx).await });
        r
    }

    pub fn release(&self, source: &str, r: &Arc<Runner>) {
        let mut running = self.running.lock().unwrap();
        if r.users.fetch_sub(1, Ordering::Relaxed) == 1 {
            let _ = r.stop.send(true);
            if running.get(source).is_some_and(|x| Arc::ptr_eq(x, r)) {
                running.remove(source);
            }
        }
    }

    /// Made while it is wanted: the mixer and the encoder from the first live to the last, the
    /// decoder as long as the source comes.
    async fn run(self: Arc<Self>, source: String, r: Arc<Runner>, mut rx: mpsc::UnboundedReceiver<Change>) {
        let _ended = Ended(self.clone(), source.clone(), r.clone());
        let mut stop = r.stop.subscribe();
        let ffmpeg = self.recorders.ffmpeg.clone();
        // Its size and rate are the source's: a moment to know them when it was not received yet.
        let since = Instant::now();
        loop {
            if *stop.borrow() {
                return;
            }
            let Some(rec) = self.recorders.get(&source) else { return };
            if (rec.flowing() && rec.status.lock().unwrap().media.is_some()) || since.elapsed() > Duration::from_secs(20) {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                _ = stop.changed() => {}
            }
        }
        let Some(rec) = self.recorders.get(&source) else { return };
        // A picture a field for an interlaced source; a source the Core encodes: as it is in MXL.
        let mut sh = Shape::of(&rec, !crate::engine::in_segments(&rec));
        if let Some(v) = crate::engine::raw_video(&rec).await {
            sh = sh.raw(&v);
        }
        let name = rec.config().name;
        r.at_stage("making its pictures");
        let mut p = self.get(&source);
        let pics = Arc::new(Mutex::new(Pics { image: Arc::new(self.image(&ffmpeg, &p, &sh, &name).await), overlay: Arc::new(self.overlay(&ffmpeg, &p, &sh).await), overlay_was: Arc::new(Vec::new()) }));
        // The delay a picture is played after its coming: a source in segments (HLS, the web) comes
        // a segment at a time.
        let delay = if crate::engine::in_segments(&rec) { 10 } else { 1 };
        let inputs = Arc::new(Inputs::new(sh.rate, delay));
        let outlet = Arc::new(Outlet::default());
        let done = Arc::new(AtomicBool::new(false));
        let _end = Ends(done.clone());
        let (changes, crx) = std::sync::mpsc::channel();
        if let Err(e) = (Mixer { shape: sh, program: p.clone(), inputs: inputs.clone(), pics: pics.clone(), changes: crx, outlet: outlet.clone(), done: done.clone(), runner: r.clone() }).spawn() {
            *r.failed.lock().unwrap() = e.to_string();
            return;
        }
        // The source's tracks, read as they pass (which send something).
        let watch = match Watch::open() {
            Ok(w) => Arc::new(w),
            Err(e) => {
                *r.failed.lock().unwrap() = e;
                return;
            }
        };
        let key = rand_key();
        rec.taps.lock().unwrap().push((key, watch.port));
        let _untap = Untap(rec.clone(), key);
        tokio::spawn(crate::engine::publish(r.clone(), sh, outlet, r.stop.subscribe()));
        tokio::spawn(crate::engine::decode(
            self.recorders.clone(),
            source.clone(),
            sh,
            inputs.clone(),
            watch,
            r.clone(),
            r.stop.subscribe(),
        ));
        // Its first picture of the source: said in the journal; none after a while: said, with
        // where the making is.
        // Still none after a minute while the source comes: made again (the lives take the new
        // one), as stopping and starting the live again does.
        {
            let (r, name, mut stop, rec) = (r.clone(), name.clone(), r.stop.subscribe(), rec.clone());
            tokio::spawn(async move {
                let since = Instant::now();
                let mut warned = false;
                loop {
                    if r.pictured() {
                        tracing::info!("programme of {name}: the source's first picture ({:.1} s)", since.elapsed().as_secs_f64());
                        return;
                    }
                    if !warned && since.elapsed() > Duration::from_secs(40) {
                        warned = true;
                        tracing::warn!("programme of {name}: no picture of the source after 40 s ({}; {} pictures decoded; the programme {})", r.stage(), inputs.came(), if r.flowing() { "comes out" } else { "does not come out" });
                    }
                    let comes = rec.state() == crate::recorder::State::Recording && now_ms() - rec.last_packet.load(Ordering::Relaxed) < 15_000;
                    if since.elapsed() > Duration::from_secs(60) && comes {
                        tracing::warn!("programme of {name}: no picture of the source after 60 s while it comes ({}; {} pictures decoded): made again", r.stage(), inputs.came());
                        let _ = r.stop.send(true);
                        return;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                        _ = stop.changed() => return,
                    }
                }
            });
        }
        tracing::info!("programme of {name}: made ({}x{}, {}/{} fps, {} kb/s)", sh.w, sh.h, sh.rate.num, sh.rate.den, sh.kbps);
        loop {
            tokio::select! {
                _ = stop.changed() => break,
                c = rx.recv() => {
                    let Some(c) = c else { break };
                    if c.program.image != p.image {
                        let img = self.image(&ffmpeg, &c.program, &sh, &name).await;
                        pics.lock().unwrap().image = Arc::new(img);
                    }
                    if c.program.overlay_look() != p.overlay_look() {
                        let ovl = Arc::new(self.overlay(&ffmpeg, &c.program, &sh).await);
                        // The one on air kept: the new one comes over it by the fade.
                        let mut pics = pics.lock().unwrap();
                        pics.overlay_was = std::mem::replace(&mut pics.overlay, ovl);
                    }
                    p = c.program.clone();
                    let _ = changes.send(c);
                }
            }
            if *stop.borrow() {
                break;
            }
        }
        tracing::info!("programme of {name}: stopped");
    }

    /// The image, at the programme's size: the one chosen, else the source's name on a dark picture.
    async fn image(&self, ffmpeg: &str, p: &Program, sh: &Shape, name: &str) -> Vec<u8> {
        let file = p.image.as_deref().and_then(|id| crate::slates::file_of(&self.data_dir, id));
        self.picture(ffmpeg, file.as_deref(), sh, name).await
    }

    /// A picture at the programme's size: a file, else the source's name on a dark picture.
    async fn picture(&self, ffmpeg: &str, file: Option<&Path>, sh: &Shape, name: &str) -> Vec<u8> {
        let (w, h) = (sh.w, sh.h);
        let made = match file {
            Some(file) => {
                let input = vec!["-i".to_string(), file.to_string_lossy().into_owned()];
                render(ffmpeg, &input, &format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=0x0b0e16,setsar=1"), sh, true).await
            }
            None => {
                let (input, filter, files) = default_slate(&self.data_dir, name, w, h);
                let made = render(ffmpeg, &input, &filter, sh, true).await;
                for f in files {
                    let _ = std::fs::remove_file(f);
                }
                made
            }
        };
        made.unwrap_or_else(|| plain(sh, true))
    }

    /// The overlay placed on a transparent picture of the programme's size.
    async fn overlay(&self, ffmpeg: &str, p: &Program, sh: &Shape) -> Vec<u8> {
        let made = match p.overlay.as_deref().and_then(|id| crate::slates::file_of(&self.data_dir, id)) {
            Some(file) => render(ffmpeg, &["-i".to_string(), file.to_string_lossy().into_owned()], &overlay_filter(p, sh), sh, false).await,
            None => None,
        };
        made.unwrap_or_else(|| plain(sh, false))
    }
}

// ---------------------------------------------------------------- routes

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/program/{source}", get(read).put(write))
        .route("/api/program/{source}/take", post(take))
        .route("/api/program/{source}/levels", get(levels))
}

async fn read(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(source): UrlPath<String>) -> ApiResult<Json<Value>> {
    require(me.can("stream.access") && crate::groups::sees_source(&me, &source))?;
    let rec = s.recorders.get(&source).ok_or_else(|| not_found("recorder"))?;
    let programs = &s.streams.programs;
    // Each track's language and kind (as the stream says them).
    let (langs, kinds) = rec.status.lock().unwrap().media.as_ref().map(|m| {
        let at = |v: &Vec<String>, k: usize| v.get(k).cloned().unwrap_or_default();
        ((0..m.audio_tracks as usize).map(|k| at(&m.audio_langs, k)).collect::<Vec<_>>(), (0..m.audio_tracks as usize).map(|k| at(&m.audio_kinds, k)).collect::<Vec<_>>())
    }).unwrap_or_default();
    Ok(Json(json!({ "program": programs.get(&source), "tracks": langs, "kinds": kinds, "running": programs.is_running(&source), "fluidity": programs.fluidity(&source) })))
}

/// The settings (not what is on air, nor where the overlay is: CUT and AUTO say that).
async fn write(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(source): UrlPath<String>, Json(mut p): Json<Program>) -> ApiResult<Json<Value>> {
    require(me.can("stream.mixer") && crate::groups::sees_source(&me, &source))?;
    s.recorders.get(&source).ok_or_else(|| not_found("recorder"))?;
    p.normalize().map_err(bad)?;
    let programs = &s.streams.programs;
    let now = programs.get(&source);
    p.image_on = now.image_on;
    p.overlay_on = kept_on(&now, &p);
    (p.x, p.y, p.size) = (now.x, now.y, now.size);
    programs.put(&source, p.clone(), 0.0).map_err(bad)?;
    Ok(Json(json!(p)))
}

/// The programme without this picture; none: it does not have it.
fn without(p: &Program, id: &str) -> Option<Program> {
    let mut n = p.clone();
    if n.image.as_deref() == Some(id) {
        n.image = None;
    }
    if n.overlay.as_deref() == Some(id) {
        (n.overlay, n.overlay_on) = (None, false);
    }
    (n != *p).then_some(n)
}

/// The overlay stays on air only while it is the same: another one chosen (or none) is not on
/// air until its CUT or AUTO puts it there.
fn kept_on(now: &Program, next: &Program) -> bool {
    now.overlay_on && next.overlay.is_some() && next.overlay == now.overlay
}

#[derive(Deserialize)]
struct Take {
    /// The image on air (else the source).
    image: bool,
    /// The overlay: on air or not, where, how big.
    overlay: Option<OverlayAt>,
    /// The fade's length, s (CUT and an overlay moved: 0); not said: the image's AUTO.
    #[serde(default)]
    fade: Option<f64>,
}

#[derive(Deserialize)]
struct OverlayAt {
    on: bool,
    x: f64,
    y: f64,
    size: f64,
}

async fn take(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(source): UrlPath<String>, Json(t): Json<Take>) -> ApiResult<Json<Value>> {
    require(me.can("stream.mixer") && crate::groups::sees_source(&me, &source))?;
    let rec = s.recorders.get(&source).ok_or_else(|| not_found("recorder"))?;
    let programs = &s.streams.programs;
    let was = programs.get(&source);
    let mut p = was.clone();
    p.image_on = t.image;
    if let Some(o) = t.overlay {
        p.overlay_on = o.on && p.overlay.is_some();
        (p.x, p.y, p.size) = (o.x, o.y, o.size);
        p.normalize().map_err(bad)?;
    }
    if p != was {
        let secs = match t.fade {
            Some(f) if f.is_finite() => f.clamp(0.0, 5.0),
            _ => p.fade_secs,
        };
        programs.put(&source, p.clone(), secs).map_err(bad)?;
        tracing::info!("{} passes {}{} on air for {}", me.username, if t.image { "the image" } else { "the source" }, if p.overlay_on { " and the overlay" } else { "" }, rec.config().name);
    }
    Ok(Json(json!(p)))
}

#[derive(Deserialize)]
struct At {
    /// The timestamp (the source's, ms) of the frame the page shows; none: the newest measured.
    t: Option<i64>,
}

/// Each sound track's peaks, each of its channels (dB, -90: silence; none yet: none), of the frame
/// the page shows (it plays some seconds behind the source): by that frame's own timestamp.
async fn levels(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(source): UrlPath<String>, axum::extract::Query(q): axum::extract::Query<At>) -> ApiResult<Json<Value>> {
    require(me.can("stream.access") && crate::groups::sees_source(&me, &source))?;
    let rec = s.recorders.get(&source).ok_or_else(|| not_found("recorder"))?;
    let n = rec.status.lock().unwrap().media.as_ref().map_or(0, |m| m.audio_tracks as usize);
    Ok(Json(json!({ "tracks": s.streams.programs.meters.read(&source, n, q.t) })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(tracks: usize) -> Shape {
        Shape { w: 1920, h: 1080, rate: Rate { num: 25, den: 1 }, tracks, kbps: 8000 }
    }

    #[test]
    fn a_picture_deleted_leaves_the_programmes_that_had_it() {
        let p = Program { image: Some("a".into()), image_on: true, overlay: Some("b".into()), overlay_on: true, ..Default::default() };
        assert!(without(&p, "c").is_none());
        let n = without(&p, "a").unwrap();
        assert!(n.image.is_none() && n.image_on && n.overlay == p.overlay && n.overlay_on);
        let n = without(&p, "b").unwrap();
        assert!(n.overlay.is_none() && !n.overlay_on && n.image == p.image);
    }

    #[test]
    fn default_slate_is_made() {
        // FFmpeg there (a build server may lack it): the picture made, kept where SC_SLATE_PNG says.
        if std::process::Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("slate-{}", rand_key()));
        std::fs::create_dir_all(&dir).unwrap();
        for (k, name) in ["France Inter", "Assemblée nationale — séance publique"].iter().enumerate() {
            let (input, filter, files) = default_slate(&dir, name, 1920, 1080);
            let out = std::env::var("SC_SLATE_PNG").map(|p| format!("{p}-{k}.png")).unwrap_or_else(|_| dir.join("s.png").to_string_lossy().into_owned());
            let st = std::process::Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y"]).args(&input).args(["-vf", &filter, "-frames:v", "1", &out]).output().unwrap();
            assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
            for f in files {
                let _ = std::fs::remove_file(f);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_on_two_lines_at_most() {
        assert_eq!(name_lines("France Inter"), vec!["France Inter"]);
        assert_eq!(name_lines("Assemblée nationale — séance publique"), vec!["Assemblée nationale —", "séance publique"]);
        let l = name_lines("Une source au nom vraiment beaucoup trop long pour tenir");
        assert_eq!(l.len(), 2);
        assert!(l[1].ends_with('…') && l[1].chars().count() <= 23);
        assert_eq!(name_lines("Abcdefghijklmnopqrstuvwxyzabcdefghij").len(), 2);
    }

    #[test]
    fn normalized() {
        let mut p = Program { x: 3.0, y: -1.0, size: 500.0, channels: "lr".into(), ..Default::default() };
        p.normalize().unwrap();
        assert_eq!((p.x, p.y, p.size), (1.0, 0.0, 100.0));
        p.channels = "x".into();
        assert!(p.normalize().is_err());
        p.channels = "l".into();
        p.size = f64::NAN;
        assert!(p.normalize().is_err());
    }

    #[test]
    fn another_overlay_is_not_on_air() {
        let now = Program { overlay: Some("a".into()), overlay_on: true, ..Program::default() };
        assert!(kept_on(&now, &Program { overlay: Some("a".into()), ..now.clone() }));
        assert!(!kept_on(&now, &Program { overlay: Some("b".into()), ..now.clone() }));
        assert!(!kept_on(&now, &Program { overlay: None, ..now.clone() }));
        assert!(!kept_on(&Program { overlay_on: false, ..now.clone() }, &now));
    }

    #[test]
    fn overlay_places() {
        let p = Program { size: 20.0, x: 0.5, y: 0.25, ..Default::default() };
        let f = overlay_filter(&p, &shape(1));
        assert!(f.contains("scale=w=384:h=1080") && f.contains("pad=1920:1080:min(960\\,ow-iw):min(270\\,oh-ih):color=black@0"), "{f}");
    }

    #[test]
    fn plain_pictures() {
        let sh = Shape { w: 4, h: 2, rate: Rate { num: 25, den: 1 }, tracks: 0, kbps: 1 };
        assert_eq!(plain(&sh, false), [[16u8; 8], [128; 8], [0; 8]].concat());
        assert_eq!(plain(&sh, false).len(), sh.overlay_bytes());
        assert_eq!(plain(&sh, true), [128u8, 18, 128, 18].repeat(4));
        assert_eq!(plain(&sh, true).len(), sh.picture_bytes());
    }

    #[test]
    fn an_interlaced_source_makes_a_picture_a_field() {
        // 1080i50: 50 pictures a second; 1080i59.94: 59.94.
        assert_eq!(rate_of(25, 1, true), Rate { num: 50, den: 1 });
        assert_eq!(rate_of(30000, 1001, true), Rate { num: 60000, den: 1001 });
        // Progressive: its frames.
        assert_eq!(rate_of(25, 1, false), Rate { num: 25, den: 1 });
        assert_eq!(rate_of(50, 1, false), Rate { num: 50, den: 1 });
        // A 50p said interlaced: never 100.
        assert_eq!(rate_of(50, 1, true), Rate { num: 50, den: 1 });
        // Not known: 25.
        assert_eq!(rate_of(0, 0, true), Rate { num: 25, den: 1 });
        assert_eq!(rate_of(1000, 1, false), Rate { num: 25, den: 1 });
        // A source read raw in MXL: its picture there.
        let sh = shape(2).raw(&strata_mxl::Video { width: 1280, height: 720, rate: (50, 1), interlaced: false });
        assert_eq!((sh.w, sh.h, sh.rate, sh.tracks), (1280, 720, Rate { num: 50, den: 1 }, 2));
        let sh = shape(2).raw(&strata_mxl::Video { width: 1920, height: 1080, rate: (25, 1), interlaced: true });
        assert_eq!((sh.w, sh.h, sh.rate), (1920, 1080, Rate { num: 50, den: 1 }));
    }
}
