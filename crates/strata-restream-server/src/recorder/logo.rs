//! A recorder's logo (the channel's, the show's): PNG, JPEG, WebP, GIF or SVG, at most 2 MB,
//! kept as `<data>/logos/<recorder>.<ext>`. Sent by the browser, or fetched from an address.
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub const MAX: usize = 2 << 20;
const EXTS: [&str; 5] = ["png", "jpg", "webp", "gif", "svg"];

fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logos")
}

/// The file of a logo: only a plain id (letters, digits, - and _) names one, never a path.
fn file(data_dir: &Path, id: &str, ext: &str) -> Option<PathBuf> {
    let plain = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| dir(data_dir).join(format!("{id}.{ext}")))
}

/// The type of an image from its first bytes: (extension, MIME type).
pub fn kind(b: &[u8]) -> Option<(&'static str, &'static str)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("png", "image/png"))
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("jpg", "image/jpeg"))
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(("webp", "image/webp"))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some(("gif", "image/gif"))
    } else {
        let head = String::from_utf8_lossy(&b[..b.len().min(2048)]).to_ascii_lowercase();
        let text = head.trim_start_matches('\u{feff}').trim_start();
        (text.starts_with('<') && head.contains("<svg")).then_some(("svg", "image/svg+xml"))
    }
}

/// The logo's file and its MIME type.
pub fn find(data_dir: &Path, id: &str) -> Option<(PathBuf, &'static str)> {
    EXTS.iter().filter_map(|e| file(data_dir, id, e)).find(|p| p.is_file()).and_then(|p| {
        let head = std::fs::read(&p).ok()?;
        kind(&head).map(|(_, mime)| (p, mime))
    })
}

/// When the logo last changed (ms): the interface asks for it again when it changes.
pub fn version(data_dir: &Path, id: &str) -> Option<i64> {
    let (p, _) = find(data_dir, id)?;
    let t = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
}

pub fn remove(data_dir: &Path, id: &str) {
    for p in EXTS.iter().filter_map(|e| file(data_dir, id, e)) {
        let _ = std::fs::remove_file(p);
    }
}

/// A recorder deleted: its logo and what we knew of the Core's.
pub fn forget(data_dir: &Path, id: &str) {
    remove(data_dir, id);
    for p in ["core", "here"].iter().filter_map(|e| file(data_dir, id, e)) {
        let _ = std::fs::remove_file(p);
    }
}

/// A logo set (or removed) here, by hand: the Core's no longer takes its place until it changes.
pub fn set_here(data_dir: &Path, id: &str) {
    if let Some(here) = file(data_dir, id, "here") {
        let _ = std::fs::create_dir_all(dir(data_dir));
        let _ = crate::paths::write_atomic(&here, b"1", false);
    }
}

pub fn save(data_dir: &Path, id: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX {
        return Err("the logo is 2 MB at most".into());
    }
    let (ext, _) = kind(bytes).ok_or("the logo is a PNG, JPEG, WebP, GIF or SVG image")?;
    let path = file(data_dir, id, ext).ok_or("no such recorder")?;
    std::fs::create_dir_all(dir(data_dir)).map_err(|e| e.to_string())?;
    remove(data_dir, id);
    crate::paths::write_atomic(&path, bytes, false).map_err(|e| e.to_string())
}

/// The logo given to the source in the Core (`data:image/…;base64,…`), taken as the recorder's
/// when it changes in the Core (the Core wins then); removed with the Core's, unless one was set
/// here since. `<id>.core` keeps what the Core last gave, `<id>.here` marks a logo set here.
/// True when the recorder's logo changed.
pub fn from_core(data_dir: &Path, id: &str, logo: Option<&str>) -> bool {
    use base64::Engine;
    use std::hash::{Hash, Hasher};
    let (Some(mark), Some(here)) = (file(data_dir, id, "core"), file(data_dir, id, "here")) else { return false };
    let logo = logo.filter(|l| !l.is_empty());
    let now = logo.map_or_else(
        || "-".to_string(),
        |l| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            l.hash(&mut h);
            format!("{:016x}", h.finish())
        },
    );
    let had = std::fs::read_to_string(&mark).ok();
    if had.as_deref() == Some(now.as_str()) {
        return false;
    }
    let _ = std::fs::create_dir_all(dir(data_dir));
    let _ = crate::paths::write_atomic(&mark, now.as_bytes(), false);
    match logo {
        Some(l) => {
            let Some(bytes) = l.split_once(";base64,").and_then(|(_, b)| base64::engine::general_purpose::STANDARD.decode(b).ok()) else { return false };
            let _ = std::fs::remove_file(&here);
            save(data_dir, id, &bytes).is_ok()
        }
        // The Core's logo removed: so is the one it gave (not one set here).
        None if had.is_some_and(|h| h != "-") && !here.is_file() => {
            remove(data_dir, id);
            true
        }
        None => false,
    }
}

