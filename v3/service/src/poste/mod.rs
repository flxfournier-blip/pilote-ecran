//! Le poste partagé : le cadre et la vigie, tenus par le service tant qu'une réservation dure.
//!
//! Un fil (« poste ») relit dix fois par seconde le dossier d'état (`pilote`, `actif`, `stop`) et tient l'écran
//! d'accord avec lui — il n'y a rien à lancer, ni rien à couper :
//!
//! | État lu                                   | Cadre                         | Vigie                         |
//! |-------------------------------------------|-------------------------------|-------------------------------|
//! | pas de réservation (ou expirée, 30 min)   | absent                        | désarmée, périphériques fermés |
//! | réservation, dernière action < 1 min      | orange, « X PILOTE L'ÉCRAN »  | armée                         |
//! | réservation, plus d'1 min sans action     | tirets, « X RÉFLÉCHIT »       | armée                         |
//! | réservation et `stop`                     | ROUGE, « ARRÊT »              | (plus rien à arrêter)         |
//!
//! Fichiers écrits (mêmes noms et formats que `cadre.py` et `vigie.py`) :
//! - `pret` = `pid ts` : le cadre est AFFICHÉ (relu sur le serveur X) et la vigie tient au moins un capteur ;
//!   réécrit chaque seconde. Sur le poste réel, pas de `pret` frais = aucune action (`gardes::controler`) : pas de
//!   pilotage sans signal visible ni arrêt d'urgence.
//! - `vigie` = `pid ts n` chaque seconde (`n` périphériques physiques lus) ; `poste.json` : le détail pour
//!   `ecran etat` ; `souris` : la position de départ (effacée hors réservation) ; `stop` quand l'utilisateur bouge la
//!   souris (capteur du pointeur).
//!
//! Le fil efface aussi une réservation expirée (sous le verrou des commandes) et un `occupe` orphelin ; quand un
//! arrêt tombe, il l'écrit au journal des actions (`arret`) et prévient l'utilisateur par ntfy (poste réel seulement,
//! jamais dans un banc).
//!
//! Les zones et le bureau du pilote (01-conception § 2 ter) :
//! - chaque seconde, tant qu'une réservation dure, le fil relit les trois zones de l'écran (`_NET_WORKAREA`, boîte
//!   du dock lue dans l'arbre de gnome-shell, relu toutes les 5 s) et tient un cadre fin autour de la barre du haut
//!   et du dock (`zones.rs`, `cadre.rs`) ;
//! - quand la réservation disparaît, il ramène l'utilisateur sur le bureau où il était avant que le pilote ne passe sur le
//!   sien (`bureau.rs`) — jamais sous STOP.

pub mod bureau;
pub mod cadre;
pub mod vigie;
pub mod zones;

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use ecran_commun::ZoneEcran;

use crate::agir::gardes::{self, Dossiers};
use crate::milieu::Milieu;
use crate::modele::SHELL;
use crate::x11::Zones;
use cadre::{Cadre, CadreZone, Cause, Mode, Rect};

/// Plus d'une minute sans action : le cadre passe en tirets « réfléchit » (`commun.PAUSE_CADRE`).
pub const PAUSE_CADRE: f64 = 60.0;
/// Une position de référence plus récente est gardée à l'affichage du cadre (`cadre.py:AGE_SOURIS`) : un geste de
/// l'utilisateur fait pendant une pause ne doit pas être « pardonné ».
const AGE_SOURIS: f64 = 300.0;
/// Période du fil.
const TIC: Duration = Duration::from_millis(100);
/// Chaque appel au serveur X d'un tour est borné par ce délai.
const DELAI_X: Duration = Duration::from_secs(2);
/// Après un échec X11, nouvelle tentative au plus tôt après ce délai.
const REESSAI_X: Duration = Duration::from_secs(2);
/// Au plus une notification d'arrêt par minute.
const SILENCE_ARRET: Duration = Duration::from_secs(60);
/// Pendant une réservation, gnome-shell (la barre, le dock) est relu à cette cadence : le cadre du dock suit sa
/// taille réelle. Hors réservation, le modèle le relit toutes les 15 s (`arbre.rs`).
const RELIRE_SHELL: Duration = Duration::from_secs(5);

fn journal(s: &str) {
    eprintln!(
        "{} [poste] {s}",
        crate::modele::heure(crate::modele::maintenant())
    );
}

fn secondes(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------------------------
// Ce que le reste du service (et `ecran etat`) voit du poste.

fn instantane_partage() -> &'static Mutex<Value> {
    static I: OnceLock<Mutex<Value>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(Value::Null))
}

/// L'état du cadre et de la vigie au dernier tour du fil (`null` tant qu'il n'a pas tourné) : le contenu de
/// `poste.json`, servi aussi par `GET /poste`.
pub fn instantane() -> Value {
    instantane_partage()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Le dossier d'état que tient le fil du poste de CE processus (rien dans les tests unitaires).
fn dossier_tenu() -> &'static OnceLock<std::path::PathBuf> {
    static D: OnceLock<std::path::PathBuf> = OnceLock::new();
    &D
}

/// Ce que le fil du poste dit, EN MÉMOIRE, du garde-fou de ce dossier d'état : `Some(true)` si le cadre est affiché
/// et la vigie armée depuis moins de [`gardes::PRET_FRAIS`] secondes, `Some(false)` sinon ; `None` si ce processus
/// ne tient pas ce dossier (tests unitaires). Le service ne se fie donc pas au seul fichier `pret`, que n'importe
/// quel programme du poste pourrait écrire : il faut que SON fil ait vu le cadre affiché.
pub fn garde_fou_tenu(d: &Dossiers) -> Option<bool> {
    let tenu = dossier_tenu().get()?;
    if !gardes::meme_dossier(tenu, &d.etat) {
        return None;
    }
    let v = instantane();
    let frais = v
        .get("ts")
        .and_then(|t| t.as_f64())
        .is_some_and(|ts| (secondes(SystemTime::now()) - ts).abs() <= gardes::PRET_FRAIS);
    Some(frais && v.get("pret").and_then(|p| p.as_bool()) == Some(true))
}

