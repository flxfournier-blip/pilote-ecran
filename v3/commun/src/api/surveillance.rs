//! Les surveillances : un appel gardé relancé à intervalle, une condition jugée, une notification sans valeur (lot L5).
//!
//! `ecran api surveiller NOM --toutes 1h [--quand 'evenements.0.code == LIV'] [--etiquette colis]` pose une
//! surveillance sur l'appel gardé NOM (une par appel) ; une minuterie unique (`systemd/pilote-ecran-surveillances.*`,
//! posée à la bascule, jamais par l'outil) lance `ecran api surveillances --tour` toutes les 15 min, qui relance les
//! surveillances DUES, une à une, comme une relance tapée (réservation, STOP, politesse, verdict, journal). Ce qui est
//! d'ici, commun à Linux et Windows :
//! - le stockage : `R/surveillances.json` et `R/releves/NOM.json` (le dernier relevé CONFORME, partagé avec
//!   `relancer --comparer`), privés (0600, dossiers 0700), écrits d'un coup ;
//! - les options (rythme, heures, jours, étiquette), le langage de `--quand` ([`analyser_quand`], [`evaluer`]) ;
//! - le calendrier ([`due`], [`prochaine`]) sur une horloge DONNÉE par la plateforme (rien n'est lu ici) ;
//! - l'issue d'une relance ([`classer`]) et la table des transitions ([`appliquer`]) : une notification à la
//!   TRANSITION seulement, jamais de rafale, 20 par jour au plus, de 8 h à 21 h (gardées jusqu'au matin sinon) ;
//! - le tour lui-même ([`tour`]) et la référence de `surveiller` ([`prendre_reference`]), sur les [`Moyens`] de la
//!   plateforme (relancer, refermer l'onglet ouvert, notifier, journaliser).
//!
//! Garde-fous (décisions du 03/12/2026) : une LECTURE sûre seulement, jamais `--ecrire` ; jamais un site à relancer à
//! la main (les banques, `ECRAN_API_SITES_MANUELS`) — jugé à la pose ET avant chaque relance ([`juger_lecture`],
//! sur l'appel gardé relu et la liste du poste ; sinon la surveillance est suspendue) ; 15 min au moins entre deux
//! relances, et jamais avant la fin d'une pause de la politesse ; un tour REPORTÉ si l'écran
//! est réservé par un autre agent, si Félix est actif (l'écran n'est pas « calme »), ou si une capture est en cours ;
//! GELÉ sous STOP ; JAMAIS de navigateur lancé (fermé : « navigateur fermé », une notification par jour au plus) ;
//! l'onglet qu'une relance a ouvert est refermé. AUCUNE VALEUR dans une notification, le journal ou un message : des
//! noms d'appels, des chemins, des issues. Le titre d'une notification est l'étiquette choisie (« Surveillance
//! colis »), sinon un numéro (« Surveillance 3 ») : jamais le nom d'un site que Félix n'a pas choisi.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::comparer::{self, Contenu};
use super::politesse::{secondes_civiles, Horloge};
use super::{chemin, court, Garde};
use crate::{Code, Enveloppe};

/// Le fichier des surveillances, dans le dossier des captures.
pub const FICHIER: &str = "surveillances.json";
/// Le verrou d'un tour (un seul à la fois).
pub const VERROU: &str = "surveillances.lock";
/// Le dossier des relevés (`releves/NOM.json`).
pub const RELEVES: &str = "releves";
/// Les notifications d'un banc ou d'un dossier d'essai (jamais envoyées), dans le dossier d'état.
pub const NOTIFICATIONS: &str = "notifications.ndjson";
/// 15 min au moins entre deux relances.
pub const RYTHME_MIN: u32 = 15;
/// Une semaine au plus.
pub const RYTHME_MAX: u32 = 7 * 24 * 60;
/// Le corps gardé dans un relevé, au plus (au-delà : son empreinte).
pub const CORPS_MAX: usize = 2 * 1024 * 1024;
/// Notifications par jour, toutes surveillances confondues.
pub const NOTIFS_JOUR: u32 = 20;
/// Essais d'envoi d'une notification, au plus (un par tour : trois heures de tours) ; ensuite elle est abandonnée,
/// comptée et journalisée.
pub const ESSAIS_NOTIF: u32 = 12;
/// Les heures où une notification part (de 8 h à 21 h) ; hors de là, elle attend le matin.
pub const HEURES_NOTIF: (u32, u32) = (8, 21);
/// Échecs de suite (site en panne, réseau) avant la suspension.
pub const ECHECS_MAX: u32 = 3;
/// L'écart entre les deux relances de référence de `surveiller` (les chemins qui changent entre elles sont volatils).
pub const ECART_REFERENCE: Duration = Duration::from_secs(5);
/// La période de la minuterie : au-delà de deux périodes sans tour, `surveillances` le signale (⚠).
pub const PERIODE_TOUR_S: f64 = 900.0;
/// « du nouveau » sur les MÊMES chemins changés (rien d'ajouté, rien de retiré), aux valeurs à l'allure d'un instant,
/// avant de les tenir pour volatils : un champ qui bouge tout seul, plus lentement que [`ECART_REFERENCE`] (une heure
/// à la minute, « il y a 3 h »).
pub const MEMES_CHANGEMENTS_MAX: u32 = 3;
/// … comptés sur ce nombre de relances au plus depuis le premier (des relances calmes entre deux ne remettent pas le
/// compte à zéro : un champ à l'heure, relancé au quart d'heure, change une relance sur quatre).
pub const MEMES_FENETRE: u32 = 12;
/// « du nouveau » de suite, quels qu'ils soient, avant de couper cette notification jusqu'à une relance sans
/// changement (une page à jeton, une liste qui tourne : rien qui se range en chemins).
pub const NOUVEAUX_DE_SUITE_MAX: u32 = 5;
/// Termes d'une condition, au plus.
pub const TERMES_MAX: usize = 5;

/// Les textes des notifications (aucune valeur).
pub const TEXTE_NOUVEAU: &str = "du nouveau";
pub const TEXTE_CONDITION: &str = "condition remplie";
pub const TEXTE_VOLATILS: &str = "change à chaque relance : champs ignorés désormais";
pub const TEXTE_BAVARDE: &str = "change à chaque relance : « du nouveau » coupé (précise --champ, --volatil ou --quand)";
pub const TEXTE_RECONNECTER: &str = "à reconnecter";
pub const TEXTE_SITE: &str = "le site a changé : refais une capture";
pub const TEXTE_SUSPENDUE: &str = "suspendue après 3 échecs";
pub const TEXTE_NAVIGATEUR: &str = "navigateur de l'agent fermé";
/// Le navigateur du profil de la capture est fermé, un autre est ouvert (C36) : ni le nom du profil ni celui de l'appel.
pub const TEXTE_PROFIL: &str = "navigateur de son profil fermé";

/// L'usage des sous-verbes.
pub const USAGE: &str = "surveiller NOM (--toutes 15min|30min|1h|2h|6h|1j | --a 9h[,14h]) [--heures 8-20] \
     [--jours lun-ven] [--champ CHEMIN]… [--quand 'COND'] [--etiquette MOT] [--param K=V]… [--volatil CHEMIN]… | \
     surveiller NOM --pause|--reprendre|--arreter | surveillances [--tour] | connexion NOM";

// ---------------------------------------------------------------------------------------------------------------
// Les données.

/// Le rythme : toutes les N minutes, ou à heures fixes (`HH:MM`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Rythme {
    Toutes { toutes_min: u32 },
    A { a: Vec<String> },
}

impl Default for Rythme {
    fn default() -> Self {
        Rythme::Toutes { toutes_min: 60 }
    }
}

/// « 1 h », « 15 min », « 1 h 30 », « 1 j ».
fn duree_texte(min: u32) -> String {
    match (min / 1440, (min % 1440) / 60, min % 60) {
        (j, 0, 0) if j > 0 => format!("{j} j"),
        (0, 0, m) => format!("{m} min"),
        (0, h, 0) => format!("{h} h"),
        (0, h, m) => format!("{h} h {m:02}"),
        _ => format!("{min} min"),
    }
}

/// « 9 h », « 14 h 30 ».
fn heure_texte(hm: &str) -> String {
    let (h, m) = hm.split_once(':').unwrap_or((hm, "00"));
    let h = h.trim_start_matches('0');
    let h = if h.is_empty() { "0" } else { h };
    if m == "00" {
        format!("{h} h")
    } else {
        format!("{h} h {m}")
    }
}

impl Rythme {
    /// « toutes les 1 h », « à 9 h, 14 h 30 ».
    pub fn texte(&self) -> String {
        match self {
            Rythme::Toutes { toutes_min } => format!("toutes les {}", duree_texte(*toutes_min)),
            Rythme::A { a } => format!("à {}", a.iter().map(|x| heure_texte(x)).collect::<Vec<_>>().join(", ")),
        }
    }
}

/// L'état d'une surveillance (celui que `surveillances` montre).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Etat {
    /// Pas encore de relevé de référence.
    #[default]
    Attente,
    Calme,
    DuNouveau,
    ConditionRemplie,
    AReconnecter,
    SiteChange,
    /// Le site ne répond pas (panne, réseau) : 1 ou 2 échecs de suite.
    Injoignable,
    Suspendue,
    NavigateurFerme,
    /// Un navigateur d'agent est ouvert, mais aucun du profil de la capture (relecture finale du 04/12, C36).
    ProfilFerme,
    /// Anti-robot, limite ou pause de la politesse : la politesse décide quand reprendre.
    EnPause,
    /// À l'AFFICHAGE seulement ([`retenir`]), jamais écrit : l'état n'est pas dit à ce lecteur.
    Retenu,
}

impl Etat {
    pub fn texte(self) -> &'static str {
        match self {
            Etat::Attente => "référence à prendre",
            Etat::Calme => "calme",
            Etat::DuNouveau => "du nouveau",
            Etat::ConditionRemplie => "condition remplie",
            Etat::AReconnecter => "à reconnecter",
            Etat::SiteChange => "site changé",
            Etat::Injoignable => "injoignable",
            Etat::Suspendue => "suspendue",
            Etat::NavigateurFerme => "navigateur fermé",
            Etat::ProfilFerme => "navigateur de son profil fermé",
            Etat::EnPause => "en pause",
            Etat::Retenu => "état retenu (site de données personnelles : dit à Félix et à Charli seulement)",
        }
    }
}

/// Le suivi d'une surveillance.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Suivi {
    /// L'heure locale de la dernière relance (`AAAA-MM-JJTHH:MM:SS`).
    #[serde(default)]
    pub derniere: Option<String>,
    /// La prochaine relance (secondes depuis 1970).
    #[serde(default)]
    pub prochaine: f64,
    /// Avec `--a` : l'heure LOCALE que vise `prochaine` (`AAAA-MM-JJTHH:MM:SS`, aléa compris). Son instant est
    /// recalculé à chaque tour au décalage du moment ([`recaler`] : le changement d'heure). Vide : `prochaine` est un
    /// instant (un rythme `--toutes`, la fin d'une pause de la politesse, « au prochain tour »).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub creneau: String,
    /// L'issue de la dernière relance (`conforme`, `session_perdue`… ou `navigateur_ferme`).
    #[serde(default)]
    pub issue: String,
    #[serde(default)]
    pub etat: Etat,
    /// L'heure locale du dernier changement d'état.
    #[serde(default)]
    pub depuis: String,
    /// Échecs de suite (site en panne, réseau).
    #[serde(default)]
    pub echecs: u32,
    #[serde(default)]
    pub suspendue: bool,
    /// Mise en pause à la main (`surveiller NOM --pause`).
    #[serde(default)]
    pub pause: bool,
    /// Les notifications « une fois » déjà faites (`reconnecter`, `site`, `suspendue`) : remises à zéro au conforme.
    #[serde(default)]
    pub notifie: Vec<String>,
    /// La condition (`--quand`) était-elle vraie à la dernière relance conforme ?
    #[serde(default)]
    pub condition: bool,
    /// Les « du nouveau » de suite (remis à zéro par une relance sans changement) : à [`NOUVEAUX_DE_SUITE_MAX`], la
    /// notification « du nouveau » est coupée.
    #[serde(default, skip_serializing_if = "est_zero")]
    pub nouveaux_de_suite: u32,
    /// Les chemins changés (forme générale, des noms) de la dernière relance où RIEN d'autre n'a bougé, et combien de
    /// fois de suite les mêmes : à [`MEMES_CHANGEMENTS_MAX`], ils deviennent volatils.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memes_chemins: Vec<String>,
    #[serde(default, skip_serializing_if = "est_zero")]
    pub memes_fois: u32,
    /// Les relances faites depuis la première de ces fois ([`MEMES_FENETRE`]).
    #[serde(default, skip_serializing_if = "est_zero")]
    pub memes_depuis: u32,
}

/// Une surveillance.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Surveillance {
    /// Le nom de l'appel gardé.
    pub nom: String,
    /// Les paramètres de la relance (nom, valeur) — des données : jamais affichées, jamais au journal.
    #[serde(default)]
    pub params: Vec<(String, String)>,
    #[serde(default)]
    pub rythme: Rythme,
    /// `[8, 20]` : de 8 h 00 à 19 h 59 (avec `--toutes`).
    #[serde(default)]
    pub heures: Option<[u32; 2]>,
    /// 0 = lundi … 6 = dimanche ; vide : tous les jours.
    #[serde(default)]
    pub jours: Vec<u8>,
    /// Les extraits comparés ; vide : ceux gardés avec l'appel, sinon la réponse entière.
    #[serde(default)]
    pub champs: Vec<String>,
    #[serde(default)]
    pub quand: Option<String>,
    #[serde(default)]
    pub etiquette: Option<String>,
    /// Les chemins ignorés à la comparaison (forme générale : `evenements.*.vu_a`).
    #[serde(default)]
    pub volatils: Vec<String>,
    /// Ceux de `volatils` ajoutés D'OFFICE par un tour (un champ qui bougeait tout seul : [`suite_des_nouveaux`]) —
    /// `surveillances` les nomme, pour que Félix sache ce qui n'est plus dit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volatils_d_office: Vec<String>,
    /// Le numéro de la notification (« Surveillance 3 ») quand il n'y a pas d'étiquette.
    #[serde(default)]
    pub rang: u32,
    /// La capture et le numéro de l'appel gardé quand la référence a été prise (`garder --remplacer` les change :
    /// la référence est alors reprise).
    #[serde(default)]
    pub capture: String,
    #[serde(default)]
    pub numero: usize,
    #[serde(default)]
    pub cree: String,
    #[serde(default)]
    pub par: String,
    #[serde(default)]
    pub etat: Suivi,
}

impl Surveillance {
    /// Le titre de ses notifications : « Surveillance colis », sinon « Surveillance 3 ».
    pub fn titre(&self) -> String {
        match &self.etiquette {
            Some(e) => format!("Surveillance {e}"),
            None => format!("Surveillance {}", self.rang),
        }
    }

    /// « toutes les 1 h de 8 h à 20 h, du lundi au vendredi » (aucune valeur).
    pub fn calendrier(&self) -> String {
        let mut t = self.rythme.texte();
        if let Some([a, b]) = self.heures {
            t.push_str(&format!(" de {a} h à {b} h"));
        }
        if !self.jours.is_empty() {
            t.push_str(&format!(", {}", jours_texte(&self.jours)));
        }
        t
    }

    /// Ce que le dossier lisible dit d'elle (sans état ni valeur : il ne change qu'avec elle).
    pub fn description(&self) -> String {
        let mut t = self.calendrier();
        if self.quand.is_some() {
            t.push_str(" · notifiée quand sa condition devient vraie");
        } else {
            t.push_str(" · notifiée quand la réponse change");
        }
        t.push_str(&format!(" (« {} »)", self.titre()));
        t
    }

    /// Les NOMS des paramètres de la relance.
    pub fn noms(&self) -> Vec<String> {
        self.params.iter().map(|(k, _)| k.clone()).collect()
    }
}

/// Une notification à faire (en attente hors des heures, ou envoyée).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub titre: String,
    pub texte: String,
    /// L'heure locale où elle a été décidée.
    pub ts: String,
    /// La surveillance (pour le journal ; jamais envoyé).
    #[serde(default)]
    pub nom: String,
    /// Les envois ratés (ntfy muet) : elle reste en attente jusqu'à [`ESSAIS_NOTIF`].
    #[serde(default, skip_serializing_if = "est_zero")]
    pub essais: u32,
}

fn est_zero(n: &u32) -> bool {
    *n == 0
}

/// Les notifications envoyées un jour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Compte {
    #[serde(default)]
    pub jour: String,
    #[serde(default)]
    pub n: u32,
    /// Abandonnées ce jour-là après [`ESSAIS_NOTIF`] envois ratés (ce qui dépasse le plafond n'est plus écarté : il
    /// reste en attente).
    #[serde(default)]
    pub ecartees: u32,
}

/// `R/surveillances.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fichier {
    pub version: u32,
    /// L'heure locale du dernier tour, et son instant.
    #[serde(default)]
    pub dernier_tour: Option<String>,
    #[serde(default)]
    pub dernier_tour_epoch: Option<f64>,
    /// Ce qu'a fait le dernier tour (« rien de dû », « reporté : Félix actif », « 2 relancée(s) »…).
    #[serde(default)]
    pub dernier_tour_issue: String,
    #[serde(default)]
    pub surveillances: Vec<Surveillance>,
    #[serde(default)]
    pub en_attente: Vec<Notification>,
    #[serde(default)]
    pub envoyees: Compte,
    /// Le jour de la dernière notification « navigateur fermé » (une par jour au plus).
    #[serde(default)]
    pub navigateur_ferme_notifie: String,
}

impl Default for Fichier {
    fn default() -> Self {
        Fichier {
            version: 1,
            dernier_tour: None,
            dernier_tour_epoch: None,
            dernier_tour_issue: String::new(),
            surveillances: vec![],
            en_attente: vec![],
            envoyees: Compte::default(),
            navigateur_ferme_notifie: String::new(),
        }
    }
}

impl Fichier {
    /// La surveillance d'un appel (nom sans casse).
    pub fn trouver(&self, nom: &str) -> Option<&Surveillance> {
        self.surveillances.iter().find(|s| s.nom.eq_ignore_ascii_case(nom))
    }

    pub fn trouver_mut(&mut self, nom: &str) -> Option<&mut Surveillance> {
        self.surveillances.iter_mut().find(|s| s.nom.eq_ignore_ascii_case(nom))
    }

    /// Le prochain numéro libre.
    pub fn rang_libre(&self) -> u32 {
        self.surveillances.iter().map(|s| s.rang).max().unwrap_or(0) + 1
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le stockage.

/// Relit `R/surveillances.json` (absent : vide).
pub fn lire(racine: &Path) -> Result<Fichier, String> {
    match std::fs::read(racine.join(FICHIER)) {
        Ok(o) => serde_json::from_slice(&o).map_err(|e| format!("{} illisible ({e})", racine.join(FICHIER).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Fichier::default()),
        Err(e) => Err(format!("{} : {e}", racine.join(FICHIER).display())),
    }
}

/// Écrit `R/surveillances.json` (0600, d'un coup, dossier 0700) ; un échec ne laisse pas de fichier temporaire.
pub fn ecrire(racine: &Path, f: &Fichier) -> Result<(), String> {
    super::dossier_prive(racine)?;
    let texte = serde_json::to_vec_pretty(f).map_err(|e| e.to_string())?;
    let chemin = racine.join(FICHIER);
    super::ecrire_prive(&chemin, &texte).inspect_err(|_| {
        let _ = std::fs::remove_file(chemin.with_extension("tmp"));
    })
}

/// Le verrou des surveillances, tenu tant que la valeur vit.
pub struct Verrou(File);

/// Rendu EXPLICITEMENT, pas seulement par la fermeture du fichier : un verrou de fichier tient tant qu'un descripteur
/// de la même ouverture vit, et un processus lancé au même instant par un autre fil en garde une copie jusqu'à son
/// `exec` — le tour suivant du même processus lisait alors « un tour est déjà en cours » (relecture finale du 04/12).
impl Drop for Verrou {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Prend le verrou (`R/surveillances.lock`) : `Ok(None)` s'il est tenu au-delà de `attente` (un tour en cours).
pub fn verrouiller(racine: &Path, attente: Duration) -> Result<Option<Verrou>, String> {
    super::dossier_prive(racine)?;
    let chemin = racine.join(VERROU);
    // Un fichier vide, privé : le vider à l'ouverture ne gêne pas celui qui tient le verrou.
    let f = super::ouvrir_prive(&chemin).map_err(|e| format!("{} : {e}", chemin.display()))?;
    let fin = Instant::now() + attente;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(Verrou(f))),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < fin => std::thread::sleep(Duration::from_millis(100)),
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("{} : {e}", chemin.display())),
        }
    }
}

/// Le dernier relevé CONFORME d'un appel gardé (`R/releves/NOM.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Releve {
    /// L'heure locale de la relance.
    pub ts: String,
    pub verdict: String,
    #[serde(rename = "type", default)]
    pub type_: String,
    /// Le corps de la réponse (2 Mo au plus) ; au-delà, ou pour un fichier : son empreinte seulement.
    #[serde(default)]
    pub corps: Option<String>,
    #[serde(default)]
    pub empreinte: Option<u64>,
    /// Les chemins ignorés à la comparaison.
    #[serde(default)]
    pub volatils: Vec<String>,
    /// La capture et le numéro de l'appel gardé relancé.
    #[serde(default)]
    pub capture: String,
    #[serde(default)]
    pub numero: usize,
}

impl Releve {
    /// Le relevé d'une réponse (les `donnees` du service : `corps`, `type`, `base64`, `tronque`, `capture`, `numero`).
    pub fn depuis(donnees: &Value, ts: &str, volatils: &[String]) -> Releve {
        let corps = donnees["corps"].as_str().unwrap_or("");
        let fichier = donnees["base64"].as_bool() == Some(true) || donnees["tronque"].as_bool() == Some(true);
        let (corps, empreinte) = if fichier || corps.len() > CORPS_MAX {
            (None, Some(comparer::empreinte(corps)))
        } else {
            (Some(corps.to_string()), None)
        };
        Releve {
            ts: ts.to_string(),
            verdict: donnees["verdict"].as_str().unwrap_or("conforme").to_string(),
            type_: donnees["type"].as_str().unwrap_or("").to_string(),
            corps,
            empreinte,
            volatils: volatils.to_vec(),
            capture: donnees["capture"].as_str().unwrap_or("").to_string(),
            numero: donnees["numero"].as_u64().unwrap_or(0) as usize,
        }
    }

    /// Le contenu à comparer.
    pub fn contenu(&self) -> Contenu {
        match (&self.corps, self.empreinte) {
            (Some(c), _) => Contenu::depuis(c, false, false),
            (None, Some(e)) => Contenu::Empreinte(e),
            (None, None) => Contenu::Empreinte(0),
        }
    }
}

/// Le fichier du relevé d'un appel gardé (nom sans casse, jamais un chemin).
fn chemin_releve(racine: &Path, nom: &str) -> Result<PathBuf, String> {
    if !super::nom_valide(nom) {
        return Err(format!("nom d'appel « {} » : {}", court(nom, 40), super::NOM_ILLISIBLE));
    }
    Ok(racine.join(RELEVES).join(format!("{}.json", nom.to_ascii_lowercase())))
}

pub fn lire_releve(racine: &Path, nom: &str) -> Option<Releve> {
    let o = std::fs::read(chemin_releve(racine, nom).ok()?).ok()?;
    serde_json::from_slice(&o).ok()
}

/// Écrit le relevé (0600, d'un coup ; dossiers 0700).
pub fn ecrire_releve(racine: &Path, nom: &str, r: &Releve) -> Result<PathBuf, String> {
    let chemin = chemin_releve(racine, nom)?;
    super::dossier_prive(racine)?;
    super::dossier_prive(&racine.join(RELEVES))?;
    let texte = serde_json::to_vec(r).map_err(|e| e.to_string())?;
    super::ecrire_prive(&chemin, &texte).inspect_err(|_| {
        let _ = std::fs::remove_file(chemin.with_extension("tmp"));
    })?;
    Ok(chemin)
}

/// Efface le relevé ; vrai s'il y en avait un.
pub fn effacer_releve(racine: &Path, nom: &str) -> bool {
    chemin_releve(racine, nom).is_ok_and(|c| std::fs::remove_file(c).is_ok())
}

// ---------------------------------------------------------------------------------------------------------------
// Les options.

