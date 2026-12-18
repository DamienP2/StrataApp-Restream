//! Streamer: the mixer of a source's programme, a frame synchronizer. On MXL's grid (the
//! programme's rate, exactly: 29.97 too) it makes a picture and its sound for every grain, at the
//! grain's instant, and writes them there, whatever comes in: the source's picture and sound as
//! the decoder gives them, the image over it by a fade, the overlay, the tracks on at their
//! level, the channels, the master, a limiter at -1 dBFS.
//!
//! Its pace is the grid's (`crate::pace`): frame N in grain N, at its time. A turn up to two
//! frames late is made at once in its own grain; later than that, the grains gone by are skipped
//! (and the source's pictures of those frames with them) rather than made in a burst: nothing is
//! ever written ahead of its instant, and no lead stays. The pictures are 4:2:2 (UYVY), as the
//! flow is: nothing goes through 4:2:0.
//!
//! The decoder gives the source as it comes, already in step and numbered: pictures at the
//! programme's rate from the moment 0, and the sound of each (picture `k` goes with the samples
//! from `at(k)` to `at(k + 1)` of each track). A frame synchronizer plays picture `k` and its sound
//! at frame `start + k` of the mixer's clock: `start` is the first picture's coming plus a steady
//! delay (1 s; a source in segments, HLS or the web: 10 s), so what comes unevenly, in bursts or a
//! little late is played evenly. A picture not there at its frame: the one before is held, with
//! its sound, and the rest is played a frame later (the source's clock a little slower than ours;
//! a lack); a source that faltered longer is played again at the delay. The source gone: its last
//! picture stays, silent (what goes out never stops). What waits is kept small: beyond, the
//! decoder waits (what comes waits before it, compressed).
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use crate::{
    pace::{Grid, Idle, Slot, System, Ticks},
    program::{Change, Program, Runner, Shape},
};

/// Sound: 48 kHz, stereo, 32-bit float.
pub const RATE: usize = 48_000;
/// Tracks of a source mixed at most.
pub const TRACKS: usize = 32;
/// What goes out never passes -1 dBFS.
const LIMIT: f32 = 0.891;
/// Frames over which the fewest waiting is looked at (a source a little quicker than our clock).
const LOOK: u32 = 250;

/// A rate of pictures: `num / den` a second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub num: u32,
    pub den: u32,
}

impl Rate {
    /// The first sample of frame `k` (from the moment 0).
    pub fn at(&self, k: i64) -> i64 {
        k * RATE as i64 * self.den as i64 / self.num.max(1) as i64
    }
    /// Frame `k`'s samples (one more now and then when a second's do not divide evenly).
    pub fn samples(&self, k: i64) -> usize {
        (self.at(k + 1) - self.at(k)) as usize
    }
    /// When frame `k` begins, from the moment 0.
    pub fn time(&self, k: u64) -> Duration {
        Duration::from_nanos((k as u128 * 1_000_000_000 * self.den as u128 / self.num.max(1) as u128) as u64)
    }
    /// Pictures a second, rounded.
    pub fn fps(&self) -> u32 {
        ((self.num as f64 / self.den.max(1) as f64).round() as u32).max(1)
    }
}

/// What the decoder gives, and when each is played.
pub struct Inputs {
    rate: Rate,
    /// Frames between a picture's coming and its playing.
    delay: usize,
    /// Pictures waiting at most: beyond, the decoder waits for room.
    most: usize,
    q: Mutex<Queues>,
    /// Pictures given by the decoder (all its runs).
    came: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct Queues {
    pictures: VecDeque<Vec<u8>>,
    /// The number of the first picture waiting (from the decoder's start).
    first: i64,
    /// Each track's samples (interleaved stereo), and the number of the first waiting.
    sound: Vec<VecDeque<f32>>,
    sound_first: Vec<i64>,
    /// The mixer's frame at which picture 0 is played (none: not yet known).
    start: Option<i64>,
    /// Frames held in a row (the source late).
    held: usize,
    /// The fewest pictures waiting these last frames, and the frames left to look.
    fewest: usize,
    look: u32,
    /// The last frame's sound, held with its picture.
    last_sound: Vec<Vec<f32>>,
}

/// What the synchronizer gives for a frame.
#[derive(Debug, PartialEq)]
enum Frame {
    /// The source's picture of this frame (its sound given).
    Picture(Vec<u8>),
    /// None in time: the last one held.
    Held,
    /// None to play yet (the delay filling).
    Waiting,
}

impl Inputs {
    /// `delay`: seconds between a picture's coming and its playing.
    pub fn new(rate: Rate, delay: u32) -> Inputs {
        let fps = rate.fps() as usize;
        let q = Queues {
            sound: vec![VecDeque::new(); TRACKS],
            sound_first: vec![0; TRACKS],
            last_sound: vec![Vec::new(); TRACKS],
            fewest: usize::MAX,
            look: LOOK,
            ..Default::default()
        };
        Inputs { rate, delay: fps * delay as usize, most: 2 * fps, q: Mutex::new(q), came: Default::default() }
    }

    /// The next picture (UYVY 4:2:2 at the programme's size).
    pub fn picture(&self, f: Vec<u8>) {
        self.q.lock().unwrap().pictures.push_back(f);
        self.came.fetch_add(1, Ordering::Relaxed);
    }

    /// Pictures given by the decoder so far.
    pub fn came(&self) -> u64 {
        self.came.load(Ordering::Relaxed)
    }

