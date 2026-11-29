//! What a network source's packets showed, as counted by the server beside FFmpeg. The Core
//! receives the network streams now: the counts stay empty, the journal says nothing of them.
use std::sync::atomic::{AtomicU64, Ordering};

/// What the witness counted, per kind.
#[derive(Default)]
pub struct Counts {
    /// Datagrams received.
    pub seen: AtomicU64,
    /// Packets missing (MPEG-TS: continuity counter jumps; RTP: numbers that never came).
    pub missing: AtomicU64,
    /// Packets sent twice.
    pub twice: AtomicU64,
    /// TS packets the source marks in error (transport error indicator).
    pub marked: AtomicU64,
    /// RTP datagrams that came after a later one (out of order).
    pub reordered: AtomicU64,
    /// The moments packets were missing at (losses less than 100 ms apart are one moment), and
    /// the most packets missing in one of them.
    pub events: AtomicU64,
    pub worst: AtomicU64,
}

/// A count of what a datagram (or ten minutes) showed.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Seen {
    pub missing: u64,
    pub twice: u64,
    pub marked: u64,
    pub reordered: u64,
    /// Moments of loss, and the most packets missing in one (the witness's counts only).
    pub events: u64,
    pub worst: u64,
}

impl Counts {
    /// The datagrams and what they showed since the last call.
    pub fn take(&self) -> (u64, Seen) {
        let t = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
        (
            t(&self.seen),
            Seen {
                missing: t(&self.missing),
                twice: t(&self.twice),
                marked: t(&self.marked),
                reordered: t(&self.reordered),
                events: t(&self.events),
                worst: t(&self.worst),
            },
        )
    }
}
