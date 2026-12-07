//! Le bureau du pilote (01-conception § 2 ter) : un bureau virtuel à part, où s'ouvrent les applis que l'agent
//! lance, pour que ses gestes ne tombent pas dans les fenêtres de l'utilisateur.
//!
//! - **Lequel** : le bureau qui héberge déjà une fenêtre placée par le pilote (elles survivent à `ecran stop`) ;
//!   sinon le DERNIER bureau s'il est vide (avec les bureaux dynamiques de GNOME il l'est toujours) ; sinon un bureau
//!   de plus, demandé au gestionnaire (`_NET_NUMBER_OF_DESKTOPS`, EWMH). Rien n'est codé en dur.
//! - **Quand** : `ecran lancer` y passe AVANT d'ouvrir l'appli ([`aller`]) : sa fenêtre naît donc directement sur le
//!   bureau du pilote, sans être déplacée ; elle y est ensuite retenue ([`accueillir`], qui ne la déplace que si elle
//!   s'est ouverte ailleurs). `ecran prendre --bureau` y passe tout de suite. `ecran prendre` seul ne change PAS de
//!   bureau : les scripts qui pilotent une fenêtre déjà affichée (un logiciel métier, par exemple) continuent de marcher.
//!   `prendre --ici` renonce au bureau du pilote pour cette réservation ([`Mode::Ici`]).
//! - **Sans bousculer le gestionnaire de fenêtres** : mesuré au banc le 12/11/2026 (mutter 46), une fenêtre déplacée
//!   vers un autre bureau PENDANT son animation d'ouverture, suivie aussitôt d'un changement de bureau, reste à
//!   moitié affichée et ne reçoit plus aucun clic. D'où l'ordre « le bureau d'abord, l'appli ensuite », une pose
//!   après chaque changement de bureau, et une attente avant le rare déplacement d'une fenêtre qui vient de naître.
//! - **Le retour** : à la première bascule, le bureau où était l'utilisateur est noté ; quand la réservation disparaît
//!   (`stop`, `rendre`, expiration), le fil du poste l'y ramène ([`retour`]) — seulement si la vue est encore sur le
//!   bureau du pilote (il a pu changer de bureau lui-même), et JAMAIS sous STOP : l'utilisateur a repris la main, on ne
//!   bouge plus rien ([`oublier_origine`]).
//! - **Le focus rendu** (défaut 3 du 12/11 : après `ecran stop`, « Desktop Icons 1 » active au lieu de VS Code) :
//!   la fenêtre ACTIVE de l'utilisateur est notée avec son bureau ; au retour, si elle vit encore, est sur le bureau rejoint
//!   et que la vue y est bien, elle est réactivée (`_NET_ACTIVE_WINDOW`, source « pager », horodatage du serveur)
//!   et RELUE. Pourquoi il le faut : sur le bureau du pilote VIDE (à l'arrivée, avant que l'appli ne s'ouvre, ou
//!   une fois l'appli fermée), mutter donne le focus à la seule fenêtre qui s'y trouve, celle des icônes du bureau
//!   (DING, collée sur TOUS les bureaux) ; elle devient la plus récemment utilisée de chaque bureau, celui de l'utilisateur
//!   compris, et mutter la lui donne quand la vue revient (vu au banc, GNOME Shell 46 à bureaux dynamiques et
//!   mutter seul, le 03/12). On ne reprend jamais le focus à une fenêtre ordinaire du bureau de l'utilisateur (il a pu la
//!   choisir), ni sous STOP, ni si une réservation a repris ([`decider_focus`]). Toutes les demandes portent UN
//!   horodatage du serveur pris avant la décision (mutter refuse alors de lui-même une demande plus ancienne qu'un
//!   geste de l'utilisateur), et tout est relu et redécidé avant la seconde ([`activer_sous_garde`]).
//! - **Jamais une fenêtre de l'utilisateur** : seule la fenêtre que `lancer` vient d'ouvrir est déplacée, après le contrôle
//!   des fenêtres de l'utilisateur (`pont.rs`). Aucune fenêtre déjà là n'est déplacée.
//!
//! État : `bureau.json` dans le dossier d'état (le bureau du pilote, ses fenêtres, l'origine à rendre). Les routes
//! (`POST /bureau`, `POST /fenetre`) contrôlent STOP, réservation et dossier d'état avant d'appeler ce module.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agir::gardes::{self, Dossiers};
use crate::entrees::ConnexionX;
use crate::x11;

/// `_NET_WM_DESKTOP` = `0xFFFFFFFF` : la fenêtre est sur tous les bureaux.
const TOUS: u32 = u32::MAX;
/// Chaque opération sur les bureaux est bornée par ce délai.
const DELAI: Duration = Duration::from_secs(3);
/// Au plus ce nombre de fenêtres du pilote retenues.
const FENETRES_MAX: usize = 32;
/// Après un changement de bureau, le gestionnaire de fenêtres finit son animation (250 ms sous GNOME) avant qu'on
/// lui demande autre chose.
const POSE_APRES_BASCULE: Duration = Duration::from_millis(350);
/// Une fenêtre qui vient de naître n'est jamais déplacée pendant son animation d'ouverture.
const POSE_AVANT_DEPLACEMENT: Duration = Duration::from_millis(700);

/// Ce que la réservation dit du bureau du pilote (clé `bureau` du fichier `pilote`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Défaut : les applis lancées s'ouvrent sur le bureau du pilote.
    Pilote,
    /// `prendre --ici` : tout reste sur le bureau courant, aucun changement de bureau.
    Ici,
}

impl Mode {
    pub fn mot(self) -> &'static str {
        match self {
            Mode::Pilote => "pilote",
            Mode::Ici => "ici",
        }
    }
}

/// Le mode lu dans une réservation (`{"agent": …, "bureau": "ici"}`) : `Ici` seulement s'il est écrit.
pub fn mode_de(pilote: &str) -> Mode {
    serde_json::from_str::<Value>(pilote)
        .ok()
        .and_then(|v| v.get("bureau").and_then(|b| b.as_str()).map(String::from))
        .filter(|b| b == "ici")
        .map_or(Mode::Pilote, |_| Mode::Ici)
}

/// Le mode de la réservation en cours (sans réservation : le défaut).
pub fn mode(d: &Dossiers) -> Mode {
    std::fs::read_to_string(d.chemin("pilote"))
        .map(|s| mode_de(&s))
        .unwrap_or(Mode::Pilote)
}

