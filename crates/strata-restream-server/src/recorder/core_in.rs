//! A source of the Core (`Protocol::Core`, `url`: its key in `/api/sources`).
//!
//! A network stream the Core receives and gives back as it was sent (its relay, MPEG-TS on
//! `udp://127.0.0.1:<port>`) is recorded as it is: nothing decoded, nothing encoded again (see
//! `run.rs`). Any other source (an SDI input, a ST 2110 flow, an NDI source, a network stream
//! without relay, a flow written by another app) is read in MXL — its pictures (v210) and its
//! sound (32-bit float, 48 kHz) — and encoded here as a card's input was: the pictures and the
//! sound go to an FFmpeg, whose MPEG-TS the recorder reads.
//!
//! The pictures are read one by one, in order, a few behind the Core's writer, each with the sound
//! of its own instant (the Core puts a picture's sound at the instant of its grain): the encoder
//! counts time in pictures and samples, so the sound stays on its picture whatever happens. A
//! picture lost (the reader late) is the one before, repeated, with its own sound; a source that
//! stops writing is its last picture, silent, then given up after 10 s (the recorder starts again).
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use strata_mxl::{AudioReader, Mxl, Uuid, Video, VideoReader};

use super::RecorderConfig;
use crate::core::{core, flow_of, mxl, Source};

pub const DEFAULT_BITRATE: f64 = 25.0;
pub const BITRATES: std::ops::RangeInclusive<f64> = 5.0..=200.0;
/// Pictures behind the Core's writer: never one not yet written (its sound is put just after it).
const LAG_FRAMES: u64 = 3;
/// Sound channels recorded at most (by stereo pairs).
const MAX_CHANNELS: usize = 16;

pub fn validate(c: &RecorderConfig) -> Result<(), String> {
    if c.url.trim().is_empty() {
        return Err("choose the source of the core".into());
    }
    if !BITRATES.contains(&c.bitrate) {
        return Err("the recording bitrate is 5 to 200 mb/s".into());
    }
    Ok(())
}

/// A named pipe of a recorder's capture (`<data>/capture/<id>.<ext>`, made anew).
pub fn fifo(data_dir: &Path, id: &str, ext: &str) -> std::io::Result<PathBuf> {
    let dir = data_dir.join("capture");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.{ext}"));
    let _ = std::fs::remove_file(&path);
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(std::io::Error::other)?;
    // SAFETY: a valid C string; mkfifo only creates the file.
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(path)
}

/// Removes a recorder's capture pipes.
pub fn remove_fifos(data_dir: &Path, id: &str) {
    for ext in ["ts", "v210", "f32"] {
        let _ = std::fs::remove_file(data_dir.join("capture").join(format!("{id}.{ext}")));
    }
}

/// A format's name ("1080i50", "720p5994", "pal"…), from its size, scan and frame rate (frames
/// per second).
pub fn mode_of(width: u32, height: u32, interlaced: bool, num: u32, den: u32) -> String {
    if den == 0 || num == 0 {
        return String::new();
    }
    let fps = num as f64 / den as f64;
    // Interlaced formats count fields (1080i50: 25 frames, 50 fields).
    let rate = if interlaced { fps * 2.0 } else { fps };
    let r = if (rate - rate.round()).abs() < 0.01 {
        format!("{}", rate.round() as u32)
    } else {
        format!("{}", (rate * 100.0).round() as u32)
    };
    match (width, height) {
        (_, 576) => if interlaced { "pal" } else { "pal-p" }.to_string(),
        (_, 486 | 480) => if interlaced { "ntsc" } else { "ntsc-p" }.to_string(),
        _ => format!("{height}{}{r}", if interlaced { 'i' } else { 'p' }),
    }
}

/// How a capture ended.
#[derive(Debug, PartialEq)]
pub enum End {
    Stopped,
    /// The source's format changed (the new one): the recording starts again in it.
    FormatChanged(String),
    Failed(String),
}

