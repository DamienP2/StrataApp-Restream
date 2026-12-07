//! Ce que Restream demande au Core, sur la machine (`STRATA_CORE_URL`) : les sources du serveur
//! et l'état de chacune (`/api/sources`), le matériel partagé (`/api/hardware/shared` : flux
//! réseau reçus et leur relais), les groupes et les comptes (`/api/people/shared`), les sorties
//! réseau que le Streamer alimente (`/api/streams/app/outputs`) et les alertes (`/api/health/alerts/app`).
//! Les réponses sont gardées un instant : plusieurs écrans ouverts ne multiplient pas les appels.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Une source du serveur (`GET /api/sources`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    pub key: String,
    pub label: String,
    /// `sdi`, `2110`, `audio` (son seul), `stream`, `ndi`, `mxl`.
    pub kind: String,
    /// `in` (reçue), `out` (envoyée), `app` (écrite par une appli).
    pub way: String,
    /// Les noms des flux MXL (`strata_mxl::flow_id`), ou `uuid:<id>`.
    pub video: Option<String>,
    pub audio: Vec<String>,
    pub data: Option<String>,
    /// Reçue par le Core seulement quand on la regarde (NDI, AES67).
    pub on_demand: bool,
    /// Le logo donné dans le Core (`data:image/…;base64,…`).
    pub logo: Option<String>,
    /// Son flux encodé servi par le Core à toutes les applis (`tcp://127.0.0.1:<port>`, MPEG-TS) :
    /// le flux d'origine d'un flux réseau, sinon le H.264 que le Core encode une fois pour toutes.
    pub relay: Option<String>,
    /// L'aperçu 540p de ce relais, quand le Core encode la source : mêmes images, mêmes instants.
    pub proxy: Option<String>,
    /// Sa réception n'est pas encore stable (elle part, ou le Core vient de relancer sa lecture) :
    /// montrée comme « réception en cours », et pas encore enregistrée.
    pub settling: bool,
    /// Un récepteur ST 2110 que le contrôleur NMOS a débranché : gardé dans la liste, sans image
    /// tant qu'il n'est pas rebranché. Montré « Non connecté », pas enregistré.
    pub disconnected: bool,
}

impl Source {
    /// Le Core encode lui-même son relais (il a un aperçu, et ce n'est pas un flux réseau, dont
    /// le relais est le flux d'origine). Un flux réseau n'a en MXL que sa première piste son.
    pub fn encoded_by_core(&self) -> bool {
        self.proxy.is_some() && self.kind != "stream"
    }
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SourceList {
    pub sources: Vec<Source>,
    /// Le domaine MXL du serveur (null : pas de MXL).
    pub mxl: Option<String>,
}

/// Un groupe du Core.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Group {
    pub id: String,
    pub name: String,
}

/// Un compte du Core (sans rien de secret).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Person {
    pub id: String,
    pub username: String,
    pub name: String,
    pub admin: bool,
    pub groups: Vec<String>,
    pub disabled: bool,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct People {
    pub groups: Vec<Group>,
    pub users: Vec<Person>,
}

type Cached<T> = Option<(Instant, Arc<T>)>;

/// L'en-tête qui nomme l'appli auprès du Core (ses quotas de sources s'appliquent alors).
const APP_HEADER: &str = "X-Strata-App";


#[derive(Default)]
struct Cache {
    sources: Cached<SourceList>,
    shared: Cached<Value>,
    people: Cached<People>,
    status: HashMap<String, (Instant, Arc<Value>)>,
}

pub struct Core {
    base: String,
    app: String,
    agent: ureq::Agent,
    cache: Mutex<Cache>,
}

/// L'identifiant MXL d'un flux de source : son nom Strata, ou `uuid:<id>` (un flux d'appli).
pub fn flow_of(name: &str) -> strata_mxl::Uuid {
    name.strip_prefix("uuid:")
        .and_then(|u| u.parse().ok())
        .unwrap_or_else(|| strata_mxl::flow_id(name))
}

