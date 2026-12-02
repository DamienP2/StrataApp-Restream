//! Streamer: the processes around a programme's mixer (`crate::mixer`). The source's decoder
//! (FFmpeg: the source's relay to raw pictures and sound, in step), the encoder (FFmpeg: what the
//! mixer makes to H.264 and AAC in MPEG-TS) and the relay the lives read. The decoder comes and
//! goes with the source; the encoder, made again only if it stops, and the lives do not.
use std::{
    net::{Ipv4Addr, UdpSocket},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{channel, RecvTimeoutError},
        Arc, Mutex,
    },
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt},
    process::Command,
    sync::watch,
};

use crate::{
    mixer::{Inputs, Sink, TRACKS},
    program::{Runner, Shape},
    recorder::{now_ms, Manager, Rec},
    ts::Seen,
};

// ---------------------------------------------------------------- the decoder

/// What the decoder takes from the source.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Picks {
    /// Its PMT read: whether it has a picture, and its tracks that send something (their number
    /// and PID: a track that sends nothing would stop the decoder from starting).
    Known { video: bool, tracks: Vec<(usize, u16)> },
    /// Not read: its first picture, and its first tracks (those it has).
    Guess(usize),
}

impl Picks {
    /// The tracks: their number, and how FFmpeg finds them.
    pub(crate) fn tracks(&self) -> Vec<(usize, String)> {
        match self {
            Picks::Known { tracks, .. } => tracks.iter().map(|&(k, pid)| (k, format!("0:i:{pid}"))).collect(),
            Picks::Guess(n) => (0..*n).map(|k| (k, format!("0:a:{k}?"))).collect(),
        }
    }
}

/// The sound of a track as the mixer takes it: 48 kHz stereo, from the moment 0, in step.
const SOUND: &str = "aresample=48000:async=1:first_pts=0,aformat=sample_fmts=flt:channel_layouts=stereo";

/// The source's decoder: deinterlaced pictures at the programme's size (its shape kept, bands
/// added) and rate, on its output; the sound of each track given, 48 kHz stereo, to its port.
/// Pictures made at an even rate from the moment 0 (`fps`: a hole filled), the sound alike
/// (`aresample`): the `k`-th picture and the `k`-th frame of sound are of the same moment, whatever
/// the source does. Its timestamps jumping (a splice, an encoder started again) by more than a
/// second: taken as going on (else the jump would be filled: a picture held for as long). It
/// reads the source as it comes; the mixer full, it waits (its output not read). A source without
/// a picture (a radio): a black one, made from its first track's sound (so in step with it).
fn decoder_args(sh: &Shape, input: &str, picks: &Picks, ports: &[u16]) -> Vec<String> {
    let (w, h) = (sh.w, sh.h);
    let rate = format!("{}/{}", sh.rate.num, sh.rate.den);
    let s = crate::util::strs;
    let mut a = s(&["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-filter_threads", "2", "-dts_delta_threshold", "1", "-threads", &crate::util::threads(4), "-thread_queue_size", "4096", "-analyzeduration", "1000000", "-probesize", "3000000", "-f", "mpegts", "-i", input]);
    let tracks = picks.tracks();
    let sound = |port: u16| s(&["-f", "f32le", "-ar", "48000", "-ac", "2", &format!("tcp://127.0.0.1:{port}")]);
    let mut rest = tracks.iter().zip(ports);
    if matches!(picks, Picks::Known { video: false, .. }) && !tracks.is_empty() {
        let ((_, first), &port) = rest.next().unwrap_or((&tracks[0], &0));
        a.extend(s(&["-filter_complex", &format!("[{first}]{SOUND},asplit[t0][w];[w]showwaves=s={w}x{h}:r={rate}:colors=black,format=yuv420p[v]"), "-map", "[v]"]));
        a.extend(s(&["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1", "-map", "[t0]"]));
        a.extend(sound(port));
    } else {
        a.extend(s(&["-map", "0:v:0", "-vf"]));
        a.push(format!("bwdif=mode=send_frame:deint=interlaced,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={rate}:start_time=0,format=yuv420p"));
        a.extend(s(&["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"]));
    }
    for ((_, spec), &port) in rest {
        a.extend(s(&["-map", spec, "-af", SOUND]));
        a.extend(sound(port));
    }
    a
}

