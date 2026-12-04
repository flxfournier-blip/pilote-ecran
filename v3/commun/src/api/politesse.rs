//! La politesse envers un site : un appel à la fois, un écart entre deux, une pause après un refus anti-robot (lot L1).
//!
//! Un site interrogé seul — une relance, une surveillance, une question par le MCP — ne doit jamais être martelé :
//! l'antifraude d'une banque ou l'anti-robot d'un portail bloque un compte qui s'interroge trop vite. Règles, qu'AUCUNE
//! option ne désactive :
//! - 1 s, plus un aléa de 0 à 300 ms, entre deux appels vers une même origine ;
//! - 300 appels par jour et par origine ;
//! - 3 sessions perdues de suite : pause d'1 h ; un refus anti-robot : pause de 24 h ;
//! - un `Retry-After` au-delà de 60 s : pause jusque-là (24 h au plus) ; de 60 s ou moins, sur une LECTURE : attente
//!   puis UN nouvel essai, si l'échéance le permet ([`reessai`]) ; une écriture n'est jamais réessayée ;
//! - une réponse conforme remet le compteur d'échecs à zéro ;
//! - une horloge du poste en avance, puis corrigée, ne bloque rien : le registre est recalé à la lecture
//!   ([`lire_recale`] : un dernier appel daté du futur revient à maintenant, une pause ne dépasse jamais 24 h).
//!
//! Des fonctions pures ([`decider`], [`noter`], [`reessai`], [`reprendre`]) sur un [`Registre`], tenu dans
//! `R/politesse.json` (0600, écrit d'un coup) et lu sous un verrou du processus ([`avec`]). L'heure vient de la
//! plateforme ([`Horloge`]) : aucune horloge lue ici, tout s'éprouve à heure fixe. Un seul `fetch` rejoué à la fois sur
//! le poste : c'est le verrou de la plateforme (`service/src/navigateur/api.rs`, `windows/src/trafic.rs`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::verdict::{Etat, Verdict};

/// L'écart minimal entre deux appels vers une même origine, en secondes (plus l'aléa).
pub const ECART_S: f64 = 1.0;
/// L'aléa ajouté à l'écart, au plus (millisecondes).
pub const ALEA_MAX_MS: u64 = 300;
/// Appels par jour et par origine, au plus.
pub const PLAFOND_JOUR: u32 = 300;
/// Sessions perdues de suite avant la pause.
pub const SESSIONS_DE_SUITE: u32 = 3;
/// La pause après des sessions perdues de suite.
pub const PAUSE_SESSIONS_S: f64 = 3600.0;
/// La pause après un refus anti-robot, et la plus longue de toutes.
pub const PAUSE_MAX_S: f64 = 86_400.0;
/// Un `Retry-After` jusqu'à cette durée s'attend (lecture : un nouvel essai) ; au-delà, c'est une pause.
pub const ATTENTE_MAX_S: u64 = 60;
/// Un 429 qui ne dit pas quand revenir : la pause par défaut.
pub const PAUSE_LIMITE_S: f64 = 60.0;
/// Le fichier du registre, dans le dossier des captures.
pub const FICHIER: &str = "politesse.json";

// ---------------------------------------------------------------------------------------------------------------
// L'heure de la plateforme.

/// L'heure donnée par la plateforme : l'instant (secondes depuis 1970) et l'heure locale au même instant
/// (`AAAA-MM-JJTHH:MM:SS`). Le décalage local se lit sur la paire : rien d'autre n'est demandé au système.
#[derive(Clone, Debug, PartialEq)]
pub struct Horloge {
    pub epoch: f64,
    pub local: String,
}

/// Jours depuis 1970 d'une date civile (algorithme de H. Hinnant, l'inverse de [`super::iso_utc`]).
fn jours_depuis_1970(an: i64, mois: i64, jour: i64) -> i64 {
    let an = if mois <= 2 { an - 1 } else { an };
    let ere = an.div_euclid(400);
    let yoe = an - ere * 400;
    let mp = (mois + 9) % 12;
    let doy = (153 * mp + 2) / 5 + jour - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    ere * 146_097 + doe - 719_468
}

