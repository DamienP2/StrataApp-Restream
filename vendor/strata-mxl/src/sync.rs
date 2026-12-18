//! La synchro d'image (frame-sync) : une sortie qui a sa propre horloge (SDI, NDI, encodeur)
//! lit un flux MXL à latence fixe derrière maintenant, une image de plus à chaque image de sortie,
//! au lieu de la tête (qui avance par à-coups selon l'heure d'écriture).
//!
//! - La latence est constante : trois images derrière l'image en cours ([`LATENCY`]), ce qu'il faut
//!   à une appli qui écrit l'image N dans le grain N avec jusqu'à deux images de retard.
//! - Dérive entre l'horloge de la sortie et celle de MXL : une image répétée ou sautée de temps en
//!   temps (une par image d'écart), jamais de rattrapage qui ferait varier la latence.
//! - Un créneau sans image (un trou de l'écrivain) fait répéter la précédente.
//! - Une source plus en retard que la latence la fait monter d'une image ; elle redescend (une
//!   image sautée) quand la source a de nouveau une image d'avance depuis [`LOWER_AFTER_S`]. De
//!   même, une lecture qui a pris tout son recul (deux images) revient d'une image : la latence
//!   réelle reste entre trois et quatre images, au lieu de trois à cinq.
//! - Tout se tient dans ce que MXL garde du flux (son anneau, [`Window::oldest`]) : la cible n'est
//!   jamais plus vieille que la plus vieille image lisible, le plafond de la latence en découle, et
//!   une image déjà écrasée (« trop vieille ») n'est pas prise pour un trou : la lecture se recale
//!   en avant, une fois, au lieu d'alterner image sautée / image répétée.
//! - Une seule convention pour « l'image de maintenant » : celle dont la période contient
//!   l'instant (index arrondi en dessous, [`crate::grain_at`]), côté lecteur comme côté écrivain.
//!
//! Côté écrivain, [`place`] pose une image à l'index de son instant : jamais en avance sur lui,
//! une image de glissement à la fois.

/// La latence visée : trois images derrière l'image en cours.
pub const LATENCY: u64 = 3;
/// Plus près de maintenant que la latence visée (horloge de sortie plus rapide) : l'image est
/// répétée.
const AHEAD: u64 = 0;
/// Plus de deux images au-delà de la latence (horloge de sortie plus lente ; l'image d'après là) :
/// une image est sautée. Deux : la gigue du réveil de la sortie (une image) n'en fait pas sauter.
const BEHIND: u64 = 2;
/// La latence ne monte pas au-delà de ce temps, ni de ce que l'anneau du flux laisse lire (voir
/// [`FrameSync::decide`]).
const MAX_LATENCY_S: f64 = 0.2;
/// Combien d'images derrière la cible on cherche une image entière.
const BACK: u64 = 4;
/// Une latence montée redescend d'une image quand, depuis tant de secondes, l'image d'après était
/// déjà là à chaque image de sortie.
pub const LOWER_AFTER_S: f64 = 10.0;
/// Ce délai double chaque fois que la latence remonte dans la minute qui suit une descente (une
/// source au bord : pas d'aller-retour toutes les dix secondes), jusqu'à cinq minutes.
const LOWER_AFTER_MAX_S: f64 = 300.0;

/// Un grain (une image : son premier grain) vu par le lecteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Avail {
    /// Entier : lisible.
    Ready,
    /// Passé sans image : un trou de l'écrivain (il a sauté ce grain).
    Missing,
    /// Écrit puis écrasé : plus dans l'anneau de MXL.
    TooOld,
    /// Pas encore écrit.
    NotYet,
}

/// L'image à sortir à cette image de sortie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// Son premier grain (pair en entrelacé).
    pub first: u64,
    /// Une nouvelle image (faux : la précédente répétée).
    pub new: bool,
}

/// Ce que le lecteur voit du flux à une image de sortie.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// L'index de grain de maintenant (arrondi en dessous : [`crate::grain_at`]).
    pub now: u64,
    /// Le dernier grain écrit.
    pub head: u64,
    /// Le plus vieux grain encore lisible dans l'anneau du flux ; None : pas de limite connue.
    pub oldest: Option<u64>,
    /// Grains par image (2 en entrelacé).
    pub step: u64,
    /// Images par seconde.
    pub rate: f64,
}

/// Les compteurs d'une synchro d'image, par cause (cumulés depuis sa création).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Images répétées, toutes causes (`ahead + holes + late`).
    pub repeats: u64,
    /// Images sautées (retard de la sortie, latence redescendue, recalage « trop vieux »).
    pub drops: u64,
    /// Recalages (l'écart trop grand : l'heure a sauté, la source a repris, image écrasée).
    pub resyncs: u64,
    /// Répétées parce que la sortie va plus vite que l'heure de MXL (le glissement normal).
    pub ahead: u64,
    /// Répétées sur un trou de l'écrivain.
    pub holes: u64,
    /// Répétées parce que la source n'avait pas encore écrit l'image (source en retard).
    pub late: u64,
    /// Recalages en avant parce que l'image voulue était déjà écrasée dans l'anneau.
    pub too_old: u64,
    /// Fois où la lecture est revenue d'une image vers maintenant (la latence redescendue, ou le
    /// recul revenu au milieu de sa fenêtre) : une image sautée chaque fois, comptée dans `drops`.
    pub lowered: u64,
    /// Images de sortie sans rien à montrer.
    pub empty: u64,
}

/// L'état d'une synchro d'image, et ses compteurs.
#[derive(Debug, Clone, Default)]
pub struct FrameSync {
    /// Le dernier créneau consommé (premier grain).
    pos: Option<u64>,
    /// L'image sortie en dernier.
    shown: Option<u64>,
    /// Images répétées (la suivante pas encore là, un trou, ou la sortie en avance).
    pub repeats: u64,
    /// Images sautées (trop de retard).
    pub drops: u64,
    /// Recalages (l'écart trop grand : l'heure a sauté, la source a repris).
    pub resyncs: u64,
    ahead: u64,
    holes: u64,
    late: u64,
    too_old: u64,
    lowered: u64,
    empty: u64,
    /// La latence tenue, en images (0 : [`LATENCY`]) : montée pour une source plus en retard.
    lat: u64,
    /// Images de sortie d'affilée où l'image d'après était déjà là (la latence peut redescendre).
    early: u64,
    /// Images de sortie depuis la dernière descente de la latence.
    since_lower: u64,
    /// Combien de fois le délai avant de redescendre a doublé.
    hold: u32,
    /// L'écart de la dernière image sortie à maintenant, en images.
    lag: Option<i64>,
    /// La marge de la dernière image sortie avant le bord de l'anneau, en images.
    room: Option<u64>,
}

impl FrameSync {
    pub fn new() -> FrameSync {
        FrameSync::default()
    }

