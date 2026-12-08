//! What an account may do, function by function (Système › Accès › Autorisations). An admin may
//! do everything (and alone the Système pages); the others get what their groups give
//! (`crate::groups`).
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

use crate::{
    api::{require, ApiResult},
    auth::CurrentUser,
    state::Shared,
};

/// The rights, in the order shown, each with its part of the app, the clips' "theirs" / "the
/// others'" (else empty), and what it lets do (English).
pub static PERMS: [(&str, &str, &str, &str); 6] = [
    ("stream.access", "Streamer", "", "Access"),
    ("stream.mixer", "Streamer", "", "Control the mixer"),
    ("stream.run.own", "Streamer", "", "Start and stop their streams"),
    ("stream.run.all", "Streamer", "", "Start and stop the others' streams"),
    ("control.slots.own", "Control Room", "", "Program their broadcasts"),
    ("control.slots.all", "Control Room", "", "Program the others' broadcasts"),
];

/// A right of an earlier version as today's (today's as itself): nothing allowed is taken away.
pub fn upgrade(p: &str) -> &'static [&'static str] {
    match p {
        "schedule.view" => &["control.access"],
        "schedule.rec" => &["control.rec.start", "control.rec.stop"],
        "schedule.edit" => &["control.slots.own", "control.slots.all"],
        "extract.view" => &["cut.access", "cut.view"],
        "extract.cut" => &["cut.make"],
        "extract.send" => &["cut.send", "clips.own.upload"],
        "clips.view" => &["clips.access", "clips.own.view", "clips.own.download"],
        "clips.all" => &["clips.all.view", "clips.all.download"],
        "clips.share" => &["clips.own.share"],
        "clips.delete" => &["clips.own.delete"],
        "stream.view" => &["stream.access"],
        "stream.program" | "stream.pilot" => &["stream.mixer"],
        "stream.run" => &["stream.run.own", "stream.run.all"],
        _ => match PERMS.iter().find(|x| x.0 == p) {
            Some(x) => std::slice::from_ref(&x.0),
            None => &[],
        },
    }
}

/// Rights of any version as today's, in their order, without repeats.
pub fn upgraded(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = list.iter().flat_map(|p| upgrade(p).iter().map(|s| s.to_string())).collect();
    let order: Vec<&str> = PERMS.iter().map(|p| p.0).collect();
    out.sort_by_key(|p| order.iter().position(|k| k == p));
    out.dedup();
    out
}

/// A right Restream declares to the Core (`strata-app.toml`, the same as `PERMS`).
pub fn declared(p: &str) -> bool {
    PERMS.iter().any(|x| x.0 == p)
}

/// Every right (an admin's).
pub fn all() -> Vec<String> {
    PERMS.iter().map(|p| p.0.to_string()).collect()
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/roles", get(catalogue))
}

/// The rights there are (the Autorisations page; each group's are in `/api/groups`).
async fn catalogue(CurrentUser(me): CurrentUser) -> ApiResult<Json<Value>> {
    require(me.is_admin())?;
    Ok(Json(json!({ "perms": PERMS.iter().map(|(key, part, sub, label)| json!({"key": key, "part": part, "sub": sub, "label": label})).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades() {
        assert_eq!(upgraded(&["stream.pilot".into(), "stream.program".into(), "stream.view".into()]), vec!["stream.access", "stream.mixer"]);
        assert!(upgraded(&["nonsense".into()]).is_empty());
    }
}
