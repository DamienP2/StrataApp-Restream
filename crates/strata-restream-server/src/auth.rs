//! Qui fait la requête : le Core l'a vérifié et le dit par ses en-têtes (`X-Strata-*`, voir
//! `docs/APPLIS.md` du Core). Restream n'a plus ni comptes, ni mots de passe, ni sessions : les
//! comptes, les groupes, la connexion (et l'annuaire) sont ceux du Core. Un administrateur des
//! serveurs est administrateur de Restream ; les autres ont ce que leurs groupes du Core reçoivent
//! dans Restream (Système › Accès › Groupes).
use axum::{
    extract::{FromRequestParts, State},
    http::{request::Parts, HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;

use crate::state::Shared;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    /// Everything: recorders, rights, system.
    Admin,
    /// What its groups give.
    Viewer,
}

#[derive(Clone, Debug, Default)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    /// Administrateur des serveurs (`X-Strata-Admin`).
    pub admin: bool,
    /// Ses groupes du Core (`X-Strata-Groups`).
    pub groups: Vec<String>,
    /// "en" | "fr"; empty = the browser's.
    pub lang: String,
    /// "dark" | "light" | "system"; empty = dark.
    pub theme: String,
    /// Its rights in Restream, given by the Core (`X-Strata-Rights`); None: a Core that does not
    /// say them (Restream's own groups then).
    pub rights: Option<Vec<String>>,
    /// The sources of the Core it may use (`X-Strata-Sources`); None: all of them.
    pub sources: Option<Vec<String>>,
}

/// Un en-tête encodé en pourcentage.
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn header(h: &HeaderMap, k: &str) -> Option<String> {
    h.get(k).and_then(|v| v.to_str().ok()).map(str::to_string)
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.admin
    }
    pub fn role(&self) -> Role {
        if self.admin {
            Role::Admin
        } else {
            Role::Viewer
        }
    }
    /// May this account do this (`crate::roles::PERMS`)? An admin may do everything; the others
    /// what their groups give, among the rights Restream declares (`strata-app.toml`): one it does
    /// not declare (those of the clips, the cut, the control room, kept from LiveCut) is the admins'.
    pub fn can(&self, perm: &str) -> bool {
        if self.is_admin() {
            return true;
        }
        if !crate::roles::declared(perm) {
            return false;
        }
        match &self.rights {
            Some(r) => r.iter().any(|x| x == perm),
            None => crate::groups::allows(self, perm),
        }
    }
    /// Makes clips.
    pub fn can_extract(&self) -> bool {
        self.can("cut.make")
    }
    pub fn name(&self) -> &str {
        if self.display_name.is_empty() {
            &self.username
        } else {
            &self.display_name
        }
    }
    pub fn public(&self) -> PublicUser {
        PublicUser::from(self)
    }

    /// La personne que le Core dit (None : pas d'en-têtes, la requête ne vient pas du Core).
    pub fn from_headers(h: &HeaderMap) -> Option<User> {
        let id = header(h, "x-strata-user-id").filter(|v| !v.is_empty())?;
        Some(User {
            id,
            username: decode(&header(h, "x-strata-user").unwrap_or_default()),
            display_name: decode(&header(h, "x-strata-user-name").unwrap_or_default()),
            admin: header(h, "x-strata-admin").as_deref() == Some("1"),
            groups: header(h, "x-strata-groups")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(str::to_string)
                .collect(),
            lang: header(h, "x-strata-lang").unwrap_or_default(),
            theme: header(h, "x-strata-theme").unwrap_or_default(),
            rights: header(h, "x-strata-rights").map(|v| v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()),
            sources: header(h, "x-strata-sources").filter(|v| v.trim() != "*").map(|v| v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(decode).collect()),
        })
    }

    /// Restream lancé à part, pour le développement (`STRATA_RESTREAM_DEV=1`) : un administrateur.
    fn dev() -> Option<User> {
        std::env::var("STRATA_RESTREAM_DEV")
            .is_ok_and(|v| v == "1")
            .then(|| User {
                id: "dev".into(),
                username: "dev".into(),
                display_name: "Développement".into(),
                admin: true,
                ..User::default()
            })
    }

    /// Un compte du Core, tel que la liste du Core le donne.
    pub fn of_person(p: &crate::core::Person) -> User {
        User {
            id: p.id.clone(),
            username: p.username.clone(),
            display_name: p.name.clone(),
            admin: p.admin,
            groups: p.groups.clone(),
            ..User::default()
        }
    }
}

/// A user as the API sends it.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub disabled: bool,
    pub lang: String,
    pub theme: String,
    pub sso: bool,
    pub role_fixed: bool,
    /// What its groups let it do (an admin: everything); the interface shows only that.
    pub perms: Vec<String>,
    /// The groups it is in.
    pub groups: Vec<String>,
    /// The sources it sees (null: all).
    pub sources: Option<Vec<String>>,
}