/// `AAAA-MM-JJTHH:MM:SS` (le reste ignoré) → secondes depuis 1970, lues comme si c'était l'heure UTC.
pub(crate) fn secondes_civiles(t: &str) -> Option<i64> {
    let n = |a: usize, b: usize| t.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (an, mois, jour) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, m, s) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if !(1..=12).contains(&mois) || !(1..=31).contains(&jour) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    Some(jours_depuis_1970(an, mois, jour) * 86_400 + h * 3600 + m * 60 + s)
}

/// Une date HTTP (`Wed, 21 Oct 2015 07:28:00 GMT`) → secondes depuis 1970. Les formes anciennes : rien.
pub(crate) fn date_http(v: &str) -> Option<f64> {
    let m: Vec<&str> = v.split_whitespace().collect();
    if m.len() != 6 || !m[5].eq_ignore_ascii_case("GMT") {
        return None;
    }
    const MOIS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mois = MOIS.iter().position(|x| m[2].eq_ignore_ascii_case(x))? as i64 + 1;
    let (jour, an) = (m[1].parse::<i64>().ok()?, m[3].parse::<i64>().ok()?);
    let hms: Vec<i64> = m[4].split(':').filter_map(|x| x.parse().ok()).collect();
    if hms.len() != 3 || !(1..=31).contains(&jour) {
        return None;
    }
    Some((jours_depuis_1970(an, mois, jour) * 86_400 + hms[0] * 3600 + hms[1] * 60 + hms[2]) as f64)
}

impl Horloge {
    /// Le jour local (`AAAA-MM-JJ`) : celui du plafond des appels.
    pub fn jour(&self) -> String {
        self.local.chars().take(10).collect()
    }

    /// L'écart entre l'heure locale et l'heure UTC, en secondes (à la minute près).
    fn decalage(&self) -> i64 {
        match secondes_civiles(&self.local) {
            Some(l) => ((l as f64 - self.epoch.floor()) / 60.0).round() as i64 * 60,
            None => 0,
        }
    }

    /// L'heure locale de l'instant `t` : `AAAA-MM-JJTHH:MM:SS`.
    pub fn local_de(&self, t: f64) -> String {
        super::iso_utc(t.floor() + self.decalage() as f64).chars().take(19).collect()
    }

    /// « 10:40 » le même jour, « 05/12 10:40 » un autre jour, « 01/01/2031 10:40 » une autre année.
    pub fn quand(&self, t: f64) -> String {
        let l = self.local_de(t);
        let hm = l.get(11..16).unwrap_or("").to_string();
        let (jour, mois) = (l.get(8..10).unwrap_or(""), l.get(5..7).unwrap_or(""));
        if l.get(..10) == self.local.get(..10) {
            hm
        } else if l.get(..4) == self.local.get(..4) {
            format!("{jour}/{mois} {hm}")
        } else {
            format!("{jour}/{mois}/{} {hm}", l.get(..4).unwrap_or(""))
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le registre.

/// Ce qu'on sait d'une origine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Origine {
    /// Le dernier appel parti (secondes depuis 1970).
    #[serde(default)]
    pub dernier: f64,
    /// Le jour local du compte d'appels.
    #[serde(default)]
    pub jour: String,
    #[serde(default)]
    pub appels: u32,
    /// Sessions perdues de suite.
    #[serde(default)]
    pub echecs_suite: u32,
    /// En pause jusqu'à cet instant.
    #[serde(default)]
    pub pause_jusqu: Option<f64>,
    /// Pourquoi (« anti-robot détecté »…), jamais une valeur.
    #[serde(default)]
    pub raison: Option<String>,
}

/// Le registre de politesse : une entrée par origine appelée.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Registre {
    pub version: u32,
    #[serde(default)]
    pub origines: BTreeMap<String, Origine>,
}

impl Default for Registre {
    fn default() -> Self {
        Registre {
            version: 1,
            origines: BTreeMap::new(),
        }
    }
}

/// Ce que dit la politesse avant un appel.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// L'appel peut partir.
    Partir,
    /// Il partira dans tant de millisecondes.
    Attendre(u64),
    /// Il ne part pas : pourquoi, et jusqu'à quand (une pause), s'il y a un « quand ».
    Refuser { raison: String, jusqu: Option<f64> },
}