/// The same from a source the Core encodes (an SDI input, a ST 2110 flow, an NDI source, a test
/// pattern), read as the Core has it — its raw pictures (v210) and sound (32-bit float), in MXL —
/// rather than decoded back from its encoded relay: one decoding less, and what goes on air is one
/// generation of compression closer to the source. `video`, `audio`: the pipes the capture writes;
/// each pair of channels is a track.
fn raw_decoder_args(sh: &Shape, v: &strata_mxl::Video, channels: usize, video: &std::path::Path, audio: &std::path::Path, tracks: &[(usize, u16)]) -> Vec<String> {
    let (w, h) = (sh.w, sh.h);
    let rate = format!("{}/{}", sh.rate.num, sh.rate.den);
    let s = crate::util::strs;
    let mut a = s(&["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-filter_threads", "2"]);
    // Raw inputs whose format is given: nothing to probe (see `core_in::encoder_args`).
    a.extend(s(&["-probesize", "32", "-analyzeduration", "0", "-thread_queue_size", "64", "-f", "v210", "-video_size", &format!("{}x{}", v.width, v.height), "-framerate", &format!("{}/{}", v.rate.0, v.rate.1.max(1)), "-i", &video.to_string_lossy()]));
    let n = channels.max(1);
    a.extend(s(&["-probesize", "32", "-analyzeduration", "0", "-thread_queue_size", "1024", "-f", "f32le", "-ar", "48000", "-ac", &n.to_string(), "-i", &audio.to_string_lossy()]));
    // Raw pictures carry no field order: said, so that only interlaced sources are deinterlaced.
    let field = if v.interlaced { "setfield=tff," } else { "" };
    a.extend(s(&["-map", "0:v:0", "-vf"]));
    a.push(format!("{field}bwdif=mode=send_frame:deint=interlaced,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={rate}:start_time=0,format=yuv420p"));
    a.extend(s(&["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"]));
    for &(k, port) in tracks {
        let pick = if n >= 2 { format!("pan=stereo|c0=c{}|c1=c{},", 2 * k, 2 * k + 1) } else { String::new() };
        a.extend(s(&["-map", "1:a", "-af", &format!("{pick}{SOUND}"), "-f", "f32le", "-ar", "48000", "-ac", "2", &format!("tcp://127.0.0.1:{port}")]));
    }
    a
}

/// The source as the Core has it in MXL, when the Core encodes it (its relay's tracks are then its
/// pairs of channels, in order): opened for the programme's decoder. None: read from its relay.
async fn open_raw(rec: &Arc<Rec>) -> Option<crate::recorder::core_in::Recording> {
    let cfg = rec.config();
    if cfg.protocol != crate::recorder::Protocol::Core {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        if !crate::core::core().encodes(cfg.url.trim()) {
            return None;
        }
        crate::recorder::core_in::open(&cfg).ok()
    })
    .await
    .ok()
    .flatten()
}