/// Opens a named pipe for writing without blocking forever: the reader (FFmpeg) opens it in a
/// moment, or the capture is over.
fn open_writer(path: &Path, stop: &AtomicBool) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => {
                use std::os::fd::AsRawFd;
                // Blocking writes from now on: the encoder sets the pace.
                // SAFETY: a valid descriptor; only its status flags change.
                unsafe {
                    let fd = f.as_raw_fd();
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
                }
                return Some(f);
            }
            Err(_)
                if !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(20) =>
            {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(_) => return None,
        }
    }
}

/// A thread writing what it receives into a named pipe (until the channel closes or the pipe
/// breaks: the encoder stopped).
fn writer(
    path: PathBuf,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        use std::io::Write;
        let Some(mut f) = open_writer(&path, &stop) else {
            broken.store(true, Ordering::Relaxed);
            return;
        };
        for buf in rx {
            if f.write_all(&buf).is_err() {
                broken.store(true, Ordering::Relaxed);
                return;
            }
        }
    });
}

/// A source of the Core opened for a recording, in the format it has.
pub struct Recording {
    pub source: Source,
    pub video: Video,
    /// The sound channels recorded (2, silent, for a source without sound).
    pub channels: usize,
    pub silent: bool,
    mxl: Arc<Mxl>,
    vid: Uuid,
    aids: Vec<Uuid>,
    vreader: VideoReader,
    areaders: Vec<Option<AudioReader>>,
}

impl Recording {
    /// "1080i50", "720p50"…
    pub fn format(&self) -> String {
        mode_of(
            self.video.width,
            self.video.height,
            self.video.interlaced,
            self.video.rate.0,
            self.video.rate.1,
        )
    }
}

/// The source's key (`url`), and its network stream's relay when the Core gives one and no other
/// program receives it: recorded as it was sent.
pub fn relay_of(c: &RecorderConfig) -> Option<String> {
    let relay = core().relay_of(c.url.trim())?;
    // Served over TCP (Core 0.5.30 on): every app gets its own copy.
    if relay.starts_with("tcp://") {
        return Some(relay);
    }
    // Over UDP (an older Core), a relay is received by one program only: another app (or another
    // recorder of this source) has it already, the source is read in MXL instead.
    let port: u16 = relay.rsplit(':').next()?.trim_end_matches('/').parse().ok()?;
    match std::net::UdpSocket::bind(("127.0.0.1", port)) {
        Ok(_) => Some(relay),
        Err(_) => {
            tracing::info!(
                "{}: the Core's relay of this stream is received by another program, read in MXL",
                c.name
            );
            None
        }
    }
}

