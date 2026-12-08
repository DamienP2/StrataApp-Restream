//! Control Room: the broadcasts programmed on the destinations (a source sent to a destination
//! one day, or days of the week, from a time to a time, in the server's time zone), and what
//! each destination sent (the last 8 days).
//!
//! A programmed broadcast starts by itself (the live under way on its destination replaced) and
//! stops at its end, unless a person changed it meanwhile (another source sent, stopped by hand:
//! then it is theirs). A key given for a destination that wants one for each live is kept with
//! the broadcast, for the service alone.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::{Path as UrlPath, Query, State},
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    api::{bad, not_found, require, ApiResult},
    auth::{CurrentUser, User},
    recorder::{now_ms, schedule::Slot},
    state::Shared,
    streams::{Overrides, Streams},
};

/// What a destination sent, kept 8 days.
const KEEP: i64 = 8 * 86_400_000;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Broadcast {
    pub id: String,
    pub destination: String,
    pub source: String,
    /// Its name (optional): shown in the Control Room.
    pub name: String,
    /// One day (YYYY-MM-DD); empty when it repeats.
    pub date: String,
    /// Repeated on these days: 1 = Monday … 7 = Sunday.
    pub days: Vec<u8>,
    /// "HH:MM"; an end before the start means the next day.
    pub start: String,
    pub end: String,
    pub enabled: bool,
    /// Who programmed it (account id, name): the live is started in their name.
    pub by: String,
    pub by_name: String,
    /// The stream key of a destination that wants one for each live (never shown).
    pub key: String,
}

impl Broadcast {
    /// Its times, as a recorder's slot has them.
    fn slot(&self) -> Slot {
        Slot { id: self.id.clone(), recorder: self.source.clone(), name: self.name.clone(), date: self.date.clone(), days: self.days.clone(), start: self.start.clone(), end: self.end.clone(), enabled: self.enabled, by: self.by.clone() }
    }

    fn times(&self, tz: &jiff::tz::TimeZone, from: i64, to: i64) -> Vec<(i64, i64)> {
        self.slot().times(tz, from, to)
    }

    fn public(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["key"] = Value::Null;
        v["keySet"] = json!(!self.key.is_empty());
        v
    }
}

/// A live that ended: where, what, when.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Aired {
    pub destination: String,
    pub source: String,
    pub from: i64,
    pub to: i64,
}

pub struct Plan {
    path: PathBuf,
    aired_path: PathBuf,
    list: Mutex<Vec<Broadcast>>,
    aired: Mutex<Vec<Aired>>,
    /// The occurrences already started (broadcast, start): started once, whatever happens after.
    done: Mutex<HashSet<(String, i64)>>,
    /// The lives this plan started, by destination: the broadcast, its source, its end.
    mine: Mutex<HashMap<String, (String, String, i64)>>,
    pub changed: tokio::sync::Notify,
}

impl Plan {
    pub fn load(data_dir: &Path) -> Plan {
        let path = data_dir.join("broadcasts.json");
        let aired_path = data_dir.join("aired.json");
        let list = crate::paths::read_json(&path).unwrap_or_default();
        let aired = crate::paths::read_json(&aired_path).unwrap_or_default();
        Plan { path, aired_path, list: Mutex::new(list), aired: Mutex::new(aired), done: Mutex::default(), mine: Mutex::default(), changed: tokio::sync::Notify::new() }
    }

    pub fn all(&self) -> Vec<Broadcast> {
        self.list.lock().unwrap().clone()
    }

    fn save(&self, list: &[Broadcast]) -> Result<(), String> {
        // Keys: for the service alone.
        crate::paths::write_json(&self.path, list, true).map_err(|e| e.to_string())
    }

    fn put(&self, b: Broadcast) -> Result<Broadcast, String> {
        let mut list = self.list.lock().unwrap();
        match list.iter_mut().find(|x| x.id == b.id) {
            Some(x) => *x = b.clone(),
            None => list.push(b.clone()),
        }
        self.save(&list)?;
        drop(list);
        self.changed.notify_waiters();
        Ok(b)
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        let mut list = self.list.lock().unwrap();
        let n = list.len();
        list.retain(|x| x.id != id);
        if list.len() == n {
            return Err("no such broadcast".into());
        }
        self.save(&list)?;
        drop(list);
        self.changed.notify_waiters();
        Ok(())
    }