    /// Enough pictures wait: the decoder waits for room (what comes waits before it, compressed).
    pub fn full(&self) -> bool {
        self.q.lock().unwrap().pictures.len() >= self.most
    }

    /// Pictures waiting to be played.
    pub fn waiting(&self) -> usize {
        self.q.lock().unwrap().pictures.len()
    }

    /// The next sound of a track (interleaved stereo).
    pub fn sound(&self, track: usize, samples: &[f32]) {
        let most = (self.most + self.delay) * (self.rate.samples(0) + 1) * 2;
        let mut q = self.q.lock().unwrap();
        let Some(s) = q.sound.get_mut(track) else { return };
        s.extend(samples);
        // Sound without pictures to play it with: the oldest dropped.
        let over = s.len().saturating_sub(most) / 2;
        s.drain(..over * 2);
        q.sound_first[track] += over as i64;
    }

    /// The decoder starts again: its numbers start again (what waits is dropped, the delay fills).
    pub fn restart(&self) {
        let mut q = self.q.lock().unwrap();
        q.pictures.clear();
        q.first = 0;
        q.sound.iter_mut().for_each(VecDeque::clear);
        q.sound_first.iter_mut().for_each(|f| *f = 0);
        q.start = None;
    }

    /// Frame `tick` of the mixer's clock: its picture, and each track's sound into `sound`
    /// (`samples` each: those of the frame's grain).
    fn frame(&self, tick: u64, samples: usize, sound: &mut [Vec<f32>]) -> Frame {
        let tick = tick as i64;
        let len = samples * 2;
        for s in sound.iter_mut() {
            s.clear();
            s.resize(len, 0.0);
        }
        let mut q = self.q.lock().unwrap();
        // The first picture of a run, or the first after a long lack: played after the delay.
        if q.start.is_none() {
            if q.pictures.is_empty() {
                return Frame::Waiting;
            }
            q.start = Some(tick + self.delay as i64 - q.first);
            q.held = 0;
            q.fewest = usize::MAX;
            q.look = LOOK;
        }
        let start = q.start.unwrap_or(0);
        let k = tick - start;
        if k < q.first {
            return Frame::Waiting;
        }
        // Older ones (played late, or one dropped): dropped.
        while q.first < k && q.pictures.pop_front().is_some() {
            q.first += 1;
        }
        if q.first == k {
            if let Some(f) = q.pictures.pop_front() {
                q.first += 1;
                q.held = 0;
                let (from, want) = (self.rate.at(k), self.rate.samples(k) * 2);
                for (t, out) in sound.iter_mut().enumerate() {
                    // Its samples: those before them dropped, those not come yet silence.
                    let before = (from - q.sound_first[t]).clamp(0, q.sound[t].len() as i64 / 2);
                    q.sound[t].drain(..before as usize * 2);
                    q.sound_first[t] += before;
                    let have = if q.sound_first[t] == from { q.sound[t].len().min(want) } else { 0 };
                    let mine: Vec<f32> = q.sound[t].drain(..have).collect();
                    q.sound_first[t] += (have / 2) as i64;
                    // The frame may have a sample more than the picture (or less): its last one
                    // again (or left).
                    if have == want {
                        for (i, o) in out.iter_mut().enumerate() {
                            *o = mine.get(i).or_else(|| i.checked_sub(2).and_then(|j| mine.get(j))).copied().unwrap_or(0.0);
                        }
                    } else {
                        for (o, x) in out.iter_mut().zip(&mine) {
                            *o = *x;
                        }
                    }
                    q.last_sound[t].clone_from(out);
                }
                // A source a little quicker than our clock: more and more wait. When even the
                // fewest of a while is half a second over the delay, one is dropped.
                q.fewest = q.fewest.min(q.pictures.len());
                q.look -= 1;
                if q.look == 0 {
                    if q.fewest > self.delay + self.most / 4 {
                        q.start = Some(start - 1);
                    }
                    q.fewest = usize::MAX;
                    q.look = LOOK;
                }
                return Frame::Picture(f);
            }
        }
        // Not there in time: the one before held, with its sound (once: then silence), and the
        // rest played a frame later. Held longer than the delay: played again at the delay.
        q.held += 1;
        q.start = Some(start + 1);
        if q.held == 1 {
            for (t, out) in sound.iter_mut().enumerate() {
                for (o, x) in out.iter_mut().zip(&q.last_sound[t]) {
                    *o = *x;
                }
            }
        }
        if q.held > self.delay.max(1) {
            q.start = None;
        }
        Frame::Held
    }
}

/// The pictures put over the source, at the programme's size.
pub struct Pics {
    /// The image (UYVY 4:2:2, opaque).
    pub image: Arc<Vec<u8>>,
    /// The overlay (YUVA 4:2:2, planar).
    pub overlay: Arc<Vec<u8>>,
    /// The overlay as it was before it moved (or changed): the new one comes over it by a fade.
    pub overlay_was: Arc<Vec<u8>>,
}

/// The programme's flows in MXL (its picture, its sound).
pub struct Writers {
    pub video: strata_mxl::VideoWriter,
    pub audio: strata_mxl::AudioWriter,
}

impl Writers {
    /// A frame (UYVY) in the grain `at`, its sound at the grain's instant (it stays on it).
    /// False: not written (it would have been ahead of its instant).
    fn write(&mut self, picture: &[u8], stride: usize, sound: &[f32], at: u64) -> Result<bool, String> {
        if !self.video.write_uyvy_at(picture, stride, at)? {
            return Ok(false);
        }
        let start = self.video.last_frame_audio_index().unwrap_or_else(|| self.audio.now());
        self.audio.write_at(start, sound)?;
        Ok(true)
    }
}

/// Where the mixer writes: the programme's flows, opened by `engine::publish` and taken by the
/// mixer, which writes them itself (nothing waits between the mixing and the writing). A write
/// that fails: the flows are given up, and opened again.
#[derive(Default)]
pub struct Outlet {
    offered: Mutex<Option<Writers>>,
    /// The mixer has flows to write.
    held: AtomicBool,
}

impl Outlet {
    /// Flows are to be opened (the mixer has none, none waits for it).
    pub fn wanted(&self) -> bool {
        !self.held.load(Ordering::Relaxed) && self.offered.lock().unwrap().is_none()
    }