impl From<&User> for PublicUser {
    fn from(u: &User) -> Self {
        PublicUser {
            id: u.id.clone(),
            username: u.username.clone(),
            display_name: u.name().to_string(),
            role: u.role(),
            disabled: false,
            lang: u.lang.clone(),
            theme: u.theme.clone(),
            sso: false,
            role_fixed: false,
            perms: if u.is_admin() {
                crate::roles::all()
            } else {
                crate::groups::rights_of(u)
            },
            groups: crate::groups::of(u),
            sources: if u.is_admin() {
                None
            } else {
                crate::groups::sources_of(u)
            },
        }
    }
}

/// Les comptes du Core (pour montrer qui a fait quoi) : la liste du Core, gardée un instant.
#[derive(Default)]
pub struct Auth;

impl Auth {
    pub fn users(&self) -> Vec<User> {
        crate::core::core()
            .people()
            .users
            .iter()
            .map(User::of_person)
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<User> {
        crate::core::core()
            .people()
            .users
            .iter()
            .find(|u| u.id == id)
            .map(User::of_person)
    }
}

/// The signed-in user (as the Core says), else 401.
pub struct CurrentUser(pub User);

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser {
    type Rejection = (StatusCode, String);
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        User::from_headers(&parts.headers)
            .or_else(User::dev)
            .map(CurrentUser)
            .ok_or((
                StatusCode::UNAUTHORIZED,
                "open Strata Restream from Strata Core".into(),
            ))
    }
}

/// The signed-in user, if any.
pub struct MaybeUser(pub Option<User>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeUser {
    type Rejection = Infallible;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(MaybeUser(
            User::from_headers(&parts.headers).or_else(User::dev),
        ))
    }
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/auth/state", get(state)).route("/api/people", get(people)).route("/strata/access", get(access))
}

/// The cockpit asks who sees Restream: an admin, or an account one of whose groups gives it a page
/// (the cockpit only hides it: each request is checked here all the same).
async fn access(MaybeUser(user): MaybeUser) -> Json<serde_json::Value> {
    let pages = ["stream.access"];
    let ok = user.is_some_and(|u| u.is_admin() || pages.iter().any(|p| u.can(p)));
    Json(json!({ "access": ok }))
}

/// The Core's accounts, for the admins (the members of the groups, Système › Groupes).
async fn people(State(s): State<Shared>, CurrentUser(me): CurrentUser) -> Result<Json<Vec<PublicUser>>, (StatusCode, String)> {
    if !me.is_admin() {
        return Err((StatusCode::FORBIDDEN, "you do not have the rights for this".into()));
    }
    let auth = s.auth.clone();
    let list = tokio::task::spawn_blocking(move || auth.users()).await.unwrap_or_default();
    Ok(Json(list.iter().map(User::public).collect()))
}

/// Le nom du serveur : celui du Core (`STRATA_SERVER_NAME`), sinon celui des réglages.
pub fn server_name(s: &Shared) -> String {
    std::env::var("STRATA_SERVER_NAME")
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| s.config.load().name.clone())
}

async fn state(
    State(s): State<Shared>,
    headers: HeaderMap,
    MaybeUser(user): MaybeUser,
) -> Json<serde_json::Value> {
    let cfg = s.config.load();
    Json(json!({
        "needsSetup": false,
        "user": user.as_ref().map(User::public),
        "serverName": server_name(&s),
        // The live shown in the app: its fixed delay (s), or none (the player's own).
        "liveDelay": cfg.live_delay.enabled.then_some(cfg.live_delay.seconds),
        "sso": null,
        "localAccounts": "all",
        // Le cockpit du Core (retour, déconnexion).
        "cockpit": header(&headers, "x-strata-cockpit"),
    }))
}

#[cfg(test)]
pub fn test_user(name: &str, admin: bool, groups: &[&str]) -> User {
    User {
        id: format!("id-{name}"),
        username: name.into(),
        display_name: name.into(),
        admin,
        groups: groups.iter().map(|g| g.to_string()).collect(),
        ..User::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers() {
        let mut h = HeaderMap::new();
        assert!(User::from_headers(&h).is_none());
        h.insert("x-strata-user-id", "u1".parse().unwrap());
        h.insert("x-strata-user", "ann".parse().unwrap());
        h.insert("x-strata-user-name", "Ann%20L%C3%A9vy".parse().unwrap());
        h.insert("x-strata-admin", "0".parse().unwrap());
        h.insert("x-strata-groups", "g1,g2".parse().unwrap());
        let u = User::from_headers(&h).unwrap();
        assert_eq!(
            (u.name(), u.is_admin(), u.groups.len()),
            ("Ann Lévy", false, 2)
        );
        assert_eq!(u.role(), Role::Viewer);
        // The rights the Core gives, among those Restream declares; an admin: all.
        h.insert("x-strata-rights", "stream.access,clips.access,stream.mixer".parse().unwrap());
        let u = User::from_headers(&h).unwrap();
        assert!(u.can("stream.access") && u.can("stream.mixer") && !u.can("stream.run.own"));
        assert!(!u.can("clips.access"), "not declared by Restream: the admins'");
        h.insert("x-strata-admin", "1".parse().unwrap());
        assert!(User::from_headers(&h).unwrap().can("clips.access"));
        assert_eq!(decode("100%"), "100%");
    }
}
