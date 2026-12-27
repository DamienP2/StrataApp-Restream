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
pub static PERMS: [(&str, &str, &str, &str); 8] = [
    ("stream.access", "Streamer", "", "Access"),
    ("stream.mixer", "Streamer", "", "Control the mixer"),
    ("stream.slates", "Streamer", "", "Manage the images"),
    ("stream.pages", "Streamer", "", "Pilot the web pages"),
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

    /// Les droits de la fiche (`strata-app.toml`), dans leur ordre.
    fn manifest() -> Vec<String> {
        let mut in_right = false;
        let mut out = Vec::new();
        for l in include_str!("../../../strata-app.toml").lines().map(str::trim) {
            if l.starts_with('[') {
                in_right = l == "[[rights]]";
            } else if let Some(id) = l.strip_prefix("id = \"").filter(|_| in_right) {
                out.push(id.trim_end_matches('"').to_string());
            }
        }
        out
    }

    /// Ce que le code demande vraiment : chaque `can("…")` des sources.
    fn asked() -> std::collections::BTreeSet<String> {
        fn read(dir: &std::path::Path, out: &mut std::collections::BTreeSet<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    read(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    // Sans les tests, à la fin de chaque fichier.
                    let text = std::fs::read_to_string(&p).unwrap();
                    let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
                    out.extend(code.split(".can(\"").skip(1).filter_map(|x| x.split_once('"')).map(|x| x.0.to_string()));
                }
            }
        }
        let mut out = std::collections::BTreeSet::new();
        read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    /// Ceux que Restream tient encore du code de LiveCut (clips, découpe, régie) : pas dans la
    /// fiche, donc aux administrateurs seulement (`User::can`).
    const LIVECUT: [&str; 10] = ["clips.access", "clips.all.upload", "clips.own.upload", "control.access", "control.rec.start", "control.rec.stop", "control.rec.stop.own", "cut.make", "cut.send", "cut.view"];

    #[test]
    fn the_rights_of_the_manifest_are_the_ones_asked() {
        let said = manifest();
        assert_eq!(said, all(), "the manifest and PERMS, in the same order");
        let said: std::collections::BTreeSet<String> = said.into_iter().collect();
        let asked = asked();
        assert!(said.is_subset(&asked), "each right of the manifest is asked: {:?}", said.difference(&asked));
        let rest: Vec<&String> = asked.difference(&said).collect();
        assert_eq!(rest, LIVECUT, "each right asked is in the manifest");
        // Given all the same: nothing, but to an admin.
        let mut u = crate::auth::test_user("ann", false, &[]);
        u.rights = Some(LIVECUT.map(String::from).to_vec());
        assert!(LIVECUT.iter().all(|r| !u.can(r)));
    }

    /// Le programme, les cartons, les pages web : trois droits, aucun n'en donne un autre.
    #[test]
    fn the_programme_the_images_and_the_pages_apart() {
        let u = |r: &str| crate::auth::User { rights: Some(vec!["stream.access".into(), r.into()]), ..crate::auth::test_user("ann", false, &[]) };
        let three = ["stream.mixer", "stream.slates", "stream.pages"];
        for r in three {
            assert!(three.iter().all(|x| u(r).can(x) == (*x == r)), "{r}");
        }
    }
}