    /// Repart de zéro (les compteurs restent).
    pub fn reset(&mut self) {
        self.pos = None;
        self.shown = None;
        self.lat = 0;
        self.early = 0;
        self.hold = 0;
        self.lag = None;
        self.room = None;
    }

    /// La latence tenue, en images derrière l'image en cours.
    pub fn latency(&self) -> u64 {
        self.lat.max(LATENCY)
    }

    /// L'âge de la dernière image sortie, en images derrière celle de maintenant (la latence
    /// réelle : la latence tenue, plus le recul pris sur la dérive).
    pub fn lag(&self) -> Option<i64> {
        self.lag
    }

    /// Combien d'images séparaient la dernière image sortie de la plus vieille encore lisible
    /// (None : anneau inconnu).
    pub fn room(&self) -> Option<u64> {
        self.room
    }

    /// Les compteurs, par cause.
    pub fn counts(&self) -> Counts {
        Counts {
            repeats: self.repeats,
            drops: self.drops,
            resyncs: self.resyncs,
            ahead: self.ahead,
            holes: self.holes,
            late: self.late,
            too_old: self.too_old,
            lowered: self.lowered,
            empty: self.empty,
        }
    }

    /// Le délai avant de redescendre, en secondes.
    fn hold_s(&self) -> f64 {
        (LOWER_AFTER_S * f64::from(1u32 << self.hold.min(8))).min(LOWER_AFTER_MAX_S)
    }

    /// L'image à sortir maintenant ; `avail(i)` : l'image qui commence au grain `i`.
    ///
    /// Appelée une fois par image de sortie. Une sortie qui rattrape des images de retard d'un
    /// coup (une file à remplir) l'appelle autant de fois, avec le `now` de chaque image (celui
    /// de son tour : `now − k` images pour la k-ième avant la dernière).
    pub fn decide(&mut self, w: Window, avail: impl Fn(u64) -> Avail) -> Option<Pick> {
        let pick = self.step(&w, &avail);
        let step = w.step.max(1);
        match pick {
            Some(p) => {
                self.lag = Some((w.now / step) as i64 - (p.first / step) as i64);
                self.room = w.oldest.map(|o| p.first.saturating_sub(o) / step);
            }
            None => self.empty += 1,
        }
        pick
    }

    fn step(&mut self, w: &Window, avail: &dyn Fn(u64) -> Avail) -> Option<Pick> {
        let step = w.step.max(1);
        let align = |i: u64| i / step * step;
        self.since_lower = self.since_lower.saturating_add(1);
        // La plus récente image entière écrite, et la plus vieille qu'on lit sans risque : une
        // image après le bord de l'anneau (lue en place, la toute dernière peut être écrasée
        // pendant la copie).
        let top = align((w.head + 1).checked_sub(step)?);
        let floor = w.oldest.map_or(0, |o| (align(o + step - 1) + step).min(top));
        // Le plafond de la latence : un temps, et ce que l'anneau laisse lire quand l'écrivain a
        // une image d'avance et que la lecture a pris tout son recul (`BEHIND`).
        let by_time = ((w.rate * MAX_LATENCY_S).round() as u64).max(LATENCY);
        let max_lat = match w.oldest {
            Some(_) => by_time.min(((top - floor) / step + 1).saturating_sub(BEHIND + 2)).max(LATENCY),
            None => by_time,
        };
        if self.lat > max_lat {
            self.lat = max_lat;
        }
        let lat = self.latency();
        // La cible : jamais plus vieille que ce qui est lisible.
        let target = align(w.now.saturating_sub(lat * step)).max(floor);
        // Au-delà, on recale d'un coup (100 ms d'images, et au moins trois images de plus que le
        // recul toléré : en dessous, le retard se rattrape une image à la fois).
        let resync = ((w.rate * 0.1).round() as u64).max(BEHIND + 3);
        // La plus récente image entière jusqu'à `limit`, dans ce qui est lisible.
        let newest = |limit: u64| {
            let start = top.min(limit);
            (0..BACK).filter_map(|k| start.checked_sub(k * step)).take_while(|i| *i >= floor).find(|&i| avail(i) == Avail::Ready)
        };
        let Some(pos) = self.pos else {
            let p = newest(target)?;
            self.pos = Some(p);
            self.shown = Some(p);
            return Some(Pick { first: p, new: true });
        };
        let next = pos + step;
        if next < floor {
            // Trop vieille : déjà écrasée (la sortie a trop attendu, l'écrivain a pris de l'avance,
            // ou l'anneau est trop court). On se recale en avant, une fois.
            self.too_old += 1;
            return match newest(target) {
                Some(p) => {
                    self.drops += (p - next) / step;
                    Some(self.jump(p))
                }
                None => {
                    self.pos = Some(target);
                    self.again(&newest, avail, floor, target)
                }
            };
        }
        let mut want = next;
        if next > target + AHEAD * step {
            // En avance (horloge de sortie plus rapide, ou l'heure revenue en arrière).
            if next > target + resync * step {
                if let Some(p) = newest(target) {
                    return Some(self.jump(p));
                }
            }
            self.repeats += 1;
            self.ahead += 1;
            return self.again(&newest, avail, floor, target);
        }
        if target > next + BEHIND * step {
            // En retard : on rattrape seulement s'il y a plus récent.
            match newest(target) {
                Some(p) if p >= next + resync * step => return Some(self.jump(p)),
                Some(p) if p > next => {
                    self.drops += 1;
                    want = next + step;
                }
                _ => {}
            }
        }
        match avail(want) {
            Avail::Ready => {
                // La lecture est plus loin de maintenant qu'il ne faut (la latence est montée, ou
                // tout le recul toléré est pris) et l'image d'après est là depuis assez
                // longtemps : elle revient d'une image (celle-ci est sautée). La latence
                // redescend d'abord ; le recul, lui, revient au milieu de sa fenêtre (une image de
                // marge de chaque côté), pas au bord.
                if self.lat > LATENCY || target >= want + BEHIND * step {
                    self.early = if avail(want + step) == Avail::Ready { self.early + 1 } else { 0 };
                    if self.early as f64 >= w.rate * self.hold_s() {
                        self.lat = self.lat.saturating_sub(1).max(LATENCY);
                        self.early = 0;
                        self.since_lower = 0;
                        self.lowered += 1;
                        self.drops += 1;
                        want += step;
                    }
                } else {
                    self.early = 0;
                }
                self.pos = Some(want);
                self.shown = Some(want);
                Some(Pick { first: want, new: true })
            }
            Avail::Missing => {
                // Un trou de l'écrivain : son créneau passe, l'image d'avant reste.
                self.pos = Some(want);
                self.repeats += 1;
                self.holes += 1;
                self.again(&newest, avail, floor, target)
            }
            Avail::TooOld => {
                // Écrasée entre-temps (l'écrivain vient d'avancer) : comme plus haut.
                self.too_old += 1;
                match newest(target) {
                    Some(p) => {
                        self.drops += p.saturating_sub(want) / step;
                        Some(self.jump(p))
                    }
                    None => {
                        self.pos = Some(want);
                        self.again(&newest, avail, floor, target)
                    }
                }
            }
            Avail::NotYet => {
                self.repeats += 1;
                self.late += 1;
                self.early = 0;
                if lat < max_lat {
                    // La source est plus en retard que la latence : elle monte d'une image
                    // (attendue au prochain tour). Remontée juste après une descente : la
                    // prochaine descente attendra deux fois plus.
                    if self.lowered > 0 && (self.since_lower as f64) < w.rate * 60.0 {
                        self.hold = (self.hold + 1).min(8);
                    }
                    self.lat = lat + 1;
                }
                // Au plus haut, la latence ne monte plus : on attend cette image (la lecture suit
                // la source à son retard, et rattrape quand elle revient).
                self.again(&newest, avail, floor, target)
            }
        }
    }

