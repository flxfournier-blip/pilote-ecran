//! Les plages de valeurs et les dates vivantes (`--pour`, `--toutes-pages`, `@aujourdhui`) (lot L4).
//!
//! Trois morceaux, sans réseau ni horloge cachée (l'heure du rejeu est passée par la plateforme, [`Horloge`]) :
//! - **dates vivantes** : une valeur de `--param` (donnée ou gardée) qui commence par `@` (`@aujourdhui-30j`,
//!   `@debut-mois`, `@maintenant`…) est résolue au moment du rejeu ([`resoudre`], en tête de `rejouer` sous Linux et
//!   sous Windows), dans le format de la valeur CAPTURÉE du paramètre : `03/11/2026` reste `JJ/MM/AAAA`, un epoch en
//!   millisecondes reste un epoch en millisecondes. Sans elles, une relance gardée sur `du=2026-11-03` lirait la même
//!   période pour toujours ; `garder` le dit ([`juger_garde`]) ;
//! - **séries** : `--pour PARAM=PLAGE` ([`lire_pour`], [`valeurs`], [`valeurs_du_fichier`]) et `--toutes-pages`
//!   ([`detecter_pages`]). Le [`Parcours`] décide, après chaque appel, de la valeur suivante ou de la fin (premier
//!   appel non conforme, liste vide, dernière page…) ; la boucle est dans la COMMANDE (`cli/src/api/serie.rs`,
//!   `windows/src/api_serie.rs`) : un appel complet par valeur (réservation, STOP, politesse, verdict) et une pause
//!   entre deux. Le [`Bilan`] en fait les sorties : texte, `--json`, `--champ` (lignes « VALEUR : … ») et `--csv` (UN
//!   tableau dont la première colonne porte le nom du paramètre) ;
//! - [`lecture_sure`] : seule une LECTURE sans allure d'action se répète toute seule (un `GET /deconnexion`,
//!   `/panier/addToCart`, `?logout=1` ou `?action=supprimer` rejoué 24 fois serait une catastrophe) ; et ce qui part à
//!   chaque pas est ce qui a été jugé ([`Jugement`] : la capture écrite par son identifiant, l'appel gardé relu).
//!
//! Aucune valeur parcourue ni date ne va au journal (la commande n'y met que le nom du paramètre et le nombre
//! d'appels), et aucun message d'erreur d'ici ne répète une valeur donnée ou reçue.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use super::Echange;
use crate::{Code, Effet, Enveloppe, Livraison, Preuve};

// ---------------------------------------------------------------------------------------------------------------
// Les dates.

/// Un jour du calendrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub annee: i32,
    pub mois: u32,
    pub jour: u32,
}

fn bissextile(a: i32) -> bool {
    (a % 4 == 0 && a % 100 != 0) || a % 400 == 0
}

fn jours_du_mois(a: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if bissextile(a) => 29,
        _ => 28,
    }
}

/// Des chiffres seulement (ni signe, ni espace).
fn nombre(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 18 || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Une année plausible pour une date de site (écarte les identifiants qui ont la forme d'une date).
fn annee_plausible(a: u64) -> Option<i32> {
    (1900..=2100).contains(&a).then_some(a as i32)
}

impl Date {
    pub fn new(annee: i32, mois: u32, jour: u32) -> Option<Date> {
        ((1..=12).contains(&mois) && jour >= 1 && jour <= jours_du_mois(annee, mois)).then_some(Date { annee, mois, jour })
    }

    /// `AAAA-MM-JJ`.
    pub fn lire(s: &str) -> Option<Date> {
        let b = s.as_bytes();
        if !s.is_ascii() || b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        Date::new(annee_plausible(nombre(&s[..4])?)?, nombre(&s[5..7])? as u32, nombre(&s[8..])? as u32)
    }

    /// `AAAA-MM-JJ`.
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.annee, self.mois, self.jour)
    }

    /// Les jours depuis le 1er janvier 1970 (calendrier grégorien proleptique).
    fn en_jours(self) -> i64 {
        let m = i64::from(self.mois);
        let y = i64::from(self.annee) - i64::from(m <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(self.jour) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn depuis_jours(z: i64) -> Date {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let jour = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let mois = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Date { annee: (yoe + era * 400 + i64::from(mois <= 2)) as i32, mois, jour }
    }

    pub fn plus_jours(self, n: i64) -> Date {
        Date::depuis_jours(self.en_jours() + n)
    }

    /// N mois plus tard (ou plus tôt) ; le jour est ramené au dernier du mois au besoin (31 mars − 1 mois = 28 ou
    /// 29 février).
    pub fn plus_mois(self, n: i64) -> Date {
        let total = i64::from(self.annee) * 12 + i64::from(self.mois) - 1 + n;
        let (annee, mois) = (total.div_euclid(12) as i32, total.rem_euclid(12) as u32 + 1);
        Date { annee, mois, jour: self.jour.min(jours_du_mois(annee, mois)) }
    }

    fn debut_mois(self) -> Date {
        Date { jour: 1, ..self }
    }

    fn fin_mois(self) -> Date {
        Date { jour: jours_du_mois(self.annee, self.mois), ..self }
    }
}

/// `AAAA-MM-JJTHH:MM:SS` (l'heure locale des plateformes) → le jour et la seconde du jour.
fn lire_local(s: &str) -> Option<(Date, u32)> {
    let d = Date::lire(s.get(..10)?)?;
    let b = s.as_bytes();
    if b.len() != 19 || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (h, m, sec) = (nombre(&s[11..13])?, nombre(&s[14..16])?, nombre(&s[17..19])?);
    (h < 24 && m < 60 && sec < 61).then_some((d, (h * 3600 + m * 60 + sec.min(59)) as u32))
}

/// La variable qui impose le jour du rejeu, pour les essais : lue HORS du poste réel seulement ([`date_d_essai`]).
pub const VARIABLE_ESSAI: &str = "ECRAN_AUJOURDHUI_ESSAI";

/// `ECRAN_AUJOURDHUI_ESSAI=AAAA-MM-JJ`, hors du poste réel seulement (sur le poste, le jour est toujours le vrai).
pub fn date_d_essai(poste_reel: bool) -> Option<Date> {
    if poste_reel {
        return None;
    }
    std::env::var(VARIABLE_ESSAI).ok().and_then(|v| Date::lire(v.trim()))
}

/// L'heure du rejeu, telle que la plateforme la voit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Horloge {
    /// Le jour, en heure locale (ou celui de `ECRAN_AUJOURDHUI_ESSAI`, hors du poste réel).
    pub aujourdhui: Date,
    /// L'heure locale, en secondes depuis minuit.
    pub seconde: u32,
    /// Les millisecondes de l'instant.
    pub milli: u32,
    /// Heure locale moins heure UTC, en secondes (3 600 l'hiver à Paris), au quart d'heure près.
    pub decalage_s: i64,
}

impl Horloge {
    /// `local` : l'heure locale de la plateforme (`AAAA-MM-JJTHH:MM:SS`) ; `epoch` : le même instant (secondes depuis
    /// 1970) ; `essai` : le jour imposé ([`date_d_essai`]). Une heure locale illisible : l'heure UTC.
    pub fn depuis(local: &str, epoch: f64, essai: Option<Date>) -> Horloge {
        let s = epoch.floor() as i64;
        let milli = (((epoch - epoch.floor()) * 1000.0) as u32).min(999);
        let (jour, seconde, decalage_s) = match lire_local(local) {
            Some((d, sec)) => {
                let mur = d.en_jours() * 86_400 + i64::from(sec);
                (d, sec, ((mur - s) as f64 / 900.0).round() as i64 * 900)
            }
            None => (Date::depuis_jours(s.div_euclid(86_400)), s.rem_euclid(86_400) as u32, 0),
        };
        Horloge { aujourdhui: essai.unwrap_or(jour), seconde, milli, decalage_s }
    }

    /// L'heure de la plateforme, à l'instant (`local` : son heure locale). Le jour d'essai n'est lu que hors du poste
    /// réel.
    pub fn du_poste(local: &str, poste_reel: bool) -> Horloge {
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        Horloge::depuis(local, epoch, date_d_essai(poste_reel))
    }
}

/// Comment une date est écrite dans la valeur capturée.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Forme {
    /// `AAAA-MM-JJ`
    Jour,
    /// `JJ/MM/AAAA`
    JourFr,
    /// `AAAA-MM`
    Mois,
    /// `AAAAMMJJ`
    Compact,
    /// `AAAA-MM-JJTHH:MM:SS[.fff][Z|±HH:MM]` : la fraction (ses chiffres) et la zone telles qu'écrites.
    Iso { zone: String },
    /// Secondes (10 chiffres) ou millisecondes (13) depuis 1970.
    Epoch { millis: bool },
}

/// Une date lue dans une valeur capturée.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Lue {
    forme: Forme,
    /// Le jour (l'heure locale du poste pour un epoch ; tel qu'écrit sinon).
    jour: Date,
    /// L'heure écrite, en secondes depuis minuit (ISO), et la fraction écrite (ses chiffres).
    seconde: u32,
    fraction: String,
    /// Un epoch : sa valeur telle qu'écrite (secondes ou millisecondes).
    epoch: i64,
}

/// Les epochs plausibles, en secondes (2000 à 2050) : un numéro de 10 chiffres n'est pas pris pour une date, ni un
/// code de 13 chiffres (un CIP13 commence par 340 : 2077 en millisecondes).
const EPOCH_MIN: i64 = 946_684_800;
const EPOCH_MAX: i64 = 2_524_608_000;

/// `Z` → 0, `+01:00` → 3 600, rien → `None` (heure locale).
fn zone_s(zone: &str) -> Option<i64> {
    if zone == "Z" {
        return Some(0);
    }
    let b = zone.as_bytes();
    if b.len() != 6 || b[3] != b':' || !matches!(b[0], b'+' | b'-') {
        return None;
    }
    let s = (nombre(&zone[1..3])? * 3600 + nombre(&zone[4..])? * 60) as i64;
    Some(if b[0] == b'-' { -s } else { s })
}

/// La date d'une valeur capturée, et sa forme ; `None` : la valeur n'a pas l'allure d'une date.
fn lire_date(v: &str, decalage_s: i64) -> Option<Lue> {
    if !v.is_ascii() {
        return None;
    }
    let b = v.as_bytes();
    let chiffres = !b.is_empty() && b.iter().all(u8::is_ascii_digit);
    let simple = |forme: Forme, jour: Date| Some(Lue { forme, jour, seconde: 0, fraction: String::new(), epoch: 0 });
    let jma = |a: &str, m: &str, j: &str| Date::new(annee_plausible(nombre(a)?)?, nombre(m)? as u32, nombre(j)? as u32);
    match b.len() {
        10 if b[4] == b'-' && b[7] == b'-' => simple(Forme::Jour, Date::lire(v)?),
        10 if b[2] == b'/' && b[5] == b'/' => simple(Forme::JourFr, jma(&v[6..], &v[3..5], &v[..2])?),
        7 if b[4] == b'-' => simple(Forme::Mois, jma(&v[..4], &v[5..], "01")?),
        8 if chiffres => simple(Forme::Compact, jma(&v[..4], &v[4..6], &v[6..])?),
        10 | 13 if chiffres => {
            let millis = b.len() == 13;
            let brut = v.parse::<i64>().ok()?;
            let s = if millis { brut.div_euclid(1000) } else { brut };
            if !(EPOCH_MIN..=EPOCH_MAX).contains(&s) {
                return None;
            }
            let mur = s + decalage_s;
            Some(Lue {
                forme: Forme::Epoch { millis },
                jour: Date::depuis_jours(mur.div_euclid(86_400)),
                seconde: mur.rem_euclid(86_400) as u32,
                fraction: String::new(),
                epoch: brut,
            })
        }
        n if n >= 19 && b[10] == b'T' => {
            let (jour, seconde) = lire_local(&v[..19])?;
            let mut reste = &v[19..];
            let mut fraction = String::new();
            if let Some(f) = reste.strip_prefix('.') {
                let n = f.bytes().take_while(u8::is_ascii_digit).count();
                if n == 0 || n > 9 {
                    return None;
                }
                fraction = f[..n].to_string();
                reste = &f[n..];
            }
            if !reste.is_empty() && zone_s(reste).is_none() {
                return None;
            }
            Some(Lue { forme: Forme::Iso { zone: reste.to_string() }, jour, seconde, fraction, epoch: 0 })
        }
        _ => None,
    }
}

/// Le jour, l'heure et la fraction écrits dans la forme de la valeur capturée.
fn ecrire_date(forme: &Forme, jour: Date, seconde: u32, fraction: &str) -> String {
    match forme {
        Forme::Jour => jour.iso(),
        Forme::JourFr => format!("{:02}/{:02}/{:04}", jour.jour, jour.mois, jour.annee),
        Forme::Mois => format!("{:04}-{:02}", jour.annee, jour.mois),
        Forme::Compact => format!("{:04}{:02}{:02}", jour.annee, jour.mois, jour.jour),
        Forme::Iso { zone } => format!(
            "{}T{:02}:{:02}:{:02}{}{fraction}{zone}",
            jour.iso(),
            seconde / 3600,
            seconde / 60 % 60,
            seconde % 60,
            if fraction.is_empty() { "" } else { "." }
        ),
        // Écrit par l'appelant (il faut l'instant, pas un jour).
        Forme::Epoch { .. } => String::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base {
    Aujourdhui,
    DebutMois,
    FinMois,
    Maintenant,
}

/// Une date vivante : `@aujourdhui`, `@aujourdhui-30j`, `@aujourdhui+7j`, `@aujourdhui-2m`, `@debut-mois`,
/// `@fin-mois`, `@debut-mois-1m`, `@maintenant`…
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Vivante {
    base: Base,
    n: i64,
    mois: bool,
}

/// Les dates vivantes, pour le message d'un `@…` illisible.
pub const DATES_VIVANTES: &str =
    "@aujourdhui, @aujourdhui-30j, @aujourdhui+7j, @aujourdhui-2m, @debut-mois, @fin-mois, @debut-mois-1m, @maintenant";

/// Ce qui suit le `@` (sans casse).
fn lire_vivante(s: &str) -> Option<Vivante> {
    let bas = s.trim().to_lowercase();
    let (base, reste) = [
        ("aujourdhui", Base::Aujourdhui),
        ("debut-mois", Base::DebutMois),
        ("fin-mois", Base::FinMois),
        ("maintenant", Base::Maintenant),
    ]
    .iter()
    .find_map(|(nom, b)| bas.strip_prefix(nom).map(|r| (*b, r.to_string())))?;
    if reste.is_empty() {
        return Some(Vivante { base, n: 0, mois: false });
    }
    if !reste.is_ascii() {
        return None;
    }
    let signe = match reste.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (chiffres, unite) = reste[1..].split_at(reste.len().checked_sub(2)?);
    let mois = match unite {
        "j" => false,
        "m" => true,
        _ => return None,
    };
    let n = nombre(chiffres)? as i64;
    // Un siècle au plus : au-delà, une faute de frappe.
    (n <= if mois { 1200 } else { 36_500 }).then_some(Vivante { base, n: signe * n, mois })
}

impl Vivante {
    fn jour(self, aujourdhui: Date) -> Date {
        match (self.base, self.mois) {
            (Base::DebutMois, true) => aujourdhui.debut_mois().plus_mois(self.n),
            (Base::FinMois, true) => aujourdhui.debut_mois().plus_mois(self.n).fin_mois(),
            (Base::DebutMois, false) => aujourdhui.debut_mois().plus_jours(self.n),
            (Base::FinMois, false) => aujourdhui.fin_mois().plus_jours(self.n),
            (_, true) => aujourdhui.plus_mois(self.n),
            (_, false) => aujourdhui.plus_jours(self.n),
        }
    }

    /// La valeur à envoyer, dans la forme de la valeur capturée `l`. Une date garde l'heure capturée (un `au=…T23:59:59`
    /// reste en fin de journée) ; `@maintenant` donne l'instant (dans la zone écrite : `Z` en UTC, `±HH:MM` à ce
    /// décalage, rien en heure locale).
    fn ecrire(self, l: &Lue, h: &Horloge) -> String {
        let jour = self.jour(h.aujourdhui);
        let maintenant = self.base == Base::Maintenant;
        // L'instant visé, en secondes depuis 1970 (heure locale du jour visé, à l'heure de maintenant).
        let instant = (jour.en_jours() * 86_400 + i64::from(h.seconde)) - h.decalage_s;
        match &l.forme {
            Forme::Epoch { millis } => {
                let s = if maintenant {
                    instant
                } else {
                    // La même heure locale que la valeur capturée, au jour visé.
                    let capturee = if *millis { l.epoch.div_euclid(1000) } else { l.epoch };
                    capturee + (jour.en_jours() - l.jour.en_jours()) * 86_400
                };
                if *millis {
                    let ms = if maintenant { i64::from(h.milli) } else { l.epoch.rem_euclid(1000) };
                    (s * 1000 + ms).to_string()
                } else {
                    s.to_string()
                }
            }
            Forme::Iso { zone } if maintenant => {
                let mur = match zone_s(zone) {
                    None => instant + h.decalage_s,
                    Some(z) => instant + z,
                };
                let ms = format!("{:03}", h.milli);
                let fraction: String = ms.chars().chain(std::iter::repeat('0')).take(l.fraction.len()).collect();
                ecrire_date(&l.forme, Date::depuis_jours(mur.div_euclid(86_400)), mur.rem_euclid(86_400) as u32, &fraction)
            }
            f => ecrire_date(f, jour, l.seconde, &l.fraction),
        }
    }
}

/// La valeur CAPTURÉE d'un paramètre (celle que `--param NOM=…` remplacerait), lue dans le même ordre que
/// `appliquer` : l'adresse (`q`), un segment du chemin (`chemin.3`), le corps JSON (`a.b.0.c`), le formulaire.
pub fn valeur_capturee(e: &Echange, nom: &str) -> Option<String> {
    let (_, chemin, q) = super::decouper(&e.url);
    if let Some((_, v)) = super::paires(&q).into_iter().find(|(k, _)| k == nom) {
        return Some(v);
    }
    if let Some(n) = nom.strip_prefix("chemin.").and_then(|n| n.parse::<usize>().ok()) {
        // Un segment variable seulement ([`super::appliquer`] : un segment fixe ne se change pas).
        return chemin.split('/').nth(n).filter(|_| super::segment_modifiable(e, n)).map(|s| super::decoder(s, false));
    }
    if let Some(j) = super::corps_json(e) {
        let mut v = &j;
        let mut trouve = true;
        for k in nom.split('.') {
            let suivant = match v {
                Value::Object(o) => o.get(k),
                Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
                _ => None,
            };
            match suivant {
                Some(x) => v = x,
                None => {
                    trouve = false;
                    break;
                }
            }
        }
        if trouve {
            return match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
        }
    }
    if super::est_formulaire(e) {
        return super::paires(e.corps.as_deref().unwrap_or("")).into_iter().find(|(k, _)| k == nom).map(|(_, v)| v);
    }
    None
}

/// Les `--param NOM=VALEUR` d'un rejeu (gardés puis donnés), dates vivantes résolues : une valeur `@…` devient la
/// date du jour (± le décalage), écrite comme la valeur capturée de ce paramètre ; `@@x` donne `@x` tel quel ; le
/// reste passe inchangé. `Err` (usage, rien ne part) : un `@…` qui n'est pas une date vivante, un paramètre inconnu
/// de l'échange, ou dont la valeur capturée n'a pas l'allure d'une date — sans jamais répéter une valeur.
pub fn resoudre(params: &[String], e: &Echange, h: &Horloge) -> Result<Vec<String>, String> {
    let mut sortie = Vec::with_capacity(params.len());
    for p in params {
        let Some((k, v)) = p.split_once('=') else {
            sortie.push(p.clone());
            continue;
        };
        let Some(apres) = v.strip_prefix('@') else {
            sortie.push(p.clone());
            continue;
        };
        if let Some(tel_quel) = apres.strip_prefix('@') {
            sortie.push(format!("{k}=@{tel_quel}"));
            continue;
        }
        let nom = k.trim();
        let vivante = lire_vivante(apres).ok_or_else(|| {
            format!("--param {nom} : une valeur qui commence par @ est une date vivante ({DATES_VIVANTES}) ; @@ pour un @ tel quel")
        })?;
        let lue = match valeur_capturee(e, nom) {
            Some(c) => lire_date(&c, h.decalage_s),
            None => {
                // Inconnu de l'échange : le message d'`appliquer` (la liste de ce qu'on peut changer).
                super::appliquer(e, &[(nom.to_string(), String::new())])?;
                None
            }
        };
        let lue = lue.ok_or_else(|| {
            format!(
                "le paramètre {nom} n'avait pas l'allure d'une date (AAAA-MM-JJ, JJ/MM/AAAA, AAAA-MM, AAAAMMJJ, ISO 8601 ou \
                 epoch) : une date vivante ne s'y écrit pas"
            )
        })?;
        sortie.push(format!("{k}={}", vivante.ecrire(&lue, h)));
    }
    Ok(sortie)
}

/// `garder` : les dates vivantes gardées doivent se résoudre (`Err` : rien n'est gardé) ; rend ce que la suite
/// ajoute — un paramètre qui vaut la date de la capture (il ne suivra pas le jour), un GET à l'allure d'une action
/// (jamais en série). `capture_local` : l'heure locale du début de la capture (`Meta::debut_local`).
pub fn juger_garde(e: &Echange, gardes: &[(String, String)], capture_local: &str, h: &Horloge) -> Result<Option<String>, String> {
    let params: Vec<String> = gardes.iter().map(|(k, v)| format!("{k}={v}")).collect();
    resoudre(&params, e, h)?;
    let mut avis = vec![];
    if let Some(jour) = capture_local.get(..10).and_then(Date::lire) {
        let mut noms = super::parametres_de(e);
        noms.extend(gardes.iter().map(|(k, _)| k.clone()).filter(|k| !super::parametres_de(e).contains(k)));
        for nom in noms {
            let gardee = gardes.iter().rev().find(|(k, _)| *k == nom).map(|(_, v)| v.clone());
            if gardee.as_deref().is_some_and(|v| v.starts_with('@')) {
                continue;
            }
            let Some(l) = gardee.or_else(|| valeur_capturee(e, &nom)).and_then(|v| lire_date(&v, h.decalage_s)) else {
                continue;
            };
            let meme = match l.forme {
                Forme::Mois => (l.jour.annee, l.jour.mois) == (jour.annee, jour.mois),
                _ => l.jour == jour,
            };
            if meme {
                avis.push(format!("{nom} vaut la date de la capture : `--param {nom}=@aujourdhui` pour qu'il suive le jour"));
            }
        }
    }
    if matches!(e.methode.as_str(), "GET" | "HEAD") {
        if let Err(r) = lecture_sure(e) {
            avis.push(format!(
                "{r} : jamais en série, en surveillance ni par MCP, et jamais sans Félix — c'est une écriture : `ecran api proposer NOM`"
            ));
        }
    }
    Ok((!avis.is_empty()).then(|| avis.join(" ; ")))
}

// ---------------------------------------------------------------------------------------------------------------
// Une lecture qui peut se répéter toute seule (critique du plan, point 3).

/// Les mots d'une adresse qui annoncent une action, même en GET : LA liste, la seule (relecture finale du 04/12, C20 —
/// `dossier.rs` tenait la sienne, et aucune des deux ne connaissait envoyer, modifier, créer, enregistrer, acheter,
/// vider…). Un mot entier d'un segment, d'un nom ou d'une valeur, sans accent, coupé aux signes et aux majuscules.
const ACTIONS: &[&str] = &[
    // Sortir, se désinscrire.
    "logout", "logoff", "signout", "signoff", "deconnexion", "deconnecter", "disconnect", "unsubscribe", "subscribe",
    "desabonner", "desinscrire", "resilier", "resiliation",
    // Supprimer, vider.
    "supprimer", "suppression", "effacer", "retirer", "vider", "delete", "remove", "destroy", "erase", "clear", "purge",
    "reset", "revoke",
    // Valider, envoyer.
    "valider", "validate", "confirmer", "confirm", "annuler", "cancel", "envoyer", "send", "submit", "signer", "publier",
    "approve", "reject",
    // Ajouter, créer, modifier.
    "ajouter", "add", "creer", "create", "modifier", "modify", "editer", "edit", "update", "enregistrer", "sauvegarder",
    "save", "insert",
    // Commander, payer.
    "commander", "acheter", "buy", "purchase", "payer", "pay", "checkout",
    // Livrer, exécuter, fermer, changer (reprise de C20 : `/test/livrer`, `/virement/executer`, `/compte/fermer`,
    // `/cart/change` passaient tous les chemins automatiques).
    "livrer", "expedier", "executer", "execute", "fermer", "cloturer", "close", "changer", "change", "transferer",
];
/// Les racines sans équivoque, où qu'elles soient dans un mot collé (`dologout`, `deconnexionSSO`, `desabonnement`).
const RACINES: &[&str] = &[
    "logout", "logoff", "signout", "signoff", "deconnex", "disconnect", "unsubscribe", "desabonn", "desinscri", "suppr",
    "resili", "checkout",
];
/// Les verbes en TÊTE d'un mot collé en minuscules (`deletecart`, `sendmessage`, `ajouterpanier`, `deleteme`,
/// `sendto`) : le verbe, puis au moins deux lettres qui ne sont pas une flexion ([`flexion`] : `cancelled`, `senders`,
/// `createdat` restent des lectures). Pas les mots courts ni les noms (`add` : address ; `pay` : payment ; `save` :
/// saveurs), jugés par [`VERBES_COURTS`].
const VERBES_TETE: &[&str] = &[
    "delete", "remove", "cancel", "update", "create", "submit", "send", "subscribe", "ajouter", "valider", "annuler",
    "confirmer", "envoyer", "modifier", "creer", "enregistrer", "acheter", "vider", "commander", "payer", "effacer",
];
/// Les verbes COURTS de la liste en tête d'un mot collé en minuscules (reprise de C20 : `addtocart`, `resetpassword`,
/// `savecart`, `editprofile`, `clearcart`, `buynow`, `paynow`, `confirmorder` passaient tous les chemins
/// automatiques, et `proposer` les refusait comme des lectures) : trop de noms commencent comme eux (address, payment,
/// editions, clearance, pays), alors ils ne comptent que suivis d'un COMPLÉMENT connu ([`COMPLEMENTS`]).
const VERBES_COURTS: &[&str] = &[
    "add", "save", "reset", "edit", "clear", "pay", "buy", "validate", "confirm", "modify", "purge", "revoke", "erase",
    "destroy", "approve", "reject", "insert", "close", "change", "execute",
];
/// Ce qui suit un verbe court dans un mot collé : une préposition ou l'objet de l'action.
const COMPLEMENTS: &[&str] = &[
    "to", "item", "product", "produit", "article", "cart", "panier", "basket", "order", "commande", "profile", "profil",
    "password", "pwd", "user", "account", "compte", "all", "now", "new", "card", "carte", "line", "ligne", "draft",
    "setting", "data", "file", "doc", "message", "mail", "email", "sms", "payment", "paiement", "subscription",
    "abonnement", "selection", "favori", "favorite", "wishlist", "list", "note", "comment", "token", "session",
    "booking", "reservation", "address", "adresse", "contact",
];
/// Les verbes en FIN d'un mot collé (`userdelete`, `dodelete`), après au moins deux lettres.
const VERBES_FIN: &[&str] = &["delete", "remove", "cancel", "update", "submit", "create"];
/// Ce qui suit un verbe sans en faire une action : un participe, un pluriel, un nom d'agent…
const FLEXIONS: &[&str] = &["s", "d", "r", "ed", "er", "rs", "ers", "ur", "urs", "ing", "led", "ted", "lation", "lations"];
/// … et ce qui suit la flexion dans un nom de champ (`createdat`, `updatedby`).
const SUITES: &[&str] = &["", "at", "by", "on", "date", "time", "since", "before", "after"];
/// Les paramètres qui portent une action (`?action=…`).
const PARAMS_ACTION: &[&str] = &["action", "op", "cmd"];

pub(super) fn sans_accent(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'à' | 'â' | 'ä' | 'á' => 'a',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            x => x,
        })
        .collect()
}