/// Finds the source in the Core and waits for its picture (8 s; a source received on demand,
/// NDI, is asked for first).
pub fn open(c: &RecorderConfig) -> Result<Recording, String> {
    let key = c.url.trim();
    let source = core().source(key)?;
    if source.on_demand {
        // Asking for its state keeps it received by the Core.
        let _ = core().status(key);
    }
    let mxl = mxl().ok_or("core: MXL is not available on this server")?;
    let vid = flow_of(
        source
            .video
            .as_deref()
            .ok_or("core: this source has no picture")?,
    );
    let aids: Vec<Uuid> = source.audio.iter().map(|a| flow_of(a)).collect();
    let start = Instant::now();
    let vreader = loop {
        if mxl.is_active(vid) {
            if let Ok(r) = mxl.video_reader(vid) {
                if r.head().is_some() {
                    break r;
                }
            }
        }
        if start.elapsed() > Duration::from_secs(8) {
            return Err("core: nothing received from this source".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let areaders: Vec<Option<AudioReader>> = aids
        .iter()
        .map(|id| {
            mxl.is_active(*id)
                .then(|| mxl.audio_reader(*id).ok())
                .flatten()
        })
        .collect();
    let total: usize = areaders.iter().flatten().map(|r| r.channels).sum();
    let silent = total == 0;
    let channels = if silent { 2 } else { total.min(MAX_CHANNELS) };
    Ok(Recording {
        source,
        video: vreader.video,
        channels,
        silent,
        mxl,
        vid,
        aids,
        vreader,
        areaders,
    })
}

/// FFmpeg's command line (without the program) encoding a source: the pictures (`video`, v210)
/// and the sound (`audio`, 32-bit float) into an MPEG-TS written in `out`.
pub fn encoder_args(
    c: &RecorderConfig,
    v: &Video,
    channels: usize,
    video: &Path,
    audio: &Path,
    out: &Path,
) -> Vec<String> {
    let s = crate::util::strs;
    let kbps = (c.bitrate * 1000.0).round() as u32;
    let mut a = s(&[
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-loglevel",
        "warning",
    ]);
    // Raw inputs whose format is given: nothing to probe. Else FFmpeg reads megabytes of
    // sound before starting, while the picture waits: the pump (a picture and its sound
    // together) and FFmpeg would wait for each other (1080p50: every time).
    a.extend(s(&[
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-thread_queue_size",
        "64",
        "-f",
        "v210",
        "-video_size",
        &format!("{}x{}", v.width, v.height),
        "-framerate",
        &format!("{}/{}", v.rate.0, v.rate.1.max(1)),
        "-i",
        &video.to_string_lossy(),
    ]));
    let n = channels.max(1) as u32;
    a.extend(s(&[
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-thread_queue_size",
        "1024",
        "-f",
        "f32le",
        "-ar",
        "48000",
        "-ac",
        &n.to_string(),
        "-i",
        &audio.to_string_lossy(),
    ]));
    // Picture: 4:2:0 H.264; interlacing kept (the first field is the top one).
    let vf = if v.interlaced {
        "setfield=tff,format=yuv420p"
    } else {
        "format=yuv420p"
    };
    let gop = ((v.rate.0 as f64 / v.rate.1.max(1) as f64).round() as u32).clamp(1, 120);
    a.extend(s(&[
        "-filter_threads",
        "1",
        "-map",
        "0:v",
        "-vf",
        vf,
        "-c:v",
        "libx264",
        "-threads",
        &crate::util::encode_threads(),
        "-preset",
        "superfast",
    ]));
    a.extend(super::rate_args(kbps, c.cbr));
    a.extend(s(&["-g", &gop.to_string()]));
    if v.interlaced {
        a.extend(s(&["-flags", "+ildct+ilme", "-top", "1"]));
    }
    // Sound: each stereo pair a track of its own; a single channel, one track.
    if n >= 2 {
        let graph: Vec<String> = (0..n / 2)
            .map(|k| format!("[1:a]pan=stereo|c0=c{}|c1=c{}[a{k}]", 2 * k, 2 * k + 1))
            .collect();
        a.extend(s(&["-filter_complex", &graph.join(";")]));
        for k in 0..n / 2 {
            a.extend(s(&["-map", &format!("[a{k}]")]));
        }
    } else {
        a.extend(s(&["-map", "1:a"]));
    }
    a.extend(s(&["-c:a", "aac", "-b:a", "192k", "-ar", "48000"]));
    a.extend(super::muxrate_args(kbps, 192 * (n / 2).max(1), c.cbr));
    a.extend(s(&[
        "-f",
        "mpegts",
        "-muxdelay",
        "0",
        "-y",
        &out.to_string_lossy(),
    ]));
    a
}

/// A black v210 picture.
fn black(v: &Video) -> Vec<u8> {
    let stride = strata_mxl::v210_stride(v.width);
    let uyvy: Vec<u8> = (0..v.width as usize * 2)
        .map(|i| if i % 2 == 0 { 128 } else { 16 })
        .collect();
    let mut line = vec![0u8; stride];
    strata_mxl::uyvy_to_v210(&uyvy, &mut line, v.width as usize);
    line.repeat(v.height as usize)
}

/// Keeps a source received on demand (NDI, AES67) asked for, every 10 s, until `stop`.
fn keep_asking(key: String, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            for _ in 0..50 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let _ = core().status(&key);
        }
    });
}