    pub fn offer(&self, w: Writers) {
        *self.offered.lock().unwrap() = Some(w);
    }

    fn take(&self) -> Option<Writers> {
        let w = self.offered.lock().unwrap().take();
        if w.is_some() {
            self.held.store(true, Ordering::Relaxed);
        }
        w
    }

    fn lost(&self) {
        self.held.store(false, Ordering::Relaxed);
    }
}

/// A value going from one to another in some time.
#[derive(Clone, Copy)]
struct Ramp {
    from: f64,
    to: f64,
    start: Instant,
    secs: f64,
}

impl Ramp {
    fn at(v: f64) -> Ramp {
        Ramp { from: v, to: v, start: Instant::now(), secs: 0.0 }
    }
    fn value(&self, now: Instant) -> f64 {
        if self.secs <= 0.0 {
            return self.to;
        }
        let x = (now.duration_since(self.start).as_secs_f64() / self.secs).min(1.0);
        self.from + (self.to - self.from) * x
    }
    fn go(&mut self, to: f64, secs: f64, now: Instant) {
        *self = Ramp { from: self.value(now), to, start: now, secs };
    }
}

/// What went wrong in the last minute, said in the journal.
#[derive(Default, Clone, Copy, PartialEq)]
struct Stats {
    /// Frames the source's picture was held (none waiting).
    held: u64,
    /// Frames not made (the mixer more than two frames late: their grains skipped).
    skipped: u64,
    /// Frames whose turn began more than a frame late.
    late: u64,
}

/// What the flows and the pace that are gone counted (a flow opened again counts from zero).
#[derive(Default)]
struct Gone {
    skipped: u64,
    holes: u64,
    dropped: u64,
}

/// The mixer: runs until `done`, one frame at a time.
pub struct Mixer {
    pub shape: Shape,
    pub program: Program,
    pub inputs: Arc<Inputs>,
    pub pics: Arc<Mutex<Pics>>,
    pub changes: Receiver<Change>,
    /// The programme's flows in MXL.
    pub outlet: Arc<Outlet>,
    pub done: Arc<AtomicBool>,
    /// The programme it makes (its source, what is said and counted of it).
    pub runner: Arc<Runner>,
}

impl Mixer {
    pub fn spawn(self) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("program-mixer".into())
            .spawn(move || {
                crate::procs::tag_thread(format!("streamer:{}", self.runner.source), "Mixing, to the Core (MXL)");
                // It waits for each grain's instant and writes: a pacing thread.
                crate::rt::realtime();
                self.run()
            })
            .map(|_| ())
    }