/// `--toutes 15min|30min|1h|2h|6h|1j` (et tout `Nmin`, `Nh`, `Nj` de 15 min à 7 j) → minutes.
pub fn lire_toutes(v: &str) -> Result<u32, String> {
    let s = v.trim().to_lowercase().replace(' ', "");
    let refus = || format!("--toutes : 15min, 30min, 1h, 2h, 6h ou 1j ({RYTHME_MIN} min au moins), pas « {} »", court(v, 20));
    let fin = s.find(|c: char| !c.is_ascii_digit()).ok_or_else(refus)?;
    let n: u32 = s[..fin].parse().map_err(|_| refus())?;
    let min = match &s[fin..] {
        "min" | "m" | "mn" => n,
        "h" => n.saturating_mul(60),
        "j" | "jour" | "jours" | "d" => n.saturating_mul(1440),
        _ => return Err(refus()),
    };
    if min < RYTHME_MIN {
        return Err(format!("--toutes : {RYTHME_MIN} min au moins entre deux relances (la politesse envers le site)"));
    }
    if min > RYTHME_MAX {
        return Err("--toutes : une semaine au plus".into());
    }
    Ok(min)
}

/// Une heure (`9h`, `9h30`, `09:00`, `14h`) → `HH:MM`.
fn lire_heure(v: &str) -> Option<String> {
    let s = v.trim().to_lowercase();
    let (h, m) = s.split_once(['h', ':']).unwrap_or((s.as_str(), ""));
    let h: u32 = h.parse().ok()?;
    let m: u32 = if m.is_empty() { 0 } else { m.parse().ok()? };
    (h < 24 && m < 60).then(|| format!("{h:02}:{m:02}"))
}

/// `--a 9h[,14h]` → les heures (`HH:MM`), triées, 6 au plus.
pub fn lire_a(v: &str) -> Result<Vec<String>, String> {
    let mut a: Vec<String> = vec![];
    for x in v.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        let h = lire_heure(x).ok_or_else(|| format!("--a : des heures (9h, 14h30, 18:00), pas « {} »", court(x, 12)))?;
        if !a.contains(&h) {
            a.push(h);
        }
    }
    if a.is_empty() {
        return Err("--a attend une heure (9h, 14h30…)".into());
    }
    if a.len() > 6 {
        return Err("--a : 6 heures au plus".into());
    }
    a.sort();
    Ok(a)
}

/// `--heures 8-20` → `[8, 20]` (de 8 h 00 à 19 h 59).
pub fn lire_heures(v: &str) -> Result<[u32; 2], String> {
    let refus = || format!("--heures : DÉBUT-FIN en heures (8-20 : de 8 h à 19 h 59), pas « {} »", court(v, 12));
    let (a, b) = v.trim().split_once('-').ok_or_else(refus)?;
    let lire = |x: &str| x.trim().trim_end_matches(['h', 'H']).parse::<u32>().map_err(|_| refus());
    let (a, b) = (lire(a)?, lire(b)?);
    if a >= b || b > 24 {
        return Err(refus());
    }
    Ok([a, b])
}

const JOURS: [&str; 7] = ["lun", "mar", "mer", "jeu", "ven", "sam", "dim"];

fn jour(v: &str) -> Option<u8> {
    let v = v.trim().to_lowercase();
    let court: String = v.chars().take(3).collect();
    JOURS.iter().position(|j| *j == court).map(|i| i as u8)
}

/// `--jours lun-ven`, `lun,mer,ven`, `sam-dim` → 0 = lundi … 6 = dimanche.
pub fn lire_jours(v: &str) -> Result<Vec<u8>, String> {
    let refus = || format!("--jours : lun-ven, sam-dim ou lun,mer,ven, pas « {} »", court(v, 20));
    let mut j: Vec<u8> = vec![];
    for x in v.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        match x.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (jour(a).ok_or_else(refus)?, jour(b).ok_or_else(refus)?);
                let mut i = a;
                loop {
                    j.push(i);
                    if i == b {
                        break;
                    }
                    i = (i + 1) % 7;
                }
            }
            None => j.push(jour(x).ok_or_else(refus)?),
        }
    }
    j.sort();
    j.dedup();
    if j.is_empty() {
        return Err(refus());
    }
    Ok(if j.len() == 7 { vec![] } else { j })
}

fn jours_texte(j: &[u8]) -> String {
    if j == [0, 1, 2, 3, 4] {
        return "du lundi au vendredi".into();
    }
    if j == [5, 6] {
        return "le week-end".into();
    }
    j.iter().filter_map(|i| JOURS.get(*i as usize)).copied().collect::<Vec<_>>().join(", ")
}

/// Une étiquette : `[a-z0-9-]{1,20}` (elle seule, avec un numéro, va dans le titre d'une notification).
pub fn etiquette_valide(e: &str) -> bool {
    (1..=20).contains(&e.len()) && e.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

// ---------------------------------------------------------------------------------------------------------------
// La ligne : `surveiller`, `surveillances`, `connexion`.

/// Les options propres aux sous-verbes de ce lot (les communes — `--champ`, `--param`, `--reprendre`, `--json` — sont
/// lues par la plateforme).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub toutes: Option<String>,
    pub a: Option<String>,
    pub heures: Option<String>,
    pub jours: Option<String>,
    pub quand: Option<String>,
    pub etiquette: Option<String>,
    pub volatils: Vec<String>,
    pub pause: bool,
    pub arreter: bool,
    /// `surveillances --tour`.
    pub tour: bool,
}

/// Les options communes données sur la ligne (lues par la plateforme), pour juger ce qui va avec quoi.
#[derive(Clone, Debug, Default)]
pub struct Communes<'a> {
    pub champs: &'a [String],
    pub parametres: &'a [String],
    pub reprendre: bool,
    pub ecrire: bool,
    /// Une autre option commune donnée (`--brut`, `--csv`…), refusée.
    pub autre: Option<&'static str>,
}

/// Le reste d'une ligne `api surveiller|surveillances|connexion …` (mots et options que la plateforme ne lit pas) :
/// le nom, et les options. `Err` : le message d'usage, sans jamais citer une valeur de paramètre.
pub fn lire_ligne(quoi: &str, reste: &[String], c: &Communes) -> Result<(Option<String>, Options), String> {
    let mut o = Options::default();
    let mut mots: Vec<&String> = vec![];
    let mut i = 0;
    let valeur = |i: usize, opt: &str| -> Result<String, String> {
        match reste.get(i + 1) {
            Some(v) if !v.starts_with("--") => Ok(v.clone()),
            _ => Err(format!("{opt} attend une valeur")),
        }
    };
    let une_fois = |place: &mut Option<String>, v: String, opt: &str| {
        if place.is_some() {
            return Err(format!("{opt} : une seule fois"));
        }
        *place = Some(v);
        Ok(())
    };
    while i < reste.len() {
        let x = reste[i].as_str();
        match (quoi, x) {
            ("surveiller", "--toutes") => une_fois(&mut o.toutes, valeur(i, x)?, x)?,
            ("surveiller", "--a") => une_fois(&mut o.a, valeur(i, x)?, x)?,
            ("surveiller", "--heures") => une_fois(&mut o.heures, valeur(i, x)?, x)?,
            ("surveiller", "--jours") => une_fois(&mut o.jours, valeur(i, x)?, x)?,
            ("surveiller", "--quand") => une_fois(&mut o.quand, valeur(i, x)?, x)?,
            ("surveiller", "--etiquette") => une_fois(&mut o.etiquette, valeur(i, x)?, x)?,
            ("surveiller", "--volatil") => {
                if o.volatils.len() == 10 {
                    return Err("--volatil : 10 au plus".into());
                }
                o.volatils.push(valeur(i, x)?);
            }
            ("surveiller", "--pause") => {
                o.pause = true;
                i += 1;
                continue;
            }
            ("surveiller", "--arreter" | "--arrêter") => {
                o.arreter = true;
                i += 1;
                continue;
            }
            ("surveillances", "--tour") => {
                o.tour = true;
                i += 1;
                continue;
            }
            (_, x) if x.starts_with("--") => return Err(format!("option non reconnue pour api : {x}")),
            _ => {
                mots.push(&reste[i]);
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    if let Some(x) = c.autre {
        return Err(format!("{x} ne va pas avec `api {quoi}`"));
    }
    let nom = |m: &[&String]| -> Result<String, String> {
        match m {
            [n] if super::nom_valide(n) => Ok(n.to_string()),
            [_] => Err(format!("api {quoi} NOM : {}", super::NOM_ILLISIBLE)),
            _ => Err(format!("api {quoi} NOM : un seul nom, celui de l'appel gardé (`ecran api liste`)")),
        }
    };
    let refuser_communes = |permis_champs: bool| -> Result<(), String> {
        if c.ecrire {
            return Err(format!("--ecrire ne va jamais avec `api {quoi}` : une surveillance ne fait que des lectures, jamais d'écriture automatique"));
        }
        if !permis_champs && (!c.champs.is_empty() || !c.parametres.is_empty()) {
            return Err(format!("--champ et --param ne vont pas avec `api {quoi}`{}", if quoi == "surveiller" { " --pause|--reprendre|--arreter" } else { "" }));
        }
        Ok(())
    };
    match quoi {
        "surveiller" => {
            let n = nom(&mots)?;
            let gestes = [o.pause, c.reprendre, o.arreter].iter().filter(|x| **x).count();
            if gestes > 1 {
                return Err("api surveiller NOM : --pause, --reprendre ou --arreter, un seul".into());
            }
            if gestes == 1 {
                refuser_communes(false)?;
                let autres = o.toutes.is_some()
                    || o.a.is_some()
                    || o.heures.is_some()
                    || o.jours.is_some()
                    || o.quand.is_some()
                    || o.etiquette.is_some()
                    || !o.volatils.is_empty();
                if autres {
                    return Err("api surveiller NOM --pause|--reprendre|--arreter : aucune autre option".into());
                }
                return Ok((Some(n), o));
            }
            refuser_communes(true)?;
            juger_creation(&o, c)?;
            Ok((Some(n), o))
        }
        "surveillances" => {
            refuser_communes(false)?;
            if c.reprendre {
                return Err("--reprendre va avec `api surveiller NOM`".into());
            }
            if !mots.is_empty() {
                return Err("api surveillances [--tour] : aucun argument (`ecran api surveiller NOM …` pour en poser une)".into());
            }
            Ok((None, o))
        }
        "connexion" => {
            refuser_communes(false)?;
            if c.reprendre {
                return Err("--reprendre va avec `api surveiller NOM`".into());
            }
            Ok((Some(nom(&mots)?), o))
        }
        _ => Err(format!("api {quoi} : sous-verbe inconnu des surveillances")),
    }
}

/// Une surveillance à poser : un rythme (un seul), des options bien formées. Rien ne part.
fn juger_creation(o: &Options, c: &Communes) -> Result<(), String> {
    match (&o.toutes, &o.a) {
        (Some(t), None) => {
            lire_toutes(t)?;
        }
        (None, Some(a)) => {
            lire_a(a)?;
            if o.heures.is_some() {
                return Err("--heures va avec --toutes (avec --a, les heures sont déjà dites)".into());
            }
        }
        (Some(_), Some(_)) => return Err("--toutes ou --a, pas les deux".into()),
        (None, None) => return Err(format!("api surveiller NOM : le rythme manque (--toutes 1h, ou --a 9h,14h) — usage : ecran api {USAGE}")),
    }
    if let Some(h) = &o.heures {
        lire_heures(h)?;
    }
    if let Some(j) = &o.jours {
        lire_jours(j)?;
    }
    if let Some(e) = &o.etiquette {
        if !etiquette_valide(e) {
            return Err("--etiquette : un mot de 1 à 20 caractères, a-z, 0-9 et - (il va dans le titre de la notification)".into());
        }
    }
    if let Some(q) = &o.quand {
        analyser_quand(q)?;
    }
    if c.champs.iter().any(String::is_empty) {
        return Err("--champ '' ne va pas avec surveiller (sans --champ : la réponse entière)".into());
    }
    chemin::lire_champs(c.champs)?;
    for v in &o.volatils {
        comparer::volatil_valide(v)?;
    }
    super::lire_parametres(c.parametres)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Le langage de `--quand`.

/// Un opérateur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Egal,
    Different,
    Inf,
    Sup,
    InfEgal,
    SupEgal,
    Contient,
    Existe,
    Absent,
}

/// Une valeur de condition.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Nombre(f64),
    Bool(bool),
    Null,
    Texte(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Terme {
    /// Le chemin tel qu'écrit (un nom, pour les avis).
    ecrit: String,
    chemin: chemin::Chemin,
    op: Op,
    valeur: Option<Val>,
}

/// Une condition : des termes liés par « et » (tous vrais).
#[derive(Clone, Debug, PartialEq)]
pub struct Quand {
    termes: Vec<Terme>,
}

/// Un mot de la condition : son texte, et s'il était entre apostrophes.
fn mots_quand(s: &str) -> Result<Vec<(String, bool)>, String> {
    let mut v = vec![];
    let mut it = s.chars().peekable();
    while let Some(&c) = it.peek() {
        if c.is_whitespace() {
            it.next();
            continue;
        }
        if c == '\'' {
            it.next();
            let mut t = String::new();
            loop {
                match it.next() {
                    Some('\'') => break,
                    Some(x) => t.push(x),
                    None => return Err("--quand : apostrophe non fermée".into()),
                }
            }
            v.push((t, true));
            continue;
        }
        let mut t = String::new();
        while let Some(&x) = it.peek() {
            if x.is_whitespace() {
                break;
            }
            t.push(x);
            it.next();
        }
        v.push((t, false));
    }
    Ok(v)
}

fn lire_op(m: &str) -> Option<Op> {
    Some(match m.to_lowercase().as_str() {
        "==" | "=" => Op::Egal,
        "!=" => Op::Different,
        "<" => Op::Inf,
        ">" => Op::Sup,
        "<=" => Op::InfEgal,
        ">=" => Op::SupEgal,
        "contient" => Op::Contient,
        "existe" => Op::Existe,
        "absent" => Op::Absent,
        _ => return None,
    })
}

/// Un nombre écrit à la française ou non (`12,50`, `12.5`, `1 234,56`).
fn nombre(s: &str) -> Option<f64> {
    let t: String = s.trim().chars().filter(|c| !c.is_whitespace() && *c != '\u{a0}' && *c != '\u{202f}').collect();
    if t.is_empty() || !t.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    t.replace(',', ".").parse::<f64>().ok().filter(|x| x.is_finite())
}

fn lire_val(mots: &[(String, bool)]) -> Val {
    if let [(t, true)] = mots {
        return Val::Texte(t.clone());
    }
    let t = mots.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>().join(" ");
    match t.to_lowercase().as_str() {
        "vrai" | "true" => return Val::Bool(true),
        "faux" | "false" => return Val::Bool(false),
        "null" | "nul" => return Val::Null,
        _ => {}
    }
    match nombre(&t) {
        Some(n) => Val::Nombre(n),
        None => Val::Texte(t),
    }
}

/// `--quand 'evenements.0.code == LIV et montant >= 10,5'` : `TERME (et TERME){0,4}` ; TERME : `CHEMIN OP VALEUR`,
/// `CHEMIN existe`, `CHEMIN absent` ; OP : `==`, `!=`, `<`, `>`, `<=`, `>=`, `contient` ; VALEUR : un nombre
/// (virgule ou point), `vrai`, `faux`, `null`, un texte nu ou entre apostrophes. Ni `ou`, ni parenthèses. Les messages
/// citent des chemins et des opérateurs, jamais une valeur.
pub fn analyser_quand(s: &str) -> Result<Quand, String> {
    let mots = mots_quand(s)?;
    let mut groupes: Vec<Vec<(String, bool)>> = vec![vec![]];
    for m in mots {
        if !m.1 && m.0.eq_ignore_ascii_case("et") {
            groupes.push(vec![]);
        } else if !m.1 && m.0.eq_ignore_ascii_case("ou") {
            return Err("--quand : pas de « ou » (des termes liés par « et » seulement)".into());
        } else {
            groupes.last_mut().expect("un groupe").push(m);
        }
    }
    if groupes.len() > TERMES_MAX {
        return Err(format!("--quand : {TERMES_MAX} termes au plus"));
    }
    let mut termes = vec![];
    for (i, g) in groupes.iter().enumerate() {
        let n = i + 1;
        let Some(((c, guillemets), reste)) = g.split_first() else {
            return Err(format!("--quand : terme {n} vide (un « et » de trop ?)"));
        };
        if *guillemets || c.starts_with('(') || c.ends_with(')') {
            return Err(format!("--quand : terme {n} : un chemin d'abord (pas de parenthèses)"));
        }
        if c.contains('{') {
            return Err(format!("--quand : terme {n} : pas d'accolades (un chemin à la fois)"));
        }
        let chemin = chemin::analyser(c).map_err(|m| format!("--quand : terme {n} : {m}"))?;
        let Some(((o, og), valeur)) = reste.split_first() else {
            return Err(format!("--quand : terme {n} ({c}) : un opérateur manque (==, !=, <, >, <=, >=, contient, existe, absent)"));
        };
        let op = (!og).then(|| lire_op(o)).flatten().ok_or_else(|| {
            format!("--quand : terme {n} ({c}) : opérateur inconnu (==, !=, <, >, <=, >=, contient, existe, absent)")
        })?;
        let valeur = match op {
            Op::Existe | Op::Absent if !valeur.is_empty() => {
                return Err(format!("--quand : terme {n} ({c}) : rien après existe ou absent"));
            }
            Op::Existe | Op::Absent => None,
            _ if valeur.is_empty() => return Err(format!("--quand : terme {n} ({c}) : la valeur manque")),
            _ => Some(lire_val(valeur)),
        };
        if matches!(op, Op::Inf | Op::Sup | Op::InfEgal | Op::SupEgal) && matches!(valeur, Some(Val::Bool(_) | Val::Null)) {
            return Err(format!("--quand : terme {n} ({c}) : <, >, <= et >= comparent des nombres ou des textes"));
        }
        termes.push(Terme { ecrit: c.clone(), chemin, op, valeur });
    }
    Ok(Quand { termes })
}

/// Minuscules, sans accents, espaces du bord retirés : `==` et `contient` les ignorent.
fn normaliser(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ÿ' => 'y',
            'ñ' => 'n',
            x => x,
        })
        .collect()
}

fn nombre_de(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => nombre(s),
        _ => None,
    }
}

/// Un nombre écrit avec sa devise ou son unité, comme un site l'affiche : `42,10 €`, `42,10 EUR`, `1 234,56 €`,
/// `65 %`, `12 unités`, `€ 42,10`. L'unité : UN mot sans chiffre, de 10 caractères au plus (`12 rue du Banc`, une
/// date, `10h30` ne sont pas des nombres).
fn nombre_avec_unite(s: &str) -> Option<f64> {
    let t = s.trim().trim_start_matches(['€', '$', '£']);
    let fin = t.find(|c: char| !(c.is_ascii_digit() || c.is_whitespace() || matches!(c, ',' | '.' | '-' | '+'))).unwrap_or(t.len());
    let (n, unite) = (&t[..fin], t[fin..].trim());
    if unite.chars().count() > 10 || unite.chars().any(|c| c.is_whitespace() || c.is_ascii_digit()) {
        return None;
    }
    nombre(n)
}

/// Le nombre d'une valeur pour `<`, `>`, `<=`, `>=` : un nombre, ou un texte qui en porte un, unité comprise
/// (relecture finale du 04/12, C26). `==` et `!=` restent stricts ([`nombre_de`]).
fn mesure_de(v: &Value) -> Option<f64> {
    nombre_de(v).or_else(|| v.as_str().and_then(nombre_avec_unite))
}

fn texte_de(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        autre => autre.to_string(),
    }
}

fn egal(v: &Value, x: &Val) -> bool {
    match x {
        Val::Null => v.is_null(),
        Val::Bool(b) => v.as_bool() == Some(*b) || v.as_str().is_some_and(|s| normaliser(s) == if *b { "vrai" } else { "faux" }),
        Val::Nombre(n) => nombre_de(v).is_some_and(|y| (y - n).abs() < 1e-9),
        Val::Texte(t) => !v.is_null() && !v.is_object() && !v.is_array() && normaliser(&texte_de(v)) == normaliser(t),
    }
}

fn satisfait(v: &Value, op: Op, x: &Val) -> bool {
    match op {
        Op::Egal => egal(v, x),
        // Un `null` (et, sous `*`, un élément sans la clé) est ABSENT, comme pour `existe` : jamais « différent ».
        Op::Different => !v.is_null() && !egal(v, x),
        Op::Contient => {
            let cherche = match x {
                Val::Texte(t) => normaliser(t),
                Val::Nombre(n) => n.to_string(),
                Val::Bool(b) => b.to_string(),
                Val::Null => return false,
            };
            match v {
                Value::Array(a) => a.iter().any(|e| egal(e, x) || normaliser(&texte_de(e)).contains(&cherche)),
                Value::Null | Value::Object(_) => false,
                _ => normaliser(&texte_de(v)).contains(&cherche),
            }
        }
        Op::Inf | Op::Sup | Op::InfEgal | Op::SupEgal => {
            // La valeur attendue peut porter son unité aussi (`solde < 50 €`) ; une date reste un texte.
            let ordre = match (x, mesure_de(v)) {
                (Val::Nombre(n), Some(y)) => y.partial_cmp(n),
                (Val::Texte(t), Some(y)) if nombre_avec_unite(t).is_some() => y.partial_cmp(&nombre_avec_unite(t).unwrap_or(y)),
                (Val::Texte(t), _) if v.is_string() => Some(normaliser(&texte_de(v)).cmp(&normaliser(t))),
                _ => None,
            };
            let Some(o) = ordre else { return false };
            match op {
                Op::Inf => o.is_lt(),
                Op::Sup => o.is_gt(),
                Op::InfEgal => o.is_le(),
                _ => o.is_ge(),
            }
        }
        Op::Existe | Op::Absent => false,
    }
}

/// La condition est-elle vraie sur la réponse `v` ? Sous un `*`, un terme est vrai si UN élément l'est ; un chemin
/// absent rend faux tout terme sauf `absent` — un `null` aussi, sauf `absent` et `== null` (relecture finale du 04/12,
/// C45 : `!=` était vrai sur un `null` et, sous `*`, sur un élément sans la clé).
pub fn evaluer(q: &Quand, v: &Value) -> bool {
    q.termes.iter().all(|t| {
        let valeurs = chemin::extraire(v, &t.chemin).unwrap_or_default();
        let existe = valeurs.iter().any(|x| !x.is_null());
        match (t.op, &t.valeur) {
            (Op::Existe, _) => existe,
            (Op::Absent, _) => !existe,
            (op, Some(x)) => valeurs.iter().any(|e| satisfait(e, op, x)),
            (_, None) => false,
        }
    })
}

fn attend_un_nombre(x: Option<&Val>) -> bool {
    match x {
        Some(Val::Nombre(_)) => true,
        Some(Val::Texte(t)) => nombre_avec_unite(t).is_some(),
        _ => false,
    }
}

/// Ce que la pose dit d'une condition qui ne peut pas être jugée sur la réponse de référence `v` (relecture finale du
/// 04/12, C26 : `surveiller … --quand 'solde < 50'` était posée sans un mot sur une réponse où `solde` n'est pas un
/// nombre, ou n'existe pas, et ne notifiait jamais) : le rang et le chemin du terme, jamais une valeur. Un avis, pas
/// un refus — un chemin absent est légitime (une liste encore vide).
pub fn avis_quand(q: &Quand, v: &Value) -> Vec<String> {
    let mut avis = vec![];
    for (i, t) in q.termes.iter().enumerate() {
        let valeurs: Vec<Value> = chemin::extraire(v, &t.chemin).unwrap_or_default().into_iter().filter(|x| !x.is_null()).collect();
        let ordre = matches!(t.op, Op::Inf | Op::Sup | Op::InfEgal | Op::SupEgal);
        let quoi = if t.op == Op::Absent {
            continue;
        } else if valeurs.is_empty() {
            "chemin absent de la réponse de référence (une faute de frappe ? sinon le terme attend qu'il apparaisse)"
        } else if ordre && attend_un_nombre(t.valeur.as_ref()) && !valeurs.iter().any(|x| mesure_de(x).is_some()) {
            "pas un nombre dans la réponse de référence : le terme ne sera pas vrai tant que ce n'en est pas un"
        } else {
            continue;
        };
        avis.push(format!("⚠ terme {} ({}) : {quoi}", i + 1, court(&t.ecrit, 60)));
    }
    avis
}

// ---------------------------------------------------------------------------------------------------------------
// Le calendrier (l'horloge vient de la plateforme).

/// Le jour de la semaine d'une heure locale `AAAA-MM-JJ…` (0 = lundi).
fn jour_semaine(local: &str) -> Option<u8> {
    let s = secondes_civiles(&format!("{}T00:00:00", local.get(..10)?))?;
    Some(((s.div_euclid(86_400) + 3).rem_euclid(7)) as u8)
}

/// L'heure d'une heure locale.
fn heure(local: &str) -> Option<u32> {
    local.get(11..13)?.parse().ok()
}