    fn jump(&mut self, p: u64) -> Pick {
        self.resyncs += 1;
        self.pos = Some(p);
        self.shown = Some(p);
        Pick { first: p, new: true }
    }

    /// L'image d'avant, encore ; plus lisible : la plus récente.
    fn again(&mut self, newest: &dyn Fn(u64) -> Option<u64>, avail: &dyn Fn(u64) -> Avail, floor: u64, target: u64) -> Option<Pick> {
        if let Some(s) = self.shown {
            if s >= floor && avail(s) == Avail::Ready {
                return Some(Pick { first: s, new: false });
            }
        }
        let p = newest(target)?;
        self.shown = Some(p);
        Some(Pick { first: p, new: true })
    }
}

/// Côté écrivain : où poser l'image de l'instant `at` (l'index du grain qui contient son instant,
/// [`crate::grain_at`]) après la dernière posée (`last`, son premier grain), `step` grains par
/// image.
///
/// Les images se suivent, une par index, tant que la suite reste entre zéro et deux images
/// derrière l'instant d'arrivée : jamais en avance sur lui (un lecteur ne trouve pas d'image
/// « du futur »), et la gigue de l'arrivée ne fait ni trou ni doublon. Une source qui dérive
/// glisse d'une image à la fois, et retombe au milieu de cette fenêtre :
/// - plus rapide que l'heure du serveur : l'image qui serait posée en avance est jetée (None) ;
/// - plus lente : un trou d'une image (le lecteur répète la précédente) ;
/// - arrêtée puis reprise (plus de deux images d'écart) : elle repart de son instant.
///
/// `back` : au-delà de tant de grains d'avance, l'heure est revenue en arrière : le flux garde sa
/// suite.
pub fn place(last: Option<u64>, at: u64, step: u64, back: u64) -> Option<u64> {
    let step = step.max(1);
    let at = at / step * step;
    let Some(l) = last else { return Some(at) };
    let next = (l / step + 1) * step;
    if next > at + back {
        Some(next)
    } else if at < next {
        None
    } else if at <= next + step {
        Some(next)
    } else if at == next + 2 * step {
        Some(next + step)
    } else {
        Some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- Les essais d'origine : un historique sans limite ----------

    fn win(now: u64, head: u64, step: u64, rate: f64) -> Window {
        Window { now, head, oldest: None, step, rate }
    }

    /// Un écrivain qui pose le grain `k` à l'instant `k + written_after` (en périodes), et une
    /// sortie qui tourne à `ratio` fois la cadence, de phase `phase` (en périodes).
    fn run(written_after: f64, ratio: f64, phase: f64, ticks: usize, holes: &[u64]) -> (Vec<u64>, FrameSync) {
        let mut fs = FrameSync::new();
        let mut out = Vec::new();
        for n in 0..ticks {
            let t = 100.0 + phase + n as f64 * ratio;
            let now = t.floor() as u64;
            let head = (t - written_after).floor() as u64;
            let avail = |i: u64| {
                if i > head {
                    Avail::NotYet
                } else if holes.contains(&i) {
                    Avail::Missing
                } else {
                    Avail::Ready
                }
            };
            if let Some(p) = fs.decide(win(now, head, 1, 50.0), avail) {
                out.push(p.first);
            }
        }
        (out, fs)
    }

    #[test]
    fn a_source_on_time_is_read_without_repeats_at_any_phase() {
        for ph in 0..20 {
            for after in [0.05, 0.5, 0.95, 1.4] {
                let (out, fs) = run(after, 1.0, ph as f64 / 20.0, 500, &[]);
                assert_eq!((fs.repeats, fs.drops, fs.resyncs), (0, 0, 0), "phase {ph} after {after}");
                assert!(out.windows(2).all(|w| w[1] == w[0] + 1));
            }
        }
    }

    #[test]
    fn a_slow_output_drops_rarely_and_a_fast_one_repeats_rarely() {
        // 1000 ppm : une image d'écart toutes les 1000 images.
        let (_, slow) = run(0.3, 1.001, 0.5, 5000, &[]);
        assert!(slow.drops <= 5 && slow.repeats == 0 && slow.resyncs == 0, "{slow:?}");
        let (_, fast) = run(0.3, 0.999, 0.5, 5000, &[]);
        assert!(fast.repeats <= 5 && fast.drops == 0 && fast.resyncs == 0, "{fast:?}");
        assert_eq!(fast.counts().ahead, fast.repeats);
    }

    #[test]
    fn a_hole_repeats_once_and_a_late_source_settles() {
        let (out, fs) = run(0.3, 1.0, 0.5, 100, &[150]);
        assert_eq!((fs.repeats, fs.drops, fs.counts().holes), (1, 0, 1));
        assert!(out.windows(2).all(|w| w[1] >= w[0]));
        // Une source 4 images en retard : quelques répétitions au départ, puis plus rien.
        let (_, fs) = run(4.2, 1.0, 0.5, 1000, &[]);
        assert!(fs.repeats <= 4 && fs.drops == 0 && fs.resyncs == 0, "{fs:?}");
    }

    /// Une appli qui écrit l'image N dans le grain N jusqu'à près de trois périodes après son
    /// début (deux images de retard), dans le désordre : lue trois images derrière maintenant, sans
    /// rien répéter ni sauter, à une latence qui ne bouge pas, à toute phase de la sortie.
    #[test]
    fn an_app_two_pictures_late_is_read_at_a_constant_latency() {
        // Le retard d'écriture de chaque grain : entre 0,3 et 2,95 périodes, pseudo-aléatoire.
        let late = |i: u64| 0.3 + ((i.wrapping_mul(2_654_435_761) >> 7) % 266) as f64 / 100.0;
        for ph in 0..20 {
            let mut fs = FrameSync::new();
            for n in 0..2000u64 {
                let t = 1000.0 + ph as f64 / 20.0 + n as f64;
                let now = t.floor() as u64;
                let written = |i: u64| i as f64 + late(i) <= t;
                let head = (0..now + 1).rev().find(|&i| written(i)).unwrap();
                let p = fs.decide(win(now, head, 1, 50.0), |i| if written(i) { Avail::Ready } else { Avail::NotYet }).unwrap();
                assert_eq!(now - p.first, LATENCY, "phase {ph} tick {n}");
                assert!(p.new);
                assert_eq!(fs.lag(), Some(LATENCY as i64));
            }
            assert_eq!((fs.repeats, fs.drops, fs.resyncs, fs.latency()), (0, 0, 0, LATENCY), "phase {ph}");
        }
    }

    /// Une source plus en retard que la latence : lue à son retard, qui ne bouge plus ; une source
    /// qui prend du retard en cours de route : la latence monte (une image répétée par cran), puis
    /// ne bouge plus tant que la source reste en retard.
    #[test]
    fn a_later_source_raises_the_latency_once() {
        let (out, fs) = run(4.6, 1.0, 0.5, 1000, &[]);
        assert_eq!((fs.repeats, fs.drops, fs.resyncs), (0, 0, 0), "{fs:?}");
        assert!(out.windows(2).all(|w| w[1] == w[0] + 1));
        let mut fs = FrameSync::new();
        let mut lags = Vec::new();
        for n in 0..1000u64 {
            let t = 100.5 + n as f64;
            let now = t.floor() as u64;
            let head = (t - if n < 500 { 1.4 } else { 4.6 }).floor() as u64;
            let p = fs.decide(win(now, head, 1, 50.0), |i| if i <= head { Avail::Ready } else { Avail::NotYet }).unwrap();
            lags.push(now - p.first);
        }
        assert!(lags[..500].iter().all(|l| *l == LATENCY), "{lags:?}");
        assert_eq!(fs.latency(), 5);
        assert!(lags[510..].iter().all(|l| *l == 5), "{lags:?}");
        assert!((fs.repeats, fs.drops, fs.resyncs) == (2, 0, 0) || (fs.repeats, fs.drops, fs.resyncs) == (3, 0, 0), "{fs:?}");
        assert_eq!(fs.counts().late, fs.repeats);
        // Bien trop en retard : plafonnée (200 ms d'images).
        let (_, fs) = run(30.0, 1.0, 0.5, 200, &[]);
        assert!(fs.latency() <= 10, "{fs:?}");
    }

    // ---------- Avec un anneau fini : le modèle de MXL ----------

    /// Un format : cadence des images, entrelacé.
    #[derive(Clone, Copy, Debug)]
    struct Fmt {
        name: &'static str,
        num: u64,
        den: u64,
        interlaced: bool,
    }

    const P25: Fmt = Fmt { name: "1080p25", num: 25, den: 1, interlaced: false };
    const P2997: Fmt = Fmt { name: "1080p29.97", num: 30000, den: 1001, interlaced: false };
    const I50: Fmt = Fmt { name: "1080i50", num: 25, den: 1, interlaced: true };
    const I5994: Fmt = Fmt { name: "1080i59.94", num: 30000, den: 1001, interlaced: true };
    const P50: Fmt = Fmt { name: "1080p50", num: 50, den: 1, interlaced: false };
    const FORMATS: [Fmt; 5] = [P25, P2997, I50, I5994, P50];
    /// Ceux dont la fenêtre de l'ancienne synchro ne tenait pas dans 200 ms.
    const SLOW: [Fmt; 4] = [P25, P2997, I50, I5994];

    impl Fmt {
        fn step(&self) -> u64 {
            1 + self.interlaced as u64
        }
        fn fps(&self) -> f64 {
            self.num as f64 / self.den as f64
        }
        /// Le nombre de grains de l'anneau, comme MXL le calcule (`Instance.cpp` : historique ×
        /// cadence des grains, division entière).
        fn grain_count(&self, history_ms: u64) -> u64 {
            (history_ms as u128 * 1_000_000 * (self.num * self.step()) as u128 / (1_000_000_000u128 * self.den as u128)) as u64
        }
    }

    /// Un générateur pseudo-aléatoire reproductible (xorshift), et une gaussienne approchée.
    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self, sigma: f64) -> f64 {
            if sigma == 0.0 {
                return 0.0;
            }
            ((0..12).map(|_| self.unit()).sum::<f64>() - 6.0) * sigma
        }
    }

    /// Un scénario (temps en images) : un écrivain qui pose l'image F à l'instant
    /// `F − lead + commit` (+ gigue), une sortie de période `1 + ppm`, de phase `phase`.
    #[derive(Clone, Debug)]
    struct Scene {
        fmt: Fmt,
        history_ms: u64,
        /// L'avance de l'écrivain sur l'instant (1 : une image d'avance).
        lead: f64,
        /// Le délai entre l'instant de l'image et son commit.
        commit: f64,
        /// La gigue du commit (écart-type).
        wjit: f64,
        /// L'écrivain bloqué : les images `[a, a + n)` ne sont posées qu'à l'instant `a + n`.
        bursts: Vec<(u64, u64)>,
        /// Les images que l'écrivain ne pose pas (des trous).
        holes: Vec<u64>,
        /// La dérive de l'horloge de sortie (positive : plus lente que l'heure de MXL).
        ppm: f64,
        phase: f64,
        /// La gigue du réveil de la sortie (écart-type).
        rjit: f64,
        /// La sortie rate `n` tops d'un coup à l'image de sortie `k` (la carte a répété) : tous
        /// les tops suivants sont décalés d'autant.
        stalls: Vec<(usize, f64)>,
        ticks: usize,
        seed: u64,
    }

    impl Scene {
        fn new(fmt: Fmt, history_ms: u64) -> Scene {
            Scene {
                fmt,
                history_ms,
                lead: 0.0,
                commit: 0.12,
                wjit: 0.0,
                bursts: Vec::new(),
                holes: Vec::new(),
                ppm: 0.0,
                phase: 0.3,
                rjit: 0.0,
                stalls: Vec::new(),
                ticks: 20_000,
                seed: 1,
            }
        }
    }

    /// Ce qu'on voit en sortie.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    struct Seen {
        /// Images de sortie sans image.
        none: u64,
        /// Images vues deux fois de suite.
        repeated: u64,
        /// Images jamais vues.
        skipped: u64,
        /// Retours en arrière.
        back: u64,
    }

    impl Seen {
        fn slips(&self) -> u64 {
            self.none + self.repeated + self.skipped
        }
    }

    /// La décision d'une synchro (la nouvelle, ou l'ancienne pour comparer).
    trait Decide {
        fn pick(&mut self, w: Window, avail: &dyn Fn(u64) -> Avail) -> Option<u64>;
    }
    impl Decide for FrameSync {
        fn pick(&mut self, w: Window, avail: &dyn Fn(u64) -> Avail) -> Option<u64> {
            self.decide(w, avail).map(|p| p.first)
        }
    }

    /// Joue un scénario contre l'anneau de MXL : la fenêtre lisible est
    /// `[tête − grainCount + 2, tête]` (`PosixDiscreteFlowReader.cpp`).
    fn play(s: &Scene, fs: &mut dyn Decide) -> Seen {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ s.seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
        let step = s.fmt.step();
        let gc = s.fmt.grain_count(s.history_ms);
        let t0 = 1000.0 + s.phase;
        // L'instant du commit de chaque image, tiré une fois.
        let first = 900u64;
        let commits: Vec<f64> = (first..first + s.ticks as u64 + 400)
            .map(|f| {
                let t = f as f64 - s.lead + s.commit + rng.gauss(s.wjit).abs();
                s.bursts.iter().find(|(a, n)| f >= *a && f < a + n).map_or(t, |(a, n)| t.max((a + n) as f64 - s.lead + s.commit))
            })
            .collect();
        let commit = |f: u64| commits[(f - first) as usize];
        let mut seen = Seen::default();
        let mut prev: Option<u64> = None;
        let mut extra = 0.0;
        let mut head_frame = first;
        for k in 0..s.ticks {
            extra += s.stalls.iter().filter(|(at, _)| *at == k).map(|(_, n)| *n).sum::<f64>();
            let t = t0 + k as f64 * (1.0 + s.ppm * 1e-6) + extra + rng.gauss(s.rjit);
            // La dernière image posée (les commits se font dans l'ordre).
            while commit(head_frame + 1) <= t {
                head_frame += 1;
            }
            let head = head_frame * step + step - 1;
            let oldest = if head >= gc { head - gc + 2 } else { 0 };
            let avail = |i: u64| {
                if head < i + step - 1 {
                    Avail::NotYet
                } else if i < oldest {
                    Avail::TooOld
                } else if s.holes.contains(&(i / step)) {
                    Avail::Missing
                } else {
                    Avail::Ready
                }
            };
            let now = t.floor() as u64 * step;
            let pick = fs.pick(Window { now, head, oldest: Some(oldest), step, rate: s.fmt.fps() }, &avail);
            match (pick.map(|p| p / step), prev) {
                (None, _) => seen.none += 1,
                (Some(f), Some(p)) if f == p => seen.repeated += 1,
                (Some(f), Some(p)) if f > p => seen.skipped += f - p - 1,
                (Some(_), Some(_)) => seen.back += 1,
                _ => {}
            }
            // Ce qu'on lit doit être lisible.
            if let Some(p) = pick {
                assert_eq!(avail(p), Avail::Ready, "{} picked an unreadable picture", s.fmt.name);
            }
            prev = pick.map(|p| p / step).or(prev);
        }
        seen
    }

    /// L'ancienne synchro (celle d'avant l'anneau de 500 ms), gardée pour montrer que ces essais
    /// la prennent en défaut : elle confond « trop vieux » et « trou », cherche sans borne basse,
    /// arrondit l'index de maintenant au plus proche, et sa latence ne redescend pas.
    #[derive(Default)]
    struct Old {
        pos: Option<u64>,
        shown: Option<u64>,
        lat: u64,
    }

    impl Decide for Old {
        fn pick(&mut self, w: Window, avail: &dyn Fn(u64) -> Avail) -> Option<u64> {
            let avail = |i: u64| match avail(i) {
                Avail::TooOld => Avail::Missing,
                a => a,
            };
            let (now, head, step, rate) = (w.now, w.head, w.step, w.rate);
            let align = |i: u64| i / step * step;
            let lat = self.lat.max(3);
            let max_lat = ((rate * 0.15) as u64).max(3);
            let target = align(now.saturating_sub(lat * step));
            let resync = ((rate * 0.1).round() as u64).max(3);
            let newest = |limit: u64| {
                let top = align((head + 1).saturating_sub(step));
                let start = top.min(limit);
                (0..4u64).filter_map(|k| start.checked_sub(k * step)).find(|&i| avail(i) == Avail::Ready)
            };
            let again = |me: &mut Old| {
                if let Some(s) = me.shown {
                    if newest(s) == Some(s) {
                        return Some(s);
                    }
                }
                let p = newest(target)?;
                me.shown = Some(p);
                Some(p)
            };
            let Some(pos) = self.pos else {
                let p = newest(target)?;
                self.pos = Some(p);
                self.shown = Some(p);
                return Some(p);
            };
            let next = pos + step;
            let mut want = next;
            if next > target {
                if next > target + resync * step {
                    if let Some(p) = newest(target) {
                        self.pos = Some(p);
                        self.shown = Some(p);
                        return Some(p);
                    }
                }
                return again(self);
            }
            if target > next + 2 * step {
                match newest(target) {
                    Some(p) if p >= next + resync * step => {
                        self.pos = Some(p);
                        self.shown = Some(p);
                        return Some(p);
                    }
                    Some(p) if p > next => want = next + step,
                    _ => {}
                }
            }
            match avail(want) {
                Avail::Ready => {
                    self.pos = Some(want);
                    self.shown = Some(want);
                    Some(want)
                }
                Avail::NotYet if lat < max_lat => {
                    self.lat = lat + 1;
                    again(self)
                }
                _ => {
                    self.pos = Some(want);
                    again(self)
                }
            }
        }
    }

    /// Les glissements attendus de la seule dérive, sur `ticks` images.
    fn drift_slips(ppm: f64, ticks: usize) -> u64 {
        (ppm.abs() * 1e-6 * ticks as f64).ceil() as u64 + 1
    }

    /// Le constat C1 de l'audit, rejoué : dans un anneau de 200 ms, l'ancienne synchro alternait
    /// image sautée / image répétée pendant des minutes dès que la sortie était un peu plus lente
    /// que l'heure. C'est ce que les essais suivants interdisent.
    #[test]
    fn the_old_logic_juddered_in_a_200_ms_ring() {
        for fmt in SLOW {
            let s = Scene { ppm: 20.0, ticks: 100_000, ..Scene::new(fmt, 200) };
            let old = play(&s, &mut Old::default());
            assert!(old.repeated > 1000 && old.skipped > 1000, "{}: {old:?}", fmt.name);
            let new = play(&s, &mut FrameSync::new());
            assert!(new.slips() <= 2 * drift_slips(20.0, s.ticks) + 2 && new.back == 0, "{}: {new:?}", fmt.name);
        }
        // Une sortie à phase fixe dont le fil rate deux tops, une fois : l'ancienne restait dans
        // l'alternance jusqu'à la relance du flux.
        for fmt in SLOW {
            let mut stuck = 0;
            for ph in 0..10 {
                let s = Scene { phase: ph as f64 / 10.0, stalls: vec![(1000, 2.0)], ticks: 21_000, ..Scene::new(fmt, 200) };
                if play(&s, &mut Old::default()).repeated > 1000 {
                    stuck += 1;
                }
                let new = play(&s, &mut FrameSync::new());
                assert!(new.repeated <= 2 && new.skipped <= 4 && new.none == 0 && new.back == 0, "{} phase {ph}: {new:?}", fmt.name);
            }
            assert!(stuck >= 2, "{}: {stuck} phases", fmt.name);
        }
    }

    /// Dans l'anneau de 500 ms, à tous les formats : une sortie dont l'horloge dérive ne glisse
    /// que d'une image par image d'écart, dans le sens de sa dérive, sans jamais manquer d'image.
    #[test]
    fn a_drifting_output_only_slips_at_the_drift_rate() {
        for fmt in FORMATS {
            for ppm in [20.0, -20.0, 100.0, -100.0] {
                for phase in [0.05, 0.3, 0.55, 0.8] {
                    let s = Scene { ppm, phase, ticks: 60_000, ..Scene::new(fmt, 500) };
                    let mut fs = FrameSync::new();
                    let seen = play(&s, &mut fs);
                    let max = drift_slips(ppm, s.ticks);
                    let c = fs.counts();
                    assert_eq!(
                        (seen.none, seen.back, c.too_old, c.resyncs, c.late, c.holes),
                        (0, 0, 0, 0, 0, 0),
                        "{} {ppm} ppm phase {phase}: {seen:?} {c:?}",
                        fmt.name
                    );
                    if ppm > 0.0 {
                        assert!(seen.repeated == 0 && seen.skipped <= max, "{} {ppm} ppm phase {phase}: {seen:?}", fmt.name);
                    } else {
                        assert!(seen.skipped == 0 && seen.repeated <= max, "{} {ppm} ppm phase {phase}: {seen:?}", fmt.name);
                    }
                    assert_eq!(fs.latency(), LATENCY);
                    // La latence réelle reste à une image de la latence visée.
                    assert!(fs.lag().is_some_and(|l| (LATENCY as i64..=LATENCY as i64 + 1).contains(&l)), "{} {ppm}: {:?}", fmt.name, fs.lag());
                }
            }
        }
    }

    /// La gigue du réveil de la sortie (jusqu'à une demi-image d'écart-type) et celle de
    /// l'écrivain ne coûtent rien de plus que la dérive.
    #[test]
    fn wake_up_jitter_costs_nothing_more_than_the_drift() {
        for fmt in FORMATS {
            for (ppm, rjit, wjit) in [(50.0, 0.05, 0.05), (-50.0, 0.05, 0.05), (20.0, 0.15, 0.2), (-20.0, 0.15, 0.2), (0.0, 0.15, 0.3)] {
                for seed in 1..4 {
                    let s = Scene { ppm, rjit, wjit, seed, ticks: 60_000, ..Scene::new(fmt, 500) };
                    let mut fs = FrameSync::new();
                    let seen = play(&s, &mut fs);
                    // Au départ, une lecture tombée juste sur un bord peut glisser une fois.
                    let max = drift_slips(ppm, s.ticks) + 1;
                    assert!(
                        seen.slips() <= max && seen.back == 0 && seen.none == 0,
                        "{} {ppm} ppm jitter {rjit}/{wjit} seed {seed}: {seen:?} {:?}",
                        fmt.name,
                        fs.counts()
                    );
                    assert_eq!(fs.counts().too_old, 0);
                }
            }
        }
    }

    /// Le fil de sortie rate un, deux ou trois tops d'un coup (la carte a répété son image) : la
    /// lecture saute au plus autant d'images, une fois, et ne s'installe pas dans l'alternance,
    /// à aucune phase.
    #[test]
    fn missed_ticks_are_absorbed_or_skipped_once() {
        for fmt in FORMATS {
            for missed in [1.0, 2.0, 3.0] {
                for ph in 0..10 {
                    let s = Scene { phase: ph as f64 / 10.0, stalls: vec![(1000, missed)], ticks: 6_000, ..Scene::new(fmt, 500) };
                    let mut fs = FrameSync::new();
                    let seen = play(&s, &mut fs);
                    assert!(
                        seen.repeated == 0 && seen.none == 0 && seen.back == 0 && seen.skipped <= missed as u64,
                        "{} missed {missed} phase {ph}: {seen:?}",
                        fmt.name
                    );
                    assert_eq!(fs.counts().too_old, 0);
                }
                // Depuis le régime nominal, un top raté : rien ne se voit. Deux : la lecture a pris
                // tout son recul, elle revient d'une image dix secondes plus tard (une sautée).
                // Trois : une sautée tout de suite, une autre dix secondes plus tard.
                let s = Scene { stalls: vec![(1000, missed)], ticks: 6_000, ..Scene::new(fmt, 500) };
                let mut fs = FrameSync::new();
                let seen = play(&s, &mut fs);
                assert_eq!(seen.slips(), missed as u64 - 1, "{} missed {missed}", fmt.name);
                assert!(fs.lag().is_some_and(|l| l <= LATENCY as i64 + 1), "{} missed {missed}: {:?}", fmt.name, fs.lag());
            }
            // Un long arrêt du fil (une demi-seconde) : un seul recalage, puis plus rien.
            let s = Scene { stalls: vec![(1000, (fmt.fps() * 0.5).round())], ticks: 6_000, ..Scene::new(fmt, 500) };
            let mut fs = FrameSync::new();
            let seen = play(&s, &mut fs);
            assert!(seen.repeated == 0 && seen.none == 0 && fs.resyncs == 1, "{}: {seen:?} {:?}", fmt.name, fs.counts());
        }
    }

    /// Des tops rattrapés d'un coup (une file de sortie remplie après un retard du fil) : chaque
    /// image rattrapée est demandée avec le `now` de son tour, et la suite sort sans un saut.
    #[test]
    fn frames_caught_up_in_a_burst_are_consecutive() {
        for fmt in FORMATS {
            let step = fmt.step();
            let mut fs = FrameSync::new();
            let mut out = Vec::new();
            let mut n = 0u64;
            while n < 400 {
                // Aux tours 100, 200 et 300 : le fil dort 1, 2 puis 3 images de trop, puis sort
                // d'un coup celles qu'il doit.
                let burst = match n {
                    100 => 2,
                    200 => 3,
                    300 => 4,
                    _ => 1,
                };
                let t = 5000.3 + (n + burst - 1) as f64;
                let head = (t - 0.12).floor() as u64 * step + step - 1;
                let gc = fmt.grain_count(500);
                let oldest = head - gc + 2;
                for k in (0..burst).rev() {
                    let now = (t.floor() as u64 - k) * step;
                    let avail = |i: u64| {
                        if head < i + step - 1 {
                            Avail::NotYet
                        } else if i < oldest {
                            Avail::TooOld
                        } else {
                            Avail::Ready
                        }
                    };
                    out.push(fs.decide(Window { now, head, oldest: Some(oldest), step, rate: fmt.fps() }, avail).unwrap().first / step);
                }
                n += burst;
            }
            assert!(out.windows(2).all(|w| w[1] == w[0] + 1), "{}: {out:?}", fmt.name);
            assert_eq!(fs.counts(), Counts::default(), "{}", fmt.name);
        }
    }

    /// L'écrivain se bloque quelques images puis les pose d'un coup (une appli qui a calé) : la
    /// latence monte (une image répétée par cran), puis redescend quand la source est de nouveau
    /// à l'heure (une image sautée par cran) ; rien d'autre.
    #[test]
    fn a_writer_burst_raises_the_latency_then_it_comes_back_down() {
        for fmt in FORMATS {
            for stall in [4u64, 6] {
                let ticks = (fmt.fps() * 60.0) as usize;
                let s = Scene { bursts: vec![(1200, stall)], phase: 0.05, ticks, ..Scene::new(fmt, 500) };
                let mut fs = FrameSync::new();
                let seen = play(&s, &mut fs);
                let c = fs.counts();
                assert_eq!((seen.none, seen.back, c.too_old, c.resyncs), (0, 0, 0, 0), "{} stall {stall}: {seen:?} {c:?}", fmt.name);
                assert!(c.late >= 1 && c.late <= stall + 1 && seen.repeated == c.late, "{} stall {stall}: {seen:?} {c:?}", fmt.name);
                // Autant d'images sautées en revenant que d'images répétées en attendant.
                assert!(c.lowered >= 1 && seen.skipped <= c.late && seen.skipped == c.drops, "{} stall {stall}: {seen:?} {c:?}", fmt.name);
                assert_eq!(fs.latency(), LATENCY, "{} stall {stall}", fmt.name);
                assert!(fs.lag().is_some_and(|l| l <= LATENCY as i64 + 1), "{} stall {stall}: {:?}", fmt.name, fs.lag());
            }
        }
    }

    /// Une source qui reste en retard garde sa latence montée (elle ne redescend que si l'image
    /// d'après est là) ; le plafond tient dans l'anneau à tous les formats.
    #[test]
    fn a_source_that_stays_late_keeps_its_latency_within_the_ring() {
        for fmt in FORMATS {
            for commit in [3.4, 4.6, 30.0] {
                let ticks = (fmt.fps() * 40.0) as usize;
                let s = Scene { commit, ticks, ..Scene::new(fmt, 500) };
                let mut fs = FrameSync::new();
                let seen = play(&s, &mut fs);
                let c = fs.counts();
                assert_eq!((c.too_old, c.lowered, seen.back, seen.none, seen.skipped), (0, 0, 0, 0, 0), "{} commit {commit}: {seen:?} {c:?}", fmt.name);
                let max = (fmt.fps() * MAX_LATENCY_S).round() as u64;
                assert!(fs.latency() <= max, "{} commit {commit}: latency {}", fmt.name, fs.latency());
                // Lue à son retard (la phase de la sortie est de 0,3 image), sans rien répéter
                // une fois calée.
                assert_eq!(fs.lag(), Some((commit - s.phase).ceil() as i64), "{} commit {commit}", fmt.name);
                assert!(c.repeats <= max, "{} commit {commit}: {seen:?} {c:?}", fmt.name);
            }
        }
    }

    /// Une source au bord (son image arrive tantôt avant, tantôt après la lecture) : la latence
    /// ne fait pas l'aller-retour toutes les dix secondes.
    #[test]
    fn a_source_on_the_edge_does_not_make_the_latency_bounce() {
        let ticks = 25 * 600;
        // Un commit 2,9 images après l'instant, avec une gigue de 0,1 image : au bord de la latence.
        let s = Scene { commit: 2.9, wjit: 0.1, phase: 0.0, ticks, ..Scene::new(P25, 500) };
        let mut fs = FrameSync::new();
        let seen = play(&s, &mut fs);
        let c = fs.counts();
        // Dix minutes : au plus une poignée de descentes (le délai double à chaque remontée).
        assert!(c.lowered <= 5 && seen.slips() <= 12, "{seen:?} {c:?}");
    }

    /// Un écrivain une image en avance sur l'heure (un ancien plugin qui écrit « à l'arrivée »),
    /// ou des trous isolés : lus sans rien d'autre que la répétition de chaque trou.
    #[test]
    fn a_writer_ahead_and_holes_are_read_cleanly() {
        for fmt in FORMATS {
            let s = Scene { lead: 1.0, ppm: 20.0, ticks: 60_000, ..Scene::new(fmt, 500) };
            let seen = play(&s, &mut FrameSync::new());
            assert!(seen.none == 0 && seen.repeated == 0 && seen.skipped <= 3 && seen.back == 0, "{} ahead: {seen:?}", fmt.name);
            let s = Scene { holes: vec![1500, 1600, 1601, 1900], ticks: 3000, ..Scene::new(fmt, 500) };
            let mut fs = FrameSync::new();
            let seen = play(&s, &mut fs);
            // Chaque trou : une image répétée à sa place, la suivante à l'heure.
            assert_eq!((seen.none, seen.repeated, seen.back, fs.counts().holes), (0, 4, 0, 4), "{} holes: {seen:?}", fmt.name);
            assert_eq!(fs.lag(), Some(LATENCY as i64));
        }
    }

    /// Un flux resté sur un anneau de 200 ms (créé avant le passage à 500 ms, ou par un écrivain
    /// qui ne lit pas `options.json`) : la lecture se tient dans ce qui est lisible, avec moins
    /// de recul toléré, sans jamais rester sans image ni alterner.
    #[test]
    fn a_200_ms_ring_is_read_within_what_it_keeps() {
        for fmt in FORMATS {
            for (lead, ppm) in [(0.0, 20.0), (0.0, -20.0), (1.0, 20.0), (1.0, -20.0)] {
                for phase in [0.1, 0.35, 0.6, 0.85] {
                    let s = Scene { lead, ppm, phase, ticks: 100_000, ..Scene::new(fmt, 200) };
                    let mut fs = FrameSync::new();
                    let seen = play(&s, &mut fs);
                    assert!(
                        seen.none == 0 && seen.back == 0 && seen.slips() <= 2 * drift_slips(ppm, s.ticks) + 2,
                        "{} lead {lead} {ppm} ppm phase {phase}: {seen:?} {:?}",
                        fmt.name,
                        fs.counts()
                    );
                }
            }
        }
        // 24 images/s dans 200 ms : trois images lisibles seulement. Avant : 38 % des tops sans image.
        let p24 = Fmt { name: "1080p24", num: 24, den: 1, interlaced: false };
        for ppm in [20.0, -20.0] {
            let s = Scene { ppm, ticks: 100_000, ..Scene::new(p24, 200) };
            let seen = play(&s, &mut FrameSync::new());
            assert!(seen.none == 0 && seen.slips() <= 2 * drift_slips(ppm, s.ticks) + 2, "24p {ppm} ppm: {seen:?}");
            assert!(play(&s, &mut Old::default()).none > 30_000);
        }
    }

    /// La sortie reprend après un arrêt plus long que l'anneau : l'image voulue est écrasée. Un
    /// recalage en avant, compté « trop vieux », pas une suite de trous.
    #[test]
    fn a_picture_already_overwritten_resyncs_forward_once() {
        for fmt in FORMATS {
            let step = fmt.step();
            let gc = fmt.grain_count(500);
            let mut fs = FrameSync::new();
            let world = |t: f64| {
                let head = (t - 0.12).floor() as u64 * step + step - 1;
                (t.floor() as u64 * step, head, head - gc + 2)
            };
            let mut picks = Vec::new();
            // 50 images, puis une seconde sans lecture (le fil arrêté), puis 50 images.
            for t in (0..50).map(|k| 3000.3 + k as f64).chain((0..50).map(|k| 3050.3 + fmt.fps().round() + k as f64)) {
                let (now, head, oldest) = world(t);
                let avail = |i: u64| {
                    if head < i + step - 1 {
                        Avail::NotYet
                    } else if i < oldest {
                        Avail::TooOld
                    } else {
                        Avail::Ready
                    }
                };
                let p = fs.decide(Window { now, head, oldest: Some(oldest), step, rate: fmt.fps() }, avail).unwrap();
                assert!(p.new);
                picks.push((now - p.first) / step);
            }
            let c = fs.counts();
            assert_eq!((c.too_old, c.resyncs, c.repeats, c.holes), (1, 1, 0, 0), "{}: {c:?}", fmt.name);
            assert!(picks.iter().all(|l| *l == LATENCY), "{}: {picks:?}", fmt.name);
        }
    }

    // ---------- L'écrivain ----------

    #[test]
    fn the_writer_absorbs_jitter_and_never_writes_ahead() {
        assert_eq!(place(None, 11, 2, 100), Some(10));
        // À son instant, ou jusqu'à une image après : à la suite.
        assert_eq!(place(Some(10), 12, 2, 100), Some(12));
        assert_eq!(place(Some(10), 13, 2, 100), Some(12));
        assert_eq!(place(Some(10), 14, 2, 100), Some(12));
        // En avance sur son instant (la source va plus vite que l'heure) : jetée.
        assert_eq!(place(Some(10), 10, 2, 100), None);
        assert_eq!(place(Some(10), 8, 2, 100), None);
        // Deux images de retard : un trou d'une image ; plus : elle repart de son instant.
        assert_eq!(place(Some(10), 16, 2, 100), Some(14));
        assert_eq!(place(Some(10), 18, 2, 100), Some(18));
        assert_eq!(place(Some(10), 40, 2, 100), Some(40));
        // L'heure revenue loin en arrière : la suite.
        assert_eq!(place(Some(1000), 8, 2, 100), Some(1002));
        // La dernière posée donnée par sa seconde trame.
        assert_eq!(place(Some(11), 12, 2, 100), Some(12));
    }

    /// Une source qui dérive contre l'heure du serveur, avec une gigue d'arrivée : `(jetées,
    /// trous, plus grand trou, avance la plus grande, retard le plus grand)` en images.
    fn drift_in(ppm: f64, jitter: f64, phase: f64, frames: usize, step: u64, seed: u64) -> (u64, u64, u64, i64, i64) {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ seed);
        let mut last: Option<u64> = None;
        let (mut dropped, mut holes, mut widest, mut ahead, mut behind) = (0u64, 0u64, 0u64, i64::MIN, i64::MIN);
        for n in 0..frames {
            // L'instant d'arrivée de l'image n (la source plus rapide : ppm > 0), à ± `jitter`.
            let t = 1000.0 + phase + n as f64 * (1.0 - ppm * 1e-6) + (rng.unit() - 0.5) * 2.0 * jitter;
            let at = t.floor() as u64 * step;
            match place(last, at, step, 10 * 25 * step) {
                None => dropped += 1,
                Some(i) => {
                    if let Some(l) = last {
                        let gap = (i - l) / step - 1;
                        holes += (gap > 0) as u64;
                        widest = widest.max(gap);
                    }
                    ahead = ahead.max(i as i64 - at as i64);
                    behind = behind.max(at as i64 - i as i64);
                    last = Some(i);
                }
            }
        }
        (dropped, holes, widest, ahead / step as i64, behind / step as i64)
    }

    /// Une caméra plus rapide ou plus lente que l'heure du serveur : une image jetée ou un trou
    /// d'une image par image d'écart, jamais une image posée en avance, jamais deux images vides
    /// d'un coup ; la gigue d'arrivée (un tiers d'image) n'ajoute rien.
    #[test]
    fn a_drifting_source_slips_one_picture_at_a_time_and_is_never_ahead() {
        for step in [1u64, 2] {
            for ppm in [15.0, 100.0, -15.0, -100.0] {
                for jitter in [0.0, 0.1, 0.3] {
                    for (k, phase) in [0.02, 0.5, 0.98].into_iter().enumerate() {
                        let frames = 400_000;
                        let (dropped, holes, widest, ahead, behind) = drift_in(ppm, jitter, phase, frames, step, 7 + k as u64);
                        let what = format!("step {step} {ppm} ppm jitter {jitter} phase {phase}: dropped {dropped} holes {holes} widest {widest} ahead {ahead} behind {behind}");
                        // Une image d'écart tous les 1/dérive ; une de plus au départ (une arrivée
                        // juste sur un bord).
                        let max = (ppm.abs() * 1e-6 * frames as f64).ceil() as u64 + 1;
                        assert!(ahead <= 0, "{what}");
                        assert!(behind <= 1, "{what}");
                        assert!(widest <= 1, "{what}");
                        if ppm > 0.0 {
                            assert!(dropped <= max && holes <= 1, "{what}");
                        } else {
                            assert!(holes <= max && dropped <= 1, "{what}");
                        }
                    }
                }
            }
        }
    }

    /// L'ancien `place` : une source rapide restait posée une image en avance, une source lente
    /// faisait des trous de deux images (constat C4 de l'audit).
    #[test]
    fn the_old_writer_logic_left_a_fast_source_ahead() {
        let old = |last: Option<u64>, at: u64| -> Option<u64> {
            let Some(l) = last else { return Some(at) };
            let next = l + 1;
            if at > next + 1 {
                Some(at)
            } else if at + 1 >= next {
                Some(next)
            } else {
                None
            }
        };
        let (mut last, mut ahead, mut widest) = (None, 0i64, 0u64);
        for n in 0..400_000 {
            let at = (1000.5 + n as f64 * (1.0 - 15e-6)).floor() as u64;
            if let Some(i) = old(last, at) {
                ahead = ahead.max(i as i64 - at as i64);
                last = Some(i);
            }
        }
        assert_eq!(ahead, 1);
        let mut last = None;
        for n in 0..400_000 {
            let at = (1000.5 + n as f64 * (1.0 + 15e-6)).floor() as u64;
            if let Some(i) = old(last, at) {
                widest = widest.max(last.map_or(0, |l| i - l - 1));
                last = Some(i);
            }
        }
        assert_eq!(widest, 2);
    }
}
