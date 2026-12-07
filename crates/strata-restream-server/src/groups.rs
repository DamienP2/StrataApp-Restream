//! Groups (Système › Accès › Groupes): the groups of the Core (made, named and filled in the
//! Core, its directory included), and what each lets its members do in Restream
//! (`crate::roles::PERMS`), the sources they see, the file servers they send to, the Streamer's
//! destinations they stream to — kept in `groups.json`, by the Core group's id. An account gets
//! what each of its groups gives; an admin (of the servers), all. Every account can read the
//! groups' names (to share a clip with one); admins set what they give.
use std::{
    path::{Path, PathBuf},
    sync::RwLock,
};

use axum::{
    extract::{Path as UrlPath, State},
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::{
    api::{bad, not_found, require, ApiResult},
    auth::{CurrentUser, User},
    state::Shared,
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// The Core group's id.
    pub id: String,
    /// Its name in the Core (as last seen).
    #[serde(default)]
    pub name: String,
    /// Its members (accounts of the Core): told by the Core, never saved.
    #[serde(default, skip_deserializing)]
    pub members: Vec<String>,
    /// What its members may do.
    #[serde(default)]
    pub rights: Vec<String>,
    /// Always false (the groups are the Core's): kept for the interface.
    #[serde(default, skip_deserializing)]
    pub base: bool,
    /// The sources its members see (Control Room, Cut, Streamer).
    #[serde(default)]
    pub sources: Scope,
    /// The file servers its members may send clips to.
    #[serde(default)]
    pub sends: Scope,
    /// The Streamer's destinations its members may stream to.
    #[serde(default)]
    pub dests: Scope,
}

/// All of them, or these only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    #[serde(default = "yes")]
    pub all: bool,
    #[serde(default)]
    pub ids: Vec<String>,
}

fn yes() -> bool {
    true
}

impl Default for Scope {
    fn default() -> Self {
        Scope {
            all: true,
            ids: Vec::new(),
        }
    }
}

impl Scope {
    pub fn has(&self, id: &str) -> bool {
        self.all || self.ids.iter().any(|i| i == id)
    }
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("groups.json")
}