/// Une fenêtre placée par le pilote sur son bureau.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placee {
    pub wid: u32,
    /// `_NET_WM_PID` au placement : un identifiant X repris par une autre appli n'est pas « la nôtre ».
    #[serde(default)]
    pub pid: Option<u32>,
}

/// Ce que la dernière fin de réservation a fait de la vue (`ecran stop` et `ecran rendre` le disent).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Retour {
    pub ts: f64,
    /// Le bureau rejoint ; `None` : la vue n'a pas bougé.
    pub vers: Option<u32>,
    /// `retour`, `ailleurs` (l'utilisateur avait déjà changé de bureau), `stop` (arrêt en vigueur), ou l'erreur.
    pub raison: String,
    /// Ce qu'est devenu le focus après le retour (absent : pas de retour, ou aucune fenêtre notée).
    #[serde(default)]
    pub focus: Option<FocusRendu>,
}

/// Le focus après le retour : sa fenêtre d'avant, ce qu'on en a fait, la fenêtre active RELUE à la fin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusRendu {
    /// `rendu` (réactivée par le pilote, relue), `deja` (le gestionnaire de fenêtres l'avait fait), `laisse` (une
    /// autre fenêtre de son bureau a le focus : on ne la lui reprend pas), `fermee`, `ailleurs` (elle n'est plus sur
    /// ce bureau), `vue` (la vue a rechangé de bureau), `stop`, `reprise` (une réservation a recommencé), `echec`.
    pub issue: String,
    /// Sa fenêtre d'avant.
    pub fenetre: u32,
    /// La fenêtre active relue à la fin (0 : aucune ou illisible).
    pub active: u32,
    /// La fenêtre active trouvée après la bascule, avant toute demande : celle que le gestionnaire avait choisie.
    #[serde(default)]
    pub trouvee: u32,
    #[serde(default)]
    pub detail: Option<String>,
}

/// `bureau.json` : ce que le pilote sait de son bureau d'une commande à l'autre (et d'un redémarrage du service).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Memoire {
    /// Le bureau du pilote (numéro au dernier choix).
    #[serde(default)]
    pub pilote: Option<u32>,
    /// Les fenêtres qu'il y a placées, la plus récente en dernier.
    #[serde(default)]
    pub fenetres: Vec<Placee>,
    /// Le bureau où était l'utilisateur à la première bascule de cette réservation : à lui rendre.
    #[serde(default)]
    pub origine: Option<u32>,
    /// Sa fenêtre d'appli la plus haute d'alors : si les numéros de bureaux ont glissé, on retrouve SON bureau par
    /// elle.
    #[serde(default)]
    pub origine_fenetre: Option<u32>,
    /// Sa fenêtre ACTIVE d'alors (`_NET_ACTIVE_WINDOW`) : elle reprend le focus au retour.
    #[serde(default)]
    pub origine_active: Option<u32>,
    /// `_NET_WM_PID` de cette fenêtre : un identifiant X repris par une autre appli n'est pas « la sienne ».
    #[serde(default)]
    pub origine_active_pid: Option<u32>,
    #[serde(default)]
    pub agent: Option<String>,
    /// Le bureau du pilote a été créé par nous (gestionnaire à bureaux fixes).
    #[serde(default)]
    pub cree: bool,
    /// Ce qu'a fait la dernière fin de réservation (effacé à la bascule suivante).
    #[serde(default)]
    pub retour: Option<Retour>,
    #[serde(default)]
    pub ts: f64,
}

fn verrou() -> MutexGuard<'static, ()> {
    static V: OnceLock<Mutex<()>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Une origine est-elle à rendre ? (Lu par le fil du poste dix fois par seconde : en mémoire, pas sur le disque.)
static A_RENDRE: AtomicBool = AtomicBool::new(false);

pub fn origine_a_rendre() -> bool {
    A_RENDRE.load(Ordering::Relaxed)
}

pub fn lire_memoire(d: &Dossiers) -> Memoire {
    std::fs::read_to_string(d.chemin("bureau.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn maintenant() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs_f64())
        .unwrap_or(0.0)
}

fn ecrire_memoire(d: &Dossiers, m: &Memoire) {
    let mut m = m.clone();
    m.ts = maintenant();
    if let Ok(s) = serde_json::to_string(&m) {
        let _ = gardes::ecrire_atomique(d, "bureau.json", &s);
    }
    A_RENDRE.store(m.origine.is_some(), Ordering::Relaxed);
}

/// Au démarrage du service : une origine notée avant un redémarrage reste à rendre.
pub fn reprendre_memoire(d: &Dossiers) {
    A_RENDRE.store(lire_memoire(d).origine.is_some(), Ordering::Relaxed);
}

/// Ce que le serveur X dit des bureaux à un instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Etat {
    pub courant: u32,
    pub nombre: u32,
    /// Fenêtres d'appli par bureau (ni docks, ni fond de bureau, ni fenêtres « sur tous les bureaux »).
    pub occupation: Vec<u32>,
    /// La fenêtre d'appli la plus haute du bureau courant (hors celle qu'on place) : celle de l'utilisateur, par laquelle
    /// on retrouvera SON bureau. 0 : aucune.
    pub temoin: u32,
    /// La fenêtre active (`_NET_ACTIVE_WINDOW`, hors celle qu'on place). 0 : aucune.
    pub active: u32,
}

fn ouvrir(display: Option<&str>) -> Result<ConnexionX, String> {
    let x = ConnexionX::ouvrir(display)?;
    x.borner(Some(Instant::now() + DELAI));
    Ok(x)
}

/// L'état des bureaux ; `sauf` : une fenêtre à ne pas compter (celle qu'on s'apprête à placer).
fn etat(x: &ConnexionX, sauf: Option<u32>) -> Result<Etat, String> {
    let (courant, nombre) = x11::bureaux(x)?;
    let (Some(courant), Some(nombre)) = (courant, nombre) else {
        return Err("le gestionnaire de fenêtres ne publie pas ses bureaux (EWMH)".into());
    };
    if nombre == 0 {
        return Err("aucun bureau".into());
    }
    let mut occupation = vec![0u32; nombre as usize];
    let mut sur_le_courant: Vec<u32> = vec![];
    for w in x11::clientes(x)? {
        if Some(w) == sauf {
            continue;
        }
        let Some(b) = x11::bureau_de(x, w)? else {
            continue;
        };
        if b == TOUS || b >= nombre {
            continue;
        }
        let decor = x11::est_de_type(x, w, "_NET_WM_WINDOW_TYPE_DOCK").unwrap_or(false)
            || x11::est_de_type(x, w, "_NET_WM_WINDOW_TYPE_DESKTOP").unwrap_or(false);
        if !decor {
            occupation[b as usize] += 1;
            if b == courant {
                sur_le_courant.push(w);
            }
        }
    }
    // La plus haute de l'empilement parmi les fenêtres d'appli du bureau courant.
    let pile = x11::empilement(x).unwrap_or_default();
    let temoin = pile
        .iter()
        .rev()
        .find(|w| sur_le_courant.contains(w))
        .or(sur_le_courant.last())
        .copied()
        .unwrap_or(0);
    let active = x11::fenetre_active(x)
        .ok()
        .filter(|a| Some(*a) != sauf)
        .unwrap_or(0);
    Ok(Etat {
        courant,
        nombre,
        occupation,
        temoin,
        active,
    })
}

/// Où mettre le bureau du pilote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choix {
    /// Un bureau qui existe déjà.
    Existant(u32),
    /// Aucun ne convient : en demander un de plus au gestionnaire (il portera le numéro `nombre`).
    ACreer,
}

