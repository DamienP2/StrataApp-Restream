//! Streamer: the levels of a source's sound, every track and each of its channels (a mono track:
//! one, a 5.1 track: six…), 10 times a second, for the Streamer's meters. Measured by an FFmpeg of
//! its own on the source's relay, only while a page asks for them (and a few seconds after): a
//! source nobody looks at costs nothing, and a page opened has its levels a second or two later.
//!
//! A measure is kept with its timestamp, the source's own (the recording's and the preview's): the
//! page asks for those of the frame it shows, by that timestamp. The same moment, whatever the
//! delays between the source, the server and the page.
use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{io::AsyncBufReadExt, process::Command};

use crate::{
    engine::{free_udp, in_segments, rand_key, wait_picks, Picks, Untap, Watch},
    recorder::Manager,
};


/// The meters of the sources whose levels are asked for.
pub struct Meters {
    recorders: Arc<Manager>,
    all: Mutex<HashMap<String, Arc<Meter>>>,
}

struct Meter {
    peaks: Mutex<Peaks>,
    /// When the levels were last asked for (ms): measured as long as it is recent.
    asked: std::sync::atomic::AtomicI64,
}

/// Levels not asked for this long (ms): the measure stops.
const IDLE_MS: i64 = 15_000;

impl Meter {
    fn idle(&self) -> bool {
        crate::util::now_ms() - self.asked.load(std::sync::atomic::Ordering::Relaxed) > IDLE_MS
    }
}

impl Meters {
    /// The meters: none until a page asks for a source's levels.
    pub fn new(recorders: Arc<Manager>) -> Arc<Meters> {
        Arc::new(Meters { recorders, all: Mutex::new(HashMap::new()) })
    }

    /// A source's meter (made if it has none).
    fn meter(self: &Arc<Self>, source: &str) -> Arc<Meter> {
        let mut all = self.all.lock().unwrap();
        let m = all
            .entry(source.to_string())
            .or_insert_with(|| {
                let m = Arc::new(Meter { peaks: Mutex::new(Peaks::default()), asked: crate::util::now_ms().into() });
                tokio::spawn(self.clone().measure(source.to_string(), m.clone()));
                m
            })
            .clone();
        m.asked.store(crate::util::now_ms(), std::sync::atomic::Ordering::Relaxed);
        m
    }

    /// The peaks of each of the source's `tracks` tracks, each of its channels (dB, -90: silence;
    /// none yet: none), at the source's timestamp `t` (ms); none: the newest.
    pub fn read(self: &Arc<Self>, source: &str, tracks: usize, t: Option<i64>) -> Vec<Vec<f32>> {
        let m = self.meter(source);
        let p = m.peaks.lock().unwrap();
        let Some(t) = p.at(t) else { return vec![Vec::new(); tracks] };
        (0..tracks).map(|k| p.read(k, t)).collect()
    }