    /// A live ended: kept (a live that never went on air is not).
    pub fn aired(&self, destination: &str, source: &str, from: i64, to: i64) {
        let mut a = self.aired.lock().unwrap();
        a.retain(|x| x.to > to - KEEP);
        a.push(Aired { destination: destination.into(), source: source.into(), from, to });
        if let Err(e) = crate::paths::write_json(&self.aired_path, &*a, false) {
            tracing::warn!("{}: {e}", self.aired_path.display());
        }
    }

    /// The occurrence of a broadcast under way now.
    fn current(&self, tz: &jiff::tz::TimeZone, now: i64) -> Vec<(Broadcast, i64, i64)> {
        self.all().into_iter().filter(|b| b.enabled).filter_map(|b| b.times(tz, now, now + 1).into_iter().find(|&(a, e)| a <= now && now < e).map(|(a, e)| (b, a, e))).collect()
    }

    /// When the next occurrence starts or ends (within a day), to wake then.
    fn next_change(&self, tz: &jiff::tz::TimeZone, now: i64) -> Option<i64> {
        self.all().iter().filter(|b| b.enabled).flat_map(|b| b.times(tz, now, now + 86_400_000)).flat_map(|(a, e)| [a, e]).filter(|&t| t > now).min()
    }
}

/// Starts and stops the programmed broadcasts: at their times, and as soon as one changes.
pub fn start(streams: Arc<Streams>) {
    tokio::spawn(async move {
        loop {
            let plan = &streams.plan;
            let tz = streams.tz();
            let now = now_ms();
            tick(&streams, &tz, now);
            let wait = plan.next_change(&tz, now).map(|t| (t - now).clamp(200, 30_000)).unwrap_or(30_000);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(wait as u64)) => {}
                _ = plan.changed.notified() => {}
            }
        }
    });
}

fn tick(streams: &Arc<Streams>, tz: &jiff::tz::TimeZone, now: i64) {
    let plan = &streams.plan;
    let current = plan.current(tz, now);
    // Ended (or deleted, or changed): its live stopped, if it is still the one it started.
    let ended: Vec<(String, String)> = plan
        .mine
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, (id, src, end))| *end <= now || !current.iter().any(|(b, _, e)| &b.id == id && &b.source == src && e == end))
        .map(|(d, (_, src, _))| (d.clone(), src.clone()))
        .collect();
    for (dest, src) in ended {
        plan.mine.lock().unwrap().remove(&dest);
        if streams.source_of(&dest).as_deref() == Some(src.as_str()) {
            tracing::info!("programmed broadcast over: {}", streams.name_of(&dest));
            streams.end(&dest);
        }
    }
    for (b, a, e) in current {
        if !plan.done.lock().unwrap().insert((b.id.clone(), a)) {
            continue;
        }
        // Already sending it (after a restart, or started by hand): it stops at the end.
        if streams.source_of(&b.destination).as_deref() != Some(b.source.as_str()) {
            let o = Overrides { key: b.key.clone(), ..Default::default() };
            if let Err(e) = streams.begin_as(&b.destination, &b.source, &o, &b.by_name, &b.by) {
                tracing::warn!("programmed broadcast to {}: {e}", streams.name_of(&b.destination));
                streams.fail(&b.destination, &b.source, e);
                continue;
            }
            tracing::info!("programmed broadcast: {} (by {})", streams.name_of(&b.destination), b.by_name);
        }
        plan.mine.lock().unwrap().insert(b.destination.clone(), (b.id.clone(), b.source.clone(), e));
    }
    // Old occurrences forgotten.
    plan.done.lock().unwrap().retain(|(_, a)| *a > now - 2 * 86_400_000);
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/broadcasts", get(list).post(create)).route("/api/broadcasts/{id}", put(update).delete(remove))
}