    fn run(mut self) {
        let sh = self.shape;
        let grid = Grid::new(sh.rate.num, sh.rate.den);
        let period = sh.rate.time(1);
        let (size, stride) = (sh.picture_bytes(), sh.w as usize * 2);
        let mut last: Vec<u8> = crate::program::plain(&sh, true);
        let mut out: Vec<u8> = Vec::new();
        let mut ever = false;
        let mut image = Ramp::at(if self.program.image_on { 1.0 } else { 0.0 });
        let mut overlay = Ramp::at(self.program.overlay_alpha());
        let mut swap = Ramp::at(1.0);
        let mut levels = Levels::of(&self.program);
        let mut limiter = Limiter::default();
        let mut sound = vec![Vec::new(); TRACKS];
        let fl = self.runner.fluidity.clone();
        let mut writers: Option<Writers> = None;
        let mut pacer = strata_mxl::Pacer::new();
        let mut idle = Idle::new(grid, System);
        let mut ticks = Ticks::default();
        let mut gone = Gone::default();
        let (mut stats, mut told) = (Stats::default(), Stats::default());
        let mut said = Instant::now();
        // The last write refused, as it was said.
        let mut refused = String::new();
        // When the thread last waited (see below), and the pictures waiting these ten seconds.
        let mut waited = Instant::now();
        let mut window = (Instant::now(), u64::MAX, 0u64);
        while !self.done.load(Ordering::Relaxed) {
            if writers.is_none() {
                if let Some(w) = self.outlet.take() {
                    writers = Some(w);
                    gone.skipped += pacer.skipped();
                    pacer = strata_mxl::Pacer::new();
                    ticks.rebase();
                    // Written anew: the lives read it again.
                    self.runner.epoch.fetch_add(1, Ordering::Relaxed);
                }
            }
            // The instant of this frame's grain: on MXL's grid with the flow, on ours without.
            let before = Instant::now();
            let slot = match &writers {
                Some(w) => {
                    let at = pacer.wait(&w.video);
                    Slot { at, late_ns: w.video.tai_ticks(1_000_000_000).saturating_sub(w.video.time_of(at)) }
                }
                None => idle.wait(),
            };
            // A real-time thread that never waits is stopped by the system (`RLIMIT_RTTIME`, a
            // second): a mixer that cannot keep up (every turn late) waits a moment now and then.
            if before.elapsed() >= Duration::from_millis(1) {
                waited = Instant::now();
            } else if waited.elapsed() > Duration::from_millis(200) {
                std::thread::sleep(Duration::from_millis(1));
                waited = Instant::now();
            }
            let tick = ticks.of(slot.at);
            let now = Instant::now();
            // What changed: the image and the overlay by a fade, the sound smoothly.
            while let Ok(c) = self.changes.try_recv() {
                let next = c.program;
                if next.image_on != self.program.image_on {
                    image.go(if next.image_on { 1.0 } else { 0.0 }, c.fade, now);
                }
                // Moved (or another) while on air before and after: the new one over the old one.
                if next.overlay_look() != self.program.overlay_look() && overlay.value(now) > 0.0 && next.overlay_alpha() > 0.0 {
                    swap = Ramp::at(0.0);
                    swap.go(1.0, c.fade, now);
                }
                if next.overlay_alpha() != self.program.overlay_alpha() {
                    overlay.go(next.overlay_alpha(), if next.overlay_on != self.program.overlay_on { c.fade } else { 0.0 }, now);
                }
                self.program = next;
            }
            // The source's picture and sound of this frame; none: the last picture (the source
            // gone, it stays: what goes out never stops).
            match self.inputs.frame(tick, grid.samples(slot.at), &mut sound) {
                Frame::Picture(f) if f.len() == size => {
                    last = f;
                    if !ever {
                        ever = true;
                        self.runner.pictured.store(true, Ordering::Relaxed);
                    }
                }
                Frame::Held if ever => stats.held += 1,
                _ => {}
            }
            // The picture: the source's, the image over it, the overlay. The source alone: its
            // picture as it is (nothing copied).
            let k = image.value(now);
            let (a, s) = (overlay.value(now), swap.value(now));
            let alone = k <= 0.0 && a <= 0.0;
            if !alone {
                let pics = self.pics.lock().unwrap();
                out.clear();
                out.extend_from_slice(&last);
                if pics.image.len() >= size {
                    blend(&mut out, &pics.image[..size], k);
                }
                if a > 0.0 && s < 1.0 {
                    overlay_on(&mut out, &pics.overlay_was, &sh, a * (1.0 - s));
                }
                if a * s > 0.0 {
                    overlay_on(&mut out, &pics.overlay, &sh, a * s);
                }
            }
            let picture: &[u8] = if alone { &last } else { &out };
            // The sound: none under the image (it fades with it).
            let next = Levels { under: 1.0 - image.value(now + period) as f32, ..Levels::of(&self.program) };
            let level = Levels { under: 1.0 - k as f32, ..levels };
            let samples = mix(&sound, &level, &next, &self.program.channels, &mut limiter);
            levels = next;
            // Written in the grain of its instant, its sound with it.
            if let Some(w) = writers.as_mut() {
                match w.write(picture, stride, &samples, slot.at) {
                    Ok(true) => {
                        fl.written.fetch_add(1, Ordering::Relaxed);
                        self.runner.last_packet.store(crate::util::now_ms(), Ordering::Relaxed);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        // Said once (the flows are opened again every second).
                        if e != refused {
                            tracing::warn!("programme: {e}");
                            refused.clone_from(&e);
                        }
                        *self.runner.failed.lock().unwrap() = e;
                        gone.holes += w.video.holes();
                        gone.dropped += w.video.dropped();
                        writers = None;
                        self.outlet.lost();
                        ticks.rebase();
                    }
                }
            }
            // What is counted (read by the API).
            if slot.late_ns > period.as_nanos() as u64 && writers.is_some() {
                stats.late += 1;
            }
            stats.skipped = gone.skipped + pacer.skipped() + idle.skipped();
            fl.late.store(stats.late, Ordering::Relaxed);
            if writers.is_some() {
                fl.late_max_us.fetch_max(slot.late_ns / 1000, Ordering::Relaxed);
            }
            fl.repeated.store(stats.held, Ordering::Relaxed);
            fl.skipped.store(stats.skipped, Ordering::Relaxed);
            if let Some(w) = &writers {
                fl.holes.store(gone.holes + w.video.holes(), Ordering::Relaxed);
                fl.dropped.store(gone.dropped + w.video.dropped(), Ordering::Relaxed);
            }
            let waiting = self.inputs.waiting() as u64;
            fl.queue.store(waiting, Ordering::Relaxed);
            window = (window.0, window.1.min(waiting), window.2.max(waiting));
            if window.0.elapsed() >= Duration::from_secs(10) {
                fl.queue_min.store(window.1, Ordering::Relaxed);
                fl.queue_max.store(window.2, Ordering::Relaxed);
                window = (Instant::now(), u64::MAX, 0);
            }
            if said.elapsed() >= Duration::from_secs(60) {
                if stats != told {
                    tracing::info!(
                        "programme: the last minute, {} frames with the source's picture held (it came late), {} frames skipped (the mixer more than two frames late), {} begun more than a frame late",
                        stats.held - told.held,
                        stats.skipped - told.skipped,
                        stats.late - told.late
                    );
                }
                told = stats;
                said = Instant::now();
            }
        }
    }
}