/// Avant un appel vers `origine` : partir, attendre, ou refuser. `alea_ms` (0 à 300) : tiré UNE fois par relance.
pub fn decider(r: &Registre, origine: &str, maintenant: f64, jour: &str, alea_ms: u64) -> Decision {
    let Some(o) = r.origines.get(origine) else {
        return Decision::Partir;
    };
    // Aucune pause ne dure plus de `PAUSE_MAX_S` : une fin plus lointaine vient d'une horloge qui était en avance
    // ([`recaler`] la réécrit ; ici elle est bornée, pour qui décide sur un registre non recalé).
    if let Some(p) = o.pause_jusqu.filter(|p| *p > maintenant).map(|p| p.min(maintenant + PAUSE_MAX_S)) {
        let reste = p - maintenant;
        // Une pause qui finit dans la minute s'attend (un `Retry-After` court) ; au-delà, elle refuse.
        return if reste <= ATTENTE_MAX_S as f64 {
            Decision::Attendre((reste * 1000.0).ceil() as u64 + alea_ms.min(ALEA_MAX_MS))
        } else {
            Decision::Refuser {
                raison: o.raison.clone().unwrap_or_else(|| "pause".into()),
                jusqu: Some(p),
            }
        };
    }
    if o.jour == jour && o.appels >= PLAFOND_JOUR {
        return Decision::Refuser {
            raison: format!("{PLAFOND_JOUR} appels aujourd'hui : plafond du jour atteint"),
            jusqu: None,
        };
    }
    // L'attente n'excède jamais l'écart lui-même : un dernier appel daté du futur (l'horloge du poste était en
    // avance) ne fait pas attendre des années.
    let ecart = ECART_S + alea_ms.min(ALEA_MAX_MS) as f64 / 1000.0;
    let permis = o.dernier.min(maintenant) + ecart;
    if maintenant < permis {
        return Decision::Attendre(((permis - maintenant) * 1000.0).ceil() as u64);
    }
    Decision::Partir
}

/// Après un appel parti vers `origine` (le `fetch` atteint, quelle que soit la réponse) : le compte du jour, l'heure
/// du dernier appel, et la pause qu'appelle le verdict.
pub fn noter(r: &mut Registre, origine: &str, v: &Verdict, maintenant: f64, jour: &str) {
    let o = r.origines.entry(origine.to_string()).or_default();
    if o.jour != jour {
        o.jour = jour.to_string();
        o.appels = 0;
    }
    o.appels = o.appels.saturating_add(1);
    o.dernier = maintenant;
    let mut pause = |duree: f64, raison: &str| {
        let fin = maintenant + duree.min(PAUSE_MAX_S);
        // Une pause plus longue déjà en cours n'est jamais raccourcie.
        if o.pause_jusqu.is_none_or(|p| p < fin) {
            o.pause_jusqu = Some(fin);
            o.raison = Some(raison.to_string());
        }
    };
    match v.etat {
        Etat::Conforme => o.echecs_suite = 0,
        Etat::SessionPerdue => {
            o.echecs_suite += 1;
            if o.echecs_suite >= SESSIONS_DE_SUITE {
                o.echecs_suite = 0;
                pause(PAUSE_SESSIONS_S, "3 sessions perdues de suite");
            }
        }
        Etat::Bloque => pause(PAUSE_MAX_S, "anti-robot détecté"),
        Etat::Limite => pause(
            v.reessayer_s.map(|s| s as f64).unwrap_or(PAUSE_LIMITE_S),
            "le site limite les appels",
        ),
        _ => {}
    }
}

