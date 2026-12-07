//! What Restream tells the Core about its own settings (Strata Core › Restream): the sections, their
//! fields and their values (`GET /strata/settings`), the values changed (`PUT`); and the Core saying
//! that what it sets changed (`POST /strata/changed`). Restream has no settings pages of its own:
//! they are all in the Core (docs/APPLIS.md of the Core).
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{
    api::{blocking, internal, require, ApiResult},
    auth::CurrentUser,
    state::Shared,
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/strata/settings", get(get_settings).put(put_settings))
        .route("/strata/changed", post(changed))
        .route("/strata/mos/channels", get(mos_channels))
}

/// The destinations, for the control rooms of the newsroom: the Core lists them with the
/// connectors, and a control room keeps the ones it streams to.
async fn mos_channels(State(s): State<Shared>) -> Json<Value> {
    let mut list: Vec<(String, String)> = s.streams.list().into_iter().map(|d| (d.id, d.name)).collect();
    list.sort_by_key(|d| d.1.to_lowercase());
    Json(json!({ "channels": list.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>() }))
}

/// The Core changed what it sets for Restream (rights, groups, access, destinations): what it said
/// is read again at the next use, and the open pages reconnect, each with its person's rights as
/// they are now, without being reloaded. What runs (a live) goes on: only what is asked from now
/// on is checked against the new rights.
async fn changed(State(s): State<Shared>) -> StatusCode {
    crate::core::core().forget();
    crate::streams::forget_core_destinations();
    s.changed("destinations");
    crate::ws::reconnect_all(&s);
    StatusCode::NO_CONTENT
}

fn w(fr: bool, en: &'static str, fr_text: &'static str) -> &'static str {
    if fr { fr_text } else { en }
}

fn doc(s: &Shared, fr: bool) -> Value {
    let cfg = s.config.load();
    json!({ "sections": [{
        "id": "lecture",
        "name": w(fr, "Playback", "Lecture"),
        "icon": "monitor-play",
        "description": w(fr, "How the live is shown in Restream. What is sent does not depend on it.", "Comment le direct est montré dans Restream. Ce qui est envoyé n’en dépend pas."),
        "cards": [{
            "title": w(fr, "The live shown in the app", "Le direct montré dans l’appli"),
            "icon": "monitor-play",
            "fields": [
                { "key": "liveDelay.enabled", "type": "switch", "label": w(fr, "A fixed delay behind the source", "Un retard fixe derrière la source"), "value": cfg.live_delay.enabled,
                  "hint": w(fr, "Off: as near the source as the player can (about 7 s).", "Coupé : au plus près de la source (environ 7 s).") },
                { "key": "liveDelay.seconds", "type": "number", "label": w(fr, "Delay", "Retard"), "unit": "s", "min": 3, "max": 60, "step": 1, "value": cfg.live_delay.seconds,
                  "hint": w(fr, "More delay: fewer pauses when the network is uneven.", "Plus de retard : moins de pauses quand le réseau est irrégulier.") },
            ],
        }],
    }]})
}

fn speaks_french(me: &crate::auth::User) -> bool {
    me.lang.is_empty() || me.lang.starts_with("fr")
}

async fn get_settings(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Value>> {
    require(me.is_admin())?;
    Ok(Json(doc(&s, speaks_french(&me))))
}

#[derive(Deserialize)]
struct Put {
    #[serde(default)]
    values: Map<String, Value>,
}

fn bad_field(text: &str) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, json!({ "error": text }).to_string())
}

async fn put_settings(State(s): State<Shared>, CurrentUser(me): CurrentUser, Json(b): Json<Put>) -> ApiResult<Json<Value>> {
    require(me.is_admin())?;
    let fr = speaks_french(&me);
    let mut cfg = (**s.config.load()).clone();
    for (k, v) in &b.values {
        match k.as_str() {
            "liveDelay.enabled" => cfg.live_delay.enabled = v.as_bool().unwrap_or(cfg.live_delay.enabled),
            "liveDelay.seconds" => {
                let n = v.as_f64().ok_or_else(|| bad_field(w(fr, "The delay is a number of seconds", "Le retard est un nombre de secondes")))?;
                if !(3.0..=60.0).contains(&n) {
                    return Err(bad_field(w(fr, "The delay is 3 to 60 s", "Le retard va de 3 à 60 s")));
                }
                cfg.live_delay.seconds = n;
            }
            _ => {}
        }
    }
    cfg.normalize();
    let data = s.data_dir.clone();
    let c = cfg.clone();
    blocking(move || c.save(&data)).await?.map_err(internal)?;
    s.config.store(std::sync::Arc::new(cfg));
    s.changed("config");
    tracing::info!("settings changed by {} (in the Core)", me.username);
    Ok(Json(doc(&s, fr)))
}