/// The levels of a frame: each track's (0: off), the master, the programme's (none under the
/// image).
#[derive(Clone, Copy)]
struct Levels {
    /// Each track's channels to the two out (`program::matrix`).
    tracks: [[f32; 4]; TRACKS],
    master: f32,
    under: f32,
}

impl Levels {
    fn of(p: &Program) -> Levels {
        let db = |v: f64| 10f64.powf(v / 20.0) as f32;
        let mut tracks = [[0f32; 4]; TRACKS];
        for (k, g) in tracks.iter_mut().enumerate() {
            let t = p.track(k);
            if t.on {
                *g = t.matrix().map(|x| x as f32);
            }
        }
        Levels { tracks, master: db(p.master), under: 1.0 }
    }
}

/// The limiter's gain, from one frame to the next.
struct Limiter {
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter { gain: 1.0 }
    }
}

/// A frame's sound (interleaved stereo): the tracks at their level and on their channels (from
/// `a`'s to `b`'s over the frame: no click), on the output's channels, the master, the programme's level, then never above
/// -1 dBFS (down at once, back up in 50 ms).
fn mix(sound: &[Vec<f32>], a: &Levels, b: &Levels, channels: &str, lim: &mut Limiter) -> Vec<f32> {
    let len = sound.first().map_or(0, Vec::len);
    let n = len / 2;
    let mut out = vec![0f32; len];
    for (k, s) in sound.iter().enumerate() {
        let (g0, g1) = (a.tracks[k], b.tracks[k]);
        if g0.iter().chain(&g1).all(|g| *g == 0.0) {
            continue;
        }
        for i in 0..n {
            let x = i as f32 / n as f32;
            let g: [f32; 4] = std::array::from_fn(|j| g0[j] + (g1[j] - g0[j]) * x);
            let (l, r) = (s[2 * i], s[2 * i + 1]);
            out[2 * i] += l * g[0] + r * g[1];
            out[2 * i + 1] += l * g[2] + r * g[3];
        }
    }
    let release = 1.0 - (-1.0f32 / (0.05 * RATE as f32)).exp();
    for i in 0..n {
        let x = i as f32 / n as f32;
        let (l, r) = (out[2 * i], out[2 * i + 1]);
        let (l, r) = match channels {
            "l" => (l, l),
            "r" => (r, r),
            "mono" => ((l + r) * 0.5, (l + r) * 0.5),
            _ => (l, r),
        };
        let v = (a.master + (b.master - a.master) * x) * (a.under + (b.under - a.under) * x);
        let (l, r) = (l * v, r * v);
        let peak = l.abs().max(r.abs());
        let want = if peak > LIMIT { LIMIT / peak } else { 1.0 };
        lim.gain = (lim.gain + (1.0 - lim.gain) * release).min(want);
        out[2 * i] = l * lim.gain;
        out[2 * i + 1] = r * lim.gain;
    }
    out
}

/// `out` = `out` × (1 − k) + `img` × k (YUV, same size).
pub fn blend(out: &mut [u8], img: &[u8], k: f64) {
    if k <= 0.0 {
        return;
    }
    if k >= 1.0 {
        out.copy_from_slice(&img[..out.len()]);
        return;
    }
    let w = (k * 256.0).round() as u32;
    for (o, &i) in out.iter_mut().zip(img) {
        *o = ((*o as u32 * (256 - w) + i as u32 * w) >> 8) as u8;
    }
}