/// En ESSAI seulement : `ECRAN_EXIGER_CADRE=1` applique au banc la règle du poste réel (pas de `pret` frais =
/// aucune action), pour l'éprouver sans toucher au poste. Ne peut que durcir.
pub fn exiger_cadre_en_essai() -> bool {
    crate::milieu::en_essai() && std::env::var("ECRAN_EXIGER_CADRE").is_ok_and(|v| v == "1")
}

/// En ESSAI seulement : `ECRAN_VIGIE=absente` simule une vigie qui ne peut pas démarrer (aucun capteur), pour
/// éprouver le refus. Ignoré sur le poste réel.
fn vigie_absente_en_essai(essai: bool) -> bool {
    essai && std::env::var("ECRAN_VIGIE").is_ok_and(|v| v == "absente")
}

// ---------------------------------------------------------------------------------------------------------------
// Les décisions (pures).

/// Ce que le cadre doit montrer pour cet état : rien sans réservation ; sinon le mode et le nom de l'agent.
pub fn cadre_voulu(e: &gardes::EtatPilote) -> Option<(Mode, String)> {
    let r = e.reservation.as_ref()?;
    let mode = if e.stop_en_vigueur().is_some() {
        Mode::Arret
    } else if r.inactif_s > PAUSE_CADRE {
        Mode::Reflechit
    } else {
        Mode::Pilote
    };
    Some((mode, r.agent.clone()))
}

/// Le cadre voulu, en tenant compte du geste EN COURS : tant qu'une action vit (pas une lecture), le cadre reste et
/// la vigie reste armée, même si la réservation a disparu entre-temps — la commande qui l'avait lancée a été tuée
/// (Échap, `timeout`) puis `ecran stop` est passé : sans cela le geste partait sans cadre ni arrêt d'urgence
/// (relecture du 12/11). Le geste s'arrête de lui-même à son pas suivant (réservation rendue, `arret_du_geste`).
pub fn cadre_voulu_avec(e: &gardes::EtatPilote, action: Option<&crate::agir::ActionDecrite>) -> Option<(Mode, String)> {
    cadre_voulu(e).or_else(|| {
        let a = action.filter(|a| !a.lecture)?;
        let mode = if e.stop_en_vigueur().is_some() { Mode::Arret } else { Mode::Pilote };
        Some((mode, a.agent.clone()))
    })
}

/// Les cadres à tenir autour de la barre du haut et du dock, pour ces zones : la boîte de chacune (le dock à sa
/// taille réelle si elle est connue), allumée si l'agent vient d'y agir.
pub fn cadres_des_zones(z: Option<&Zones>, allumee: impl Fn(ZoneEcran) -> bool) -> Vec<CadreZone> {
    let Some(z) = z else {
        return vec![];
    };
    [(ZoneEcran::Barre, z.barre), (ZoneEcran::Dock, z.dock)]
        .into_iter()
        .filter_map(|(zone, boite)| {
            boite.map(|b| CadreZone {
                zone,
                boite: Rect::nouveau(b.x, b.y, b.w, b.h),
                allumee: allumee(zone),
            })
        })
        .collect()
}

/// Le texte de la notification d'arrêt : l'agent et la raison écrite par un garde-fou (positions et heure
/// seulement) — jamais un titre de fenêtre ni un contenu d'écran. Caractères de contrôle ôtés, 200 au plus.
pub fn message_arret(agent: &str, raison: &str) -> String {
    let propre = |s: &str, n: usize| -> String {
        s.chars().filter(|c| !c.is_control()).take(n).collect()
    };
    format!(
        "{} est arrêté : {}. Il ne reprendra que sur ton GO (`ecran reprendre`).",
        cadre::nom_affiche(agent),
        propre(raison, 200)
    )
}

/// Faut-il prévenir l'utilisateur de cet arrêt ? Jamais en essai ni hors du poste réel, jamais si les notifications sont
/// coupées, au plus une par minute.
pub fn doit_notifier(
    essai: bool,
    reel: bool,
    coupe: bool,
    derniere: Option<Instant>,
    maintenant: Instant,
) -> bool {
    !essai
        && reel
        && !coupe
        && derniere.is_none_or(|d| maintenant.saturating_duration_since(d) >= SILENCE_ARRET)
}

/// Envoie la notification (curl borné à 8 s, détaché : le fil ne l'attend pas). Rend ce qui a été fait.
fn notifier_arret(message: &str) -> String {
    let maison = std::env::var("HOME").unwrap_or_default();
    let sujet = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if sujet.is_empty()
        || !sujet
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
    {
        return "non prévenu (pas de sujet ntfy lisible)".into();
    }
    let config = ecran_commun::ntfy::configuration(
        &sujet,
        &["Title: Pilote ecran : ARRET", "Priority: low", "Tags: robot"],
        ecran_commun::ntfy::Corps::Texte(message),
        8,
    );
    // Le sujet sur l'entrée standard, jamais en argument (relecture du 12/11).
    let lance = std::process::Command::new("curl")
        .args(ecran_commun::ntfy::ARGUMENTS)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut enfant| {
            use std::io::Write as _;
            if let Some(mut entree) = enfant.stdin.take() {
                let _ = entree.write_all(config.as_bytes());
            }
            enfant
        });
    match lance {
        Ok(mut enfant) => {
            let _ = std::thread::Builder::new()
                .name("ntfy".into())
                .spawn(move || {
                    let _ = enfant.wait();
                });
            "L'utilisateur prévenu (ntfy, priorité basse, sans accusé)".into()
        }
        Err(e) => format!("non prévenu (curl impossible : {e})"),
    }
}