/// Coupe un mot en camelCase avant de le mettre en minuscules (`addToCart` → `add To Cart`) : à chaque passage
/// d'une minuscule à une majuscule, et là seulement (un jeton hexadécimal `8f3add21` reste entier).
fn couper_casse(s: &str) -> String {
    let mut sortie = String::with_capacity(s.len() + 4);
    let mut avant_minuscule = false;
    for c in s.chars() {
        if avant_minuscule && c.is_uppercase() {
            sortie.push(' ');
        }
        avant_minuscule = c.is_lowercase();
        sortie.push(c);
    }
    sortie
}

/// `reste` (ce qui suit un verbe en tête de mot) n'est-il qu'une flexion, suivie ou non d'un mot de champ ?
fn flexion(reste: &str) -> bool {
    FLEXIONS.iter().any(|f| reste.strip_prefix(f).is_some_and(|suite| SUITES.contains(&suite)))
}

/// Le mot d'action d'un segment, d'un nom ou d'une valeur (`sign-out`, `commande_valider`, `addToCart`, `dologout`,
/// `deletecart`, `addtocart`), s'il y en a un. Dans l'ordre : le tout collé, un mot entier, une racine sans équivoque,
/// un verbe en tête d'un mot collé (un verbe court : suivi d'un complément connu), un verbe en fin d'un mot collé.
pub(super) fn action_dans(s: &str) -> Option<&'static str> {
    let compact: String = sans_accent(s).chars().filter(char::is_ascii_alphanumeric).collect();
    let coupe = sans_accent(&couper_casse(s));
    let mots = || coupe.split(|c: char| !c.is_ascii_alphanumeric()).filter(|m| !m.is_empty());
    let dans = |liste: &'static [&'static str], vu: &dyn Fn(&'static str) -> bool| liste.iter().copied().find(|a| vu(a));
    dans(ACTIONS, &|a| compact == a || mots().any(|m| m == a))
        .or_else(|| dans(RACINES, &|r| compact.contains(r)))
        .or_else(|| dans(VERBES_TETE, &|v| mots().any(|m| m.strip_prefix(v).is_some_and(|r| r.len() >= 2 && !flexion(r)))))
        .or_else(|| {
            dans(VERBES_COURTS, &|v| mots().any(|m| m.strip_prefix(v).is_some_and(|r| COMPLEMENTS.iter().any(|c| r.starts_with(c)))))
        })
        .or_else(|| dans(VERBES_FIN, &|v| mots().any(|m| m.strip_suffix(v).is_some_and(|d| d.len() >= 2))))
}

/// Un mot ENTIER de la liste des actions (`DELETE`, `Supprimer`), sans égard à la casse ni aux accents.
pub(super) fn mot_d_action(mot: &str) -> bool {
    ACTIONS.contains(&sans_accent(mot).as_str())
}

/// Une lecture qui peut se répéter toute seule (séries, surveillances, MCP, `client.py`, rejeu d'un agent) : GET ou
/// HEAD, et aucun segment, nom ni valeur de paramètre à l'allure d'une action (logout, deconnexion, supprimer,
/// valider, ajouter, envoyer, modifier, commander, payer…, `addToCart`, `dologout`, `?logout=1`, `?action=`, `?op=`,
/// `?cmd=`). `Err` : pourquoi, sans jamais citer une valeur.
pub fn lecture_sure(e: &Echange) -> Result<(), String> {
    lecture_sure_adresse(&e.methode, &e.url)
}

/// LE juge de la lecture sûre (le seul : [`lecture_sure`] et [`super::dossier::lecture_sure`] passent par lui), sur
/// une méthode et une adresse — celle d'un échange, celle qui partira, ou l'adresse modèle d'un appel gardé, qui ne
/// porte aucune valeur (`?q=…`) : seuls ses segments et ses noms y comptent.
pub fn lecture_sure_adresse(methode: &str, url: &str) -> Result<(), String> {
    let methode = methode.to_ascii_uppercase();
    if !matches!(methode.as_str(), "GET" | "HEAD") {
        return Err(format!("un {methode} n'est pas une lecture"));
    }
    let (_, chemin, q) = super::decouper(url);
    for seg in chemin.split('/') {
        if let Some(mot) = action_dans(&super::decoder(seg, false)) {
            return Err(format!("ce {methode} a l'allure d'une action (« {mot} » dans l'adresse)"));
        }
    }
    for (k, v) in super::paires(&q) {
        let nom = super::court(&k, 40);
        if PARAMS_ACTION.contains(&k.trim().to_lowercase().as_str()) || action_dans(&k).is_some() {
            return Err(format!("ce {methode} a l'allure d'une action (paramètre « {nom} »)"));
        }
        if action_dans(&v).is_some() {
            return Err(format!("ce {methode} a l'allure d'une action (la valeur du paramètre « {nom} »)"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Les plages de `--pour`.

/// Une série : 100 appels au plus.
pub const MAX_VALEURS: usize = 100;

/// La forme de `--pour`, pour les messages.
pub const FORME_POUR: &str = "PARAM=A..B (entiers), AAAA-MM..AAAA-MM, AAAA-MM-JJ..AAAA-MM-JJ, a,b,c ou @FICHIER";

/// `--pour PARAM=PLAGE` → (PARAM, PLAGE). La plage se lit par [`valeurs`], ou, si elle commence par `@`, par
/// [`valeurs_du_fichier`] sur le fichier que la commande lit (jamais le service).
pub fn lire_pour(pour: &str) -> Result<(String, String), String> {
    let (k, plage) = pour.split_once('=').ok_or_else(|| format!("--pour attend {FORME_POUR}"))?;
    let k = k.trim();
    if k.is_empty() {
        return Err(format!("--pour : le nom du paramètre manque ({FORME_POUR})"));
    }
    if plage.trim().is_empty() {
        return Err(format!("--pour {k} : la plage manque ({FORME_POUR})"));
    }
    Ok((k.to_string(), plage.trim().to_string()))
}

/// `@FICHIER` : le chemin du fichier des valeurs.
pub fn fichier_de(plage: &str) -> Option<&str> {
    plage.strip_prefix('@').map(str::trim).filter(|f| !f.is_empty())
}

fn compter(n: i128) -> Result<usize, String> {
    if n > MAX_VALEURS as i128 {
        return Err(format!("--pour : {n} valeurs, {MAX_VALEURS} au plus (une série reste bornée)"));
    }
    if n < 1 {
        return Err("--pour : aucune valeur".into());
    }
    Ok(n as usize)
}

/// Un entier de plage, et sa largeur s'il commence par un zéro (`01..12` garde deux chiffres).
fn entier(s: &str) -> Option<(i64, usize)> {
    let (signe, chiffres) = match s.strip_prefix('-') {
        Some(c) => (-1, c),
        None => (1, s),
    };
    let n = nombre(chiffres)? as i64 * signe;
    Some((n, if chiffres.len() > 1 && chiffres.starts_with('0') { s.len() } else { 0 }))
}

/// `AAAA-MM`.
fn mois(s: &str) -> Option<Date> {
    match lire_date(s, 0) {
        Some(Lue { forme: Forme::Mois, jour, .. }) => Some(jour),
        _ => None,
    }
}

/// Les valeurs d'une plage (hors `@FICHIER`) : `A..B` (entiers), `AAAA-MM..AAAA-MM` (mois, passage d'année compris),
/// `AAAA-MM-JJ..AAAA-MM-JJ` (jours), `a,b,c`, ou une seule valeur. Bornes inversées, plus de 100 valeurs : `Err`.
pub fn valeurs(plage: &str) -> Result<Vec<String>, String> {
    let plage = plage.trim();
    if plage.contains(',') {
        let v: Vec<String> = plage.split(',').map(|x| x.trim().to_string()).collect();
        if v.iter().any(String::is_empty) {
            return Err("--pour : une valeur vide dans la liste (a,b,c)".into());
        }
        compter(v.len() as i128)?;
        return Ok(v);
    }
    let Some((a, b)) = plage.split_once("..") else {
        return Ok(vec![plage.to_string()]);
    };
    let (a, b) = (a.trim(), b.trim());
    let inversees = || format!("--pour : bornes inversées (la première passe la seconde) — {FORME_POUR}");
    if let (Some((x, lx)), Some((y, ly))) = (entier(a), entier(b)) {
        if x > y {
            return Err(inversees());
        }
        compter(i128::from(y) - i128::from(x) + 1)?;
        let largeur = lx.max(ly);
        return Ok((x..=y).map(|n| if largeur > 0 { format!("{n:0largeur$}") } else { n.to_string() }).collect());
    }
    if let (Some(x), Some(y)) = (mois(a), mois(b)) {
        if x > y {
            return Err(inversees());
        }
        let n = (i64::from(y.annee) * 12 + i64::from(y.mois)) - (i64::from(x.annee) * 12 + i64::from(x.mois)) + 1;
        let n = compter(i128::from(n))?;
        return Ok((0..n as i64).map(|i| ecrire_date(&Forme::Mois, x.plus_mois(i), 0, "")).collect());
    }
    if let (Some(x), Some(y)) = (Date::lire(a), Date::lire(b)) {
        if x > y {
            return Err(inversees());
        }
        let n = compter(i128::from(y.en_jours() - x.en_jours() + 1))?;
        return Ok((0..n as i64).map(|i| x.plus_jours(i).iso()).collect());
    }
    Err(format!("--pour : plage illisible — {FORME_POUR} (les deux bornes de la même forme)"))
}

/// Les valeurs d'un fichier `@FICHIER` : une par ligne ; les lignes vides et celles qui commencent par `#` sont
/// ignorées. 100 au plus.
pub fn valeurs_du_fichier(texte: &str) -> Result<Vec<String>, String> {
    let v: Vec<String> = texte
        .lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}').trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    if v.is_empty() {
        return Err("--pour @FICHIER : le fichier ne donne aucune valeur (une par ligne, # pour un commentaire)".into());
    }
    compter(v.len() as i128)?;
    Ok(v)
}

// ---------------------------------------------------------------------------------------------------------------
// Les pages de `--toutes-pages`.

/// `--toutes-pages` : 20 pages par défaut, 100 au plus.
pub const MAX_PAGES_DEFAUT: usize = 20;
pub const MAX_PAGES: usize = 100;

/// Les noms (sans casse, sans `_` ni `-`) d'un paramètre de numéro de page, de décalage, de taille, de curseur.
const NUMEROS: &[&str] = &["page", "p", "pagenumber", "numpage", "pageindex"];
const DECALAGES: &[&str] = &["offset", "start", "skip", "from"];
const TAILLES: &[&str] = &["limit", "size", "perpage", "pagesize"];
const CURSEURS: &[&str] = &[
    "cursor", "curseur", "after", "before", "pagetoken", "nextpagetoken", "continuation", "continuationtoken",
    "startingafter", "endingbefore", "next", "nextcursor",
];

/// Comment l'échange se pagine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pagination {
    /// `page=N` : départ, puis +1.
    Numero { param: String, depart: i64 },
    /// `offset=N` : départ, puis + le pas (la taille demandée si l'échange en a une, sinon celle de la 1re page).
    Decalage { param: String, depart: i64, pas: Option<i64> },
}

impl Pagination {
    pub fn param(&self) -> &str {
        match self {
            Pagination::Numero { param, .. } | Pagination::Decalage { param, .. } => param,
        }
    }
}

/// Le nom court d'un paramètre : la dernière clé d'un chemin JSON, sans casse, sans `_` ni `-`.
fn nom_court(param: &str) -> String {
    param.rsplit('.').next().unwrap_or(param).to_lowercase().replace(['_', '-'], "")
}

/// La pagination d'un échange, parmi ce que `--param` peut y changer. `valeur` : la valeur effective d'un paramètre
/// (donnée, gardée, sinon capturée). Un paramètre de page dont la valeur n'est pas un entier n'en est pas un (`p`
/// peut être une recherche, `from` une date).
pub fn detecter_pages(e: &Echange, valeur: &dyn Fn(&str) -> Option<String>) -> Result<Pagination, String> {
    let params = super::parametres_de(e);
    let entier_de = |p: &str| -> Option<Option<i64>> {
        match valeur(p) {
            None => Some(None),
            Some(v) if v.trim().is_empty() => Some(None),
            Some(v) => v.trim().parse::<i64>().ok().map(Some),
        }
    };
    let trouve = |noms: &[&str]| params.iter().find(|p| noms.contains(&nom_court(p).as_str()) && entier_de(p).is_some());
    if let Some(p) = trouve(NUMEROS) {
        return Ok(Pagination::Numero { param: p.clone(), depart: entier_de(p).flatten().unwrap_or(1) });
    }
    if let Some(p) = trouve(DECALAGES) {
        let pas = trouve(TAILLES).and_then(|t| entier_de(t).flatten()).filter(|n| *n > 0);
        return Ok(Pagination::Decalage { param: p.clone(), depart: entier_de(p).flatten().unwrap_or(0), pas });
    }
    if params.iter().any(|p| CURSEURS.contains(&nom_court(p).as_str())) {
        return Err("pagination par curseur non prise en charge (seulement un numéro de page ou un décalage)".into());
    }
    Err("aucun paramètre de page reconnu (page, p, offset, start…) : `--pour page=1..N` pour les parcourir".into())
}

/// Les clés d'un total, dans une réponse (profondeur 2 au plus) : éléments, ou pages.
const TOTAUX_ELEMENTS: &[&str] = &["total", "totalelements", "totalcount", "totalitems", "nbresultats"];
const TOTAUX_PAGES: &[&str] = &["totalpages", "nbpages", "pagecount"];

fn total_dans(v: &Value, noms: &[&str], prof: usize) -> Option<i64> {
    let o = v.as_object()?;
    for (k, x) in o {
        if noms.contains(&k.to_lowercase().replace(['_', '-'], "").as_str()) {
            if let Some(n) = x.as_i64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())) {
                return Some(n);
            }
        }
    }
    if prof < 2 {
        return o.values().find_map(|x| total_dans(x, noms, prof + 1));
    }
    None
}