/// Les heures et les jours permettent-ils une relance à cette heure locale ?
pub fn permis(s: &Surveillance, local: &str) -> bool {
    let jour_ok = s.jours.is_empty() || jour_semaine(local).is_some_and(|j| s.jours.contains(&j));
    let heure_ok = match (s.heures, heure(local)) {
        (Some([a, b]), Some(h)) => (a..b).contains(&h),
        (Some(_), None) => false,
        (None, _) => true,
    };
    jour_ok && heure_ok
}

/// Due : son heure est passée, ni en pause ni suspendue, dans les heures et les jours permis.
pub fn due(s: &Surveillance, h: &Horloge) -> bool {
    !s.etat.pause && !s.etat.suspendue && s.etat.prochaine <= h.epoch && permis(s, &h.local)
}

/// L'instant d'une heure locale `AAAA-MM-JJTHH:MM:SS`, au décalage de l'horloge.
fn instant_local(h: &Horloge, local: &str) -> Option<f64> {
    Some(h.epoch + (secondes_civiles(local)? - secondes_civiles(&h.local)?) as f64)
}

/// Une horloge d'essai (bancs, jamais le poste réel) : l'heure locale `local` (`AAAA-MM-JJTHH:MM:SS`), son instant au
/// décalage de l'horloge réelle `reel`. Un scénario avance ainsi le temps sans attendre.
pub fn horloge_d_essai(local: &str, reel: &Horloge) -> Option<Horloge> {
    let l: String = local.trim().chars().take(19).collect();
    secondes_civiles(&l)?;
    Some(Horloge { epoch: instant_local(reel, &l)?, local: l })
}

/// La prochaine relance : maintenant + rythme ± 10 %(`alea` de 0 à 1) ; avec `--a`, la prochaine des heures données
/// (un jour permis), plus 0 à 5 min.
pub fn prochaine(s: &Surveillance, h: &Horloge, alea: f64) -> f64 {
    let alea = alea.clamp(0.0, 1.0);
    match &s.rythme {
        Rythme::Toutes { toutes_min } => h.epoch + f64::from(*toutes_min) * 60.0 * (0.9 + 0.2 * alea),
        Rythme::A { a } => {
            let date = |d: i64| {
                let s = secondes_civiles(&format!("{}T00:00:00", h.local.get(..10).unwrap_or("1970-01-01"))).unwrap_or(0);
                super::iso_utc((s + d * 86_400) as f64).chars().take(10).collect::<String>()
            };
            for d in 0..=8 {
                let jour = date(d);
                if !s.jours.is_empty() && !jour_semaine(&jour).is_some_and(|j| s.jours.contains(&j)) {
                    continue;
                }
                for hm in a {
                    if let Some(t) = instant_local(h, &format!("{jour}T{hm}:00")) {
                        if t > h.epoch + 60.0 {
                            return t + 300.0 * alea;
                        }
                    }
                }
            }
            h.epoch + 86_400.0
        }
    }
}

/// L'heure locale que vise la prochaine relance `p`, quand elle tombe sur une heure de `--a` (pas plus tard : la fin
/// d'une pause de la politesse est un instant). Vide sinon.
fn creneau(s: &Surveillance, h: &Horloge, p: f64) -> String {
    if matches!(s.rythme, Rythme::A { .. }) && s.etat.prochaine <= p {
        h.local_de(p)
    } else {
        String::new()
    }
}

/// `--a 9h` vise une heure LOCALE, et `prochaine` est un instant calculé au décalage du moment où il a été posé
/// (relecture finale du 04/12, C45 : le jour du passage à l'heure d'hiver la relance partait à 8 h, puis de nouveau à
/// 9 h ; au printemps, à 10 h). À chaque tour, l'instant de l'heure visée est recalculé au décalage du moment.
fn recaler(s: &mut Surveillance, h: &Horloge) {
    if !matches!(s.rythme, Rythme::A { .. }) {
        return;
    }
    if let Some(t) = instant_local(h, &s.etat.creneau) {
        if (t - s.etat.prochaine).abs() > 60.0 {
            s.etat.prochaine = t;
        }
    }
}

/// Ce qu'une horloge reculée de quelques secondes (une mise à l'heure) ne doit pas faire prendre pour une avance.
const MARGE_HORLOGE_S: f64 = PERIODE_TOUR_S;

/// Une prochaine relance plus loin que ce que le tour peut avoir posé — le rythme plus 10 % (`--a` : la prochaine
/// heure, plus 5 min) ou la plus longue pause de la politesse — vient d'une horloge EN AVANCE, corrigée depuis
/// (relecture finale du 04/12, C44 : un tour joué en 2031, l'horloge revenue en 2026, « rien de dû » pendant cinq
/// ans). Elle est ramenée à maintenant (`--a` : à sa prochaine heure). Rend vrai si elle l'a été.
fn ramener(s: &mut Surveillance, h: &Horloge) -> bool {
    let plafond = prochaine(s, h, 1.0).max(h.epoch + super::politesse::PAUSE_MAX_S) + MARGE_HORLOGE_S;
    if s.etat.prochaine <= plafond {
        return false;
    }
    s.etat.prochaine = match s.rythme {
        Rythme::Toutes { .. } => h.epoch,
        Rythme::A { .. } => prochaine(s, h, 0.0),
    };
    s.etat.creneau = creneau(s, h, s.etat.prochaine);
    true
}

// ---------------------------------------------------------------------------------------------------------------
// L'issue d'une relance, et les transitions.

/// Ce qu'une relance a donné.
#[derive(Clone, Debug, PartialEq)]
pub enum Issue {
    Conforme,
    SessionPerdue,
    /// Anti-robot, limite, pause de la politesse (jusqu'à cet instant, s'il est dit).
    Pause(Option<f64>),
    /// La réponse n'a plus la forme capturée, l'adresse n'existe plus, la capture ou l'appel ont disparu.
    SiteChange,
    /// Le site en panne, le réseau.
    Injoignable,
    NavigateurFerme,
    /// Un navigateur d'agent est ouvert, mais aucun du profil de la capture : CETTE surveillance attend, les autres
    /// du tour partent (C36 : ce refus valait « aucun navigateur d'agent » et faisait sauter tout le reste du tour).
    ProfilFerme,
    /// STOP : le tour est gelé.
    Stop,
    /// L'écran est à un autre agent : le tour est reporté.
    Reserve,
    /// Le service ecran n'a pas répondu, ou un autre rejeu est en cours : le tour est reporté, rien n'est noté.
    Interne(String),
}

impl Issue {
    /// Le nom noté dans le suivi et au journal.
    pub fn nom(&self) -> &'static str {
        match self {
            Issue::Conforme => "conforme",
            Issue::SessionPerdue => "session_perdue",
            Issue::Pause(_) => "en_pause",
            Issue::SiteChange => "site_change",
            Issue::Injoignable => "injoignable",
            Issue::NavigateurFerme => "navigateur_ferme",
            Issue::ProfilFerme => "profil_ferme",
            Issue::Stop => "stop",
            Issue::Reserve => "reserve",
            Issue::Interne(_) => "interne",
        }
    }
}

/// L'issue d'une relance, d'après ce que le service a rendu (`corps` : son corps, `donnees` compris ; `None` : il n'a
/// pas répondu).
pub fn classer(env: &Enveloppe, corps: Option<&Value>, code: i32) -> Issue {
    match code {
        3 => return Issue::Stop,
        4 => return Issue::Reserve,
        _ => {}
    }
    let Some(corps) = corps else {
        return Issue::Interne(court(&env.resume, 160));
    };
    let d = &corps["donnees"];
    match d["verdict"].as_str() {
        Some("conforme") if code == 0 => return Issue::Conforme,
        Some("conforme") => return Issue::SiteChange,
        Some("session_perdue") => return Issue::SessionPerdue,
        Some("bloque" | "limite") => return Issue::Pause(None),
        Some("forme_changee" | "introuvable" | "requete_refusee") => return Issue::SiteChange,
        Some("erreur_site" | "echec_reseau") => return Issue::Injoignable,
        _ => {}
    }
    if d.get("politesse").is_some() {
        return Issue::Pause(d["jusqu"].as_f64());
    }
    let r = &env.resume;
    // Avant « aucun navigateur d'agent » : le refus de profil porte aussi ces mots.
    if r.contains(super::PROFIL_FERME) {
        return Issue::ProfilFerme;
    }
    if r.contains("aucun navigateur d'agent") {
        return Issue::NavigateurFerme;
    }
    if r.contains("un autre appel rejoué est en cours") {
        return Issue::Interne(court(r, 160));
    }
    if code == 1
        || r.contains("capture")
        || r.contains("appel gardé")
        || r.contains("jeton d'accès capturé")
        || r.contains("aucun appel gardé")
    {
        return Issue::SiteChange;
    }
    Issue::Injoignable
}

/// La fin d'une relance, pour la table des transitions.
#[derive(Clone, Debug, PartialEq)]
pub enum Fin {
    /// Conforme : la réponse a changé (hors volatils) ; la condition, s'il y en a une ; ce que dit la notification
    /// sans condition ([`Annonce`]).
    Conforme { nouveau: bool, condition: Option<bool>, annonce: Annonce },
    SessionPerdue,
    Pause,
    SiteChange,
    Injoignable,
    NavigateurFerme,
    ProfilFerme,
}

/// Ce que dit la notification d'une relance conforme sans condition (relecture finale du 04/12, C24).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Annonce {
    /// « du nouveau » si la réponse a changé, rien sinon.
    #[default]
    Ordinaire,
    /// Ce texte à la place ([`TEXTE_VOLATILS`], [`TEXTE_BAVARDE`]), une fois.
    Texte(&'static str),
    /// Rien : « du nouveau » est coupé (la réponse change à chaque relance).
    Aucune,
}

/// La suite des « du nouveau » d'une surveillance sans condition (C24 : un champ à la minute, une page à jeton
/// notifiaient à CHAQUE tour, jusqu'au plafond du jour). `change` : la réponse a changé ; `memes` : les chemins
/// changés quand rien d'autre n'a bougé (ni ajout, ni retrait) ; `instants` : leurs valeurs ont toutes l'allure d'un
/// instant ([`comparer::allure_d_instant`]).
/// - Les mêmes chemins, à l'allure d'un instant, [`MEMES_CHANGEMENTS_MAX`] fois en [`MEMES_FENETRE`] relances : ils
///   deviennent volatils (notés `volatils_d_office`, nommés par `surveillances`), une notification le dit. Reprise de
///   C24 : seules des valeurs à l'allure d'un instant — un statut qui avance trois relances de suite était ignoré
///   pour toujours, un vrai suivi devenait aveugle ; et des relances calmes entre deux changements ne remettent plus
///   ce compte à zéro — un champ plus lent que le rythme (« il y a 3 h ») n'était jamais vu.
/// - Sinon, à [`NOUVEAUX_DE_SUITE_MAX`] « du nouveau » DE SUITE : une notification, puis le silence jusqu'à une
///   relance sans changement (réversible).
fn suite_des_nouveaux(s: &mut Surveillance, change: bool, memes: Option<Vec<String>>, instants: bool) -> Annonce {
    let e = &mut s.etat;
    if e.memes_fois > 0 {
        e.memes_depuis += 1;
    }
    let oublier = |e: &mut Suivi| {
        (e.memes_fois, e.memes_depuis) = (0, 0);
        e.memes_chemins.clear();
    };
    if !change {
        e.nouveaux_de_suite = 0;
        if e.memes_depuis >= MEMES_FENETRE {
            oublier(e);
        }
        return Annonce::Ordinaire;
    }
    e.nouveaux_de_suite += 1;
    match memes.filter(|m| instants && !m.is_empty()) {
        Some(m) if m == e.memes_chemins && e.memes_depuis < MEMES_FENETRE => e.memes_fois += 1,
        Some(m) => (e.memes_chemins, e.memes_fois, e.memes_depuis) = (m, 1, 0),
        None => oublier(e),
    }
    if e.memes_fois >= MEMES_CHANGEMENTS_MAX {
        let chemins = std::mem::take(&mut e.memes_chemins);
        (e.nouveaux_de_suite, e.memes_fois, e.memes_depuis) = (0, 0, 0);
        for c in chemins {
            if !s.volatils.contains(&c) {
                s.volatils.push(c.clone());
                s.volatils_d_office.push(c);
            }
        }
        return Annonce::Texte(TEXTE_VOLATILS);
    }
    match s.etat.nouveaux_de_suite.cmp(&NOUVEAUX_DE_SUITE_MAX) {
        std::cmp::Ordering::Less => Annonce::Ordinaire,
        std::cmp::Ordering::Equal => Annonce::Texte(TEXTE_BAVARDE),
        std::cmp::Ordering::Greater => Annonce::Aucune,
    }
}

/// Une notification « une fois » est-elle déjà faite ? Sinon, notée.
fn une_fois(s: &mut Surveillance, cle: &str) -> bool {
    if s.etat.notifie.iter().any(|x| x == cle) {
        return false;
    }
    s.etat.notifie.push(cle.to_string());
    true
}

/// Applique la fin d'une relance : l'état, les échecs ; rend le texte de la notification à faire — à la TRANSITION
/// seulement :
/// - calme → du nouveau : une par changement ;
/// - condition fausse → vraie : une fois (la retombée est silencieuse) ;
/// - → à reconnecter, → site changé : une fois, jusqu'au prochain conforme ;
/// - 3 échecs de suite → suspendue, une fois ;
/// - navigateur fermé : rien ici (une notification par jour, toutes surveillances confondues : le tour) ;
/// - → navigateur de son profil fermé : une fois, jusqu'au prochain conforme.
pub fn appliquer(s: &mut Surveillance, fin: &Fin, issue: &str, local: &str) -> Option<&'static str> {
    let avant = s.etat.etat;
    let mut notif = None;
    let etat = match fin {
        Fin::Conforme { nouveau, condition, annonce } => {
            s.etat.echecs = 0;
            s.etat.notifie.clear();
            match condition {
                Some(vraie) => {
                    if *vraie && !s.etat.condition {
                        notif = Some(TEXTE_CONDITION);
                    }
                    s.etat.condition = *vraie;
                    if *vraie {
                        Etat::ConditionRemplie
                    } else {
                        Etat::Calme
                    }
                }
                None => {
                    notif = match annonce {
                        Annonce::Ordinaire => nouveau.then_some(TEXTE_NOUVEAU),
                        Annonce::Texte(t) => Some(*t),
                        Annonce::Aucune => None,
                    };
                    if *nouveau {
                        Etat::DuNouveau
                    } else {
                        Etat::Calme
                    }
                }
            }
        }
        Fin::SessionPerdue => {
            if une_fois(s, "reconnecter") {
                notif = Some(TEXTE_RECONNECTER);
            }
            Etat::AReconnecter
        }
        // Une pause de la politesse après des sessions perdues reste « à reconnecter ».
        Fin::Pause if avant == Etat::AReconnecter => Etat::AReconnecter,
        Fin::Pause => Etat::EnPause,
        Fin::SiteChange => {
            if une_fois(s, "site") {
                notif = Some(TEXTE_SITE);
            }
            Etat::SiteChange
        }
        Fin::Injoignable => {
            s.etat.echecs += 1;
            if s.etat.echecs >= ECHECS_MAX {
                s.etat.suspendue = true;
                if une_fois(s, "suspendue") {
                    notif = Some(TEXTE_SUSPENDUE);
                }
                Etat::Suspendue
            } else {
                Etat::Injoignable
            }
        }
        Fin::NavigateurFerme => Etat::NavigateurFerme,
        Fin::ProfilFerme => {
            if une_fois(s, "profil") {
                notif = Some(TEXTE_PROFIL);
            }
            Etat::ProfilFerme
        }
    };
    if etat != avant || s.etat.depuis.is_empty() {
        s.etat.depuis = local.to_string();
    }
    s.etat.etat = etat;
    s.etat.issue = issue.to_string();
    s.etat.derniere = Some(local.to_string());
    notif
}

// ---------------------------------------------------------------------------------------------------------------
// Les notifications : à la transition, de 8 h à 21 h (gardées jusqu'au matin sinon), 20 par jour au plus.

/// Met une notification en attente (une même notification déjà en attente n'est pas doublée).
pub fn mettre_en_attente(f: &mut Fichier, titre: &str, texte: &str, nom: &str, local: &str) {
    if f.en_attente.iter().any(|n| n.titre == titre && n.texte == texte) {
        return;
    }
    f.en_attente.push(Notification {
        titre: titre.to_string(),
        texte: texte.to_string(),
        ts: local.to_string(),
        nom: nom.to_string(),
        essais: 0,
    });
}

/// Les heures de notification sont-elles ouvertes à cette heure locale ?
pub fn heures_de_notification(local: &str) -> bool {
    heure(local).is_some_and(|h| (HEURES_NOTIF.0..HEURES_NOTIF.1).contains(&h))
}

/// Les notifications à envoyer MAINTENANT (retirées de l'attente, les plus anciennes d'abord) : aucune hors des
/// heures ; 20 par jour au plus. Ce qui dépasse RESTE en attente et part le lendemain dès 8 h (relecture finale du
/// 04/12, C23 : le surplus était jeté, et une surveillance bavarde privait une autre de sa « condition remplie » ou de
/// son « à reconnecter », qui ne se refont pas). L'attente reste bornée : une même notification n'y est pas doublée.
pub fn a_envoyer(f: &mut Fichier, local: &str) -> Vec<Notification> {
    if f.en_attente.is_empty() || !heures_de_notification(local) {
        return vec![];
    }
    let jour: String = local.chars().take(10).collect();
    if f.envoyees.jour != jour {
        f.envoyees = Compte { jour, n: 0, ecartees: 0 };
    }
    let n = (NOTIFS_JOUR.saturating_sub(f.envoyees.n) as usize).min(f.en_attente.len());
    f.envoyees.n += n as u32;
    f.en_attente.drain(..n).collect()
}

/// Le plafond du jour est-il atteint à cette heure ?
fn plafond_atteint(f: &Fichier, h: &Horloge) -> bool {
    f.envoyees.jour == h.jour() && f.envoyees.n >= NOTIFS_JOUR
}

// ---------------------------------------------------------------------------------------------------------------
// Ce que la plateforme fournit, et le tour.

/// Les moyens de la plateforme. Tout ce qui touche l'écran, le service ou le réseau passe par eux.
pub trait Moyens {
    /// L'heure (une horloge d'essai hors du poste réel).
    fn horloge(&mut self) -> Horloge;
    /// Un aléa de 0 à 1 (le décalage de la prochaine relance).
    fn alea(&mut self) -> f64;
    /// Le STOP en vigueur (sa raison).
    fn stop(&mut self) -> Option<String>;
    /// L'écran est réservé par un AUTRE agent (son nom).
    fn reserve_par(&mut self) -> Option<String>;
    /// Félix est-il actif (l'écran n'est pas calme) ? Pourquoi.
    fn felix_actif(&mut self) -> Option<String>;
    /// Félix est-il actif ENTRE deux surveillances dues d'un même tour ? La relance d'avant a pu agiter l'écran elle-
    /// même (un onglet ouvert puis refermé, le cadre) : la plateforme peut attendre qu'il se calme. Par défaut :
    /// [`Moyens::felix_actif`], relu une fois.
    fn felix_actif_entre(&mut self) -> Option<String> {
        self.felix_actif()
    }
    /// Une capture est-elle en cours ? `Err` : on ne sait pas (le tour est reporté).
    fn capture_en_cours(&mut self) -> Result<bool, String>;
    /// Un navigateur d'agent est-il ouvert ? `None` : on ne sait pas d'avance (la relance le dira).
    fn navigateur_d_agent(&mut self) -> Option<bool>;
    /// Les sites jamais en surveillance (motifs de `sites`) : la liste DU POSTE, relue à chaque tour — jamais celle de
    /// la commande qui a posé la surveillance.
    fn sites_manuels(&mut self) -> Vec<String>;
    /// La relance de l'appel gardé (`relancer NOM --champ ''`, les paramètres de la surveillance), comme une relance
    /// tapée : (l'enveloppe, le corps du service, le code de sortie).
    fn relancer(&mut self, s: &Surveillance) -> (Enveloppe, Option<Value>, i32);
    /// Referme l'onglet qu'une relance a ouvert (`donnees` du service) ; une preuve, ou pourquoi c'est resté.
    fn fermer_onglet(&mut self, donnees: &Value) -> Option<String>;
    /// Envoie une notification.
    fn notifier(&mut self, n: &Notification) -> Result<(), String>;
    /// Une ligne de journal (jamais une valeur).
    fn journal(&mut self, commande: &str, args: &[String], code: i32);
    /// La fin : la réservation prise par cette commande est rendue.
    fn rendre(&mut self);
    /// Attendre (entre les deux relances de référence).
    fn attendre(&mut self, d: Duration);
}

