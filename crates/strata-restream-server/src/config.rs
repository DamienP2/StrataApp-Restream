//! The server's settings (`config.json`).
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const BRAND: &str = "Strata Restream";

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    #[serde(default = "default_name")]
    pub name: String,
    /// The server's time zone: the Core's (`/api/hardware/shared`), else the system's.
    #[serde(default = "default_timezone", skip_serializing)]
    pub timezone: String,
    /// Where the loops are written (empty = `<data>/loops`).
    #[serde(default)]
    pub recordings_dir: String,
    /// Where the clips are written (empty = `<data>/clips`).
    #[serde(default)]
    pub clips_dir: String,
    /// No longer used (always 0): the loops and the clips share their disk, the oldest recordings
    /// going first when it is full. Kept so that older settings files read.
    #[serde(default)]
    pub loops_max_gb: f64,
    /// No longer used (always 0), as `loops_max_gb`.
    #[serde(default)]
    pub clips_max_gb: f64,
    /// Clips older than this many days (since made) are deleted (0 = kept until deleted by hand).
    #[serde(default)]
    pub clips_keep_days: u32,
    /// What a programmed slot recorded stays this many days after it (0 = until the loop is
    /// emptied by hand), longer than the loop around it.
    #[serde(default = "default_programmed_keep")]
    pub programmed_keep_days: u32,
    /// Space always left free on the disks, % (the oldest recordings go first).
    #[serde(default = "default_keep_free")]
    pub keep_free_percent: u32,
    /// YouTube lives: what yt-dlp uses so that YouTube lets the server through.
    #[serde(default)]
    pub youtube: Youtube,
    /// The resources' guard: a new recording or stream refused past these limits.
    #[serde(default)]
    pub limits: crate::limits::Limits,
    /// How far behind the newest frames the app's live plays (the browser's player).
    #[serde(default)]
    pub live_delay: LiveDelay,
}

/// The live shown in the app (Extraction, Streamer): a fixed delay behind the newest frames, or
/// off (the player's own, about 7 s, set by how the fragments come). The recording and the
/// streams do not depend on it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveDelay {
    pub enabled: bool,
    pub seconds: f64,
}

impl Default for LiveDelay {
    fn default() -> Self {
        LiveDelay { enabled: true, seconds: 10.0 }
    }
}

/// YouTube (Système › YouTube): for the web recorders, so that YouTube does not take the server
/// for a bot. Each one may also have its own cookies, which then win.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Youtube {
    /// A signed-in account's cookies (Netscape cookies.txt), for every web recorder without its own.
    #[serde(default)]
    pub cookies: String,
    /// The YouTube client yt-dlp passes itself for ("" = yt-dlp's choice).
    #[serde(default)]
    pub client: String,
    /// A PO Token ("Proof of Origin") made in a browser, and the visitor data it goes with.
    #[serde(default)]
    pub po_token: String,
    #[serde(default)]
    pub visitor_data: String,
    /// A proxy for YouTube only (http://, https://, socks5://): another address than the server's.
    #[serde(default)]
    pub proxy: String,
}

/// The YouTube clients offered ("": yt-dlp's choice).
pub const YOUTUBE_CLIENTS: [&str; 7] = ["", "tv", "web_safari", "mweb", "web", "ios", "android_vr"];

fn default_keep_free() -> u32 {
    5
}
fn default_programmed_keep() -> u32 {
    30
}
fn default_name() -> String {
    BRAND.into()
}
fn default_timezone() -> String {
    jiff::tz::TimeZone::system().iana_name().unwrap_or("UTC").to_string()
}

impl Default for ServerConfig {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

impl ServerConfig {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("config.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path(data_dir);
        let raw: Option<serde_json::Value> = std::fs::read(&path).ok().and_then(|d| serde_json::from_slice(&d).ok());
        let mut cfg: ServerConfig = raw.as_ref().and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_else(|| {
            if path.exists() {
                tracing::error!("{}: invalid, default settings used", path.display());
            }
            Self::default()
        });
        cfg.normalize();
        if raw.as_ref() != Some(&serde_json::to_value(&cfg).unwrap()) {
            if let Err(e) = cfg.save(data_dir) {
                tracing::error!("{}: {e}", path.display());
            }
        }
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        crate::paths::write_json(&Self::path(data_dir), self, true)
    }

    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        // The name it had by default before it was renamed: the new one.
        if self.name == "Strata Cut" {
            self.name = BRAND.into();
        }
        self.recordings_dir = self.recordings_dir.trim().to_string();
        self.clips_dir = self.clips_dir.trim().to_string();
        self.youtube.client = self.youtube.client.trim().to_string();
        self.youtube.po_token = self.youtube.po_token.trim().to_string();
        self.youtube.visitor_data = self.youtube.visitor_data.trim().to_string();
        self.youtube.proxy = self.youtube.proxy.trim().to_string();
        // No fixed share of the disk any more (System › Storage no longer sets one).
        self.loops_max_gb = 0.0;
        self.clips_max_gb = 0.0;
        self.keep_free_percent = self.keep_free_percent.clamp(1, 50);
        self.clips_keep_days = self.clips_keep_days.min(3650);
        self.programmed_keep_days = self.programmed_keep_days.min(3650);
        if jiff::tz::TimeZone::get(&self.timezone).is_err() {
            self.timezone = default_timezone();
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("the server name cannot be empty".into());
        }
        self.limits.validate()?;
        if !self.live_delay.seconds.is_finite() || !(3.0..=60.0).contains(&self.live_delay.seconds)
        {
            return Err("the delay of the live shown is 3 to 60 s".into());
        }
        let y = &self.youtube;
        if !YOUTUBE_CLIENTS.contains(&y.client.as_str()) {
            return Err("unknown youtube client".into());
        }
        if !y.proxy.is_empty() && !["http://", "https://", "socks5://", "socks5h://"].iter().any(|p| y.proxy.starts_with(p)) {
            return Err("the proxy starts with http://, https:// or socks5://".into());
        }
        if [&y.po_token, &y.visitor_data, &y.proxy].iter().any(|v| v.contains(char::is_whitespace) || v.len() > 4096) {
            return Err("a youtube setting holds spaces or is too long".into());
        }
        if y.cookies.len() > 1 << 20 {
            return Err("the cookies are 1 MB at most".into());
        }
        for d in [&self.recordings_dir, &self.clips_dir] {
            if !d.is_empty() && !Path::new(d).is_absolute() {
                return Err("a folder is written as an absolute path".into());
            }
        }
        Ok(())
    }

    pub fn recordings_dir(&self, data_dir: &Path) -> PathBuf {
        if self.recordings_dir.is_empty() { data_dir.join("loops") } else { PathBuf::from(&self.recordings_dir) }
    }

    pub fn clips_dir(&self, data_dir: &Path) -> PathBuf {
        if self.clips_dir.is_empty() { data_dir.join("clips") } else { PathBuf::from(&self.clips_dir) }
    }
}
