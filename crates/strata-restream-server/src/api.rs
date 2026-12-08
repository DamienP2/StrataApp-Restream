//! The HTTP API: shared helpers and the router.
use axum::{http::StatusCode, Router};

use crate::state::Shared;

pub type ApiResult<T> = Result<T, (StatusCode, String)>;

pub fn bad(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e.to_string())
}
pub fn internal(e: impl ToString) -> (StatusCode, String) {
    let e = e.to_string();
    tracing::error!("{e}");
    (StatusCode::INTERNAL_SERVER_ERROR, e)
}
pub fn not_found(what: &str) -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, format!("no such {what}"))
}
pub fn require(cond: bool) -> ApiResult<()> {
    if cond { Ok(()) } else { Err((StatusCode::FORBIDDEN, "you do not have the rights for this".into())) }
}

/// Runs blocking work (Argon2, files, outgoing HTTP) off the async threads.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(internal)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

pub fn router() -> Router<Shared> {
    Router::new()
        .merge(crate::auth::routes())
        .merge(crate::resources::routes())
        .merge(crate::program::routes())
        .merge(crate::slates::routes())
        .merge(crate::pages::routes())
        .merge(crate::groups::routes())
        .merge(crate::roles::routes())
        .merge(crate::prefs::routes())
        .merge(crate::system::routes())
        .merge(crate::strata::routes())
        .merge(crate::ws::routes())
        .merge(crate::storage::routes())
        .merge(crate::recorder::routes())
        .merge(crate::clips::routes())
        .merge(crate::sends::routes())
        .merge(crate::streams::routes())
        .merge(crate::broadcasts::routes())
}

#[cfg(test)]
mod tests {
    //! What each route lets do, as the Core says the person's rights (`X-Strata-Rights`).
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use crate::state::{AppState, Events, Shared};

    async fn state() -> Shared {
        let dir =
            std::env::temp_dir().join(format!("rs-api-{}-{}", std::process::id(), super::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::ServerConfig::default();
        let events = Events::new(64);
        let recorders = crate::recorder::Manager::start(&dir, &cfg, events.clone());
        let clips = crate::clips::Clips::start(&dir, &cfg, events.clone(), recorders.clone());
        let sends = crate::sends::Sends::start(&dir, events.clone(), clips.clone());
        let programs = crate::program::Programs::start(&dir, recorders.clone(), events.clone());
        let streams =
            crate::streams::Streams::start(&dir, recorders.clone(), programs, events.clone());
        std::sync::Arc::new(AppState {
            data_dir: dir,
            auth: std::sync::Arc::new(crate::auth::Auth),
            config: arc_swap::ArcSwap::from_pointee(cfg),
            events,
            bind: "127.0.0.1:0".parse().unwrap(),
            started_at: std::time::Instant::now(),
            restart: tokio::sync::Notify::new(),
            closing: tokio::sync::watch::channel(false).0,
            recorders,
            clips,
            sends,
            streams,
        })
    }

    /// The answer's status and body to `method path` asked by a person of these rights (None: an admin).
    async fn ask(
        s: &Shared,
        method: &str,
        path: &str,
        rights: Option<&str>,
        body: &str,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("x-strata-user-id", "u1")
            .header("x-strata-user", "ann")
            .header("content-type", "application/json");
        req = match rights {
            Some(r) => req
                .header("x-strata-admin", "0")
                .header("x-strata-rights", r)
                .header("x-strata-sources", "*"),
            None => req.header("x-strata-admin", "1"),
        };
        let res = super::router()
            .with_state(s.clone())
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let b = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&b).into_owned())
    }

    #[tokio::test]
    async fn each_route_asks_for_its_right() {
        let s = state().await;
        let none = Some("");
        let access = Some("stream.access");
        // Without the access to Restream: nothing.
        for (m, p) in [
            ("GET", "/api/system"),
            ("GET", "/api/system/metrics"),
            ("GET", "/api/groups"),
            ("GET", "/api/streams"),
            ("GET", "/api/destinations"),
            ("GET", "/api/recorders"),
            ("GET", "/api/slates"),
            ("GET", "/api/program/x"),
            ("GET", "/api/recorders/x/logo"),
            ("GET", "/api/broadcasts?from=0&to=1"),
        ] {
            assert_eq!(
                ask(&s, m, p, none, "").await.0,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        assert_eq!(
            ask(&s, "POST", "/api/player/trace", none, "{}").await.0,
            StatusCode::FORBIDDEN
        );
        // With it: what it shows, not what it changes.
        for p in [
            "/api/system",
            "/api/system/metrics",
            "/api/streams",
            "/api/destinations",
            "/api/recorders",
            "/api/slates",
            "/api/broadcasts?from=0&to=1",
        ] {
            assert_eq!(ask(&s, "GET", p, access, "").await.0, StatusCode::OK, "{p}");
        }
        for (m, p, b) in [
            ("PUT", "/api/program/x", "{}"),
            ("POST", "/api/program/x/take", r#"{"image":true}"#),
            (
                "POST",
                "/api/streams",
                r#"{"destination":"d","source":"x"}"#,
            ),
            ("DELETE", "/api/streams/d", ""),
            ("POST", "/api/streams/stop", r#"{"source":"x"}"#),
            ("POST", "/api/destinations/d/test", "{}"),
            (
                "POST",
                "/api/pages/x/go",
                r#"{"url":"https://example.com"}"#,
            ),
            ("POST", "/api/slates?kind=image&source=x", ""),
            ("DELETE", "/api/slates/i", ""),
            (
                "POST",
                "/api/broadcasts",
                r#"{"destination":"d","source":"x","days":[1],"start":"10:00","end":"11:00"}"#,
            ),
        ] {
            assert_eq!(
                ask(&s, m, p, access, b).await.0,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        // The admins' pages.
        for (m, p) in [
            ("GET", "/api/roles"),
            ("GET", "/api/people"),
            ("GET", "/api/system/resources"),
            ("GET", "/api/storage"),
            ("GET", "/api/core/sources"),
        ] {
            assert_eq!(
                ask(&s, m, p, access, "").await.0,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        assert_eq!(
            ask(&s, "GET", "/api/roles", None, "").await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn rights_restream_does_not_declare_are_the_admins() {
        let s = state().await;
        // The clips, the cut and the control room of LiveCut: never given here, even if the Core said them.
        let given = Some(
            "stream.access,clips.access,clips.all.view,cut.make,control.access,control.slots.all",
        );
        assert_eq!(
            ask(&s, "GET", "/api/clips/space", given, "").await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ask(&s, "GET", "/api/schedules", given, "").await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ask(&s, "GET", "/api/send-targets", given, "").await,
            (StatusCode::OK, "[]".into())
        );
        assert_eq!(
            ask(&s, "GET", "/api/clips", given, "").await,
            (StatusCode::OK, "[]".into())
        );
        assert_eq!(
            ask(&s, "GET", "/api/clips/space", None, "").await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn the_core_says_access_changed() {
        let s = state().await;
        let mut events = s.events.subscribe();
        let res = super::router()
            .with_state(s.clone())
            .oneshot(
                Request::post("/strata/changed")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        // Every open page reconnects, with its person's rights as they are now.
        let mut said = Vec::new();
        while let Ok(e) = events.try_recv() {
            said.push(e.json.to_string());
        }
        assert!(
            said.iter().any(|e| e == r#"{"type":"reconnect"}"#),
            "{said:?}"
        );
    }
}
