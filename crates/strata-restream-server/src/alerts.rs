//! Alerts: what goes wrong told to the Core (`POST /api/health/alerts/app`), which sends them
//! with its own (Santé › Alertes: webhook, e-mail, SNMP) once they have lasted its delay, and says
//! when they are over.
//!
//! Every 5 s the server's state is looked at: a source that should be received and is not, a
//! picture black or frozen, silence, a live lost on its way or that could not start, a disk
//! almost full, a loop cut short for room, the server started again after stopping unexpectedly.
use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::{
    recorder::{now_ms, Manager, State as RecState},
    streams::Streams,
};

/// What happened once (a live that could not start, a restart) stays declared this long: the
/// Core tells it once it has lasted its delay.
const ONCE_MS: i64 = 10 * 60_000;

/// A problem seen now: its key (one per thing), and how to say it, then that it is over.
struct Seen {
    key: String,
    text: String,
    over: String,
}

/// Watches the server's state; started once, outside the web server's restarts.
pub fn start(data_dir: std::path::PathBuf, recorders: Arc<Manager>, streams: Arc<Streams>) {
    tokio::spawn(async move {
        // Declared to the Core: key → (its "over" text, until when for a one-time event).
        let mut told: HashMap<String, (String, Option<i64>)> = HashMap::new();
        let mut restart_told = false;
        let mut failed_seen: HashMap<String, i64> = HashMap::new();
        let mut first = true;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let now = now_ms();
            let mut seen: Vec<Seen> = Vec::new();
            let mut once: Vec<Seen> = Vec::new();

            // The sources that should be received.
            for r in recorders.shown() {
                let c = r.config();
                let st = r.status.lock().unwrap().clone();
                let wanted = c.enabled
                    || st.slot.is_some()
                    || r.streams.load(std::sync::atomic::Ordering::Relaxed) > 0;
                if wanted && matches!(st.state, RecState::Nosignal | RecState::Error) {
                    let why = if st.state == RecState::Error && !st.message.is_empty() {
                        format!(" ({})", st.message)
                    } else {
                        String::new()
                    };
                    seen.push(Seen {
                        key: format!("signal:{}", c.id),
                        text: format!("{} : la source n’est plus reçue{why}", c.name),
                        over: format!("{} : la source est de nouveau reçue", c.name),
                    });
                }
                if st.state == RecState::Recording {
                    for (k, since, word) in [
                        ("black", st.black_since, "image noire"),
                        ("frozen", st.frozen_since, "image figée"),
                        ("silent", st.silent_since, "silence"),
                    ] {
                        if since.is_some() {
                            seen.push(Seen {
                                key: format!("{k}:{}", c.id),
                                text: format!("{} : {word}", c.name),
                                over: format!("{} : fin de « {word} »", c.name),
                            });
                        }
                    }
                }
                if st.space_limited {
                    seen.push(Seen {
                        key: format!("space:{}", c.id),
                        text: format!(
                            "{} : sa boucle est raccourcie faute de place sur le disque",
                            c.name
                        ),
                        over: format!("{} : sa boucle a de nouveau toute sa durée", c.name),
                    });
                }
            }

            // The lives.
            let list = streams.json();
            for s in list.as_array().into_iter().flatten() {
                let dest = s["destination"].as_str().unwrap_or_default().to_string();
                let label = format!(
                    "{} → {}",
                    name_of(&recorders, s["source"].as_str().unwrap_or_default()),
                    streams.name_of(&dest)
                );
                let message = s["message"].as_str().unwrap_or_default();
                match s["state"].as_str().unwrap_or_default() {
                    "retrying" => seen.push(Seen {
                        key: format!("stream:{dest}"),
                        text: format!("Diffusion {label} coupée : {message}"),
                        over: format!("Diffusion {label} rétablie"),
                    }),
                    "failed" => {
                        let at = s["started"].as_i64().unwrap_or(now);
                        // Each failure told once.
                        if failed_seen.get(&dest) != Some(&at) {
                            failed_seen.insert(dest.clone(), at);
                            if !first {
                                once.push(Seen {
                                    key: format!("failed:{dest}"),
                                    text: format!(
                                        "Diffusion {label} : n’a pas pu démarrer ({message})"
                                    ),
                                    over: String::new(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }

            // The disks of the loops and the clips.
            let dirs = [recorders.recordings_dir(), data_dir.join("clips")];
            let full = dirs
                .iter()
                .map(|d| crate::health::disk(d))
                .filter(|&(t, _)| t > 0)
                .map(|(t, f)| (t - f.min(t)) as f64 / t as f64 * 100.0)
                .fold(0.0_f64, f64::max);
            if full >= 95.0 {
                seen.push(Seen {
                    key: "disk".into(),
                    text: format!("Disque presque plein : {full:.0} %"),
                    over: "Le disque a de nouveau de la place".into(),
                });
            }

            // Started again after stopping unexpectedly (told once, at the start).
            if !restart_told && crate::health::crashed_before() {
                restart_told = true;
                once.push(Seen {
                    key: "restart".into(),
                    text: "Strata Restream a redémarré après un arrêt inattendu".into(),
                    over: String::new(),
                });
            }
            first = false;

            // What to declare, what is over.
            let mut out: Vec<(String, String, String, bool)> = Vec::new();
            for s in &seen {
                if !told.contains_key(&s.key) {
                    told.insert(s.key.clone(), (s.over.clone(), None));
                    out.push((s.key.clone(), s.text.clone(), s.over.clone(), true));
                }
            }
            for s in once {
                told.insert(s.key.clone(), (String::new(), Some(now + ONCE_MS)));
                out.push((s.key, s.text, s.over, true));
            }
            let keys: Vec<String> = told.keys().cloned().collect();
            for k in keys {
                let (over, until) = told[&k].clone();
                let gone = match until {
                    Some(t) => now >= t,
                    None => !seen.iter().any(|s| s.key == k),
                };
                if gone {
                    told.remove(&k);
                    out.push((k, String::new(), over, false));
                }
            }
            if !out.is_empty() {
                tokio::task::spawn_blocking(move || {
                    let core = crate::core::core();
                    for (key, text, over, active) in out {
                        if let Err(e) = core.alert(&key, &text, &over, active) {
                            tracing::warn!("alert {key}: {e}");
                        }
                    }
                });
            }
        }
    });
}

fn name_of(m: &Manager, id: &str) -> String {
    m.get(id)
        .map(|r| r.config().name)
        .unwrap_or_else(|| id.to_string())
}
