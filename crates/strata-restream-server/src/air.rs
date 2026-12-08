//! Les enregistrements en cours de Strata Air. Un recorder d'Air enregistre toujours une source du
//! Core (son relais, que le Core ne sert qu'aux entrées qui ont une image) : une source que
//! Restream a déjà. Elle n'est pas dupliquée : elle est marquée REC dans la liste, avec le nom du
//! clip d'Air, et se diffuse comme les autres, en direct.
//!
//! Air dit ce qu'il enregistre sur la machine (`GET /strata/recording`), relu chaque seconde ; il se
//! trouve par le Core (`/api/mos/device` : son adresse par adresse IP est son port + 10 000). Air
//! arrêté ou absent : plus rien n'est marqué.
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    recorder::{Manager, Protocol},
    state::{Audience, Events},
};

/// Un enregistrement d'Air : la source du Core, le nom du clip.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
struct Recording {
    source: String,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Answer {
    recording: Vec<Recording>,
}

/// Ce qui est marqué REC : `[{"id": <source de Restream>, "names": [<clips d'Air>]}]`.
static NOW: Mutex<Vec<Value>> = Mutex::new(Vec::new());

/// Pour le `hello` des pages.
pub fn json() -> Value {
    Value::Array(NOW.lock().unwrap().clone())
}

/// Le port local d'Air, lu dans le Core (gardé une minute, ou 10 s s'il n'y est pas).
fn port() -> Option<u16> {
    static P: Mutex<Option<(Instant, Option<u16>)>> = Mutex::new(None);
    if let Some((t, p)) = *P.lock().unwrap() {
        if t.elapsed() < Duration::from_secs(if p.is_some() { 60 } else { 10 }) {
            return p;
        }
    }
    let p = crate::core::core().get("/api/mos/device?at=127.0.0.1").ok().and_then(|v| port_of(&v));
    *P.lock().unwrap() = Some((Instant::now(), p));
    p
}

/// Le port d'Air dans la réponse du Core : celui de son adresse par adresse IP, moins 10 000.
fn port_of(device: &Value) -> Option<u16> {
    let base = device["connectors"].as_array()?.iter().find(|c| c["id"] == "air")?["base"].as_str()?;
    let port: u16 = base.trim_end_matches('/').rsplit(':').next()?.parse().ok()?;
    port.checked_sub(10_000)
}

/// Ce qu'Air enregistre en ce moment (rien s'il ne répond pas).
fn fetch(agent: &ureq::Agent) -> Vec<Recording> {
    let Some(port) = port() else { return Vec::new() };
    let Ok(mut res) = agent.get(&format!("http://127.0.0.1:{port}/strata/recording")).call() else { return Vec::new() };
    if !res.status().is_success() {
        return Vec::new();
    }
    let text = res.body_mut().read_to_string().unwrap_or_default();
    serde_json::from_str::<Answer>(&text).map(|a| a.recording).unwrap_or_default()
}

/// Les sources de Restream enregistrées par Air, avec les noms de leurs clips.
fn marks(recs: &Manager, list: &[Recording]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for r in recs.recs() {
        let c = r.config();
        if c.protocol != Protocol::Core {
            continue;
        }
        let names: Vec<&str> = list.iter().filter(|x| x.source == c.url).map(|x| x.name.as_str()).collect();
        if !names.is_empty() {
            out.push(json!({"id": r.id, "names": names}));
        }
    }
    out.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    out
}

/// Relit Air chaque seconde ; les pages l'apprennent quand ça change (`{"type": "air"}`).
pub fn start(recs: Arc<Manager>, events: Events) {
    tokio::spawn(async move {
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(1))).http_status_as_error(false).build().into();
        loop {
            let a = agent.clone();
            let list = tokio::task::spawn_blocking(move || fetch(&a)).await.unwrap_or_default();
            let now = marks(&recs, &list);
            let changed = {
                let mut m = NOW.lock().unwrap();
                let changed = *m != now;
                *m = now.clone();
                changed
            };
            if changed {
                events.send(Audience::All, json!({"type": "air", "recording": now}));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_of_air() {
        let v = json!({"connectors": [{"id": "livecut", "base": "http://127.0.0.1:18199/"}, {"id": "air", "base": "https://10.0.0.5:18105/"}]});
        assert_eq!(port_of(&v), Some(8105));
        assert_eq!(port_of(&json!({"connectors": []})), None);
        assert_eq!(port_of(&json!({"connectors": [{"id": "air", "base": "https://air.srv.local/"}]})), None);
    }
}