/// Un chemin simple (`a.b`) dans une réponse.
fn au_chemin<'a>(v: &'a Value, chemin: &str) -> Option<&'a Value> {
    if chemin.is_empty() {
        return Some(v);
    }
    chemin.split('.').try_fold(v, |x, k| match x {
        Value::Object(o) => o.get(k),
        Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// La plus grande liste d'une réponse, jusqu'à la profondeur 2 (la réponse elle-même compte) : son chemin.
fn plus_grande_liste(v: &Value) -> Option<String> {
    fn chercher(v: &Value, chemin: &str, prof: usize, meilleur: &mut Option<(usize, String)>) {
        match v {
            Value::Array(a) => {
                if meilleur.as_ref().is_none_or(|(n, _)| a.len() > *n) {
                    *meilleur = Some((a.len(), chemin.to_string()));
                }
            }
            Value::Object(o) if prof < 2 => {
                for (k, x) in o {
                    let c = if chemin.is_empty() { k.clone() } else { format!("{chemin}.{k}") };
                    chercher(x, &c, prof + 1, meilleur);
                }
            }
            _ => {}
        }
    }
    let mut meilleur = None;
    chercher(v, "", 0, &mut meilleur);
    meilleur.map(|(_, c)| c)
}

/// Le feuilletage d'une réponse paginée.
#[derive(Clone, Debug)]
struct Feuilletage {
    pagination: Pagination,
    max: usize,
    /// La liste suivie : donnée (`--liste`), sinon trouvée à la première page.
    liste: Option<String>,
    courante: i64,
    taille_premiere: Option<usize>,
    /// La liste de la page précédente : une page qui la redit (le site ignore le paramètre, ou rend la dernière page
    /// encore et encore) arrête le feuilletage. La liste, pas la réponse entière : une date de génération change à
    /// chaque appel.
    precedente: Option<Vec<Value>>,
    elements: Vec<Value>,
}

/// Après une page : la suivante, ou la fin ; `Redite` : la fin sur une page qui redit la précédente (elle est
/// écartée des sorties : ses éléments ne comptent pas deux fois).
enum Page {
    Suivante(i64),
    Fin(Fin),
    Redite(Fin),
}

impl Feuilletage {
    fn recevoir(&mut self, corps: Option<&str>, pages: usize) -> Page {
        let param = self.pagination.param().to_string();
        let fin = |code: i32, raison: String| Page::Fin(Fin { code, raison, partiel: code != 0, avertir: false });
        let Some(texte) = corps else {
            return fin(2, format!("{param}={} : réponse binaire, illisible", self.courante));
        };
        let Ok(v) = serde_json::from_str::<Value>(texte) else {
            return fin(2, format!("{param}={} : la réponse n'est pas du JSON", self.courante));
        };
        if self.liste.is_none() {
            self.liste = plus_grande_liste(&v);
        }
        let Some(chemin) = self.liste.clone() else {
            return fin(2, "aucune liste dans la réponse : `--liste CHEMIN` pour dire laquelle suivre".into());
        };
        let liste = match au_chemin(&v, &chemin) {
            Some(Value::Array(a)) => a.clone(),
            None if pages > 1 => vec![],
            _ => return fin(2, format!("« {} » n'est pas une liste de la réponse (--liste)", super::court(&chemin, 60))),
        };
        if liste.is_empty() {
            return fin(0, format!("liste vide à {param}={}", self.courante));
        }
        if self.precedente.as_ref() == Some(&liste) {
            return Page::Redite(if pages == 2 {
                Fin {
                    code: 2,
                    raison: format!(
                        "le site ignore le paramètre {param} : la 2e page redit la 1re — seule la 1re est gardée"
                    ),
                    partiel: false,
                    avertir: true,
                }
            } else {
                Fin {
                    code: 0,
                    raison: format!("{param}={} redit la page précédente : c'était la dernière", self.courante),
                    partiel: false,
                    avertir: false,
                }
            });
        }
        let n = liste.len();
        self.elements.extend(liste.iter().cloned());
        self.precedente = Some(liste);
        let taille = *self.taille_premiere.get_or_insert(n);
        if let Some(t) = total_dans(&v, TOTAUX_ELEMENTS, 0).filter(|t| *t >= 0) {
            if self.elements.len() as i64 >= t {
                return fin(0, format!("total atteint ({t} éléments)"));
            }
        }
        if let (Some(t), Pagination::Numero { depart, .. }) = (total_dans(&v, TOTAUX_PAGES, 0), &self.pagination) {
            // Une numérotation qui part de 0 s'arrête à t − 1.
            let derniere = if *depart == 0 { t - 1 } else { t };
            if self.courante >= derniere {
                return fin(0, format!("dernière page atteinte ({t} pages)"));
            }
        }
        let attendue = match &self.pagination {
            Pagination::Decalage { pas: Some(p), .. } => Some(*p as usize),
            _ if pages > 1 => Some(taille),
            _ => None,
        };
        if attendue.is_some_and(|t| n < t) {
            return fin(0, format!("{param}={} plus courte que la première page : c'était la dernière", self.courante));
        }
        if pages >= self.max {
            return Page::Fin(Fin {
                code: 0,
                raison: format!("plafond de {} pages atteint : il en reste peut-être (`--max-pages N`, 100 au plus)", self.max),
                partiel: false,
                avertir: true,
            });
        }
        let pas = match &self.pagination {
            Pagination::Numero { .. } => 1,
            Pagination::Decalage { pas, .. } => pas.unwrap_or(taille as i64),
        };
        self.courante += pas;
        Page::Suivante(self.courante)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le parcours d'une série, appel après appel.

/// Un appel d'une série, tel que la commande l'a reçu : l'enveloppe, le corps du service (enveloppe + `donnees`) et
/// le code de sortie.
#[derive(Clone, Debug, Default)]
pub struct Pas {
    pub valeur: String,
    pub code: i32,
    /// `conforme`, ou le verdict du rejeu (`donnees.verdict` : `session_perdue`, `bloque`…) ; à défaut, d'après le
    /// code (`stop`, `reserve`, `non_conforme`).
    pub verdict: String,
    /// Pourquoi ce n'est pas conforme, en clair (« session perdue », « le site a répondu 401 »…) ; vide sinon.
    pub raison: String,
    pub statut: Option<u64>,
    /// La réponse du site en texte (rien pour une réponse binaire).
    pub corps: Option<String>,
    /// Ce que l'appel seul aurait affiché.
    pub lu: Option<String>,
    /// `donnees.fichier` : le fichier écrit par `--vers` (un par valeur).
    pub fichier: Option<Value>,
    /// `donnees.champs` : les champs gardés avec l'appel.
    pub champs: Vec<String>,
    /// Le résumé et la suite de l'appel (pour dire pourquoi la série s'arrête).
    pub resume: String,
    pub suite: Option<String>,
    /// `--toutes-pages` : une page qui redit la précédente — conforme, mais écartée des sorties (CSV, `--champ`) :
    /// ses éléments ne comptent pas deux fois.
    pub ecartee: bool,
}

/// Le verdict du rejeu, en clair.
fn raison_du_verdict(verdict: &str) -> Option<&'static str> {
    Some(match verdict {
        "session_perdue" => "session perdue",
        "bloque" => "anti-robot du site",
        "limite" => "le site limite les appels",
        "forme_changee" => "le site a changé sa réponse",
        "introuvable" => "adresse introuvable",
        "erreur_site" => "le site est en panne",
        "echec_reseau" => "échec réseau",
        _ => return None,
    })
}

impl Pas {
    /// `corps` : le corps rendu par le service (l'enveloppe, et `donnees`).
    pub fn depuis(valeur: &str, env: &Enveloppe, corps: Option<&Value>, code: i32) -> Pas {
        let d = corps.and_then(|c| c.get("donnees")).filter(|d| d.is_object());
        let statut = d.and_then(|d| d["statut"].as_u64());
        let verdict = match d.and_then(|d| d["verdict"].as_str()) {
            Some(v) => v.to_string(),
            None => match code {
                0 => "conforme",
                3 => "stop",
                4 => "reserve",
                _ => "non_conforme",
            }
            .to_string(),
        };
        let raison = if code == 0 && verdict == "conforme" {
            String::new()
        } else if let Some(r) = raison_du_verdict(&verdict) {
            r.to_string()
        } else {
            match (code, statut) {
                (3, _) => "STOP".to_string(),
                (4, _) => "écran réservé par un autre agent".to_string(),
                (_, Some(s)) if !(200..300).contains(&s) => format!("le site a répondu {s}"),
                _ => super::court(&env.resume, 160),
            }
        };
        let base64 = d.and_then(|d| d["base64"].as_bool()) == Some(true);
        Pas {
            valeur: valeur.to_string(),
            code,
            verdict,
            raison,
            statut,
            corps: d.and_then(|d| d["corps"].as_str()).filter(|_| !base64).map(String::from),
            lu: env.lu.clone(),
            fichier: d.and_then(|d| d.get("fichier")).filter(|f| !f.is_null()).cloned(),
            champs: d
                .and_then(|d| d["champs"].as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            resume: env.resume.clone(),
            suite: env.suite.clone(),
            ecartee: false,
        }
    }

    pub fn conforme(&self) -> bool {
        self.code == 0 && self.verdict == "conforme"
    }
}

/// La fin d'une série.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fin {
    /// Le code de sortie de la série : 0, 2 (un appel non conforme, rien n'est rejoué), 3 (STOP), 4 (réservé).
    pub code: i32,
    pub raison: String,
    /// Le résultat s'arrête avant la fin prévue (un appel non conforme).
    pub partiel: bool,
    /// Fin normale, mais à dire (plafond de pages, site qui ignore le paramètre).
    pub avertir: bool,
}

/// Après un appel : la valeur suivante, ou la fin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prochaine {
    Valeur(String),
    Fin(Fin),
}

#[derive(Clone, Debug)]
enum Genre {
    Valeurs(Vec<String>),
    Pages(Feuilletage),
}

/// Le déroulé d'une série : la commande demande [`Parcours::premiere`], fait l'appel, passe le [`Pas`] à
/// [`Parcours::apres`], et recommence tant qu'il rend une valeur.
#[derive(Clone, Debug)]
pub struct Parcours {
    param: String,
    genre: Genre,
    pas: Vec<Pas>,
}

impl Parcours {
    /// `--pour PARAM=…` : les valeurs dans l'ordre.
    pub fn valeurs(param: &str, valeurs: Vec<String>) -> Parcours {
        Parcours { param: param.to_string(), genre: Genre::Valeurs(valeurs), pas: vec![] }
    }

    /// `--toutes-pages` : `max` pages au plus (borné à 100), la liste `liste` (sinon la plus grande).
    pub fn pages(pagination: Pagination, max: usize, liste: Option<&str>) -> Parcours {
        let courante = match &pagination {
            Pagination::Numero { depart, .. } | Pagination::Decalage { depart, .. } => *depart,
        };
        Parcours {
            param: pagination.param().to_string(),
            genre: Genre::Pages(Feuilletage {
                pagination,
                max: max.clamp(1, MAX_PAGES),
                liste: liste.map(String::from).filter(|l| !l.trim().is_empty()),
                courante,
                taille_premiere: None,
                precedente: None,
                elements: vec![],
            }),
            pas: vec![],
        }
    }

    pub fn param(&self) -> &str {
        &self.param
    }

    /// Le nombre d'appels prévus (`--pour`), ou le plafond de pages.
    pub fn prevus(&self) -> usize {
        match &self.genre {
            Genre::Valeurs(v) => v.len(),
            Genre::Pages(f) => f.max,
        }
    }

    /// La première valeur.
    pub fn premiere(&self) -> String {
        match &self.genre {
            Genre::Valeurs(v) => v.first().cloned().unwrap_or_default(),
            Genre::Pages(f) => f.courante.to_string(),
        }
    }

    /// Le pas qui vient d'être fait : la valeur suivante, ou la fin. Au premier appel non conforme, la série
    /// s'arrête (rien n'est rejoué tout seul).
    pub fn apres(&mut self, pas: Pas) -> Prochaine {
        let conforme = pas.conforme();
        let (valeur, code, raison) = (pas.valeur.clone(), pas.code, pas.raison.clone());
        let corps = pas.corps.clone();
        self.pas.push(pas);
        let n = self.pas.len();
        if !conforme {
            let ou = match &self.genre {
                Genre::Valeurs(_) => format!("au {} {valeur}", self.param),
                Genre::Pages(_) => format!("à {}={valeur}", self.param),
            };
            let code = if code == 0 { 2 } else { code };
            return Prochaine::Fin(Fin { code, raison: format!("{raison} {ou}"), partiel: true, avertir: false });
        }
        match &mut self.genre {
            Genre::Valeurs(v) => match v.get(n) {
                Some(x) => Prochaine::Valeur(x.clone()),
                None => Prochaine::Fin(Fin { code: 0, raison: String::new(), partiel: false, avertir: false }),
            },
            Genre::Pages(f) => match f.recevoir(corps.as_deref(), n) {
                Page::Suivante(x) => Prochaine::Valeur(x.to_string()),
                Page::Fin(fin) => Prochaine::Fin(fin),
                Page::Redite(fin) => {
                    if let Some(p) = self.pas.last_mut() {
                        p.ecartee = true;
                    }
                    Prochaine::Fin(fin)
                }
            },
        }
    }

    /// Le bilan, la série finie.
    pub fn finir(self, fin: Fin) -> Bilan {
        let (pages, total, elements, liste) = match self.genre {
            Genre::Valeurs(v) => (false, v.len(), vec![], None),
            Genre::Pages(f) => (true, 0, f.elements, f.liste),
        };
        Bilan { param: self.param, pages, total, pas: self.pas, fin, elements, liste }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les sorties d'une série.

/// Ce qu'une série a donné.
#[derive(Clone, Debug)]
pub struct Bilan {
    pub param: String,
    /// `--toutes-pages` (sinon `--pour`).
    pub pages: bool,
    /// `--pour` : le nombre de valeurs prévues.
    pub total: usize,
    pub pas: Vec<Pas>,
    pub fin: Fin,
    /// `--toutes-pages` : les éléments de la liste suivie, page après page.
    pub elements: Vec<Value>,
    /// `--toutes-pages` : le chemin de la liste suivie.
    pub liste: Option<String>,
}

impl Bilan {
    /// Les appels conformes.
    pub fn faits(&self) -> usize {
        self.pas.iter().filter(|p| p.conforme()).count()
    }

    /// Les réponses qui font les sorties : conformes, et pas une page redite.
    fn retenus(&self) -> impl Iterator<Item = &Pas> {
        self.pas.iter().filter(|p| p.conforme() && !p.ecartee)
    }

    /// La première ligne : « 3 sur 3 faits », « 1 sur 3 faits : session perdue au mois 2026-10 — rien d'autre
    /// n'est rejoué », « 47 éléments en 3 pages (liste vide…) ».
    pub fn resume(&self) -> String {
        let faits = self.faits();
        if self.pages {
            let mut r = format!(
                "{} élément{} en {} page{} ({})",
                self.elements.len(),
                if self.elements.len() > 1 { "s" } else { "" },
                faits,
                if faits > 1 { "s" } else { "" },
                self.liste.as_deref().map(|l| if l.is_empty() { "la réponse" } else { l }).unwrap_or("aucune liste"),
            );
            if !self.fin.raison.is_empty() {
                r.push_str(if self.fin.partiel { " — PARTIEL : " } else { " — " });
                r.push_str(&self.fin.raison);
            }
            if self.fin.partiel {
                r.push_str(" — rien d'autre n'est demandé");
            }
            return r;
        }
        let mut r = format!("{faits} sur {} faits", self.total);
        if self.fin.code != 0 || !self.fin.raison.is_empty() {
            r.push_str(" : ");
            r.push_str(&self.fin.raison);
        }
        if self.fin.partiel {
            r.push_str(" — rien d'autre n'est rejoué");
        }
        r
    }

    /// Les champs à extraire : ceux donnés, sinon ceux gardés avec l'appel (`--champ ''` : la réponse entière).
    fn champs_effectifs<'a>(&'a self, champs: &'a [String]) -> &'a [String] {
        if champs.is_empty() {
            self.pas.first().map(|p| p.champs.as_slice()).unwrap_or(&[])
        } else {
            champs
        }
    }

    /// `--champ` : les lignes « VALEUR : … » (une par résultat), et les champs absents (« 2026-10 : paiements.0 »).
    pub fn lignes_champ(&self, champs: &[String]) -> (Vec<String>, Vec<String>) {
        let champs = self.champs_effectifs(champs);
        let (mut lignes, mut absents) = (vec![], vec![]);
        for p in self.retenus() {
            let v = p.corps.as_deref().and_then(|c| serde_json::from_str::<Value>(c).ok());
            for c in champs {
                match v.as_ref().map(|v| extraire(v, c)) {
                    Some(Ok(rangs)) => lignes.extend(rangs.iter().map(|r| format!("{} : {}", p.valeur, ligne_texte(c, r)))),
                    Some(Err(_)) | None => absents.push(format!("{} : {}", p.valeur, if c.is_empty() { "''" } else { c })),
                }
            }
        }
        (lignes, absents)
    }

    /// `--champ`, en JSON : par pas, `[{chemin, valeurs}]` (valeurs JSON brutes, sans masque).
    fn extraits(&self, p: &Pas, champs: &[String]) -> Value {
        let v = p.corps.as_deref().and_then(|c| serde_json::from_str::<Value>(c).ok());
        Value::Array(
            champs
                .iter()
                .map(|c| match v.as_ref().map(|v| extraire(v, c)) {
                    Some(Ok(rangs)) => {
                        // Un champ seul : sa valeur ; un `{a,b}` : la rangée.
                        let valeurs: Vec<Value> = rangs
                            .into_iter()
                            .map(|r| if r.len() == 1 { r.into_iter().next().unwrap_or(Value::Null) } else { Value::Array(r) })
                            .collect();
                        json!({"chemin": c, "valeurs": valeurs})
                    }
                    _ => json!({"chemin": c, "absent": true}),
                })
                .collect(),
        )
    }

    /// `--csv 'LISTE.*:{a,b}'` : UN tableau dont la première colonne porte le nom du paramètre parcouru (`;`,
    /// virgule décimale, guillemets au besoin, fins de ligne CRLF, sans BOM : la commande l'ajoute dans un fichier).
    /// Rend aussi le nombre de lignes.
    pub fn csv(&self, spec: &str) -> Result<(String, usize), String> {
        let (liste, champs) = lire_spec_csv(spec)?;
        let reponses: Vec<(&Pas, Value)> = self
            .retenus()
            .filter_map(|p| p.corps.as_deref().and_then(|c| serde_json::from_str::<Value>(c).ok()).map(|v| (p, v)))
            .collect();
        // Les colonnes : celles données, sinon les clés du premier élément trouvé (20 au plus).
        let colonnes: Champs = match champs {
            Some(c) => c,
            None => reponses
                .iter()
                .find_map(|(_, v)| elements_de(v, &liste).ok().and_then(|e| e.into_iter().next()))
                .map(|e| match e.as_object() {
                    Some(o) => o.keys().take(20).map(|k| (k.clone(), vec![k.clone()])).collect(),
                    None => vec![("valeur".to_string(), vec![])],
                })
                .unwrap_or_default(),
        };
        let mut sortie = String::new();
        let entete: Vec<String> = std::iter::once(self.param.clone()).chain(colonnes.iter().map(|(n, _)| n.clone())).collect();
        sortie.push_str(&entete.iter().map(|c| cellule_csv(&Value::String(c.clone()))).collect::<Vec<_>>().join(";"));
        sortie.push_str("\r\n");
        let mut n = 0;
        for (p, v) in &reponses {
            let elements = elements_de(v, &liste)
                .map_err(|possibles| format!("chemin absent de la réponse ({} {}) : {} — possibles : {possibles}", self.param, p.valeur, liste_texte(&liste)))?;
            for e in elements {
                let mut ligne = vec![cellule_csv(&Value::String(p.valeur.clone()))];
                for (nom, cles) in &colonnes {
                    let x = if nom == "valeur" && cles.is_empty() && !e.is_object() { Some(e) } else { suivre_cles(e, cles) };
                    ligne.push(cellule_csv(x.unwrap_or(&Value::Null)));
                }
                sortie.push_str(&ligne.join(";"));
                sortie.push_str("\r\n");
                n += 1;
            }
        }
        Ok((sortie, n))
    }

    /// Les données de la série, en JSON (`--json`) : `{param, pas: [{valeur, verdict, code, statut, …}], faits,
    /// total, fin, partiel}` ; `--toutes-pages` : `{param, elements, pages, fin, partiel, …}`. Avec `--champ`, chaque
    /// pas porte ses `extraits` ; sans, sa `reponse` (JSON, sinon texte) ; une page redite, `ecartee` (rien d'elle).
    pub fn donnees(&self, champs: &[String]) -> Value {
        let champs = self.champs_effectifs(champs);
        let pas: Vec<Value> = self
            .pas
            .iter()
            .map(|p| {
                let mut o = Map::new();
                o.insert("valeur".into(), json!(p.valeur));
                o.insert("verdict".into(), json!(p.verdict));
                o.insert("code".into(), json!(p.code));
                o.insert("statut".into(), json!(p.statut));
                if !p.raison.is_empty() {
                    o.insert("raison".into(), json!(p.raison));
                }
                if p.ecartee {
                    o.insert("ecartee".into(), json!(true));
                } else if !champs.is_empty() {
                    o.insert("extraits".into(), self.extraits(p, champs));
                } else if !self.pages {
                    let r = p.corps.as_deref().map(|c| serde_json::from_str::<Value>(c).unwrap_or_else(|_| json!(c)));
                    o.insert("reponse".into(), r.unwrap_or(Value::Null));
                }
                if let Some(f) = &p.fichier {
                    o.insert("fichier".into(), f.clone());
                }
                Value::Object(o)
            })
            .collect();
        let mut d = json!({"param": self.param, "pas": pas, "faits": self.faits(), "fin": self.fin.raison,
            "partiel": self.fin.partiel, "code": self.fin.code});
        if self.pages {
            d["elements"] = Value::Array(self.elements.clone());
            d["pages"] = json!(self.faits());
            d["liste"] = json!(self.liste);
        } else {
            d["total"] = json!(self.total);
        }
        d
    }

    /// Les données en texte, sans `--champ` ni `--csv` : `--pour`, chaque réponse sous une ligne « ── PARAM=VALEUR » ;
    /// `--toutes-pages`, un élément par ligne (JSON compact), sans les jetons qu'une capture retire
    /// ([`caviardage::reponse_montrable`], comme un appel seul et comme `--pour` ; reprise de C16 : les éléments
    /// sortaient tels que le site les rend). `--json`, `--csv` et `--vers` restent la donnée entière.
    pub fn texte(&self) -> String {
        if self.pages {
            return self.elements.iter().map(|e| format!("{}\n", super::caviardage::reponse_montrable(&e.to_string()))).collect();
        }
        let mut s = String::new();
        for p in &self.pas {
            let etat = if p.conforme() { format!("✓ {}", p.statut.map(|x| x.to_string()).unwrap_or_default()) } else { format!("✗ {}", p.raison) };
            s.push_str(&format!("── {}={} : {}\n", self.param, p.valeur, etat.trim()));
            if p.conforme() {
                match (&p.fichier, &p.lu) {
                    (Some(f), _) => s.push_str(&format!("{}\n", f["chemin"].as_str().unwrap_or(&p.resume))),
                    (None, Some(lu)) if !lu.is_empty() => {
                        s.push_str(lu);
                        if !lu.ends_with('\n') {
                            s.push('\n');
                        }
                    }
                    _ => {}
                }
            }
        }
        s
    }

    /// Avec `--vers DOSSIER` sans `--csv` : les lignes « ── PARAM=VALEUR » (pas pour des pages) et le chemin du fichier
    /// de chaque appel conforme — jamais une réponse ; et le nombre d'appels conformes qui n'ont rien écrit.
    pub fn texte_des_fichiers(&self) -> (String, usize) {
        let (mut s, mut sans) = (String::new(), 0);
        for p in &self.pas {
            if !self.pages {
                let etat = if p.conforme() { format!("✓ {}", p.statut.map(|x| x.to_string()).unwrap_or_default()) } else { format!("✗ {}", p.raison) };
                s.push_str(&format!("── {}={} : {}\n", self.param, p.valeur, etat.trim()));
            }
            match p.fichier.as_ref().and_then(|f| f["chemin"].as_str()) {
                Some(c) => s.push_str(&format!("{c}\n")),
                None if p.conforme() => sans += 1,
                None => {}
            }
        }
        (s, sans)
    }

    /// Le compte rendu de la série (le service n'en rend pas : chaque appel a eu le sien).
    pub fn enveloppe(&self) -> Enveloppe {
        let mut e = Enveloppe::pour("api");
        e.resume = self.resume();
        e.code_sortie = Code::depuis(self.fin.code.clamp(0, 255) as u8);
        let parti = self.pas.iter().any(|p| p.statut.is_some());
        (e.livraison, e.effet) = match (self.fin.code, parti) {
            // Un arrêt (STOP, réservé) refuse l'appel suivant : rien n'est parti pour lui.
            (3 | 4, _) => (Livraison::NonEnvoye, Effet::Refuse),
            (0, _) => (Livraison::Envoye, Effet::Verifie),
            (_, true) => (Livraison::Envoye, Effet::Partiel),
            (_, false) => (Livraison::NonEnvoye, Effet::SansEffetProbable),
        };
        let conformes = self.faits();
        e.preuves.push(Preuve::new(
            "série",
            format!(
                "{} appel{} sur {}, {conformes} conforme{} ; pause entre deux, réservation et garde-fous à chaque appel",
                self.pas.len(),
                if self.pas.len() > 1 { "s" } else { "" },
                self.param,
                if conformes > 1 { "s" } else { "" }
            ),
        ));
        e.suite = match self.pas.last() {
            Some(p) if !p.conforme() && p.suite.is_some() => p.suite.clone(),
            _ if self.fin.avertir => Some(format!("⚠ {}", self.fin.raison)),
            _ => None,
        };
        e
    }
}

// ---------------------------------------------------------------------------------------------------------------
// La série, des deux côtés : ce que les commandes Linux (`cli/src/api/serie.rs`) et Windows
// (`windows/src/api_serie.rs`) partagent autour de leur boucle — juger les options, relire l'échange, préparer le
// parcours, faire les sorties.

/// La pause entre deux appels d'une série, par défaut et au moins (en plus de la politesse du service).
pub const PAUSE_DEFAUT_S: f64 = 2.0;
pub const PAUSE_MIN_S: f64 = 1.0;
/// Un fichier `@FICHIER` : 256 Ko au plus (100 valeurs).
pub const FICHIER_MAX: u64 = 256 * 1024;

/// Les options d'une ligne `ecran api appeler|relancer …`, pour juger une série.
#[derive(Clone, Copy, Debug, Default)]
pub struct OptionsSerie<'a> {
    pub pour: Option<&'a str>,
    pub toutes_pages: bool,
    pub max_pages: bool,
    pub liste: bool,
    pub pause: bool,
    pub ecrire: bool,
    pub brut: bool,
    pub csv: bool,
    pub json: bool,
    pub vers: bool,
    pub parametres: &'a [String],
}

/// Ce qui va avec quoi pour une série, à l'analyse (rien n'est parti) ; la plage est lue (`@FICHIER` compris).
pub fn juger_options(o: &OptionsSerie<'_>) -> Result<(), String> {
    let serie = o.pour.is_some() || o.toutes_pages;
    if o.pour.is_some() && o.toutes_pages {
        return Err("--pour ou --toutes-pages, pas les deux".into());
    }
    if !o.toutes_pages && (o.max_pages || o.liste) {
        return Err("--max-pages et --liste vont avec --toutes-pages".into());
    }
    if !serie && o.pause {
        return Err("--pause va avec --pour et --toutes-pages".into());
    }
    if !serie {
        return Ok(());
    }
    if o.ecrire {
        return Err(
            "--pour et --toutes-pages ne rejouent que des lectures : jamais avec --ecrire (une écriture ne part jamais en série) — rien n'est parti"
                .into(),
        );
    }
    if o.brut {
        return Err("--brut va avec un appel seul ; une série : --json, --champ ou --csv".into());
    }
    if o.csv && o.json && !o.vers {
        return Err("--csv sans --vers écrit le tableau sur la sortie : pas avec --json".into());
    }
    if let Some(p) = o.pour {
        let (param, plage) = lire_pour(p)?;
        if super::lire_parametres(o.parametres)?.iter().any(|(k, _)| *k == param) {
            return Err(format!("--param {param} et --pour {param} : l'un ou l'autre"));
        }
        valeurs_de(&plage)?;
    }
    Ok(())
}

/// Les valeurs d'une plage ; `@FICHIER` est lu par la COMMANDE (jamais par le service), relatif à son dossier
/// courant, 256 Ko au plus.
pub fn valeurs_de(plage: &str) -> Result<Vec<String>, String> {
    let Some(f) = fichier_de(plage) else {
        return valeurs(plage);
    };
    let lire = || -> std::io::Result<String> {
        if std::fs::metadata(f)?.len() > FICHIER_MAX {
            return Err(std::io::Error::other("plus de 256 Ko"));
        }
        std::fs::read_to_string(f)
    };
    let texte = lire().map_err(|e| format!("--pour @{f} : fichier illisible ({e})"))?;
    valeurs_du_fichier(&texte)
}

/// Un refus d'avant la série (rien n'est parti) : le code, le résumé, la suite.
pub type Refus = (Code, String, Option<String>);

/// Ce qu'une série a jugé, et qui doit rester ce qui part à chaque pas :
/// - `appeler` : l'identifiant EXACT de la capture écrite jugée, qui part avec chaque appel — sans lui, le service
///   prendrait d'abord la capture EN COURS (sans motif, ou si le motif la désigne), que la commande n'a pas jugée ;
/// - `relancer` : l'appel gardé tel qu'il a été lu, relu avant et après chaque appel — un `garder NOM --remplacer`
///   ou un `oublier NOM` pendant la série l'arrête (le service relit l'appel gardé à chaque relance).
#[derive(Clone, Debug)]
pub enum Jugement {
    Capture(String),
    Garde(Box<super::Garde>),
}

/// Le même échange, relu : capture, numéro, méthode, adresse modèle, origine, paramètres gardés, et l'heure où il a
/// été gardé (un `--remplacer` la change).
fn meme_garde(a: &super::Garde, b: &super::Garde) -> bool {
    (&a.capture, a.numero, &a.methode, &a.modele, &a.origine, &a.parametres, &a.garde_le)
        == (&b.capture, b.numero, &b.methode, &b.modele, &b.origine, &b.parametres, &b.garde_le)
}

impl Jugement {
    /// La capture que nomme la ligne de chaque pas (`appeler`) ; `None` pour `relancer`.
    pub fn capture(&self) -> Option<&str> {
        match self {
            Jugement::Capture(id) => Some(id),
            Jugement::Garde(_) => None,
        }
    }

    /// L'échange jugé est-il encore celui qui part ? `Err` : pourquoi (sans valeur).
    fn tenu(&self, racine: &std::path::Path) -> Result<(), String> {
        let Jugement::Garde(g) = self else {
            return Ok(());
        };
        match super::lire_garde(racine, &g.nom) {
            Ok(lu) if meme_garde(&lu, g) => Ok(()),
            Ok(_) => Err(format!("l'appel gardé « {} » a été remplacé pendant la série", g.nom)),
            Err(_) => Err(format!("l'appel gardé « {} » a été oublié pendant la série", g.nom)),
        }
    }

    /// Avant un appel : la fin de la série si l'échange jugé a changé (rien ne part).
    pub fn avant(&self, racine: &std::path::Path, param: &str, valeur: &str) -> Option<Fin> {
        let raison = self.tenu(racine).err()?;
        Some(Fin { code: 2, raison: format!("{raison}, avant {param}={valeur}"), partiel: true, avertir: false })
    }

    /// Après un appel : s'il a changé pendant l'appel, le pas devient non conforme (la série s'arrête, ses données
    /// sont écartées : elles viennent peut-être d'un autre échange).
    pub fn apres(&self, racine: &std::path::Path, mut pas: Pas) -> Pas {
        if pas.conforme() {
            if let Err(raison) = self.tenu(racine) {
                pas.code = 2;
                pas.verdict = "echange_change".into();
                pas.raison = raison;
            }
        }
        pas
    }
}

/// L'échange d'une série, son origine, les paramètres gardés avec lui (nom, valeur), et ce qui a été jugé.
#[derive(Clone, Debug)]
pub struct EchangeDeLaSerie {
    pub echange: Echange,
    pub origine: String,
    pub gardes: Vec<(String, String)>,
    pub jugement: Jugement,
}

/// Les captures EN COURS, d'après la réponse du service à `api liste` (`donnees.captures[].en_cours`). `Err` : la
/// réponse ne le dit pas (service injoignable, réponse illisible) — la série ne part pas.
pub fn en_cours_selon(env: &Enveloppe, corps: Option<&Value>) -> Result<Vec<super::Meta>, Refus> {
    let captures = corps.and_then(|c| c.get("donnees")).and_then(|d| d.get("captures")).and_then(Value::as_array);
    let Some(captures) = captures else {
        let code = if env.code_sortie == Code::Succes { Code::Introuvable } else { env.code_sortie };
        return Err((
            code,
            format!("le service ne dit pas s'il a une capture en cours ({}) — rien n'est parti", super::court(&env.resume, 160)),
            env.suite.clone(),
        ));
    };
    Ok(captures
        .iter()
        .filter(|c| c["en_cours"].as_bool() == Some(true))
        .map(|c| super::Meta {
            id: c["id"].as_str().unwrap_or_default().to_string(),
            nom: c["nom"].as_str().unwrap_or_default().to_string(),
            ..Default::default()
        })
        .collect())
}

/// L'échange qu'une série rejoue, relu sur le disque comme le service le relira (`relancer` : l'appel gardé ;
/// `appeler` : la capture ÉCRITE), son origine, les paramètres gardés avec lui, et ce qui a été jugé.
/// `en_cours` : les captures en cours d'après le service ([`en_cours_selon`] ; `appeler` seulement) — celle que la
/// ligne désigne (sans motif, son nom, son identifiant) est refusée : le service la rejouerait à la place de la
/// capture écrite jugée ici.
pub fn echange_de_la_serie(
    racine: &std::path::Path,
    relancer: bool,
    nom: Option<&str>,
    capture: Option<&str>,
    numero: Option<usize>,
    en_cours: &[super::Meta],
) -> Result<EchangeDeLaSerie, Refus> {
    if relancer {
        let nom = nom.unwrap_or("");
        let g = super::lire_garde(racine, nom).map_err(|r| {
            (Code::Introuvable, format!("{r} — rien n'est parti"), Some("`ecran api liste` pour les appels gardés".into()))
        })?;
        let (_, x) = super::echange_garde(racine, &g).map_err(|p| {
            let pourquoi = match p {
                super::Perdu::Efface => format!("sa capture {} a été effacée", g.capture),
                super::Perdu::Change(r) => r,
            };
            (
                Code::Introuvable,
                format!("l'appel gardé « {} » ne se relit plus : {pourquoi} — rien n'est parti", g.nom),
                Some("refais une capture, puis `ecran api garder NOM N --remplacer`".into()),
            )
        })?;
        return Ok(EchangeDeLaSerie { echange: x, origine: g.origine.clone(), gardes: g.parametres.clone(), jugement: Jugement::Garde(Box::new(g)) });
    }
    let refus_en_cours = |motif: Option<&str>| -> Result<(), Refus> {
        match en_cours.iter().find(|c| super::designe(c, motif)) {
            None => Ok(()),
            Some(c) => Err((
                Code::Usage,
                format!(
                    "la capture en cours « {} » est celle que vise cette ligne : une série ne se joue que sur une capture ÉCRITE — rien n'est parti",
                    super::nom_ou_id(c)
                ),
                Some("`ecran api arreter` d'abord, ou nomme la capture écrite à rejouer (`ecran api liste`)".into()),
            )),
        }
    };
    let motif = super::motif_utile(capture);
    refus_en_cours(motif)?;
    let (m, ech, _) = super::lire(racine, motif).map_err(|r| {
        (
            Code::Introuvable,
            format!("{r} — rien n'est parti"),
            Some("une série se joue sur une capture ÉCRITE (`ecran api arreter` d'abord ; `ecran api liste`)".into()),
        )
    })?;
    // Le service cherche la capture par cet identifiant : une capture en cours qu'il désignerait aussi (son début)
    // passerait avant.
    refus_en_cours(Some(&m.id))?;
    let n = numero.unwrap_or(0);
    let x = ech
        .into_iter()
        .find(|x| x.numero == n)
        .ok_or_else(|| (Code::Introuvable, format!("la capture {} n'a pas d'échange n° {n} — rien n'est parti", m.id), None))?;
    let origine = super::origine_d_appel(&x);
    Ok(EchangeDeLaSerie { echange: x, origine, gardes: vec![], jugement: Jugement::Capture(m.id) })
}

/// Le parcours d'une série sur l'échange `x`, après les garde-fous : une lecture sûre ([`lecture_sure`]) — et rien
/// d'ajouté à l'allure d'une action (paramètres gardés, `--param`, valeurs de `--pour`) —, pas un site à une seule
/// tentative (`manuels` : la page d'où il part, `origine`, et l'adresse appelée), une pagination reconnue
/// (`--toutes-pages`). `pour` : la ligne `--pour`
/// (sinon `--toutes-pages`, `max_pages` et `liste`) ; `donnes` : les `--param` de la ligne. `Err` : le refus.
#[allow(clippy::too_many_arguments)]
pub fn parcours_de_la_serie(
    x: &Echange,
    origine: &str,
    gardes: &[(String, String)],
    donnes: &[String],
    pour: Option<&str>,
    max_pages: Option<u32>,
    liste: Option<&str>,
    manuels: &[String],
) -> Result<Parcours, Refus> {
    let usage = |m: String, suite: Option<&str>| (Code::Usage, m, suite.map(String::from));
    let jamais = |pourquoi: String| {
        usage(
            format!("{pourquoi} : jamais en série (--pour, --toutes-pages) — rien n'est parti"),
            Some("une relance à la fois, à la main (`ecran api relancer NOM`)"),
        )
    };
    // Un GET qui agit est une écriture : ni en série, ni d'une commande nue (relecture finale du 04/12).
    lecture_sure(x).map_err(|pourquoi| {
        usage(
            format!("{pourquoi} : jamais en série (--pour, --toutes-pages) — rien n'est parti"),
            Some("c'est une écriture : `ecran api proposer NOM`, que Félix approuve au poste"),
        )
    })?;
    // Le site : la page d'où part l'appel ET l'adresse appelée (relecture finale du 04/12, C40 : l'API d'une banque
    // appelée depuis la page d'un autre hôte passait en série, et pas en surveillance ni par MCP).
    if super::sites::correspond(&format!("{origine}/"), manuels) {
        return Err(jamais(format!("{origine} est un site à une seule tentative (ECRAN_API_SITES_MANUELS)")));
    }
    if super::sites::correspond(&x.url, manuels) {
        return Err(jamais(format!("{} est un site à une seule tentative (ECRAN_API_SITES_MANUELS)", super::origine(&x.url))));
    }
    // Ce que la série envoie en plus de l'échange capturé (paramètres gardés, `--param`, valeurs de `--pour`) : sans
    // allure d'action non plus (`--param mode=supprimer`) — le message nomme le paramètre, jamais la valeur.
    let donnes = super::lire_parametres(donnes).unwrap_or_default();
    let action = |k: &str, v: &str| -> Result<(), Refus> {
        if action_dans(k).is_some() || PARAMS_ACTION.contains(&k.to_lowercase().as_str()) {
            return Err(jamais(format!("le paramètre « {} » a l'allure d'une action", super::court(k, 40))));
        }
        match action_dans(v) {
            Some(_) => Err(jamais(format!("une valeur du paramètre « {} » a l'allure d'une action", super::court(k, 40)))),
            None => Ok(()),
        }
    };
    for (k, v) in gardes.iter().chain(donnes.iter()) {
        action(k, v)?;
    }
    if let Some(p) = pour {
        let (param, plage) = lire_pour(p).map_err(|m| usage(m, None))?;
        let v = valeurs_de(&plage).map_err(|m| usage(m, None))?;
        for x in &v {
            action(&param, x)?;
        }
        return Ok(Parcours::valeurs(&param, v));
    }
    // La valeur effective d'un paramètre : donnée (`--param`), sinon gardée, sinon capturée.
    let valeur = |k: &str| {
        donnes
            .iter()
            .rev()
            .chain(gardes.iter().rev())
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .or_else(|| valeur_capturee(x, k))
    };
    let pagination = detecter_pages(x, &valeur).map_err(|m| usage(format!("{m} — rien n'est parti"), None))?;
    let max = max_pages.map(|n| n as usize).unwrap_or(MAX_PAGES_DEFAUT);
    Ok(Parcours::pages(pagination, max, liste))
}

/// Le nom du CSV quand `--vers` est un dossier : l'appel (sinon la capture et le numéro), puis le paramètre.
pub fn nom_du_csv(nom: Option<&str>, capture: Option<&str>, numero: Option<usize>, param: &str) -> String {
    let base = match (nom, capture, numero) {
        (Some(n), _, _) => n.to_string(),
        (None, Some(c), Some(n)) => format!("{c}-n{n}"),
        (None, None, Some(n)) => format!("appel-n{n}"),
        _ => "serie".into(),
    };
    let propre = |s: &str| -> String { s.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect() };
    format!("{}-{}.csv", propre(&base), propre(param))
}

/// Écrit un fichier de la série sans JAMAIS en écraser un (« nom (2).csv ») : la règle de L3 (`fichier::destination`
/// puis `fichier::ecrire_sans_ecraser` — finition du 04/12, critique point 9 : un temporaire renommé, d'un coup, privé
/// 0600 sous Unix ; un fichier déjà là et identique est rendu tel quel). `vers` : un fichier, ou un dossier existant
/// (le fichier s'appelle alors `nom`) ; le dossier doit être sous l'un des dossiers `permis` (le dossier personnel,
/// ceux de `ECRAN_API_DOSSIERS`). Rend le chemin écrit.
pub fn ecrire_sans_ecraser(
    vers: &std::path::Path,
    nom: &str,
    octets: &[u8],
    permis: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, String> {
    use super::fichier::{self, Destination};
    let lieu = fichier::Lieu { maison: std::path::PathBuf::new(), permis: permis.to_vec(), date: String::new() };
    let (dossier, nom) = match fichier::destination(&vers.to_string_lossy(), &lieu)? {
        Destination::Dossier(d) => (d, nom.to_string()),
        Destination::Fichier(d, n) => (d, n),
    };
    fichier::ecrire_sans_ecraser(&dossier, &nom, octets).map(|e| e.chemin).map_err(|m| format!("--vers : {m}"))
}

/// Les sorties d'une série prêtes à imprimer : les données (sortie standard), le corps `--json` (`donnees`), le
/// fichier écrit (son chemin s'imprime en dernière ligne).
#[derive(Clone, Debug)]
pub struct Sorties {
    pub texte: String,
    pub donnees: Value,
    pub fichier: Option<std::path::PathBuf>,
}

/// Ce qu'une série sort, selon la ligne : `--csv` (sur la sortie, ou dans un fichier avec BOM si `vers` et la série
/// complète), `--champ` (lignes « VALEUR : … »), sinon les réponses (ou les éléments des pages). Complète
/// l'enveloppe (preuves, code : un chemin absent, un CSV impossible → 2) et rend le code de sortie.
pub fn sorties(
    b: &Bilan,
    env: &mut Enveloppe,
    champs: &[String],
    csv: Option<&str>,
    vers: Option<(&std::path::Path, &str)>,
    permis: &[std::path::PathBuf],
) -> (Sorties, i32) {
    let mut code = i32::from(env.code_sortie.valeur());
    let non_conforme = |env: &mut Enveloppe, code: &mut i32| {
        if *code == 0 {
            *code = 2;
            env.code_sortie = Code::Introuvable;
            env.effet = Effet::Partiel;
        }
    };
    let mut s = Sorties { texte: String::new(), donnees: b.donnees(champs), fichier: None };
    let champs_gardes = b.pas.first().is_some_and(|p| !p.champs.is_empty());
    if let Some(spec) = csv {
        match b.csv(spec) {
            Ok((texte, lignes)) => match vers {
                Some((v, nom)) if code == 0 => {
                    let octets = [b"\xEF\xBB\xBF".as_slice(), texte.as_bytes()].concat();
                    match ecrire_sans_ecraser(v, nom, &octets, permis) {
                        Ok(chemin) => noter_le_fichier(&mut s, env, chemin, lignes, octets.len()),
                        Err(m) => {
                            env.suite = Some(format!("{m} — rien n'est écrit ; les lignes obtenues sont sur la sortie"));
                            non_conforme(env, &mut code);
                            s.texte = texte;
                        }
                    }
                }
                // Une série incomplète n'écrit pas de fichier (on le croirait complet) : les lignes vont à la sortie.
                Some(_) => {
                    env.preuves.push(Preuve::new("fichier", "rien n'est écrit : la série est incomplète (lignes sur la sortie)"));
                    s.texte = texte;
                }
                None => s.texte = texte,
            },
            Err(m) => {
                env.preuves.push(Preuve::new("csv", m));
                non_conforme(env, &mut code);
            }
        }
    } else if !champs.is_empty() || champs_gardes {
        let (lignes, absents) = b.lignes_champ(champs);
        s.texte = lignes.iter().map(|l| format!("{l}\n")).collect();
        if !absents.is_empty() {
            let liste: Vec<String> = absents.iter().take(10).cloned().collect();
            env.preuves.push(Preuve::new("champ", format!("chemin absent de la réponse pour : {}", liste.join(", "))));
            non_conforme(env, &mut code);
        }
    } else if vers.is_some() {
        // `--vers DOSSIER` sans `--csv` : chaque appel conforme a rangé SON fichier (un par valeur) ; la sortie ne porte
        // que les lignes des pas et les chemins, jamais une réponse. Un appel conforme sans fichier : pas de ✓
        // (relecture finale du 04/12, C17 : la série rendait « N sur N faits » sans rien écrire).
        let (texte, sans) = b.texte_des_fichiers();
        s.texte = texte;
        if sans > 0 {
            env.preuves.push(Preuve::new("fichier", format!("rien n'est écrit pour {sans} appel(s) conforme(s) : --vers n'a rien rangé")));
            non_conforme(env, &mut code);
        }
    } else {
        s.texte = b.texte();
    }
    (s, code)
}

/// Le tableau d'une série est écrit : la preuve, `donnees.fichier` et le chemin de la dernière ligne — un chemin à
/// MONTRER, comme celui d'un appel seul (`fichier::montrable` : sans le préfixe `\\?\` des chemins canoniques de
/// Windows, qu'Excel, l'Explorateur et `start` ne lisent pas).
fn noter_le_fichier(s: &mut Sorties, env: &mut Enveloppe, chemin: std::path::PathBuf, lignes: usize, octets: usize) {
    let chemin = std::path::PathBuf::from(super::fichier::montrable(&chemin));
    env.preuves.push(Preuve::new(
        "fichier",
        format!("CSV de {lignes} ligne(s) écrit (UTF-8 avec BOM, privé) : {}", chemin.display()),
    ));
    s.donnees["fichier"] = json!({"chemin": chemin, "lignes": lignes, "octets": octets});
    s.fichier = Some(chemin);
}

/// Les valeurs d'une série qui ne vont pas à son lecteur (un site dont la plateforme garde les valeurs loin d'un
/// agent en ligne, la série jouée avec `--vers`) : sur la sortie, seuls les fichiers écrits ; jamais les lignes d'un
/// CSV non écrit (série incomplète, dossier refusé), ni les `--champ`, ni les éléments des pages, ni les réponses ; en
/// JSON, ni `reponse`, ni `extraits`, ni `elements`. Rend vrai si quelque chose a été retenu.
pub fn retenir(s: &mut Sorties, env: &mut Enveloppe, b: &Bilan) -> bool {
    let fichiers: String = b
        .pas
        .iter()
        .filter_map(|p| p.fichier.as_ref()?.get("chemin")?.as_str().map(|c| format!("{c}\n")))
        .collect();
    let mut retenu = false;
    if s.texte != fichiers {
        retenu = !s.texte.is_empty();
        s.texte = fichiers.clone();
    }
    if let Some(pas) = s.donnees.get_mut("pas").and_then(Value::as_array_mut) {
        for p in pas.iter_mut().filter_map(Value::as_object_mut) {
            retenu |= p.remove("reponse").is_some_and(|v| !v.is_null()) | p.remove("extraits").is_some();
        }
    }
    if let Some(o) = s.donnees.as_object_mut() {
        retenu |= o.remove("elements").is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
    }
    if retenu {
        // Ce que `sorties` disait des lignes « sur la sortie » ne tient plus.
        for p in env.preuves.iter_mut() {
            p.detail = p.detail.replace(" (lignes sur la sortie)", "");
        }
        if let Some(suite) = env.suite.as_mut() {
            *suite = suite.replace("les lignes obtenues sont sur la sortie", "les lignes obtenues ne sont pas montrées");
        }
        env.preuves.push(Preuve::new(
            "valeurs",
            "retenues : un site de données personnelles, lecteur en ligne — seuls les fichiers écrits sont cités, \
             aucune ligne obtenue n'est montrée",
        ));
        // Rien n'a été rangé (ni tableau, ni fichier d'un appel) : `--vers` manquait, ou la série est incomplète.
        if s.fichier.is_none() && fichiers.is_empty() && env.suite.is_none() {
            env.suite = Some("relance la série avec `--vers DOSSIER` (et `--csv`) : le fichier reste sur le poste".into());
        }
    }
    retenu
}

// ---------------------------------------------------------------------------------------------------------------
// Extraire d'une réponse : `--champ` et `--csv` d'une série. La syntaxe est celle du lot L3, lue par `chemin.rs` lui-
// même (finition du 04/12, critique point 9) : `a.b.0.c`, `*` (chaque élément d'une liste), `-1`, `-2`… (depuis la
// fin), `{a,b}` en dernier segment (plusieurs champs), `\` devant `.`, `*`, `{`, `}`, `,` ou `\` (le caractère lui-
// même) ; `''` : la réponse entière.

/// Les segments d'un chemin (`None` : `*`).
type Segments = Vec<Option<String>>;
/// Les champs d'un `{a,b}` final : le champ tel qu'écrit, ses clés.
type Champs = super::chemin::Champs;

/// Les segments d'un chemin, et les champs d'un `{a,b}` final (`chemin::analyser`).
fn lire_chemin(c: &str) -> Result<(Segments, Option<Champs>), String> {
    if c.is_empty() {
        return Ok((vec![], None));
    }
    Ok(super::chemin::analyser(c)?.pour_la_serie())
}

/// Les clés d'un champ, une à une (rangs négatifs compris).
fn suivre_cles<'a>(v: &'a Value, cles: &[String]) -> Option<&'a Value> {
    cles.iter().try_fold(v, |x, k| super::chemin::cle(x, k))
}

/// Les valeurs au bout des segments ; sous un `*`, un manque donne `None` (une cellule vide), ailleurs `Err`.
fn suivre<'a>(v: &'a Value, segs: &[Option<String>], etoile: bool, sortie: &mut Vec<Option<&'a Value>>) -> Result<(), ()> {
    let Some((s, reste)) = segs.split_first() else {
        sortie.push(Some(v));
        return Ok(());
    };
    let suivant = match (v, s) {
        (Value::Array(a), None) => {
            for x in a {
                suivre(x, reste, true, sortie)?;
            }
            return Ok(());
        }
        (_, None) => None,
        (v, Some(k)) => super::chemin::cle(v, k),
    };
    match suivant {
        Some(x) => suivre(x, reste, etoile, sortie),
        None if etoile => {
            sortie.push(None);
            Ok(())
        }
        None => Err(()),
    }
}

/// Les feuilles d'une réponse (noms seulement, 40 au plus), pour dire ce qui existe.
fn possibles(v: &Value) -> String {
    let mut f = vec![];
    super::feuilles(v, "", 0, &mut f);
    if f.is_empty() {
        "aucune".into()
    } else {
        f.join(", ")
    }
}

/// `--champ CHEMIN` sur une réponse : une rangée par résultat (un champ, ou ceux d'un `{a,b}`). `Err` : absent, avec
/// les chemins possibles.
fn extraire(v: &Value, chemin: &str) -> Result<Vec<Vec<Value>>, String> {
    let (segs, champs) = lire_chemin(chemin)?;
    let mut bouts = vec![];
    suivre(v, &segs, false, &mut bouts).map_err(|_| format!("chemin absent de la réponse : {chemin} — possibles : {}", possibles(v)))?;
    Ok(bouts
        .into_iter()
        .map(|b| match &champs {
            Some(c) => c.iter().map(|(_, cles)| b.and_then(|x| suivre_cles(x, cles)).cloned().unwrap_or(Value::Null)).collect(),
            None => vec![b.cloned().unwrap_or(Value::Null)],
        })
        .collect())
}

/// Une valeur en texte : nombres à virgule décimale, vrai/faux, null vide, objets en JSON compact.
fn texte_de(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "vrai" } else { "faux" }.to_string(),
        Value::Number(n) => n.to_string().replace('.', ","),
        Value::String(s) => s.clone(),
        autre => autre.to_string(),
    }
}