/// Les extraits comparés : ceux de la surveillance, sinon ceux gardés avec l'appel (`donnees.champs`).
fn champs_effectifs(s: &Surveillance, donnees: &Value) -> Vec<String> {
    if !s.champs.is_empty() {
        return s.champs.clone();
    }
    donnees["champs"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Ce qu'une relance conforme dit : du nouveau (hors volatils) depuis le relevé gardé, la condition ; le relevé est
/// remplacé. Rend aussi le résumé de la comparaison (sans valeur).
fn juger_conforme(racine: &Path, s: &mut Surveillance, donnees: &Value, local: &str) -> (Fin, String) {
    let champs = champs_effectifs(s, donnees);
    let nouveau = Releve::depuis(donnees, local, &s.volatils);
    let avant = lire_releve(racine, &s.nom).filter(|r| r.capture == nouveau.capture && r.numero == nouveau.numero);
    let mut instants = false;
    let (mut change, mut resume, memes) = match &avant {
        Some(a) => {
            let (x, y) = (a.contenu().extraits(&champs), nouveau.contenu().extraits(&champs));
            let c = comparer::comparer(&x, &y, &s.volatils, !champs.is_empty());
            // Les chemins changés quand RIEN d'autre n'a bougé : un champ qui bouge tout seul ([`suite_des_nouveaux`]).
            // Jamais un extrait demandé par `--champ` : celui-là, Félix veut le suivre.
            let seuls = champs.is_empty() && c.nombre(comparer::Sorte::Change) == c.ecarts.len() && c.en_plus == 0 && c.bloc.is_none() && !c.rien();
            let memes = seuls.then(|| {
                let mut v = comparer::volatils_contenus(&x, &y, !champs.is_empty());
                v.retain(|p| !s.volatils.contains(p));
                v
            });
            // … et seulement des valeurs à l'allure d'un instant : un statut, un solde qui avancent sont un vrai suivi.
            instants = seuls && comparer::seuls_des_instants(&x, &y, &s.volatils);
            (!c.rien(), comparer::resume(&c, &[]), memes)
        }
        None => (false, "référence prise".to_string(), None),
    };
    let condition = s.quand.as_deref().map(|q| match (analyser_quand(q), nouveau.contenu()) {
        (Ok(q), Contenu::Json(v)) => evaluer(&q, &v),
        _ => false,
    });
    // Sans condition, « du nouveau » se notifie : pas à chaque relance pour un champ qui bouge tout seul.
    let annonce = if condition.is_none() { suite_des_nouveaux(s, change, memes, instants) } else { Annonce::Ordinaire };
    match annonce {
        Annonce::Texte(TEXTE_VOLATILS) => {
            change = false;
            resume.push_str(" — les mêmes champs (une heure, une date) changent tout seuls : ignorés désormais, `ecran api surveillances` les nomme");
        }
        Annonce::Texte(_) | Annonce::Aucune => resume.push_str(" — change à chaque relance : « du nouveau » coupé"),
        Annonce::Ordinaire => {}
    }
    let _ = ecrire_releve(racine, &s.nom, &Releve { volatils: s.volatils.clone(), ..nouveau });
    (Fin::Conforme { nouveau: change, condition, annonce }, resume)
}

/// Ce qu'un tour a fait.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BilanTour {
    /// « rien de dû », « gelé (STOP) », « reporté : … », « 2 relancée(s) ».
    pub issue: String,
    /// Une ligne par surveillance relancée (nom, issue, état), sans valeur.
    pub lignes: Vec<String>,
    pub notifiees: usize,
    /// Quelque chose est-il resté à faire (gelé, reporté) ?
    pub reporte: bool,
}

/// Envoie ce qui peut l'être (heures, plafond) ; le journal le dit (noms et textes, jamais une valeur).
///
/// Un envoi RATÉ (ntfy muet, refus HTTP) ne perd plus la notification (relecture finale du 04/12, C22 : elle était
/// retirée de l'attente et comptée avant l'envoi, et une transition ne se refait pas) : elle retourne en attente, sans
/// être comptée dans le plafond du jour, et repart au tour suivant — [`ESSAIS_NOTIF`] essais au plus, puis elle est
/// abandonnée (comptée dans `ecartees`, journalisée). Dès un échec, les suivantes attendent sans essai compté, et
/// `panne` le retient : un seul essai par tour.
fn envoyer(f: &mut Fichier, m: &mut dyn Moyens, local: &str, panne: &mut bool) -> usize {
    if *panne {
        return 0;
    }
    let mut n = 0;
    let mut restent = vec![];
    for mut x in a_envoyer(f, local) {
        if *panne {
            f.envoyees.n = f.envoyees.n.saturating_sub(1);
            restent.push(x);
            continue;
        }
        let r = m.notifier(&x);
        let mut args = vec![format!("« {} »", x.titre), x.texte.clone()];
        if !x.nom.is_empty() {
            args.insert(0, format!("nom={}", x.nom));
        }
        if let Err(raison) = &r {
            *panne = true;
            x.essais += 1;
            f.envoyees.n = f.envoyees.n.saturating_sub(1);
            let suite = if x.essais >= ESSAIS_NOTIF {
                f.envoyees.ecartees += 1;
                format!("abandonnée après {ESSAIS_NOTIF} essais")
            } else {
                restent.push(x.clone());
                format!("gardée pour le prochain tour (essai {} sur {ESSAIS_NOTIF})", x.essais)
            };
            args.push(format!("non partie : {} — {suite}", court(raison, 80)));
        }
        m.journal("api surveillance notifiée", &args, i32::from(r.is_err()));
        n += usize::from(r.is_ok());
    }
    restent.append(&mut f.en_attente);
    f.en_attente = restent;
    n
}

/// Le tour : joue les surveillances dues, une à une. Aucune due : rien n'est réservé ni journalisé (le dernier tour
/// est noté). STOP : gelé. Écran réservé par un autre agent, Félix actif, capture en cours : reporté. Un seul tour à la
/// fois (`R/surveillances.lock`).
pub fn tour(racine: &Path, m: &mut dyn Moyens) -> Result<BilanTour, String> {
    let Some(_verrou) = verrouiller(racine, Duration::ZERO)? else {
        return Ok(BilanTour {
            issue: "un tour est déjà en cours".into(),
            reporte: true,
            ..Default::default()
        });
    };
    let mut f = lire(racine)?;
    let h = m.horloge();
    let mut b = BilanTour::default();
    let fin = |f: &mut Fichier, b: &mut BilanTour, issue: String, h: &Horloge| {
        f.dernier_tour = Some(h.local.clone());
        f.dernier_tour_epoch = Some(h.epoch);
        f.dernier_tour_issue = issue.clone();
        b.issue = issue;
    };
    // Les notifications gardées pour le matin partent, même sans relance.
    let mut panne_ntfy = false;
    b.notifiees += envoyer(&mut f, m, &h.local, &mut panne_ntfy);
    // Une prochaine relance hors de portée (l'horloge du poste était en avance) : ramenée, dite au journal.
    for s in f.surveillances.iter_mut() {
        recaler(s, &h);
        if ramener(s, &h) {
            let quoi = "prochaine relance ramenée : elle était plus loin que son rythme (horloge du poste corrigée ?)";
            m.journal("api surveillance", &[format!("nom={}", s.nom), quoi.into()], 0);
        }
    }
    let mut dues: Vec<usize> = (0..f.surveillances.len()).filter(|i| due(&f.surveillances[*i], &h)).collect();
    dues.sort_by(|a, c| f.surveillances[*a].etat.prochaine.total_cmp(&f.surveillances[*c].etat.prochaine));
    let empecher = |b: &mut BilanTour, raison: Option<String>| raison.inspect(|_| b.reporte = true);
    let empeche = if dues.is_empty() {
        Some("rien de dû".to_string())
    } else if let Some(r) = m.stop() {
        empecher(&mut b, Some(format!("gelé (STOP : {})", court(&r, 80))))
    } else if let Some(a) = m.reserve_par() {
        empecher(&mut b, Some(format!("reporté : l'écran est réservé par « {a} »")))
    } else if let Some(r) = m.felix_actif() {
        empecher(&mut b, Some(format!("reporté : Félix est actif ({r})")))
    } else {
        match m.capture_en_cours() {
            Ok(true) => empecher(&mut b, Some("reporté : une capture est en cours".into())),
            Ok(false) => None,
            Err(r) => empecher(&mut b, Some(format!("reporté : {}", court(&r, 120)))),
        }
    };
    if let Some(issue) = empeche {
        fin(&mut f, &mut b, issue, &h);
        ecrire(racine, &f)?;
        return Ok(b);
    }
    let mut navigateur_ferme = m.navigateur_d_agent() == Some(false);
    let mut relancees = 0;
    let mut profils_fermes = 0;
    let mut arret: Option<String> = None;
    for (k, i) in dues.into_iter().enumerate() {
        // Entre deux surveillances dues, tout est relu (finition du 04/12, critique point 6 : seul le STOP l'était) —
        // un agent a pu réserver l'écran, Félix revenir, une capture démarrer (elle enregistrerait la relance).
        if k > 0 && !navigateur_ferme {
            let empeche = if let Some(r) = m.stop() {
                Some(format!("gelé (STOP : {})", court(&r, 80)))
            } else if let Some(a) = m.reserve_par() {
                Some(format!("reporté : l'écran a été réservé par « {a} »"))
            } else if let Some(r) = m.felix_actif_entre() {
                Some(format!("reporté : Félix est actif ({r})"))
            } else {
                match m.capture_en_cours() {
                    Ok(true) => Some("reporté : une capture a démarré".into()),
                    Ok(false) => None,
                    Err(r) => Some(format!("reporté : {}", court(&r, 120))),
                }
            };
            if let Some(a) = empeche {
                arret = Some(a);
                break;
            }
        }
        let h = m.horloge();
        let mut s = f.surveillances[i].clone();
        let (fin_s, resume, pas_avant) = if navigateur_ferme {
            (Fin::NavigateurFerme, "aucun navigateur d'agent : rien n'est parti".to_string(), None)
        } else {
            match jouer(racine, &mut s, m, &h.local) {
                Ok(x) => x,
                Err(Issue::Stop) => {
                    arret = Some("gelé (STOP pendant le tour)".into());
                    break;
                }
                Err(Issue::Reserve) => {
                    arret = Some("reporté : l'écran a été réservé par un autre agent".into());
                    break;
                }
                Err(i) => {
                    let raison = match i {
                        Issue::Interne(r) => r,
                        autre => autre.nom().to_string(),
                    };
                    arret = Some(format!("reporté : {}", court(&raison, 120)));
                    break;
                }
            }
        };
        if fin_s == Fin::NavigateurFerme {
            navigateur_ferme = true;
            let jour: String = h.local.chars().take(10).collect();
            if f.navigateur_ferme_notifie != jour {
                f.navigateur_ferme_notifie = jour;
                mettre_en_attente(&mut f, "Surveillances", TEXTE_NAVIGATEUR, "", &h.local);
            }
        }
        let issue = match &fin_s {
            Fin::Conforme { .. } => "conforme",
            Fin::SessionPerdue => "session_perdue",
            Fin::Pause => "en_pause",
            Fin::SiteChange => "site_change",
            Fin::Injoignable => "injoignable",
            Fin::NavigateurFerme => "navigateur_ferme",
            Fin::ProfilFerme => "profil_ferme",
        };
        if let Some(texte) = appliquer(&mut s, &fin_s, issue, &h.local) {
            mettre_en_attente(&mut f, &s.titre(), texte, &s.nom, &h.local);
        }
        // La politesse décide quand reprendre : pas avant la fin de sa pause (sinon chaque tour relancerait, prendrait
        // l'écran et se ferait refuser).
        let p = prochaine(&s, &h, m.alea());
        // Jamais plus loin que la plus longue pause de la politesse (reprise de C44 : une fin de pause datée par une
        // horloge en avance posait la prochaine relance des années plus tard ; « ramenée » au tour suivant, elle était
        // refusée de nouveau, à chaque tour).
        let pas_avant = pas_avant.map(|j| j.min(h.epoch + super::politesse::PAUSE_MAX_S));
        s.etat.prochaine = p.max(pas_avant.unwrap_or(0.0));
        s.etat.creneau = creneau(&s, &h, p);
        // Ni un navigateur fermé ni un profil fermé ne sont des relances : rien n'est parti.
        relancees += usize::from(!matches!(fin_s, Fin::NavigateurFerme | Fin::ProfilFerme));
        profils_fermes += usize::from(fin_s == Fin::ProfilFerme);
        let ligne = format!("{} : {} — {}", s.nom, s.etat.etat.texte(), resume);
        m.journal(
            "api surveillance",
            &[format!("nom={}", s.nom), format!("issue {issue}"), format!("état {}", s.etat.etat.texte())],
            i32::from(!matches!(fin_s, Fin::Conforme { .. })) * 2,
        );
        b.lignes.push(ligne);
        f.surveillances[i] = s;
        // Écrit après chaque relance : un tour interrompu ne perd pas ce qui est fait.
        ecrire(racine, &f)?;
    }
    m.rendre();
    b.notifiees += envoyer(&mut f, m, &h.local, &mut panne_ntfy);
    let issue = match arret {
        Some(a) => {
            b.reporte = true;
            if relancees > 0 {
                format!("{relancees} relancée(s), puis {a}")
            } else {
                a
            }
        }
        None if navigateur_ferme && relancees == 0 => "navigateur de l'agent fermé : rien n'est parti".into(),
        None if profils_fermes > 0 && relancees == 0 => "navigateur du profil attendu fermé : rien n'est parti".into(),
        None => format!("{relancees} relancée(s)"),
    };
    fin(&mut f, &mut b, issue, &h);
    ecrire(racine, &f)?;
    Ok(b)
}

/// Une surveillance due : l'appel gardé relu et REJUGÉ (une lecture sûre, hors des sites à relancer à la main), la
/// relance, l'onglet ouvert refermé, la fin, et l'instant avant lequel ne pas relancer (la pause de la politesse).
/// `Err` : le tour s'arrête (STOP, réservé, service muet) — rien n'est noté pour elle.
///
/// Le jugement de la pose ne suffit pas : `garder NOM … --remplacer` peut avoir fait de l'appel gardé un GET qui agit
/// (`/deconnexion`, `/panier/ajouter?…`) ou l'avoir porté sur un site à relancer à la main, et la liste de ces sites
/// est celle du poste (les [`Moyens`]), pas celle de la commande qui a posé la surveillance. Jugé mauvais : rien ne
/// part, la surveillance est SUSPENDUE (« site changé », une notification).
fn jouer(racine: &Path, s: &mut Surveillance, m: &mut dyn Moyens, local: &str) -> Result<(Fin, String, Option<f64>), Issue> {
    let g = match super::lire_garde(racine, &s.nom) {
        Ok(g) => g,
        Err(raison) => return Ok((Fin::SiteChange, court(&raison, 120), None)),
    };
    if let Err(pourquoi) = juger_lecture(racine, &g, &s.params, &m.sites_manuels()) {
        s.etat.suspendue = true;
        let resume = format!("« {} » {pourquoi} : jamais en surveillance — rien n'est parti, surveillance suspendue", g.nom);
        return Ok((Fin::SiteChange, resume, None));
    }
    suivre_garde(racine, s, &g);
    let (env, corps, code) = m.relancer(s);
    let issue = classer(&env, corps.as_ref(), code);
    let donnees = corps.as_ref().map(|c| c["donnees"].clone()).unwrap_or(Value::Null);
    if donnees["onglet_ouvert"].as_bool() == Some(true) {
        m.fermer_onglet(&donnees);
    }
    Ok(match issue {
        Issue::Conforme => {
            let (fin, resume) = juger_conforme(racine, s, &donnees, local);
            (fin, resume, None)
        }
        Issue::SessionPerdue => (Fin::SessionPerdue, court(&env.resume, 160), None),
        // La politesse décide quand reprendre : le tour ne relance pas avant la fin de sa pause.
        Issue::Pause(jusqu) => (Fin::Pause, court(&env.resume, 160), jusqu),
        Issue::SiteChange => (Fin::SiteChange, court(&env.resume, 160), None),
        Issue::Injoignable => (Fin::Injoignable, court(&env.resume, 160), None),
        Issue::NavigateurFerme => (Fin::NavigateurFerme, court(&env.resume, 160), None),
        Issue::ProfilFerme => (Fin::ProfilFerme, court(&env.resume, 160), None),
        autre => return Err(autre),
    })
}

/// L'appel gardé `g`, relancé avec `params` (ceux de la surveillance), est-il une LECTURE SÛRE hors des sites à
/// relancer à la main (`manuels`) ? Jugé à la pose ([`nouvelle`]), après `garder --remplacer` ([`remplace`]) et
/// avant CHAQUE relance d'un tour ([`jouer`]) : la méthode et l'adresse modèle, le site (origine et adresse),
/// l'échange capturé, et l'adresse qui partira (paramètres gardés et de la surveillance appliqués : `--param
/// chemin.2=deconnexion`, `--param mode=supprimer`). Ce qui ne se relit pas (capture effacée) ou ne se prépare pas
/// n'est pas jugé ici : la relance le refusera elle-même, rien ne partira (« site changé »). `Err` : pourquoi, à la
/// suite du nom de l'appel (« n'est pas une lecture sûre … »), jamais une valeur.
pub fn juger_lecture(racine: &Path, g: &Garde, params: &[(String, String)], manuels: &[String]) -> Result<(), String> {
    if !super::est_lecture(&g.methode) || !super::dossier::lecture_sure(&g.methode, &g.modele) {
        return Err(format!("n'est pas une lecture sûre ({} {})", g.methode, g.modele));
    }
    if super::sites::correspond(&g.origine, manuels) || super::sites::correspond(&g.modele, manuels) {
        return Err("est sur un site à relancer à la main seulement (une seule tentative, ou une banque)".into());
    }
    let Ok((_, x)) = super::echange_garde(racine, g) else {
        return Ok(());
    };
    let pas_sure = |r: String| format!("n'est pas une lecture sûre — {r}");
    super::plage::lecture_sure(&x).map_err(pas_sure)?;
    let donnes: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let Some(appel) = super::fusionner(&g.parametres, &donnes).ok().and_then(|tous| super::preparer_appel(&x, &tous).ok()) else {
        return Ok(());
    };
    let envoye = super::Echange { url: appel.url, ..x };
    super::plage::lecture_sure(&envoye).map_err(pas_sure)
}

/// L'appel gardé a été remplacé (`garder --remplacer` : une autre capture, un autre numéro) : la référence est à
/// reprendre (sinon « du nouveau » sans raison).
fn suivre_garde(racine: &Path, s: &mut Surveillance, g: &Garde) {
    if s.capture != g.capture || s.numero != g.numero {
        effacer_releve(racine, &s.nom);
        s.capture = g.capture.clone();
        s.numero = g.numero;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Poser une surveillance.

/// La surveillance à poser (rien n'est écrit) : l'appel gardé existe, c'est une LECTURE sûre, pas un site à relancer
/// à la main ; le rythme, les heures, les jours, la condition, l'étiquette, les volatils et les paramètres relus.
/// `manuels` : les motifs de `ECRAN_API_SITES_MANUELS` (ou la liste du poste).
#[allow(clippy::too_many_arguments)]
pub fn nouvelle(
    racine: &Path,
    nom: &str,
    o: &Options,
    c: &Communes,
    manuels: &[String],
    par: &str,
    local: &str,
    rang: u32,
) -> Result<Surveillance, String> {
    juger_creation(o, c)?;
    if c.ecrire {
        return Err("--ecrire ne va jamais avec `api surveiller` : jamais d'écriture automatique".into());
    }
    let g = super::lire_garde(racine, nom).map_err(|r| format!("{r} — rien n'est posé (`ecran api liste`)"))?;
    let refus = |pourquoi: String| format!("« {} » {pourquoi} : jamais en surveillance — rien n'est posé", g.nom);
    let params = super::lire_parametres(c.parametres)?;
    juger_lecture(racine, &g, &params, manuels).map_err(refus)?;
    if let Ok((_, x)) = super::echange_garde(racine, &g) {
        super::preparer_appel(&x, c.parametres).map_err(|r| format!("{r} — rien n'est posé"))?;
        super::caviardage::refus_parametres(&x, &params).map_err(|r| format!("{r} — rien n'est posé"))?;
    }
    let rythme = match (&o.toutes, &o.a) {
        (Some(t), _) => Rythme::Toutes { toutes_min: lire_toutes(t)? },
        (_, Some(a)) => Rythme::A { a: lire_a(a)? },
        _ => return Err("le rythme manque (--toutes ou --a)".into()),
    };
    let mut volatils = vec![];
    for v in &o.volatils {
        let v = comparer::volatil_valide(v)?;
        if !volatils.contains(&v) {
            volatils.push(v);
        }
    }
    let mut p: Vec<(String, String)> = vec![];
    for (k, v) in params {
        p.retain(|(x, _)| *x != k);
        p.push((k, v));
    }
    Ok(Surveillance {
        nom: g.nom.clone(),
        volatils_d_office: vec![],
        params: p,
        rythme,
        heures: o.heures.as_deref().map(lire_heures).transpose()?,
        jours: o.jours.as_deref().map(lire_jours).transpose()?.unwrap_or_default(),
        champs: c.champs.to_vec(),
        quand: o.quand.clone(),
        etiquette: o.etiquette.clone(),
        volatils,
        rang,
        capture: g.capture.clone(),
        numero: g.numero,
        cree: local.to_string(),
        par: par.to_string(),
        etat: Suivi::default(),
    })
}

/// Ce que la référence de `surveiller` a donné.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reference {
    pub conforme: bool,
    /// « conforme », ou pourquoi elle n'est pas prise (sans valeur).
    pub raison: String,
    /// Les chemins volatils trouvés entre les deux relances.
    pub trouves: Vec<String>,
    /// La condition est-elle déjà vraie ?
    pub condition: Option<bool>,
    /// Ce que la pose doit dire (⚠, sans valeur) : une réponse qui change à chaque relance sans être du JSON.
    pub avis: Vec<String>,
    /// Le tour a-t-il été empêché (STOP, réservé) ?
    pub empechee: Option<Code>,
}

/// La référence d'une surveillance qu'on pose : une relance, une seconde [`ECART_REFERENCE`] après ; les chemins qui
/// diffèrent entre elles sont volatils (ajoutés à ceux donnés). Le relevé de la seconde est gardé ; la surveillance
/// part « calme » (sa condition, si elle est déjà vraie, ne notifiera pas). Les onglets ouverts sont refermés.
pub fn prendre_reference(racine: &Path, s: &mut Surveillance, m: &mut dyn Moyens) -> Reference {
    let mut r = Reference::default();
    let relancer = |m: &mut dyn Moyens, s: &Surveillance| {
        let (env, corps, code) = m.relancer(s);
        let issue = classer(&env, corps.as_ref(), code);
        let donnees = corps.map(|c| c["donnees"].clone()).unwrap_or(Value::Null);
        if donnees["onglet_ouvert"].as_bool() == Some(true) {
            m.fermer_onglet(&donnees);
        }
        (issue, env, donnees)
    };
    let (issue, env, d1) = relancer(m, s);
    if issue != Issue::Conforme {
        r.empechee = match issue {
            Issue::Stop => Some(Code::Stop),
            Issue::Reserve => Some(Code::Reserve),
            _ => None,
        };
        r.raison = format!("{} : {}", issue.nom().replace('_', " "), court(&env.resume, 160));
        return r;
    }
    m.attendre(ECART_REFERENCE);
    let (issue2, _, d2) = relancer(m, s);
    let local = m.horloge().local;
    let champs = champs_effectifs(s, &d1);
    let extraits = !champs.is_empty();
    let (garde, raison) = if issue2 == Issue::Conforme {
        let a = Releve::depuis(&d1, &local, &[]).contenu().extraits(&champs);
        let b = Releve::depuis(&d2, &local, &[]).contenu().extraits(&champs);
        r.trouves = comparer::volatils_contenus(&a, &b, extraits);
        // Pas du JSON, et déjà différente à 5 s d'écart (un jeton, une heure dans la page) : rien de stable à comparer.
        // Dit à la pose, et « du nouveau » coupé d'emblée tant qu'elle change à chaque relance (C24).
        if !matches!(a, Contenu::Json(_)) && a != b {
            r.avis.push(
                "⚠ la réponse n'est pas du JSON et change d'une relance à l'autre (un jeton, une heure dans la page) : rien \
                 de stable à comparer, « du nouveau » reste coupé tant qu'elle change à chaque relance — surveille plutôt \
                 l'appel JSON de la page"
                    .into(),
            );
            s.etat.nouveaux_de_suite = NOUVEAUX_DE_SUITE_MAX;
        }
        (d2, "conforme".to_string())
    } else {
        (d1, format!("conforme (la seconde relance : {} — volatils non cherchés)", issue2.nom().replace('_', " ")))
    };
    for v in &r.trouves {
        if !s.volatils.contains(v) {
            s.volatils.push(v.clone());
        }
    }
    let releve = Releve::depuis(&garde, &local, &s.volatils);
    r.condition = s.quand.as_deref().map(|q| match (analyser_quand(q), releve.contenu()) {
        (Ok(q), Contenu::Json(v)) => {
            r.avis.extend(avis_quand(&q, &v));
            evaluer(&q, &v)
        }
        (Ok(_), _) => {
            r.avis.push("⚠ la réponse n'est pas du JSON : --quand n'y sera jamais vraie".into());
            false
        }
        _ => false,
    });
    if let Err(e) = ecrire_releve(racine, &s.nom, &releve) {
        r.raison = format!("relevé non écrit : {}", court(&e, 120));
        return r;
    }
    s.capture = releve.capture.clone();
    s.numero = releve.numero;
    appliquer(s, &Fin::Conforme { nouveau: false, condition: r.condition, annonce: Annonce::Ordinaire }, "conforme", &local);
    r.conforme = true;
    r.raison = raison;
    r
}

// ---------------------------------------------------------------------------------------------------------------
// `relancer NOM --comparer` : ce qui a changé depuis le relevé gardé.

/// Ce que `--comparer` dit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Comparee {
    /// « depuis le 02/12 09:00 : ✚ 1 élément (paiements.0) · ✎ solde · ✖ rien (ignorés : genere_a) », ou
    /// « référence prise (aucun relevé avant) ».
    pub resume: String,
    /// `--valeurs` : les valeurs ajoutées, changées, retirées (pour l'écran du poste).
    pub valeurs: Vec<String>,
    /// Les chemins (des noms) : ajoutés, changés, retirés.
    pub chemins: Value,
}

/// « 02/12 09:00 ».
fn jour_heure(local: &str) -> String {
    format!(
        "{}/{} {}",
        local.get(8..10).unwrap_or("?"),
        local.get(5..7).unwrap_or("?"),
        local.get(11..16).unwrap_or("?")
    )
}

/// Compare la réponse d'une relance (`donnees` du service) au relevé gardé, puis la garde comme nouveau relevé (si elle
/// est conforme). `champs` : ceux de la ligne (sinon ceux gardés avec l'appel). Les volatils sont ceux de la
/// surveillance de l'appel, sinon ceux du relevé.
pub fn comparer_relance(racine: &Path, nom: &str, donnees: &Value, champs: &[String], local: &str) -> Result<Comparee, String> {
    if donnees["verdict"].as_str() != Some("conforme") {
        return Err("pas de comparaison : la relance n'est pas conforme (le relevé gardé reste)".into());
    }
    let s = lire(racine).ok().and_then(|f| f.trouver(nom).cloned());
    let avant = lire_releve(racine, nom);
    let volatils = match (&s, &avant) {
        (Some(s), _) => s.volatils.clone(),
        (None, Some(a)) => a.volatils.clone(),
        _ => vec![],
    };
    let champs: Vec<String> = if champs.iter().any(|c| !c.is_empty()) {
        champs.iter().filter(|c| !c.is_empty()).cloned().collect()
    } else {
        donnees["champs"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let nouveau = Releve::depuis(donnees, local, &volatils);
    let avant = avant.filter(|a| a.capture == nouveau.capture && a.numero == nouveau.numero);
    let c = match &avant {
        None => {
            ecrire_releve(racine, nom, &nouveau)?;
            return Ok(Comparee {
                resume: "référence prise (aucun relevé de cet appel avant) : la prochaine `--comparer` dira ce qui a changé".into(),
                valeurs: vec![],
                chemins: json!({"ajouts": [], "changes": [], "retraits": []}),
            });
        }
        Some(a) => {
            let (x, y) = (a.contenu().extraits(&champs), nouveau.contenu().extraits(&champs));
            let c = comparer::comparer(&x, &y, &volatils, !champs.is_empty());
            let liste = |s: comparer::Sorte| c.ecarts.iter().filter(|e| e.sorte == s).map(|e| e.chemin.clone()).collect::<Vec<_>>();
            Comparee {
                resume: format!("depuis le {} : {}", jour_heure(&a.ts), comparer::resume(&c, &volatils)),
                valeurs: comparer::valeurs(&c, &x, &y),
                chemins: json!({"ajouts": liste(comparer::Sorte::Ajout), "changes": liste(comparer::Sorte::Change),
                    "retraits": liste(comparer::Sorte::Retrait), "en_plus": c.en_plus, "bloc": c.bloc}),
            }
        }
    };
    ecrire_releve(racine, nom, &nouveau)?;
    Ok(c)
}

// ---------------------------------------------------------------------------------------------------------------
// Après `oublier` et `garder --remplacer`.

/// `oublier NOM` : sa surveillance et son relevé effacés. Rend ce qui l'a été (rien : `None`).
pub fn oublier(racine: &Path, nom: &str) -> Result<Option<String>, String> {
    let releve = effacer_releve(racine, nom);
    let Some(_v) = verrouiller(racine, Duration::from_secs(10))? else {
        return Err("un tour de surveillance est en cours : relance `ecran api surveiller NOM --arreter` ensuite".into());
    };
    let mut f = lire(racine)?;
    let avant = f.surveillances.len();
    f.surveillances.retain(|s| !s.nom.eq_ignore_ascii_case(nom));
    let surveillance = f.surveillances.len() != avant;
    if surveillance {
        ecrire(racine, &f)?;
    }
    Ok(match (surveillance, releve) {
        (true, _) => Some("sa surveillance et son relevé effacés".into()),
        (false, true) => Some("son relevé effacé".into()),
        _ => None,
    })
}

/// `garder NOM … --remplacer` : le relevé de référence est repris (une autre capture, un autre numéro), et la
/// surveillance suit l'appel — si le nouvel appel est encore une lecture sûre hors des sites à relancer à la main
/// (`manuels`, [`juger_lecture`]) ; sinon elle est SUSPENDUE (rien ne repart tout seul : `--arreter`, ou garder une
/// lecture puis `--reprendre`). Rend ce qui a été fait (rien : `None`) ; « ⚠ … » pour une suspension.
pub fn remplace(racine: &Path, nom: &str, manuels: &[String]) -> Result<Option<String>, String> {
    let releve = effacer_releve(racine, nom);
    let Ok(g) = super::lire_garde(racine, nom) else {
        return Ok(None);
    };
    let Some(_v) = verrouiller(racine, Duration::from_secs(10))? else {
        return Err("un tour de surveillance est en cours : la référence sera reprise au prochain tour (qui rejuge l'appel)".into());
    };
    let mut f = lire(racine)?;
    let Some(s) = f.trouver_mut(nom) else {
        return Ok(releve.then(|| "son relevé de référence est effacé (`--comparer` en reprendra un)".into()));
    };
    s.capture = g.capture.clone();
    s.numero = g.numero;
    s.etat.notifie.clear();
    let t = match juger_lecture(racine, &g, &s.params, manuels) {
        Ok(()) => {
            s.etat.etat = Etat::Attente;
            "sa surveillance reprendra sa référence au prochain tour".to_string()
        }
        Err(pourquoi) => {
            s.etat.etat = Etat::SiteChange;
            s.etat.suspendue = true;
            format!(
                "⚠ « {} » {pourquoi} : jamais en surveillance — sa surveillance est SUSPENDUE (`ecran api surveiller {} \
                 --arreter`, ou garde une lecture sous ce nom puis `--reprendre`)",
                g.nom, g.nom
            )
        }
    };
    ecrire(racine, &f)?;
    Ok(Some(t))
}

// ---------------------------------------------------------------------------------------------------------------
// `surveillances` : la liste.

/// « depuis 3 j », « depuis 2 h », « depuis 12 min ».
fn depuis(h: &Horloge, local: &str) -> String {
    let Some(t) = instant_local(h, local) else { return String::new() };
    let s = (h.epoch - t).max(0.0);
    if s >= 86_400.0 {
        format!(" depuis {} j", (s / 86_400.0) as u64)
    } else if s >= 3600.0 {
        format!(" depuis {} h", (s / 3600.0) as u64)
    } else {
        format!(" depuis {} min", (s / 60.0) as u64)
    }
}

/// Pour l'AFFICHAGE à un lecteur à qui les valeurs de certains sites ne vont pas (`retenue(s)` : un site personnel,
/// un agent en ligne — relecture finale du 04/12) : « calme », « du nouveau » et « condition remplie » disent ce que
/// vaut la réponse, la condition et les champs étant choisis par qui pose la surveillance. Dans CETTE copie (jamais
/// sur le disque), ils deviennent [`Etat::Retenu`] ; les états de marche (à reconnecter, site changé, en pause…)
/// restent dits.
pub fn retenir(f: &mut Fichier, retenue: impl Fn(&Surveillance) -> bool) {
    let dit_la_reponse = |e: Etat| matches!(e, Etat::Calme | Etat::DuNouveau | Etat::ConditionRemplie);
    for s in f.surveillances.iter_mut().filter(|s| dit_la_reponse(s.etat.etat)) {
        if retenue(s) {
            s.etat.etat = Etat::Retenu;
            s.etat.depuis.clear();
        }
    }
}

/// Une ligne par surveillance : nom, rythme, dernière relance (heure et issue), état, prochaine. Aucune valeur.
pub fn lignes(f: &Fichier, h: &Horloge) -> Vec<String> {
    let mut v = vec![];
    for s in &f.surveillances {
        let derniere = match &s.etat.derniere {
            Some(d) => format!("dernière {} ({})", jour_heure(d), s.etat.issue.replace('_', " ")),
            None => "jamais relancée".into(),
        };
        let etat = if s.etat.pause {
            "en pause (à la main : `--reprendre`)".to_string()
        } else if s.etat.suspendue && s.etat.etat == Etat::SiteChange {
            "suspendue : son appel gardé n'est plus une lecture sûre hors des sites à relancer à la main (`--reprendre` une \
             fois corrigé)"
                .to_string()
        } else if s.etat.suspendue {
            format!("suspendue après {} échecs (`--reprendre`)", s.etat.echecs)
        } else if s.etat.etat == Etat::Calme {
            format!("calme{}", depuis(h, &s.etat.depuis))
        } else if s.etat.etat == Etat::Injoignable {
            format!("injoignable ({} échec(s) de suite)", s.etat.echecs)
        } else if s.etat.etat == Etat::DuNouveau && s.etat.nouveaux_de_suite >= NOUVEAUX_DE_SUITE_MAX {
            "du nouveau à chaque relance (notification « du nouveau » coupée : précise --champ, --volatil ou --quand)".to_string()
        } else if s.etat.etat == Etat::ProfilFerme {
            format!("navigateur de son profil fermé (`ecran api relancer {}` dit lequel ouvrir)", s.nom)
        } else {
            s.etat.etat.texte().to_string()
        };
        let prochaine = if s.etat.pause || s.etat.suspendue {
            "aucune".to_string()
        } else if s.etat.prochaine <= h.epoch {
            if permis(s, &h.local) {
                "au prochain tour".into()
            } else {
                "dès les heures permises".into()
            }
        } else {
            h.quand(s.etat.prochaine)
        };
        let mut params = if s.params.is_empty() { String::new() } else { format!(" · paramètres : {}", s.noms().join(", ")) };
        // Un champ ignoré d'office (il bougeait tout seul) est NOMMÉ : ce que la surveillance ne dit plus.
        if !s.volatils_d_office.is_empty() {
            params.push_str(&format!(
                " · ignoré d'office : {} (pour le suivre de nouveau : repose la surveillance)",
                s.volatils_d_office.join(", ")
            ));
        }
        v.push(format!(
            "  {} — {} · {derniere} · {etat} · prochaine : {prochaine} · « {} »{params}",
            s.nom,
            s.calendrier(),
            s.titre()
        ));
    }
    v
}

/// La ligne du dernier tour : « dernier tour 10:15 (rien de dû) », avec ⚠ s'il a plus de deux périodes de retard (la
/// minuterie tourne-t-elle ?).
pub fn ligne_tour(f: &Fichier, h: &Horloge) -> String {
    match (&f.dernier_tour, f.dernier_tour_epoch) {
        (Some(_), Some(t)) => {
            let retard = h.epoch - t > 2.0 * PERIODE_TOUR_S && !f.surveillances.is_empty();
            format!(
                "{}dernier tour {} ({}){}",
                if retard { "⚠ " } else { "" },
                h.quand(t),
                f.dernier_tour_issue,
                if retard { " — plus de 30 min sans tour : la minuterie pilote-ecran-surveillances.timer tourne-t-elle ?" } else { "" }
            )
        }
        _ if f.surveillances.is_empty() => "aucun tour encore".into(),
        _ => "⚠ aucun tour encore : la minuterie pilote-ecran-surveillances.timer est-elle installée ?".into(),
    }
}

/// La liste en JSON (les NOMS des paramètres, jamais leurs valeurs).
pub fn json(f: &Fichier, h: &Horloge) -> Value {
    let v: Vec<Value> = f
        .surveillances
        .iter()
        .map(|s| {
            json!({"nom": s.nom, "rythme": s.rythme, "calendrier": s.calendrier(), "heures": s.heures, "jours": s.jours,
                "champs": s.champs, "condition": s.quand.is_some(), "etiquette": s.etiquette, "titre": s.titre(),
                "volatils": s.volatils, "volatils_d_office": s.volatils_d_office, "parametres": s.noms(), "derniere": s.etat.derniere, "issue": s.etat.issue,
                "etat": s.etat.etat, "depuis": s.etat.depuis, "echecs": s.etat.echecs, "suspendue": s.etat.suspendue,
                "pause": s.etat.pause, "du_nouveau_coupe": s.etat.nouveaux_de_suite >= NOUVEAUX_DE_SUITE_MAX,
                "prochaine": s.etat.prochaine, "prochaine_local": h.local_de(s.etat.prochaine),
                "cree": s.cree, "par": s.par})
        })
        .collect();
    json!({"surveillances": v, "dernier_tour": f.dernier_tour, "dernier_tour_issue": f.dernier_tour_issue,
        "en_attente": f.en_attente.len(), "envoyees_aujourdhui": if f.envoyees.jour == h.jour() { f.envoyees.n } else { 0 },
        "plafond_atteint": plafond_atteint(f, h),
        "abandonnees_aujourdhui": if f.envoyees.jour == h.jour() { f.envoyees.ecartees } else { 0 }})
}

/// `surveillances` en texte : le résumé (nombre, dernier tour) et les lignes (une par surveillance, puis les
/// notifications en attente).
pub fn liste_texte(f: &Fichier, h: &Horloge) -> (String, Vec<String>) {
    let mut l = lignes(f, h);
    if f.envoyees.jour == h.jour() && f.envoyees.ecartees > 0 {
        l.push(format!("  ⚠ {} notification(s) abandonnée(s) aujourd'hui après {ESSAIS_NOTIF} envois ratés (ntfy ne répondait pas)", f.envoyees.ecartees));
    }
    if !f.en_attente.is_empty() && plafond_atteint(f, h) {
        l.push(format!(
            "  {} notification(s) en attente : plafond de {NOTIFS_JOUR} par jour atteint, elles partiront demain dès 8 h",
            f.en_attente.len()
        ));
    } else if !f.en_attente.is_empty() {
        l.push(format!("  {} notification(s) en attente (elles partent de 8 h à 21 h)", f.en_attente.len()));
    }
    (format!("{} surveillance(s) · {}", f.surveillances.len(), ligne_tour(f, h)), l)
}

// ---------------------------------------------------------------------------------------------------------------
// Ce que les commandes des deux plateformes font de même : poser, mettre en pause, reprendre, arrêter.

/// Pose (ou remplace) la surveillance `s` après sa référence `r` : la prochaine relance (sans référence : au prochain
/// tour, qui la prendra), l'écriture sous le verrou. Rend le résumé de la commande (aucune valeur).
pub fn poser(racine: &Path, mut s: Surveillance, r: &Reference, h: &Horloge, alea: f64) -> Result<(Surveillance, String), String> {
    s.etat.prochaine = if r.conforme { prochaine(&s, h, alea) } else { h.epoch };
    s.etat.creneau = if r.conforme { creneau(&s, h, s.etat.prochaine) } else { String::new() };
    let Some(_v) = verrouiller(racine, Duration::from_secs(10))? else {
        return Err("un tour de surveillance est en cours : rien n'est posé — relance la même commande dans une minute".into());
    };
    let mut f = lire(racine)?;
    f.surveillances.retain(|x| !x.nom.eq_ignore_ascii_case(&s.nom));
    f.surveillances.push(s.clone());
    f.surveillances.sort_by_key(|x| x.nom.to_lowercase());
    ecrire(racine, &f)?;
    let mut m = vec![format!("surveillance « {} » posée : {}", s.nom, s.calendrier())];
    if r.conforme {
        m.push(format!("référence prise ({})", r.raison));
        if !s.volatils.is_empty() {
            m.push(format!("ignorés : {}", s.volatils.join(", ")));
        }
        if r.condition == Some(true) {
            m.push("condition déjà remplie (pas de notification pour elle)".into());
        }
        m.extend(r.avis.iter().cloned());
    } else {
        m.push(format!("⚠ référence NON prise ({}) : le prochain tour la prendra", r.raison));
    }
    m.push(format!("notification : « {} »", s.titre()));
    Ok((s, m.join(" · ")))
}

/// `surveiller NOM --pause|--reprendre|--arreter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geste {
    Pause,
    Reprendre,
    Arreter,
}

impl Geste {
    pub fn option(self) -> &'static str {
        match self {
            Geste::Pause => "--pause",
            Geste::Reprendre => "--reprendre",
            Geste::Arreter => "--arreter",
        }
    }
}

/// Un geste sur une surveillance, sous le verrou : rend le résumé et la capture de son appel (le dossier lisible à
/// refaire après un arrêt). `Err((introuvable, raison))` : rien n'est changé.
pub fn geste(racine: &Path, nom: &str, g: Geste) -> Result<(String, String), (bool, String)> {
    let Some(_v) = verrouiller(racine, Duration::from_secs(10)).map_err(|m| (false, m))? else {
        return Err((false, "un tour de surveillance est en cours : rien n'est changé — relance la même commande dans une minute".into()));
    };
    let mut f = lire(racine).map_err(|m| (false, m))?;
    let Some(s) = f.trouver_mut(nom) else {
        return Err((true, format!("aucune surveillance « {} » — rien n'est changé", court(nom, 40))));
    };
    let (n, capture) = (s.nom.clone(), s.capture.clone());
    let resume = match g {
        Geste::Arreter => {
            f.surveillances.retain(|x| !x.nom.eq_ignore_ascii_case(&n));
            format!("surveillance « {n} » arrêtée (son relevé reste pour `relancer {n} --comparer`)")
        }
        Geste::Pause => {
            s.etat.pause = true;
            format!("surveillance « {n} » en pause (`--reprendre` pour la reprendre)")
        }
        Geste::Reprendre => {
            s.etat.pause = false;
            s.etat.suspendue = false;
            s.etat.echecs = 0;
            s.etat.notifie.clear();
            s.etat.prochaine = 0.0;
            s.etat.creneau.clear();
            format!("surveillance « {n} » reprise : relancée au prochain tour")
        }
    };
    ecrire(racine, &f).map_err(|m| (false, format!("rien n'est changé : {m}")))?;
    Ok((resume, capture))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(local: &str) -> Horloge {
        // Une horloge à l'heure de Paris en hiver (UTC+1).
        let epoch = secondes_civiles(local).unwrap() as f64 - 3600.0;
        Horloge { epoch, local: local.to_string() }
    }

    fn s(rythme: Rythme) -> Surveillance {
        Surveillance {
            nom: "colis".into(),
            rythme,
            rang: 1,
            ..Default::default()
        }
    }

    /// La table des transitions : une notification par changement, jamais de rafale.
    #[test]
    fn transitions_une_notification_par_changement() {
        let mut x = s(Rythme::default());
        let l = "2026-12-04T10:00:00";
        let conforme = |nouveau| Fin::Conforme { nouveau, condition: None, annonce: Annonce::Ordinaire };
        assert_eq!(appliquer(&mut x, &conforme(false), "conforme", l), None, "référence : calme");
        assert_eq!(x.etat.etat, Etat::Calme);
        assert_eq!(appliquer(&mut x, &conforme(true), "conforme", l), Some(TEXTE_NOUVEAU));
        assert_eq!(appliquer(&mut x, &conforme(true), "conforme", l), Some(TEXTE_NOUVEAU), "un nouveau changement");
        assert_eq!(appliquer(&mut x, &conforme(false), "conforme", l), None);
        // À reconnecter : une fois, jusqu'au prochain conforme ; la pause de la politesse ne le cache pas.
        assert_eq!(appliquer(&mut x, &Fin::SessionPerdue, "session_perdue", l), Some(TEXTE_RECONNECTER));
        for _ in 0..3 {
            assert_eq!(appliquer(&mut x, &Fin::SessionPerdue, "session_perdue", l), None);
        }
        assert_eq!(appliquer(&mut x, &Fin::Pause, "en_pause", l), None);
        assert_eq!(x.etat.etat, Etat::AReconnecter);
        assert_eq!(appliquer(&mut x, &conforme(false), "conforme", l), None);
        assert_eq!(appliquer(&mut x, &Fin::SessionPerdue, "session_perdue", l), Some(TEXTE_RECONNECTER), "après un conforme");
        // Site changé : une fois.
        assert_eq!(appliquer(&mut x, &Fin::SiteChange, "site_change", l), Some(TEXTE_SITE));
        assert_eq!(appliquer(&mut x, &Fin::SiteChange, "site_change", l), None);
        // 3 échecs de suite : suspendue, une seule notification.
        appliquer(&mut x, &conforme(false), "conforme", l);
        assert_eq!(appliquer(&mut x, &Fin::Injoignable, "injoignable", l), None);
        assert_eq!(appliquer(&mut x, &Fin::Injoignable, "injoignable", l), None);
        assert_eq!(appliquer(&mut x, &Fin::Injoignable, "injoignable", l), Some(TEXTE_SUSPENDUE));
        assert!(x.etat.suspendue && x.etat.etat == Etat::Suspendue);
        assert_eq!(appliquer(&mut x, &Fin::Injoignable, "injoignable", l), None);
        assert!(!due(&x, &h("2026-12-05T10:00:00")), "suspendue : jamais due");
        // La condition : fausse → vraie une fois ; la retombée est silencieuse.
        let mut y = s(Rythme::default());
        let cond = |v| Fin::Conforme { nouveau: true, condition: Some(v), annonce: Annonce::Ordinaire };
        assert_eq!(appliquer(&mut y, &cond(false), "conforme", l), None, "fausse : rien, même si la réponse change");
        assert_eq!(appliquer(&mut y, &cond(true), "conforme", l), Some(TEXTE_CONDITION));
        assert_eq!(appliquer(&mut y, &cond(true), "conforme", l), None);
        assert_eq!(appliquer(&mut y, &cond(false), "conforme", l), None);
        assert_eq!(y.etat.etat, Etat::Calme);
        assert_eq!(appliquer(&mut y, &cond(true), "conforme", l), Some(TEXTE_CONDITION), "une nouvelle fois");
        assert_eq!(appliquer(&mut y, &Fin::NavigateurFerme, "navigateur_ferme", l), None, "par le tour, une par jour");
        assert_eq!(appliquer(&mut y, &Fin::ProfilFerme, "profil_ferme", l), Some(TEXTE_PROFIL));
        assert_eq!(appliquer(&mut y, &Fin::ProfilFerme, "profil_ferme", l), None, "une fois");
        assert_eq!(y.etat.etat, Etat::ProfilFerme);
    }

    /// Le plafond du jour et les heures : 20 par jour, rien la nuit (gardé jusqu'au matin), pas de doublon.
    #[test]
    fn plafond_du_jour_et_heures() {
        let mut f = Fichier::default();
        for i in 0..25 {
            mettre_en_attente(&mut f, &format!("Surveillance {i}"), TEXTE_NOUVEAU, "x", "2026-12-04T03:00:00");
        }
        mettre_en_attente(&mut f, "Surveillance 0", TEXTE_NOUVEAU, "x", "2026-12-04T03:10:00");
        assert_eq!(f.en_attente.len(), 25, "pas de doublon");
        assert!(a_envoyer(&mut f, "2026-12-04T03:15:00").is_empty(), "la nuit : gardées");
        assert!(a_envoyer(&mut f, "2026-12-04T21:00:00").is_empty(), "21 h : fermé");
        assert_eq!(a_envoyer(&mut f, "2026-12-04T08:00:00").len(), 20);
        // Relecture finale du 04/12 (C23) : ce qui dépasse le plafond n'est plus jeté — il attend le lendemain.
        assert_eq!((f.envoyees.n, f.envoyees.ecartees, f.en_attente.len()), (20, 0, 5));
        mettre_en_attente(&mut f, "Surveillance colis", TEXTE_CONDITION, "colis", "2026-12-04T09:00:00");
        assert!(a_envoyer(&mut f, "2026-12-04T09:00:00").is_empty(), "plafond atteint");
        assert_eq!(f.en_attente.len(), 6, "la condition d'une AUTRE surveillance n'est pas perdue");
        let h9 = h("2026-12-04T09:00:00");
        let (_, l) = liste_texte(&f, &h9);
        assert!(l.last().unwrap().contains("6 notification(s) en attente") && l.last().unwrap().contains("plafond de 20 par jour atteint"), "{l:?}");
        assert_eq!((json(&f, &h9)["en_attente"].as_u64(), json(&f, &h9)["plafond_atteint"].as_bool()), (Some(6), Some(true)));
        let partis = a_envoyer(&mut f, "2026-12-05T08:00:00");
        assert_eq!(partis.len(), 6, "le lendemain à 8 h : les plus anciennes d'abord");
        assert_eq!((partis[5].titre.as_str(), partis[5].texte.as_str()), ("Surveillance colis", TEXTE_CONDITION));
        assert_eq!((f.envoyees.n, f.en_attente.len()), (6, 0));
        assert_eq!(json(&f, &h("2026-12-05T08:00:00"))["plafond_atteint"].as_bool(), Some(false));
    }

    /// `due` et `prochaine`, horloge injectée : heures (8-20 → 8 h à 19 h 59), jours, `--a`, aléa borné.
    #[test]
    fn due_heures_jours_a_et_alea() {
        let mut x = s(Rythme::Toutes { toutes_min: 60 });
        x.heures = Some([8, 20]);
        assert!(due(&x, &h("2026-12-04T08:00:00")) && due(&x, &h("2026-12-04T19:59:00")));
        assert!(!due(&x, &h("2026-12-04T07:59:00")) && !due(&x, &h("2026-12-04T20:00:00")));
        x.jours = lire_jours("lun-ven").unwrap();
        assert_eq!(jour_semaine("2026-12-04"), Some(4), "le 04/12/2026 est un vendredi");
        assert!(due(&x, &h("2026-12-04T10:00:00")) && !due(&x, &h("2026-12-05T10:00:00")), "samedi : non");
        x.etat.pause = true;
        assert!(!due(&x, &h("2026-12-04T10:00:00")), "en pause");
        x.etat.pause = false;
        let t = h("2026-12-04T10:00:00");
        x.etat.prochaine = t.epoch + 1.0;
        assert!(!due(&x, &t), "pas encore l'heure");
        for alea in [0.0, 0.5, 1.0] {
            let p = prochaine(&x, &t, alea) - t.epoch;
            assert!((3240.0..=3960.0).contains(&p), "60 min ± 10 % : {p}");
        }
        // `--a 9h,14h30` : la prochaine des heures, un jour permis, plus 0 à 5 min.
        let mut a = s(Rythme::A { a: lire_a("14h30,9h").unwrap() });
        assert_eq!(a.rythme, Rythme::A { a: vec!["09:00".into(), "14:30".into()] });
        assert_eq!(t.local_de(prochaine(&a, &t, 0.0)), "2026-12-04T14:30:00");
        assert_eq!(t.local_de(prochaine(&a, &h("2026-12-04T15:00:00"), 0.0)), "2026-12-05T09:00:00");
        a.jours = lire_jours("lun-ven").unwrap();
        assert_eq!(t.local_de(prochaine(&a, &h("2026-12-04T15:00:00"), 1.0)), "2026-12-07T09:05:00", "lundi, + 5 min");
        assert_eq!(a.calendrier(), "à 9 h, 14 h 30, du lundi au vendredi");
    }

    #[test]
    fn options_bornes_et_refus() {
        assert_eq!(lire_toutes("15min"), Ok(15));
        assert_eq!(lire_toutes("1h"), Ok(60));
        assert_eq!(lire_toutes("6h"), Ok(360));
        assert_eq!(lire_toutes("1j"), Ok(1440));
        assert!(lire_toutes("10min").unwrap_err().contains("15 min au moins"));
        assert!(lire_toutes("8j").is_err() && lire_toutes("h").is_err() && lire_toutes("1an").is_err());
        assert_eq!(lire_heures("8-20"), Ok([8, 20]));
        assert!(lire_heures("20-8").is_err() && lire_heures("8").is_err() && lire_heures("0-25").is_err());
        assert_eq!(lire_jours("sam-dim"), Ok(vec![5, 6]));
        assert_eq!(lire_jours("lun,mer,ven"), Ok(vec![0, 2, 4]));
        assert_eq!(lire_jours("ven-lun"), Ok(vec![0, 4, 5, 6]));
        assert_eq!(lire_jours("lun-dim"), Ok(vec![]), "tous : aucun filtre");
        assert_eq!(lire_jours("lundi,vendredi"), Ok(vec![0, 4]), "les noms entiers aussi");
        assert!(lire_jours("lxn").is_err() && lire_jours("").is_err());
        assert!(lire_a("25h").is_err() && lire_a("9h,10h,11h,12h,13h,14h,15h").is_err());
        assert!(etiquette_valide("colis") && etiquette_valide("colis-2") && !etiquette_valide("Colis"));
        assert!(!etiquette_valide("") && !etiquette_valide("a b") && !etiquette_valide(&"x".repeat(21)));
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let c = Communes::default();
        let (n, o) = lire_ligne("surveiller", &v(&["colis", "--toutes", "1h", "--quand", "a == b", "--etiquette", "colis"]), &c).unwrap();
        assert_eq!((n.as_deref(), o.toutes.as_deref(), o.etiquette.as_deref()), (Some("colis"), Some("1h"), Some("colis")));
        for (ligne, attendu) in [
            (&["colis"][..], "le rythme manque"),
            (&["colis", "--toutes", "5min"], "15 min au moins"),
            (&["colis", "--toutes", "1h", "--a", "9h"], "pas les deux"),
            (&["colis", "--a", "9h", "--heures", "8-20"], "--heures va avec --toutes"),
            (&["colis", "--toutes", "1h", "--etiquette", "Colis!"], "--etiquette"),
            (&["colis", "--pause", "--arreter"], "un seul"),
            (&["colis", "--pause", "--toutes", "1h"], "aucune autre option"),
            (&["colis", "--toutes"], "attend une valeur"),
            (&["colis", "--toutes", "1h", "--inconnue"], "option non reconnue pour api : --inconnue"),
            (&["a", "b", "--toutes", "1h"], "un seul nom"),
        ] {
            let e = lire_ligne("surveiller", &v(ligne), &c).unwrap_err();
            assert!(e.contains(attendu), "{ligne:?} : {e}");
        }
        let e = lire_ligne("surveiller", &v(&["colis", "--toutes", "1h"]), &Communes { ecrire: true, ..Default::default() }).unwrap_err();
        assert!(e.contains("jamais d'écriture automatique"), "{e}");
        assert!(lire_ligne("surveillances", &v(&["--tour"]), &c).unwrap().1.tour);
        assert!(lire_ligne("surveillances", &v(&["colis"]), &c).is_err());
        assert_eq!(lire_ligne("connexion", &v(&["colis"]), &c).unwrap().0.as_deref(), Some("colis"));
        let e = lire_ligne("connexion", &v(&["colis"]), &Communes { autre: Some("--brut"), ..Default::default() }).unwrap_err();
        assert_eq!(e, "--brut ne va pas avec `api connexion`");
    }

    /// `--quand` : accents et casse, virgule décimale, existe et absent, `*`, 5 termes au plus, erreurs sans valeur.
    #[test]
    fn langage_quand() {
        let v = json!({"evenements": [{"code": "LIV", "lieu": "Boîte aux lettres"}, {"code": "PEC"}],
            "montant": "12,50", "total": 3, "ok": true, "rien": null, "date": "2026-12-04"});
        let q = |s: &str| evaluer(&analyser_quand(s).unwrap_or_else(|e| panic!("{s} : {e}")), &v);
        assert!(q("evenements.0.code == LIV") && q("evenements.0.code == 'liv'"));
        assert!(q("evenements.0.lieu == 'boite aux lettres'"), "accents ignorés");
        assert!(q("evenements.0.lieu contient LETTRES"));
        assert!(q("montant >= 12,5") && q("montant < 12.6") && !q("montant > 13"));
        assert!(q("total == 3") && q("total != 4") && q("ok == vrai") && q("rien == null"));
        assert!(q("evenements.*.code == PEC"), "un élément suffit");
        assert!(q("evenements.1.code existe") && q("evenements.1.lieu absent") && q("inconnu absent"));
        assert!(!q("inconnu == 3") && !q("inconnu existe") && !q("rien existe"));
        assert!(q("date >= 2026-12-01 et date < 2027-01-01"), "des dates ISO, comparées en texte");
        assert!(q("evenements.0.code == LIV et total == 3") && !q("evenements.0.code == LIV et total == 4"));
        assert!(q("evenements.0.lieu == Boîte aux lettres"), "un texte nu de plusieurs mots");
        // Relecture finale du 04/12 (C45) : `!=` tient un `null` et une clé manquante pour ABSENTS, comme `existe` — un
        // `null` passager du site rendait `statut != 'en cours'` vrai (« condition remplie »), et sous `*` un élément
        // sans la clé suffisait.
        assert!(!q("rien != 3") && !q("rien != 'en cours'") && !q("rien != vrai") && !q("inconnu != 3"));
        assert!(!q("rien != null") && q("total != null") && q("rien == null"), "`!= null` : la valeur existe");
        assert!(!q("evenements.*.lieu != 'Boîte aux lettres'"), "le seul élément qui a la clé est égal");
        assert!(q("evenements.*.code != LIV"), "un élément a la clé et diffère (PEC)");
        let sans_code = json!({"statut": null, "evenements": [{"code": "LIV"}, {"libelle": "sans code"}, {"code": null}]});
        let q2 = |s: &str| evaluer(&analyser_quand(s).unwrap(), &sans_code);
        assert!(!q2("statut != 'en cours'") && !q2("evenements.*.code != LIV"));
        for (s, attendu) in [
            ("a == 1 ou b == 2", "pas de « ou »"),
            ("(a == 1)", "pas de parenthèses"),
            ("a ~= 1", "opérateur inconnu"),
            ("a ==", "la valeur manque"),
            ("a existe 3", "rien après"),
            ("a", "un opérateur manque"),
            ("a == 1 et", "terme 2 vide"),
            ("a == 'x", "apostrophe non fermée"),
            ("a.{b,c} == 1", "pas d'accolades"),
            ("a < vrai", "nombres ou des textes"),
            ("a == 1 et b == 2 et c == 3 et d == 4 et e == 5 et f == 6", "5 termes au plus"),
        ] {
            let e = analyser_quand(s).unwrap_err();
            assert!(e.contains(attendu), "{s} : {e}");
        }
        let e = analyser_quand("total ~= 3400935955838").unwrap_err();
        assert!(!e.contains("3400935955838"), "jamais une valeur : {e}");
    }

    /// Relecture finale du 04/12 (C26) : `<`, `>`, `<=`, `>=` lisent un montant écrit avec sa devise ou son unité
    /// (`42,10 €` n'était pas un nombre : la condition ne devenait jamais vraie) ; `==` reste strict.
    #[test]
    fn quand_lit_un_montant_avec_sa_devise() {
        let v = json!({"solde": "42,10 €", "solde2": "42,10\u{a0}€", "prix": "42,10 EUR", "montant": "1 234,56 €",
            "stock": "12 unités", "taux": "65 %", "devant": "€ 42,10", "date": "2026-12-04", "adresse": "12 rue du Banc",
            "heure": "10h30", "nu": 42.1});
        let q = |s: &str| evaluer(&analyser_quand(s).unwrap_or_else(|e| panic!("{s} : {e}")), &v);
        for vrai in ["solde < 50", "solde2 < 50", "prix < 50", "montant >= 100", "stock > 0", "taux > 50", "devant <= 42,1",
            "solde < 50 €", "solde >= '42,10 €'", "nu < 50 €", "montant > 1 000 €"] {
            assert!(q(vrai), "{vrai}");
        }
        for faux in ["solde > 50", "montant < 100", "stock > 12", "solde > 50 €"] {
            assert!(!q(faux), "{faux}");
        }
        // La tolérance ne déborde pas : une date reste un texte, une adresse n'est pas un nombre, `==` reste strict.
        assert!(q("date >= 2026-12-01 et date < 2027-01-01") && !q("date < 2026"));
        assert!(!q("adresse == 12") && !q("adresse > 5") && !q("adresse < 50") && !q("heure > 5"));
        assert!(!q("solde == 42,1") && q("solde == '42,10 €'") && !q("stock == 12"));
    }

    /// C26, à la pose : un terme qui ne peut pas être jugé sur la réponse de référence est dit (son rang et son
    /// chemin, jamais une valeur) ; la pose reste acceptée (un chemin absent est légitime : une liste encore vide).
    #[test]
    fn poser_avertit_d_un_terme_injugeable() {
        let r = bac("quand-avis");
        garde(&r);
        let mut m = Essai::new("2026-12-04T09:00:00");
        let o = Options { toutes: Some("1h".into()), quand: Some("solde < 50 et soldes existe et code == LIV".into()), ..Default::default() };
        let mut x = nouvelle(&r, "colis", &o, &Communes::default(), &[], "claude", &m.h.local, 1).unwrap();
        m.repondre(json!({"solde": "abc-secret", "code": "PEC"}), "conforme");
        m.repondre(json!({"solde": "abc-secret", "code": "PEC"}), "conforme");
        let reference = prendre_reference(&r, &mut x, &mut m);
        assert!(reference.conforme && reference.condition == Some(false), "{reference:?}");
        let (_, resume) = poser(&r, x, &reference, &m.h, 0.5).unwrap();
        assert!(resume.contains("⚠ terme 1 (solde) : pas un nombre dans la réponse de référence"), "{resume}");
        assert!(resume.contains("⚠ terme 2 (soldes) : chemin absent de la réponse de référence"), "{resume}");
        assert!(!resume.contains("terme 3") && !resume.contains("abc-secret") && !resume.contains("PEC"), "{resume}");
        // Un montant avec sa devise se juge : aucun avis.
        let q = analyser_quand("solde < 50 et total absent").unwrap();
        assert!(avis_quand(&q, &json!({"solde": "80,00 €"})).is_empty());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// L'issue d'une relance, d'après la réponse du service.
    #[test]
    fn classer_les_issues() {
        let env = |r: &str| Enveloppe { resume: r.into(), ..Enveloppe::pour("api") };
        let c = |d: Value| Some(json!({"donnees": d}));
        assert_eq!(classer(&env(""), c(json!({"verdict": "conforme"})).as_ref(), 0), Issue::Conforme);
        assert_eq!(classer(&env(""), c(json!({"verdict": "session_perdue"})).as_ref(), 2), Issue::SessionPerdue);
        assert_eq!(classer(&env(""), c(json!({"verdict": "bloque"})).as_ref(), 2), Issue::Pause(None));
        assert_eq!(classer(&env(""), c(json!({"verdict": "forme_changee"})).as_ref(), 2), Issue::SiteChange);
        assert_eq!(classer(&env(""), c(json!({"verdict": "erreur_site"})).as_ref(), 2), Issue::Injoignable);
        assert_eq!(classer(&env(""), c(json!({"politesse": "x", "jusqu": 5.0, "verdict": null})).as_ref(), 2), Issue::Pause(Some(5.0)));
        let ferme = env("aucun navigateur d'agent n'est ouvert : l'appel gardé « colis » part… — rien n'est parti");
        assert_eq!(classer(&ferme, Some(&json!({"resume": ferme.resume})), 2), Issue::NavigateurFerme);
        // C36 : le refus de profil a son issue, qui n'arrête pas le reste du tour.
        let profil = env(&super::super::refus_profil("appel gardé « colis »", "jetable", "http://127.0.0.1:8000", None).0);
        assert_eq!(classer(&profil, Some(&json!({"resume": profil.resume})), 2), Issue::ProfilFerme);
        assert_eq!(classer(&env("STOP"), None, 3), Issue::Stop);
        assert_eq!(classer(&env("réservé"), None, 4), Issue::Reserve);
        assert!(matches!(classer(&env("service injoignable : rien n'est parti"), None, 1), Issue::Interne(_)));
        let efface = env("l'appel gardé « colis » se relit dans la capture X, qui a été effacée — rien n'est parti");
        assert_eq!(classer(&efface, Some(&json!({})), 2), Issue::SiteChange);
    }

    fn bac(nom: &str) -> PathBuf {
        let t = std::env::temp_dir().join(format!("ecran-surveillance-{nom}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        t
    }

    /// Relecture finale du 04/12 (essais intermittents de `cargo test`, un passage sur neuf) : le verrou n'était rendu
    /// que par la fermeture du fichier. Un processus lancé au même instant par un autre fil (ici `python3`, par les
    /// essais de `dossier.rs`) garde, entre sa naissance et son `exec`, une copie du descripteur — donc le verrou :
    /// le tour suivant lisait « un tour est déjà en cours » alors qu'aucun ne l'était. La copie est jouée ici par
    /// `try_clone` : le verrou lâché se reprend aussitôt, même si une copie du descripteur vit encore.
    #[test]
    fn le_verrou_lache_se_reprend_meme_si_une_copie_du_descripteur_vit() {
        let r = bac("verrou-copie");
        let v = verrouiller(&r, Duration::ZERO).unwrap().expect("libre");
        let copie = v.0.try_clone().expect("copie du descripteur");
        assert!(verrouiller(&r, Duration::ZERO).unwrap().is_none(), "tenu : un tour à la fois");
        drop(v);
        assert!(verrouiller(&r, Duration::ZERO).unwrap().is_some(), "lâché : repris aussitôt, la copie ne le tient pas");
        drop(copie);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Relecture finale du 04/12 (C5) : pour un lecteur à qui les valeurs d'un site ne vont pas, « calme », « du
    /// nouveau » et « condition remplie » ne se disent pas (la condition est choisie par qui pose la surveillance : un
    /// oracle sur la réponse) ; les états de marche restent dits ; rien n'est changé sur le disque.
    #[test]
    fn etat_retenu_a_l_affichage() {
        let hh = h("2026-12-04T12:00:00");
        let une = |nom: &str, etat: Etat| Surveillance {
            nom: nom.into(),
            rythme: Rythme::Toutes { toutes_min: 60 },
            quand: Some("solde > 1000".into()),
            etat: Suivi { etat, depuis: "2026-12-04T09:00:00".into(), issue: "conforme".into(), ..Default::default() },
            ..Default::default()
        };
        let depart = Fichier {
            surveillances: vec![
                une("impots", Etat::ConditionRemplie),
                une("ameli", Etat::DuNouveau),
                une("mutuelle", Etat::Calme),
                une("perdu", Etat::AReconnecter),
                une("colis", Etat::ConditionRemplie),
            ],
            ..Default::default()
        };
        let mut f = depart.clone();
        retenir(&mut f, |s| s.nom != "colis");
        let (l, j) = (lignes(&f, &hh), json(&f, &hh));
        for (i, nom) in ["impots", "ameli", "mutuelle"].iter().enumerate() {
            assert!(l[i].contains(nom) && l[i].contains("état retenu"), "{}", l[i]);
            assert!(!l[i].contains("condition remplie") && !l[i].contains("du nouveau") && !l[i].contains("calme"), "{}", l[i]);
            assert_eq!((&j["surveillances"][i]["etat"], &j["surveillances"][i]["depuis"]), (&json!("retenu"), &json!("")));
        }
        // Les trois lignes retenues sont identiques au nom près : rien ne distingue une condition vraie d'une fausse.
        assert_eq!(l[0].replace("impots", "x"), l[1].replace("ameli", "x"));
        assert_eq!(l[0].replace("impots", "x"), l[2].replace("mutuelle", "x"));
        assert!(l[3].contains("à reconnecter"), "un état de marche reste dit : {}", l[3]);
        assert!(l[4].contains("condition remplie") && j["surveillances"][4]["etat"] == "condition_remplie", "un site ordinaire : {}", l[4]);
        assert_eq!(depart.surveillances[0].etat.etat, Etat::ConditionRemplie, "la copie seule est changée");
    }

    /// Stockage privé (0600, 0700), relevés, verrou d'un tour, `oublier`.
    #[test]
    fn stockage_prive_et_verrou() {
        let r = bac("stockage");
        let mut f = Fichier::default();
        f.surveillances.push(Surveillance { params: vec![("cip".into(), "3400935955838".into())], ..s(Rythme::default()) });
        ecrire(&r, &f).unwrap();
        assert_eq!(lire(&r).unwrap(), f);
        let d = json!({"corps": "{\"a\":1}", "type": "application/json", "verdict": "conforme", "capture": "c", "numero": 3});
        let p = ecrire_releve(&r, "Colis", &Releve::depuis(&d, "2026-12-04T10:00:00", &["genere_a".into()])).unwrap();
        assert!(p.ends_with("releves/colis.json"));
        assert_eq!(lire_releve(&r, "colis").unwrap().contenu(), Contenu::Json(json!({"a": 1})));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&r.join(FICHIER)), 0o600);
            assert_eq!(mode(&p), 0o600);
            assert_eq!(mode(&r.join(RELEVES)), 0o700);
            assert_eq!(mode(&r), 0o700);
        }
        assert!(!r.join("surveillances.tmp").exists() && !r.join(RELEVES).join("colis.tmp").exists());
        let v = verrouiller(&r, Duration::ZERO).unwrap();
        assert!(v.is_some());
        assert!(verrouiller(&r, Duration::from_millis(150)).unwrap().is_none(), "un tour à la fois");
        drop(v);
        assert_eq!(oublier(&r, "colis").unwrap().as_deref(), Some("sa surveillance et son relevé effacés"));
        assert!(lire(&r).unwrap().surveillances.is_empty() && lire_releve(&r, "colis").is_none());
        assert_eq!(oublier(&r, "colis").unwrap(), None);
        assert!(lire_releve(&r, "../x").is_none() && ecrire_releve(&r, "../x", &Releve::default()).is_err());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Des moyens d'essai : une boutique en mémoire, un journal et des notifications en mémoire.
    struct Essai {
        h: Horloge,
        reponses: Vec<(Enveloppe, Option<Value>, i32)>,
        relances: usize,
        notifiees: Vec<Notification>,
        journal: Vec<String>,
        stop: Option<String>,
        reserve: Option<String>,
        actif: Option<String>,
        capture: bool,
        navigateur: Option<bool>,
        manuels: Vec<String>,
        fermes: usize,
        rendu: bool,
        /// Ce qui arrive pendant une relance (un agent réserve, Félix revient, une capture démarre).
        pendant: Option<fn(&mut Essai)>,
        /// ntfy ne répond pas (la raison rendue par `notifier`).
        panne_ntfy: Option<&'static str>,
    }

    impl Essai {
        fn new(local: &str) -> Essai {
            Essai {
                h: h(local),
                reponses: vec![],
                relances: 0,
                notifiees: vec![],
                journal: vec![],
                stop: None,
                reserve: None,
                actif: None,
                capture: false,
                navigateur: Some(true),
                manuels: vec![],
                fermes: 0,
                rendu: false,
                pendant: None,
                panne_ntfy: None,
            }
        }

        fn repondre(&mut self, corps: Value, verdict: &str) {
            let code = if verdict == "conforme" { 0 } else { 2 };
            let mut env = Enveloppe::pour("api");
            env.code_sortie = Code::depuis(code as u8);
            let d = json!({"corps": corps.to_string(), "type": "application/json", "verdict": verdict,
                "capture": "20261204-090000-colis", "numero": 4, "onglet_ouvert": true, "onglet": 3, "navigateur": 9535});
            self.reponses.push((env, Some(json!({"donnees": d})), code));
        }
    }

    impl Moyens for Essai {
        fn horloge(&mut self) -> Horloge {
            self.h.clone()
        }
        fn alea(&mut self) -> f64 {
            0.5
        }
        fn stop(&mut self) -> Option<String> {
            self.stop.clone()
        }
        fn reserve_par(&mut self) -> Option<String> {
            self.reserve.clone()
        }
        fn felix_actif(&mut self) -> Option<String> {
            self.actif.clone()
        }
        fn capture_en_cours(&mut self) -> Result<bool, String> {
            Ok(self.capture)
        }
        fn navigateur_d_agent(&mut self) -> Option<bool> {
            self.navigateur
        }
        fn sites_manuels(&mut self) -> Vec<String> {
            self.manuels.clone()
        }
        fn relancer(&mut self, _s: &Surveillance) -> (Enveloppe, Option<Value>, i32) {
            self.relances += 1;
            if let Some(f) = self.pendant {
                f(self);
            }
            self.reponses.remove(0)
        }
        fn fermer_onglet(&mut self, _d: &Value) -> Option<String> {
            self.fermes += 1;
            None
        }
        fn notifier(&mut self, n: &Notification) -> Result<(), String> {
            if let Some(p) = self.panne_ntfy {
                return Err(p.to_string());
            }
            self.notifiees.push(n.clone());
            Ok(())
        }
        fn journal(&mut self, commande: &str, args: &[String], code: i32) {
            self.journal.push(format!("{commande} {} {code}", args.join(" ")));
        }
        fn rendre(&mut self) {
            self.rendu = true;
        }
        fn attendre(&mut self, _d: Duration) {}
    }

    fn garde(r: &Path) {
        let g = Garde {
            nom: "colis".into(),
            capture: "20261204-090000-colis".into(),
            numero: 4,
            methode: "GET".into(),
            modele: "http://127.0.0.1:8000/api/suivi".into(),
            origine: "http://127.0.0.1:8000".into(),
            ..Default::default()
        };
        super::super::ecrire_garde(r, &g, true).unwrap();
    }

    /// Le tour, de bout en bout sur des moyens d'essai : référence, volatils, du nouveau, condition, reconnexion,
    /// navigateur fermé, et ce qui l'empêche (rien de dû, STOP, réservé, Félix actif, capture en cours).
    #[test]
    fn tour_de_bout_en_bout() {
        let r = bac("tour");
        garde(&r);
        let mut m = Essai::new("2026-12-04T10:00:00");
        let o = Options { toutes: Some("1h".into()), etiquette: Some("colis".into()), ..Default::default() };
        let mut x = nouvelle(&r, "colis", &o, &Communes::default(), &[], "claude", &m.h.local, 1).unwrap();
        m.repondre(json!({"genere_a": "10:00:00", "evenements": [{"id": 1, "code": "PEC"}]}), "conforme");
        m.repondre(json!({"genere_a": "10:00:05", "evenements": [{"id": 1, "code": "PEC"}]}), "conforme");
        let reference = prendre_reference(&r, &mut x, &mut m);
        assert!(reference.conforme, "{reference:?}");
        assert_eq!(reference.trouves, vec!["genere_a"]);
        assert_eq!((m.fermes, x.etat.etat), (2, Etat::Calme), "les onglets ouverts sont refermés");
        x.etat.prochaine = prochaine(&x, &m.h, 0.5);
        let mut f = Fichier::default();
        f.surveillances.push(x);
        ecrire(&r, &f).unwrap();
        // Rien de dû : rien n'est relancé ni journalisé.
        let b = tour(&r, &mut m).unwrap();
        assert_eq!((b.issue.as_str(), m.relances, m.journal.len()), ("rien de dû", 2, 0));
        // Une heure plus tard : un nouvel événement en tête → « du nouveau », sans valeur.
        m.h = h("2026-12-04T11:10:00");
        m.repondre(json!({"genere_a": "11:10:00", "evenements": [{"id": 2, "code": "LIV"}, {"id": 1, "code": "PEC"}]}), "conforme");
        let b = tour(&r, &mut m).unwrap();
        assert_eq!(b.issue, "1 relancée(s)");
        assert_eq!(m.notifiees.len(), 1);
        assert_eq!((m.notifiees[0].titre.as_str(), m.notifiees[0].texte.as_str()), ("Surveillance colis", TEXTE_NOUVEAU));
        assert!(b.lignes[0].contains("✚ 1 élément (evenements.0)") && !b.lignes[0].contains("LIV"), "{:?}", b.lignes);
        assert!(m.rendu && m.journal.iter().all(|l| !l.contains("LIV")), "{:?}", m.journal);
        // Le tour suivant, rien de changé (genere_a ignoré) : silence.
        m.h = h("2026-12-04T12:20:00");
        m.repondre(json!({"genere_a": "12:20:00", "evenements": [{"id": 2, "code": "LIV"}, {"id": 1, "code": "PEC"}]}), "conforme");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.len(), 1);
        assert_eq!(lire(&r).unwrap().surveillances[0].etat.etat, Etat::Calme);
        // Session perdue : une notification, puis silence ; la nuit, rien ne part avant 8 h.
        m.h = h("2026-12-04T22:00:00");
        m.repondre(json!({}), "session_perdue");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.len(), 1, "22 h : gardée");
        assert_eq!(lire(&r).unwrap().en_attente.len(), 1);
        m.h = h("2026-12-05T08:00:00");
        m.repondre(json!({}), "session_perdue");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.len(), 2, "le matin : partie, une seule");
        assert_eq!(m.notifiees[1].texte, TEXTE_RECONNECTER);
        // Ce qui empêche un tour : rien n'est relancé.
        let relances = m.relances;
        m.h = h("2026-12-05T09:10:00");
        m.stop = Some("souris".into());
        assert!(tour(&r, &mut m).unwrap().issue.starts_with("gelé"));
        m.stop = None;
        m.reserve = Some("codex".into());
        assert_eq!(tour(&r, &mut m).unwrap().issue, "reporté : l'écran est réservé par « codex »");
        m.reserve = None;
        m.actif = Some("écran : activité".into());
        assert!(tour(&r, &mut m).unwrap().issue.contains("Félix est actif"));
        m.actif = None;
        m.capture = true;
        assert_eq!(tour(&r, &mut m).unwrap().issue, "reporté : une capture est en cours");
        m.capture = false;
        assert_eq!(m.relances, relances);
        // Navigateur fermé : rien n'est relancé, une notification par jour.
        m.navigateur = Some(false);
        let b = tour(&r, &mut m).unwrap();
        assert_eq!((m.relances, b.issue.as_str()), (relances, "navigateur de l'agent fermé : rien n'est parti"));
        assert_eq!(m.notifiees.last().unwrap().texte, TEXTE_NAVIGATEUR);
        m.h = h("2026-12-05T10:30:00");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.iter().filter(|n| n.texte == TEXTE_NAVIGATEUR).count(), 1, "une par jour");
        let f = lire(&r).unwrap();
        assert_eq!(f.surveillances[0].etat.etat, Etat::NavigateurFerme);
        assert!(lignes(&f, &m.h)[0].contains("navigateur fermé"));
        assert!(ligne_tour(&f, &m.h).starts_with("dernier tour"));
        assert!(ligne_tour(&f, &h("2026-12-05T11:30:00")).starts_with("⚠"), "plus de 30 min sans tour");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Une surveillance « colis » posée (référence prise sur `reponse`), prête pour des tours.
    fn poser_colis(r: &Path, m: &mut Essai, o: Options, reponse: Value) {
        garde(r);
        let mut x = nouvelle(r, "colis", &o, &Communes::default(), &[], "claude", &m.h.local, 1).unwrap();
        m.repondre(reponse.clone(), "conforme");
        m.repondre(reponse, "conforme");
        assert!(prendre_reference(r, &mut x, m).conforme);
        x.etat.prochaine = prochaine(&x, &m.h, 0.5);
        let mut f = Fichier::default();
        f.surveillances.push(x);
        ecrire(r, &f).unwrap();
    }

    /// Relecture finale du 04/12 (C22) : une notification dont l'envoi échoue (ntfy muet à 8 h) reste en attente, sans
    /// être comptée dans le plafond du jour, et repart au tour suivant ; après [`ESSAIS_NOTIF`] essais, elle est
    /// abandonnée, comptée et journalisée — jamais une boucle sans fin.
    #[test]
    fn une_notification_non_partie_reste_en_attente() {
        let r = bac("ntfy-muet");
        let mut m = Essai::new("2026-12-04T22:00:00");
        let o = Options { toutes: Some("1h".into()), etiquette: Some("colis".into()), quand: Some("evenements.0.code == LIV".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"evenements": [{"id": 1, "code": "PEC"}]}));
        let livre = json!({"evenements": [{"id": 2, "code": "LIV"}, {"id": 1, "code": "PEC"}]});
        // 23 h 10 : le colis est livré ; la notification est gardée pour le matin.
        m.h = h("2026-12-04T23:10:00");
        m.repondre(livre.clone(), "conforme");
        tour(&r, &mut m).unwrap();
        assert_eq!((m.notifiees.len(), lire(&r).unwrap().en_attente.len()), (0, 1), "23 h : gardée");
        // 8 h : ntfy ne répond pas — elle reste en attente, rien n'est compté, le journal le dit sans valeur.
        m.h = h("2026-12-05T08:00:00");
        m.panne_ntfy = Some("curl : délai dépassé");
        m.repondre(livre.clone(), "conforme");
        let b = tour(&r, &mut m).unwrap();
        let f = lire(&r).unwrap();
        assert_eq!((b.notifiees, f.en_attente.len(), f.envoyees.n), (0, 1, 0), "non partie : gardée, pas comptée");
        assert_eq!(f.en_attente[0].essais, 1, "un essai par tour, pas deux");
        let lignes: Vec<&String> = m.journal.iter().filter(|l| l.contains("non partie")).collect();
        assert!(lignes.len() == 1 && lignes[0].contains("gardée") && !lignes[0].contains("LIV"), "{:?}", m.journal);
        // 8 h 20 : ntfy répond — elle part, une fois.
        m.h = h("2026-12-05T09:20:00");
        m.panne_ntfy = None;
        m.repondre(livre.clone(), "conforme");
        tour(&r, &mut m).unwrap();
        let f = lire(&r).unwrap();
        assert_eq!((m.notifiees.len(), f.en_attente.len(), f.envoyees.n), (1, 0, 1), "partie au tour suivant");
        assert_eq!(m.notifiees[0].texte, TEXTE_CONDITION);
        // La borne : ntfy muet pour de bon — abandonnée après ESSAIS_NOTIF essais, comptée, journalisée.
        let mut f = lire(&r).unwrap();
        mettre_en_attente(&mut f, "Surveillance colis", TEXTE_RECONNECTER, "colis", "2026-12-05T10:00:00");
        m.panne_ntfy = Some("curl : code 22");
        for k in 1..=ESSAIS_NOTIF {
            let mut panne = false;
            assert_eq!(envoyer(&mut f, &mut m, "2026-12-05T10:00:00", &mut panne), 0);
            assert_eq!(f.en_attente.len(), usize::from(k < ESSAIS_NOTIF), "essai {k}");
        }
        assert_eq!((f.envoyees.n, f.envoyees.ecartees), (1, 1), "abandonnée : comptée à part, pas dans les envoyées");
        assert!(m.journal.last().unwrap().contains("abandonnée"), "{:?}", m.journal.last());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// C22, le cas « du nouveau » : la notification non partie n'est pas perdue quand l'état retombe à « calme ».
    #[test]
    fn du_nouveau_non_parti_puis_calme() {
        let r = bac("ntfy-muet-nouveau");
        let mut m = Essai::new("2026-12-04T10:00:00");
        let o = Options { toutes: Some("1h".into()), etiquette: Some("colis".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"evenements": [{"id": 1, "code": "PEC"}]}));
        let livre = json!({"evenements": [{"id": 2, "code": "LIV"}, {"id": 1, "code": "PEC"}]});
        m.h = h("2026-12-04T11:10:00");
        m.panne_ntfy = Some("curl : code 6");
        m.repondre(livre.clone(), "conforme");
        tour(&r, &mut m).unwrap();
        assert_eq!(lire(&r).unwrap().en_attente.len(), 1);
        m.panne_ntfy = None;
        m.h = h("2026-12-04T12:20:00");
        m.repondre(livre, "conforme");
        tour(&r, &mut m).unwrap();
        let f = lire(&r).unwrap();
        assert_eq!((m.notifiees.len(), f.en_attente.len(), f.surveillances[0].etat.etat), (1, 0, Etat::Calme));
        assert_eq!(m.notifiees[0].texte, TEXTE_NOUVEAU);
        let _ = std::fs::remove_dir_all(&r);
    }


    /// C23 sur `tour()` : le plafond du jour atteint (une surveillance bavarde), la transition d'une AUTRE surveillance
    /// n'est pas jetée — elle part au premier tour du lendemain, une fois.
    #[test]
    fn le_plafond_ne_jette_pas_la_condition_d_une_autre() {
        let r = bac("plafond");
        let mut m = Essai::new("2026-12-04T10:00:00");
        let o = Options { toutes: Some("1h".into()), etiquette: Some("colis".into()), quand: Some("evenements.0.code == LIV".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"evenements": [{"id": 1, "code": "PEC"}]}));
        let livre = json!({"evenements": [{"id": 2, "code": "LIV"}, {"id": 1, "code": "PEC"}]});
        // Les 20 du jour sont déjà parties (une autre surveillance, bavarde).
        let mut f = lire(&r).unwrap();
        f.envoyees = Compte { jour: "2026-12-04".into(), n: NOTIFS_JOUR, ecartees: 0 };
        ecrire(&r, &f).unwrap();
        m.h = h("2026-12-04T15:10:00");
        m.repondre(livre.clone(), "conforme");
        tour(&r, &mut m).unwrap();
        let f = lire(&r).unwrap();
        assert_eq!((m.notifiees.len(), f.en_attente.len(), f.surveillances[0].etat.etat), (0, 1, Etat::ConditionRemplie));
        assert_eq!(f.en_attente[0].texte, TEXTE_CONDITION, "gardée, pas jetée");
        m.h = h("2026-12-05T08:00:00");
        m.repondre(livre.clone(), "conforme");
        tour(&r, &mut m).unwrap();
        m.h = h("2026-12-05T09:10:00");
        m.repondre(livre, "conforme");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.len(), 1, "partie le lendemain à 8 h, une seule fois");
        assert_eq!((m.notifiees[0].titre.as_str(), m.notifiees[0].texte.as_str()), ("Surveillance colis", TEXTE_CONDITION));
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Relecture finale du 04/12 (C24) : un champ qui bouge tout seul, plus lentement que les 5 s de la référence (une
    /// heure à la minute), ne notifie plus « du nouveau » à chaque tour — après [`MEMES_CHANGEMENTS_MAX`] relances de
    /// suite où les MÊMES chemins ont changé (rien d'ajouté, rien de retiré), ils sont tenus pour volatils, UNE
    /// notification le dit ; un vrai changement notifie encore.
    #[test]
    fn un_champ_qui_bouge_tout_seul_devient_volatil() {
        let r = bac("bavarde-json");
        let mut m = Essai::new("2026-12-04T09:00:00");
        let o = Options { toutes: Some("15min".into()), etiquette: Some("colis".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"solde": 10, "maj": "09:00"}));
        assert!(lire(&r).unwrap().surveillances[0].volatils.is_empty(), "les deux références étaient identiques");
        let heures = ["09:20", "09:40", "10:00", "10:20", "10:40", "11:00"];
        for hm in heures {
            m.h = h(&format!("2026-12-04T{hm}:00"));
            m.repondre(json!({"solde": 10, "maj": hm}), "conforme");
            tour(&r, &mut m).unwrap();
        }
        let textes: Vec<&str> = m.notifiees.iter().map(|n| n.texte.as_str()).collect();
        assert_eq!(textes, vec![TEXTE_NOUVEAU, TEXTE_NOUVEAU, TEXTE_VOLATILS], "puis le silence");
        let f = lire(&r).unwrap();
        assert_eq!((f.surveillances[0].volatils.clone(), f.surveillances[0].etat.etat), (vec!["maj".to_string()], Etat::Calme));
        // La correction ne rend pas aveugle : le solde change, « du nouveau ».
        m.h = h("2026-12-04T11:20:00");
        m.repondre(json!({"solde": 12, "maj": "11:20"}), "conforme");
        let b = tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.last().unwrap().texte, TEXTE_NOUVEAU);
        assert!(b.lignes[0].contains("✎ solde") && !b.lignes[0].contains("12"), "{:?}", b.lignes);
        // Des changements DIFFÉRENTS de suite (un vrai suivi qui avance) ne sont pas tenus pour volatils.
        let mut x = s(Rythme::default());
        for chemins in [vec!["a"], vec!["b"], vec!["a"], vec!["b"]] {
            let a = suite_des_nouveaux(&mut x, true, Some(chemins.into_iter().map(String::from).collect()), true);
            assert_eq!(a, Annonce::Ordinaire);
        }
        assert!(x.volatils.is_empty());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Reprise de C24. (1) Un VRAI suivi n'est plus rendu aveugle : un statut qui avance à chaque relance n'a pas
    /// l'allure d'un instant, il n'est jamais tenu pour volatil (avant : ignoré pour toujours après trois changements
    /// de suite, « calme » ensuite). (2) Un champ qui bouge tout seul MOINS vite que le rythme (« il y a 3 h », une
    /// heure sans minutes) est vu : des relances calmes entre ses changements ne remettent plus le compte à zéro.
    #[test]
    fn un_vrai_suivi_n_est_pas_aveugle_et_un_champ_lent_est_vu() {
        // (1) Le statut d'un colis change chaque jour : chaque changement se notifie, le quatrième aussi.
        let r = bac("suivi-reel");
        let mut m = Essai::new("2026-12-01T09:00:00");
        let o = Options { a: Some("9h".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"colis": {"statut": "DEPOSE"}, "commandes": [{"statut": "A"}, {"statut": "A"}]}));
        for (jour, statut) in [(2, "PRIS_EN_CHARGE"), (3, "EN_TRANSIT"), (4, "EN_LIVRAISON"), (5, "LIVRE")] {
            m.h = h(&format!("2026-12-0{jour}T09:10:00"));
            m.repondre(json!({"colis": {"statut": statut}, "commandes": [{"statut": statut}, {"statut": "A"}]}), "conforme");
            tour(&r, &mut m).unwrap();
        }
        let textes: Vec<&str> = m.notifiees.iter().map(|n| n.texte.as_str()).collect();
        assert_eq!(textes, vec![TEXTE_NOUVEAU; 4], "quatre changements, quatre « du nouveau »");
        assert!(lire(&r).unwrap().surveillances[0].volatils.is_empty(), "aucun champ ignoré d'office");
        let _ = std::fs::remove_dir_all(&r);

        // (2) « maj : il y a N h » change une relance sur quatre (toutes les 15 min) ; le solde ne change jamais.
        let r = bac("champ-lent");
        let mut m = Essai::new("2026-12-04T09:00:00");
        let o = Options { toutes: Some("15min".into()), ..Default::default() };
        poser_colis(&r, &mut m, o, json!({"solde": 10, "maj": "il y a 0 h"}));
        for quart in 1..=40u32 {
            let (heure, minute) = (9 + quart / 4, (quart % 4) * 15 + 5);
            m.h = h(&format!("2026-12-04T{heure:02}:{minute:02}:00"));
            m.repondre(json!({"solde": 10, "maj": format!("il y a {} h", quart / 4)}), "conforme");
            tour(&r, &mut m).unwrap();
        }
        let textes: Vec<&str> = m.notifiees.iter().map(|n| n.texte.as_str()).collect();
        assert_eq!(textes, vec![TEXTE_NOUVEAU, TEXTE_NOUVEAU, TEXTE_VOLATILS], "trois notifications, pas une par heure");
        let f = lire(&r).unwrap();
        assert_eq!(f.surveillances[0].volatils, vec!["maj".to_string()]);
        // Le champ ignoré d'office est NOMMÉ par `surveillances`, avec la façon de le reprendre.
        let l = lignes(&f, &m.h).join("\n");
        assert!(l.contains("ignoré d'office : maj"), "{l}");
        // Un vrai changement se dit encore.
        m.h = h("2026-12-04T19:20:00");
        m.repondre(json!({"solde": 12, "maj": "il y a 10 h"}), "conforme");
        tour(&r, &mut m).unwrap();
        assert_eq!(m.notifiees.last().unwrap().texte, TEXTE_NOUVEAU);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// C24, ce qui ne se range pas en chemins (une page HTML à jeton, une liste qui tourne) : après
    /// [`NOUVEAUX_DE_SUITE_MAX`] « du nouveau » de suite, UNE notification le dit et « du nouveau » est coupé jusqu'à
    /// une relance sans changement ; une page qui diffère déjà entre les deux relances de référence est dite à la pose
    /// et coupée d'emblée.
    #[test]
    fn une_page_qui_change_a_chaque_relance_est_coupee() {
        let r = bac("bavarde-page");
        garde(&r);
        let mut m = Essai::new("2026-12-04T09:00:00");
        let page = |m: &mut Essai, jeton: &str| {
            m.repondre(json!(null), "conforme");
            let d = &mut m.reponses.last_mut().unwrap().1.as_mut().unwrap()["donnees"];
            d["corps"] = json!(format!("<html><input type=hidden name=csrf value={jeton}>Solde 10</html>"));
            d["type"] = json!("text/html");
        };
        let o = Options { toutes: Some("1h".into()), etiquette: Some("page".into()), ..Default::default() };
        let mut x = nouvelle(&r, "colis", &o, &Communes::default(), &[], "claude", &m.h.local, 1).unwrap();
        page(&mut m, "j1");
        page(&mut m, "j2");
        let reference = prendre_reference(&r, &mut x, &mut m);
        assert!(reference.conforme && reference.avis.len() == 1 && reference.avis[0].contains("pas du JSON"), "{reference:?}");
        let (x, resume) = poser(&r, x, &reference, &m.h, 0.5).unwrap();
        assert!(resume.contains("⚠") && resume.contains("pas du JSON") && !resume.contains("j2"), "{resume}");
        for (k, hm) in ["10:10", "11:20", "12:30"].iter().enumerate() {
            m.h = h(&format!("2026-12-04T{hm}:00"));
            page(&mut m, &format!("t{k}"));
            tour(&r, &mut m).unwrap();
        }
        assert!(m.notifiees.is_empty(), "coupée d'emblée : {:?}", m.notifiees);
        let f = lire(&r).unwrap();
        assert!(lignes(&f, &m.h)[0].contains("à chaque relance"), "{:?}", lignes(&f, &m.h));
        // La page ne change plus : la coupure tombe, le changement suivant notifie.
        for (hm, jeton) in [("13:40", "t2"), ("14:50", "fin")] {
            m.h = h(&format!("2026-12-04T{hm}:00"));
            page(&mut m, jeton);
            tour(&r, &mut m).unwrap();
        }
        assert_eq!(m.notifiees.iter().map(|n| n.texte.as_str()).collect::<Vec<_>>(), vec![TEXTE_NOUVEAU]);
        // Sans avis à la pose (la page change à la minute) : UNE notification au seuil, puis le silence.
        let mut y = Surveillance { nom: x.nom.clone(), rang: 1, ..Default::default() };
        let annonces: Vec<Annonce> = (0..NOUVEAUX_DE_SUITE_MAX + 2).map(|_| suite_des_nouveaux(&mut y, true, None, false)).collect();
        let n = NOUVEAUX_DE_SUITE_MAX as usize;
        assert!(annonces[..n - 1].iter().all(|a| *a == Annonce::Ordinaire), "{annonces:?}");
        assert_eq!((annonces[n - 1], annonces[n], annonces[n + 1]), (Annonce::Texte(TEXTE_BAVARDE), Annonce::Aucune, Annonce::Aucune));
        assert_eq!(suite_des_nouveaux(&mut y, false, None, false), Annonce::Ordinaire);
        assert_eq!(suite_des_nouveaux(&mut y, true, None, false), Annonce::Ordinaire, "après une relance calme, de nouveau");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Finition du 04/12 (critique, point 6) : entre deux surveillances dues d'un même tour, tout est relu — un agent
    /// qui réserve, Félix qui revient, une capture qui démarre pendant la première relance arrêtent le tour avant la
    /// seconde.
    #[test]
    fn tour_relit_tout_entre_deux_surveillances() {
        type Effet = fn(&mut Essai);
        let pendant: [(Effet, &str); 4] = [
            (|m| m.capture = true, "1 relancée(s), puis reporté : une capture a démarré"),
            (|m| m.actif = Some("écran : activité".into()), "1 relancée(s), puis reporté : Félix est actif (écran : activité)"),
            (|m| m.reserve = Some("codex".into()), "1 relancée(s), puis reporté : l'écran a été réservé par « codex »"),
            (|m| m.stop = Some("souris".into()), "1 relancée(s), puis gelé (STOP : souris)"),
        ];
        for (k, (effet, attendu)) in pendant.into_iter().enumerate() {
            let r = bac(&format!("entre-{k}"));
            garde(&r);
            let mut g2 = super::super::lire_garde(&r, "colis").unwrap();
            g2.nom = "colis2".into();
            super::super::ecrire_garde(&r, &g2, true).unwrap();
            let mut m = Essai::new("2026-12-04T10:00:00");
            let o = Options { toutes: Some("1h".into()), ..Default::default() };
            let mut f = Fichier::default();
            for (rang, nom) in [(1, "colis"), (2, "colis2")] {
                let mut x = nouvelle(&r, nom, &o, &Communes::default(), &[], "claude", &m.h.local, rang).unwrap();
                m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
                m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
                assert!(prendre_reference(&r, &mut x, &mut m).conforme);
                x.etat.prochaine = prochaine(&x, &m.h, 0.5);
                f.surveillances.push(x);
            }
            ecrire(&r, &f).unwrap();
            m.h = h("2026-12-04T11:10:00");
            m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
            m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
            m.pendant = Some(effet);
            let avant = m.relances;
            let b = tour(&r, &mut m).unwrap();
            assert_eq!((b.issue.as_str(), m.relances - avant, b.reporte), (attendu, 1, true));
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    /// Relecture finale du 04/12 (C36) : le navigateur d'UN profil fermé (une capture faite en `--profil jetable`, puis
    /// refermé) ne fait pas sauter les autres surveillances du tour — avant, le refus « aucun navigateur d'agent de ce
    /// profil n'est ouvert » valait « aucun navigateur d'agent », et la suivante n'était pas essayée.
    #[test]
    fn tour_un_profil_ferme_ne_fait_pas_sauter_les_autres() {
        let r = bac("profil-ferme");
        garde(&r);
        let g = super::super::lire_garde(&r, "colis").unwrap();
        for (nom, profil) in [("pa", "ra"), ("pb", "rb")] {
            let g2 = Garde { nom: nom.into(), profil: profil.into(), ..g.clone() };
            super::super::ecrire_garde(&r, &g2, true).unwrap();
        }
        let mut m = Essai::new("2026-12-04T10:00:00");
        let o = Options { toutes: Some("1h".into()), ..Default::default() };
        let mut f = Fichier::default();
        for (rang, nom) in [(1, "pa"), (2, "pb")] {
            let mut x = nouvelle(&r, nom, &o, &Communes::default(), &[], "claude", &m.h.local, rang).unwrap();
            m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
            m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
            assert!(prendre_reference(&r, &mut x, &mut m).conforme);
            // « pa » est triée la première.
            x.etat.prochaine = prochaine(&x, &m.h, 0.5) + rang as f64;
            f.surveillances.push(x);
        }
        ecrire(&r, &f).unwrap();
        // Un navigateur d'agent est ouvert (celui du profil rb), aucun du profil ra.
        m.h = h("2026-12-04T11:10:00");
        let (resume, _) = super::super::refus_profil("appel gardé « pa »", "ra", "http://127.0.0.1:8000", None);
        let mut env = Enveloppe { resume: resume.clone(), ..Enveloppe::pour("api") };
        env.code_sortie = Code::depuis(2);
        assert_ne!(classer(&env, Some(&json!({"resume": resume})), 2), Issue::NavigateurFerme, "un profil fermé n'est pas « aucun navigateur »");
        m.reponses.push((env, Some(json!({"resume": resume})), 2));
        m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
        let avant = m.relances;
        let b = tour(&r, &mut m).unwrap();
        assert_eq!(m.relances - avant, 2, "les deux sont essayées : {:?}", b.lignes);
        assert_eq!(b.issue, "1 relancée(s)");
        let f = lire(&r).unwrap();
        assert_eq!(f.surveillances[1].etat.etat, Etat::Calme, "{:?}", b.lignes);
        assert!(!b.lignes[1].contains("aucun navigateur d'agent : rien n'est parti"), "{:?}", b.lignes);
        // « pa » dit son profil, pas un navigateur fermé pour tous ; UNE notification, sans nom d'appel ni de profil.
        assert_eq!(f.surveillances[0].etat.etat, Etat::ProfilFerme);
        assert!(b.lignes[0].contains("profil « ra »"), "{:?}", b.lignes);
        assert!(lignes(&f, &m.h)[0].contains("navigateur de son profil fermé (`ecran api relancer pa` dit lequel ouvrir)"));
        let textes: Vec<(&str, &str)> = m.notifiees.iter().map(|n| (n.titre.as_str(), n.texte.as_str())).collect();
        assert_eq!(textes, vec![("Surveillance 1", TEXTE_PROFIL)]);
        // Le tour suivant : toujours fermé, plus de notification ; seule, l'issue du tour le dit.
        m.h = h("2026-12-04T12:30:00");
        let mut env = Enveloppe { resume: resume.clone(), ..Enveloppe::pour("api") };
        env.code_sortie = Code::depuis(2);
        m.reponses.push((env, Some(json!({"resume": resume})), 2));
        m.repondre(json!({"evenements": [{"id": 1}]}), "conforme");
        assert_eq!(tour(&r, &mut m).unwrap().issue, "1 relancée(s)");
        assert_eq!(m.notifiees.len(), 1, "une fois, jusqu'au prochain conforme");
        let mut f = lire(&r).unwrap();
        f.surveillances.remove(1);
        f.surveillances[0].etat.prochaine = 0.0;
        ecrire(&r, &f).unwrap();
        let _ = m.reponses.drain(..);
        let mut env = Enveloppe { resume: resume.clone(), ..Enveloppe::pour("api") };
        env.code_sortie = Code::depuis(2);
        m.reponses.push((env, Some(json!({"resume": resume})), 2));
        assert_eq!(tour(&r, &mut m).unwrap().issue, "navigateur du profil attendu fermé : rien n'est parti");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// `surveiller` refuse une écriture, une lecture qui agit et un site à relancer à la main ; rien n'est posé.
    #[test]
    fn surveiller_refuse_ecriture_action_et_site_manuel() {
        let r = bac("refus");
        let o = Options { toutes: Some("1h".into()), ..Default::default() };
        let c = Communes::default();
        assert!(nouvelle(&r, "colis", &o, &c, &[], "claude", "2026-12-04T10:00:00", 1).unwrap_err().contains("aucun appel gardé"));
        let mut g = Garde {
            nom: "panier".into(),
            capture: "x".into(),
            numero: 2,
            methode: "POST".into(),
            modele: "https://boutique.example/api/panier".into(),
            origine: "https://boutique.example".into(),
            ..Default::default()
        };
        super::super::ecrire_garde(&r, &g, true).unwrap();
        assert!(nouvelle(&r, "panier", &o, &c, &[], "claude", "", 1).unwrap_err().contains("pas une lecture sûre"));
        g.methode = "GET".into();
        g.modele = "https://boutique.example/deconnexion".into();
        super::super::ecrire_garde(&r, &g, true).unwrap();
        assert!(nouvelle(&r, "panier", &o, &c, &[], "claude", "", 1).unwrap_err().contains("pas une lecture sûre"));
        g.modele = "https://www.banque.example/api/solde".into();
        g.origine = "https://www.banque.example".into();
        super::super::ecrire_garde(&r, &g, true).unwrap();
        let e = nouvelle(&r, "panier", &o, &c, &["banque.example".into()], "claude", "", 1).unwrap_err();
        assert!(e.contains("à relancer à la main"), "{e}");
        assert!(nouvelle(&r, "panier", &o, &c, &[], "claude", "", 1).is_ok());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Poser (avec ou sans référence), mettre en pause, reprendre, arrêter : sous le verrou, sans valeur.
    #[test]
    fn poser_et_gestes() {
        let r = bac("gestes");
        let t = h("2026-12-04T10:00:00");
        let x = Surveillance { params: vec![("cip".into(), "3400935955838".into())], ..s(Rythme::Toutes { toutes_min: 60 }) };
        let sans = Reference { conforme: false, raison: "session perdue : …".into(), ..Default::default() };
        let (posee, resume) = poser(&r, x.clone(), &sans, &t, 0.5).unwrap();
        assert_eq!(posee.etat.prochaine, t.epoch, "sans référence : le prochain tour la prend");
        assert!(resume.contains("référence NON prise") && !resume.contains("3400935955838"), "{resume}");
        let avec = Reference { conforme: true, raison: "conforme".into(), condition: Some(true), ..Default::default() };
        let (posee, resume) = poser(&r, x, &avec, &t, 0.5).unwrap();
        assert!(posee.etat.prochaine > t.epoch + 3000.0 && resume.contains("condition déjà remplie"), "{resume}");
        assert_eq!(lire(&r).unwrap().surveillances.len(), 1, "remplacée, pas doublée");
        assert!(geste(&r, "colis", Geste::Pause).unwrap().0.contains("en pause"));
        assert!(lire(&r).unwrap().surveillances[0].etat.pause);
        geste(&r, "colis", Geste::Reprendre).unwrap();
        let y = &lire(&r).unwrap().surveillances[0];
        assert!(!y.etat.pause && !y.etat.suspendue && y.etat.prochaine == 0.0);
        assert!(geste(&r, "colis", Geste::Arreter).unwrap().0.contains("arrêtée"));
        assert!(lire(&r).unwrap().surveillances.is_empty());
        assert!(geste(&r, "colis", Geste::Pause).unwrap_err().0, "introuvable");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// `garder NOM --remplacer` : le relevé effacé, la surveillance suit l'appel (sa référence sera reprise) ; le tour
    /// le voit aussi de lui-même (une autre capture ou un autre numéro que ceux de la référence).
    #[test]
    fn garder_remplacer_reprend_la_reference() {
        let r = bac("remplacer");
        garde(&r);
        let mut f = Fichier::default();
        f.surveillances.push(Surveillance {
            capture: "20261204-090000-colis".into(),
            numero: 4,
            etat: Suivi { etat: Etat::DuNouveau, notifie: vec!["site".into()], ..Default::default() },
            ..s(Rythme::default())
        });
        ecrire(&r, &f).unwrap();
        let d = json!({"corps": "{}", "verdict": "conforme", "capture": "20261204-090000-colis", "numero": 4});
        ecrire_releve(&r, "colis", &Releve::depuis(&d, "2026-12-04T10:00:00", &[])).unwrap();
        let g = Garde {
            nom: "colis".into(),
            capture: "20261205-090000-colis".into(),
            numero: 7,
            methode: "GET".into(),
            modele: "http://127.0.0.1:8000/api/suivi".into(),
            origine: "http://127.0.0.1:8000".into(),
            ..Default::default()
        };
        super::super::ecrire_garde(&r, &g, true).unwrap();
        assert_eq!(remplace(&r, "colis", &[]).unwrap().as_deref(), Some("sa surveillance reprendra sa référence au prochain tour"));
        let x = &lire(&r).unwrap().surveillances[0];
        assert_eq!((x.capture.as_str(), x.numero, x.etat.etat), ("20261205-090000-colis", 7, Etat::Attente));
        assert!(x.etat.notifie.is_empty() && lire_releve(&r, "colis").is_none());
        // Le tour, de lui-même : une référence d'une autre capture est reprise, jamais comparée.
        let mut y = x.clone();
        y.capture = "ancienne".into();
        ecrire_releve(&r, "colis", &Releve::depuis(&d, "2026-12-04T10:00:00", &[])).unwrap();
        suivre_garde(&r, &mut y, &g);
        assert_eq!((y.capture.as_str(), y.numero), ("20261205-090000-colis", 7));
        assert!(lire_releve(&r, "colis").is_none());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Un refus de la politesse (`{politesse, jusqu}`) : la prochaine relance attend la fin de sa pause — elle n'est
    /// pas recalculée par-dessus au rythme de la surveillance ; aucun tour ne relance (ni ne réserve) avant.
    #[test]
    fn la_pause_de_la_politesse_tient() {
        let r = bac("politesse");
        garde(&r);
        let mut m = Essai::new("2026-12-04T10:00:00");
        let mut f = Fichier::default();
        f.surveillances.push(Surveillance { capture: "20261204-090000-colis".into(), numero: 4, ..s(Rythme::Toutes { toutes_min: 15 }) });
        ecrire(&r, &f).unwrap();
        let jusqu = m.h.epoch + 86_400.0;
        let mut env = Enveloppe::pour("api");
        env.code_sortie = Code::Introuvable;
        env.resume = "127.0.0.1:8000 en pause (politesse) — rien n'est parti".into();
        m.reponses.push((env, Some(json!({"donnees": {"politesse": "http://127.0.0.1:8000", "jusqu": jusqu, "verdict": null}})), 2));
        let b = tour(&r, &mut m).unwrap();
        assert_eq!((b.issue.as_str(), m.relances), ("1 relancée(s)", 1));
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert_eq!((x.etat.etat, x.etat.prochaine), (Etat::EnPause, jusqu), "pas avant la fin de la pause");
        for heure in ["2026-12-04T10:15:00", "2026-12-04T16:00:00", "2026-12-05T09:59:00"] {
            m.h = h(heure);
            assert_eq!(tour(&r, &mut m).unwrap().issue, "rien de dû", "{heure}");
        }
        assert_eq!(m.relances, 1, "aucune relance pendant la pause");
        m.h = h("2026-12-05T10:01:00");
        m.repondre(json!({"evenements": []}), "conforme");
        assert_eq!(tour(&r, &mut m).unwrap().issue, "1 relancée(s)", "la pause finie");
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert!(x.etat.prochaine < m.h.epoch + 1000.0, "puis au rythme (15 min ± 10 %)");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Relecture finale du 04/12 (C44) : un tour joué avec l'horloge du poste EN AVANCE (2031), puis l'horloge
    /// corrigée — la prochaine relance, posée dans cinq ans, n'était plus jamais due (« rien de dû » à chaque tour,
    /// « prochaine : 01/01 10:15 » sans l'année). Une prochaine relance plus loin que son rythme et que la plus
    /// longue pause de la politesse est ramenée à maintenant (`--a` : à sa prochaine heure), une ligne au journal ;
    /// la pause de la politesse (24 h) n'est pas raccourcie ; une date d'une autre année se dit avec son année.
    #[test]
    fn une_horloge_en_avance_puis_corrigee() {
        let r = bac("horloge-avance");
        let mut m = Essai::new("2031-01-01T09:00:00");
        poser_colis(&r, &mut m, Options { toutes: Some("15min".into()), ..Default::default() }, json!({"etat": "en cours"}));
        m.h = h("2031-01-01T10:00:00");
        m.repondre(json!({"etat": "en cours"}), "conforme");
        assert_eq!(tour(&r, &mut m).unwrap().issue, "1 relancée(s)", "le tour à l'heure fausse");
        // L'horloge est corrigée : la liste dit l'année, le tour suivant ramène la relance et la joue.
        m.h = h("2026-12-07T10:00:00");
        let l = lignes(&lire(&r).unwrap(), &m.h);
        assert!(l[0].contains("prochaine : 01/01/2031 10:1"), "l'année, quand elle diffère : {l:?}");
        m.repondre(json!({"etat": "en cours"}), "conforme");
        let b = tour(&r, &mut m).unwrap();
        assert_eq!((b.issue.as_str(), m.relances), ("1 relancée(s)", 4), "ramenée à maintenant, relancée");
        assert!(m.journal.iter().any(|j| j.contains("nom=colis") && j.contains("ramenée")), "{:?}", m.journal);
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert!((800.0..=1000.0).contains(&(x.etat.prochaine - m.h.epoch)), "puis au rythme (15 min ± 10 %)");
        assert!(lignes(&lire(&r).unwrap(), &m.h)[0].contains("prochaine : 10:1"), "le même jour : l'heure seule");
        // Le lendemain du tour : rien à ramener, rien au journal.
        let lignes_du_journal = m.journal.len();
        m.h = h("2026-12-07T10:05:00");
        assert_eq!((tour(&r, &mut m).unwrap().issue.as_str(), m.journal.len()), ("rien de dû", lignes_du_journal));
        // `--a 9h` : ramenée à sa prochaine heure, pas à maintenant.
        let mut f = lire(&r).unwrap();
        f.surveillances[0].rythme = Rythme::A { a: vec!["09:00".into()] };
        f.surveillances[0].etat.prochaine = h("2031-01-02T09:00:00").epoch;
        ecrire(&r, &f).unwrap();
        assert_eq!(tour(&r, &mut m).unwrap().issue, "rien de dû");
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert_eq!(m.h.local_de(x.etat.prochaine), "2026-12-08T09:00:00", "la prochaine heure de --a");
        // Une semaine entre deux relances, la pause de 24 h de la politesse : dans les bornes, rien n'est touché.
        let mut f = lire(&r).unwrap();
        f.surveillances[0].rythme = Rythme::Toutes { toutes_min: RYTHME_MAX };
        f.surveillances[0].etat.prochaine = m.h.epoch + f64::from(RYTHME_MAX) * 66.0;
        ecrire(&r, &f).unwrap();
        tour(&r, &mut m).unwrap();
        assert_eq!(lire(&r).unwrap().surveillances[0].etat.prochaine, m.h.epoch + f64::from(RYTHME_MAX) * 66.0);
        let mut f = lire(&r).unwrap();
        f.surveillances[0].rythme = Rythme::Toutes { toutes_min: 15 };
        f.surveillances[0].etat.prochaine = m.h.epoch + super::super::politesse::PAUSE_MAX_S;
        ecrire(&r, &f).unwrap();
        assert_eq!(tour(&r, &mut m).unwrap().issue, "rien de dû", "la pause de la politesse tient");
        assert_eq!(lire(&r).unwrap().surveillances[0].etat.prochaine, m.h.epoch + super::super::politesse::PAUSE_MAX_S);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Reprise de C44 : la plateforme refuse la relance pour une pause de la politesse qui finirait dans quatre ans
    /// (un registre daté par une horloge en avance — elle le recale désormais, `politesse::lire_recale`). La
    /// surveillance ne tourne pas à vide pour autant : la prochaine relance n'est jamais posée plus loin que la plus
    /// longue pause de la politesse (24 h), donc jamais « ramenée » puis refusée à chaque tour.
    #[test]
    fn une_pause_datee_du_futur_ne_fait_pas_tourner_a_vide() {
        let r = bac("pause-du-futur");
        let mut m = Essai::new("2026-12-07T09:00:00");
        poser_colis(&r, &mut m, Options { toutes: Some("15min".into()), ..Default::default() }, json!({"etat": "en cours"}));
        let dans_quatre_ans = h("2031-01-01T10:00:00").epoch;
        let refus = |m: &mut Essai| {
            let mut env = Enveloppe::pour("api");
            env.code_sortie = Code::Introuvable;
            env.resume = "pause de politesse".into();
            m.reponses.push((env, Some(json!({"donnees": {"politesse": "http://127.0.0.1:8000", "jusqu": dans_quatre_ans, "verdict": null}})), 2));
        };
        m.h = h("2026-12-07T09:20:00");
        refus(&mut m);
        let avant = m.relances;
        assert_eq!(tour(&r, &mut m).unwrap().issue, "1 relancée(s)");
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert!(x.etat.prochaine <= m.h.epoch + super::super::politesse::PAUSE_MAX_S, "au plus 24 h : {}", x.etat.prochaine - m.h.epoch);
        // Les tours suivants, toutes les 15 minutes : plus aucune relance avant la fin de cette pause.
        for minute in [35, 50] {
            m.h = h(&format!("2026-12-07T09:{minute}:00"));
            refus(&mut m);
            assert_eq!(tour(&r, &mut m).unwrap().issue, "rien de dû", "à 9 h {minute}");
        }
        assert_eq!(m.relances, avant + 1, "une seule relance refusée, pas une par tour");
        assert!(!m.journal.iter().any(|j| j.contains("ramenée")), "{:?}", m.journal);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Relecture finale du 04/12 (C45) : `--a 9h` vise une heure LOCALE. La prochaine relance était un instant calculé
    /// au décalage du moment : le jour du passage à l'heure d'hiver elle partait à 8 h, puis de nouveau à 9 h (deux
    /// relances) ; au printemps, à 10 h. L'heure visée est gardée (`creneau`) et son instant recalculé à chaque tour.
    #[test]
    fn a_9h_les_jours_de_changement_d_heure() {
        // L'heure d'été de Paris (UTC+2) ; `h` est l'heure d'hiver (UTC+1).
        let ete = |local: &str| Horloge { epoch: secondes_civiles(local).unwrap() as f64 - 7200.0, local: local.to_string() };
        let r = bac("changement-d-heure");
        let mut m = Essai::new("2026-10-23T10:00:00");
        m.h = ete("2026-10-23T10:00:00");
        poser_colis(&r, &mut m, Options { a: Some("9h".into()), ..Default::default() }, json!({"etat": "en cours"}));
        let jouer = |m: &mut Essai, h: Horloge| {
            m.h = h;
            m.reponses.clear();
            m.repondre(json!({"etat": "en cours"}), "conforme");
            tour(&r, m).unwrap().issue
        };
        // Le samedi 24/10/2026, à 9 h d'été : relancée ; la prochaine vise 9 h, le dimanche du changement d'heure.
        assert_eq!(jouer(&mut m, ete("2026-10-24T09:03:00")), "1 relancée(s)");
        assert_eq!(lire(&r).unwrap().surveillances[0].etat.creneau, "2026-10-25T09:02:30", "l'heure locale visée (aléa compris)");
        // Le dimanche 25/10, heure d'hiver : rien à 8 h (c'était 9 h d'été), UNE relance à 9 h, rien ensuite.
        assert_eq!(jouer(&mut m, h("2026-10-25T08:03:00")), "rien de dû", "8 h d'hiver n'est pas 9 h");
        assert_eq!(jouer(&mut m, h("2026-10-25T09:03:00")), "1 relancée(s)");
        assert_eq!(jouer(&mut m, h("2026-10-25T09:20:00")), "rien de dû", "une seule relance ce jour-là");
        assert_eq!(m.relances, 4, "la référence (2), le 24 et le 25");
        // Le printemps : le samedi 27/03/2027 à 9 h d'hiver, puis le dimanche à 9 h d'été (pas à 10 h).
        assert_eq!(jouer(&mut m, h("2027-03-27T09:03:00")), "1 relancée(s)");
        assert_eq!(jouer(&mut m, ete("2027-03-28T08:50:00")), "rien de dû");
        assert_eq!(jouer(&mut m, ete("2027-03-28T09:03:00")), "1 relancée(s)", "9 h d'été, pas 10 h");
        // Une pause de la politesse au-delà de l'heure visée (dans ses 24 h : la plus longue) : elle tient, sans heure
        // à recalculer.
        let jusqu = ete("2027-03-30T09:08:00").epoch;
        m.h = ete("2027-03-29T09:10:00");
        m.reponses.clear();
        let mut env = Enveloppe::pour("api");
        env.code_sortie = Code::Introuvable;
        m.reponses.push((env, Some(json!({"donnees": {"politesse": "http://127.0.0.1:8000", "jusqu": jusqu, "verdict": null}})), 2));
        tour(&r, &mut m).unwrap();
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert_eq!((x.etat.prochaine, x.etat.creneau.as_str()), (jusqu, ""), "la fin de la pause, un instant");
        // `--reprendre` : au prochain tour, sans heure visée ; la pose la note.
        let mut f = lire(&r).unwrap();
        f.surveillances[0].etat.creneau = "2027-03-30T09:00:00".into();
        ecrire(&r, &f).unwrap();
        geste(&r, "colis", Geste::Reprendre).unwrap();
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert_eq!((x.etat.prochaine, x.etat.creneau.as_str()), (0.0, ""));
        let reference = Reference { conforme: true, raison: "conforme".into(), ..Default::default() };
        let (x, _) = poser(&r, x, &reference, &ete("2027-03-29T10:00:00"), 0.0).unwrap();
        assert_eq!(x.etat.creneau, "2027-03-30T09:00:00");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Le tour REJUGE l'appel gardé avant chaque relance, la pose ne suffit pas : `garder --remplacer` vers un GET qui
    /// agit, un site devenu « à la main » sur le poste — rien ne part, la surveillance est suspendue, une notification
    /// « le site a changé ». À la pose, un paramètre de la surveillance qui ferait de la lecture une action est refusé.
    #[test]
    fn le_tour_rejuge_l_appel_garde() {
        use super::super::{ecrire as ecrire_capture, ecrire_garde, nouvelle_garde, Echange, Meta};
        let r = bac("rejuge");
        let mc = Meta { id: "20261204-090000-suivi".into(), nom: "suivi".into(), debut: 2.0, ..Default::default() };
        let ech = |n: usize, url: &str| Echange {
            numero: n,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: url.into(),
            statut: Some(200),
            mime: "application/json".into(),
            reponse: Some("{}".into()),
            ..Default::default()
        };
        let (suivi, deconnexion, liste) = (
            ech(4, "http://127.0.0.1:8000/api/suivi?colis=CB1"),
            ech(5, "http://127.0.0.1:8000/deconnexion"),
            ech(6, "http://127.0.0.1:8000/api/liste?mode=lire"),
        );
        ecrire_capture(&r.join(&mc.id), &mc, &[suivi.clone(), deconnexion.clone(), liste.clone()]).unwrap();
        let garder = |e: &Echange| {
            let g = nouvelle_garde("colis", &mc, e, &[], "claude", "").unwrap();
            ecrire_garde(&r, &g, true).unwrap();
        };
        let o = Options { toutes: Some("1h".into()), ..Default::default() };
        // À la pose : `--param mode=supprimer` ferait de la lecture une action (l'adresse qui partirait est jugée).
        garder(&liste);
        let p = ["mode=supprimer".to_string()];
        let e = nouvelle(&r, "colis", &o, &Communes { parametres: &p, ..Default::default() }, &[], "claude", "", 1).unwrap_err();
        assert!(e.contains("n'est pas une lecture sûre") && e.contains("« mode »") && !e.contains("supprimer"), "{e}");
        // Posée sur une lecture.
        garder(&suivi);
        let mut x = nouvelle(&r, "colis", &o, &Communes::default(), &[], "claude", "", 1).unwrap();
        x.etat.etat = Etat::Calme;
        ecrire(&r, &Fichier { surveillances: vec![x], ..Default::default() }).unwrap();
        // `garder colis … --remplacer` vers GET /deconnexion : le crochet la suspend.
        garder(&deconnexion);
        let t = remplace(&r, "colis", &[]).unwrap().unwrap_or_default();
        assert!(t.starts_with("⚠ « colis » n'est pas une lecture sûre") && t.contains("SUSPENDUE"), "{t}");
        let f = lire(&r).unwrap();
        assert!(f.surveillances[0].etat.suspendue && f.surveillances[0].etat.etat == Etat::SiteChange);
        assert!(lignes(&f, &h("2026-12-04T10:00:00"))[0].contains("n'est plus une lecture sûre"), "{:?}", lignes(&f, &h("2026-12-04T10:00:00")));
        // Reprise à la main (ou crochet manqué : un tour tenait le verrou) : le tour rejuge, rien ne part.
        geste(&r, "colis", Geste::Reprendre).unwrap();
        let mut m = Essai::new("2026-12-04T10:00:00");
        let b = tour(&r, &mut m).unwrap();
        assert_eq!(m.relances, 0, "rien n'est parti : {b:?}");
        assert!(b.lignes[0].contains("n'est pas une lecture sûre") && b.lignes[0].contains("rien n'est parti"), "{:?}", b.lignes);
        assert_eq!(m.notifiees.iter().map(|n| n.texte.as_str()).collect::<Vec<_>>(), vec![TEXTE_SITE]);
        let x = lire(&r).unwrap().surveillances[0].clone();
        assert!(x.etat.suspendue && !due(&x, &h("2026-12-05T10:00:00")), "suspendue : plus jamais due d'elle-même");
        // Une lecture, mais sur un site devenu « à la main » dans la liste du poste : rien ne part non plus.
        garder(&suivi);
        geste(&r, "colis", Geste::Reprendre).unwrap();
        m.manuels = vec!["127.0.0.1:8000".into()];
        m.h = h("2026-12-04T10:20:00");
        let b = tour(&r, &mut m).unwrap();
        assert!(m.relances == 0 && b.lignes[0].contains("à relancer à la main"), "{b:?}");
        assert!(lire(&r).unwrap().surveillances[0].etat.suspendue);
        // Une lecture hors des sites à la main : relancée.
        geste(&r, "colis", Geste::Reprendre).unwrap();
        m.manuels.clear();
        m.h = h("2026-12-04T10:40:00");
        m.repondre(json!({"evenements": []}), "conforme");
        assert_eq!((tour(&r, &mut m).unwrap().issue.as_str(), m.relances), ("1 relancée(s)", 1));
        let _ = std::fs::remove_dir_all(&r);
    }

    /// `--comparer` : référence prise, puis « depuis le … : ✚ 1 » ; une autre capture : nouvelle référence.
    #[test]
    fn comparer_une_relance() {
        let r = bac("comparer");
        let d = |corps: Value, capture: &str| {
            json!({"corps": corps.to_string(), "verdict": "conforme", "capture": capture, "numero": 4, "type": "application/json"})
        };
        let c1 = comparer_relance(&r, "versements", &d(json!({"l": [{"id": 1}], "genere_a": 1}), "c1"), &[], "2026-12-02T09:00:00").unwrap();
        assert!(c1.resume.starts_with("référence prise"));
        let mut f = Fichier::default();
        f.surveillances.push(Surveillance { nom: "versements".into(), volatils: vec!["genere_a".into()], ..Default::default() });
        ecrire(&r, &f).unwrap();
        let c2 = comparer_relance(&r, "versements", &d(json!({"l": [{"id": 2}, {"id": 1}], "genere_a": 2}), "c1"), &[], "2026-12-04T10:00:00").unwrap();
        assert_eq!(c2.resume, "depuis le 02/12 09:00 : ✚ 1 élément (l.0) · ✎ rien · ✖ rien (ignorés : genere_a)");
        assert_eq!(c2.valeurs, vec!["✚ l.0 : {\"id\":2}"]);
        assert_eq!(c2.chemins["ajouts"], json!(["l.0"]));
        let c3 = comparer_relance(&r, "versements", &d(json!({"l": []}), "c2"), &[], "2026-12-04T11:00:00").unwrap();
        assert!(c3.resume.starts_with("référence prise"), "une autre capture : {}", c3.resume);
        let mut nc = d(json!({}), "c2");
        nc["verdict"] = json!("session_perdue");
        assert!(comparer_relance(&r, "versements", &nc, &[], "").is_err());
        let _ = std::fs::remove_dir_all(&r);
    }
}