/// Moves the source's pictures and sound into the encoder's pipes until `stop`, the encoder
/// stops, the source is gone or its format changes.
pub fn pump(mut r: Recording, video: PathBuf, audio: PathBuf, stop: Arc<AtomicBool>) -> End {
    let broken = Arc::new(AtomicBool::new(false));
    let (vtx, vrx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);
    let (atx, arx) = std::sync::mpsc::sync_channel::<Vec<u8>>(250);
    writer(video, vrx, stop.clone(), broken.clone());
    writer(audio, arx, stop.clone(), broken.clone());
    let asked = Arc::new(AtomicBool::new(false));
    if r.source.on_demand {
        keep_asking(r.source.key.clone(), asked.clone());
    }
    let _done = Ends(asked);
    let v = r.video;
    let per: u64 = if v.interlaced { 2 } else { 1 };
    let (gn, gd) = r.vreader.grain_rate();
    let frame = Duration::from_secs_f64(per as f64 * gd as f64 / gn.max(1) as f64);
    // The instant of a grain, in samples at 48 kHz (where the Core put its sound).
    let at = |g: u64| (g as u128 * 48_000 * gd as u128 / gn.max(1) as u128) as u64;
    let ch = r.channels;
    let mut picture = black(&v);
    let mut buf = Vec::new();
    let mut pcm = Vec::new();
    let mut next: Option<u64> = None;
    let mut last_new = Instant::now();
    // While the source writes nothing: its last picture, silent, on our clock.
    let mut held_at: Option<Instant> = None;
    let mut held_samples = 0u64;
    let mut checked = Instant::now();
    let (mut repeated, mut resynced) = (0u64, 0u64);
    // Pictures the encoder could not take in time: the next ones go in their place as many times,
    // so that the pictures stay as long as the sound. The sound always goes (the encoder reads its
    // two inputs in turn: it needs it to start, and it keeps the time).
    let mut owed = 0u64;
    let mut late = 0u64;
    let begun = Instant::now();
    // A picture and its sound to the encoder; false: it stopped.
    let give = |picture: &Vec<u8>, sound: Vec<u8>, owed: &mut u64, late: &mut u64| -> bool {
        match vtx.try_send(picture.clone()) {
            Ok(()) => {
                while *owed > 0 && vtx.try_send(picture.clone()).is_ok() {
                    *owed -= 1;
                }
            }
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                *owed += 1;
                if begun.elapsed() > Duration::from_secs(5) {
                    *late += 1;
                }
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
        }
        atx.send(sound).is_ok()
    };
    let mut last_report = Instant::now();
    let failed = || End::Failed("the encoder stopped".into());
    loop {
        if stop.load(Ordering::Relaxed) {
            return End::Stopped;
        }
        if broken.load(Ordering::Relaxed) {
            return failed();
        }
        // Twice a second: the flows recreated (another format, the source back).
        if checked.elapsed() >= Duration::from_millis(500) {
            checked = Instant::now();
            if !r.mxl.is_active(r.vid) || r.mxl.stale(r.vid, r.vreader.stamp) {
                if let Some(now) = r.mxl.video_of(r.vid) {
                    if now != v {
                        return End::FormatChanged(mode_of(
                            now.width,
                            now.height,
                            now.interlaced,
                            now.rate.0,
                            now.rate.1,
                        ));
                    }
                    if let Ok(nr) = r.mxl.video_reader(r.vid) {
                        r.vreader = nr;
                        next = None;
                    }
                }
            }
            for (i, id) in r.aids.iter().enumerate() {
                if !r.mxl.is_active(*id) {
                    r.areaders[i] = None;
                } else if r.areaders[i]
                    .as_ref()
                    .is_none_or(|a| r.mxl.stale(*id, a.stamp))
                {
                    r.areaders[i] = r.mxl.audio_reader(*id).ok();
                }
            }
            let total: usize = r.areaders.iter().flatten().map(|a| a.channels).sum();
            if r.silent && total > 0 {
                // Sound after all: the recording starts again with it.
                return End::FormatChanged(r.format());
            }
        }
        let head = r.vreader.head();
        if let Some(h) = head {
            let lead = |h: u64| h.saturating_sub(per * LAG_FRAMES) / per * per;
            match next {
                // Too far behind (the encoder was slow) or ahead of the writer (the source started
                // again): set on the writer again.
                Some(g) if g + per * 4 * LAG_FRAMES < h || g > h + per * 2 * LAG_FRAMES => {
                    next = Some(lead(h));
                    resynced += 1;
                }
                None => next = Some(lead(h)),
                _ => {}
            }
        }
        let mut sent = false;
        if let (Some(g), Some(h)) = (next, head) {
            let got = r.vreader.grain_into(g, &mut buf);
            if got || h >= g + 2 * per {
                if got {
                    std::mem::swap(&mut picture, &mut buf);
                    last_new = Instant::now();
                    held_at = None;
                } else {
                    // Lost (gone from MXL before it was read): the one before, with its own sound.
                    repeated += 1;
                }
                // Its sound: every flow side by side, from its instant to the next picture's.
                let (a0, a1) = (at(g), at(g + per));
                let n = (a1 - a0) as usize;
                let mut frame_pcm = vec![0f32; n * ch];
                let mut base = 0;
                for a in r.areaders.iter().flatten() {
                    if base >= ch {
                        break;
                    }
                    let take = a.channels.min(ch - base);
                    if a.read_at(a0, n, &mut pcm) {
                        for k in 0..n {
                            frame_pcm[k * ch + base..k * ch + base + take]
                                .copy_from_slice(&pcm[k * a.channels..k * a.channels + take]);
                        }
                    }
                    base += a.channels;
                }
                let bytes: Vec<u8> = frame_pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
                if !give(&picture, bytes, &mut owed, &mut late) {
                    return failed();
                }
                next = Some(g + per);
                sent = true;
            }
        }
        if sent {
            continue;
        }
        // Nothing new: past three pictures, the last one goes on, silent, on our clock.
        let quiet = last_new.elapsed();
        if quiet > Duration::from_secs(10) {
            return End::Failed("the source sends no more pictures".into());
        }
        if quiet > frame * 3 {
            let t0 = *held_at.get_or_insert_with(Instant::now);
            let due = (t0.elapsed().as_secs_f64() / frame.as_secs_f64()) as u64;
            if held_samples < due {
                held_samples += 1;
                let n = (at(per) as usize).max(1);
                if !give(&picture, vec![0u8; n * ch * 4], &mut owed, &mut late) {
                    return failed();
                }
                continue;
            }
        } else {
            held_samples = 0;
        }
        if last_report.elapsed() > Duration::from_secs(60) {
            last_report = Instant::now();
            if repeated + resynced + late > 0 {
                tracing::warn!(
                    "core {}: the last minute, {repeated} picture(s) lost before they were read (repeated), {late} the encoder could not take in time (repeated; the server is short of processor), {resynced} time(s) set on the Core's writer again",
                    r.source.label
                );
            }
            (repeated, resynced, late) = (0, 0, 0);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Sets the flag when dropped.
struct Ends(Arc<AtomicBool>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// A still of what a source shows (JPEG, 640 wide) and its format, for the source's form.
pub async fn preview(key: &str) -> Result<(Vec<u8>, String), String> {
    let key = key.to_string();
    tokio::task::spawn_blocking(move || {
        let source = core().source(&key)?;
        if source.on_demand {
            let _ = core().status(&key);
        }
        let mxl = mxl().ok_or("MXL is not available on this server")?;
        let vid = flow_of(
            source
                .video
                .as_deref()
                .ok_or("this source has no picture")?,
        );
        let start = Instant::now();
        loop {
            if let Ok(r) = mxl.video_reader(vid) {
                if let Some(frame) = r.latest(Duration::from_secs(2)) {
                    let v = r.video;
                    let name = mode_of(v.width, v.height, v.interlaced, v.rate.0, v.rate.1);
                    return Ok((jpeg_v210(&frame, &v, 640)?, name));
                }
            }
            if start.elapsed() > Duration::from_secs(6) {
                return Err("nothing received from this source".to_string());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A JPEG of a v210 picture (whole frame), about `width` wide (BT.709, limited range).
fn jpeg_v210(buf: &[u8], v: &Video, width: u32) -> Result<Vec<u8>, String> {
    let (w, h) = (v.width as usize, v.height as usize);
    let stride = strata_mxl::v210_stride(v.width);
    if w < 2 || h < 2 || buf.len() < stride * h {
        return Err("no picture yet".into());
    }
    let step = (w as u32).div_ceil(width.max(16)).max(1) as usize;
    let (ow, oh) = (w / step, h / step);
    let mut line = vec![0u8; w * 2];
    let mut rgb = Vec::with_capacity(ow * oh * 3);
    for oy in 0..oh {
        let y = oy * step;
        strata_mxl::v210_to_uyvy(&buf[y * stride..(y + 1) * stride], &mut line, w);
        for ox in 0..ow {
            let x = (ox * step).min((w & !1).saturating_sub(1));
            let p = (x & !1) * 2;
            let (cb, yy, cr) = (
                line[p] as f32 - 128.0,
                line[p + 1 + 2 * (x & 1)] as f32 - 16.0,
                line[p + 2] as f32 - 128.0,
            );
            let yy = 1.164 * yy;
            for c in [
                yy + 1.793 * cr,
                yy - 0.213 * cb - 0.533 * cr,
                yy + 2.112 * cb,
            ] {
                rgb.push(c.clamp(0.0, 255.0) as u8);
            }
        }
    }
    jpeg(&rgb, ow as u32, oh as u32)
}

/// RGB to JPEG with FFmpeg's mjpeg encoder (FFmpeg is there for everything else).
fn jpeg(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut child = std::process::Command::new(crate::recorder::ffmpeg_path())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-video_size",
            &format!("{w}x{h}"),
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-q:v",
            "4",
            "-f",
            "mjpeg",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("no input")?;
    let data = rgb.to_vec();
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = feeder.join();
    if out.stdout.is_empty() {
        return Err("cannot make the still".into());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(mode_of(1920, 1080, true, 25, 1), "1080i50");
        assert_eq!(mode_of(1280, 720, false, 60000, 1001), "720p5994");
        assert_eq!(mode_of(720, 576, true, 25, 1), "pal");
    }

    #[test]
    fn encoder() {
        let c = RecorderConfig {
            bitrate: 20.0,
            ..super::super::blank_config()
        };
        let v = Video {
            width: 1920,
            height: 1080,
            rate: (25, 1),
            interlaced: true,
        };
        let a =
            encoder_args(&c, &v, 4, Path::new("/v"), Path::new("/a"), Path::new("/o")).join(" ");
        assert!(
            a.contains("-f v210 -video_size 1920x1080 -framerate 25/1 -i /v"),
            "{a}"
        );
        assert!(a.contains("-f f32le -ar 48000 -ac 4 -i /a"));
        assert!(a.contains("setfield=tff") && a.contains("+ildct+ilme"));
        assert!(a.contains("[1:a]pan=stereo|c0=c0|c1=c1[a0];[1:a]pan=stereo|c0=c2|c1=c3[a1]"));
        assert!(a.ends_with("-f mpegts -muxdelay 0 -y /o"));
    }
}