/// Une valeur à l'allure d'un jeton (JWT, `Bearer …`, `Basic …`) : masquée à l'affichage (critique, point 13 : un
/// UUID ou une empreinte, eux, restent lisibles).
fn jeton(s: &str) -> bool {
    let b = s.to_lowercase();
    (s.starts_with("eyJ") && s.matches('.').count() >= 2) || b.starts_with("bearer ") || b.starts_with("basic ")
}

/// Un nom de champ qui annonce un secret (comme `--champ`, lot L3) : finit par token, secret, password ou passwd, ou
/// vaut mdp ou motdepasse. Pas plus large : un `code` de suivi de colis reste lisible.
fn nom_a_masquer(nom: &str) -> bool {
    let c: String = nom.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
    ["token", "secret", "password", "passwd"].iter().any(|f| c.ends_with(f)) || c == "mdp" || c == "motdepasse"
}

/// Une rangée de `--champ` en texte : les champs joints par « · », un secret masqué (par son nom ou son allure).
fn ligne_texte(chemin: &str, rang: &[Value]) -> String {
    let (segs, champs) = lire_chemin(chemin).unwrap_or_default();
    let noms: Vec<String> = match champs {
        Some(c) => c.into_iter().map(|(n, cles)| cles.last().cloned().unwrap_or(n)).collect(),
        None => vec![segs.last().cloned().flatten().unwrap_or_default()],
    };
    rang.iter()
        .enumerate()
        .map(|(i, v)| {
            let nom = noms.get(i).map(String::as_str).unwrap_or("");
            match v {
                Value::String(s) if jeton(s) || nom_a_masquer(nom) => super::masque(s),
                Value::Number(_) if nom_a_masquer(nom) => super::masque(&v.to_string()),
                _ => texte_de(v),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `LISTE.*:{a,b}` → (les segments de la liste, les colonnes) ; `LISTE.*` seul : les colonnes viendront du premier
/// élément.
fn lire_spec_csv(spec: &str) -> Result<(Segments, Option<Champs>), String> {
    let (liste, champs) = match spec.find(":{") {
        Some(i) => (&spec[..i], Some(&spec[i + 1..])),
        None => (spec, None),
    };
    let (mut segs, champs_liste) = lire_chemin(liste.trim())?;
    if champs_liste.is_some() {
        return Err("--csv : LISTE.*:{a,b,c} (les colonnes après les deux-points)".into());
    }
    if segs.last() != Some(&None) {
        segs.push(None);
    }
    let champs = match champs {
        Some(c) => Some(lire_chemin(c)?.1.ok_or("--csv : les colonnes s'écrivent {a,b,c}")?),
        None => None,
    };
    Ok((segs, champs))
}

fn liste_texte(segs: &[Option<String>]) -> String {
    segs.iter().map(|s| s.as_deref().unwrap_or("*")).collect::<Vec<_>>().join(".")
}

/// Les éléments de la liste du CSV ; `Err` : les chemins possibles.
fn elements_de<'a>(v: &'a Value, segs: &[Option<String>]) -> Result<Vec<&'a Value>, String> {
    let mut bouts = vec![];
    suivre(v, segs, false, &mut bouts).map_err(|_| possibles(v))?;
    Ok(bouts.into_iter().flatten().collect())
}

/// Une cellule de CSV : texte (virgule décimale, vrai/faux, JSON compact), protégée contre l'injection de formules
/// (une cellule venue du site qui commence par `=`, `+`, `@` ou `-` non numérique prend une apostrophe), entre
/// guillemets si elle contient `;`, `"` ou un retour à la ligne.
fn cellule_csv(v: &Value) -> String {
    super::chemin::cellule(&texte_de(v), v.is_number())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        Date::lire(s).expect("date")
    }

    fn horloge(jour: &str) -> Horloge {
        // 10:30:15.250 heure locale, à UTC+1.
        Horloge { aujourdhui: d(jour), seconde: 10 * 3600 + 30 * 60 + 15, milli: 250, decalage_s: 3600 }
    }

    fn echange(url: &str) -> Echange {
        Echange { numero: 4, genre: "fetch".into(), methode: "GET".into(), url: url.into(), ..Default::default() }
    }

    fn un(e: &Echange, p: &str, h: &Horloge) -> Result<String, String> {
        resoudre(&[p.to_string()], e, h).map(|v| v[0].split_once('=').map(|(_, v)| v.to_string()).unwrap_or_default())
    }

    #[test]
    fn calendrier() {
        for s in ["1970-01-01", "2000-02-29", "2024-02-29", "2026-12-31", "2100-03-01"] {
            assert_eq!(Date::depuis_jours(d(s).en_jours()), d(s), "{s}");
        }
        assert_eq!(d("1970-01-02").en_jours(), 1);
        assert_eq!(d("2026-12-04").plus_jours(-30), d("2026-11-04"));
        assert_eq!(d("2026-03-31").plus_mois(-1), d("2026-02-28"), "fin de mois ramenée");
        assert_eq!(d("2024-03-31").plus_mois(-1), d("2024-02-29"), "année bissextile");
        assert_eq!(d("2026-12-31").plus_mois(-2), d("2026-10-31"));
        assert_eq!(d("2026-10-31").plus_mois(-2), d("2026-08-31"));
        assert_eq!(d("2026-12-31").plus_mois(-3), d("2026-09-30"), "-3m un 31 : le 30");
        assert_eq!(d("2026-01-15").plus_mois(-1), d("2025-12-15"), "passage d'année");
        assert_eq!(d("2026-12-15").plus_mois(1), d("2027-01-15"));
        assert!(Date::lire("2026-02-29").is_none() && Date::lire("2026-13-01").is_none() && Date::lire("2026-1-01").is_none());
        assert!(Date::lire("1800-01-01").is_none(), "année invraisemblable");
    }

    #[test]
    fn horloge_du_poste() {
        // 2026-12-04T09:15:00Z, vu de Paris (UTC+1) : 10:15:00.
        let epoch = (d("2026-12-04").en_jours() * 86_400 + 9 * 3600 + 15 * 60) as f64 + 0.5;
        let h = Horloge::depuis("2026-12-04T10:15:00", epoch, None);
        assert_eq!((h.aujourdhui, h.seconde, h.milli, h.decalage_s), (d("2026-12-04"), 36_900, 500, 3600));
        // L'heure locale lue une seconde après l'instant : le décalage reste au quart d'heure.
        assert_eq!(Horloge::depuis("2026-12-04T10:15:01", epoch, None).decalage_s, 3600);
        // Juste après minuit à Paris, encore la veille en UTC.
        let epoch = (d("2026-12-03").en_jours() * 86_400 + 23 * 3600 + 30 * 60) as f64;
        let h = Horloge::depuis("2026-12-04T00:30:00", epoch, None);
        assert_eq!((h.aujourdhui, h.decalage_s), (d("2026-12-04"), 3600));
        // Le jour d'essai remplace le jour, pas l'heure ; une heure locale illisible : l'UTC.
        let h = Horloge::depuis("2026-12-04T00:30:00", epoch, Some(d("2027-03-31")));
        assert_eq!((h.aujourdhui, h.seconde), (d("2027-03-31"), 1800));
        let h = Horloge::depuis("@123", epoch, None);
        assert_eq!((h.aujourdhui, h.decalage_s), (d("2026-12-03"), 0));
        // La variable d'essai n'est jamais lue sur le poste réel.
        assert_eq!(date_d_essai(true), None);
    }

    /// Chaque format : lu, puis réécrit à l'identique pour le même jour (aller-retour).
    #[test]
    fn formats_aller_retour() {
        let h = horloge("2026-11-03");
        let cas = [
            "2026-11-03",
            "03/11/2026",
            "2026-11",
            "20261103",
            "2026-11-03T08:15:00",
            "2026-11-03T08:15:00Z",
            "2026-11-03T08:15:00.123Z",
            "2026-11-03T23:59:59.999999+01:00",
            "2026-11-03T00:00:00-05:00",
        ];
        for v in cas {
            let l = lire_date(v, h.decalage_s).unwrap_or_else(|| panic!("{v} : pas lue"));
            let w = Vivante { base: Base::Aujourdhui, n: 0, mois: false }.ecrire(&l, &h);
            if l.forme == Forme::Mois {
                assert_eq!(w, "2026-11", "{v}");
            } else {
                assert_eq!(w, v, "aller-retour {v}");
            }
        }
        // Epoch : secondes et millisecondes, à l'heure locale capturée.
        let s = (d("2026-11-03").en_jours() * 86_400 - 3600).to_string(); // minuit à Paris
        let l = lire_date(&s, 3600).expect("epoch");
        assert_eq!((l.forme.clone(), l.jour, l.seconde), (Forme::Epoch { millis: false }, d("2026-11-03"), 0));
        assert_eq!(Vivante { base: Base::Aujourdhui, n: 0, mois: false }.ecrire(&l, &h), s);
        let ms = format!("{s}123");
        assert_eq!(Vivante { base: Base::Aujourdhui, n: 0, mois: false }.ecrire(&lire_date(&ms, 3600).expect("ms"), &h), ms);
        // Ce qui n'est pas une date.
        for v in ["", "doliprane", "3400935955838", "0199001234", "12345678", "2026-11-03T08:15", "2026-11-03 08:15:00", "2026-11-03T08:15:00+1", "1/11/2026", "é2026-11-0"] {
            assert!(lire_date(v, 0).is_none(), "{v} n'est pas une date");
        }
    }

    #[test]
    fn dates_vivantes() {
        let e = echange("https://site.test/api/paiements?du=03/11/2026&au=2026-11-30&mois=2026-11&j=20261103&t=2026-11-03T00:00:00Z&q=x&n=12");
        let h = horloge("2026-12-04");
        assert_eq!(un(&e, "du=@aujourdhui-30j", &h).as_deref(), Ok("04/11/2026"), "le format capturé est gardé");
        assert_eq!(un(&e, "au=@aujourdhui", &h).as_deref(), Ok("2026-12-04"));
        assert_eq!(un(&e, "au=@aujourdhui+7j", &h).as_deref(), Ok("2026-12-11"));
        assert_eq!(un(&e, "au=@aujourdhui-2m", &h).as_deref(), Ok("2026-10-04"));
        assert_eq!(un(&e, "au=@debut-mois", &h).as_deref(), Ok("2026-12-01"));
        assert_eq!(un(&e, "au=@fin-mois", &h).as_deref(), Ok("2026-12-31"));
        assert_eq!(un(&e, "au=@debut-mois-1m", &h).as_deref(), Ok("2026-11-01"));
        assert_eq!(un(&e, "au=@fin-mois-1m", &h).as_deref(), Ok("2026-11-30"));
        assert_eq!(un(&e, "au=@Aujourdhui", &h).as_deref(), Ok("2026-12-04"), "sans casse");
        assert_eq!(un(&e, "mois=@aujourdhui-1m", &h).as_deref(), Ok("2026-11"));
        assert_eq!(un(&e, "j=@aujourdhui", &h).as_deref(), Ok("20261204"));
        assert_eq!(un(&e, "t=@aujourdhui-1j", &h).as_deref(), Ok("2026-12-03T00:00:00Z"), "l'heure capturée est gardée");
        // @maintenant : 10:30:15 locale à UTC+1 → 09:30:15Z.
        assert_eq!(un(&e, "t=@maintenant", &h).as_deref(), Ok("2026-12-04T09:30:15Z"));
        assert_eq!(un(&e, "au=@maintenant", &h).as_deref(), Ok("2026-12-04"));
        // -2m un 31, et fin de février d'une année bissextile.
        let h31 = horloge("2026-12-31");
        assert_eq!(un(&e, "au=@aujourdhui-2m", &h31).as_deref(), Ok("2026-10-31"));
        assert_eq!(un(&e, "au=@aujourdhui-1m", &horloge("2024-03-31")).as_deref(), Ok("2024-02-29"));
        assert_eq!(un(&e, "au=@fin-mois-1m", &horloge("2024-03-15")).as_deref(), Ok("2024-02-29"));
        assert_eq!(un(&e, "au=@aujourdhui+1j", &h31).as_deref(), Ok("2027-01-01"), "passage d'année");
        // @@ : un @ tel quel ; le reste passe sans être touché.
        assert_eq!(un(&e, "q=@@moi", &h).as_deref(), Ok("@moi"));
        assert_eq!(un(&e, "q=doliprane", &h).as_deref(), Ok("doliprane"));
        let v = resoudre(&["n=3".into(), "au=@fin-mois".into(), "brut".into()], &e, &h).expect("plusieurs");
        assert_eq!(v, vec!["n=3", "au=2026-12-31", "brut"]);
        // Les refus : sans jamais répéter la valeur.
        let r = un(&e, "q=@aujourdhui", &h).expect_err("pas une date");
        assert!(r.contains("le paramètre q n'avait pas l'allure d'une date"), "{r}");
        let r = un(&e, "n=@aujourdhui", &h).expect_err("un nombre n'est pas une date");
        assert!(r.contains("n n'avait pas"), "{r}");
        for faux in ["@demain", "@aujourdhui-30", "@aujourdhui-30x", "@aujourdhui*2j", "@aujourdhui-99999j", "@aujourdhui-3é", "@secret-perso"] {
            let r = un(&e, &format!("du={faux}"), &h).expect_err(faux);
            assert!(r.contains("date vivante") && !r.contains("secret") && !r.contains("demain"), "{faux} : {r}");
        }
        let r = un(&e, "inconnu=@aujourdhui", &h).expect_err("inconnu");
        assert!(r.contains("inconnu pour la n° 4") && r.contains("du, au"), "{r}");
    }

    /// Les dates vivantes ailleurs que dans l'adresse : chemin, corps JSON, formulaire, epoch en millisecondes.
    #[test]
    fn dates_vivantes_dans_le_chemin_et_le_corps() {
        let h = horloge("2026-12-04");
        let mut e = echange("https://site.test/api/releves/20261103/pdf");
        assert_eq!(valeur_capturee(&e, "chemin.3").as_deref(), Some("20261103"));
        assert_eq!(un(&e, "chemin.3=@aujourdhui", &h).as_deref(), Ok("20261204"));
        e.methode = "POST".into();
        e.entetes = vec![("Content-Type".into(), "application/json".into())];
        let debut = (d("2026-11-03").en_jours() * 86_400 - 3600) * 1000;
        e.corps = Some(json!({"periode": {"debut": debut, "fin": "2026-11-30"}, "n": 3}).to_string());
        assert_eq!(valeur_capturee(&e, "periode.debut"), Some(debut.to_string()));
        let attendu = (d("2026-12-01").en_jours() * 86_400 - 3600) * 1000;
        assert_eq!(un(&e, "periode.debut=@debut-mois", &h), Ok(attendu.to_string()), "epoch ms, minuit local gardé");
        assert_eq!(un(&e, "periode.fin=@fin-mois", &h).as_deref(), Ok("2026-12-31"));
        let mut f = echange("https://site.test/recherche");
        f.methode = "POST".into();
        f.entetes = vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())];
        f.corps = Some("depuis=03%2F11%2F2026&q=x".into());
        assert_eq!(un(&f, "depuis=@aujourdhui", &h).as_deref(), Ok("04/12/2026"));
    }

    #[test]
    fn garder_dit_la_date_de_la_capture_et_l_action() {
        let h = horloge("2026-12-04");
        let e = echange("https://site.test/api/paiements?du=2026-11-03&au=2026-12-04&mois=2026-12&page=1");
        let avis = juger_garde(&e, &[], "2026-12-04T09:00:00", &h).expect("gardable").expect("un avis");
        assert!(avis.contains("au vaut la date de la capture : `--param au=@aujourdhui` pour qu'il suive le jour"), "{avis}");
        assert!(avis.contains("mois vaut la date de la capture"), "le mois de la capture aussi : {avis}");
        assert!(!avis.contains("du vaut") && !avis.contains("page vaut"), "{avis}");
        // Une valeur gardée qui remplace la date du jour, ou une date vivante gardée : plus d'avis pour elle.
        let g = vec![("au".to_string(), "@aujourdhui".to_string()), ("mois".to_string(), "2026-10".to_string())];
        assert_eq!(juger_garde(&e, &g, "2026-12-04T09:00:00", &h), Ok(None));
        // Une date vivante illisible : rien n'est gardé.
        let g = vec![("au".to_string(), "@hier".to_string())];
        assert!(juger_garde(&e, &g, "2026-12-04T09:00:00", &h).is_err());
        // Un GET à l'allure d'une action : dit au garder.
        let a = echange("https://site.test/compte/deconnexion?retour=1");
        let avis = juger_garde(&a, &[], "", &h).expect("gardable").expect("un avis");
        assert!(avis.contains("« deconnexion »") && avis.contains("jamais en série"), "{avis}");
    }

    #[test]
    fn lecture_sure_ou_pas() {
        for u in [
            "https://site.test/api/commandes?page=2",
            "https://site.test/api/validation-statut",
            "https://site.test/api/produits?q=adduction",
            "https://site.test/api/paiements?mois=2026-11",
        ] {
            assert_eq!(lecture_sure(&echange(u)), Ok(()), "{u}");
        }
        for (u, mot) in [
            ("https://site.test/logout", "logout"),
            ("https://site.test/compte/D%C3%A9connexion", "deconnexion"),
            ("https://site.test/sign-out", "signout"),
            ("https://site.test/panier/ajouter?cip=1", "ajouter"),
            ("https://site.test/commande/valider", "valider"),
            ("https://site.test/api/item_delete/4", "delete"),
        ] {
            let r = lecture_sure(&echange(u)).expect_err(u);
            assert!(r.contains(&format!("« {mot} »")), "{u} : {r}");
        }
        let r = lecture_sure(&echange("https://site.test/api?action=liste")).expect_err("action=");
        assert!(r.contains("paramètre « action »"), "{r}");
        let r = lecture_sure(&echange("https://site.test/api?mode=supprimer&id=4")).expect_err("valeur");
        assert!(r.contains("valeur du paramètre « mode »") && !r.contains("supprimer"), "la valeur ne se répète pas : {r}");
        // Le NOM d'un paramètre qui porte l'action (`?logout=1`, `?supprimer=42`) : pas une lecture.
        for (u, nom) in [
            ("https://site.test/index.php?logout=1", "logout"),
            ("https://site.test/compte?supprimer=42", "supprimer"),
            ("https://site.test/panier?ajouter=3400930000000", "ajouter"),
            ("https://site.test/liste?delete=5", "delete"),
            ("https://site.test/liste?doLogout=1", "doLogout"),
        ] {
            let r = lecture_sure(&echange(u)).expect_err(u);
            assert!(r.contains(&format!("paramètre « {nom} »")) && !r.contains("3400930000000"), "{u} : {r}");
        }
        // Une action en camelCase, dans le chemin comme dans une valeur.
        for (u, mot) in [
            ("https://site.test/api/panier/addToCart?cip=3400930000000&qte=1", "add"),
            ("https://site.test/api/deleteItem/4", "delete"),
            ("https://site.test/api/cancelOrder?id=4", "cancel"),
            ("https://site.test/doLogout", "logout"),
            ("https://site.test/api/removeFromBasket", "remove"),
            ("https://site.test/api/ajouterAuPanier", "ajouter"),
            ("https://site.test/api/validerCommande", "valider"),
            ("https://site.test/api/CommandeValider", "valider"),
            ("https://site.test/api/supprimerÉlément", "supprimer"),
        ] {
            let r = lecture_sure(&echange(u)).expect_err(u);
            assert!(r.contains(&format!("« {mot} »")), "{u} : {r}");
        }
        let r = lecture_sure(&echange("https://site.test/api?mode=addToCart")).expect_err("valeur camelCase");
        assert!(r.contains("valeur du paramètre « mode »"), "{r}");
        // Ce qui reste une lecture : un mot qui en contient un autre, un sigle, un jeton hexadécimal, une casse mêlée.
        for u in [
            "https://site.test/api/getAddress?pageSize=20",
            "https://site.test/api/XMLHttpRequest",
            "https://site.test/api/paymentHistory?isDeleted=false",
            "https://site.test/api/produits?id=8f3add21c9&jeton=a1add0",
            "https://site.test/api/validationStatut?showCancelled=1",
        ] {
            assert_eq!(lecture_sure(&echange(u)), Ok(()), "{u}");
        }
        let mut p = echange("https://site.test/api/produits");
        p.methode = "OPTIONS".into();
        assert!(lecture_sure(&p).is_err(), "seulement GET et HEAD");
        p.methode = "POST".into();
        assert!(lecture_sure(&p).expect_err("POST").contains("POST"));
    }

    /// Relecture finale du 04/12 (C20) : UN seul juge de la lecture sûre, la même table d'adresses sur tous les chemins
    /// qui relancent sans Félix — la série, le MCP, `client.py`, la surveillance et le rejeu d'un agent.
    #[test]
    fn un_seul_juge_sur_tous_les_chemins() {
        use super::super::{adresse_montrable, dossier, refus_action, surveillance, Garde};
        let garde = |u: &str| Garde {
            nom: "x".into(),
            capture: "absente".into(),
            numero: 4,
            methode: "GET".into(),
            modele: adresse_montrable(u, false),
            origine: "https://site.test".into(),
            ..Default::default()
        };
        let ailleurs = std::path::Path::new("/nonexistent/ecran-essai-c20");
        for chemin in [
            "/compte/suppression",
            "/session/disconnect",
            "/user/dologout",
            "/api/deletecart",
            "/form/submit",
            "/signoff",
            "/api/commande/envoyer",
            "/api/panier/vider",
            "/profil/modifier",
            "/abonnement/resilier",
            "/newsletter/desabonner",
            "/unsubscribe",
            "/api/updateProfile",
            "/compte/creer",
            "/panier/acheter",
            "/doc/enregistrer",
            "/api/sendmessage",
            "/api/userdelete",
            "/api/updatedata",
            "/compte/d%C3%A9sinscription",
            // Reprise de C20 : les verbes courts de la liste dans un mot collé en minuscules, les suites de deux
            // lettres, et les verbes qui manquaient (livrer, exécuter, fermer, changer).
            "/test/livrer",
            "/api/addtocart",
            "/api/additem",
            "/api/addproducttocart",
            "/api/resetpassword",
            "/api/savecart",
            "/api/editprofile",
            "/api/clearcart",
            "/api/validatecart",
            "/api/confirmorder",
            "/api/buynow",
            "/api/paynow",
            "/api/deleteme",
            "/api/sendto",
            "/api/updateit",
            "/cart/change",
            "/virement/executer",
            "/compte/fermer",
        ] {
            let u = format!("https://site.test{chemin}?id=1");
            let (x, g) = (echange(&u), garde(&u));
            assert!(lecture_sure(&x).is_err(), "le juge : {chemin}");
            assert!(crate::mcp::lecture_avec(&x, &[], &[]).is_err(), "MCP : {chemin}");
            assert!(parcours_de_la_serie(&x, "https://site.test", &[], &[], Some("id=1,2"), None, None, &[]).is_err(), "série : {chemin}");
            assert!(!dossier::lecture_sure(&g.methode, &g.modele), "adresse modèle : {chemin}");
            assert_eq!(dossier::fonctions(std::slice::from_ref(&g), &[])[0].python, Err(dossier::Raison::Action), "client.py : {chemin}");
            assert!(surveillance::juger_lecture(ailleurs, &g, &[], &[]).is_err(), "surveillance : {chemin}");
            assert!(refus_action(&x, &x.url, false, "x", None).is_some(), "rejeu d'un agent : {chemin}");
            assert!(juger_garde(&x, &[], "", &horloge("2026-12-04")).expect("gardable").is_some(), "l'avis de garder : {chemin}");
        }
        // Ce qui reste une lecture, partout.
        for chemin in [
            "/api/getAddress?pageSize=20",
            "/api/paymentHistory?isDeleted=false",
            "/api/validation-statut",
            "/api/validationStatut?showCancelled=1",
            "/api/produits?id=8f3add21c9",
            "/api/paiements?mois=2026-11",
            "/api/address",
            "/api/commandes?tri=createdAt&page=2",
            "/api/abonnements?updatedat=2026-11",
            "/api/senders",
            "/api/subscribers?id=4",
            "/api/modifiers",
            // Reprise de C20 : ce qui commence comme un verbe court sans en être un.
            "/api/addresses",
            "/api/additional-info",
            "/api/addons",
            "/api/payments",
            "/api/payload",
            "/api/payslips",
            "/api/pays",
            "/api/paysages",
            "/api/editions",
            "/api/editors",
            "/api/clearance",
            "/api/saved",
            "/api/buyers",
            "/api/confirmations",
            "/api/resets",
            "/api/livraisons",
            "/api/changelog",
            "/api/executions",
            "/api/fermetures",
            "/api/credit",
        ] {
            let u = format!("https://site.test{chemin}");
            let (x, g) = (echange(&u), garde(&u));
            assert_eq!(lecture_sure(&x), Ok(()), "le juge : {chemin}");
            assert_eq!(crate::mcp::lecture_avec(&x, &[], &[]), Ok(()), "MCP : {chemin}");
            assert!(dossier::lecture_sure(&g.methode, &g.modele), "adresse modèle : {chemin}");
            assert!(dossier::fonctions(std::slice::from_ref(&g), &[])[0].python.is_ok(), "client.py : {chemin}");
            assert_eq!(surveillance::juger_lecture(ailleurs, &g, &[], &[]), Ok(()), "surveillance : {chemin}");
            assert_eq!(refus_action(&x, &x.url, false, "x", None), None, "rejeu d'un agent : {chemin}");
        }
        // Tranché : les VALEURS se jugent partout où il y en a (`?q=supprimer` n'est pas une lecture sûre). Une adresse
        // modèle n'en porte aucune (`?q=…`) : le même juge n'y trouve que les segments et les noms.
        assert!(!dossier::lecture_sure("GET", "https://site.test/api/produits?q=supprimer"));
        assert!(dossier::lecture_sure("GET", &adresse_montrable("https://site.test/api/produits?q=supprimer", false)));
    }

    #[test]
    fn plages() {
        assert_eq!(valeurs("2024-12..2025-02"), Ok(vec!["2024-12".into(), "2025-01".into(), "2025-02".into()]));
        assert_eq!(valeurs("2026-09..2026-11").map(|v| v.len()), Ok(3));
        assert_eq!(valeurs("2024-12..2026-11").map(|v| v.len()), Ok(24));
        assert_eq!(valeurs("1..3"), Ok(vec!["1".into(), "2".into(), "3".into()]));
        assert_eq!(valeurs("08..11"), Ok(vec!["08".into(), "09".into(), "10".into(), "11".into()]), "zéros gardés");
        assert_eq!(valeurs("-1..1"), Ok(vec!["-1".into(), "0".into(), "1".into()]));
        assert_eq!(valeurs("2024-02-27..2024-03-01").map(|v| v.join(",")), Ok("2024-02-27,2024-02-28,2024-02-29,2024-03-01".into()));
        assert_eq!(valeurs(" a , b,c "), Ok(vec!["a".into(), "b".into(), "c".into()]));
        assert_eq!(valeurs("seul"), Ok(vec!["seul".into()]));
        assert_eq!(valeurs("1..100").map(|v| v.len()), Ok(100));
        for (faux, attendu) in [
            ("3..1", "bornes inversées"),
            ("2026-11..2026-09", "bornes inversées"),
            ("2026-11-02..2026-11-01", "bornes inversées"),
            ("1..101", "101 valeurs, 100 au plus"),
            ("0..999999999999999", "100 au plus"),
            ("2000-01..2026-11", "100 au plus"),
            ("1..2026-11", "plage illisible"),
            ("a..b", "plage illisible"),
            ("a,,b", "valeur vide"),
        ] {
            let r = valeurs(faux).expect_err(faux);
            assert!(r.contains(attendu), "{faux} : {r}");
        }
        let l: Vec<String> = (0..101).map(|i| i.to_string()).collect();
        assert!(valeurs(&l.join(",")).expect_err("101").contains("100 au plus"));
        assert_eq!(lire_pour("mois=2024-12..2025-02"), Ok(("mois".into(), "2024-12..2025-02".into())));
        assert!(lire_pour("mois").is_err() && lire_pour("=1..2").is_err() && lire_pour("mois= ").is_err());
        assert_eq!(fichier_de("@cip.txt"), Some("cip.txt"));
        assert_eq!(fichier_de("1..3"), None);
    }

    #[test]
    fn plage_d_un_fichier() {
        let t = "\u{feff}# des CIP\n3400935955838\n\n  3400934998331  \n# fin\n";
        assert_eq!(valeurs_du_fichier(t), Ok(vec!["3400935955838".into(), "3400934998331".into()]));
        assert!(valeurs_du_fichier("# rien\n\n").expect_err("vide").contains("aucune valeur"));
        let cent_un: String = (0..101).map(|i| format!("{i}\n")).collect();
        assert!(valeurs_du_fichier(&cent_un).expect_err("101").contains("100 au plus"));
    }

    fn sans_valeur(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn pagination_detectee() {
        let capturee = |e: &Echange| {
            let e = e.clone();
            move |p: &str| valeur_capturee(&e, p)
        };
        let e = echange("https://site.test/api/pages?page=1&q=x");
        assert_eq!(detecter_pages(&e, &capturee(&e)), Ok(Pagination::Numero { param: "page".into(), depart: 1 }));
        let e = echange("https://site.test/api/pages?Page_Number=3");
        assert_eq!(detecter_pages(&e, &capturee(&e)), Ok(Pagination::Numero { param: "Page_Number".into(), depart: 3 }));
        let e = echange("https://site.test/api/pages?p=doliprane&offset=40&limit=20");
        assert_eq!(
            detecter_pages(&e, &capturee(&e)),
            Ok(Pagination::Decalage { param: "offset".into(), depart: 40, pas: Some(20) }),
            "p n'est pas un numéro (une recherche)"
        );
        let e = echange("https://site.test/api/pages?from=2026-11-01&skip=0");
        assert_eq!(detecter_pages(&e, &capturee(&e)), Ok(Pagination::Decalage { param: "skip".into(), depart: 0, pas: None }));
        let e = echange("https://site.test/api/pages?cursor=abc");
        assert!(detecter_pages(&e, &capturee(&e)).expect_err("curseur").contains("curseur non prise en charge"));
        let e = echange("https://site.test/api/pages?q=x");
        assert!(detecter_pages(&e, &capturee(&e)).expect_err("rien").contains("`--pour page=1..N`"));
        // La valeur donnée ou gardée l'emporte sur la capturée.
        let e = echange("https://site.test/api/pages?page=1");
        assert_eq!(detecter_pages(&e, &|_| Some("5".into())), Ok(Pagination::Numero { param: "page".into(), depart: 5 }));
        assert_eq!(detecter_pages(&e, &sans_valeur), Ok(Pagination::Numero { param: "page".into(), depart: 1 }));
    }

    fn pas_ok(valeur: &str, corps: &Value) -> Pas {
        Pas {
            valeur: valeur.into(),
            verdict: "conforme".into(),
            statut: Some(200),
            corps: Some(corps.to_string()),
            ..Default::default()
        }
    }

    fn pages(tailles: &[usize], extra: impl Fn(usize) -> Value) -> Vec<Value> {
        let mut n = 0;
        tailles
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let elements: Vec<Value> = (0..*t).map(|_| { n += 1; json!({"id": n}) }).collect();
                let mut v = json!({"resultats": elements, "genere_a": "x"});
                if let Value::Object(o) = extra(i) {
                    v.as_object_mut().unwrap().extend(o);
                }
                v
            })
            .collect()
    }

    /// Joue un feuilletage contre des réponses données ; rend (les valeurs demandées, la fin, les éléments).
    fn feuilleter(p: Pagination, max: usize, reponses: &[Value]) -> (Vec<String>, Fin, usize) {
        let mut parcours = Parcours::pages(p, max, None);
        let mut demandees = vec![parcours.premiere()];
        let mut i = 0;
        loop {
            let r = reponses.get(i).cloned().unwrap_or(json!({"resultats": []}));
            i += 1;
            match parcours.apres(pas_ok(demandees.last().unwrap(), &r)) {
                Prochaine::Valeur(v) => demandees.push(v),
                Prochaine::Fin(f) => {
                    let b = parcours.finir(f.clone());
                    return (demandees, f, b.elements.len());
                }
            }
        }
    }

    /// Reprise de C16 : `--toutes-pages` en texte imprimait chaque élément tel que le site le rend, jetons compris,
    /// alors qu'un appel seul et une série `--pour` passent par le caviardage d'une réponse. Les données restent.
    #[test]
    fn les_pages_en_texte_ne_montrent_pas_les_jetons() {
        let page = |d: u64| {
            let e: Vec<Value> = (d..d + 2)
                .map(|i| json!({"id": i, "nom": format!("document {i}"), "token": format!("SEC-LISTE-TOKEN-{i}"), "csrf": format!("SEC-LISTE-CSRF-{i}")}))
                .collect();
            json!({"resultats": e})
        };
        let mut parcours = Parcours::pages(Pagination::Numero { param: "page".into(), depart: 1 }, 2, None);
        let mut valeur = parcours.premiere();
        let fin = loop {
            let r = page(valeur.parse::<u64>().unwrap() * 10);
            match parcours.apres(pas_ok(&valeur, &r)) {
                Prochaine::Valeur(v) => valeur = v,
                Prochaine::Fin(f) => break f,
            }
        };
        let b = parcours.finir(fin);
        assert_eq!(b.elements.len(), 4);
        let t = b.texte();
        assert!(!t.contains("SEC-LISTE"), "{t}");
        assert_eq!(t.lines().count(), 4, "un élément par ligne : {t}");
        assert!(t.contains("document 10") && t.contains("\"id\":21") && t.contains(crate::api::caviardage::MARQUE), "{t}");
        // `--json` reste la donnée entière (limite écrite).
        assert!(b.donnees(&[]).to_string().contains("SEC-LISTE-TOKEN-10"));
    }

    #[test]
    fn feuilletage_s_arrete_ou_il_faut() {
        let num = || Pagination::Numero { param: "page".into(), depart: 1 };
        // 20, 20, 7 : la 3e est plus courte que la 1re, c'était la dernière (la 4e n'est pas demandée).
        let (v, f, n) = feuilleter(num(), 20, &pages(&[20, 20, 7], |_| json!({})));
        assert_eq!((v.join(","), n, f.code), ("1,2,3".into(), 47, 0));
        assert!(f.raison.contains("plus courte"), "{}", f.raison);
        // Pleines puis vide : arrêt sur la liste vide.
        let (v, f, n) = feuilleter(num(), 20, &pages(&[20, 20, 20], |_| json!({})));
        assert_eq!((v.len(), n), (4, 60));
        assert!(f.raison.contains("liste vide"), "{}", f.raison);
        // Le total d'éléments, ou de pages.
        let (v, f, _) = feuilleter(num(), 20, &pages(&[10, 10, 10, 10], |_| json!({"total": 30})));
        assert_eq!((v.len(), f.raison.contains("total atteint")), (3, true));
        let (v, f, _) = feuilleter(num(), 20, &pages(&[10, 10, 10, 10], |_| json!({"meta": {"total_pages": 2}})));
        assert_eq!((v.len(), f.raison.contains("dernière page")), (2, true));
        // Le plafond : dit, code 0.
        let (v, f, n) = feuilleter(num(), 3, &pages(&[5, 5, 5, 5, 5], |_| json!({})));
        assert_eq!((v.len(), n, f.code, f.avertir), (3, 15, 0, true));
        // Réponse identique à la précédente dès la 2e page : le site ignore le paramètre (code 2, 1re page seule).
        let une = pages(&[20], |_| json!({}))[0].clone();
        let (v, f, n) = feuilleter(num(), 20, &[une.clone(), une.clone(), une]);
        assert_eq!((v.len(), n, f.code), (2, 20, 2));
        assert!(f.raison.contains("ignore le paramètre page"), "{}", f.raison);
        // Une page qui redit la précédente (le site rend la dernière page hors limite) : écartée des sorties — le CSV
        // et les lignes `--champ` ne comptent pas ses éléments deux fois.
        let mut p = pages(&[20, 20], |_| json!({}));
        p.push(p[1].clone());
        let mut parcours = Parcours::pages(num(), 20, None);
        let mut valeur = parcours.premiere();
        let fin = loop {
            let r = p[valeur.parse::<usize>().unwrap() - 1].clone();
            match parcours.apres(pas_ok(&valeur, &r)) {
                Prochaine::Valeur(v) => valeur = v,
                Prochaine::Fin(f) => break f,
            }
        };
        assert!(fin.code == 0 && fin.raison.contains("redit la page précédente"), "{fin:?}");
        let b = parcours.finir(fin);
        assert_eq!((b.elements.len(), b.faits()), (40, 3), "trois appels conformes, 40 éléments");
        assert_eq!(b.csv("resultats.*:{id}").expect("csv").1, 40, "la page redite n'est pas dans le CSV");
        assert_eq!(b.lignes_champ(&["resultats.*.id".into()]).0.len(), 40, "ni dans --champ");
        let j = b.donnees(&["resultats.*.id".into()]);
        assert_eq!((j["pas"][2]["ecartee"].as_bool(), j["pas"][2].get("extraits")), (Some(true), None), "{j}");
        // Le site qui ignore le paramètre : la 1re page une seule fois.
        let une = pages(&[20], |_| json!({}))[0].clone();
        let mut parcours = Parcours::pages(num(), 20, None);
        parcours.apres(pas_ok("1", &une));
        let Prochaine::Fin(f) = parcours.apres(pas_ok("2", &une)) else { panic!("fin attendue") };
        let b = parcours.finir(f);
        assert_eq!((b.csv("resultats.*:{id}").expect("csv").1, b.lignes_champ(&["resultats.*.id".into()]).0.len()), (20, 20));
        // Décalage : le pas est la taille demandée, ou celle de la 1re page.
        let dec = Pagination::Decalage { param: "offset".into(), depart: 0, pas: Some(10) };
        let (v, _, n) = feuilleter(dec, 20, &pages(&[10, 10, 4], |_| json!({})));
        assert_eq!((v.join(","), n), ("0,10,20".into(), 24));
        let dec = Pagination::Decalage { param: "offset".into(), depart: 5, pas: None };
        let (v, _, _) = feuilleter(dec, 20, &pages(&[8, 8, 0], |_| json!({})));
        assert_eq!(v.join(","), "5,13,21");
        // Un appel non conforme : PARTIEL, code de l'appel.
        let mut parcours = Parcours::pages(num(), 20, None);
        assert_eq!(parcours.apres(pas_ok("1", &pages(&[20], |_| json!({}))[0])), Prochaine::Valeur("2".into()));
        let perdu = Pas { valeur: "2".into(), code: 2, verdict: "session_perdue".into(), raison: "session perdue".into(), ..Default::default() };
        let Prochaine::Fin(f) = parcours.apres(perdu) else { panic!("fin attendue") };
        assert_eq!((f.code, f.partiel), (2, true));
        assert_eq!(f.raison, "session perdue à page=2");
        let b = parcours.finir(f);
        assert!(b.resume().contains("PARTIEL") && b.resume().contains("20 éléments en 1 page"), "{}", b.resume());
        // Une liste désignée (`--liste`) ; une réponse sans liste.
        let mut parcours = Parcours::pages(num(), 20, Some("data.items"));
        let r = json!({"data": {"items": [1, 2], "autres": [1, 2, 3, 4]}});
        assert_eq!(parcours.apres(pas_ok("1", &r)), Prochaine::Valeur("2".into()));
        let mut parcours = Parcours::pages(num(), 20, None);
        let Prochaine::Fin(f) = parcours.apres(pas_ok("1", &json!({"a": 1}))) else { panic!() };
        assert!(f.raison.contains("--liste") && f.code == 2, "{f:?}");
        assert_eq!(plus_grande_liste(&json!({"data": {"items": [1, 2], "x": [1]}, "y": [1, 2, 3]})).as_deref(), Some("y"));
        assert_eq!(plus_grande_liste(&json!([1, 2])).as_deref(), Some(""));
    }

    #[test]
    fn serie_de_valeurs_et_arret_au_premier_non_conforme() {
        let v: Vec<String> = ["2026-09", "2026-10", "2026-11"].map(String::from).to_vec();
        let mut p = Parcours::valeurs("mois", v.clone());
        assert_eq!(p.premiere(), "2026-09");
        let ok = |m: &str, montant: f64| pas_ok(m, &json!({"paiements": [{"date": format!("{m}-05"), "montant": montant, "libelle": "AF"}], "genere_a": m}));
        assert_eq!(p.apres(ok("2026-09", 512.3)), Prochaine::Valeur("2026-10".into()));
        assert_eq!(p.apres(ok("2026-10", 498.1)), Prochaine::Valeur("2026-11".into()));
        let Prochaine::Fin(f) = p.apres(ok("2026-11", 500.0)) else { panic!() };
        assert_eq!(f.code, 0);
        let b = p.finir(f);
        assert_eq!(b.resume(), "3 sur 3 faits");
        let (lignes, absents) = b.lignes_champ(&["paiements.0.{date,montant}".into()]);
        assert_eq!(lignes, vec!["2026-09 : 2026-09-05 · 512,3", "2026-10 : 2026-10-05 · 498,1", "2026-11 : 2026-11-05 · 500,0"]);
        assert!(absents.is_empty());
        let (csv, n) = b.csv("paiements.*:{date,libelle,montant}").expect("csv");
        assert_eq!(n, 3);
        assert_eq!(csv, "mois;date;libelle;montant\r\n2026-09;2026-09-05;AF;512,3\r\n2026-10;2026-10-05;AF;498,1\r\n2026-11;2026-11-05;AF;500,0\r\n");
        let j = b.donnees(&[]);
        assert_eq!((j["faits"].as_u64(), j["total"].as_u64(), j["pas"][1]["valeur"].as_str()), (Some(3), Some(3), Some("2026-10")));
        assert_eq!(j["pas"][0]["reponse"]["paiements"][0]["montant"], json!(512.3));
        let j = b.donnees(&["paiements.0.montant".into()]);
        assert_eq!(j["pas"][2]["extraits"], json!([{"chemin": "paiements.0.montant", "valeurs": [500.0]}]));
        assert!(b.enveloppe().ok());

        // La session tombe au 2e : « 1 sur 3 faits », code 2, le 3e n'est jamais demandé.
        let mut p = Parcours::valeurs("mois", v);
        assert_eq!(p.apres(ok("2026-09", 1.0)), Prochaine::Valeur("2026-10".into()));
        let env = Enveloppe { resume: "le site a répondu 401".into(), suite: Some("reconnecte-toi".into()), ..Enveloppe::pour("api") };
        let corps = json!({"donnees": {"statut": 401, "corps": "{}"}});
        let perdu = Pas::depuis("2026-10", &env, Some(&corps), 2);
        assert_eq!((perdu.verdict.as_str(), perdu.raison.as_str()), ("non_conforme", "le site a répondu 401"));
        let Prochaine::Fin(f) = p.apres(perdu) else { panic!() };
        let b = p.finir(f);
        assert_eq!(b.resume(), "1 sur 3 faits : le site a répondu 401 au mois 2026-10 — rien d'autre n'est rejoué");
        let e = b.enveloppe();
        assert_eq!((e.code_sortie, e.suite.as_deref()), (Code::Introuvable, Some("reconnecte-toi")));
        assert!(e.coherente().is_ok());
        // Avec le verdict du rejeu (lot L1) : « session perdue ».
        let corps = json!({"donnees": {"statut": 302, "verdict": "session_perdue"}});
        let p2 = Pas::depuis("2026-02", &env, Some(&corps), 2);
        assert_eq!(p2.raison, "session perdue");
        // STOP et réservé : le code de l'appel, rien de parti pour lui (enveloppe cohérente).
        for code in [3, 4] {
            let mut p = Parcours::valeurs("mois", vec!["a".into(), "b".into()]);
            p.apres(ok("a", 1.0));
            let refus = Pas::depuis("b", &Enveloppe::pour("api"), None, code);
            let Prochaine::Fin(f) = p.apres(refus) else { panic!() };
            assert_eq!(f.code, code);
            let e = p.finir(f).enveloppe();
            assert!(e.coherente().is_ok() && e.code_sortie.est_arret(), "{code}");
        }
    }

    /// Un dossier jetable sous le dossier temporaire du système (aucune crate : `tempfile` n'est pas dans commun).
    fn jetable(nom: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ecran-plage-{nom}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dossier jetable");
        d
    }

    #[test]
    fn options_d_une_serie() {
        let o = |pour: Option<&'static str>| OptionsSerie { pour, ..Default::default() };
        assert_eq!(juger_options(&o(Some("mois=2024-12..2026-11"))), Ok(()));
        assert_eq!(juger_options(&OptionsSerie::default()), Ok(()), "pas une série : rien à juger");
        let cas = [
            (OptionsSerie { toutes_pages: true, ..o(Some("p=1..2")) }, "pas les deux"),
            (OptionsSerie { max_pages: true, ..o(None) }, "vont avec --toutes-pages"),
            (OptionsSerie { pause: true, ..o(None) }, "--pause va avec"),
            (OptionsSerie { ecrire: true, ..o(Some("p=1..2")) }, "jamais avec --ecrire"),
            (OptionsSerie { brut: true, toutes_pages: true, ..o(None) }, "--brut va avec un appel seul"),
            (OptionsSerie { csv: true, json: true, ..o(Some("p=1..2")) }, "pas avec --json"),
            (o(Some("p=2..1")), "bornes inversées"),
            (o(Some("p=@/nulle/part.txt")), "fichier illisible"),
        ];
        for (opts, attendu) in cas {
            let e = juger_options(&opts).expect_err(attendu);
            assert!(e.contains(attendu), "{e}");
        }
        let p = vec!["p=3".to_string()];
        let e = juger_options(&OptionsSerie { parametres: &p, ..o(Some("p=1..2")) }).expect_err("deux fois");
        assert!(e.contains("l'un ou l'autre"), "{e}");
        assert_eq!(juger_options(&OptionsSerie { csv: true, json: true, vers: true, ..o(Some("p=1..2")) }), Ok(()));
        // @FICHIER : lu par la commande, 256 Ko au plus.
        let d = jetable("fichier");
        let f = d.join("cip.txt");
        std::fs::write(&f, "# CIP\n3400935955838\n").expect("écrit");
        assert_eq!(valeurs_de(&format!("@{}", f.display())), Ok(vec!["3400935955838".into()]));
        std::fs::write(&f, vec![b'1'; (FICHIER_MAX + 1) as usize]).expect("gros");
        assert!(valeurs_de(&format!("@{}", f.display())).expect_err("trop gros").contains("256 Ko"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// L'échange d'une série, relu sur le disque ; les garde-fous avant le premier appel.
    #[test]
    fn echange_et_parcours_d_une_serie() {
        let racine = jetable("racine");
        let m = super::super::Meta { id: "2026-12-04-0900-x".into(), nom: "x".into(), ..Default::default() };
        let mut deconnexion = echange("https://site.test/compte/deconnexion");
        deconnexion.numero = 2;
        let mut pages = echange("https://site.test/api/pages?page=1&q=x");
        pages.numero = 3;
        super::super::ecrire(&racine.join(&m.id), &m, &[deconnexion, pages]).expect("capture écrite");
        // Appeler : la capture écrite, l'échange par son numéro ; son identifiant EXACT part avec chaque pas.
        let s = echange_de_la_serie(&racine, false, None, Some("x"), Some(3), &[]).expect("échange");
        let (x, origine) = (s.echange, s.origine);
        assert_eq!((x.numero, origine.as_str(), s.gardes.len()), (3, "https://site.test", 0));
        assert_eq!(s.jugement.capture(), Some("2026-12-04-0900-x"));
        let (code, r, _) = echange_de_la_serie(&racine, false, None, Some("x"), Some(9), &[]).expect_err("absent");
        assert!(code == Code::Introuvable && r.contains("n'a pas d'échange n° 9"), "{r}");
        // Relancer : l'appel gardé (absent ici).
        let (code, r, _) = echange_de_la_serie(&racine, true, Some("absent"), None, None, &[]).expect_err("aucun appel");
        assert!(code == Code::Introuvable && r.contains("aucun appel gardé « absent »") && r.contains("rien n'est parti"), "{r}");
        // Le parcours : pages, valeurs ; refus d'une action et d'un site à une seule tentative.
        let p = parcours_de_la_serie(&x, &origine, &[], &[], None, Some(5), None, &[]).expect("pages");
        assert_eq!((p.param(), p.premiere(), p.prevus()), ("page", "1".to_string(), 5));
        let donnes = vec!["page=4".to_string()];
        let p = parcours_de_la_serie(&x, &origine, &[], &donnes, None, None, None, &[]).expect("départ donné");
        assert_eq!(p.premiere(), "4");
        let p = parcours_de_la_serie(&x, &origine, &[], &[], Some("q=a,b,c"), None, None, &[]).expect("valeurs");
        assert_eq!((p.param(), p.prevus()), ("q", 3));
        let manuels = super::super::sites::liste(Some("site.test"));
        let (code, r, _) = parcours_de_la_serie(&x, &origine, &[], &[], Some("q=a,b"), None, None, &manuels).expect_err("manuel");
        assert!(code == Code::Usage && r.contains("une seule tentative") && r.contains("jamais en série"), "{r}");
        // Relecture finale du 04/12 (C40) : l'appel vers un site à la main, parti d'une page d'un AUTRE hôte (l'API
        // d'une banque appelée depuis un agrégateur) — jugé sur son adresse aussi, comme la surveillance et le MCP.
        let mut ailleurs = echange("https://api.banque.test/comptes?page=1");
        ailleurs.document = "https://agregateur.test/tableau".into();
        let banque = super::super::sites::liste(Some("banque.test"));
        let (code, r, _) = parcours_de_la_serie(&ailleurs, "https://agregateur.test", &[], &[], Some("page=1,2"), None, None, &banque)
            .expect_err("l'adresse appelée est sur un site à la main");
        assert!(code == Code::Usage && r.contains("https://api.banque.test est un site à une seule tentative") && r.contains("jamais en série"), "{r}");
        assert!(parcours_de_la_serie(&ailleurs, "https://agregateur.test", &[], &[], Some("page=1,2"), None, None, &manuels).is_ok(), "un autre site : permis");
        let y = echange_de_la_serie(&racine, false, None, Some("x"), Some(2), &[]).expect("deconnexion");
        let (_, r, suite) = parcours_de_la_serie(&y.echange, &y.origine, &[], &[], Some("q=a,b"), None, None, &[]).expect_err("action");
        assert!(r.contains("« deconnexion »") && suite.is_some_and(|s| s.contains("`ecran api proposer NOM`")), "{r} : une écriture se propose");
        // Ce que la série ajoute : une valeur de --pour, un --param, un paramètre gardé, à l'allure d'une action.
        let gardes = [("mode".to_string(), "supprimerTout".to_string())];
        let donnes = ["logout=1".to_string()];
        for (g, d, pour, attendu) in [
            (&[][..], &[][..], Some("q=liste,supprimer"), "une valeur du paramètre « q »"),
            (&[][..], &[][..], Some("deleteItem=1..3"), "le paramètre « deleteItem »"),
            (&[][..], &donnes[..], Some("q=a,b"), "le paramètre « logout »"),
            (&gardes[..], &[][..], None, "une valeur du paramètre « mode »"),
        ] {
            let (code, r, _) = parcours_de_la_serie(&x, &origine, g, d, pour, None, None, &[]).expect_err(attendu);
            assert!(code == Code::Usage && r.contains(attendu) && r.contains("jamais en série"), "{r}");
            assert!(!r.contains("supprimer"), "la valeur ne se répète pas : {r}");
        }
        let _ = std::fs::remove_dir_all(&racine);
    }

    /// Une capture EN COURS que la ligne désigne : le service la rejouerait à la place de la capture écrite jugée —
    /// refusé, rien ne part (sans motif, par son nom, par un identifiant dont elle est le début).
    #[test]
    fn serie_jamais_sur_la_capture_en_cours() {
        let racine = jetable("en-cours");
        let m = super::super::Meta { id: "20261204-090000-boutique".into(), nom: "boutique".into(), ..Default::default() };
        super::super::ecrire(&racine.join(&m.id), &m, &[echange("https://site.test/api/pages?page=1")]).expect("capture");
        let corps = json!({"donnees": {"captures": [
            {"id": "20261204-100000-banque", "nom": "banque", "en_cours": true},
            {"id": "20261204-090000-boutique", "nom": "boutique", "en_cours": false}]}});
        let en_cours = en_cours_selon(&Enveloppe::pour("api"), Some(&corps)).expect("liste");
        assert_eq!(en_cours.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["20261204-100000-banque"]);
        for motif in [None, Some("dernier"), Some("banque")] {
            let (code, r, suite) = echange_de_la_serie(&racine, false, None, motif, Some(4), &en_cours).expect_err("en cours");
            assert!(code == Code::Usage && r.contains("capture en cours « banque »") && r.contains("rien n'est parti"), "{r}");
            assert!(suite.is_some_and(|s| s.contains("ecran api arreter")), "{motif:?}");
        }
        // La capture écrite nommée : jouée, son identifiant fixé.
        let s = echange_de_la_serie(&racine, false, None, Some("boutique"), Some(4), &en_cours).expect("écrite nommée");
        assert_eq!(s.jugement.capture(), Some("20261204-090000-boutique"));
        // Une capture « boutique » refaite pendant qu'une ancienne « boutique » est écrite : le nom désigne celle en cours.
        let refaite = vec![super::super::Meta { id: "20261204-110000-boutique".into(), nom: "boutique".into(), ..Default::default() }];
        assert!(echange_de_la_serie(&racine, false, None, Some("boutique"), Some(4), &refaite).is_err());
        // Un identifiant dont la capture en cours est le début (même seconde, même nom) : elle passerait avant.
        let voisine = vec![super::super::Meta { id: "20261204-090000-boutique-2".into(), nom: "x".into(), ..Default::default() }];
        assert!(echange_de_la_serie(&racine, false, None, Some("20261204-090000-boutique"), Some(4), &voisine).is_err());
        // Le service ne dit rien : la série ne part pas.
        let mut env = Enveloppe::usage("api", "service injoignable : rien n'est parti");
        env.code_sortie = Code::Usage;
        let (code, r, _) = en_cours_selon(&env, None).expect_err("muet");
        assert!(code == Code::Usage && r.contains("ne dit pas s'il a une capture en cours"), "{r}");
        let reussie = Enveloppe { code_sortie: Code::Succes, ..Enveloppe::pour("api") };
        let r = en_cours_selon(&reussie, Some(&json!({"donnees": {}})));
        assert_eq!(r.map(|_| ()).map_err(|e| e.0), Err(Code::Introuvable), "réussie mais muette : code 2");
        let _ = std::fs::remove_dir_all(&racine);
    }

    /// `relancer` en série : l'appel gardé relu avant et après chaque appel ; remplacé ou oublié, la série s'arrête.
    #[test]
    fn serie_sur_un_appel_garde_qui_change() {
        let racine = jetable("garde");
        let m = super::super::Meta { id: "20261204-090000-v".into(), nom: "v".into(), ..Default::default() };
        let mut x = echange("https://site.test/api/versements?mois=2026-11");
        x.numero = 1;
        let mut y = echange("https://site.test/compte/fermer?id=1");
        y.numero = 2;
        super::super::ecrire(&racine.join(&m.id), &m, &[x.clone(), y.clone()]).expect("capture");
        let garder = |e: &Echange, le: &str| {
            let g = super::super::Garde {
                nom: "versements".into(),
                capture: m.id.clone(),
                numero: e.numero,
                methode: e.methode.clone(),
                modele: super::super::adresse_montrable(&e.url, false),
                origine: super::super::origine_d_appel(e),
                garde_le: le.into(),
                ..Default::default()
            };
            super::super::ecrire_garde(&racine, &g, true).expect("gardé");
        };
        garder(&x, "2026-12-04T09:00:00");
        let s = echange_de_la_serie(&racine, true, Some("versements"), None, None, &[]).expect("relancer");
        assert_eq!(s.jugement.capture(), None);
        let j = s.jugement;
        assert_eq!(j.avant(&racine, "mois", "2026-09"), None, "inchangé : la série part");
        let ok = pas_ok("2026-09", &json!({"versements": []}));
        assert!(j.apres(&racine, ok.clone()).conforme());
        // `garder versements 2 --remplacer` pendant la série : arrêt avant le pas suivant, rien ne part.
        garder(&y, "2026-12-04T09:05:00");
        let f = j.avant(&racine, "mois", "2026-10").expect("arrêt");
        assert!(f.code == 2 && f.partiel && f.raison.contains("« versements » a été remplacé pendant la série"), "{f:?}");
        // … ou pendant l'appel : le pas devient non conforme, la série s'arrête, ses données sont écartées.
        let p = j.apres(&racine, ok);
        assert!(!p.conforme() && p.code == 2 && p.raison.contains("remplacé"), "{p:?}");
        let mut parcours = Parcours::valeurs("mois", vec!["2026-09".into(), "2026-10".into()]);
        let Prochaine::Fin(f) = parcours.apres(p) else { panic!("fin attendue") };
        let b = parcours.finir(f);
        assert!(b.resume().starts_with("0 sur 2 faits : l'appel gardé « versements » a été remplacé"), "{}", b.resume());
        assert_eq!(b.csv("versements.*:{a}").expect("csv").1, 0);
        // Oublié pendant la série.
        super::super::oublier(&racine, "versements").expect("oublié");
        assert!(j.avant(&racine, "mois", "2026-10").expect("arrêt").raison.contains("a été oublié"));
        let _ = std::fs::remove_dir_all(&racine);
    }

    #[test]
    fn fichier_jamais_ecrase() {
        let d = jetable("csv");
        let permis = vec![d.clone()];
        let f = d.join("versements.csv");
        let c = ecrire_sans_ecraser(&f, "x.csv", b"\xEF\xBB\xBFmois;montant\r\n", &permis).expect("écrit");
        assert_eq!(c, f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&c).expect("droits").permissions().mode() & 0o777, 0o600);
        }
        let c2 = ecrire_sans_ecraser(&f, "x.csv", b"autre", &permis).expect("deuxième");
        assert_eq!(c2, d.join("versements (2).csv"), "jamais écrasé");
        assert_eq!(ecrire_sans_ecraser(&f, "x.csv", b"autre", &permis).expect("identique"), c2, "le même : rendu tel quel");
        assert!(std::fs::read_dir(&d).expect("dossier").flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        assert_eq!(std::fs::read(&c).expect("intact"), b"\xEF\xBB\xBFmois;montant\r\n");
        assert_eq!(ecrire_sans_ecraser(&d, "versements-mois.csv", b"a", &permis), Ok(d.join("versements-mois.csv")), "dans un dossier");
        assert!(ecrire_sans_ecraser(&d.join("absent/x.csv"), "x", b"a", &permis).expect_err("absent").contains("n'existe pas"));
        assert!(ecrire_sans_ecraser(&f, "x", b"a", &[]).expect_err("pas permis").contains("dossier personnel"));
        assert_eq!(nom_du_csv(None, Some("2026-12-04-1"), Some(7), "page"), "2026-12-04-1-n7-page.csv");
        assert_eq!(nom_du_csv(Some("versements"), None, None, "mois/x"), "versements-mois-x.csv");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Les sorties : le CSV dans un fichier (BOM) si la série est complète, sur la sortie sinon ; `--champ` ; un
    /// chemin absent fait le code 2.
    /// Relecture finale du 04/12 (C48) : sous Windows, le chemin canonique du tableau écrit porte le préfixe `\\?\`
    /// (`std::fs::canonicalize`) ; un appel seul le retire (`fichier::montrable`), la série l'imprimait tel quel — dans
    /// la preuve, dans `donnees.fichier.chemin` et en dernière ligne : Excel, l'Explorateur et `start` répondent
    /// « fichier introuvable » à un tel chemin.
    #[test]
    fn le_chemin_du_tableau_se_montre_sans_prefixe() {
        let p = Parcours::valeurs("mois", vec!["2026-09".into()]);
        let b = p.finir(Fin { code: 0, raison: String::new(), partiel: false, avertir: false });
        for (canonique, montre) in [
            (r"\\?\C:\Users\x\Documents\versements-mois.csv", r"C:\Users\x\Documents\versements-mois.csv"),
            (r"\\?\UNC\nas\cloud\versements-mois.csv", r"\\nas\cloud\versements-mois.csv"),
            ("/maison/Documents/versements-mois.csv", "/maison/Documents/versements-mois.csv"),
        ] {
            let mut env = b.enveloppe();
            let mut s = Sorties { texte: String::new(), donnees: json!({}), fichier: None };
            noter_le_fichier(&mut s, &mut env, std::path::PathBuf::from(canonique), 3, 120);
            assert_eq!(s.fichier.as_ref().map(|c| c.display().to_string()).as_deref(), Some(montre), "la dernière ligne");
            assert_eq!(s.donnees["fichier"], json!({"chemin": montre, "lignes": 3, "octets": 120}));
            let preuve = env.preuves.last().expect("preuve");
            assert!(preuve.detail.ends_with(&format!(" : {montre}")) && !preuve.detail.contains(r"\\?\"), "{}", preuve.detail);
        }
    }

    #[test]
    fn sorties_d_une_serie() {
        let d = jetable("sorties");
        let ok = |m: &str| pas_ok(m, &json!({"versements": [{"date": format!("{m}-05"), "montant": 512.3}]}));
        let mut p = Parcours::valeurs("mois", vec!["2026-09".into(), "2026-10".into()]);
        p.apres(ok("2026-09"));
        let Prochaine::Fin(f) = p.apres(ok("2026-10")) else { panic!() };
        let b = p.finir(f);
        let mut env = b.enveloppe();
        let permis = std::slice::from_ref(&d);
        let (s, code) = sorties(&b, &mut env, &[], Some("versements.*:{date,montant}"), Some((&d, "versements-mois.csv")), permis);
        assert_eq!((code, s.texte.as_str()), (0, ""));
        let chemin = s.fichier.expect("fichier");
        assert_eq!(std::fs::read(&chemin).expect("relu"), b"\xEF\xBB\xBFmois;date;montant\r\n2026-09;2026-09-05;512,3\r\n2026-10;2026-10-05;512,3\r\n");
        assert_eq!(s.donnees["fichier"]["lignes"], json!(2));
        let mut env = b.enveloppe();
        let (s, code) = sorties(&b, &mut env, &["versements.0.montant".into()], None, None, &[]);
        assert_eq!((code, s.texte.as_str()), (0, "2026-09 : 512,3\n2026-10 : 512,3\n"));
        let mut env = b.enveloppe();
        let (_, code) = sorties(&b, &mut env, &["absent".into()], None, None, &[]);
        assert!(code == 2 && env.preuves.iter().any(|p| p.detail.contains("2026-09 : absent")), "{:?}", env.preuves);
        // Incomplète : rien n'est écrit, le tableau va à la sortie.
        let mut p = Parcours::valeurs("mois", vec!["2026-09".into(), "2026-10".into()]);
        p.apres(ok("2026-09"));
        let Prochaine::Fin(f) = p.apres(Pas { valeur: "2026-10".into(), code: 2, verdict: "session_perdue".into(), ..Default::default() }) else {
            panic!()
        };
        let b = p.finir(f);
        let mut env = b.enveloppe();
        let (s, code) = sorties(&b, &mut env, &[], Some("versements.*:{date}"), Some((&d, "partiel.csv")), permis);
        assert!(code == 2 && s.fichier.is_none() && s.texte.starts_with("mois;date\r\n2026-09;"), "{}", s.texte);
        assert!(!d.join("partiel.csv").exists());
        // Finition du 04/12 (critique, point 1) : un lecteur à qui ces valeurs ne vont pas — rien de la série incomplète
        // sur la sortie ni dans `donnees`, la raison dite.
        let mut env = b.enveloppe();
        let (mut s, _) = sorties(&b, &mut env, &[], Some("versements.*:{date}"), Some((&d, "partiel.csv")), permis);
        assert!(retenir(&mut s, &mut env, &b));
        assert!(s.texte.is_empty() && !s.donnees.to_string().contains("2026-09-05"), "{} {}", s.texte, s.donnees);
        assert!(env.preuves.iter().any(|p| p.detail.starts_with("retenues")) && env.suite.is_some());
        assert!(env.preuves.iter().all(|p| !p.detail.contains("sur la sortie")), "{:?}", env.preuves);
        let mut env = b.enveloppe();
        let (mut s, _) = sorties(&b, &mut env, &["versements.0.date".into()], None, None, &[]);
        assert!(s.texte.contains("2026-09-05") && retenir(&mut s, &mut env, &b) && s.texte.is_empty());
        let mut env = b.enveloppe();
        let (mut s, _) = sorties(&b, &mut env, &[], None, None, &[]);
        assert!(s.donnees.to_string().contains("2026-09-05"));
        assert!(retenir(&mut s, &mut env, &b) && s.texte.is_empty() && !s.donnees.to_string().contains("2026-09-05"));
        // Relecture finale du 04/12 (C17) : `--vers DOSSIER` sans `--csv` — la sortie ne porte que les lignes des pas
        // et les chemins des fichiers, jamais une réponse ; un pas conforme qui n'a rien écrit : code 2, dit.
        let mut p = Parcours::valeurs("mois", vec!["2026-09".into(), "2026-10".into()]);
        let avec = |m: &str| Pas { fichier: Some(json!({"chemin": format!("/d/versements-{m}.json")})), ..ok(m) };
        p.apres(avec("2026-09"));
        let Prochaine::Fin(f) = p.apres(avec("2026-10")) else { panic!() };
        let b2 = p.finir(f);
        let mut env = b2.enveloppe();
        let (s, code) = sorties(&b2, &mut env, &[], None, Some((&d, "x.csv")), permis);
        assert_eq!(code, 0);
        assert_eq!(s.texte, "── mois=2026-09 : ✓ 200\n/d/versements-2026-09.json\n── mois=2026-10 : ✓ 200\n/d/versements-2026-10.json\n");
        let mut p = Parcours::valeurs("mois", vec!["2026-09".into(), "2026-10".into()]);
        p.apres(avec("2026-09"));
        let Prochaine::Fin(f) = p.apres(Pas { lu: Some("{\"montant\": 512.3}".into()), ..ok("2026-10") }) else { panic!() };
        let b3 = p.finir(f);
        let mut env3 = b3.enveloppe();
        let (s, code) = sorties(&b3, &mut env3, &[], None, Some((&d, "x.csv")), permis);
        let mut env = b2.enveloppe();
        let (mut s2, _) = sorties(&b2, &mut env, &[], None, Some((&d, "x.csv")), permis);
        assert!(retenir(&mut s2, &mut env, &b2), "pour un lecteur retenu : les chemins seulement");
        assert_eq!(s2.texte, "/d/versements-2026-09.json\n/d/versements-2026-10.json\n");
        assert!(env.suite.is_none() && !s2.donnees.to_string().contains("512"), "{:?} {}", env.suite, s2.donnees);
        assert_eq!(code, 2, "un pas conforme sans fichier : pas de ✓");
        assert!(!s.texte.contains("512") && s.texte.contains("/d/versements-2026-09.json"), "{}", s.texte);
        assert!(env3.preuves.iter().any(|p| p.quoi == "fichier" && p.detail.contains("rien n'est écrit pour 1 appel")), "{:?}", env3.preuves);
        // Les fichiers écrits restent cités ; rien d'autre à retenir : rien n'est dit.
        let mut b2 = b.clone();
        b2.pas[0].fichier = Some(json!({"chemin": "/d/releve-2026-09.json"}));
        b2.pas[0].lu = None;
        b2.pas[1].lu = None;
        let mut s = Sorties { texte: "/d/releve-2026-09.json\n".into(), donnees: json!({"pas": [{"valeur": "2026-09"}]}), fichier: None };
        let mut env = b2.enveloppe();
        assert!(!retenir(&mut s, &mut env, &b2) && s.texte == "/d/releve-2026-09.json\n" && env.preuves.iter().all(|p| p.quoi != "valeurs"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn extraire_et_csv() {
        let v = json!({"commandes": [
            {"id": 1, "nom": "Dupont; fils", "montant": 12.5, "payee": true, "token": "eyJhbGciOi.eyJzdWIi.c2ln", "ref": "550e8400-e29b-41d4-a716-446655440000", "note": null},
            {"id": 2, "nom": "=SOMME(A1)", "montant": -3, "payee": false, "token": "Bearer abc", "ref": "x", "note": "dit \"oui\"\nensuite"}
        ], "a.b": {"c": 4}});
        assert_eq!(extraire(&v, "commandes.-1.id"), Ok(vec![vec![json!(2)]]));
        assert_eq!(extraire(&v, "commandes.*.id"), Ok(vec![vec![json!(1)], vec![json!(2)]]));
        assert_eq!(extraire(&v, "a\\.b.c"), Ok(vec![vec![json!(4)]]));
        // La syntaxe de L3 entière (finition du 04/12, critique point 9) : rangs négatifs, `\` devant `*`, `{`, `,`.
        assert_eq!(extraire(&v, "commandes.-2.id"), Ok(vec![vec![json!(1)]]));
        assert_eq!(extraire(&json!({"a*b": {"x,y": 5}}), "a\\*b.{x\\,y}"), Ok(vec![vec![json!(5)]]));
        assert!(extraire(&v, "commandes.-3.id").is_err(), "hors de la liste");
        assert_eq!(extraire(&v, "").map(|r| r.len()), Ok(1), "'' : la réponse entière");
        assert_eq!(extraire(&v, "commandes.*.absent"), Ok(vec![vec![Value::Null], vec![Value::Null]]), "sous * : vide");
        let r = extraire(&v, "commandes.0.absent").expect_err("absent");
        assert!(r.contains("chemin absent de la réponse : commandes.0.absent — possibles : ") && r.contains("commandes.0.id"), "{r}");
        assert!(!nom_a_masquer("code") && nom_a_masquer("access_token") && nom_a_masquer("MotDePasse"), "un code de colis reste lisible");
        assert!(extraire(&v, "commandes.{id").is_err() && extraire(&v, "a..b").is_err());
        // Texte : jeton masqué par son allure (pas un UUID), virgule décimale, vrai/faux, null vide.
        let rangs = extraire(&v, "commandes.*.{montant,payee,token,ref,note}").expect("rangs");
        let lignes: Vec<String> = rangs.iter().map(|r| ligne_texte("commandes.*.{montant,payee,token,ref,note}", r)).collect();
        assert_eq!(lignes[0], "12,5 · vrai · ‹masqué, 24 car.› · 550e8400-e29b-41d4-a716-446655440000 · ");
        assert!(lignes[1].starts_with("-3 · faux · ‹masqué, 10 car.› · x · "), "{}", lignes[1]);
        // CSV : `;` et guillemets, formule neutralisée, retours à la ligne entre guillemets, colonnes du 1er élément.
        let b = Bilan {
            param: "page".into(),
            pages: true,
            total: 0,
            pas: vec![pas_ok("1", &v)],
            fin: Fin { code: 0, raison: String::new(), partiel: false, avertir: false },
            elements: vec![],
            liste: None,
        };
        let (csv, n) = b.csv("commandes.*:{nom,montant,note}").expect("csv");
        assert_eq!(n, 2);
        assert_eq!(csv, "page;nom;montant;note\r\n1;\"Dupont; fils\";12,5;\r\n1;'=SOMME(A1);-3;\"dit \"\"oui\"\"\nensuite\"\r\n");
        // (les clés d'un objet JSON sont lues dans l'ordre alphabétique)
        let (csv, _) = b.csv("commandes").expect("colonnes du premier élément");
        assert!(csv.starts_with("page;id;montant;nom;note;payee;ref;token\r\n"), "{csv}");
        assert!(b.csv("absent.*:{a}").expect_err("absent").contains("possibles"));
        assert!(b.csv("commandes.*:{a,}").is_err());
    }
}