/// Le choix (pur) : le bureau `retenu` (celui d'une fenêtre du pilote encore ouverte) s'il existe ; sinon le dernier
/// bureau s'il est vide ; sinon un bureau à créer. Jamais un bureau occupé par d'autres.
pub fn choisir(nombre: u32, occupation: &[u32], retenu: Option<u32>) -> Choix {
    if let Some(r) = retenu.filter(|r| *r < nombre) {
        return Choix::Existant(r);
    }
    match nombre.checked_sub(1) {
        Some(dernier) if occupation.get(dernier as usize) == Some(&0) => Choix::Existant(dernier),
        _ => Choix::ACreer,
    }
}

/// Le bureau d'une fenêtre placée par le pilote et toujours ouverte (la plus récente d'abord) ; la liste est
/// purgée des fenêtres fermées.
fn retenu(x: &ConnexionX, m: &mut Memoire, nombre: u32) -> Option<u32> {
    let clientes = x11::clientes(x).unwrap_or_default();
    m.fenetres
        .retain(|p| clientes.contains(&p.wid) && (p.pid.is_none() || x11::pid_de(x, p.wid) == p.pid));
    m.fenetres
        .iter()
        .rev()
        .filter_map(|p| x11::bureau_de(x, p.wid).ok().flatten())
        .find(|b| *b != TOUS && *b < nombre)
}

/// Le bureau du pilote, créé au besoin. Rend son numéro et « créé à l'instant ».
fn assurer(x: &ConnexionX, m: &mut Memoire, e: &Etat) -> Result<(u32, bool), String> {
    let r = retenu(x, m, e.nombre);
    match choisir(e.nombre, &e.occupation, r) {
        Choix::Existant(b) => Ok((b, false)),
        Choix::ACreer => {
            if x11::demander_bureaux(x, e.nombre + 1)? {
                m.cree = true;
                Ok((e.nombre, true))
            } else {
                Err(format!(
                    "pas de bureau libre pour le pilote : le dernier des {} bureaux est occupé et le gestionnaire n'en crée pas sur demande",
                    e.nombre
                ))
            }
        }
    }
}

/// Ce qu'une opération a fait.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Compte {
    /// Le bureau du pilote.
    pub pilote: u32,
    /// Le bureau à rendre à l'utilisateur (noté à la première bascule).
    pub origine: Option<u32>,
    /// La vue a changé de bureau.
    pub bascule: bool,
    /// Le bureau du pilote vient d'être créé.
    pub cree: bool,
    /// La fenêtre placée (`accueillir`).
    pub fenetre: Option<u32>,
}

fn noter_origine(x: &ConnexionX, m: &mut Memoire, e: &Etat, pilote: u32) {
    m.retour = None;
    if m.origine.is_none() && e.courant != pilote {
        m.origine = Some(e.courant);
        m.origine_fenetre = (e.temoin != 0).then_some(e.temoin);
        // Sa fenêtre active, celle qui reprendra le focus au retour (jamais une fenêtre du pilote).
        let active = (e.active != 0 && !m.fenetres.iter().any(|p| p.wid == e.active)).then_some(e.active);
        m.origine_active = active;
        m.origine_active_pid = active.and_then(|w| x11::pid_de(x, w));
    }
}

/// `ecran prendre --bureau` : passe sur le bureau du pilote (créé au besoin) et note où était l'utilisateur.
pub fn aller(d: &Dossiers, display: Option<&str>, agent: &str) -> Result<Compte, String> {
    let _v = verrou();
    let x = ouvrir(display)?;
    let mut m = lire_memoire(d);
    let e = etat(&x, None)?;
    let (pilote, cree) = assurer(&x, &mut m, &e)?;
    noter_origine(&x, &mut m, &e, pilote);
    let bascule = e.courant != pilote;
    if bascule {
        x11::aller_au_bureau(&x, pilote)?;
    }
    m.pilote = Some(pilote);
    m.agent = Some(agent.to_string());
    ecrire_memoire(d, &m);
    if bascule {
        std::thread::sleep(POSE_APRES_BASCULE);
    }
    Ok(Compte {
        pilote,
        origine: m.origine,
        bascule,
        cree,
        fenetre: None,
    })
}

/// `ecran lancer` : retient la fenêtre qu'il vient d'ouvrir sur le bureau du pilote. `lancer` y est passé AVANT
/// d'ouvrir l'appli : elle y est donc déjà, et rien n'est déplacé. Si elle s'est ouverte ailleurs (une appli qui
/// choisit son bureau), elle y est amenée après son animation d'ouverture (confirmé par relecture), et la vue suit.
/// L'APPELANT a vérifié que ce n'est pas une fenêtre de l'utilisateur.
pub fn accueillir(d: &Dossiers, display: Option<&str>, wid: u32, agent: &str) -> Result<Compte, String> {
    let _v = verrou();
    let x = ouvrir(display)?;
    let mut m = lire_memoire(d);
    let e = etat(&x, Some(wid))?;
    let (pilote, cree) = assurer(&x, &mut m, &e)?;
    match x11::bureau_de(&x, wid)? {
        Some(b) if b == pilote || b == TOUS => {}
        _ => {
            std::thread::sleep(POSE_AVANT_DEPLACEMENT);
            x.borner(Some(Instant::now() + DELAI));
            x11::deplacer_vers_bureau(&x, wid, pilote)?;
        }
    }
    noter_origine(&x, &mut m, &e, pilote);
    let bascule = e.courant != pilote;
    if bascule {
        x11::aller_au_bureau(&x, pilote)?;
        std::thread::sleep(POSE_APRES_BASCULE);
    }
    m.fenetres.retain(|p| p.wid != wid);
    m.fenetres.push(Placee {
        wid,
        pid: x11::pid_de(&x, wid),
    });
    if m.fenetres.len() > FENETRES_MAX {
        let trop = m.fenetres.len() - FENETRES_MAX;
        m.fenetres.drain(..trop);
    }
    m.pilote = Some(pilote);
    m.agent = Some(agent.to_string());
    ecrire_memoire(d, &m);
    Ok(Compte {
        pilote,
        origine: m.origine,
        bascule,
        cree,
        fenetre: Some(wid),
    })
}