/// The overlay (YUVA 4:2:2, planar) over `out` (UYVY), its alpha times `a`.
pub fn overlay_on(out: &mut [u8], ovl: &[u8], sh: &Shape, a: f64) {
    let (w, h) = (sh.w as usize, sh.h as usize);
    let n = w * h;
    if ovl.len() < n * 3 || out.len() < n * 2 {
        return;
    }
    let g = (a.clamp(0.0, 1.0) * 256.0).round() as u32;
    let (y, rest) = ovl.split_at(n);
    let (u, rest) = rest.split_at(n / 2);
    let (v, alpha) = rest.split_at(n / 2);
    let mix = |o: &mut u8, v: u8, al: u8| {
        let x = (al as u32 * g) >> 8;
        if x == 0 {
            return;
        }
        let x = x + (x >> 7);
        *o = ((*o as u32 * (256 - x) + v as u32 * x) >> 8) as u8;
    };
    let cw = w / 2;
    for row in 0..h {
        // A line without overlay (most of them, under a logo): passed over, 16 pixels at a time.
        let al = &alpha[row * w..(row + 1) * w];
        let (blocks, rest) = al.as_chunks::<16>();
        if blocks.iter().all(|b| u128::from_ne_bytes(*b) == 0) && rest.iter().all(|a| *a == 0) {
            continue;
        }
        let yl = &y[row * w..(row + 1) * w];
        let o = &mut out[row * w * 2..(row + 1) * w * 2];
        let (ul, vl) = (&u[row * cw..(row + 1) * cw], &v[row * cw..(row + 1) * cw]);
        for x in 0..cw {
            let (a0, a1) = (al[2 * x], al[2 * x + 1]);
            if a0 == 0 && a1 == 0 {
                continue;
            }
            mix(&mut o[4 * x + 1], yl[2 * x], a0);
            mix(&mut o[4 * x + 3], yl[2 * x + 1], a1);
            // The pair's colour: under the alpha of both.
            let ac = ((a0 as u16 + a1 as u16).div_ceil(2)) as u8;
            mix(&mut o[4 * x], ul[x], ac);
            mix(&mut o[4 * x + 2], vl[x], ac);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R25: Rate = Rate { num: 25, den: 1 };

    /// Pictures saying their number, and their sound (each sample its picture's number).
    fn feed(inputs: &Inputs, from: u32, count: u32) {
        for k in from..from + count {
            inputs.picture(vec![k as u8]);
            inputs.sound(0, &vec![(k % 256) as f32; 3840]);
        }
    }

    /// Frame `tick`: its picture's number (or how it is not), and its sound.
    fn at(inputs: &Inputs, tick: u64) -> (Result<u8, Frame>, f32) {
        let mut sound = vec![vec![9f32; 3840]; TRACKS];
        let f = match inputs.frame(tick, 1920, &mut sound) {
            Frame::Picture(p) => Ok(p[0]),
            other => Err(other),
        };
        (f, sound[0][0])
    }

    #[test]
    fn played_after_the_delay_each_at_its_frame() {
        // 1 s at 25 fps: 25 frames.
        let inputs = Inputs::new(R25, 1);
        assert_eq!(at(&inputs, 0), (Err(Frame::Waiting), 0.0));
        // The first comes at frame 10: played at 35.
        feed(&inputs, 0, 3);
        assert_eq!(at(&inputs, 10), (Err(Frame::Waiting), 0.0));
        assert_eq!(at(&inputs, 34), (Err(Frame::Waiting), 0.0));
        assert_eq!(at(&inputs, 35), (Ok(0), 0.0));
        assert_eq!(at(&inputs, 36), (Ok(1), 1.0));
        // Some in a burst, some late: each at its frame all the same.
        feed(&inputs, 3, 20);
        assert_eq!(at(&inputs, 37), (Ok(2), 2.0));
        assert_eq!(at(&inputs, 38), (Ok(3), 3.0));
    }

    #[test]
    fn one_late_held_then_on() {
        let inputs = Inputs::new(R25, 1);
        feed(&inputs, 0, 2);
        assert_eq!(at(&inputs, 0), (Err(Frame::Waiting), 0.0));
        assert_eq!(at(&inputs, 25), (Ok(0), 0.0));
        assert_eq!(at(&inputs, 26), (Ok(1), 1.0));
        // 2 not there: 1 held with its sound, once.
        assert_eq!(at(&inputs, 27), (Err(Frame::Held), 1.0));
        assert_eq!(at(&inputs, 28), (Err(Frame::Held), 0.0));
        // It comes: played now, the rest after it, a frame later each.
        feed(&inputs, 2, 2);
        assert_eq!(at(&inputs, 29), (Ok(2), 2.0));
        assert_eq!(at(&inputs, 30), (Ok(3), 3.0));
    }

    #[test]
    fn the_sound_at_its_picture_whenever_it_comes() {
        let inputs = Inputs::new(R25, 1);
        // Pictures first, the sound later (or sooner): each with its own.
        for k in 0..4u8 {
            inputs.picture(vec![k]);
        }
        assert_eq!(at(&inputs, 0), (Err(Frame::Waiting), 0.0));
        assert_eq!(at(&inputs, 25).0, Ok(0));
        for k in 0..4u8 {
            inputs.sound(0, &vec![k as f32; 3840]);
        }
        // Picture 1 with sound 1 (sound 0, come late, dropped).
        assert_eq!(at(&inputs, 26), (Ok(1), 1.0));
    }

    #[test]
    fn a_long_lack_played_again_at_the_delay() {
        let inputs = Inputs::new(R25, 1);
        feed(&inputs, 0, 1);
        assert_eq!(at(&inputs, 0), (Err(Frame::Waiting), 0.0));
        assert_eq!(at(&inputs, 25).0, Ok(0));
        // More than the delay without: then the next waits the delay again.
        for t in 26..52 {
            assert_eq!(at(&inputs, t).0, Err(Frame::Held));
        }
        assert_eq!(at(&inputs, 52).0, Err(Frame::Waiting));
        feed(&inputs, 1, 1);
        assert_eq!(at(&inputs, 60).0, Err(Frame::Waiting));
        assert_eq!(at(&inputs, 85).0, Ok(1));
    }

    #[test]
    fn a_new_run_starts_again() {
        let inputs = Inputs::new(R25, 1);
        feed(&inputs, 0, 3);
        assert_eq!(at(&inputs, 0).0, Err(Frame::Waiting));
        assert_eq!(at(&inputs, 25).0, Ok(0));
        inputs.restart();
        feed(&inputs, 50, 2);
        assert_eq!(at(&inputs, 26).0, Err(Frame::Waiting));
        assert_eq!(at(&inputs, 51), (Ok(50), 50.0));
    }

    #[test]
    fn a_quicker_source_one_dropped_now_and_then() {
        let inputs = Inputs::new(R25, 1);
        // Always 45 waiting (the delay is 25): after a while, one dropped.
        feed(&inputs, 0, 45);
        assert_eq!(at(&inputs, 0).0, Err(Frame::Waiting));
        for t in 25..25 + LOOK as u64 {
            feed(&inputs, t as u32 + 20, 1);
            assert_eq!(at(&inputs, t), (Ok((t - 25) as u8), ((t - 25) % 256) as f32));
        }
        let t = 25 + LOOK as u64;
        feed(&inputs, t as u32 + 20, 1);
        assert_eq!(at(&inputs, t), (Ok((t - 24) as u8), ((t - 24) % 256) as f32));
    }

    #[test]
    fn as_many_as_the_delay_none_dropped() {
        let inputs = Inputs::new(R25, 1);
        feed(&inputs, 0, 1);
        assert_eq!(at(&inputs, 0).0, Err(Frame::Waiting));
        // Each comes a frame after the one before: 25 wait, as they should.
        for t in 1..25 + 3 * LOOK as u64 {
            feed(&inputs, t as u32, 1);
            if t >= 25 {
                assert_eq!(at(&inputs, t).0, Ok((t - 25) as u8));
            } else {
                assert_eq!(at(&inputs, t).0, Err(Frame::Waiting));
            }
        }
    }

    #[test]
    fn full_at_most() {
        let inputs = Inputs::new(R25, 1);
        feed(&inputs, 0, 49);
        assert!(!inputs.full());
        feed(&inputs, 100, 1);
        assert!(inputs.full());
    }

    #[test]
    fn exact_rates_their_samples() {
        // 29.97: 1601 or 1602 samples a frame, 48048 every 30 (1001 ms).
        let r = Rate { num: 30000, den: 1001 };
        let all: usize = (0..30).map(|k| r.samples(k)).sum();
        assert_eq!(all, 48048);
        assert!((0..30).all(|k| (1601..=1602).contains(&r.samples(k))));
        assert_eq!(r.time(30000), Duration::from_secs(1001));
        assert_eq!(r.fps(), 30);
        // 12.5: never a sample lost.
        let r = Rate { num: 25, den: 2 };
        assert_eq!((0..25).map(|k| r.samples(k)).sum::<usize>(), 96000);
    }

    #[test]
    fn blends() {
        let mut o = vec![0u8, 100, 200];
        blend(&mut o, &[200, 100, 0], 0.5);
        assert_eq!(o, vec![100, 100, 100]);
        let mut o = vec![10u8; 3];
        blend(&mut o, &[50; 3], 1.0);
        assert_eq!(o, vec![50; 3]);
        let mut o = vec![10u8; 3];
        blend(&mut o, &[50; 3], 0.0);
        assert_eq!(o, vec![10; 3]);
    }

    #[test]
    fn overlays() {
        let sh = Shape { w: 4, h: 2, rate: R25, tracks: 0, kbps: 1 };
        // A dark grey picture (UYVY); the overlay (YUVA 4:2:2, planar): white, coloured, opaque on
        // the first pixel of each line only.
        let grey = [128u8, 16, 128, 16].repeat(4);
        let mut ovl = vec![235u8; 8];
        ovl.extend([90u8; 4]);
        ovl.extend([240u8; 4]);
        ovl.extend([255, 0, 0, 0, 255, 0, 0, 0]);
        let mut out = grey.clone();
        overlay_on(&mut out, &ovl, &sh, 1.0);
        for line in out.chunks(8) {
            // Its first pixel white, the second as it was, their shared colour half way; the
            // other pair untouched.
            assert_eq!((line[1], line[3]), (235, 16));
            assert!((105..=112).contains(&line[0]) && (180..=188).contains(&line[2]), "{line:?}");
            assert_eq!(&line[4..], &[128, 16, 128, 16]);
        }
        let mut half = grey.clone();
        overlay_on(&mut half, &ovl, &sh, 0.5);
        assert!((120..=130).contains(&half[1]), "{}", half[1]);
        // A picture too small (another size): left alone.
        let mut out = grey.clone();
        overlay_on(&mut out, &ovl[..20], &sh, 1.0);
        assert_eq!(out, grey);
    }

    /// The mixer's turns on a clock of the test's, as `Mixer::run` makes them: the pace gives the
    /// grain, the grain gives the frame, the frame's picture goes in the grain (`place`, as
    /// `write_uyvy_at` does). The source gives a picture every period, whatever the mixer does;
    /// a turn takes `work` ms, and `stall` ms more at turn `at_turn`. What is given back, for each
    /// frame written: its grain, its picture, the grain of the clock when it was written; and the
    /// frames whose picture was held.
    fn turns(n: usize, at_turn: usize, stall_ms: u64) -> (Vec<(u64, u8, u64)>, usize) {
        use crate::pace::{tests::Fake, Clock};
        const MS: u64 = 1_000_000;
        let g = Grid::new(25, 1);
        let inputs = Inputs::new(R25, 1);
        let mut pace = Idle::new(g, Fake::at(g.time_of(50_000) + 3 * MS));
        let mut ticks = Ticks::default();
        let t0 = pace.clock.now_ns();
        let (mut fed, mut last, mut held) = (0u32, None, 0);
        let mut written = Vec::new();
        let mut sound = vec![Vec::new(); TRACKS];
        for turn in 0..n {
            let slot = pace.wait();
            // What the source gave until now.
            let due = ((pace.clock.now_ns() - t0) / (40 * MS)) as u32 + 1;
            feed(&inputs, fed, due - fed);
            fed = due;
            let picture = match inputs.frame(ticks.of(slot.at), g.samples(slot.at), &mut sound) {
                Frame::Picture(p) => Some(p[0]),
                Frame::Held => {
                    held += 1;
                    None
                }
                Frame::Waiting => None,
            };
            pace.clock.pass(4 * MS + if turn == at_turn { stall_ms * MS } else { 0 });
            if let Some(p) = picture {
                let at = strata_mxl::sync::place(last, slot.at, 1, 250).expect("never ahead of its instant");
                assert_eq!(at, slot.at, "written in the grain of its instant");
                last = Some(at);
                written.push((at, p, g.index_at(pace.clock.now_ns())));
            }
        }
        (written, held)
    }

    #[test]
    fn a_stall_leaves_its_own_hole_and_nothing_else() {
        // 10 frames of stall (400 ms) in the middle of 200 turns.
        let (written, held) = turns(200, 100, 400);
        assert_eq!(held, 0, "no picture repeated");
        let stalled = written.iter().position(|w| w.2 > w.0).expect("the frame of the stall");
        for (k, pair) in written.windows(2).enumerate() {
            let ((g0, p0, _), (g1, p1, now)) = (pair[0], pair[1]);
            // Never a grain ahead of the clock: no lead, at any time.
            assert!(g1 <= now, "grain {g1} written at {now}");
            if k == stalled {
                // The stall: its grains left empty (the Core repeats one picture meanwhile), and
                // as many of the source's pictures passed over: the delay stays what it was.
                assert_eq!(g1 - g0, 10);
                assert_eq!(p1 - p0, 10);
            } else {
                // Before and after: a grain a frame, a new picture a grain, written in time.
                assert_eq!((g1 - g0, p1 - p0), (1, 1), "turn {k}");
                if k + 1 != stalled {
                    assert_eq!(now, g1);
                }
            }
        }
        // The picture of a grain is the same one before and after: nothing drifted.
        let (first, end) = (written[0], written[written.len() - 1]);
        assert_eq!(end.0 - first.0, (end.1 - first.1) as u64);
    }

    #[test]
    fn two_frames_late_nothing_is_lost() {
        // 100 ms of stall: the next two frames are made at once, late, each in its own grain.
        let (written, held) = turns(200, 100, 100);
        assert_eq!(held, 0);
        for pair in written.windows(2) {
            let ((g0, p0, _), (g1, p1, now)) = (pair[0], pair[1]);
            assert_eq!((g1 - g0, p1 - p0), (1, 1));
            // In its grain, at most two frames after its instant (what the Core's reading allows).
            assert!(g1 <= now && now - g1 <= 2, "grain {g1} written at {now}");
        }
    }

    #[test]
    fn sound_mixes_and_limits() {
        let n = 1920;
        let mut sound = vec![vec![0f32; n * 2]; TRACKS];
        sound[0] = vec![0.5; n * 2];
        sound[1] = vec![0.8; n * 2];
        let mut lim = Limiter::default();
        let mut lv = Levels { tracks: [[0.0; 4]; TRACKS], master: 1.0, under: 1.0 };
        lv.tracks[0] = [1.0, 0.0, 0.0, 1.0];
        let out = mix(&sound, &lv, &lv, "lr", &mut lim);
        assert!(out.iter().all(|x| (x - 0.5).abs() < 1e-6));
        // Both on, +6 dB: limited to -1 dBFS.
        lv.tracks = [[0.0; 4]; TRACKS];
        lv.tracks[0] = [2.0, 0.0, 0.0, 2.0];
        lv.tracks[1] = [1.0, 0.0, 0.0, 1.0];
        let out = mix(&sound, &lv, &lv, "lr", &mut lim);
        assert!(out.iter().all(|x| *x <= LIMIT + 1e-6));
        // Under the image: none.
        let under = Levels { under: 0.0, ..lv };
        let out = mix(&sound, &under, &under, "lr", &mut lim);
        assert!(out.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn a_track_on_its_channels() {
        use crate::program::{Route, Track};
        let n = 4;
        let mut sound = vec![vec![0f32; n * 2]; TRACKS];
        // Left 0.4, right 0.2.
        sound[0] = (0..n * 2).map(|i| if i % 2 == 0 { 0.4 } else { 0.2 }).collect();
        let at = |t: Track| {
            let mut lv = Levels { tracks: [[0.0; 4]; TRACKS], master: 1.0, under: 1.0 };
            lv.tracks[0] = t.matrix().map(|x| x as f32);
            let out = mix(&sound, &lv, &lv, "lr", &mut Limiter::default());
            (out[0], out[1])
        };
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
        assert!(near(at(Track::default()), (0.4, 0.2)));
        assert!(near(at(Track { route: Route::Left, ..Default::default() }), (0.4, 0.4)));
        assert!(near(at(Track { route: Route::Right, ..Default::default() }), (0.2, 0.2)));
        assert!(near(at(Track { route: Route::Mono, ..Default::default() }), (0.3, 0.3)));
        // Each its own level: the right raised by 6 dB.
        let r6 = 10f32.powf(6.0 / 20.0);
        assert!(near(at(Track { split: true, gain_r: 6.0, ..Default::default() }), (0.4, 0.2 * r6)));
        // One channel heard: its levels apart are not used.
        assert!(near(at(Track { route: Route::Left, split: true, gain_l: -40.0, ..Default::default() }), (0.4, 0.4)));
    }

    #[test]
    fn ramps() {
        let t = Instant::now();
        let mut r = Ramp::at(0.0);
        r.go(1.0, 1.0, t);
        assert!((r.value(t + Duration::from_millis(500)) - 0.5).abs() < 1e-9);
        assert_eq!(r.value(t + Duration::from_secs(2)), 1.0);
        r.go(0.0, 0.0, t);
        assert_eq!(r.value(t), 0.0);
    }
}