    /// Measures as long as the source is there and its levels are asked for: an FFmpeg on its
    /// relay, made again when it stops or when a track begins to send.
    async fn measure(self: Arc<Self>, source: String, m: Arc<Meter>) {
        loop {
            if m.idle() {
                break;
            }
            let Some(rec) = self.recorders.get(&source) else { break };
            if !rec.flowing() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let Ok(watch) = Watch::open() else {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            let key = rand_key();
            rec.taps.lock().unwrap().push((key, watch.port));
            let _untap = Untap(rec.clone(), key);
            let guess = rec.status.lock().unwrap().media.as_ref().map_or(0, |x| x.audio_tracks as usize);
            let picks = wait_picks(&watch, &rec, guess).await;
            let Ok(port) = free_udp() else { continue };
            let segments = in_segments(&rec);
            let mut cmd = Command::new(&self.recorders.ffmpeg);
            cmd.args(meter_args(&picks, port, segments)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
            let Ok(mut child) = cmd.spawn() else {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            crate::procs::tag(child.id(), format!("rec:{}", rec.id), "Sound levels");
            let key = rand_key();
            rec.taps.lock().unwrap().push((key, port));
            let _untap2 = Untap(rec.clone(), key);
            let mut lines = child.stderr.take().map(|e| tokio::io::BufReader::new(e).lines());
            let mut look = tokio::time::interval(Duration::from_secs(1));
            let mut looks = 0u32;
            loop {
                tokio::select! {
                    _ = child.wait() => break,
                    _ = look.tick() => {
                        looks += 1;
                        // Nobody looks at the levels any more.
                        if m.idle() {
                            break;
                        }
                        // A track that sent nothing sends now: again, with it.
                        let more = looks.is_multiple_of(5) && matches!((&picks, watch.picks(if segments { 30_000 } else { 2_000 })), (Picks::Known { tracks: a, .. }, Some(Picks::Known { tracks: b, .. })) if b.iter().any(|t| !a.contains(t)));
                        if more {
                            break;
                        }
                    }
                    line = async { match lines.as_mut() { Some(l) => l.next_line().await, None => std::future::pending().await } } => {
                        let Ok(Some(l)) = line else { lines = None; continue };
                        if let Some((k, ch, db)) = level_line(&l) {
                            m.peaks.lock().unwrap().measured(k, ch, db);
                        } else if let Some((k, pts)) = level_moment(&l) {
                            m.peaks.lock().unwrap().moment(k, pts);
                        }
                    }
                }
            }
            let _ = child.kill().await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let mut all = self.all.lock().unwrap();
        if all.get(&source).is_some_and(|x| Arc::ptr_eq(x, &m)) {
            all.remove(&source);
        }
    }
}

/// The meter: each track's peaks, each channel, every 0.1 s (`astats@m<track>`), the timestamps in
/// microseconds (`asettb=AVTB`: `pts_time` has 6 digits only before FFmpeg 7), printed.
fn meter_args(picks: &Picks, port: u16, segments: bool) -> Vec<String> {
    let s = crate::util::strs;
    let wait = if segments { 30_000_000 } else { 5_000_000 };
    // One thread: sound only, and FFmpeg would otherwise open one per core.
    let mut a = s(&["-hide_banner", "-nostdin", "-nostats", "-loglevel", "info", "-threads", "1", "-filter_threads", "1", "-copyts", "-thread_queue_size", "4096", "-analyzeduration", "300000", "-probesize", "1000000", "-f", "mpegts", "-i"]);
    a.push(format!("udp://127.0.0.1:{port}?fifo_size=250000&overrun_nonfatal=1&buffer_size=16777216&timeout={wait}"));
    for (k, spec) in picks.tracks() {
        a.extend(s(&["-map", &spec, "-vn", "-af"]));
        a.push(format!("asetnsamples=n=4800,astats@m{k}=metadata=1:reset=1:measure_overall=none:measure_perchannel=Peak_level,asettb=AVTB,ametadata@m{k}=mode=print"));
        a.extend(s(&["-f", "null", "-"]));
    }
    a
}

/// The track of a meter's line (`[ametadata@m<track> @ 0x…]`).
fn track_of(line: &str) -> Option<usize> {
    let rest = line.split_once("[ametadata@m")?.1;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

/// A measure's timestamp line (`frame:.. pts:<µs> pts_time:..`): (track, ms).
fn level_moment(line: &str) -> Option<(usize, i64)> {
    let k = track_of(line)?;
    let us: i64 = line.split_once(" pts:")?.1.split_whitespace().next()?.parse().ok()?;
    Some((k, us / 1000))
}

/// A measure's level line (`lavfi.astats.<channel>.Peak_level=<dB>`): (track, channel from 0,
/// dB; silence at -90).
fn level_line(line: &str) -> Option<(usize, usize, f32)> {
    let k = track_of(line)?;
    let (ch, v) = line.split_once("lavfi.astats.")?.1.split_once(".Peak_level=")?;
    let ch: usize = ch.parse().ok()?;
    let db = v.trim().parse::<f32>().unwrap_or(-90.0);
    (1..=64).contains(&ch).then_some((k, ch - 1, if db.is_finite() { db.max(-90.0) } else { -90.0 }))
}

/// A measure being read: its timestamp (ms), and its channels read so far.
type Reading = (Option<i64>, Vec<f32>);

/// The measures of a source: each track's, with their timestamp (the source's, ms).
#[derive(Default)]
struct Peaks {
    /// Each track's measures: (their timestamp; each channel's peak).
    kept: Vec<VecDeque<(i64, Vec<f32>)>>,
    /// The measure being read, of each track.
    reading: Vec<Reading>,
    /// The newest timestamp.
    newest: Option<i64>,
}

impl Peaks {
    /// How long the measures are kept (ms): more than the picture's delay may be.
    const KEEP: i64 = 70_000;

    fn grow(&mut self, track: usize) {
        if self.kept.len() <= track {
            self.kept.resize_with(track + 1, VecDeque::new);
            self.reading.resize_with(track + 1, Default::default);
        }
    }

    /// A measure's timestamp (ms), its line before its levels: the one before it is complete.
    fn moment(&mut self, track: usize, pts: i64) {
        self.grow(track);
        let (was, ch) = std::mem::replace(&mut self.reading[track], (Some(pts), Vec::new()));
        let Some(was) = was.filter(|_| !ch.is_empty()) else { return };
        // The timestamps jumped (back, or far ahead): what was kept is of another timeline.
        if self.newest.is_some_and(|n| was < n - 2_000 || was > n + 20_000) {
            self.kept.iter_mut().for_each(VecDeque::clear);
        }
        self.newest = Some(self.newest.map_or(was, |n| n.max(was)));
        let q = &mut self.kept[track];
        q.push_back((was, ch));
        while q.front().is_some_and(|x| x.0 < was - Self::KEEP) {
            q.pop_front();
        }
    }

    /// The moment to read for the frame at `t` (ms; none: the newest). The page shows its picture
    /// a few seconds behind the source: just after a meter starts (the page changed source), nothing
    /// was measured that far back yet, and the meters would stay still for those seconds although
    /// the sound is there. Until then, the newest measure stands in for it.
    fn at(&self, t: Option<i64>) -> Option<i64> {
        let newest = self.newest?;
        let oldest = self.kept.iter().filter_map(|q| q.front().map(|x| x.0)).min()?;
        Some(match t {
            Some(t) if t >= oldest => t,
            _ => newest,
        })
    }

    fn measured(&mut self, track: usize, ch: usize, db: f32) {
        self.grow(track);
        let r = &mut self.reading[track].1;
        if r.len() <= ch {
            r.resize(ch + 1, -90.0);
        }
        r[ch] = db;
    }

    /// A track's peaks at the timestamp `t` (ms): the highest of the 0.2 s it plays, each channel
    /// (none measured: none; not measured then: silence).
    fn read(&self, track: usize, t: i64) -> Vec<f32> {
        let Some(q) = self.kept.get(track) else { return Vec::new() };
        let mut p = vec![-90.0f32; q.back().map_or(0, |x| x.1.len())];
        for (at, v) in q.iter().rev() {
            // A measure is of the 0.1 s from its timestamp.
            if *at > t {
                continue;
            }
            if *at <= t - 200 {
                break;
            }
            for (a, b) in p.iter_mut().zip(v) {
                *a = a.max(*b);
            }
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_older_than_the_meter_reads_the_newest() {
        // A meter just started (the page changed source): its measures begin at 10 s, the page
        // shows a frame of 7 s. The newest measure answers instead of nothing; once the page's
        // frame is measured, its own measure answers.
        let mut p = Peaks::default();
        for (i, db) in [-30.0f32, -20.0, -10.0].into_iter().enumerate() {
            p.moment(0, 10_000 + i as i64 * 100);
            p.measured(0, 0, db);
        }
        p.moment(0, 10_300);
        assert_eq!(p.at(Some(7_000)), Some(10_200));
        assert_eq!(p.read(0, p.at(Some(7_000)).unwrap()), vec![-10.0]);
        assert_eq!(p.at(Some(10_050)), Some(10_050));
        assert_eq!(p.read(0, 10_050), vec![-30.0]);
        assert_eq!(p.at(None), Some(10_200));
        assert_eq!(Peaks::default().at(Some(7_000)), None);
    }

    #[test]
    fn lines_read() {
        assert_eq!(level_moment("[ametadata@m12 @ 0x5] frame:3    pts:80001450022 pts_time:80001.5"), Some((12, 80_001_450)));
        assert_eq!(level_line("[ametadata@m3 @ 0x55c1] lavfi.astats.6.Peak_level=-24.5"), Some((3, 5, -24.5)));
        assert_eq!(level_line("[ametadata@m0 @ 0x55c1] lavfi.astats.1.Peak_level=-inf"), Some((0, 0, -90.0)));
        assert_eq!(level_line("[ametadata@lv0 @ 0x55c1] lavfi.astats.1.Peak_level=-3"), None);
        let a = meter_args(&Picks::Known { video: true, tracks: vec![(0, 0x101), (5, 0x106)] }, 7000, false);
        assert!(a.windows(2).any(|w| w == ["-map", "0:i:262"]) && a.iter().any(|x| x.contains("astats@m5") && x.contains("ametadata@m5")));
    }

    #[test]
    fn peaks_of_each_channel_at_their_timestamp() {
        let mut p = Peaks::default();
        // Track 1, a 5.1: six channels; read at the next moment.
        for (i, t) in [1000i64, 1100, 1200, 1300].iter().enumerate() {
            p.moment(1, *t);
            for ch in 0..6 {
                p.measured(1, ch, -60.0 + i as f32 * 10.0 + ch as f32);
            }
        }
        p.moment(1, 1400);
        assert_eq!(p.read(0, 1300), Vec::<f32>::new());
        // At 1250: the highest of 1100 and 1200 (the 1300 one plays from 1300).
        assert_eq!(p.read(1, 1250), vec![-40.0, -39.0, -38.0, -37.0, -36.0, -35.0]);
        assert_eq!(p.newest, Some(1300));
        // Long after, or before: silent, its channels kept.
        assert_eq!(p.read(1, 60_000), vec![-90.0; 6]);
        assert_eq!(p.read(1, 500), vec![-90.0; 6]);
    }
}