/// `souris` date-t-il de moins de [`AGE_SOURIS`] ? (`cadre.py:souris_recente`.)
fn souris_recente(d: &Dossiers) -> bool {
    std::fs::metadata(d.chemin("souris"))
        .and_then(|m| m.modified())
        .map(|t| secondes(SystemTime::now()) - secondes(t) < AGE_SOURIS)
        .unwrap_or(false)
}

/// Le pid écrit en tête d'un fichier `pid …`.
fn pid_de(d: &Dossiers, nom: &str) -> Option<i64> {
    std::fs::read_to_string(d.chemin(nom))
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Efface `pret` s'il est à nous ou à un processus mort (jamais celui d'un autre cadre vivant).
fn retirer_pret(d: &Dossiers) {
    match pid_de(d, "pret") {
        Some(p) if p != i64::from(std::process::id()) && gardes::pid_vivant(p) => {}
        Some(_) => {
            let _ = std::fs::remove_file(d.chemin("pret"));
        }
        None => {
            if d.chemin("pret").exists() {
                let _ = std::fs::remove_file(d.chemin("pret"));
            }
        }
    }
}

/// Le garde-fou n'est plus tenu : `pret` effacé (ce que lit la commande) ET `pret: false` publié dans l'instantané
/// (ce que lit le service, [`garde_fou_tenu`]). Toujours AVANT de retirer le cadre, jamais après : entre les deux,
/// un agent qui prend l'écran trouverait un garde-fou « prêt » sans aucun cadre affiché (relecture du 03/12 : le
/// retour au bureau de l'utilisateur, qui suit le retrait du cadre dans le même tour, durait jusqu'à 2 s avec le focus rendu,
/// et un clic d'un autre agent partait 0,3 s avant tout cadre).
fn lacher_pret(d: &Dossiers) {
    retirer_pret(d);
    let mut i = instantane_partage().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(o) = i.as_object_mut() {
        o.insert("pret".into(), Value::Bool(false));
    }
}