/// The source's decoder, while the programme is wanted: started when the source comes, again when
/// it stops (the source lost). All the source's tracks that send something in it: one that stops
/// is silence (it holds nothing back).
pub async fn decode(recorders: Arc<Manager>, source: String, sh: Shape, inputs: Arc<Inputs>, watch: Arc<Watch>, r: Arc<Runner>, mut stop: watch::Receiver<bool>) {
    let mut said = String::new();
    loop {
        if *stop.borrow() {
            return;
        }
        r.at_stage("waiting for the source");
        if let Some(rec) = recorders.get(&source).filter(|r| r.flowing()) {
            r.at_stage("reading the source's tracks");
            let picks = wait_picks(&watch, &rec, sh.tracks).await;
            r.at_stage("the decoder reads the source");
            tracing::debug!("programme of {}: the decoder starts with {picks:?}", rec.config().name);
            let Some(why) = decode_once(&recorders.ffmpeg, recorders.data_dir(), &rec, &sh, &picks, &inputs, &mut stop).await else { return };
            // Its port taken meanwhile by another: again at once, nothing to say.
            if why.contains("bind failed") {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            // Said once (a source that comes and goes would fill the journal); to the lives too.
            if why != said {
                tracing::warn!("programme of {}: the decoder stopped: {why}", rec.config().name);
                *r.failed.lock().unwrap() = format!("the decoder stopped: {why}");
                said = why;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = stop.changed() => {}
        }
    }
}

/// What to take from a source: what it has (its PMT, a moment to read it; else its first picture
/// and `guess` tracks). A source in segments sends nothing between two: its tracks heard in a
/// longer while.
pub(crate) async fn wait_picks(watch: &Watch, rec: &Rec, guess: usize) -> Picks {
    let (window, tries) = if in_segments(rec) { (30_000, 120) } else { (2_000, 30) };
    let mut picks = Picks::Guess(guess.min(TRACKS));
    for _ in 0..tries {
        if let Some(p) = watch.picks(window) {
            let all = matches!(&p, Picks::Known { tracks, .. } if tracks.len() == watch.count());
            picks = p;
            if all {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    picks
}

/// A source that comes a segment at a time (HLS, the web): nothing between two segments.
pub fn in_segments(rec: &Rec) -> bool {
    matches!(rec.config().protocol, crate::recorder::Protocol::Web)
}

/// One run of the decoder: until it ends (why), or the programme stops (none).
async fn decode_once(ffmpeg: &str, data_dir: &std::path::Path, rec: &Arc<Rec>, sh: &Shape, picks: &Picks, inputs: &Arc<Inputs>, stop: &mut watch::Receiver<bool>) -> Option<String> {
    let mut listeners = Vec::new();
    for (k, _) in picks.tracks() {
        match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(l) => listeners.push((k, l)),
            Err(e) => return Some(e.to_string()),
        }
    }
    let ports: Vec<u16> = listeners.iter().map(|(_, l)| l.local_addr().map(|a| a.port()).unwrap_or(0)).collect();
    // A source the Core encodes: its raw pictures and sound, as the Core has them (nothing decoded).
    let mut capture: Option<Arc<AtomicBool>> = None;
    let mut _untap = None;
    let mut cmd = Command::new(ffmpeg);
    let raw = match open_raw(rec).await {
        Some(r) => {
            let name = format!("prog-{}", rec.id);
            match (crate::recorder::core_in::fifo(data_dir, &name, "v210"), crate::recorder::core_in::fifo(data_dir, &name, "f32")) {
                (Ok(v), Ok(a)) => Some((r, v, a)),
                _ => None,
            }
        }
        None => None,
    };
    match raw {
        Some((r, video, audio)) => {
            // Its pairs of channels are the tracks, in the relay's order.
            let pairs = (r.channels / 2).max(1);
            let tracks: Vec<(usize, u16)> = picks.tracks().iter().map(|t| t.0).zip(ports.iter().copied()).filter(|t| t.0 < pairs).collect();
            cmd.args(raw_decoder_args(sh, &r.video, r.channels, &video, &audio, &tracks));
            let done = Arc::new(AtomicBool::new(false));
            capture = Some(done.clone());
            let name = rec.config().name;
            let spawned = std::thread::Builder::new().name("programme-capture".into()).spawn(move || {
                if let crate::recorder::core_in::End::Failed(e) = crate::recorder::core_in::pump(r, video, audio, done) {
                    tracing::debug!("programme of {name}: its capture ended: {e}");
                }
            });
            if let Err(e) = spawned {
                return Some(format!("cannot start the capture: {e}"));
            }
        }
        None => {
            let port = match free_udp() {
                Ok(p) => p,
                Err(e) => return Some(e),
            };
            // A while without anything (5 s; a source in segments: 30 s): it ends (the source lost),
            // started again when it comes back. What comes ahead waits in its buffer, compressed: a
            // source in segments, its first ones at once and the delay (10 s), some 40 s of it.
            let segments = in_segments(rec);
            let wait = if segments { 30_000_000 } else { 5_000_000 };
            let bps = rec.status.lock().unwrap().bitrate;
            let fifo = if segments { (bps * 40 / 8 / 188).clamp(250_000, 2_000_000) } else { 250_000 };
            let input = format!("udp://127.0.0.1:{port}?fifo_size={fifo}&overrun_nonfatal=1&buffer_size=16777216&timeout={wait}");
            let key = rand_key();
            rec.taps.lock().unwrap().push((key, port));
            _untap = Some(Untap(rec.clone(), key));
            cmd.args(decoder_args(sh, &input, picks, &ports));
        }
    }
    // The capture stops with this run, however it ends.
    let _capture = capture.map(Ends);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Some(format!("cannot start {ffmpeg}: {e}")),
    };
    crate::procs::tag(child.id(), format!("streamer:{}", rec.id), "Programme decoding");
    inputs.restart();
    let last = last_words(&mut child);
    // Its pictures, and each track's sound: read as they come.
    let mut readers = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let (inputs, size) = (inputs.clone(), sh.frame_bytes() * 3 / 5);
        readers.push(tokio::spawn(async move {
            loop {
                // The mixer full: the decoder waits (all of it: the sound stays in step).
                while inputs.full() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let mut f = vec![0u8; size];
                if out.read_exact(&mut f).await.is_err() {
                    return;
                }
                inputs.picture(f);
            }
        }));
    }
    for (k, l) in listeners {
        let inputs = inputs.clone();
        readers.push(tokio::spawn(async move {
            let Ok(Ok((mut s, _))) = tokio::time::timeout(Duration::from_secs(20), l.accept()).await else { return };
            let mut buf = vec![0u8; 3840];
            while s.read_exact(&mut buf).await.is_ok() {
                inputs.sound(k, &buf.as_chunks::<4>().0.iter().map(|x| f32::from_le_bytes(*x)).collect::<Vec<_>>());
            }
        }));
    }
    let end = tokio::select! {
        status = child.wait() => Some(last.lock().unwrap().last().cloned().unwrap_or_else(|| format!("{status:?}"))),
        _ = stop.changed() => None,
    };
    let _ = child.kill().await;
    readers.iter().for_each(|t| t.abort());
    end
}

/// The source's relay, read to know how many sound tracks it has.
pub struct Watch {
    pub port: u16,
    seen: Arc<Mutex<Seen>>,
    done: Arc<AtomicBool>,
}

impl Watch {
    pub fn open() -> Result<Watch, String> {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        let port = sock.local_addr().map_err(|e| e.to_string())?.port();
        let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
        let (seen, done) = (Arc::new(Mutex::new(Seen::default())), Arc::new(AtomicBool::new(false)));
        let (seen2, done2) = (seen.clone(), done.clone());
        std::thread::Builder::new()
            .name("program-watch".into())
            .spawn(move || {
                let mut buf = vec![0u8; 65536];
                while !done2.load(Ordering::Relaxed) {
                    let Some(n) = received(&sock, &mut buf) else { continue };
                    let now = now_ms();
                    let mut s = seen2.lock().unwrap();
                    for p in buf[..n].chunks(188) {
                        s.packet(p, now);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Watch { port, seen, done })
    }

    /// What a decoder takes, once its PMT was read: its picture, and its tracks that sent
    /// something in the last `window` ms.
    pub(crate) fn picks(&self, window: i64) -> Option<Picks> {
        let s = self.seen.lock().unwrap();
        s.known().then(|| Picks::Known { video: s.video(), tracks: s.heard(now_ms() - window).into_iter().filter(|t| t.0 < TRACKS).collect() })
    }

    /// Its sound tracks (those mixed).
    pub(crate) fn count(&self) -> usize {
        self.seen.lock().unwrap().count().min(TRACKS)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- the programme in MXL

/// The MXL flow of a source's programme: what the lives send (the Core reads it, encodes it and
/// sends it to each destination, `crate::streams`). Its sound: `<flow>/audio`, stereo.
pub fn program_flow(source: &str) -> String {
    format!("stream-out/{}-prog-{}", crate::core::app_id(), source).to_ascii_lowercase()
}

/// A frame of the mixer (YUV 4:2:0) as UYVY 4:2:2 (each chroma line used for two lines).
fn yuv420_to_uyvy(src: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
    out.resize(w * h * 2, 0);
    let (cw, ch) = (w / 2, h / 2);
    let (y, rest) = src.split_at((w * h).min(src.len()));
    let (u, v) = rest.split_at((cw * ch).min(rest.len()));
    for row in 0..h {
        let yl = &y[row * w..(row + 1) * w];
        let c = (row / 2).min(ch.saturating_sub(1)) * cw;
        let o = &mut out[row * w * 2..(row + 1) * w * 2];
        for x in 0..cw {
            o[4 * x] = u.get(c + x).copied().unwrap_or(128);
            o[4 * x + 1] = yl[2 * x];
            o[4 * x + 2] = v.get(c + x).copied().unwrap_or(128);
            o[4 * x + 3] = yl[2 * x + 1];
        }
    }
}

/// The programme written in MXL, made again if it stops, until the programme ends.
pub async fn publish(
    r: Arc<Runner>,
    sh: Shape,
    sink: Arc<Mutex<Option<Sink>>>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        let (r2, sink2, stop2) = (r.clone(), sink.clone(), stop.clone());
        let ended =
            tokio::task::spawn_blocking(move || publish_once(&r2, &sh, &sink2, &stop2)).await;
        if let Ok(Err(e)) = ended {
            tracing::warn!("programme: {e}");
            *r.failed.lock().unwrap() = e;
        }
        *sink.lock().unwrap() = None;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = stop.changed() => {}
        }
    }
}

fn publish_once(
    r: &Arc<Runner>,
    sh: &Shape,
    sink: &Arc<Mutex<Option<Sink>>>,
    stop: &watch::Receiver<bool>,
) -> Result<(), String> {
    let mxl = crate::core::mxl()
        .ok_or("MXL is not available on this server: the Core cannot send the programme")?;
    let flow = program_flow(&r.source);
    let label = format!("Restream {}", r.source);
    let video = strata_mxl::Video {
        width: sh.w,
        height: sh.h,
        rate: (sh.rate.num, sh.rate.den.max(1)),
        interlaced: false,
    };
    let mut vw = mxl.video_writer(strata_mxl::flow_id(&flow), &label, &video)?;
    let mut aw = mxl.audio_writer(strata_mxl::flow_id(&format!("{flow}/audio")), &label, 2)?;
    let (vtx, vrx) = channel::<Vec<u8>>();
    let (atx, arx) = channel::<Vec<u8>>();
    let queued = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let dead = Arc::new(AtomicBool::new(false));
    // A second waiting at most (the server busy).
    *sink.lock().unwrap() = Some(Sink {
        video: vtx,
        audio: atx,
        queued: queued.clone(),
        most: sh.rate.fps() as usize,
        dead: dead.clone(),
    });
    // Written anew: the lives read it again.
    r.epoch.fetch_add(1, Ordering::Relaxed);
    crate::procs::tag_thread(
        format!("streamer:{}", r.source),
        "Programme to the Core (MXL)",
    );
    let (w, h) = (sh.w as usize, sh.h as usize);
    let mut uyvy = Vec::new();
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let picture = match vrx.recv_timeout(Duration::from_millis(500)) {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        queued[0].fetch_sub(1, Ordering::Relaxed);
        // Its sound comes with it (the mixer sends both, a frame at a time).
        let sound = arx.recv_timeout(Duration::from_millis(500)).ok();
        if sound.is_some() {
            queued[1].fetch_sub(1, Ordering::Relaxed);
        }
        yuv420_to_uyvy(&picture, w, h, &mut uyvy);
        if let Err(e) = vw.write_uyvy(&uyvy, w * 2) {
            dead.store(true, Ordering::Relaxed);
            return Err(e);
        }
        if let Some(bytes) = sound {
            let pcm: Vec<f32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            // At the instant of its picture: the sound stays on it.
            let at = vw.last_frame_audio_index().unwrap_or_else(|| aw.now());
            if let Err(e) = aw.write_at(at, &pcm) {
                dead.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        r.last_packet.store(now_ms(), Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- helpers

/// A datagram, or none (none came in the socket's while; an error: a moment before again).
pub(crate) fn received(sock: &UdpSocket, buf: &mut [u8]) -> Option<usize> {
    match sock.recv(buf) {
        Ok(n) => Some(n),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => None,
        Err(_) => {
            std::thread::sleep(Duration::from_millis(50));
            None
        }
    }
}

/// A child's last lines on its error output (20 at most; bytes in another charset kept).
fn last_words(child: &mut tokio::process::Child) -> Arc<Mutex<Vec<String>>> {
    let last: Arc<Mutex<Vec<String>>> = Default::default();
    if let Some(err) = child.stderr.take() {
        let last = last.clone();
        tokio::spawn(async move {
            let mut err = tokio::io::BufReader::new(err);
            let mut raw = Vec::new();
            while err.read_until(b'\n', &mut raw).await.is_ok_and(|n| n > 0) {
                let mut v = last.lock().unwrap();
                v.push(String::from_utf8_lossy(&raw).trim_end().to_string());
                raw.clear();
                let n = v.len();
                if n > 20 {
                    v.drain(..n - 20);
                }
            }
        });
    }
    last
}

/// Ends the threads of a run (writing to the encoder, relaying what it makes).
pub struct Ends(pub Arc<AtomicBool>);
impl Drop for Ends {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Takes a tap off the source's relay.
pub struct Untap(pub Arc<Rec>, pub u64);
impl Drop for Untap {
    fn drop(&mut self) {
        self.0.taps.lock().unwrap().retain(|t| t.0 != self.1);
    }
}

pub(crate) fn free_udp() -> Result<u16, String> {
    crate::util::free_port(false).ok_or_else(|| "no free local port".to_string())
}

pub use crate::util::rand_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_the_core_encodes_is_read_raw() {
        let sh = Shape { w: 1920, h: 1080, rate: crate::mixer::Rate { num: 25, den: 1 }, tracks: 2, kbps: 6000 };
        let v = strata_mxl::Video { width: 1920, height: 1080, rate: (25, 1), interlaced: true };
        let a = raw_decoder_args(&sh, &v, 4, std::path::Path::new("/v"), std::path::Path::new("/a"), &[(0, 7000), (1, 7001)]).join(" ");
        // Raw pictures and sound, nothing to decode; an interlaced source said so, then deinterlaced.
        assert!(a.contains("-f v210 -video_size 1920x1080 -framerate 25/1 -i /v") && a.contains("-f f32le -ar 48000 -ac 4 -i /a"), "{a}");
        assert!(a.contains("-vf setfield=tff,bwdif=mode=send_frame:deint=interlaced,scale=1920:1080"), "{a}");
        assert!(a.contains("fps=25/1:start_time=0,format=yuv420p -f rawvideo -pix_fmt yuv420p pipe:1"), "{a}");
        // Each pair of channels a track, to its port.
        assert!(a.contains("-map 1:a -af pan=stereo|c0=c0|c1=c1,aresample=48000") && a.contains("tcp://127.0.0.1:7000"), "{a}");
        assert!(a.contains("-af pan=stereo|c0=c2|c1=c3,aresample=48000") && a.ends_with("tcp://127.0.0.1:7001"), "{a}");
        let p = strata_mxl::Video { interlaced: false, ..v };
        assert!(!raw_decoder_args(&sh, &p, 2, std::path::Path::new("/v"), std::path::Path::new("/a"), &[(0, 7000)]).join(" ").contains("setfield"));
    }
    use crate::mixer::Rate;

    #[test]
    fn decoder_and_encoder() {
        let sh = Shape { w: 1920, h: 1080, rate: Rate { num: 25, den: 1 }, tracks: 2, kbps: 8000 };
        // The tracks heard, by their PID (the first silent: left out, the others keep their number).
        let picks = Picks::Known { video: true, tracks: vec![(1, 0x102), (2, 0x103)] };
        let d = decoder_args(&sh, "udp://in", &picks, &[7001, 7002]);
        assert!(!d.contains(&"-re".to_string()) && d.contains(&"udp://in".to_string()));
        assert!(d.windows(2).any(|w| w == ["-dts_delta_threshold", "1"]));
        assert!(d.iter().any(|x| x.starts_with("bwdif") && x.contains("scale=1920:1080") && x.contains("fps=25/1:start_time=0")));
        assert!(d.windows(2).any(|w| w == ["-map", "0:i:259"]) && d.contains(&"tcp://127.0.0.1:7002".to_string()));
        assert!(d.iter().any(|x| x.starts_with("aresample=48000:async=1:first_pts=0")));
        // Not read: the first ones, as they come.
        let d = decoder_args(&sh, "udp://in", &Picks::Guess(2), &[7001, 7002]);
        assert!(d.windows(2).any(|w| w == ["-map", "0:a:1?"]) && d.windows(2).any(|w| w == ["-map", "0:v:0"]));
        // A radio: a black picture from its first track's sound, at 29.97.
        let radio = Shape {
            rate: Rate {
                num: 30000,
                den: 1001,
            },
            ..sh
        };
        let d = decoder_args(
            &radio,
            "udp://in",
            &Picks::Known {
                video: false,
                tracks: vec![(0, 0x101)],
            },
            &[7001],
        );
        assert!(
            d.iter().any(|x| x.starts_with("[0:i:257]aresample")
                && x.contains("showwaves=s=1920x1080:r=30000/1001")),
            "{d:?}"
        );
        assert!(
            !d.iter().any(|x| x == "0:v:0")
                && d.contains(&"[t0]".to_string())
                && d.contains(&"tcp://127.0.0.1:7001".to_string())
        );
        assert_eq!(
            program_flow("AbC123"),
            format!("stream-out/{}-prog-abc123", crate::core::app_id())
        );
        let _ = &radio;
        // The mixer's 4:2:0 as UYVY: each chroma line for two lines.
        let (w, h) = (4usize, 2usize);
        let frame: Vec<u8> = vec![10, 11, 12, 13, 20, 21, 22, 23, 100, 101, 200, 201];
        let mut out = Vec::new();
        yuv420_to_uyvy(&frame, w, h, &mut out);
        assert_eq!(
            out,
            vec![100, 10, 200, 11, 101, 12, 201, 13, 100, 20, 200, 21, 101, 22, 201, 23]
        );
    }
}