/// May this account program (its own; or the others' too).
fn may_program(me: &User, b: &Broadcast) -> bool {
    me.can("control.slots.all") || (me.can("control.slots.own") && b.by == me.id)
}

/// May it see this destination and this source.
fn sees(me: &User, dest: &str, source: &str) -> bool {
    crate::groups::may_stream_to(me, dest) && crate::groups::sees_source(me, source)
}

#[derive(Deserialize)]
struct Range {
    from: i64,
    to: i64,
}

/// The broadcasts, their occurrences over [from, to) and what was sent then.
async fn list(State(s): State<Shared>, CurrentUser(me): CurrentUser, Query(r): Query<Range>) -> ApiResult<Json<Value>> {
    require(me.can("stream.access"))?;
    let (from, to) = (r.from, r.to.min(r.from + 40 * 86_400_000));
    let tz = s.streams.tz();
    let now = now_ms();
    let all: Vec<Broadcast> = s.streams.plan.all().into_iter().filter(|b| sees(&me, &b.destination, &b.source)).collect();
    let occ: Vec<Value> = all.iter().flat_map(|b| b.times(&tz, from, to).into_iter().map(move |(a, e)| json!({"id": b.id, "destination": b.destination, "source": b.source, "name": b.name, "start": a, "end": e, "enabled": b.enabled}))).collect();
    let next: Vec<Value> = {
        let mut n: Vec<(i64, i64, &Broadcast)> = all.iter().filter(|b| b.enabled).filter_map(|b| b.times(&tz, now, now + 8 * 86_400_000).into_iter().find(|&(_, e)| e > now).map(|(a, e)| (a, e, b))).collect();
        n.sort_by_key(|x| x.0);
        n.into_iter().map(|(a, e, b)| json!({"id": b.id, "destination": b.destination, "source": b.source, "name": b.name, "start": a, "end": e, "repeat": b.date.is_empty()})).collect()
    };
    let aired: Vec<Aired> = s.streams.plan.aired.lock().unwrap().iter().filter(|x| x.to > from && x.from < to && sees(&me, &x.destination, &x.source)).cloned().collect();
    Ok(Json(json!({
        "broadcasts": all.iter().map(Broadcast::public).collect::<Vec<_>>(),
        "occurrences": occ,
        "next": next,
        "aired": aired,
    })))
}

/// Checks a broadcast written by the interface; keeps the saved key when it is not given again.
fn check(s: &Shared, me: &User, mut b: Broadcast, old: Option<&Broadcast>) -> ApiResult<Broadcast> {
    require(sees(me, &b.destination, &b.source))?;
    let dest = s.streams.get(&b.destination).ok_or_else(|| not_found("destination"))?;
    s.recorders.get(&b.source).ok_or_else(|| not_found("source"))?;
    let slot = {
        let mut x = b.slot();
        x.recorder = b.source.clone();
        x.normalize();
        x
    };
    slot.validate().map_err(bad)?;
    b.name = slot.name;
    b.date = slot.date;
    b.days = slot.days;
    b.key = b.key.trim().to_string();
    if b.key.is_empty() || b.key == crate::recorder::MASKED {
        b.key = old.filter(|o| o.destination == b.destination).map(|o| o.key.clone()).unwrap_or_default();
    }
    if !dest.key_live {
        b.key.clear();
    } else if b.key.is_empty() && dest.protocol != "srt" {
        return Err(bad("give the stream key of this live"));
    }
    // A destination sends one source at a time: no two broadcasts at once on it.
    let tz = s.streams.tz();
    let now = now_ms();
    let mine = b.times(&tz, now - 86_400_000, now + 15 * 86_400_000);
    for o in s.streams.plan.all().iter().filter(|o| o.id != b.id && o.destination == b.destination && o.enabled) {
        if o.times(&tz, now - 86_400_000, now + 15 * 86_400_000).iter().any(|&(a, e)| mine.iter().any(|&(c, d)| a < d && c < e)) {
            return Err(bad("another broadcast is programmed at this time on this destination"));
        }
    }
    Ok(b)
}

