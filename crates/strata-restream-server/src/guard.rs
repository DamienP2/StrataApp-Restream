//! Request guards: CSRF (as the Core does, once more), "this machine", headers on every answer.
use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::net::IpAddr;

use crate::state::Shared;

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// `scheme://host[:port]` → `host[:port]`, lowercase.
fn origin_host(origin: &str) -> Option<String> {
    let rest = origin.split_once("://")?.1;
    let host = rest.split('/').next().unwrap_or("");
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Is this a request sent by another site?
/// `Sec-Fetch-Site: cross-site`, or an `Origin` that is neither `Host` nor `X-Forwarded-Host`
/// (port included; `Origin: null` = another site), unless the origin is trusted.
pub fn other_site(headers: &HeaderMap, trusted: &[String]) -> bool {
    if header(headers, "sec-fetch-site").is_some_and(|v| v.eq_ignore_ascii_case("cross-site")) {
        let origin = header(headers, "origin").unwrap_or("");
        return !is_trusted(origin, trusted);
    }
    let Some(origin) = header(headers, "origin") else { return false };
    if is_trusted(origin, trusted) {
        return false;
    }
    let Some(from) = origin_host(origin) else { return true }; // "null" or garbage
    let hosts = [header(headers, "host"), header(headers, "x-forwarded-host").map(|v| v.split(',').next().unwrap_or("").trim())];
    !hosts.into_iter().flatten().any(|h| h.eq_ignore_ascii_case(&from))
}

fn is_trusted(origin: &str, trusted: &[String]) -> bool {
    let o = origin.trim_end_matches('/');
    !o.is_empty() && trusted.iter().any(|t| t.trim_end_matches('/').eq_ignore_ascii_case(o))
}

/// Does this request need the CSRF check? Changes (not GET/HEAD/OPTIONS) and WebSocket
/// upgrades carried by the cookie (no `Authorization: Bearer`).
pub fn needs_check(method: &Method, headers: &HeaderMap) -> bool {
    let upgrade = header(headers, "upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let changes = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    // A token (`Bearer`) is never sent by a browser on its own: only then no check.
    let bearer = header(headers, "authorization").is_some_and(|v| v.starts_with("Bearer "));
    (changes || upgrade) && !bearer
}

/// Refuses state-changing requests sent by another site with only the cookie.
pub async fn csrf(State(s): State<Shared>, req: Request, next: Next) -> Response {
    let _ = &s;
    if needs_check(req.method(), req.headers()) && other_site(req.headers(), &[]) {
        return (
            StatusCode::FORBIDDEN,
            "request sent by another site refused",
        )
            .into_response();
    }
    next.run(req).await
}

/// An IPv6 address that wraps an IPv4 one (`::ffff:127.0.0.1`) as that one.
pub fn plain_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        ip => ip,
    }
}

/// An address of the server itself or of its network: loopback, private (RFC 1918, CGNAT, IPv6
/// unique local), link-local (the cloud's metadata), unspecified, broadcast, multicast.
pub fn inner_ip(ip: IpAddr) -> bool {
    match plain_ip(ip) {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified() || v.is_broadcast() || v.is_multicast() || (a == 100 && (64..128).contains(&b)) || a == 0
        }
        IpAddr::V6(v) => {
            let s0 = v.segments()[0];
            v.is_loopback() || v.is_unspecified() || v.is_multicast() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80
        }
    }
}
/// The pages' policy: everything from this server (its scripts, its sockets), pictures and media
/// also from the page's own blobs (the player), styles inline (React's), no frame around it.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; connect-src 'self'; font-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Headers on every answer.
pub async fn every_answer(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", axum::http::HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", axum::http::HeaderValue::from_static("same-origin"));
    // Never shown inside another site's frame; only its own scripts (an answer with its own
    // policy, an uploaded logo, keeps it).
    h.insert("x-frame-options", axum::http::HeaderValue::from_static("DENY"));
    if !h.contains_key("content-security-policy") {
        h.insert("content-security-policy", axum::http::HeaderValue::from_static(CSP));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn csrf_decision() {
        let none: Vec<String> = vec![];
        assert!(!other_site(&h(&[("host", "srv:8080")]), &none), "no origin: curl and the like");
        assert!(!other_site(&h(&[("host", "srv:8080"), ("origin", "http://srv:8080")]), &none));
        assert!(!other_site(&h(&[("host", "SRV:8080"), ("origin", "http://srv:8080/")]), &none));
        assert!(other_site(&h(&[("host", "srv:8080"), ("origin", "http://srv:9090")]), &none), "port counts");
        assert!(other_site(&h(&[("host", "srv:8080"), ("origin", "http://evil.com")]), &none));
        assert!(other_site(&h(&[("host", "srv:8080"), ("origin", "null")]), &none));
        assert!(other_site(&h(&[("host", "srv:8080"), ("sec-fetch-site", "cross-site")]), &none));
        assert!(!other_site(&h(&[("host", "127.0.0.1:8080"), ("x-forwarded-host", "cut.example.com"), ("origin", "https://cut.example.com")]), &none));
        let trusted = vec!["https://panel.example.com".to_string()];
        assert!(!other_site(&h(&[("host", "srv:8080"), ("origin", "https://panel.example.com")]), &trusted));
        assert!(!other_site(&h(&[("host", "srv:8080"), ("origin", "https://panel.example.com"), ("sec-fetch-site", "cross-site")]), &trusted));
        // only changes and upgrades without Authorization are checked
        assert!(!needs_check(&Method::GET, &h(&[])));
        assert!(needs_check(&Method::GET, &h(&[("upgrade", "websocket")])));
        assert!(needs_check(&Method::POST, &h(&[])));
        assert!(!needs_check(&Method::POST, &h(&[("authorization", "Bearer x")])));
    }
}