/// Efface une réservation EXPIRÉE (30 min sans action, hors STOP), comme `ecran.py:pilote_en_cours` — mais sous le
/// verrou des commandes (`verrou`, sans attendre : occupé, on repassera) et après relecture : une commande qui
/// vient de reprendre l'écran n'est jamais effacée. Rend l'agent dont la réservation a été retirée.
pub fn expirer(d: &Dossiers) -> Option<String> {
    let verrou = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(d.chemin("verrou"))
        .ok()?;
    verrou.try_lock().ok()?;
    if !gardes::lire(d).reservation_expiree {
        return None;
    }
    let agent = std::fs::read_to_string(d.chemin("pilote"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("agent").and_then(|a| a.as_str()).map(String::from))
        .unwrap_or_else(|| "?".into());
    std::fs::remove_file(d.chemin("pilote")).ok()?;
    gardes::journaliser(
        d,
        &json!({"ts": gardes::horodatage_local(SystemTime::now()), "agent": agent, "commande": "expiration",
                "args": ["30 min sans action"], "sortie": 0, "fenetre": "", "par": "ecran-service"}),
    );
    Some(agent)
}

// ---------------------------------------------------------------------------------------------------------------
// Le fil.

struct Poste {
    milieu: &'static Milieu,
    /// Le modèle du service : la boîte du dock y est lue (éléments de gnome-shell).
    partage: crate::Partage,
    /// Les zones de l'écran au dernier relevé (tant qu'une réservation dure).
    zones: Option<Zones>,
    dernier_shell: Option<Instant>,
    /// Bureau courant, nombre de bureaux, fenêtre active au dernier relevé.
    bureaux: Option<(Option<u32>, Option<u32>, u32)>,
    /// L'aperçu du bureau du pilote pour `poste.json` (relu chaque seconde, pas à chaque tour).
    apercu_bureau: Value,
    cadre: Option<Cadre>,
    /// Pas de nouvelle connexion X11 avant cet instant (après un échec).
    reessai: Instant,
    erreur_x: Option<String>,
    vigie: vigie::Vigie,
    vigie_absente: bool,
    /// La vigie jugeait-elle au tour précédent ? (Pour poser la position de départ à l'armement.)
    armee: bool,
    /// Un STOP était-il en vigueur au tour précédent, pour une réservation ? (`None` : premier tour — un arrêt déjà
    /// posé au démarrage du service n'est ni re-notifié ni re-journalisé.)
    stop_vu: Option<bool>,
    derniere_notification: Option<Instant>,
    dernier_battement: Option<Instant>,
    dernier_instantane: Value,
    derniere_relecture: Option<Instant>,
}

impl Poste {
    fn dossiers(&self) -> &Dossiers {
        &self.milieu.dossiers
    }

    /// Le cadre, connexion ouverte au besoin (bornée).
    fn ouvrir_cadre(&mut self) -> Result<&mut Cadre, String> {
        if self.cadre.is_none() {
            if Instant::now() < self.reessai {
                return Err(self
                    .erreur_x
                    .clone()
                    .unwrap_or_else(|| "X11 indisponible".into()));
            }
            match Cadre::ouvrir(self.milieu.display.as_deref()) {
                Ok(c) => {
                    self.cadre = Some(c);
                    self.erreur_x = None;
                }
                Err(m) => {
                    self.reessai = Instant::now() + REESSAI_X;
                    if self.erreur_x.as_deref() != Some(m.as_str()) {
                        journal(&format!("cadre impossible : {m}"));
                    }
                    self.erreur_x = Some(m.clone());
                    return Err(m);
                }
            }
        }
        self.cadre.as_mut().ok_or_else(|| "X11 indisponible".into())
    }

    fn lacher_cadre(&mut self, pourquoi: String) {
        lacher_pret(&self.milieu.dossiers);
        if self.erreur_x.as_deref() != Some(pourquoi.as_str()) {
            journal(&format!("cadre retiré sur erreur : {pourquoi}"));
        }
        self.erreur_x = Some(pourquoi);
        self.cadre = None; // la connexion fermée détruit les fenêtres
        self.reessai = Instant::now() + REESSAI_X;
    }

    /// Un relevé du capteur « pointeur X », dans l'ordre qui ne peut pas accuser l'utilisateur à tort : `occupe` AVANT,
    /// la position laissée par le pilote, le pointeur relu à l'instant, `occupe` APRÈS — un geste du pilote en
    /// cours à l'un des deux bouts rend le relevé muet. `None` : pointeur illisible (le tour suivant lâchera le
    /// cadre).
    fn releve_pointeur(&self, d: &Dossiers) -> Option<vigie::Verdict> {
        let avant = gardes::occupe_valide(d);
        let reference = vigie::souris_notee(d);
        let p = self.cadre.as_ref()?.pointeur().ok()?;
        let apres = gardes::occupe_valide(d);
        Some(vigie::juger_pointeur(p, reference, avant || apres, &vigie::heure()))
    }

    fn tour(&mut self) {
        let d = self.dossiers().clone();
        let mut e = gardes::lire(&d);
        if e.reservation_expiree {
            if let Some(agent) = expirer(&d) {
                journal(&format!("réservation de « {agent} » expirée (30 min sans action)"));
            }
            e = gardes::lire(&d);
        }
        // Un STOP tenu en mémoire (dossier plein au moment de l'écrire) est récrit dès que le dossier l'accepte.
        if gardes::stop_en_memoire(&d).is_some() && gardes::reecrire_stop_en_memoire(&d) {
            journal("arrêt tenu en mémoire : écrit dans le dossier d'état");
        }
        let mut stop = e.stop_en_vigueur().map(String::from);
        let action = crate::agir::action_courante(&d.etat);
        let voulu = cadre_voulu_avec(&e, action.as_ref());
        let chaque_seconde = self
            .dernier_battement
            .is_none_or(|b| b.elapsed() >= Duration::from_secs(1));

        // 1. Le cadre : affiché tant qu'une réservation dure, relu sur le serveur X.
        let mut affiche = false;
        let mut pointeur: Option<(i32, i32)> = None;
        match &voulu {
            Some((mode, agent)) => {
                let relire = self
                    .derniere_relecture
                    .is_none_or(|r| r.elapsed() >= Duration::from_secs(1));
                let cause = stop.as_deref().map(cadre::cause_de).unwrap_or(Cause::Autre);
                // Pendant une réservation, la barre et le dock sont relus plus souvent : le cadre du dock suit sa
                // taille réelle. Le verrou du modèle n'est jamais ATTENDU ici (ce fil tient le cadre et `pret` : il
                // ne doit pas dépendre d'une lecture en cours) ni tenu pendant un appel au serveur X : s'il est
                // pris, on repasse au tour suivant.
                if self
                    .dernier_shell
                    .is_none_or(|t| t.elapsed() >= RELIRE_SHELL)
                {
                    if let Ok(mut b) = self.partage.try_write() {
                        self.dernier_shell = Some(Instant::now());
                        if b.fenetres.contains_key(&SHELL) {
                            b.programmer(SHELL);
                        }
                    }
                }
                let partage = self.partage.clone();
                let connues = self.zones.clone();
                let essai = self.ouvrir_cadre().and_then(|c| {
                    c.borner(Instant::now() + DELAI_X);
                    let (zones, bureaux) = if relire || connues.is_none() {
                        let z = c.zones_de_l_ecran(|bande| match partage.try_read() {
                            Ok(b) => crate::agir::physique::dock_lu(&b, bande),
                            // Modèle occupé : la boîte du dock connue au relevé précédent, si elle venait de l'arbre.
                            Err(_) => connues
                                .as_ref()
                                .filter(|z| z.dock_source == Some("arbre de gnome-shell"))
                                .and_then(|z| z.dock),
                        })?;
                        (Some(z), c.bureaux().ok())
                    } else {
                        (connues.clone(), None)
                    };
                    c.afficher(
                        *mode,
                        agent,
                        cause,
                        relire,
                        &cadres_des_zones(zones.as_ref(), zones::allumee),
                    )?;
                    Ok((c.pointeur()?, zones, bureaux))
                });
                match essai {
                    Ok((p, z, bureaux)) => {
                        affiche = true;
                        pointeur = Some(p);
                        self.zones = z;
                        if bureaux.is_some() {
                            self.bureaux = bureaux;
                        }
                        if relire {
                            self.derniere_relecture = Some(Instant::now());
                            let (courant, nombre) =
                                self.bureaux.map(|(c, n, _)| (c, n)).unwrap_or((None, None));
                            self.apercu_bureau = bureau::apercu(&d, courant, nombre);
                        }
                    }
                    Err(m) => self.lacher_cadre(m),
                }
            }
            None => {
                // Plus de garde-fou « prêt » AVANT que le cadre ne parte, et avant le retour au bureau de l'utilisateur (pose,
                // focus rendu : jusqu'à 2 s pendant lesquelles ce fil ne tourne pas) : un agent qui prend l'écran
                // entre-temps attend le cadre de SA réservation, au tour suivant.
                lacher_pret(&d);
                if let Some(c) = self.cadre.as_mut() {
                    c.borner(Instant::now() + DELAI_X);
                    c.retirer();
                }
                // Sans réservation, aucune connexion X11 n'est gardée (elle serait périmée après un redémarrage
                // de la session graphique).
                self.cadre = None;
                self.erreur_x = None;
                self.derniere_relecture = None;
                self.zones = None;
                self.dernier_shell = None;
                self.bureaux = None;
                self.apercu_bureau = Value::Null;
                // Le bureau du pilote : la réservation a disparu (stop, rendre, expiration), l'utilisateur retrouve le
                // bureau où il était — sauf sous STOP : il a repris la main, on ne change plus de bureau.
                if bureau::origine_a_rendre() {
                    if stop.is_some() {
                        bureau::oublier_origine(&d, "stop");
                        journal("fin de réservation sous STOP : pas de retour au bureau d'origine");
                    } else {
                        match bureau::retour(&d, self.milieu.display.as_deref()) {
                            // Dit comme à l'écran : « Espace de travail 1 » est le bureau n° 0.
                            Ok(Some(b)) => {
                                let focus = bureau::lire_memoire(&d)
                                    .retour
                                    .and_then(|r| r.focus)
                                    .map(|f| {
                                        format!(
                                            " ; focus : {} (sa fenêtre {:#x} ; active trouvée {:#x}, à la fin {:#x}{})",
                                            f.issue,
                                            f.fenetre,
                                            f.trouvee,
                                            f.active,
                                            f.detail.map(|m| format!(" — {m}")).unwrap_or_default()
                                        )
                                    })
                                    .unwrap_or_default();
                                journal(&format!(
                                    "fin de réservation : l'utilisateur retrouve son bureau ({}, n° {b}){focus}",
                                    b + 1
                                ))
                            }
                            Ok(None) => {}
                            Err(m) => {
                                // Une seule tentative : on ne s'acharne pas sur un serveur X qui ne répond pas.
                                bureau::oublier_origine(&d, &m);
                                journal(&format!("retour au bureau d'origine impossible : {m}"));
                            }
                        }
                    }
                }
                // `souris` (la position laissée par le pilote) ne vaut que pendant une réservation : hors
                // réservation l'utilisateur bouge sa souris librement, et le prochain pilote ne doit pas en hériter un
                // arrêt. (Un redémarrage du service PENDANT une réservation la garde, elle : L009.)
                if d.chemin("souris").exists() {
                    let _ = std::fs::remove_file(d.chemin("souris"));
                }
            }
        }

        // 2. La vigie : armée tant que le cadre est affiché et qu'aucun STOP n'est posé.
        let capteur_pointeur = affiche && !self.vigie_absente;
        let juger = capteur_pointeur && stop.is_none();
        self.vigie.armer(juger);
        if let (true, Some(p)) = (juger, pointeur) {
            if !self.armee && !gardes::occupe_valide(&d) && !souris_recente(&d) {
                // Position de départ : un `souris` d'une session ancienne déclencherait un faux arrêt.
                let _ = gardes::ecrire_atomique(&d, "souris", &format!("{} {}", p.0, p.1));
            }
            match self.releve_pointeur(&d) {
                Some(vigie::Verdict::Noter(p)) => {
                    let _ = gardes::ecrire_atomique(&d, "souris", &format!("{} {}", p.0, p.1));
                }
                // Un écart n'arrête qu'une fois CONFIRMÉ par un second relevé : un geste entier du pilote glissé
                // entre deux lectures du premier (fil retardé par la charge du poste) laisserait croire à un
                // écart ; au second relevé, `souris` et le pointeur sont de nouveau d'accord. Un vrai geste de
                // l'utilisateur, lui, est toujours là — et si le pilote commence un geste entre-temps, c'est son propre
                // contrôle d'entrée (`[ecran] souris bougée…`) qui arrête.
                Some(vigie::Verdict::Arret(_)) => {
                    if let Some(vigie::Verdict::Arret(raison)) = self.releve_pointeur(&d) {
                        if vigie::poser_stop(&d, &raison) {
                            journal(&format!("ARRÊT : {raison}"));
                            // Posé dans CE tour : la trace au journal des actions et la notification à l'utilisateur (plus
                            // bas) partent dans ce tour aussi. Au tour suivant, un agent rapide avait déjà rendu
                            // l'écran (`ecran stop` en moins de 100 ms) et l'arrêt n'était ni journalisé ni annoncé
                            // (recette du 12/11 sur les binaires release).
                            stop = gardes::lire(&d).stop_en_vigueur().map(String::from).or(Some(raison));
                        }
                    }
                }
                _ => {}
            }
        }
        self.armee = juger;

        // 3. Un arrêt vient de tomber sur une réservation : l'utilisateur est prévenu (poste réel seulement).
        let stop_reserve = stop.is_some() && voulu.is_some();
        if stop_reserve && self.stop_vu == Some(false) {
            let agent = voulu.as_ref().map(|v| v.1.clone()).unwrap_or_else(|| "?".into());
            // Trace au journal des actions : qui était aux commandes, et la raison signée de l'arrêt.
            gardes::journaliser(
                &d,
                &json!({"ts": gardes::horodatage_local(SystemTime::now()), "agent": agent, "commande": "arret",
                        "stop": stop.clone().unwrap_or_default(), "args": [], "sortie": 3, "fenetre": "",
                        "par": "ecran-service"}),
            );
            let coupe = std::env::var("REGARD_NTFY").is_ok_and(|v| v == "0");
            let maintenant = Instant::now();
            if doit_notifier(
                self.milieu.essai,
                d.est_reel(),
                coupe,
                self.derniere_notification,
                maintenant,
            ) {
                self.derniere_notification = Some(maintenant);
                let fait = notifier_arret(&message_arret(&agent, stop.as_deref().unwrap_or("?")));
                journal(&format!("arrêt : {fait}"));
            }
        }
        // Un arrêt vient d'être LEVÉ (`reprendre`) pour une réservation qui dure : si l'utilisateur a changé de bureau
        // pendant l'arrêt, c'est ce bureau-là qu'il faudra lui rendre.
        if self.stop_vu == Some(true) && !stop_reserve && voulu.is_some() {
            if let Some((Some(courant), _, active)) = self.bureaux {
                bureau::apres_reprise(&d, courant, active);
            }
        }
        self.stop_vu = Some(stop_reserve);

        // 4. `pret` : le cadre est affiché ET un capteur d'arrêt d'urgence marche. Réécrit chaque seconde.
        let pret = affiche && capteur_pointeur;
        let d_pret = d.chemin("pret");
        if pret {
            if chaque_seconde || !d_pret.exists() {
                let _ = gardes::ecrire_atomique(
                    &d,
                    "pret",
                    &format!("{} {}", std::process::id(), secondes(SystemTime::now())),
                );
            }
        } else {
            retirer_pret(&d);
        }

        // 5. Battement, détail pour `ecran etat`, ménage.
        let vue = self.cadre.as_ref().and_then(|c| c.vue()).filter(|_| affiche);
        let instantane = json!({
            "pid": std::process::id(),
            "essai": self.milieu.essai,
            "affichage": self.milieu.display,
            "cadre": {
                "affiche": affiche,
                "mode": vue.map(|v| v.mode.nom()),
                "agent": voulu.as_ref().map(|v| v.1.clone()),
                "texte": vue.map(|v| v.texte.clone()),
                "zone": vue.map(|v| v.zone.tableau()),
                "etiquette": vue.map(|v| v.plan.etiquette.tableau()),
                "fenetres": vue.map(|v| v.fenetres.iter().map(|w| format!("{w:#010x}")).collect::<Vec<_>>()),
                "erreur": if voulu.is_some() && !affiche { self.erreur_x.clone() } else { None },
            },
            "vigie": {
                // « Armée » = le fil de la vigie juge pour de bon (pas seulement l'ordre donné) : `ecran reprendre`
                // ne rend la main qu'alors — un geste de l'utilisateur fait à l'instant suivant est vu.
                "armee": juger && self.vigie.juge(),
                "pointeur": capteur_pointeur,
                "source": self.vigie.source(),
                "peripheriques": self.vigie.peripheriques(),
                "fil": self.vigie.vivante(),
                "absente": self.vigie_absente,
            },
            "zones": self.zones.as_ref().filter(|_| affiche).map(|z| {
                let t = |b: &crate::agir::Boite| [b.x, b.y, b.w, b.h];
                json!({
                    "travail": t(&z.travail),
                    "barre": z.barre.as_ref().map(t),
                    "dock": z.dock.as_ref().map(t),
                    "dock_source": z.dock_source,
                    "cadres": self.cadre.as_ref().map(|c| {
                        c.zones_vues()
                            .iter()
                            .map(|v| json!({
                                "zone": v.zone.mot(),
                                "boite": v.boite.tableau(),
                                "allumee": v.couleur == cadre::ORANGE,
                                "fenetres": v.fenetres.iter().map(|w| format!("{w:#010x}")).collect::<Vec<_>>(),
                            }))
                            .collect::<Vec<_>>()
                    }),
                })
            }),
            "bureau": self.apercu_bureau,
            "pret": pret,
            "stop": stop,
        });
        let change = instantane != self.dernier_instantane;
        if change || chaque_seconde {
            let mut avec_ts = instantane.clone();
            avec_ts["ts"] = json!(secondes(SystemTime::now()));
            *instantane_partage().lock().unwrap_or_else(|e| e.into_inner()) = avec_ts.clone();
            let _ = gardes::ecrire_atomique(&d, "poste.json", &avec_ts.to_string());
            self.dernier_instantane = instantane;
        }
        if chaque_seconde {
            self.dernier_battement = Some(Instant::now());
            if affiche {
                let _ = gardes::ecrire_atomique(
                    &d,
                    "vigie",
                    &format!(
                        "{} {:.0} {}",
                        std::process::id(),
                        secondes(SystemTime::now()),
                        self.vigie.peripheriques()
                    ),
                );
            }
            // Un `occupe` orphelin (pid mort ou plus de 30 s) rendrait le capteur du pointeur aveugle.
            if d.chemin("occupe").exists() && !gardes::occupe_valide(&d) {
                let _ = std::fs::remove_file(d.chemin("occupe"));
            }
        }
    }
}

/// Lance le fil du poste (et celui de la vigie physique). À appeler une fois, au démarrage du service.
pub fn lancer(milieu: &'static Milieu, partage: crate::Partage) {
    let d = milieu.dossiers.clone();
    let _ = std::fs::create_dir_all(&d.etat);
    let _ = dossier_tenu().set(d.etat.clone());
    // Une origine notée avant un redémarrage du service reste à rendre à l'utilisateur.
    bureau::reprendre_memoire(&d);
    // Un `pret` d'un service précédent (mort) ne vaut plus rien.
    retirer_pret(&d);
    let absente = vigie_absente_en_essai(milieu.essai);
    let source: Box<dyn vigie::Source> = if absente {
        Box::new(vigie::SourceAucune)
    } else {
        vigie::choisir_source(milieu.essai, &d, journal)
    };
    journal(&format!(
        "cadre et vigie tenus par le service (affichage {}, périphériques : {}{})",
        milieu.display.as_deref().unwrap_or("AUCUN"),
        source.nom(),
        if absente { ", vigie ABSENTE simulée (essai)" } else { "" }
    ));
    let vigie = vigie::lancer(d, source, journal);
    let mut poste = Poste {
        milieu,
        partage,
        zones: None,
        dernier_shell: None,
        bureaux: None,
        apercu_bureau: Value::Null,
        cadre: None,
        reessai: Instant::now(),
        erreur_x: None,
        vigie,
        vigie_absente: absente,
        armee: false,
        stop_vu: None,
        derniere_notification: None,
        dernier_battement: None,
        dernier_instantane: Value::Null,
        derniere_relecture: None,
    };
    let r = std::thread::Builder::new()
        .name("poste".into())
        .spawn(move || loop {
            let debut = Instant::now();
            poste.tour();
            std::thread::sleep(TIC.saturating_sub(debut.elapsed()).max(Duration::from_millis(10)));
        });
    if let Err(e) = r {
        journal(&format!("fil du poste impossible à lancer : {e} — aucune action ne sera permise sur le poste"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn bac() -> (tempfile::TempDir, Dossiers) {
        let t = tempfile::tempdir().expect("dossier temporaire");
        let etat = t.path().join("etat");
        let reel = t.path().join("reel");
        fs::create_dir_all(&etat).expect("etat");
        fs::create_dir_all(&reel).expect("reel");
        (t, Dossiers { etat, reel })
    }

    fn reserver(d: &Dossiers, agent: &str, il_y_a: Duration) {
        fs::write(
            d.chemin("pilote"),
            format!(r#"{{"agent": "{agent}", "pid": 1, "ts": 0}}"#),
        )
        .expect("pilote");
        fs::write(d.chemin("actif"), "x").expect("actif");
        let f = fs::File::options()
            .write(true)
            .open(d.chemin("actif"))
            .expect("actif");
        f.set_modified(SystemTime::now() - il_y_a).expect("date");
    }

    /// Relecture du 12/11 : pendant une action détachée dont la commande a été tuée, `ecran stop` efface la
    /// réservation ; le cadre (et donc la vigie) reste tant que le geste vit.
    #[test]
    fn cadre_tenu_tant_qu_un_geste_vit() {
        let (_t, d) = bac();
        let geste = crate::agir::ActionDecrite::nouvelle("claude", "cliquer", "(520, 362)", false, &d.etat);
        assert_eq!(cadre_voulu_avec(&gardes::lire(&d), None), None);
        assert_eq!(
            cadre_voulu_avec(&gardes::lire(&d), Some(&geste)),
            Some((Mode::Pilote, "claude".into())),
            "réservation effacée, geste en cours : le cadre reste"
        );
        fs::write(d.chemin("stop"), "[vigie] clic").expect("stop");
        assert_eq!(cadre_voulu_avec(&gardes::lire(&d), Some(&geste)).map(|v| v.0), Some(Mode::Arret));
        fs::remove_file(d.chemin("stop")).expect("rm");
        let lecture = crate::agir::ActionDecrite::nouvelle("claude", "attendre", "", true, &d.etat);
        assert_eq!(cadre_voulu_avec(&gardes::lire(&d), Some(&lecture)), None, "une lecture ne tient rien");
    }

    #[test]
    fn le_cadre_suit_la_reservation_et_le_stop() {
        let (_t, d) = bac();
        assert_eq!(cadre_voulu(&gardes::lire(&d)), None, "pas de réservation : pas de cadre");
        reserver(&d, "claude", Duration::from_secs(2));
        assert_eq!(cadre_voulu(&gardes::lire(&d)), Some((Mode::Pilote, "claude".into())));
        reserver(&d, "claude", Duration::from_secs(61));
        assert_eq!(
            cadre_voulu(&gardes::lire(&d)),
            Some((Mode::Reflechit, "claude".into())),
            "plus d'une minute sans action : tirets"
        );
        fs::write(d.chemin("stop"), "[vigie] clic de l'utilisateur à 10:00:00").expect("stop");
        assert_eq!(cadre_voulu(&gardes::lire(&d)), Some((Mode::Arret, "claude".into())));
        // Sous STOP la réservation est gelée : le cadre reste rouge même après 30 min.
        reserver(&d, "claude", Duration::from_secs(1900));
        assert_eq!(cadre_voulu(&gardes::lire(&d)), Some((Mode::Arret, "claude".into())));
        // STOP levé : la réservation de 30 min a expiré, plus de cadre.
        fs::remove_file(d.chemin("stop")).expect("rm");
        assert_eq!(cadre_voulu(&gardes::lire(&d)), None);
        // Un STOP sans réservation ne montre aucun cadre (personne ne pilote).
        fs::remove_file(d.chemin("pilote")).expect("rm");
        fs::write(d.chemin("stop"), "x").expect("stop");
        assert_eq!(cadre_voulu(&gardes::lire(&d)), None);
    }

    #[test]
    fn un_cadre_par_zone_presente_le_dock_a_sa_taille_reelle() {
        let b = |x, y, w, h| crate::agir::Boite { x, y, w, h };
        // Le poste de l'utilisateur : barre de 32 px, dock de 600 px lu dans gnome-shell.
        let z = crate::x11::calculer_zones(2560, 1440, Some(b(0, 32, 2560, 1341)), Some(b(980, 1376, 600, 60)));
        let c = cadres_des_zones(Some(&z), |v| v == ZoneEcran::Dock);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].zone, c[0].boite, c[0].allumee), (ZoneEcran::Barre, Rect::nouveau(0, 0, 2560, 32), false));
        assert_eq!((c[1].zone, c[1].boite, c[1].allumee), (ZoneEcran::Dock, Rect::nouveau(980, 1376, 600, 60), true));
        // Le dock s'allonge : son cadre aussi.
        let z = crate::x11::calculer_zones(2560, 1440, Some(b(0, 32, 2560, 1341)), Some(b(920, 1376, 720, 60)));
        assert_eq!(cadres_des_zones(Some(&z), |_| false)[1].boite, Rect::nouveau(920, 1376, 720, 60));
        // Boîte du dock inconnue : toute sa bande.
        let z = crate::x11::calculer_zones(2560, 1440, Some(b(0, 32, 2560, 1341)), None);
        assert_eq!(cadres_des_zones(Some(&z), |_| false)[1].boite, Rect::nouveau(0, 1373, 2560, 67));
        // Un écran sans barre ni dock (un banc nu) : aucun cadre de zone.
        let z = crate::x11::calculer_zones(2560, 1440, None, None);
        assert!(cadres_des_zones(Some(&z), |_| true).is_empty());
        assert!(cadres_des_zones(None, |_| true).is_empty());
    }

    #[test]
    fn un_stop_du_dossier_reel_rougit_aussi_le_cadre_d_un_essai() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        fs::write(d.reel.join("stop"), "[cadre] souris bougée par l'utilisateur").expect("stop réel");
        assert_eq!(cadre_voulu(&gardes::lire(&d)).map(|v| v.0), Some(Mode::Arret));
    }

    #[test]
    fn expiration_sous_verrou_et_jamais_sous_stop() {
        let (_t, d) = bac();
        reserver(&d, "codex", Duration::from_secs(1900));
        // Une commande tient le verrou : on n'efface rien, on repassera.
        let tenu = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(d.chemin("verrou"))
            .expect("verrou");
        tenu.lock().expect("verrou pris");
        assert_eq!(expirer(&d), None);
        assert!(d.chemin("pilote").exists());
        drop(tenu);
        // Sous STOP : gelée.
        fs::write(d.chemin("stop"), "x").expect("stop");
        assert_eq!(expirer(&d), None);
        assert!(d.chemin("pilote").exists());
        fs::remove_file(d.chemin("stop")).expect("rm");
        // Expirée, verrou libre : effacée et journalisée.
        assert_eq!(expirer(&d), Some("codex".into()));
        assert!(!d.chemin("pilote").exists());
        let j = fs::read_to_string(d.journal()).expect("journal");
        let v: Value = serde_json::from_str(j.trim()).expect("json");
        assert_eq!(v["commande"], "expiration");
        assert_eq!(v["agent"], "codex");
        // Une réservation en cours n'est jamais effacée.
        reserver(&d, "claude", Duration::from_secs(10));
        assert_eq!(expirer(&d), None);
        assert!(d.chemin("pilote").exists());
    }

    #[test]
    fn notification_d_arret_jamais_en_essai_et_au_plus_une_par_minute() {
        let t = Instant::now();
        assert!(doit_notifier(false, true, false, None, t));
        assert!(!doit_notifier(true, true, false, None, t), "jamais dans un banc");
        assert!(!doit_notifier(false, false, false, None, t), "jamais hors du dossier réel");
        assert!(!doit_notifier(false, true, true, None, t), "REGARD_NTFY=0");
        assert!(!doit_notifier(false, true, false, Some(t), t + Duration::from_secs(30)));
        assert!(doit_notifier(false, true, false, Some(t), t + Duration::from_secs(61)));
    }

    #[test]
    fn message_d_arret_sans_controle_ni_debordement() {
        let m = message_arret("claude", "[cadre] souris bougée par l'utilisateur (10,20 → 300,400) à 18:06:15");
        assert_eq!(
            m,
            "claude est arrêté : [cadre] souris bougée par l'utilisateur (10,20 → 300,400) à 18:06:15. Il ne reprendra que sur ton GO (`ecran reprendre`)."
        );
        let m = message_arret("a\nb", &format!("x\u{7}{}", "y".repeat(500)));
        assert!(!m.chars().any(|c| c.is_control()), "{m:?}");
        assert!(m.chars().count() < 300);
    }

    #[test]
    fn pret_d_un_autre_processus_vivant_n_est_jamais_efface() {
        let (_t, d) = bac();
        // Le nôtre : effacé.
        fs::write(d.chemin("pret"), format!("{} 0", std::process::id())).expect("pret");
        retirer_pret(&d);
        assert!(!d.chemin("pret").exists());
        // Un processus mort : effacé.
        fs::write(d.chemin("pret"), "999999999 0").expect("pret");
        retirer_pret(&d);
        assert!(!d.chemin("pret").exists());
        // Un autre processus vivant (le pid 1) : gardé.
        fs::write(d.chemin("pret"), "1 0").expect("pret");
        retirer_pret(&d);
        assert!(d.chemin("pret").exists());
        // Illisible : effacé.
        fs::write(d.chemin("pret"), "pas un pid").expect("pret");
        retirer_pret(&d);
        assert!(!d.chemin("pret").exists());
    }

    /// Relecture du 03/12 : le garde-fou « prêt » survivait au cadre, en fichier ET en mémoire, le temps du retour au
    /// bureau de l'utilisateur. `lacher_pret` (appelé avant tout retrait du cadre) retire les deux.
    #[test]
    fn lacher_pret_retire_le_fichier_et_l_instantane() {
        let (_t, d) = bac();
        fs::write(d.chemin("pret"), format!("{} 0", std::process::id())).expect("pret");
        let frais = secondes(SystemTime::now());
        *instantane_partage().lock().unwrap_or_else(|e| e.into_inner()) =
            json!({"pret": true, "ts": frais, "cadre": {"affiche": true}});
        lacher_pret(&d);
        assert!(!d.chemin("pret").exists(), "fichier");
        let v = instantane();
        assert_eq!(v["pret"], json!(false), "en mémoire : {v}");
        // Le reste de l'instantané est gardé (il est récrit en entier à la fin du tour).
        assert_eq!(v["ts"], json!(frais));
    }

    #[test]
    fn position_de_reference_recente_gardee() {
        let (_t, d) = bac();
        assert!(!souris_recente(&d));
        fs::write(d.chemin("souris"), "10 20").expect("souris");
        assert!(souris_recente(&d));
        let f = fs::File::options().write(true).open(d.chemin("souris")).expect("souris");
        f.set_modified(SystemTime::now() - Duration::from_secs(400)).expect("date");
        assert!(!souris_recente(&d), "plus de 300 s : la position courante la remplacera");
    }

    #[test]
    fn sans_fil_du_poste_le_fichier_pret_fait_foi() {
        // Dans les tests unitaires aucun fil ne tient de dossier : `gardes::lire` s'en remet au fichier.
        let (_t, d) = bac();
        assert_eq!(garde_fou_tenu(&d), None);
    }

    #[test]
    fn coutures_d_essai_ignorees_sans_milieu_d_essai() {
        // `vigie_absente_en_essai` ne vaut qu'en essai (sur le poste réel la variable est ignorée).
        assert!(!vigie_absente_en_essai(false));
    }
}
