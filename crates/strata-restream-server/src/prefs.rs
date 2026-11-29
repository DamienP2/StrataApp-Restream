//! Per-user choices: the display preferences (spec § 5.9). The language and the theme are the
//! Core's (each account chooses them in the cockpit).
use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

use crate::{
    api::{bad, blocking, internal, ApiResult},
    auth::CurrentUser,
    state::Shared,
};

const MAX_KEY: usize = 200;
const MAX_TOTAL: usize = 256 << 10;

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/me/display", get(get_display).patch(patch_display))
}

pub fn path(data_dir: &Path, user_id: &str) -> PathBuf {
    data_dir.join("prefs").join(format!("{user_id}.json"))
}

fn read(path: &Path) -> Map<String, Value> {
    crate::paths::read_json(path).unwrap_or_default()
}

async fn get_display(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Map<String, Value>>> {
    let p = path(&s.data_dir, &me.id);
    Ok(Json(blocking(move || read(&p)).await?))
}

/// Merges `changes` into `prefs` (`null` deletes); checks the limits.
pub fn merge(prefs: &mut Map<String, Value>, changes: Map<String, Value>) -> Result<(), String> {
    for (k, v) in changes {
        if k.is_empty() || k.chars().count() > MAX_KEY {
            return Err(format!("a key has 1 to {MAX_KEY} characters"));
        }
        if v.is_null() {
            prefs.remove(&k);
        } else {
            prefs.insert(k, v);
        }
    }
    if serde_json::to_vec(prefs).map(|d| d.len()).unwrap_or(0) > MAX_TOTAL {
        return Err("the display preferences are too large (256 KB at most)".into());
    }
    Ok(())
}

async fn patch_display(State(s): State<Shared>, CurrentUser(me): CurrentUser, Json(changes): Json<Map<String, Value>>) -> ApiResult<StatusCode> {
    // One writer at a time.
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _g = LOCK.lock().await;
    let p = path(&s.data_dir, &me.id);
    blocking(move || -> Result<(), (StatusCode, String)> {
        let mut prefs = read(&p);
        merge(&mut prefs, changes).map_err(bad)?;
        crate::paths::write_json(&p, &prefs, false).map_err(internal)
    })
    .await??;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merging() {
        let mut p = Map::new();
        let m = |v: Value| v.as_object().unwrap().clone();
        merge(&mut p, m(json!({"a": 1, "b": {"x": true}}))).unwrap();
        merge(&mut p, m(json!({"a": null, "c": "z"}))).unwrap();
        assert_eq!(Value::Object(p.clone()), json!({"b": {"x": true}, "c": "z"}));
        assert!(merge(&mut p, m(json!({ "k".repeat(201): 1 }))).is_err());
        assert!(merge(&mut p, m(json!({"big": "x".repeat(300_000)}))).is_err());
    }
}