/// Où ramener l'utilisateur (pur) : le bureau de sa fenêtre d'alors si elle vit encore, sinon le numéro noté, borné.
pub fn destination(origine: u32, bureau_de_sa_fenetre: Option<u32>, nombre: u32) -> u32 {
    bureau_de_sa_fenetre
        .filter(|b| *b != TOUS && *b < nombre)
        .unwrap_or_else(|| origine.min(nombre.saturating_sub(1)))
}

/// Fin de réservation : ramène l'utilisateur sur son bureau d'origine, si la vue est encore sur le bureau du pilote, puis
/// rend le focus à sa fenêtre d'avant ([`rendre_focus`]). Rend le bureau rejoint (`None` : rien à faire, ou l'utilisateur
/// avait déjà changé de bureau). L'origine est oubliée.
pub fn retour(d: &Dossiers, display: Option<&str>) -> Result<Option<u32>, String> {
    let _v = verrou();
    let mut m = lire_memoire(d);
    let Some(origine) = m.origine else {
        A_RENDRE.store(false, Ordering::Relaxed);
        return Ok(None);
    };
    let x = ouvrir(display)?;
    let e = etat(&x, None)?;
    let sa_fenetre = m
        .origine_fenetre
        .filter(|w| x11::clientes(&x).unwrap_or_default().contains(w))
        .and_then(|w| x11::bureau_de(&x, w).ok().flatten());
    let cible = destination(origine, sa_fenetre, e.nombre);
    let fait = if Some(e.courant) == m.pilote && cible != e.courant {
        x11::aller_au_bureau(&x, cible)?;
        Some(cible)
    } else {
        None
    };
    // Le focus seulement si la vue est revenue : sinon l'utilisateur est ailleurs, de lui-même, et rien ne bouge.
    let focus = fait.and_then(|cible| rendre_focus(d, &x, &m, cible, e.active));
    m.origine = None;
    m.origine_fenetre = None;
    m.origine_active = None;
    m.origine_active_pid = None;
    m.retour = Some(Retour {
        ts: maintenant(),
        vers: fait,
        raison: if fait.is_some() { "retour" } else { "ailleurs" }.into(),
        focus,
    });
    ecrire_memoire(d, &m);
    Ok(fait)
}

/// Ce qu'on sait au moment de rendre le focus, tout RELU (serveur X après la bascule, dossier d'état).
#[derive(Clone, Copy, Debug)]
pub struct Situation {
    /// Un STOP est en vigueur.
    pub stop: bool,
    /// Une réservation a recommencé entre-temps.
    pub reservee: bool,
    /// Sa fenêtre d'avant existe encore (même identifiant, même processus).
    pub vivante: bool,
    /// Le bureau de sa fenêtre (`None` : illisible ; `0xFFFFFFFF` : tous).
    pub son_bureau: Option<u32>,
    /// Le bureau rejoint.
    pub cible: u32,
    /// Le bureau courant relu (`None` : illisible).
    pub courant: Option<u32>,
    /// Sa fenêtre d'avant.
    pub fenetre: u32,
    /// La fenêtre active relue.
    pub active: u32,
    /// `active` est une fenêtre que l'utilisateur a pu choisir : une fenêtre ordinaire de SON bureau, qui n'est ni celle
    /// qui avait le focus sur le bureau du pilote, ni une fenêtre collée sur tous les bureaux (les icônes du
    /// bureau), ni une fenêtre de bureau ou de dock, ni une fenêtre du pilote ([`choisie_par_l_utilisateur`]).
    pub choisie: bool,
}

/// Ce qu'on fait du focus au retour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// STOP : l'utilisateur a repris la main, on ne bouge plus rien.
    Stop,
    /// Une réservation a recommencé : son prochain geste vise la fenêtre active, on n'y touche pas.
    Reprise,
    /// Sa fenêtre d'avant est fermée (ou son identifiant est passé à une autre appli).
    Fermee,
    /// La vue n'est plus sur le bureau rejoint.
    Vue,
    /// Sa fenêtre n'est plus sur ce bureau.
    Ailleurs,
    /// Elle a déjà le focus (le gestionnaire de fenêtres l'a rendu).
    Deja,
    /// Une autre fenêtre de son bureau a le focus : peut-être son choix, on ne la lui reprend pas.
    Laisse,
    /// Le focus est resté à une fenêtre qui n'est pas un choix de l'utilisateur : on le rend à la sienne.
    Rendre,
}

impl Decision {
    pub fn mot(self) -> &'static str {
        match self {
            Decision::Stop => "stop",
            Decision::Reprise => "reprise",
            Decision::Fermee => "fermee",
            Decision::Vue => "vue",
            Decision::Ailleurs => "ailleurs",
            Decision::Deja => "deja",
            Decision::Laisse => "laisse",
            Decision::Rendre => "rendu",
        }
    }
}

/// La décision (pure), dans l'ordre : jamais sous STOP ni sous une nouvelle réservation ; seulement pour une
/// fenêtre qui vit, sur le bureau où la vue est bien revenue ; jamais contre une fenêtre que l'utilisateur a pu choisir.
pub fn decider_focus(s: &Situation) -> Decision {
    if s.stop {
        return Decision::Stop;
    }
    if s.reservee {
        return Decision::Reprise;
    }
    if !s.vivante {
        return Decision::Fermee;
    }
    if s.courant != Some(s.cible) {
        return Decision::Vue;
    }
    if !matches!(s.son_bureau, Some(b) if b == s.cible || b == TOUS) {
        return Decision::Ailleurs;
    }
    if s.active == s.fenetre {
        return Decision::Deja;
    }
    if s.choisie {
        return Decision::Laisse;
    }
    Decision::Rendre
}