/// Le nouvel essai d'une lecture limitée par un `Retry-After` de 60 s ou moins : l'attente (secondes) ; jamais pour
/// une écriture, jamais deux fois (`deja`).
pub fn reessai(v: &Verdict, methode: &str, deja: bool) -> Option<u64> {
    if deja || !super::est_lecture(methode) || v.etat != Etat::Limite {
        return None;
    }
    v.reessayer_s.filter(|s| *s <= ATTENTE_MAX_S)
}

/// Lève la pause des origines qui relèvent de `motif` (`commun::api::sites`) ; rend celles qui étaient en pause.
pub fn reprendre(r: &mut Registre, motif: &str, maintenant: f64) -> Vec<String> {
    let motifs = vec![motif.to_lowercase()];
    let mut levees = vec![];
    for (origine, o) in r.origines.iter_mut() {
        if !super::sites::correspond(origine, &motifs) {
            continue;
        }
        if o.pause_jusqu.is_some_and(|p| p > maintenant) {
            levees.push(origine.clone());
        }
        o.pause_jusqu = None;
        o.raison = None;
        o.echecs_suite = 0;
    }
    levees
}

// ---------------------------------------------------------------------------------------------------------------
// Les mots.

/// Le refus d'un appel (le résumé) : rien n'est parti.
pub fn refus_texte(origine: &str, d: &Decision, h: &Horloge) -> String {
    match d {
        Decision::Refuser { raison, jusqu: Some(p) } => {
            format!("politesse : {origine} en pause jusqu'à {} ({raison}) — rien n'est parti", h.quand(*p))
        }
        Decision::Refuser { raison, jusqu: None } => format!("politesse : {origine} : {raison} — rien n'est parti"),
        Decision::Attendre(ms) => format!(
            "politesse : prochain appel vers {origine} permis dans {} s — rien n'est parti",
            ms.div_ceil(1000)
        ),
        Decision::Partir => String::new(),
    }
}

/// La suite d'un refus : quoi faire, et qui le fait.
pub fn refus_suite(origine: &str, d: &Decision) -> String {
    match d {
        Decision::Refuser { raison, jusqu: Some(_) } if raison.contains("anti-robot") => format!(
            "dis-le à Félix : qu'il ouvre le site lui-même dans le navigateur de l'agent, puis lance \
             `ecran api politesse {origine} --reprendre` à son terminal quand c'est réglé (un agent ne lève pas cette pause)"
        ),
        Decision::Refuser { jusqu: Some(_), .. } => {
            "relance après l'heure dite (`ecran api politesse` pour l'état des sites)".to_string()
        }
        Decision::Refuser { .. } => "le compte repart demain (`ecran api politesse` pour l'état des sites)".to_string(),
        _ => "relance dans un instant, ou avec `--delai S` plus long".to_string(),
    }
}

/// Une ligne de `ecran api politesse` : « https://site · 14 appels aujourd'hui · prochain permis maintenant ».
pub fn ligne(origine: &str, o: &Origine, h: &Horloge) -> String {
    let appels = if o.jour == h.jour() { o.appels } else { 0 };
    let etat = match o.pause_jusqu.filter(|p| *p > h.epoch) {
        Some(p) => format!("EN PAUSE jusqu'à {} ({})", h.quand(p), o.raison.as_deref().unwrap_or("pause")),
        None if appels >= PLAFOND_JOUR => "plafond du jour atteint".to_string(),
        None => {
            let permis = o.dernier + ECART_S;
            if permis > h.epoch {
                format!("prochain permis dans {} s", (permis - h.epoch).ceil() as u64)
            } else {
                "prochain permis maintenant".to_string()
            }
        }
    };
    let suite = if o.echecs_suite > 0 {
        format!(" · {} session(s) perdue(s) de suite", o.echecs_suite)
    } else {
        String::new()
    };
    format!("{origine} · {appels} appel(s) aujourd'hui · {etat}{suite}")
}