/// L'appli (`STRATA_APP_ID`), `restream` par défaut.
pub fn app_id() -> String {
    std::env::var("STRATA_APP_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "restream".into())
}

/// Le Core de cette machine.
pub fn core() -> &'static Core {
    static C: OnceLock<Core> = OnceLock::new();
    C.get_or_init(|| {
        Core::new(
            &std::env::var("STRATA_CORE_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
            &app_id(),
        )
    })
}

/// MXL, ouvert au premier besoin sur le domaine que donne le Core (`STRATA_MXL_DOMAIN`, sinon
/// celui de `/api/sources`) ; essayé de nouveau toutes les 30 s s'il ne s'ouvre pas.
pub fn mxl() -> Option<Arc<strata_mxl::Mxl>> {
    static M: Mutex<(Option<Arc<strata_mxl::Mxl>>, Option<Instant>)> = Mutex::new((None, None));
    let mut m = M.lock().unwrap();
    if let Some(x) = &m.0 {
        return Some(x.clone());
    }
    if m.1.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
        return None;
    }
    m.1 = Some(Instant::now());
    let domain = std::env::var("STRATA_MXL_DOMAIN")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| core().sources().ok().and_then(|l| l.mxl.clone()))?;
    match strata_mxl::Mxl::open_at(std::path::Path::new(&domain)) {
        Ok(x) => {
            tracing::info!("MXL {} on {domain}", x.version);
            let x = Arc::new(x);
            m.0 = Some(x.clone());
            Some(x)
        }
        Err(e) => {
            tracing::warn!("MXL: {e}");
            None
        }
    }
}

/// Un agent HTTP pour sortir sur Internet (images, YouTube).
pub fn http_agent(redirects: u32, timeout: Duration) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .max_redirects(redirects)
        .http_status_as_error(false)
        .user_agent(format!("strata-restream/{}", crate::VERSION))
        .build()
        .into()
}