/// What each Core group gives (read at start, kept up to date): what `User::can` reads.
static ALL: RwLock<Vec<Group>> = RwLock::new(Vec::new());
static FILE: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Reads what the groups give, at start (rights of an earlier version as today's).
pub fn load(data_dir: &Path) {
    let file = path(data_dir);
    let mut all: Vec<Group> = crate::paths::read_json(&file).unwrap_or_default();
    for g in &mut all {
        g.rights = crate::roles::upgraded(&g.rights);
    }
    *ALL.write().unwrap() = all;
    *FILE.write().unwrap() = Some(file);
}

/// The Core's groups, each with what it gives here (nothing yet: no right, every source), its
/// members as the Core says.
pub fn list(_s: &Shared) -> Vec<Group> {
    let people = crate::core::core().people();
    let saved = ALL.read().unwrap().clone();
    people
        .groups
        .iter()
        .map(|cg| {
            let mut g = saved
                .iter()
                .find(|g| g.id == cg.id)
                .cloned()
                .unwrap_or_else(|| Group {
                    id: cg.id.clone(),
                    ..Default::default()
                });
            g.name = cg.name.clone();
            g.members = people
                .users
                .iter()
                .filter(|u| u.groups.contains(&cg.id))
                .map(|u| u.id.clone())
                .collect();
            g
        })
        .collect()
}

/// The groups an account is in (its Core groups).
pub fn of(user: &User) -> Vec<String> {
    user.groups.clone()
}

/// What the account may do (an admin's not counted: it may do all): its rights given by the Core
/// (`X-Strata-Rights`, the ones the server checks), else what its groups here let it do. The
/// interface shows only that: without the Core's, an account of a group given rights in the Core
/// saw "You have no rights" though the server let it in.
pub fn rights_of(user: &User) -> Vec<String> {
    let mut out: Vec<String> = match &user.rights {
        Some(given) => given.clone(),
        None => ALL
            .read()
            .unwrap()
            .iter()
            .filter(|g| user.groups.contains(&g.id))
            .flat_map(|g| g.rights.iter().cloned())
            .collect(),
    };
    let order: Vec<&str> = crate::roles::PERMS.iter().map(|p| p.0).collect();
    out.sort_by_key(|p| order.iter().position(|k| k == p).unwrap_or(usize::MAX));
    out.dedup();
    out
}

/// May one of the account's groups do this?
pub fn allows(user: &User, perm: &str) -> bool {
    any_of(user, |g| g.rights.iter().any(|r| r == perm))
}

/// Does one of the account's groups say so?
fn any_of(user: &User, f: impl Fn(&Group) -> bool) -> bool {
    ALL.read()
        .unwrap()
        .iter()
        .any(|g| user.groups.contains(&g.id) && f(g))
}

/// The key of the Core's source each recorder reads (`set_source_keys`).
static KEYS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

/// The recorders and the Core's sources they read: (recorder id, source key).
pub fn set_source_keys(keys: Vec<(String, String)>) {
    *KEYS.write().unwrap() = keys;
}

fn key_of(recorder: &str) -> Option<String> {
    KEYS.read().unwrap().iter().find(|(id, _)| id == recorder).map(|(_, k)| k.clone())
}

/// May this account see this source (an admin: all)? The Core says which (`X-Strata-Sources`);
/// an older Core: Restream's groups.
pub fn sees_source(me: &User, id: &str) -> bool {
    if me.is_admin() {
        return true;
    }
    match &me.sources {
        Some(keys) => key_of(id).is_some_and(|k| keys.contains(&k)),
        None if me.rights.is_some() => true,
        None => any_of(me, |g| g.sources.has(id)),
    }
}

/// The sources an account's groups give it (None: all of them).
pub fn sources_of(user: &User) -> Option<Vec<String>> {
    if user.rights.is_some() {
        let keys = user.sources.as_ref()?;
        let all = KEYS.read().unwrap();
        return Some(all.iter().filter(|(_, k)| keys.contains(k)).map(|(id, _)| id.clone()).collect());
    }
    let all = ALL.read().unwrap();
    let mine: Vec<&Group> = all.iter().filter(|g| user.groups.contains(&g.id)).collect();
    if mine.iter().any(|g| g.sources.all) {
        return None;
    }
    let mut ids: Vec<String> = mine
        .iter()
        .flat_map(|g| g.sources.ids.iter().cloned())
        .collect();
    ids.sort();
    ids.dedup();
    Some(ids)
}

/// May this account send clips to this file server (the right to send apart)?
pub fn may_send_to(me: &User, target: &str) -> bool {
    me.is_admin() || any_of(me, |g| g.sends.has(target))
}

/// May this account stream to this destination (the right to stream apart)?
pub fn may_stream_to(me: &User, dest: &str) -> bool {
    // The Core says which destinations Restream may use (Strata Core › Restream › Destinations).
    if me.rights.is_some() {
        return true;
    }
    me.is_admin() || any_of(me, |g| g.dests.has(dest))
}

static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn save(all: Vec<Group>) -> Result<(), String> {
    let file = FILE
        .read()
        .unwrap()
        .clone()
        .ok_or("the groups are not loaded")?;
    crate::paths::write_json(&file, &all, false).map_err(|e| e.to_string())?;
    *ALL.write().unwrap() = all;
    Ok(())
}

/// The rights known, in their order, without repeats.
fn clean_rights(list: &[String]) -> Vec<String> {
    let order: Vec<&str> = crate::roles::PERMS.iter().map(|p| p.0).collect();
    let mut out: Vec<String> = list
        .iter()
        .filter(|p| order.contains(&p.as_str()))
        .cloned()
        .collect();
    out.sort_by_key(|p| order.iter().position(|k| k == p));
    out.dedup();
    out
}

#[derive(Deserialize)]
struct Body {
    /// None: left as they are.
    #[serde(default)]
    rights: Option<Vec<String>>,
    #[serde(default)]
    sources: Option<Scope>,
    #[serde(default)]
    sends: Option<Scope>,
    #[serde(default)]
    dests: Option<Scope>,
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/groups", get(get_all))
        .route("/api/groups/{id}", put(update))
}

/// Every account sees the groups (to share a clip with one); only admins see their members and
/// what they give.
async fn get_all(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<Group>>> {
    require(me.can("stream.access"))?;
    let mut all = crate::api::blocking({
        let s = s.clone();
        move || list(&s)
    })
    .await
    .unwrap_or_default();
    if !me.is_admin() {
        for g in &mut all {
            g.members.retain(|m| *m == me.id);
            g.rights.clear();
            (g.sources, g.sends, g.dests) = Default::default();
        }
    }
    Ok(Json(all))
}

/// What a group of the Core gives here.
async fn update(
    State(s): State<Shared>,
    CurrentUser(me): CurrentUser,
    UrlPath(id): UrlPath<String>,
    Json(b): Json<Body>,
) -> ApiResult<Json<Group>> {
    require(me.is_admin())?;
    let core_groups = crate::api::blocking({
        let s = s.clone();
        move || list(&s)
    })
    .await?;
    let mut g = core_groups
        .into_iter()
        .find(|g| g.id == id)
        .ok_or_else(|| not_found("group"))?;
    if let Some(r) = &b.rights {
        g.rights = clean_rights(r);
    }
    for (to, from) in [
        (&mut g.sources, &b.sources),
        (&mut g.sends, &b.sends),
        (&mut g.dests, &b.dests),
    ] {
        if let Some(x) = from {
            *to = x.clone();
        }
    }
    {
        let _one = WRITE.lock().unwrap();
        let mut all = ALL.read().unwrap().clone();
        let saved = Group {
            members: Vec::new(),
            ..g.clone()
        };
        match all.iter_mut().find(|x| x.id == id) {
            Some(x) => *x = saved,
            None => all.push(saved),
        }
        save(all).map_err(bad)?;
    }
    tracing::info!(
        "{} changed what the group {} gives",
        me.username,
        if g.name.is_empty() { &g.id } else { &g.name }
    );
    s.changed("groups");
    // Every client asks again for its account (its rights) and redraws.
    s.changed("roles");
    Ok(Json(g))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rights_given_by_the_core_are_the_ones_shown() {
        let mut u = crate::auth::test_user("ann", false, &["g-core"]);
        u.rights = Some(vec!["clips.access".into(), "x.unknown".into()]);
        assert_eq!(rights_of(&u), vec!["clips.access".to_string(), "x.unknown".to_string()]);
        u.rights = Some(Vec::new());
        assert!(rights_of(&u).is_empty(), "the Core gives none: none");
    }

    #[test]
    fn rights_by_core_groups() {
        let dir = std::env::temp_dir().join(format!("sc-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            path(&dir),
            r#"[{"id":"g-op","name":"Op","rights":["extract.cut","extract.send","stream.view"],"sources":{"all":false,"ids":["a"]}},{"id":"g-st","rights":["stream.run"]}]"#,
        )
        .unwrap();
        load(&dir);
        let op = crate::auth::test_user("op", false, &["g-op"]);
        let st = crate::auth::test_user("st", false, &["g-st"]);
        let both = crate::auth::test_user("both", false, &["g-op", "g-st"]);
        let boss = crate::auth::test_user("boss", true, &[]);
        let none = crate::auth::test_user("none", false, &["unknown"]);
        assert!(op.can("stream.access") && !op.can("stream.run.own"), "older rights upgraded");
        // Those of LiveCut's clips and cut: not Restream's, the admins' only.
        assert!(!op.can("cut.make") && !op.can("cut.send"), "rights Restream does not declare");
        assert!(st.can("stream.run.own") && !st.can("cut.make"));
        assert!(boss.can("clips.all.delete") && sees_source(&boss, "z"));
        assert!(!none.can("cut.access") && !sees_source(&none, "a"));
        assert!(sees_source(&op, "a") && !sees_source(&op, "b"));
        assert_eq!(sources_of(&op), Some(vec!["a".to_string()]));
        assert_eq!(sources_of(&both), None, "a group with every source");
        assert!(may_stream_to(&st, "any"), "all by default");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