pub fn ligne_json(origine: &str, o: &Origine, h: &Horloge) -> Value {
    let pause = o.pause_jusqu.filter(|p| *p > h.epoch);
    json!({"origine": origine, "appels_aujourdhui": if o.jour == h.jour() { o.appels } else { 0 },
        "en_pause": pause.is_some(), "pause_jusqu": pause, "pause_jusqu_local": pause.map(|p| h.local_de(p)),
        "raison": pause.and(o.raison.clone()), "echecs_suite": o.echecs_suite, "dernier_local": h.local_de(o.dernier)})
}

/// Les origines qui relèvent de `motif` (toutes sans motif).
pub fn choisies<'a>(r: &'a Registre, motif: Option<&str>) -> Vec<(&'a String, &'a Origine)> {
    let motifs: Vec<String> = motif.map(|m| vec![m.to_lowercase()]).unwrap_or_default();
    r.origines
        .iter()
        .filter(|(o, _)| motifs.is_empty() || super::sites::correspond(o, &motifs))
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Le fichier, sous le verrou du processus.

fn verrou() -> &'static Mutex<()> {
    static V: Mutex<()> = Mutex::new(());
    &V
}

pub fn chemin(racine: &Path) -> PathBuf {
    racine.join(FICHIER)
}

/// Relit le registre. Absent : vide ; illisible : vide aussi (il se réécrit au prochain appel).
pub fn lire(racine: &Path) -> Registre {
    std::fs::read(chemin(racine))
        .ok()
        .and_then(|b| serde_json::from_slice::<Registre>(&b).ok())
        .unwrap_or_default()
}

/// Ce qu'une horloge du poste en avance, puis corrigée, a laissé dans le registre (reprise de C44) : un dernier appel
/// daté du futur est ramené à maintenant ; une pause qui finirait à plus de [`PAUSE_MAX_S`] d'ici — aucune pause ne
/// dure plus — repart de maintenant, pour sa plus longue durée (on ne sait plus quand elle a été posée : elle est
/// tenue en entier, une fois). Rend vrai si le registre a changé. Un écart d'horloge ordinaire (moins d'une minute)
/// n'est pas une avance.
pub fn recaler(r: &mut Registre, maintenant: f64) -> bool {
    const MARGE_S: f64 = 60.0;
    let mut change = false;
    for o in r.origines.values_mut() {
        if o.dernier > maintenant + MARGE_S {
            o.dernier = maintenant;
            change = true;
        }
        if o.pause_jusqu.is_some_and(|p| p > maintenant + PAUSE_MAX_S + MARGE_S) {
            o.pause_jusqu = Some(maintenant + PAUSE_MAX_S);
            change = true;
        }
    }
    change
}

/// Le registre lu pour décider, recalé sur l'heure du poste ([`recaler`]) et réécrit s'il l'a été.
pub fn lire_recale(racine: &Path, maintenant: f64) -> Registre {
    let recale = avec(racine, |r| {
        recaler(r, maintenant);
        r.clone()
    });
    recale.unwrap_or_else(|_| {
        let mut r = lire(racine);
        recaler(&mut r, maintenant);
        r
    })
}

/// Écrit le registre (0600, dossier 0700, d'un coup).
pub fn ecrire(racine: &Path, r: &Registre) -> Result<(), String> {
    super::dossier_prive(racine)?;
    let texte = serde_json::to_vec_pretty(r).map_err(|e| e.to_string())?;
    super::ecrire_prive(&chemin(racine), &texte)
}