impl Core {
    pub fn new(base: &str, app: &str) -> Core {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(4)))
            .http_status_as_error(false)
            .build()
            .into();
        Core {
            base: base.trim_end_matches('/').to_string(),
            app: app.to_string(),
            agent,
            cache: Mutex::new(Cache::default()),
        }
    }

    fn answer(
        path: &str,
        res: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Value, String> {
        let mut res = res.map_err(|e| format!("Core {path}: {e}"))?;
        let status = res.status();
        let text = res.body_mut().read_to_string().unwrap_or_default();
        if !status.is_success() {
            let why = if text.trim().is_empty() {
                status.to_string()
            } else {
                text.trim().to_string()
            };
            return Err(format!("Core {path}: {why}"));
        }
        Ok(if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|e| format!("Core {path}: {e}"))?
        })
    }

    pub fn get(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.base);
        Self::answer(path, self.agent.get(&url).header(APP_HEADER, app_id()).call())
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let url = format!("{}{path}", self.base);
        Self::answer(
            path,
            self.agent
                .post(&url)
                .header(APP_HEADER, app_id())
                .header("Content-Type", "application/json")
                .send(body.to_string()),
        )
    }

    /// Une image du Core (l'aperçu d'une source).
    pub fn image(&self, path: &str) -> Result<Vec<u8>, String> {
        let url = format!("{}{path}", self.base);
        let mut res = self.agent.get(&url).header(APP_HEADER, app_id()).call().map_err(|e| format!("Core {path}: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Core {path}: {}", res.status()));
        }
        res.body_mut()
            .with_config()
            .limit(4 << 20)
            .read_to_vec()
            .map_err(|e| format!("Core {path}: {e}"))
    }

    pub fn delete(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.base);
        Self::answer(path, self.agent.delete(&url).header(APP_HEADER, app_id()).call())
    }

    /// Les sources du serveur (gardées 2 s).
    pub fn sources(&self) -> Result<Arc<SourceList>, String> {
        if let Some((t, v)) = &self.cache.lock().unwrap().sources {
            if t.elapsed() < Duration::from_secs(2) {
                return Ok(v.clone());
            }
        }
        let v: SourceList = serde_json::from_value(self.get("/api/sources")?)
            .map_err(|e| format!("Core /api/sources: {e}"))?;
        let v = Arc::new(v);
        self.cache.lock().unwrap().sources = Some((Instant::now(), v.clone()));
        Ok(v)
    }

    pub fn source(&self, key: &str) -> Result<Source, String> {
        self.sources()?
            .sources
            .iter()
            .find(|s| s.key == key)
            .cloned()
            .ok_or_else(|| format!("the Core has no source {key}"))
    }

    /// Le matériel partagé du serveur (gardé 5 s).
    pub fn shared(&self) -> Result<Arc<Value>, String> {
        if let Some((t, v)) = &self.cache.lock().unwrap().shared {
            if t.elapsed() < Duration::from_secs(5) {
                return Ok(v.clone());
            }
        }
        let v = Arc::new(self.get("/api/hardware/shared")?);
        self.cache.lock().unwrap().shared = Some((Instant::now(), v.clone()));
        Ok(v)
    }

    /// Ce que le Core a dit est relu à la prochaine demande (il a dit que ça a changé) ; le dernier
    /// connu reste, si le Core ne répond pas.
    pub fn forget(&self) {
        let long_ago = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap_or_else(Instant::now);
        let mut c = self.cache.lock().unwrap();
        let c = &mut *c;
        for t in [c.sources.as_mut().map(|x| &mut x.0), c.shared.as_mut().map(|x| &mut x.0), c.people.as_mut().map(|x| &mut x.0)].into_iter().flatten() {
            *t = long_ago;
        }
        c.status.clear();
    }

    /// Les groupes et les comptes du Core (gardés 10 s ; le dernier connu si le Core ne répond pas).
    pub fn people(&self) -> Arc<People> {
        let old = self.cache.lock().unwrap().people.clone();
        if let Some((t, v)) = &old {
            if t.elapsed() < Duration::from_secs(10) {
                return v.clone();
            }
        }
        match self
            .get("/api/people/shared")
            .and_then(|v| serde_json::from_value::<People>(v).map_err(|e| e.to_string()))
        {
            Ok(p) => {
                let p = Arc::new(p);
                self.cache.lock().unwrap().people = Some((Instant::now(), p.clone()));
                p
            }
            Err(e) => {
                tracing::debug!("{e}");
                old.map(|(_, v)| v).unwrap_or_default()
            }
        }
    }

    /// L'état d'une source (gardé 0,8 s). Le demander garde aussi reçue une source à la demande
    /// (NDI, AES67).
    pub fn status(&self, key: &str) -> Result<Arc<Value>, String> {
        if let Some((t, v)) = self.cache.lock().unwrap().status.get(key) {
            if t.elapsed() < Duration::from_millis(800) {
                return Ok(v.clone());
            }
        }
        let path = format!("/api/sources/status?source={}", encode(key));
        let v = Arc::new(self.get(&path)?);
        let mut c = self.cache.lock().unwrap();
        c.status
            .retain(|_, (t, _)| t.elapsed() < Duration::from_secs(60));
        c.status
            .insert(key.to_string(), (Instant::now(), v.clone()));
        Ok(v)
    }

    /// Le flux encodé d'une source, servi par le Core (`tcp://127.0.0.1:<port>`, en TS) : celui
    /// d'origine d'un flux réseau, ou le H.264 que le Core encode une fois pour toutes les applis
    /// (entrée SDI, ST 2110, NDI, mire). Pris tel quel : rien n'est décodé ni encodé ici.
    pub fn relay_of(&self, key: &str) -> Option<String> {
        if let Some(r) = self.sources().ok().and_then(|l| l.sources.iter().find(|s| s.key == key).and_then(|s| s.relay.clone())) {
            return Some(r);
        }
        // Un Core d'avant les relais des sources : seuls les flux réseau en ont un.
        let id = key.strip_prefix("stream-in/")?;
        let shared = self.shared().ok()?;
        shared["streams"]["inputs"].as_array()?.iter().find(|i| i["id"].as_str() == Some(id))?["relay"].as_str().map(str::to_string)
    }

    /// L'aperçu que le Core encode avec le relais d'une source (`tcp://127.0.0.1:<port>`, en TS) :
    /// recopié ici à côté de l'enregistrement, au lieu de décoder celui-ci pour en refaire un.
    /// La réception de cette source : pas encore stable (`settling`), débranchée par NMOS
    /// (`disconnected`).
    pub fn reception_of(&self, key: &str) -> (bool, bool) {
        self.sources().ok().and_then(|l| l.sources.iter().find(|s| s.key == key).map(|s| (s.settling, s.disconnected))).unwrap_or_default()
    }

    pub fn proxy_of(&self, key: &str) -> Option<String> {
        self.sources().ok()?.sources.iter().find(|s| s.key == key)?.proxy.clone()
    }

    /// Une source dont le Core encode lui-même le relais (SDI, ST 2110, NDI, mire) : ses images
    /// brutes et son son s'écrivent en MXL au même instant, et se lisent tels quels. Pas un flux
    /// réseau, même s'il a un aperçu : en MXL, son image et son son n'avancent pas du même pas.
    pub fn encodes(&self, key: &str) -> bool {
        self.sources().ok().is_some_and(|l| l.sources.iter().any(|s| s.key == key && s.encoded_by_core()))
    }

    /// Ce que le Core voit et entend d'une source dont il encode le relais (noire, figée, muette),
    /// en ce moment ; None : il ne l'encode pas.
    pub fn content_of(&self, key: &str) -> Option<(bool, bool, bool)> {
        let st = self.status(key).ok()?;
        let r = st.get("relayStatus")?;
        (r["state"].as_str() == Some("running")).then(|| (r["black"].as_bool().unwrap_or(false), r["frozen"].as_bool().unwrap_or(false), r["silent"].as_bool().unwrap_or(false)))
    }

    /// Une alerte au Core (`active: false` : elle est finie).
    pub fn alert(&self, key: &str, text: &str, over: &str, active: bool) -> Result<(), String> {
        self.post(
            "/api/health/alerts/app",
            &json!({"app": self.app, "key": key, "text": text, "over": over, "active": active}),
        )
        .map(drop)
    }
}

