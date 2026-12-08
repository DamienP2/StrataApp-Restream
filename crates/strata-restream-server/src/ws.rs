//! Real time: `GET /ws` (spec § 2.6).
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    auth::{CurrentUser, User},
    state::{Audience, Shared},
};

pub fn routes() -> Router<Shared> {
    Router::new().route("/ws", get(upgrade))
}

async fn upgrade(
    State(s): State<Shared>,
    CurrentUser(me): CurrentUser,
    ws: WebSocketUpgrade,
) -> Response {
    // Only who may open Restream.
    if !me.can("stream.access") {
        return (axum::http::StatusCode::FORBIDDEN, "you do not have the rights for this").into_response();
    }
    ws.on_upgrade(move |socket| run(s, me, socket))
}

/// The items of a list this account sees: those of the sources it may see (`key`: the field that
/// names the source in each item). An admin, or an account with every source, sees them all.
pub fn only_seen(me: &User, list: Value, key: &str) -> Value {
    match list {
        Value::Array(v) => Value::Array(v.into_iter().filter(|x| x.get(key).and_then(Value::as_str).is_none_or(|id| crate::groups::sees_source(me, id))).collect()),
        other => other,
    }
}

/// An event as this account receives it: the sources, their states and the programme cut down to
/// its sources.
fn for_me(me: &User, text: &str) -> String {
    if me.is_admin() || crate::groups::sources_of(me).is_none() {
        return text.to_string();
    }
    let Ok(mut v) = serde_json::from_str::<Value>(text) else { return text.to_string() };
    let (field, key) = match v.get("type").and_then(Value::as_str) {
        Some("schedules") => ("slots", "recorder"),
        Some("recorders") => ("recorders", "id"),
        Some("status") => ("status", "id"),
        Some("air") => ("recording", "id"),
        _ => return text.to_string(),
    };
    let list = v.get_mut(field).map(Value::take).unwrap_or(Value::Null);
    v[field] = only_seen(me, list, key);
    v.to_string()
}

/// The event that closes every open connection: each page reconnects at once, through the Core,
/// and gets its person's rights and sources as they are now (a connection keeps those of its start).
const RECONNECT: &str = r#"{"type":"reconnect"}"#;

/// Asks every open page to reconnect (the Core said what people may see or do changed).
pub fn reconnect_all(s: &Shared) {
    s.events.send(Audience::All, json!({"type": "reconnect"}));
}

/// Does this user receive an event sent to `a`?
pub fn reaches(a: &Audience, u: &User) -> bool {
    match a {
        Audience::All => true,
        Audience::Admins => u.is_admin(),
        Audience::NotAdmins => !u.is_admin(),
        Audience::Jobs => true,
    }
}

fn hello(s: &Shared, me: &User) -> Value {
    let cfg = s.config.load();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut v = json!({"type": "hello", "user": me.public(), "serverName": crate::auth::server_name(s), "serverTime": now, "timezone": cfg.timezone});
    if let Value::Object(m) = &mut v {
        m.extend(s.app_hello(me));
    }
    v
}

async fn run(s: Shared, me: User, mut socket: WebSocket) {
    // Subscribe before the hello: nothing is missed in between.
    let mut events = s.events.subscribe();
    let mut closing = s.closing.subscribe();
    if *closing.borrow() || socket.send(Message::Text(hello(&s, &me).to_string().into())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => {
                    let text = if ev.audience == Audience::Jobs { json!({"type": "jobs", "jobs": s.clips.jobs_json(&me)}).to_string() } else { for_me(&me, &ev.json) };
                    if reaches(&ev.audience, &me) && socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                    if &*ev.json == RECONNECT {
                        break;
                    }
                }
                // Too slow: close, the client reconnects and gets everything anew.
                Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => break,
            },
            _ = closing.changed() => break,
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audiences() {
        let admin = crate::auth::test_user("a", true, &[]);
        let viewer = crate::auth::test_user("v", false, &[]);
        assert!(reaches(&Audience::All, &viewer));
        assert!(reaches(&Audience::Admins, &admin) && !reaches(&Audience::Admins, &viewer));
        assert!(reaches(&Audience::NotAdmins, &viewer) && !reaches(&Audience::NotAdmins, &admin));
    }
}