/// Lit le registre, y applique `f`, l'écrit s'il a changé — sous le verrou du processus (deux relances ne se marchent
/// pas dessus). `Err` : le registre n'a pas pu s'écrire (ce que `f` a changé est perdu).
pub fn avec<T>(racine: &Path, f: impl FnOnce(&mut Registre) -> T) -> Result<T, String> {
    let _v = verrou().lock().unwrap_or_else(|x| x.into_inner());
    let mut r = lire(racine);
    let avant = r.clone();
    let t = f(&mut r);
    if r != avant {
        ecrire(racine, &r)?;
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::verdict::{Etat, Verdict};

    fn v(etat: Etat, ra: Option<u64>) -> Verdict {
        Verdict {
            etat,
            reessayer_s: ra,
            ..Default::default()
        }
    }

    const O: &str = "https://www.exemple.fr";
    const J: &str = "2026-12-04";

    #[test]
    fn heures_locales_et_dates_http() {
        // Paris en hiver : UTC+1.
        let h = Horloge {
            epoch: 1_796_374_800.0,
            local: "2026-12-04T10:00:00".into(),
        };
        assert_eq!(super::super::iso_utc(h.epoch), "2026-12-04T09:00:00.000Z");
        assert_eq!(h.jour(), "2026-12-04");
        assert_eq!(h.local_de(h.epoch + 2400.0), "2026-12-04T10:40:00");
        assert_eq!(h.quand(h.epoch + 2400.0), "10:40");
        assert_eq!(h.quand(h.epoch + 86_400.0), "05/12 10:00");
        assert_eq!(secondes_civiles("1970-01-01T00:00:00"), Some(0));
        assert_eq!(secondes_civiles("2026-12-04T09:00:00"), Some(1_796_374_800));
        assert_eq!(secondes_civiles("pas une date"), None);
        assert_eq!(date_http("Fri, 04 Dec 2026 09:00:00 GMT"), Some(1_796_374_800.0));
        assert_eq!(date_http("Fri, 04 Dec 2026 09:00:00"), None);
        assert_eq!(date_http("demain"), None);
    }

    /// L'écart d'1 s plus l'aléa, l'horloge injectée.
    #[test]
    fn espacement() {
        let mut r = Registre::default();
        assert_eq!(decider(&r, O, 1000.0, J, 120), Decision::Partir, "origine inconnue");
        noter(&mut r, O, &v(Etat::Conforme, None), 1000.0, J);
        assert_eq!(decider(&r, O, 1000.2, J, 0), Decision::Attendre(800));
        assert_eq!(decider(&r, O, 1000.2, J, 300), Decision::Attendre(1100));
        assert_eq!(decider(&r, O, 1000.2, J, 5000), Decision::Attendre(1100), "aléa borné à 300 ms");
        assert_eq!(decider(&r, O, 1001.5, J, 300), Decision::Partir);
        assert_eq!(decider(&r, "https://autre.fr", 1000.2, J, 0), Decision::Partir, "une autre origine");
    }

    /// 300 appels par jour, le compte repart le jour suivant.
    #[test]
    fn plafond_du_jour_et_changement_de_jour() {
        let mut r = Registre::default();
        let mut t = 0.0;
        for _ in 0..PLAFOND_JOUR {
            t += 2.0;
            noter(&mut r, O, &v(Etat::Conforme, None), t, J);
        }
        assert_eq!(r.origines[O].appels, PLAFOND_JOUR);
        let d = decider(&r, O, t + 5.0, J, 0);
        assert!(matches!(&d, Decision::Refuser { raison, jusqu: None } if raison.contains("300 appels")), "{d:?}");
        assert_eq!(decider(&r, O, t + 5.0, "2026-12-05", 0), Decision::Partir, "jour suivant");
        noter(&mut r, O, &v(Etat::Conforme, None), t + 6.0, "2026-12-05");
        assert_eq!(r.origines[O].appels, 1);
    }

    /// 3 sessions perdues de suite : 1 h de pause ; un conforme remet le compte à zéro.
    #[test]
    fn trois_sessions_perdues() {
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::SessionPerdue, None), 10.0, J);
        noter(&mut r, O, &v(Etat::SessionPerdue, None), 20.0, J);
        noter(&mut r, O, &v(Etat::Conforme, None), 30.0, J);
        assert_eq!(r.origines[O].echecs_suite, 0, "un conforme remet à zéro");
        noter(&mut r, O, &v(Etat::SessionPerdue, None), 40.0, J);
        noter(&mut r, O, &v(Etat::ErreurSite, None), 50.0, J);
        noter(&mut r, O, &v(Etat::SessionPerdue, None), 60.0, J);
        assert_eq!(decider(&r, O, 70.0, J, 0), Decision::Partir);
        noter(&mut r, O, &v(Etat::SessionPerdue, None), 70.0, J);
        let d = decider(&r, O, 80.0, J, 0);
        assert_eq!(
            d,
            Decision::Refuser {
                raison: "3 sessions perdues de suite".into(),
                jusqu: Some(70.0 + 3600.0)
            }
        );
        // La dernière minute de la pause s'attend.
        assert_eq!(decider(&r, O, 70.0 + 3570.0, J, 0), Decision::Attendre(30_000));
        assert_eq!(decider(&r, O, 70.0 + 3601.5, J, 0), Decision::Partir);
    }

    /// Un refus anti-robot : 24 h ; seule `reprendre` la lève avant.
    #[test]
    fn anti_robot_24_h_et_reprise() {
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Bloque, None), 100.0, J);
        let d = decider(&r, O, 3700.0, J, 0);
        assert_eq!(
            d,
            Decision::Refuser {
                raison: "anti-robot détecté".into(),
                jusqu: Some(100.0 + 86_400.0)
            }
        );
        let h = Horloge {
            epoch: 3700.0,
            local: "1970-01-01T02:01:40".into(),
        };
        let t = refus_texte(O, &d, &h);
        assert!(t.contains("en pause jusqu'à 02/01 01:01 (anti-robot détecté) — rien n'est parti"), "{t}");
        assert!(refus_suite(O, &d).contains("--reprendre"));
        let l = ligne(O, &r.origines[O], &h);
        assert!(l.contains("EN PAUSE jusqu'à") && l.contains("anti-robot"), "{l}");
        // Un conforme (impossible pendant la pause, mais une autre ligne) ne raccourcit pas une pause longue.
        noter(&mut r, O, &v(Etat::Limite, Some(2)), 200.0, J);
        assert_eq!(r.origines[O].pause_jusqu, Some(100.0 + 86_400.0), "une pause plus longue n'est jamais raccourcie");
        assert_eq!(reprendre(&mut r, "exemple.fr", 3700.0), vec![O.to_string()]);
        assert_eq!(decider(&r, O, 3700.0, J, 0), Decision::Partir);
        assert!(reprendre(&mut r, "autre.fr", 3700.0).is_empty());
    }

    /// `Retry-After` : 2 s sur une lecture, attente puis un seul nouvel essai ; 3600 s, une pause ; une écriture
    /// n'est jamais réessayée.
    #[test]
    fn retry_after_court_long_et_ecriture() {
        let deux = v(Etat::Limite, Some(2));
        assert_eq!(reessai(&deux, "GET", false), Some(2));
        assert_eq!(reessai(&deux, "GET", true), None, "un seul nouvel essai");
        assert_eq!(reessai(&deux, "POST", false), None, "une écriture n'est jamais réessayée");
        assert_eq!(reessai(&v(Etat::Limite, Some(3600)), "GET", false), None);
        assert_eq!(reessai(&v(Etat::Limite, None), "GET", false), None);
        assert_eq!(reessai(&v(Etat::SessionPerdue, Some(2)), "GET", false), None);

        let mut r = Registre::default();
        noter(&mut r, O, &deux, 10.0, J);
        assert_eq!(decider(&r, O, 10.5, J, 100), Decision::Attendre(1600), "la pause courte s'attend");
        assert_eq!(decider(&r, O, 12.0, J, 0), Decision::Partir, "la pause finie, l'écart d'1 s depuis le 429 est passé");
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Limite, Some(3600)), 10.0, J);
        assert!(matches!(decider(&r, O, 20.0, J, 0), Decision::Refuser { jusqu: Some(p), .. } if p == 3610.0));
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Limite, Some(999_999)), 10.0, J);
        assert_eq!(r.origines[O].pause_jusqu, Some(10.0 + 86_400.0), "24 h au plus");
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Limite, None), 10.0, J);
        assert_eq!(r.origines[O].pause_jusqu, Some(70.0), "un 429 muet : une minute");
    }

    /// Reprise de C44 : un appel parti pendant que l'horloge du poste était en avance (ici de quatre ans) laisse un
    /// `dernier`, parfois une pause, datés du futur. L'horloge corrigée, la politesse faisait attendre quatre ans :
    /// toute relance vers cette origine était refusée, et une surveillance tournait à vide à chaque tour.
    #[test]
    fn une_horloge_en_avance_puis_corrigee_ne_bloque_pas() {
        let (futur, present) = (1_924_941_600.0, 1_796_637_600.0);
        // Un appel conforme noté en 2031, puis l'horloge revient en 2026.
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Conforme, None), futur, "2031-01-01");
        match decider(&r, O, present, J, 0) {
            Decision::Partir => {}
            Decision::Attendre(ms) => assert!(ms <= 1300, "au plus l'écart, pas quatre ans : {ms} ms"),
            d => panic!("{d:?}"),
        }
        assert!(recaler(&mut r, present), "le registre est recalé");
        assert_eq!(r.origines[O].dernier, present, "le dernier appel est ramené à maintenant");
        assert!(matches!(decider(&r, O, present, J, 0), Decision::Attendre(ms) if ms <= 1000));
        assert_eq!(decider(&r, O, present + 2.0, J, 0), Decision::Partir);
        assert!(!recaler(&mut r, present + 2.0), "rien de plus à recaler");
        // Une pause posée en 2031 (anti-robot, 24 h) : elle ne dure jamais plus de 24 h à partir de maintenant.
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Bloque, None), futur, "2031-01-01");
        match decider(&r, O, present, J, 0) {
            Decision::Refuser { jusqu: Some(j), .. } => assert!(j <= present + PAUSE_MAX_S, "bornée à 24 h : {}", j - present),
            d => panic!("{d:?}"),
        }
        assert!(recaler(&mut r, present));
        assert_eq!(r.origines[O].pause_jusqu, Some(present + PAUSE_MAX_S), "la pause repart de maintenant, une fois");
        assert!(matches!(decider(&r, O, present + 3600.0, J, 0), Decision::Refuser { .. }), "elle tient");
        assert!(!recaler(&mut r, present + 3600.0), "et ne glisse pas");
        assert_eq!(decider(&r, O, present + PAUSE_MAX_S + 5.0, J, 0), Decision::Partir, "puis elle finit");
        // Une pause ordinaire (posée à l'instant) et un dernier appel d'il y a une demi-seconde : rien n'est touché.
        let mut r = Registre::default();
        noter(&mut r, O, &v(Etat::Bloque, None), present, J);
        let avant = r.clone();
        assert!(!recaler(&mut r, present - 0.5) && r == avant, "un demi-pas d'horloge n'est pas une avance");
        // Sur le disque : `lire_recale` écrit le registre recalé.
        let t = std::env::temp_dir().join(format!("ecran-politesse-avance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        avec(&t, |r| noter(r, O, &v(Etat::Conforme, None), futur, "2031-01-01")).unwrap();
        assert_eq!(lire_recale(&t, present).origines[O].dernier, present);
        assert_eq!(lire(&t).origines[O].dernier, present, "écrit");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn registre_ecrit_prive_et_relu() {
        let t = std::env::temp_dir().join(format!("ecran-politesse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        avec(&t, |r| noter(r, O, &v(Etat::Bloque, None), 10.0, J)).unwrap();
        let r = lire(&t);
        assert_eq!(r.version, 1);
        assert_eq!(r.origines[O].raison.as_deref(), Some("anti-robot détecté"));
        let brut: Value = serde_json::from_slice(&std::fs::read(chemin(&t)).unwrap()).unwrap();
        assert_eq!(brut["origines"][O]["pause_jusqu"], json!(86_410.0));
        assert_eq!(brut["origines"][O]["appels"], json!(1));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(chemin(&t)).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&t).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // Illisible : vide, et réécrit au prochain appel.
        std::fs::write(chemin(&t), b"{pas du json").unwrap();
        assert_eq!(lire(&t), Registre::default());
        let n = avec(&t, |r| r.origines.len()).unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&t);
    }
}