/// Le garde-fou du Core (Santé › Ressources), gardé 5 s ; None : un Core qui n'en a pas.
pub fn guard_limits() -> Option<crate::limits::Limits> {
    static G: Mutex<Option<(Instant, Option<crate::limits::Limits>)>> = Mutex::new(None);
    if let Some((t, v)) = G.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(5) {
            return v.clone();
        }
    }
    let v = core().get("/api/guard").ok().map(|g| {
        let l = &g["limits"];
        crate::limits::Limits {
            enabled: l["enabled"].as_bool().unwrap_or(true),
            max_cpu: l["maxCpu"].as_u64().unwrap_or(85) as u32,
            max_memory: l["maxMemory"].as_u64().unwrap_or(90) as u32,
            upload_mbps: l["maxOutMbps"].as_f64().unwrap_or(0.0),
        }
    });
    *G.lock().unwrap() = Some((Instant::now(), v.clone()));
    v
}

/// Encodage en pourcentage d'un paramètre d'adresse.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_core_encodes_is_read_raw() {
        let src = |kind: &str, proxy: bool| Source { kind: kind.into(), proxy: proxy.then(|| "tcp://127.0.0.1:21001".to_string()), ..Default::default() };
        assert!(src("sdi", true).encoded_by_core() && src("pattern", true).encoded_by_core() && src("ndi", true).encoded_by_core());
        // Un flux réseau a un aperçu depuis le Core 0.5.52, mais se lit toujours par son relais.
        assert!(!src("stream", true).encoded_by_core());
        assert!(!src("sdi", false).encoded_by_core());
    }

    #[test]
    fn helpers() {
        assert_eq!(encode("2110in/retour"), "2110in/retour");
        assert_eq!(encode("ndi-in/RÉGIE (1)"), "ndi-in/R%C3%89GIE%20%281%29");
        assert_eq!(flow_of("2110/rvid"), strata_mxl::flow_id("2110/rvid"));
        let id = strata_mxl::flow_id("x");
        assert_eq!(flow_of(&format!("uuid:{id}")), id);
    }
}