/// Une fenêtre de bureau (les icônes) ou de dock : jamais un choix de l'utilisateur.
fn decor(x: &ConnexionX, w: u32) -> bool {
    x11::est_de_type(x, w, "_NET_WM_WINDOW_TYPE_DESKTOP").unwrap_or(false)
        || x11::est_de_type(x, w, "_NET_WM_WINDOW_TYPE_DOCK").unwrap_or(false)
}

/// `active` est-elle une fenêtre que l'utilisateur a pu choisir (voir [`Situation::choisie`]) ? `avant` : la fenêtre
/// active sur le bureau du pilote, juste avant la bascule (le focus qui a « suivi » la vue n'est pas un choix).
fn choisie_par_l_utilisateur(x: &ConnexionX, m: &Memoire, active: u32, avant: u32, cible: u32) -> bool {
    if active == 0 || active == avant || m.fenetres.iter().any(|p| p.wid == active) {
        return false;
    }
    let sur_son_bureau = x11::bureau_de(x, active).ok().flatten() == Some(cible);
    sur_son_bureau && !decor(x, active)
}

/// Tout ce que la décision demande, RELU à l'instant (serveur X, dossier d'état) ; `choisie` juge la fenêtre active
/// relue.
fn relire_situation(
    d: &Dossiers,
    x: &ConnexionX,
    m: &Memoire,
    w: u32,
    cible: u32,
    choisie: impl Fn(u32) -> bool,
) -> Situation {
    let vivante = x11::clientes(x).unwrap_or_default().contains(&w)
        && (m.origine_active_pid.is_none() || x11::pid_de(x, w) == m.origine_active_pid);
    let active = x11::fenetre_active(x).unwrap_or(0);
    let g = gardes::lire(d);
    Situation {
        stop: g.stop_en_vigueur().is_some(),
        reservee: g.reservation.is_some(),
        vivante,
        son_bureau: x11::bureau_de(x, w).ok().flatten(),
        cible,
        courant: x11::bureaux(x).ok().and_then(|b| b.0),
        fenetre: w,
        active,
        choisie: choisie(active),
    }
}

/// Deux demandes d'activation au plus, à cet écart.
const DEMANDES_FOCUS: u32 = 2;
const ENTRE_DEMANDES: Duration = Duration::from_millis(500);
/// Le focus rendu (demandes et relectures) ne dure jamais plus.
const LIMITE_FOCUS: Duration = Duration::from_millis(1200);

/// Les demandes d'activation de SA fenêtre, séparées du serveur X pour être éprouvées sans lui :
/// - `heure` : UN horodatage du serveur, pris avant la décision, porté par TOUTES les demandes (`demander`) — un
///   geste de l'utilisateur fait après rend la demande « plus ancienne que son dernier geste », et mutter la refuse de
///   lui-même ;
/// - avant chaque demande qui suit la première (décidée à l'instant), tout est relu et redécidé (`relire`, puis
///   [`decider_focus`]) : un STOP posé entre-temps, une réservation qui reprend, la vue qui change de bureau, une
///   autre fenêtre devenue active, et plus rien ne part ;
/// - `confirmer(délai)` : sa fenêtre est-elle relue active dans ce délai ?
///
/// Rend [`Decision::Rendre`] si sa fenêtre a le focus (relu), la décision qui a interrompu, ou l'échec.
fn activer_sous_garde(
    heure: u32,
    mut relire: impl FnMut() -> Situation,
    mut demander: impl FnMut(u32) -> Result<(), String>,
    mut confirmer: impl FnMut(Duration) -> bool,
    limite: Instant,
) -> Result<Decision, String> {
    let debut = Instant::now();
    let mut demandes = 0;
    while demandes < DEMANDES_FOCUS && Instant::now() < limite {
        if demandes > 0 {
            match decider_focus(&relire()) {
                Decision::Rendre => {}
                // Sa fenêtre est devenue active entre-temps : c'est la demande précédente, arrivée en retard.
                Decision::Deja => return Ok(Decision::Rendre),
                autre => return Ok(autre),
            }
        }
        demander(heure)?;
        demandes += 1;
        if confirmer(ENTRE_DEMANDES.min(limite.saturating_duration_since(Instant::now()))) {
            return Ok(Decision::Rendre);
        }
    }
    Err(format!(
        "toujours pas active après {} ms ({demandes} demande(s))",
        debut.elapsed().as_millis()
    ))
}