/// Not an address of this machine, nor the cloud's metadata (link-local): a logo comes from the web.
fn allowed(host: &str, port: u16) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<_> = (host, port).to_socket_addrs().map_err(|_| format!("unknown address: {host}"))?.collect();
    if addrs.is_empty() {
        return Err(format!("unknown address: {host}"));
    }
    for a in addrs {
        let ip = crate::guard::plain_ip(a.ip());
        let local = match ip {
            std::net::IpAddr::V4(v) => v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_broadcast(),
            std::net::IpAddr::V6(v) => v.is_loopback() || v.is_unspecified() || (v.segments()[0] & 0xffc0) == 0xfe80,
        };
        if local {
            return Err("this address is not allowed for a logo".into());
        }
    }
    Ok(())
}

/// Fetches a logo from an address (http or https, 3 redirections at most, 2 MB at most).
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let mut url = url.trim().to_string();
    for _ in 0..4 {
        let uri: ureq::http::Uri = url.parse().map_err(|_| "this address is not valid".to_string())?;
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return Err("the address starts with https://".into()),
        };
        let host = uri
            .host()
            .ok_or("this address is not valid")?
            .trim_matches(['[', ']'])
            .to_string();
        allowed(
            &host,
            uri.port_u16().unwrap_or(if https { 443 } else { 80 }),
        )?;
        let res = crate::core::http_agent(0, Duration::from_secs(20))
            .get(&url)
            .header("Accept", "image/*")
            .call();
        let mut res = match res {
            Ok(r) => r,
            Err(e) => return Err(format!("cannot fetch the logo: {e}")),
        };
        if res.status().is_redirection() {
            let to = res.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("cannot fetch the logo")?;
            url = if to.starts_with("http") { to.to_string() } else { format!("{}://{}{}", if https { "https" } else { "http" }, uri.authority().map(|a| a.as_str()).unwrap_or(&host), to) };
            continue;
        }
        if !res.status().is_success() {
            return Err(format!("cannot fetch the logo ({})", res.status()));
        }
        return res.body_mut().with_config().limit(MAX as u64 + 1).read_to_vec().map_err(|_| "the logo is 2 MB at most".to_string());
    }
    Err("too many redirections".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind(b"\x89PNG\r\n\x1a\nxxxx").map(|k| k.0), Some("png"));
        assert_eq!(kind(&[0xFF, 0xD8, 0xFF, 0xE0]).map(|k| k.0), Some("jpg"));
        assert_eq!(kind(b"<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>").map(|k| k.0), Some("svg"));
        assert_eq!(kind(b"<html><body>no</body></html>"), None);
        assert!(allowed("127.0.0.1", 80).is_err());
        assert!(allowed("169.254.169.254", 80).is_err());
        assert!(allowed("::ffff:127.0.0.1", 80).is_err());
        let d = Path::new("/data");
        assert!(file(d, "../clips/abc", "jpg").is_none());
        assert!(file(d, "..", "jpg").is_none());
        assert!(file(d, "", "jpg").is_none());
        assert_eq!(file(d, "0a1b2c3d4e5f", "png"), Some(PathBuf::from("/data/logos/0a1b2c3d4e5f.png")));
    }
}

#[cfg(test)]
mod core_logo {
    use super::*;

    const RED: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

    #[test]
    fn the_core_logo_is_taken_but_one_set_here_stays() {
        let d = std::env::temp_dir().join(format!("restream-logo-{}", crate::api::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!from_core(&d, "r1", None), "no logo in the Core: nothing to do");
        assert!(from_core(&d, "r1", Some(RED)));
        assert!(find(&d, "r1").is_some());
        assert!(!from_core(&d, "r1", Some(RED)), "the same logo again: left alone");
        // Removed in the Core: the one it gave goes too.
        assert!(from_core(&d, "r1", None));
        assert!(find(&d, "r1").is_none());
        // A logo set here stays when the Core has none, until the Core gives one.
        assert!(from_core(&d, "r2", Some(RED)));
        save(&d, "r2", &std::fs::read(find(&d, "r2").unwrap().0).unwrap()).unwrap();
        set_here(&d, "r2");
        assert!(!from_core(&d, "r2", None));
        assert!(find(&d, "r2").is_some());
        forget(&d, "r2");
        assert!(std::fs::read_dir(d.join("logos")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with("r2.")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