async fn create(State(s): State<Shared>, CurrentUser(me): CurrentUser, Json(mut b): Json<Broadcast>) -> ApiResult<Json<Value>> {
    require(me.can("control.slots.own") || me.can("control.slots.all"))?;
    b.id = crate::api::new_id();
    b.by = me.id.clone();
    b.by_name = me.username.clone();
    let b = check(&s, &me, b, None)?;
    let b = s.streams.plan.put(b).map_err(bad)?;
    tracing::info!("{} programmed a broadcast to {}", me.username, s.streams.name_of(&b.destination));
    s.changed("broadcasts");
    Ok(Json(b.public()))
}

async fn update(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(id): UrlPath<String>, Json(mut b): Json<Broadcast>) -> ApiResult<Json<Value>> {
    let old = s.streams.plan.all().into_iter().find(|x| x.id == id).ok_or_else(|| not_found("broadcast"))?;
    require(may_program(&me, &old) && sees(&me, &old.destination, &old.source))?;
    b.id = id;
    b.by = old.by.clone();
    b.by_name = old.by_name.clone();
    let b = check(&s, &me, b, Some(&old))?;
    let b = s.streams.plan.put(b).map_err(bad)?;
    s.changed("broadcasts");
    Ok(Json(b.public()))
}

async fn remove(State(s): State<Shared>, CurrentUser(me): CurrentUser, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let old = s.streams.plan.all().into_iter().find(|x| x.id == id).ok_or_else(|| not_found("broadcast"))?;
    require(may_program(&me, &old) && sees(&me, &old.destination, &old.source))?;
    s.streams.plan.delete(&id).map_err(bad)?;
    s.changed("broadcasts");
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aired_kept_8_days() {
        let dir = std::env::temp_dir().join(format!("rs-bc-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = Plan::load(&dir);
        p.aired("d", "s", 0, 1000);
        p.aired("d", "s", KEEP + 5000, KEEP + 6000);
        assert_eq!(p.aired.lock().unwrap().len(), 1);
        assert_eq!(Plan::load(&dir).aired.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn current_and_next() {
        let dir = std::env::temp_dir().join(format!("rs-bc2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = Plan::load(&dir);
        let tz = jiff::tz::TimeZone::UTC;
        // 2026-11-16 is a Monday; 1_794_787_200_000 is its midnight (UTC).
        let day = 1_794_787_200_000;
        p.put(Broadcast { id: "a".into(), destination: "d".into(), source: "s".into(), days: vec![1], start: "10:00".into(), end: "11:00".into(), enabled: true, ..Default::default() }).unwrap();
        assert_eq!(p.current(&tz, day + 10 * 3_600_000 + 5).len(), 1);
        assert!(p.current(&tz, day + 11 * 3_600_000).is_empty());
        assert_eq!(p.next_change(&tz, day), Some(day + 10 * 3_600_000));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn across_midnight() {
        let dir = std::env::temp_dir().join(format!("rs-bc3-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = Plan::load(&dir);
        let tz = jiff::tz::TimeZone::UTC;
        // Monday 2026-11-16, 23:30 → Tuesday 01:00.
        let day = 1_794_787_200_000;
        let h = 3_600_000;
        p.put(Broadcast { id: "n".into(), destination: "d".into(), source: "s".into(), name: "Nuit".into(), days: vec![1], start: "23:30".into(), end: "01:00".into(), enabled: true, ..Default::default() }).unwrap();
        assert_eq!(p.all()[0].times(&tz, day, day + 2 * 86_400_000), vec![(day + 23 * h + h / 2, day + 25 * h)]);
        // Still on air on Tuesday after midnight, over at 01:00.
        assert_eq!(p.current(&tz, day + 24 * h + h / 2).len(), 1);
        assert!(p.current(&tz, day + 25 * h).is_empty());
        assert_eq!(p.next_change(&tz, day + 24 * h), Some(day + 25 * h));
        let _ = std::fs::remove_dir_all(dir);
    }
}