/// Sa fenêtre est-elle relue active dans ce délai (relue toutes les 15 ms) ?
fn attendre_active(x: &ConnexionX, w: u32, delai: Duration) -> bool {
    let fin = Instant::now() + delai;
    loop {
        if x11::fenetre_active(x).ok() == Some(w) {
            return true;
        }
        if Instant::now() >= fin {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Après la bascule vers `cible` : rend le focus à la fenêtre qui était active quand le pilote a bougé la vue, et
/// le RELIT. `avant` : la fenêtre active juste avant la bascule. `None` : aucune fenêtre notée (l'utilisateur n'en avait
/// pas d'active), rien à faire.
fn rendre_focus(
    d: &Dossiers,
    x: &ConnexionX,
    m: &Memoire,
    cible: u32,
    avant: u32,
) -> Option<FocusRendu> {
    let w = m.origine_active?;
    // Le gestionnaire choisit SON focus en changeant de bureau (puis finit son animation) : on le laisse faire,
    // et on relit tout après.
    std::thread::sleep(POSE_APRES_BASCULE);
    x.borner(Some(Instant::now() + DELAI));
    // L'horodatage AVANT toute relecture (relecture du 03/12) : un geste de l'utilisateur déjà fait est vu par la relecture
    // (STOP posé par la vigie, autre fenêtre active, autre bureau) ; un geste fait après rend toutes nos demandes
    // plus anciennes que lui, et mutter les ignore.
    let heure = x11::horodatage_serveur(x);
    let s = relire_situation(d, x, m, w, cible, |a| choisie_par_l_utilisateur(x, m, a, avant, cible));
    let trouvee = s.active;
    let rendu = |issue: &str, active: u32, detail: Option<String>| FocusRendu {
        issue: issue.into(),
        fenetre: w,
        active,
        trouvee,
        detail,
    };
    let decision = decider_focus(&s);
    if decision != Decision::Rendre {
        return Some(rendu(decision.mot(), trouvee, None));
    }
    let heure = match heure {
        Ok(h) => h,
        Err(e) => return Some(rendu("echec", trouvee, Some(e))),
    };
    // Avant la seconde demande, la fenêtre active ne peut être que celle trouvée ici, aucune, ou une fenêtre de
    // bureau ou de dock : toute autre (même collée sur tous les bureaux, même une du pilote) veut dire que quelqu'un
    // a choisi le focus entre-temps, on ne le reprend pas.
    let issue = activer_sous_garde(
        heure,
        || relire_situation(d, x, m, w, cible, |a| a != 0 && a != trouvee && !decor(x, a)),
        |h| x11::demander_activation(x, w, h),
        |delai| attendre_active(x, w, delai),
        Instant::now() + LIMITE_FOCUS,
    );
    let active = x11::fenetre_active(x).unwrap_or(0);
    Some(match issue {
        Ok(fait) => rendu(fait.mot(), active, None),
        Err(e) => rendu("echec", active, Some(e)),
    })
}

/// La réservation a disparu mais on ne change pas de bureau (`raison` : « stop » sous STOP — l'utilisateur a repris la
/// main —, ou l'erreur du serveur X) : l'origine est oubliée telle quelle, le focus n'est pas touché.
pub fn oublier_origine(d: &Dossiers, raison: &str) {
    let _v = verrou();
    let mut m = lire_memoire(d);
    if m.origine.is_some() {
        m.origine = None;
        m.origine_fenetre = None;
        m.origine_active = None;
        m.origine_active_pid = None;
        m.retour = Some(Retour {
            ts: maintenant(),
            vers: None,
            raison: raison.chars().take(200).collect(),
            focus: None,
        });
        ecrire_memoire(d, &m);
    } else {
        A_RENDRE.store(false, Ordering::Relaxed);
    }
}

/// Un STOP vient d'être levé (`reprendre`) : si l'utilisateur a changé de bureau pendant l'arrêt, c'est CE bureau-là qu'il
/// faudra lui rendre ; s'il est sur un de ses bureaux (pas celui du pilote), la fenêtre qu'il y a laissée active
/// est celle qui reprendra le focus — il a pu en changer pendant l'arrêt.
pub fn apres_reprise(d: &Dossiers, courant: u32, active: u32) {
    let _v = verrou();
    let mut m = lire_memoire(d);
    if m.origine.is_none() || Some(courant) == m.pilote {
        return;
    }
    let mut change = false;
    if m.origine != Some(courant) {
        m.origine = Some(courant);
        m.origine_fenetre = (active != 0).then_some(active);
        change = true;
    }
    let active = (active != 0 && !m.fenetres.iter().any(|p| p.wid == active)).then_some(active);
    if active.is_some() && m.origine_active != active {
        // Pas de connexion X ici (le fil du poste a relu la fenêtre active) : son processus n'est pas relu.
        m.origine_active = active;
        m.origine_active_pid = None;
        change = true;
    }
    if change {
        ecrire_memoire(d, &m);
    }
}

/// Le bureau du pilote pour `ecran etat` et `poste.json` (lecture seule).
pub fn apercu(d: &Dossiers, courant: Option<u32>, nombre: Option<u32>) -> Value {
    let m = lire_memoire(d);
    json!({
        "mode": mode(d).mot(),
        "pilote": m.pilote,
        "origine": m.origine,
        "courant": courant,
        "nombre": nombre,
        "sur_pilote": courant.is_some() && courant == m.pilote,
        "fenetres": m.fenetres.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_bureau_du_pilote_est_le_dernier_s_il_est_vide_sinon_un_de_plus() {
        // GNOME, bureaux dynamiques : l'utilisateur sur le 0, le dernier (1) toujours vide.
        assert_eq!(choisir(2, &[5, 0], None), Choix::Existant(1));
        // Bureaux fixes d'un banc : le dernier des quatre, vide.
        assert_eq!(choisir(4, &[3, 0, 0, 0], None), Choix::Existant(3));
        // Le dernier est occupé par d'autres : jamais lui, un bureau de plus.
        assert_eq!(choisir(2, &[5, 2], None), Choix::ACreer);
        assert_eq!(choisir(1, &[4], None), Choix::ACreer);
        // Un seul bureau, vide : c'est lui.
        assert_eq!(choisir(1, &[0], None), Choix::Existant(0));
        // Le bureau d'une fenêtre déjà placée par le pilote passe avant tout, même si le dernier est vide.
        assert_eq!(choisir(3, &[5, 2, 0], Some(1)), Choix::Existant(1));
        // … sauf s'il n'existe plus (bureau supprimé depuis).
        assert_eq!(choisir(2, &[5, 0], Some(7)), Choix::Existant(1));
        assert_eq!(choisir(0, &[], None), Choix::ACreer);
    }

    #[test]
    fn le_mode_se_lit_dans_la_reservation() {
        assert_eq!(mode_de(r#"{"agent": "claude", "pid": 1, "ts": 0}"#), Mode::Pilote);
        assert_eq!(mode_de(r#"{"agent": "claude", "bureau": "ici"}"#), Mode::Ici);
        assert_eq!(mode_de(r#"{"agent": "claude", "bureau": "pilote"}"#), Mode::Pilote);
        assert_eq!(mode_de(r#"{"agent": "claude", "bureau": 3}"#), Mode::Pilote);
        assert_eq!(mode_de("pas du json"), Mode::Pilote, "réservation de l'ancien outil ou illisible : le défaut");
    }

    #[test]
    fn utilisateur_revient_sur_le_bureau_de_sa_fenetre() {
        // Sa fenêtre vit encore : son bureau à elle (les numéros ont pu glisser).
        assert_eq!(destination(1, Some(0), 3), 0);
        // Elle est fermée : le numéro noté.
        assert_eq!(destination(1, None, 3), 1);
        // Le numéro noté n'existe plus : le dernier bureau.
        assert_eq!(destination(5, None, 2), 1);
        // Une fenêtre « sur tous les bureaux » ne dit rien.
        assert_eq!(destination(1, Some(TOUS), 3), 1);
        assert_eq!(destination(0, None, 0), 0);
    }

    #[test]
    fn memoire_tolerante_et_origine_a_rendre() {
        let t = tempfile::tempdir().expect("tmp");
        let d = Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&d.etat).expect("etat");
        assert_eq!(lire_memoire(&d), Memoire::default(), "pas de fichier : rien de retenu");
        std::fs::write(d.chemin("bureau.json"), "{").expect("écrit");
        assert_eq!(lire_memoire(&d), Memoire::default(), "fichier illisible : rien de retenu");
        // Un fichier d'une version plus ancienne (champs manquants) se lit.
        std::fs::write(d.chemin("bureau.json"), r#"{"pilote": 3}"#).expect("écrit");
        assert_eq!(lire_memoire(&d).pilote, Some(3));
        let m = Memoire {
            pilote: Some(3),
            origine: Some(0),
            origine_fenetre: Some(0x40),
            fenetres: vec![Placee { wid: 0x50, pid: Some(12) }],
            ..Default::default()
        };
        ecrire_memoire(&d, &m);
        let relu = lire_memoire(&d);
        assert_eq!((relu.pilote, relu.origine, relu.fenetres.len()), (Some(3), Some(0), 1));
        assert!(relu.ts > 0.0);
        // Sous STOP : l'origine est oubliée sans toucher au reste, et la raison est dite.
        oublier_origine(&d, "stop");
        let relu = lire_memoire(&d);
        assert_eq!((relu.pilote, relu.origine, relu.origine_fenetre), (Some(3), None, None));
        assert_eq!(relu.retour.as_ref().map(|r| (r.vers, r.raison.as_str())), Some((None, "stop")));
        assert_eq!(relu.fenetres, m.fenetres);
        // L'aperçu : mode lu dans la réservation, bureau du pilote, où l'on est.
        std::fs::write(d.chemin("pilote"), r#"{"agent": "claude", "bureau": "ici"}"#).expect("pilote");
        let a = apercu(&d, Some(3), Some(4));
        assert_eq!(a["mode"], "ici");
        assert_eq!(a["pilote"], 3);
        assert_eq!(a["sur_pilote"], true);
        assert_eq!(apercu(&d, Some(0), Some(4))["sur_pilote"], false);
    }

    /// Défaut 3 du 12/11 : la vue revenue, « Desktop Icons 1 » (collée sur tous les bureaux, type DESKTOP) avait le
    /// focus au lieu de VS Code. La règle : rendu seulement dans ce cas-là, jamais contre un choix possible de l'utilisateur.
    #[test]
    fn le_focus_est_rendu_a_sa_fenetre_sauf_s_il_a_pu_en_choisir_une_autre() {
        const VSCODE: u32 = 0x0100_0003;
        const DING: u32 = 0x00e0_0003;
        const AUTRE: u32 = 0x0120_0004;
        // La situation du 12/11 : retour sur le bureau 0, VS Code vivante sur le bureau 0, DING garde le focus.
        let base = Situation {
            stop: false,
            reservee: false,
            vivante: true,
            son_bureau: Some(0),
            cible: 0,
            courant: Some(0),
            fenetre: VSCODE,
            active: DING,
            choisie: false,
        };
        assert_eq!(decider_focus(&base), Decision::Rendre);
        // Aucune fenêtre active (bureau du pilote vide, sans icônes du bureau) : rendu aussi.
        assert_eq!(decider_focus(&Situation { active: 0, ..base }), Decision::Rendre);
        // Le gestionnaire l'a déjà rendu : rien à faire.
        assert_eq!(decider_focus(&Situation { active: VSCODE, ..base }), Decision::Deja);
        // Une autre fenêtre ordinaire de son bureau a le focus : peut-être SON choix, on ne la lui reprend pas.
        assert_eq!(decider_focus(&Situation { active: AUTRE, choisie: true, ..base }), Decision::Laisse);
        // Sous STOP, jamais : l'utilisateur a repris la main (même si tout le reste dirait « rendre »).
        assert_eq!(decider_focus(&Situation { stop: true, ..base }), Decision::Stop);
        // Une réservation a recommencé entre-temps : son prochain geste vise la fenêtre active, on n'y touche pas.
        assert_eq!(decider_focus(&Situation { reservee: true, ..base }), Decision::Reprise);
        // Sa fenêtre est fermée (ou son identifiant est passé à un autre processus) : rien.
        assert_eq!(decider_focus(&Situation { vivante: false, ..base }), Decision::Fermee);
        // La vue n'est pas (plus) sur le bureau rejoint, ou illisible : rien.
        assert_eq!(decider_focus(&Situation { courant: Some(1), ..base }), Decision::Vue);
        assert_eq!(decider_focus(&Situation { courant: None, ..base }), Decision::Vue);
        // Sa fenêtre est sur un autre bureau (ou le sien est illisible) : rien, la vue ne doit pas repartir.
        assert_eq!(decider_focus(&Situation { son_bureau: Some(2), ..base }), Decision::Ailleurs);
        assert_eq!(decider_focus(&Situation { son_bureau: None, ..base }), Decision::Ailleurs);
        // Une fenêtre à lui collée sur tous les bureaux : elle est aussi sur celui-ci.
        assert_eq!(decider_focus(&Situation { son_bureau: Some(TOUS), ..base }), Decision::Rendre);
        assert_eq!(Decision::Rendre.mot(), "rendu");
    }

    /// Relecture du 03/12 : la seconde demande partait avec un horodatage RELU, postérieur à un geste de l'utilisateur (mutter
    /// l'aurait sinon ignorée), et sans rien revérifier : un STOP posé par la vigie, une autre fenêtre choisie, un
    /// autre bureau (Super+PageSuiv) ne l'arrêtaient pas.
    #[test]
    fn la_seconde_demande_garde_l_horodatage_et_redecide_tout() {
        const T0: u32 = 4_242_000;
        const VSCODE: u32 = 0x0100_0003;
        const DING: u32 = 0x00e0_0003;
        const FIREFOX: u32 = 0x0120_0004;
        let loin = || Instant::now() + Duration::from_secs(60);
        let base = Situation {
            stop: false,
            reservee: false,
            vivante: true,
            son_bureau: Some(0),
            cible: 0,
            courant: Some(0),
            fenetre: VSCODE,
            active: DING,
            choisie: false,
        };
        // Confirmée dès la première demande : rien d'autre ne part, rien n'est relu.
        let mut demandes = vec![];
        let r = activer_sous_garde(
            T0,
            || panic!("rien à relire"),
            |h| {
                demandes.push(h);
                Ok(())
            },
            |_| true,
            loin(),
        );
        assert_eq!((r, demandes), (Ok(Decision::Rendre), vec![T0]));
        // Pas confirmée à temps : tout est relu, la seconde part avec le MÊME horodatage, confirmée.
        let (mut demandes, mut relues, mut confirmations) = (vec![], 0, 0);
        let r = activer_sous_garde(
            T0,
            || {
                relues += 1;
                base
            },
            |h| {
                demandes.push(h);
                Ok(())
            },
            |_| {
                confirmations += 1;
                confirmations == 2
            },
            loin(),
        );
        assert_eq!((r, demandes, relues), (Ok(Decision::Rendre), vec![T0, T0], 1));
        // Entre les deux demandes, quelque chose a changé : plus rien ne part, et on dit pourquoi.
        for (s, attendu) in [
            // L'utilisateur a cliqué (la vigie, encore armée pendant le retour, a posé un STOP).
            (Situation { stop: true, ..base }, Decision::Stop),
            // Un agent a repris l'écran.
            (Situation { reservee: true, ..base }, Decision::Reprise),
            // L'utilisateur a changé de bureau au clavier (aucun STOP) : la demande horodatée l'y aurait ramené.
            (Situation { courant: Some(2), ..base }, Decision::Vue),
            // Une autre fenêtre est devenue active (Firefox, cliqué) : on ne la lui reprend pas.
            (Situation { active: FIREFOX, choisie: true, ..base }, Decision::Laisse),
            (Situation { vivante: false, ..base }, Decision::Fermee),
        ] {
            let mut demandes = vec![];
            let r = activer_sous_garde(
                T0,
                || s,
                |h| {
                    demandes.push(h);
                    Ok(())
                },
                |_| false,
                loin(),
            );
            assert_eq!((r, demandes), (Ok(attendu), vec![T0]), "{s:?}");
        }
        // La première demande, arrivée en retard, a fait son effet (sa fenêtre relue active) : rendu, sans seconde.
        let mut demandes = vec![];
        let r = activer_sous_garde(
            T0,
            || Situation { active: VSCODE, ..base },
            |h| {
                demandes.push(h);
                Ok(())
            },
            |_| false,
            loin(),
        );
        assert_eq!((r, demandes), (Ok(Decision::Rendre), vec![T0]));
        // Jamais confirmée : deux demandes (même horodatage), puis l'échec dit.
        let mut demandes = vec![];
        let r = activer_sous_garde(
            T0,
            || base,
            |h| {
                demandes.push(h);
                Ok(())
            },
            |_| false,
            loin(),
        );
        assert!(r.as_ref().is_err_and(|e| e.contains("2 demande(s)")), "{r:?}");
        assert_eq!(demandes, vec![T0, T0]);
        // Le serveur X refuse la demande : l'échec, sans insister.
        let r = activer_sous_garde(T0, || base, |_| Err("X11 : refus".into()), |_| true, loin());
        assert_eq!(r, Err("X11 : refus".to_string()));
        // Délai déjà écoulé : aucune demande.
        let mut demandes = vec![];
        let r = activer_sous_garde(
            T0,
            || base,
            |h| {
                demandes.push(h);
                Ok(())
            },
            |_| true,
            Instant::now(),
        );
        assert!(r.is_err() && demandes.is_empty(), "{r:?}");
    }

    #[test]
    fn la_fenetre_active_notee_suit_l_origine() {
        let t = tempfile::tempdir().expect("tmp");
        let d = Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&d.etat).expect("etat");
        // Un `bureau.json` d'avant le correctif (ni fenêtre active notée, ni focus dans le retour) se lit.
        std::fs::write(
            d.chemin("bureau.json"),
            r#"{"pilote": 3, "origine": 0, "origine_fenetre": 64, "retour": {"ts": 1.0, "vers": 0, "raison": "retour"}}"#,
        )
        .expect("écrit");
        let m = lire_memoire(&d);
        assert_eq!((m.origine, m.origine_active, m.retour.and_then(|r| r.focus)), (Some(0), None, None));
        ecrire_memoire(
            &d,
            &Memoire {
                pilote: Some(3),
                origine: Some(0),
                origine_fenetre: Some(0x40),
                origine_active: Some(0x40),
                origine_active_pid: Some(12),
                fenetres: vec![Placee { wid: 0x50, pid: Some(13) }],
                ..Default::default()
            },
        );
        // Levée d'un arrêt avec l'utilisateur resté sur le bureau du pilote : rien ne change.
        apres_reprise(&d, 3, 0x50);
        assert_eq!(lire_memoire(&d).origine_active, Some(0x40));
        // … revenu sur son bureau, une fenêtre du pilote active (impossible en pratique) : jamais elle.
        apres_reprise(&d, 0, 0x50);
        assert_eq!(lire_memoire(&d).origine_active, Some(0x40));
        // … revenu sur son bureau, une AUTRE de ses fenêtres active : c'est elle qui reprendra le focus.
        apres_reprise(&d, 0, 0x80);
        let m = lire_memoire(&d);
        assert_eq!((m.origine, m.origine_active, m.origine_active_pid), (Some(0), Some(0x80), None));
        // Sous STOP : tout est oublié, le focus n'est pas touché (aucun « focus » dans le retour).
        oublier_origine(&d, "stop");
        let m = lire_memoire(&d);
        assert_eq!((m.origine_active, m.origine_active_pid), (None, None));
        assert_eq!(m.retour.as_ref().map(|r| (r.raison.as_str(), r.focus.is_none())), Some(("stop", true)));
    }

    #[test]
    fn apres_un_arret_leve_l_origine_suit_l_utilisateur() {
        let t = tempfile::tempdir().expect("tmp");
        let d = Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&d.etat).expect("etat");
        ecrire_memoire(
            &d,
            &Memoire {
                pilote: Some(3),
                origine: Some(0),
                origine_fenetre: Some(0x40),
                ..Default::default()
            },
        );
        // Resté sur le bureau du pilote : rien ne change.
        apres_reprise(&d, 3, 0x70);
        assert_eq!(lire_memoire(&d).origine, Some(0));
        // Passé sur le bureau 1 pendant l'arrêt : c'est là qu'il faudra le ramener.
        apres_reprise(&d, 1, 0x80);
        let m = lire_memoire(&d);
        assert_eq!((m.origine, m.origine_fenetre), (Some(1), Some(0x80)));
        // Sans origine notée (aucune bascule) : rien n'est inventé.
        oublier_origine(&d, "stop");
        apres_reprise(&d, 1, 0x80);
        assert_eq!(lire_memoire(&d).origine, None);
    }
}
