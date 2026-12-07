//! Les garde-fous : STOP, réservation, cadre, fenêtres de l'utilisateur, journal des actions.
//!
//! Même protocole de fichiers que l'outil actuel (`cartes/01-commande-ecran.md` § 6), dans le dossier d'état
//! `PILOTE_ETAT`, sinon `/run/user/<uid>/pilote-ecran` :
//!
//! | fichier  | contenu                              | ce qu'on en fait ici                                   |
//! |----------|--------------------------------------|--------------------------------------------------------|
//! | `stop`   | une ligne `[cadre] …`, `[vigie] …`   | présent → toute action refusée (code 3) ; lecture permise |
//! | `pilote` | JSON `{agent, pid, ts[, implicite]}` | réservation d'un autre → refus (code 4)                |
//! | `actif`  | horodatage ; SA DATE DE MODIFICATION | inactivité > 1 800 s → réservation expirée (sauf STOP)  |
//! | `pret`   | `pid ts` du cadre affiché            | sur le poste réel, pas de cadre vivant → refus         |
//!
//! Un dossier d'état détourné (`PILOTE_ETAT` ≠ dossier réel) ne contourne JAMAIS un STOP posé sur le dossier réel
//! (même règle que `ecran.py:stop_reel`, audit « securite-pilote-etat-detourne »).
//!
//! Ce module LIT l'état et n'écrit que trois choses : `stop` quand l'utilisateur a bougé la souris ([`controler_souris`]),
//! `fenetre_travail.json` (fenêtre où l'on vient d'agir) et `actif` pendant une longue attente du détenteur
//! ([`rafraichir_actif`]). La réservation implicite (`pilote` + `actif`) est écrite par la COMMANDE avant l'appel,
//! sous le verrou de l'ancien outil ; `/agir` n'agit ensuite que pour son détenteur ([`exiger_detenteur`]).
//! Propriétaire : module « commande + gardes » (voir `docs/INTERFACES.md`).
//!
//! | `fenetre_travail.json` | `{wid, nom, ts, par}` | `taper`/`touche` sans cible ni `--dans` : seulement là (30 min) |
//! | `souris`, `occupe`     | `x y` ; pid           | pointeur écarté de plus de 40 px hors geste → `stop`, code 3   |

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ecran_commun::{Code, Geste, Requete};
use serde_json::Value;

use super::{Candidat, Fut, Garde, Humain, Refus};
use crate::modele::{SHELL, TITRE_SHELL};
use crate::navigateur::registre::{Juge, Provenance};

/// 30 min d'inactivité avant qu'un pilote soit réputé parti (`commun.EXPIRATION_PILOTE`).
pub const EXPIRATION_PILOTE: f64 = 1800.0;
/// `pret` (cadre affiché, vigie armée) est réécrit chaque seconde : plus vieux, le garde-fou n'est plus tenu.
pub const PRET_FRAIS: f64 = 5.0;

/// Titres (ou classes de fenêtre) qui désignent une fenêtre de l'utilisateur, en minuscules, par sous-chaîne
/// (`ecran.py:FENETRES_DE_L_UTILISATEUR`). Firefox et le terminal n'y sont plus (relecture du 12/11) : « terminal » rangeait
/// chez l'utilisateur une page ou une appli d'agent titrée « Terminal de paiement… », « firefox » toute page qui le cite ;
/// ils sont reconnus par leur CLASSE et jugés sur leur provenance ([`CLASSES_A_PROVENANCE`]).
pub const FENETRES_DE_L_UTILISATEUR: &[&str] = &[
    "visual studio code",
    "geary",
    "keepassxc",
    "codex",
    "agents",
];

/// Classes de fenêtre (WM_CLASS, en minuscules) qui désignent TOUJOURS une fenêtre de l'utilisateur, comparées EXACTEMENT :
/// VS Code a pour classe « Code », que ni « visual studio code » ni « codex » ne reconnaissent par sous-chaîne, et
/// son titre peut être long (relecture du 11/11 : règle jugée sur le titre seul).
pub const CLASSES_DE_L_UTILISATEUR: &[&str] = &[
    "code",
    "code-oss",
    "vscodium",
    "geary",
    "org.gnome.geary",
    "keepassxc",
    "org.keepassxc.keepassxc",
];

/// Classes de fenêtre de l'utilisateur SAUF si son processus a été lancé par `ecran` (unité `pilote-app-*`, registre), comme
/// pour Chrome (décision 1 du 12/11 : la provenance, pas le nom) : Firefox, les terminaux. Un Firefox lancé par
/// `ecran lancer firefox` dans son propre processus est à l'agent ; celui de l'utilisateur, ou une fenêtre ouverte par SON
/// serveur de terminal (gnome-terminal-server, lancé par sa session), reste à lui.
pub const CLASSES_A_PROVENANCE: &[&str] = &[
    "firefox",
    "firefox-esr",
    "navigator",
    "gnome-terminal-server",
    "org.gnome.terminal",
    "org.gnome.console",
    "kgx",
    "xterm",
    "uxterm",
    "konsole",
    "tilix",
    "kitty",
    "alacritty",
    "terminator",
    "xfce4-terminal",
];

/// Le dossier d'état utilisé, et le dossier réel du poste (pour le STOP réel et le journal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dossiers {
    pub etat: PathBuf,
    pub reel: PathBuf,
}

/// L'uid du processus, sans `unsafe` : le propriétaire de `/proc/self`.
pub fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(1000)
}

impl Dossiers {
    /// `PILOTE_ETAT` (vide = absent), sinon le dossier réel.
    pub fn depuis_env() -> Self {
        let reel = PathBuf::from(format!("/run/user/{}/pilote-ecran", uid()));
        let etat = std::env::var("PILOTE_ETAT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| reel.clone());
        Dossiers { etat, reel }
    }

    /// Vrai si le dossier d'état EST le dossier réel (chemins canoniques, ou bruts s'ils n'existent pas).
    pub fn est_reel(&self) -> bool {
        meme_dossier(&self.etat, &self.reel)
    }

    pub fn chemin(&self, nom: &str) -> PathBuf {
        self.etat.join(nom)
    }

    /// Le journal des actions : `~/.local/state/pilote-ecran/journal.ndjson` sur le poste réel, sinon dans le dossier
    /// d'état (jamais le vrai journal pendant un essai).
    pub fn journal(&self) -> PathBuf {
        if self.est_reel() {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".local/state/pilote-ecran/journal.ndjson")
        } else {
            self.chemin("journal.ndjson")
        }
    }

    /// Les captures de trafic (`ecran api`) : `~/.local/state/pilote-ecran/api` sur le poste réel, sinon dans le
    /// dossier d'état (jamais les vraies captures pendant un essai).
    pub fn api(&self) -> PathBuf {
        if self.est_reel() {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".local/state/pilote-ecran/api")
        } else {
            self.chemin("api")
        }
    }
}

/// Deux chemins désignent-ils le même dossier ?
pub fn meme_dossier(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Une réservation en cours (non expirée).
#[derive(Clone, Debug, PartialEq)]
pub struct Reservation {
    pub agent: String,
    pub pid: Option<i64>,
    pub implicite: bool,
    /// Secondes depuis la dernière modification de `actif`.
    pub inactif_s: f64,
}

/// L'état des garde-fous à un instant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EtatPilote {
    /// Contenu de `stop` dans le dossier d'état.
    pub stop: Option<String>,
    /// Contenu de `stop` dans le dossier RÉEL quand le dossier d'état est détourné.
    pub stop_reel: Option<String>,
    pub reservation: Option<Reservation>,
    /// Une réservation existait mais a expiré (30 min sans activité, hors STOP).
    pub reservation_expiree: bool,
    /// Un cadre vivant a écrit `pret`.
    pub cadre_pret: bool,
    /// Le dossier d'état est le dossier réel du poste.
    pub reel: bool,
}

impl EtatPilote {
    /// La raison du STOP en vigueur (dossier d'état d'abord, puis dossier réel).
    pub fn stop_en_vigueur(&self) -> Option<&str> {
        self.stop.as_deref().or(self.stop_reel.as_deref())
    }
}

fn lire_texte(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Un fichier `stop` PRÉSENT est un STOP, même illisible (droits, contenu non UTF-8) : comme
/// `os.path.exists(chemin("stop"))` de l'ancien outil. La raison est lue au mieux, « ? » sinon.
pub fn lire_stop(p: &Path) -> Option<String> {
    std::fs::symlink_metadata(p).ok()?;
    let brut = std::fs::read(p).unwrap_or_default();
    let s = String::from_utf8_lossy(&brut).trim().to_string();
    Some(if s.is_empty() { "?".into() } else { s })
}

// ---------------------------------------------------------------------------------------------------------------
// Poser un STOP : un seul endroit (L022), jamais perdu (relecture du 12/11).

/// Ce qu'a donné la pose d'un STOP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pose {
    /// `stop` écrit par cet appel.
    Ecrit,
    /// Un `stop` était déjà là : sa raison (la première) est gardée.
    DejaLa,
    /// Le dossier d'état n'accepte plus d'écriture (plein, en lecture seule) : l'arrêt est tenu EN MÉMOIRE par le
    /// service — lu par tous ses garde-fous comme un `stop` — et récrit dès que le dossier l'accepte.
    EnMemoire,
}

fn stops_en_memoire() -> &'static std::sync::Mutex<Vec<(PathBuf, String)>> {
    static S: std::sync::OnceLock<std::sync::Mutex<Vec<(PathBuf, String)>>> = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(vec![]))
}

/// L'arrêt tenu en mémoire pour ce dossier d'état (pas encore écrit).
pub fn stop_en_memoire(d: &Dossiers) -> Option<String> {
    stops_en_memoire()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, _)| meme_dossier(p, &d.etat))
        .map(|(_, r)| r.clone())
}

/// Écrit `stop` d'un seul geste, SEULEMENT s'il n'existe pas (contenu écrit à part puis lié sous le nom `stop` :
/// `link` échoue si le fichier existe) — la première raison n'est jamais écrasée (L022 : un « [vigie] clic de l'utilisateur »
/// ne devient pas « [ecran] souris bougée… »).
fn lier_stop(d: &Dossiers, raison: &str) -> Result<bool, ()> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let cible = d.chemin("stop");
    if std::fs::symlink_metadata(&cible).is_ok() {
        return Ok(false);
    }
    let _ = std::fs::create_dir_all(&d.etat);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = d.chemin(&format!("stop.tmp.{}.{n}", std::process::id()));
    if std::fs::write(&tmp, raison).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(());
    }
    let pose = std::fs::hard_link(&tmp, &cible);
    let _ = std::fs::remove_file(&tmp);
    match pose {
        Ok(()) => Ok(true),
        Err(_) if std::fs::symlink_metadata(&cible).is_ok() => Ok(false),
        Err(_) => Err(()),
    }
}

/// Pose un STOP (vigie, souris bougée, trajet ou frappe dérangés) : le seul chemin d'écriture de `stop` du service.
/// Un STOP qui ne peut pas être écrit n'est JAMAIS perdu : il est tenu en mémoire (défaut fermé), journalisé, et
/// récrit par [`reecrire_stop_en_memoire`] dès que le dossier l'accepte ; seul `ecran reprendre` le lève ensuite.
pub fn poser_stop(d: &Dossiers, raison: &str) -> Pose {
    match lier_stop(d, raison) {
        Ok(true) => Pose::Ecrit,
        Ok(false) => Pose::DejaLa,
        Err(()) => {
            let mut v = stops_en_memoire().lock().unwrap_or_else(|e| e.into_inner());
            if v.iter().any(|(p, _)| meme_dossier(p, &d.etat)) {
                return Pose::DejaLa;
            }
            v.push((d.etat.clone(), format!("{raison} (ARRÊT NON ÉCRIT : dossier d'état non inscriptible, tenu en mémoire)")));
            Pose::EnMemoire
        }
    }
}

/// Le STOP tenu en mémoire est récrit dès que le dossier l'accepte (ou oublié si un `stop` y est déjà) : vrai s'il
/// l'a été à cet appel. Appelé à chaque tour du fil du poste.
pub fn reecrire_stop_en_memoire(d: &Dossiers) -> bool {
    let Some(raison) = stop_en_memoire(d) else {
        return false;
    };
    if lier_stop(d, &raison).is_err() {
        return false;
    }
    stops_en_memoire()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(p, _)| !meme_dossier(p, &d.etat));
    true
}

/// Faut-il arrêter le geste en cours, à cet instant ? Relu entre deux pas (A3), et juste avant chaque appel qui
/// agit (A1, A2) : un STOP (fichier ou mémoire), ou la réservation qui n'est plus celle de l'agent du geste —
/// `ecran stop`, `rendre` ou `stop --forcer` passés pendant une action détachée (la commande a été tuée : Échap,
/// `timeout`) arrêtent son geste au pas suivant au lieu de le laisser partir sans cadre ni vigie (relecture du
/// 12/11). Une lecture n'est jamais arrêtée par la réservation.
pub fn arret_du_geste(d: &Dossiers) -> Option<String> {
    let e = lire(d);
    if let Some(s) = e.stop_en_vigueur() {
        return Some(s.to_string());
    }
    let a = crate::agir::action_courante(&d.etat).filter(|a| !a.lecture)?;
    match &e.reservation {
        Some(r) if r.agent == a.agent => None,
        Some(r) => Some(format!("l'écran a été pris par « {} » pendant le geste de « {} »", r.agent, a.agent)),
        None => Some(format!(
            "réservation de « {} » rendue pendant le geste (`ecran stop` ou `rendre`) : rien de plus n'est envoyé",
            a.agent
        )),
    }
}

/// Un processus vit-il ? (`/proc/<pid>` existe ; même règle que `commun.pid_vivant` pour nos propres processus.)
pub fn pid_vivant(pid: i64) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
}

fn secondes(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Lit l'état des garde-fous à l'instant `maintenant`.
pub fn lire_a(d: &Dossiers, maintenant: SystemTime) -> EtatPilote {
    let reel = d.est_reel();
    // Un STOP qui n'a pas pu être écrit (dossier plein) vaut un `stop` : défaut fermé.
    let stop = lire_stop(&d.chemin("stop")).or_else(|| stop_en_memoire(d));
    let stop_reel = if reel {
        None
    } else {
        lire_stop(&d.reel.join("stop"))
    };
    // Réservation : `pilote` lisible ET `actif` daté, sinon aucune (comme `pilote_en_cours`).
    let mut reservation = None;
    let mut reservation_expiree = false;
    if let Some(p) = lire_texte(&d.chemin("pilote")) {
        let actif = std::fs::metadata(d.chemin("actif"))
            .and_then(|m| m.modified())
            .ok();
        if let (Ok(v), Some(actif)) = (serde_json::from_str::<Value>(&p), actif) {
            let inactif_s = (secondes(maintenant) - secondes(actif)).max(0.0);
            // Sous STOP la réservation est GELÉE : c'est à l'utilisateur de dire qui reprend.
            if inactif_s > EXPIRATION_PILOTE && stop.is_none() {
                reservation_expiree = true;
            } else {
                reservation = Some(Reservation {
                    agent: v
                        .get("agent")
                        .and_then(|a| a.as_str())
                        .unwrap_or("?")
                        .to_string(),
                    pid: v.get("pid").and_then(|x| x.as_i64()),
                    implicite: v
                        .get("implicite")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false),
                    inactif_s,
                });
            }
        }
    }
    // `pret` = `pid ts`, réécrit chaque seconde par le fil du poste (`poste/mod.rs`) tant que le cadre est affiché
    // et la vigie armée : un pid vivant ne suffit pas, le fichier doit être FRAIS (un fil figé ne garde rien).
    let cadre_pret = lire_texte(&d.chemin("pret"))
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|p| p.parse::<i64>().ok())
        })
        .map(pid_vivant)
        .unwrap_or(false)
        && std::fs::metadata(d.chemin("pret"))
            .and_then(|m| m.modified())
            .map(|t| (secondes(maintenant) - secondes(t)).abs() <= PRET_FRAIS)
            .unwrap_or(false)
        // … et, dans le service, confirmé EN MÉMOIRE par son propre fil (un `pret` écrit à la main ne suffit pas).
        && crate::poste::garde_fou_tenu(d).unwrap_or(true);
    EtatPilote {
        stop,
        stop_reel,
        reservation,
        reservation_expiree,
        cadre_pret,
        reel,
    }
}

pub fn lire(d: &Dossiers) -> EtatPilote {
    lire_a(d, SystemTime::now())
}

/// Les refus de l'état seul (STOP, identité, réservation d'un autre, cadre), dans l'ordre de l'outil actuel.
pub fn controler(e: &EtatPilote, agent: &str, exiger_cadre: bool) -> Result<(), Refus> {
    if let Some(raison) = e.stop_en_vigueur() {
        let ou = if e.stop.is_some() {
            ""
        } else {
            " (dossier d'état réel)"
        };
        return Err(Refus {
            code: Code::Stop,
            message: format!("ARRÊTÉ : {raison}{ou} — rien n'est exécuté"),
            suite: Some(
                "attends le GO de l'utilisateur : seul `ecran reprendre` lève l'arrêt ; en attendant, `ecran regard` reste permis"
                    .into(),
            ),
        });
    }
    if agent.trim().is_empty() {
        return Err(Refus {
            code: Code::Usage,
            message: "aucune action pour un agent sans nom".into(),
            suite: Some("exporte PILOTE_AGENT=<ton nom> (claude, codex, charli…)".into()),
        });
    }
    if let Some(r) = &e.reservation {
        if r.agent != agent {
            return Err(Refus {
                code: Code::Reserve,
                message: format!(
                    "« {} » pilote l'écran depuis {} s — rien n'est exécuté",
                    r.agent, r.inactif_s as i64
                ),
                suite: Some(
                    "attends qu'il fasse `ecran stop`, ou demande à l'utilisateur d'arbitrer (`ecran etat` pour voir)".into(),
                ),
            });
        }
    }
    if exiger_cadre && !e.cadre_pret {
        return Err(Refus {
            code: Code::Usage,
            message: "cadre non affiché ou vigie absente : garde-fou indisponible, rien n'est exécuté".into(),
            suite: Some(
                "pas de pilotage sans signal visible ni arrêt d'urgence : `ecran etat` dit lequel manque ; `ecran prendre` réaffiche le cadre".into(),
            ),
        });
    }
    Ok(())
}

/// Le port d'une clé DevTools (`devtools|PORT|…`).
fn port_devtools(cle: Option<&str>) -> Option<u16> {
    cle?.strip_prefix("devtools|")?.split('|').next()?.parse().ok()
}

/// Ce que le modèle et le système disent de la FENÊTRE d'une cible, pour la règle des fenêtres de l'utilisateur : la règle
/// se juge sur la fenêtre, jamais sur la clé de l'élément (relecture du 11/11 : une cible AT-SPI, un point ou la
/// fenêtre de travail dans un Chrome de l'utilisateur passaient, seule une clé `devtools|9222…` était refusée).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InfoFenetre {
    pub titre: Option<String>,
    pub app: Option<String>,
    /// La fenêtre est celle d'un navigateur que l'utilisateur a ouvert lui-même (ou de provenance inconnue) : pourquoi.
    /// `None` : pas un navigateur, ou un navigateur d'agent (lancé par `ecran lancer` / `ecran navigateur`).
    /// Décision 1 du 12/11/2026 : jugé sur la PROVENANCE du processus de la fenêtre, plus sur le port de débogage.
    pub navigateur_de_l_utilisateur: Option<String>,
    /// Le processus de la fenêtre a été lancé par `ecran` (unité `pilote-app-*`, registre) : jugé seulement pour les
    /// classes de [`CLASSES_A_PROVENANCE`] (Firefox, terminaux). Faux dans le doute.
    pub lance_par_ecran: bool,
}

fn classe_a_provenance(app: &str) -> bool {
    let a = app.trim().to_lowercase();
    CLASSES_A_PROVENANCE.contains(&a.as_str())
}

/// La fenêtre `wid` : titre et classe du modèle ; et, si c'est un navigateur (classe, titre, port de débogage dans
/// la ligne de commande du processus, ou page DevTools lue dans la fenêtre), la provenance de son processus
/// (`_NET_WM_PID`) : unité `pilote-app-*` ou registre → d'agent ; sinon, et dans le doute, de l'utilisateur.
pub async fn info_fenetre(partage: &crate::Partage, wid: u32, juge: &Juge) -> InfoFenetre {
    let (titre, app, pid, port_lu) = {
        let b = partage.read().await;
        match b.fenetres.get(&wid) {
            None => return InfoFenetre::default(),
            Some(f) => {
                // Tous les ports DevTools dont des pages sont lues dans cette fenêtre (rattachées par leur titre).
                let mut ports: Vec<u16> = f.elements.iter().filter_map(|e| port_devtools(Some(&e.cle_source))).collect();
                ports.sort_unstable();
                ports.dedup();
                (f.titre.clone(), f.app.clone(), f.pid.filter(|p| *p > 0), ports)
            }
        }
    };
    let cmdline = pid.and_then(|p| std::fs::read(juge.proc.join(p.to_string()).join("cmdline")).ok());
    let navigateur =
        !port_lu.is_empty() || crate::navigateur::registre::est_navigateur(&titre, &app, cmdline.as_deref());
    let navigateur_de_l_utilisateur = if !navigateur {
        None
    } else {
        // Le processus de la fenêtre ; sans pid (fenêtre sans `_NET_WM_PID`) : inconnu, donc à l'utilisateur. ET chaque
        // navigateur qui sert une page lue dans la fenêtre (relecture du 12/11 : une page est rattachée à une fenêtre
        // par son TITRE ; celle d'un Chrome de l'utilisateur pouvait l'être à une fenêtre d'agent, et un geste partait par
        // le port de l'utilisateur). Un seul « L'utilisateur » suffit.
        let mut provenances = vec![match pid {
            Some(p) => juge.juger_pid(p),
            None if !port_lu.is_empty() => Provenance::Agent(String::new()),
            None => Provenance::Utilisateur("fenêtre de navigateur sans processus connu".into()),
        }];
        provenances.extend(port_lu.iter().map(|p| juge.juger_port(*p)));
        provenances.into_iter().find_map(|p| match p {
            Provenance::Agent(_) => None,
            Provenance::Utilisateur(r) => Some(r),
        })
    };
    let lance_par_ecran = classe_a_provenance(&app) && pid.is_some_and(|p| juge.juger_pid(p).est_agent());
    InfoFenetre {
        titre: Some(titre),
        app: Some(app),
        navigateur_de_l_utilisateur,
        lance_par_ecran,
    }
}

/// La cible est-elle dans une fenêtre de l'utilisateur (titre ou classe, ou page d'un Chrome de l'utilisateur), sans `--dans` qui la
/// désigne ? Règle jugée sur la fenêtre DE LA CIBLE, pour tous les canaux, clics compris (01-conception § 2 bis, 4).
#[cfg_attr(not(test), allow(dead_code))] // forme sans modèle : tests, et appelants sans fenêtre connue
pub fn fenetre_de_l_utilisateur(candidat: &Candidat, dans: Option<&str>) -> Option<String> {
    fenetre_de_l_utilisateur_avec(candidat, None, dans)
}

/// Idem, avec ce que le modèle sait de la fenêtre (titre, classe, Chrome de l'utilisateur) : [`info_fenetre`].
pub fn fenetre_de_l_utilisateur_avec(
    candidat: &Candidat,
    info: Option<&InfoFenetre>,
    dans: Option<&str>,
) -> Option<String> {
    let mut titres = vec![candidat.fenetre.clone().unwrap_or_default()];
    let mut apps = vec![candidat.app.clone().unwrap_or_default()];
    if let Some(i) = info {
        titres.extend(i.titre.clone());
        apps.extend(i.app.clone());
    }
    let titre = titres
        .iter()
        .find(|t| !t.is_empty())
        .cloned()
        .unwrap_or_default();
    let chrome_de_l_utilisateur = info.is_some_and(|i| i.navigateur_de_l_utilisateur.is_some());
    let par_titre = titres.iter().chain(apps.iter()).any(|t| {
        let t = t.to_lowercase();
        FENETRES_DE_L_UTILISATEUR.iter().any(|f| t.contains(f))
    });
    let par_classe = apps.iter().any(|a| {
        let a = a.trim().to_lowercase();
        CLASSES_DE_L_UTILISATEUR.contains(&a.as_str())
    });
    // Firefox, un terminal : à l'utilisateur sauf si son processus a été lancé par `ecran` (sans information : à l'utilisateur).
    let par_provenance =
        apps.iter().any(|a| classe_a_provenance(a)) && !info.is_some_and(|i| i.lance_par_ecran);
    if !(chrome_de_l_utilisateur || par_titre || par_classe || par_provenance) {
        return None;
    }
    if let Some(d) = dans {
        let d = d.trim().to_lowercase();
        if !d.is_empty() && titres.iter().any(|t| t.to_lowercase().contains(&d)) {
            return None;
        }
    }
    Some(if titre.is_empty() {
        apps.into_iter().find(|a| !a.is_empty()).unwrap_or_default()
    } else {
        titre
    })
}

/// Les garde-fous du service, lus dans les fichiers à chaque appel (à l'instant du geste).
pub struct GardesFichiers {
    pub dossiers: Dossiers,
    /// Exiger un cadre vivant (`pret`) : vrai sur le poste réel, faux dans un banc (personne ne regarde).
    pub exiger_cadre: bool,
    /// Le modèle, pour juger la FENÊTRE de la cible (titre, classe, Chrome de l'utilisateur) ; absent dans les tests.
    pub partage: Option<crate::Partage>,
    /// Le juge de provenance des navigateurs (registre, unités `pilote-app-*` ; en essai, ports déclarés et
    /// ports qui simulent un navigateur de l'utilisateur).
    pub juge: Juge,
}

impl GardesFichiers {
    pub fn nouveau(dossiers: Dossiers) -> Self {
        let exiger_cadre = dossiers.est_reel();
        let juge_etat = dossiers.etat.clone();
        GardesFichiers {
            dossiers,
            exiger_cadre,
            partage: None,
            juge: Juge::nouveau(juge_etat, !exiger_cadre, vec![], vec![]),
        }
    }

    /// Les garde-fous du service : avec le modèle et les ports de l'utilisateur du milieu.
    pub fn du_service(r: &super::Ressources) -> Self {
        let mut g = GardesFichiers::nouveau(r.milieu.dossiers.clone());
        g.partage = Some(r.partage.clone());
        g.juge = Juge::du_milieu(r.milieu);
        // Module « poste » : la règle du poste réel (pas de `pret` frais = aucune action) éprouvable dans un banc.
        g.exiger_cadre = g.exiger_cadre || crate::poste::exiger_cadre_en_essai();
        g
    }

    /// Ce que le modèle sait de la fenêtre `wid` (rien sans modèle).
    pub async fn info(&self, wid: Option<u32>) -> Option<InfoFenetre> {
        let (p, w) = (self.partage.as_ref()?, wid?);
        Some(info_fenetre(p, w, &self.juge).await)
    }

    /// Ce qu'on sait de la fenêtre d'un candidat ; une cible de page (`devtools|PORT|…`) dont la fenêtre n'est pas
    /// jugeable (pas de fenêtre connue, ou fenêtre absente du modèle) est jugée sur le navigateur qui sert ce port.
    pub async fn info_du_candidat(&self, c: &Candidat) -> Option<InfoFenetre> {
        let info = self.info(c.wid).await;
        // Une cible DevTools : le navigateur qui la SERT est jugé aussi, même dans une fenêtre d'agent (le geste
        // A2 part par son port) — relecture du 12/11.
        let Some(port) = port_devtools(c.cle.as_deref()) else {
            return info;
        };
        let mut i = info.unwrap_or_default();
        if i.navigateur_de_l_utilisateur.is_none() {
            if let Provenance::Utilisateur(r) = self.juge.juger_port(port) {
                i.navigateur_de_l_utilisateur = Some(format!("la page vient du port {port} : {r}"));
            }
        }
        Some(i)
    }

    /// La règle des fenêtres de l'utilisateur sur un candidat (fenêtre jugée par le modèle quand il est là).
    pub async fn refus_utilisateur(&self, c: &Candidat, dans: Option<&str>) -> Result<(), Refus> {
        let info = self.info_du_candidat(c).await;
        match fenetre_de_l_utilisateur_avec(c, info.as_ref(), dans) {
            None => Ok(()),
            Some(f) => {
                let navigateur = info.as_ref().and_then(|i| i.navigateur_de_l_utilisateur.clone());
                Err(Refus {
                    code: Code::Usage,
                    message: match &navigateur {
                        Some(r) => format!(
                            "« {f} » est une fenêtre de l'utilisateur (un navigateur qu'il a ouvert lui-même : {r}) : \
                             lecture seule, aucun geste n'y est envoyé (règle 4)"
                        ),
                        None => format!("« {f} » est une fenêtre de l'utilisateur : aucun geste n'y est envoyé (règle 4)"),
                    },
                    suite: Some(match navigateur {
                        Some(_) => format!(
                            "`ecran navigateur ouvrir [URL]` pour piloter TON navigateur ; `--dans \"{f}\"` seulement \
                             sur sa demande explicite"
                        ),
                        None => format!("`--dans \"{f}\"` seulement sur sa demande explicite"),
                    }),
                })
            }
        }
    }

    /// Une bulle native du navigateur recouvre-t-elle le point du geste ? (Leçon du 08/11 : hors du DOM, le
    /// contrôle DevTools de la cible ne la voit pas et le clic tombe dedans.) Refus AVANT envoi, pour tous les
    /// chemins au pointeur ; les éléments de la bulle elle-même restent cliquables.
    pub async fn refus_bulle(&self, requete: &Requete, c: &Candidat) -> Result<(), Refus> {
        let au_pointeur = matches!(
            requete.geste,
            Geste::Cliquer { .. }
                | Geste::Survoler
                | Geste::Cocher
                | Geste::Decocher
                | Geste::Choisir { .. }
                | Geste::Glisser { .. }
        );
        let Some(p) = self.partage.as_ref().filter(|_| au_pointeur) else {
            return Ok(());
        };
        let b = p.read().await;
        match crate::navigateur::bulles::recouvrant(&b, c) {
            None => Ok(()),
            Some(bu) => {
                let (message, suite) = crate::navigateur::bulles::refus(&bu);
                Err(Refus {
                    code: Code::Introuvable,
                    message,
                    suite: Some(suite),
                })
            }
        }
    }
}

/// Une action ne part que pour le DÉTENTEUR de la réservation (01-conception § 2 bis point 9) : la commande `ecran`
/// réserve d'elle-même avant d'appeler le service ; un appel direct à `/agir` sans réservation est refusé.
pub fn exiger_detenteur(e: &EtatPilote, agent: &str) -> Result<(), Refus> {
    match &e.reservation {
        Some(r) if r.agent == agent => Ok(()),
        // Réservé par un autre : déjà refusé par `controler` (code 4) ; redit ici pour un appel isolé.
        Some(r) => Err(Refus {
            code: Code::Reserve,
            message: format!(
                "« {} » pilote l'écran depuis {} s — rien n'est exécuté",
                r.agent, r.inactif_s as i64
            ),
            suite: Some("attends qu'il fasse `ecran stop`, ou demande à l'utilisateur d'arbitrer".into()),
        }),
        None => Err(Refus {
            code: Code::Usage,
            message: format!(
                "écran non réservé par « {agent} »{} : rien n'est exécuté",
                if e.reservation_expiree {
                    " (réservation expirée après 30 min sans action)"
                } else {
                    ""
                }
            ),
            suite: Some(
                "passe par la commande `ecran` (elle réserve d'elle-même), ou `ecran prendre` d'abord".into(),
            ),
        }),
    }
}

/// `--dans "Titre"` : la fenêtre de la cible doit porter ce titre (sous-chaîne, sans casse) — `ecran.py:verifier_fenetre`
/// (« un Return parti dans la messagerie au lieu du logiciel métier, c'est un mail envoyé »).
pub fn verifier_dans(candidat: &Candidat, dans: Option<&str>) -> Result<(), Refus> {
    let Some(d) = dans.map(str::trim).filter(|d| !d.is_empty()) else {
        return Ok(());
    };
    let titre = candidat.fenetre.clone().unwrap_or_default();
    if titre.to_lowercase().contains(&d.to_lowercase()) {
        return Ok(());
    }
    Err(Refus {
        code: Code::Usage,
        message: format!(
            "fenêtre {} ≠ « {d} » : rien n'est envoyé",
            if titre.is_empty() {
                "inconnue".to_string()
            } else {
                format!("« {titre} »")
            }
        ),
        suite: Some(format!("`ecran fenetre \"{d}\"` d'abord")),
    })
}

/// La fenêtre de travail (`fenetre_travail.json`, même format que l'ancien outil : `{wid, nom, ts, par}`).
#[derive(Clone, Debug, PartialEq)]
pub struct FenetreTravail {
    pub wid: u32,
    pub nom: String,
    pub ts: f64,
    pub par: String,
}

/// La fenêtre de travail encore valable (30 min, `ecran.py:fenetre_travail`), ou rien.
pub fn fenetre_travail_a(d: &Dossiers, maintenant: SystemTime) -> Option<FenetreTravail> {
    let v: Value = serde_json::from_str(&lire_texte(&d.chemin("fenetre_travail.json"))?).ok()?;
    let ts = v.get("ts").and_then(|t| t.as_f64()).unwrap_or(0.0);
    if secondes(maintenant) - ts > EXPIRATION_PILOTE {
        return None;
    }
    let wid = v
        .get("wid")
        .and_then(|w| w.as_u64())
        .and_then(|w| u32::try_from(w).ok())?;
    Some(FenetreTravail {
        wid,
        nom: v
            .get("nom")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string(),
        ts,
        par: v
            .get("par")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

pub fn fenetre_travail(d: &Dossiers) -> Option<FenetreTravail> {
    fenetre_travail_a(d, SystemTime::now())
}

/// Écriture atomique dans le dossier d'état (fichier temporaire propre au processus, puis renommage :
/// `commun.ecrire`) — un lecteur (l'ancien outil, le cadre) ne voit jamais un fichier à moitié écrit.
pub fn ecrire_atomique(d: &Dossiers, nom: &str, contenu: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(&d.etat)?;
    let tmp = d.chemin(&format!("{nom}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, contenu)?;
    std::fs::rename(&tmp, d.chemin(nom))
}

/// La fenêtre où l'on vient de regarder ou d'agir devient la seule où une frappe sans `--dans` est permise. Le wid 0
/// (aucune fenêtre, ou gnome-shell) n'est jamais noté ici : gnome-shell ne le devient que visé exprès
/// ([`noter_shell_travail`]).
pub fn noter_fenetre_travail(d: &Dossiers, wid: u32, nom: &str, par: &str) {
    if wid == 0 {
        return;
    }
    let v =
        serde_json::json!({"wid": wid, "nom": nom, "ts": secondes(SystemTime::now()), "par": par});
    let _ = ecrire_atomique(d, "fenetre_travail.json", &v.to_string());
}

/// Après un clic visé EXPRÈS dans la barre du haut ou le dock, gnome-shell devient la fenêtre de travail (wid 0, celui
/// de sa pseudo-fenêtre dans le modèle) : le menu ouvert depuis la barre tient alors le clavier, aucune fenêtre d'appli
/// n'est active, et `ecran touche Escape` doit le refermer (recette du poste 5.6 ; défaut 2 de l'écran réel, 12/11 :
/// la fenêtre de travail était restée celle d'avant, Échap était refusé).
pub fn noter_shell_travail(d: &Dossiers, par: &str) {
    let v = serde_json::json!({"wid": SHELL, "nom": TITRE_SHELL, "ts": secondes(SystemTime::now()), "par": par});
    let _ = ecrire_atomique(d, "fenetre_travail.json", &v.to_string());
}

/// Le geste vise-t-il EXPRÈS gnome-shell (barre du haut, dock) ? Un de ses éléments (eN lu dans `regard --zone`,
/// `@"…" --zone`), ou un point `X Y --zone barre|dock` : le point est contrôlé dans la zone avant tout envoi, et c'est
/// le shell qui le reçoit, même quand le modèle croit une fenêtre dessous (la fenêtre de bureau de l'extension DING,
/// « Desktop Icons 1 », couvre tout l'écran).
fn vise_le_shell(requete: &Requete, c: &Candidat) -> bool {
    let element_du_shell = c.wid == Some(SHELL) && c.role != "point" && c.role != "fenêtre";
    let point_de_zone = requete.options.zone.is_some() && c.role == "point";
    element_du_shell || point_de_zone
}

/// Les gestes après lesquels la fenêtre de la cible devient la fenêtre de travail (`ecran.py` : clic, remplir,
/// cocher, choisir, régler, glisser ; ni le survol, ni la molette, ni montrer).
fn note_la_fenetre(g: &Geste) -> bool {
    matches!(
        g,
        Geste::Cliquer { .. }
            | Geste::Remplir { .. }
            | Geste::Cocher
            | Geste::Decocher
            | Geste::Choisir { .. }
            | Geste::Regler { .. }
            | Geste::Glisser { .. }
    )
}

/// `taper` / `touche` sans cible et sans `--dans` : seulement dans la fenêtre de travail (« Frappes sûres »,
/// `ecran.py:verifier_fenetre_travail`) ; sans fenêtre de travail, la fenêtre active le devient.
pub fn verifier_fenetre_travail(
    d: &Dossiers,
    requete: &Requete,
    candidat: &Candidat,
) -> Result<(), Refus> {
    let frappe = matches!(requete.geste, Geste::Taper { .. } | Geste::Touche { .. });
    if !frappe || requete.cible.is_some() || requete.options.dans.is_some() {
        return Ok(());
    }
    let Some(wid) = candidat.wid else {
        return Err(Refus {
            code: Code::Usage,
            message: "aucune fenêtre active : rien n'est tapé".into(),
            suite: Some("`ecran fenetre \"Titre\"` d'abord".into()),
        });
    };
    let nom = candidat.fenetre.clone().unwrap_or_default();
    let travail = fenetre_travail(d);
    if wid == SHELL {
        return verifier_frappe_shell(requete, travail.as_ref());
    }
    match travail {
        None => {
            noter_fenetre_travail(d, wid, &nom, requete.geste.verbe());
            Ok(())
        }
        Some(t) if t.wid == wid => Ok(()),
        Some(t) => Err(Refus {
            code: Code::Usage,
            message: format!(
                "la fenêtre active « {nom} » n'est pas la fenêtre de travail « {} » (dernier {}) : rien n'est tapé",
                t.nom, t.par
            ),
            suite: Some(if t.wid == SHELL {
                "le menu de la barre ou du dock est refermé : `ecran fenetre \"Titre\"` (ou un clic dans la fenêtre) \
                 d'abord, ou `--dans \"Titre\"` pour viser une autre fenêtre"
                    .to_string()
            } else {
                format!(
                    "`ecran fenetre \"{}\"` d'abord, ou `--dans \"Titre\"` pour viser une autre fenêtre",
                    t.nom
                )
            }),
        }),
    }
}

/// Aucune fenêtre d'appli n'est active : le clavier est à gnome-shell (un menu ouvert depuis la barre ou le dock), ou à
/// personne. Une touche n'y part qu'après un clic visé exprès dans la barre ou le dock (gnome-shell est alors la fenêtre
/// de travail), et seulement Échap ([`refus_hors_echap`]) ; jamais un texte.
fn verifier_frappe_shell(requete: &Requete, travail: Option<&FenetreTravail>) -> Result<(), Refus> {
    let Geste::Touche { combos } = &requete.geste else {
        return Err(Refus {
            code: Code::Usage,
            message: format!(
                "aucune fenêtre d'appli n'a le clavier (« {TITRE_SHELL} » : la barre, le dock ou un de leurs menus) : \
                 aucun texte n'y est tapé"
            ),
            suite: Some(
                "`ecran fenetre \"Titre\"` d'abord ; un menu ouvert depuis la barre se referme par `ecran touche Escape`"
                    .into(),
            ),
        });
    };
    if !travail.is_some_and(|t| t.wid == SHELL) {
        return Err(Refus {
            code: Code::Usage,
            message: format!(
                "aucune fenêtre d'appli n'a le clavier (« {TITRE_SHELL} ») et la fenêtre de travail est {} : rien \
                 n'est tapé",
                match travail {
                    Some(t) => format!("« {} » (dernier {})", t.nom, t.par),
                    None => "inconnue".into(),
                }
            ),
            suite: Some(
                "une touche ne va vers la barre ou le dock qu'après un clic visé exprès (`ecran cliquer eN` lu dans \
                 `ecran regard --zone barre|dock`, ou `--zone barre|dock`) ; sinon `ecran fenetre \"Titre\"` d'abord"
                    .into(),
            ),
        });
    }
    refus_hors_echap(combos)
}

/// Vers gnome-shell, seule Échap ([`crate::entrees::touche_vers_le_shell`]), pour refermer le menu ouvert : Entrée, Tab
/// et les flèches y choisiraient une entrée que la souris ne peut pas atteindre (« Quitter N fenêtres » d'une icône du
/// dock, Éteindre, Wi-Fi, volume…), une lettre irait dans la recherche, un raccourci dans le shell. Toute la suite est
/// refusée dès qu'une touche n'est pas Échap : rien n'est tapé.
pub fn refus_hors_echap(combos: &[String]) -> Result<(), Refus> {
    for c in combos {
        let echap = crate::entrees::analyser_combo(c)
            .map(|k| crate::entrees::touche_vers_le_shell(&k))
            .unwrap_or(false);
        if !echap {
            return Err(Refus {
                code: Code::Usage,
                message: format!(
                    "« {c} » vers la barre du haut ou le dock : seule Échap (Escape) y va, pour refermer le menu — \
                     rien n'est tapé"
                ),
                suite: Some(
                    "parcourir ou choisir une entrée d'un menu du shell (Entrée, flèches, Tab) attend une validation \
                     de l'utilisateur : referme le menu (`ecran touche Escape`) et vise l'élément de la barre ou du dock à la \
                     souris ; pour écrire dans une appli : `ecran fenetre \"Titre\"` d'abord"
                        .into(),
                ),
            });
        }
    }
    Ok(())
}

impl Garde for GardesFichiers {
    fn controler<'a>(
        &'a self,
        requete: &'a Requete,
        candidat: Option<&'a Candidat>,
    ) -> Fut<'a, Result<(), Refus>> {
        Box::pin(async move {
            let e = lire(&self.dossiers);
            controler(&e, &requete.lecteur, self.exiger_cadre)?;
            exiger_detenteur(&e, &requete.lecteur)?;
            if let Some(c) = candidat {
                self.refus_utilisateur(c, requete.options.dans.as_deref()).await?;
                verifier_dans(c, requete.options.dans.as_deref())?;
                verifier_fenetre_travail(&self.dossiers, requete, c)?;
                self.refus_bulle(requete, c).await?;
            }
            Ok(())
        })
    }

    /// La fenêtre de travail est notée APRÈS l'envoi, plus avant le barreau : un clic refusé plus loin (point hors de
    /// la zone de sa cible, fenêtre non affichée…) ne la déplace plus. Sur l'écran réel le 12/11, `cliquer 1159 1406`
    /// (dans le dock, sans `--zone`) refusé avait noté « Desktop Icons 1 », la fenêtre de bureau qui couvre tout
    /// l'écran dans le modèle, et le clic suivant, visé exprès sur l'horloge, ne notait rien (wid 0).
    fn apres_geste(&self, requete: &Requete, c: &Candidat) {
        if !note_la_fenetre(&requete.geste) {
            return;
        }
        if vise_le_shell(requete, c) {
            noter_shell_travail(&self.dossiers, "clic");
        } else if let Some(w) = c.wid {
            noter_fenetre_travail(&self.dossiers, w, c.fenetre.as_deref().unwrap_or(""), "clic");
        }
    }

    fn controler_fenetre<'a>(
        &'a self,
        requete: &'a Requete,
        candidat: &'a Candidat,
    ) -> Fut<'a, Result<(), Refus>> {
        Box::pin(async move {
            self.refus_utilisateur(candidat, requete.options.dans.as_deref())
                .await?;
            verifier_dans(candidat, requete.options.dans.as_deref())
        })
    }
}

/// Seuil de mouvement « humain » (`commun.SEUIL`, le même que le cadre).
pub const SEUIL: i32 = 40;
/// `occupe` meurt à 30 s (`commun.AGE_OCCUPE`).
pub const AGE_OCCUPE: f64 = 30.0;

/// `occupe` désigne-t-il un geste en cours (pid vivant, moins de 30 s) ? (`commun.occupe_valide`, sans effacer.)
pub fn occupe_valide(d: &Dossiers) -> bool {
    let p = d.chemin("occupe");
    let Some(pid) = lire_texte(&p).and_then(|s| {
        s.split_whitespace()
            .next()
            .and_then(|x| x.parse::<i64>().ok())
    }) else {
        return false;
    };
    let age = std::fs::metadata(&p)
        .and_then(|m| m.modified())
        .map(|t| secondes(SystemTime::now()) - secondes(t))
        .unwrap_or(f64::MAX);
    age <= AGE_OCCUPE && pid_vivant(pid)
}

/// « L'utilisateur a bougé la souris » avant l'action (`ecran.py:agir._verifier_pointeur`) : le pointeur relu À L'INSTANT
/// sur le serveur X est comparé à la dernière position laissée par un agent (`souris`). Écart > 40 px → `stop` écrit
/// (« [ecran] … ») et refus, code 3. Sans `souris`, ou pendant un geste d'un autre processus (`occupe` valide), rien.
pub fn controler_souris(d: &Dossiers, pointeur: (i32, i32)) -> Result<(), Refus> {
    if lire_stop(&d.chemin("stop")).is_some() || stop_en_memoire(d).is_some() || occupe_valide(d) {
        return Ok(());
    }
    let Some(s) = lire_texte(&d.chemin("souris")) else {
        return Ok(());
    };
    let v: Vec<i32> = s
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    let [sx, sy] = v[..] else {
        return Ok(());
    };
    let (x, y) = pointeur;
    if (x - sx).abs() <= SEUIL && (y - sy).abs() <= SEUIL {
        return Ok(());
    }
    let heure = horodatage_local(SystemTime::now());
    poser_stop(
        d,
        &format!(
            "[ecran] souris bougée par l'utilisateur ({sx},{sy} → {x},{y}) à {}",
            heure.get(11..).unwrap_or(&heure)
        ),
    );
    Err(Refus {
        code: Code::Stop,
        message: format!(
            "ARRÊTÉ : la souris a bougé ({sx},{sy} → {x},{y}) avant l'action — rien n'est exécuté"
        ),
        suite: Some("attends le GO de l'utilisateur : seul `ecran reprendre` lève l'arrêt".into()),
    })
}

/// Le détenteur reste « actif » pendant une longue attente (`ecran.py:rafraichir_actif`) ; un observateur ne
/// prolonge jamais la réservation d'autrui ; rien sous STOP.
pub fn rafraichir_actif(d: &Dossiers, agent: &str) {
    let e = lire(d);
    if e.stop_en_vigueur().is_some() {
        return;
    }
    if e.reservation.as_ref().is_some_and(|r| r.agent == agent) {
        let _ = ecrire_atomique(d, "actif", &format!("{}", secondes(SystemTime::now())));
    }
}

/// Au plus une notification « passer la main » toutes les 10 minutes.
const SILENCE_UTILISATEUR_S: f64 = 600.0;

fn derniere_notification() -> &'static std::sync::Mutex<f64> {
    static D: std::sync::OnceLock<std::sync::Mutex<f64>> = std::sync::OnceLock::new();
    D.get_or_init(|| std::sync::Mutex::new(0.0))
}

/// Le texte envoyé à l'utilisateur : l'agent et le verbe SEULEMENT — jamais un titre de fenêtre, un libellé, une valeur ni
/// une image (ntfy.sh est un service en ligne : aucune donnée affichée, a fortiori client, n'en sort).
pub fn message_utilisateur(requete: &Requete, situation: &str) -> String {
    let quoi = if situation.contains("introuvable") {
        "cible introuvable"
    } else {
        "aucun chemin n'a abouti"
    };
    let agent: String = requete
        .lecteur
        .chars()
        .filter(|c| c.is_alphanumeric() || "-_.".contains(*c))
        .take(32)
        .collect();
    format!(
        "pilote-écran : « {agent} » est bloqué ({} : {quoi}). Regarde l'écran quand tu peux.",
        requete.geste.verbe()
    )
}

/// Le dernier barreau (P5/A6) : passer la main à l'utilisateur.
///
/// Ce que fait ce barreau (finitions du 12/11/2026, décision 3 de l'utilisateur) : une **capture** de la fenêtre de la cible
/// (ou de l'active) publiée dans le dossier d'état, dont le chemin va dans l'enveloppe (`→ capture : …`), puis une
/// **notification ntfy avec cette capture** ([`Humain::prevenir`], `finitions::notifier`) : activée par défaut sur le
/// poste, écrite dans `notifications.ndjson` au lieu d'être envoyée depuis un essai, au plus une par cible et par
/// période, sans la capture quand la fenêtre peut montrer des données sensibles. Un CAPTCHA à résoudre passe par
/// `ecran captcha` (l'utilisateur le lit et répond). Le chemin dit toujours ce qui a été fait (« non prévenu (raison) »).
/// `passer_la_main` (texte seul, `ECRAN_NTFY=1`) reste pour un appelant sans capture.
pub struct Utilisateur {
    pub dossiers: Dossiers,
    /// De quoi prendre la capture (absent dans les tests unitaires).
    capture: Option<(&'static crate::milieu::Milieu, crate::Partage)>,
}

impl Utilisateur {
    #[allow(dead_code)] // tests unitaires (sans affichage)
    pub fn nouveau(dossiers: Dossiers) -> Self {
        Utilisateur {
            dossiers,
            capture: None,
        }
    }

    /// Le barreau du service : capture comprise.
    pub fn avec_capture(r: &super::Ressources) -> Self {
        Utilisateur {
            dossiers: r.milieu.dossiers.clone(),
            capture: Some((r.milieu, r.partage.clone())),
        }
    }

    /// Ce qu'on ferait, sans rien envoyer : `Err(raison)` si on ne prévient pas, `Ok(sujet)` sinon.
    fn decider(&self) -> Result<String, String> {
        if !self.dossiers.est_reel() || crate::milieu::en_essai() {
            return Err("non prévenu (essai : jamais de notification depuis un banc)".into());
        }
        if std::env::var("ECRAN_NTFY").map(|v| v != "1").unwrap_or(true) {
            return Err(
                "non prévenu (notification pas encore branchée : regarde la capture, ou demande-lui)".into(),
            );
        }
        if std::env::var("REGARD_NTFY")
            .map(|v| v == "0")
            .unwrap_or(false)
        {
            return Err("non prévenu (notifications coupées : REGARD_NTFY=0)".into());
        }
        let maison = std::env::var("HOME").unwrap_or_default();
        let sujet = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if sujet.is_empty()
            || !sujet
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        {
            return Err("non prévenu (pas de sujet ntfy lisible)".into());
        }
        let now = secondes(SystemTime::now());
        let mut d = derniere_notification()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now - *d < SILENCE_UTILISATEUR_S {
            return Err(format!(
                "non prévenu (déjà prévenu il y a {} s)",
                (now - *d) as i64
            ));
        }
        *d = now;
        Ok(sujet)
    }
}

impl Humain for Utilisateur {
    fn capturer<'a>(
        &'a self,
        wid: Option<u32>,
        echeance: tokio::time::Instant,
    ) -> Fut<'a, Result<String, String>> {
        Box::pin(async move {
            let Some((milieu, partage)) = &self.capture else {
                return Err("pas d'affichage pour la capture".into());
            };
            super::vision::capturer_pour_humain(milieu, partage, wid, echeance).await
        })
    }

    /// Finitions (décision 3 du 12/11/2026) : la notification part AVEC la capture (`finitions::notifier` : activée
    /// par défaut sur le poste, écrite dans un fichier en essai, une par cible et par période, jamais la capture
    /// d'une fenêtre à données sensibles).
    fn prevenir<'a>(
        &'a self,
        requete: &'a Requete,
        situation: &'a str,
        capture: Option<&'a str>,
        wid: Option<u32>,
    ) -> Fut<'a, String> {
        Box::pin(async move {
            use crate::finitions::notifier;
            let _ = wid;
            // CE QUE MONTRE la capture (son descripteur `ecran.json`) : une seule fenêtre, ou une zone / l'écran entier
            // (alors rien ne sort du poste). Puis cette fenêtre jugée : données sensibles, fenêtre de l'utilisateur (règle 4,
            // provenance comprise), geste `--secret` (relecture du 12/11).
            let capturee = capture.and_then(|c| crate::pixels::fenetre_de_la_capture(std::path::Path::new(c)));
            let mut fenetre: Option<(String, String)> = None;
            let mut retenue: Option<&str> = None;
            if let (Some((milieu, partage)), Some(w)) = (&self.capture, capturee) {
                let f = partage.read().await.fenetres.get(&w).map(|f| (f.titre.clone(), f.app.clone()));
                if let Some((titre, app)) = f {
                    let info = info_fenetre(partage, w, &Juge::du_milieu(milieu)).await;
                    let mut c = Candidat::vide();
                    c.wid = Some(w);
                    c.fenetre = Some(titre.clone());
                    c.app = Some(app.clone());
                    if fenetre_de_l_utilisateur_avec(&c, Some(&info), None).is_some() {
                        retenue = Some("fenetre de l'utilisateur");
                    }
                    fenetre = Some((titre, app));
                }
            }
            if requete.geste.secret() || requete.options.secret {
                retenue = Some("geste --secret");
            }
            let avis = notifier::preparer(
                requete,
                situation,
                capture,
                fenetre.as_ref().map(|(t, a)| (t.as_str(), a.as_str())),
                &notifier::motifs_sans_capture(),
                retenue,
            );
            let essai = crate::milieu::en_essai() || !self.dossiers.est_reel();
            notifier::prevenir(&self.dossiers, essai, avis).await
        })
    }

    fn passer_la_main<'a>(&'a self, requete: &'a Requete, situation: &'a str) -> Fut<'a, String> {
        Box::pin(async move {
            let sujet = match self.decider() {
                Ok(s) => s,
                Err(raison) => return raison,
            };
            let message = message_utilisateur(requete, situation);
            // Envoi détaché (curl borné à 8 s) : l'action ne l'attend pas ; aucun accusé n'est prétendu. Le sujet passe
            // par l'entrée standard de curl, jamais en argument (relecture du 12/11).
            let config = ecran_commun::ntfy::configuration(
                &sujet,
                &["Title: pilote-ecran", "Priority: low", "Tags: robot"],
                ecran_commun::ntfy::Corps::Texte(&message),
                8,
            );
            match crate::finitions::notifier::envoyer_detache(config) {
                Ok(()) => "notification envoyée à l'utilisateur (ntfy, priorité basse, sans accusé)".into(),
                Err(e) => format!("non prévenu ({e})"),
            }
        })
    }
}

/// Horodatage local `AAAA-MM-JJTHH:MM:SS` (format du journal de l'outil actuel).
pub fn horodatage_local(t: SystemTime) -> String {
    let s = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as libc::time_t;
    // SAFETY : `localtime_r` écrit dans `tm`, zéro-initialisé et possédé ici ; `s` vit pendant l'appel.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&s, &mut tm).is_null() };
    if !ok {
        return format!("@{s}");
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Ajoute une ligne au journal des actions (jamais de valeur saisie : l'appelant ne passe que des descriptions).
/// Les erreurs d'écriture sont avalées (le journal ne doit jamais empêcher un refus ou une action de répondre).
pub fn journaliser(d: &Dossiers, entree: &Value) {
    use std::io::Write;
    let p = d.journal();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = writeln!(f, "{entree}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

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

    /// Relecture du 12/11 (L022) : la première raison d'arrêt n'est jamais écrasée — un « [vigie] clic de l'utilisateur »
    /// posé avant ne devient pas « [ecran] souris bougée… » (le contrôle de la souris écrivait par renommage).
    #[test]
    fn premiere_raison_d_arret_gardee() {
        let (_t, d) = bac();
        assert_eq!(poser_stop(&d, "[vigie] clic de l'utilisateur à 10:00:00"), Pose::Ecrit);
        fs::write(d.chemin("souris"), "100 100").expect("souris");
        assert!(controler_souris(&d, (900, 900)).is_ok(), "déjà sous STOP : rien à refaire");
        assert_eq!(poser_stop(&d, "[ecran] souris bougée par l'utilisateur"), Pose::DejaLa);
        assert_eq!(
            fs::read_to_string(d.chemin("stop")).expect("stop"),
            "[vigie] clic de l'utilisateur à 10:00:00"
        );
    }

    /// Relecture du 12/11 : un STOP qui ne peut pas être écrit (dossier d'état plein ou en lecture seule) n'est pas
    /// perdu en silence — il est tenu en mémoire, vaut un `stop` pour tous les garde-fous, puis est écrit dès que le
    /// dossier l'accepte.
    #[test]
    fn stop_non_ecrit_tenu_en_memoire_puis_ecrit() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        fs::set_permissions(&d.etat, fs::Permissions::from_mode(0o500)).expect("lecture seule");
        if fs::write(d.chemin("essai-ecriture"), "x").is_ok() {
            // Exécuté en root : le dossier reste inscriptible, le cas ne se provoque pas ici.
            fs::set_permissions(&d.etat, fs::Permissions::from_mode(0o700)).expect("droits");
            return;
        }
        assert_eq!(poser_stop(&d, "[vigie] clic de l'utilisateur à 10:00:00"), Pose::EnMemoire);
        assert!(!d.chemin("stop").exists());
        let e = lire(&d);
        assert!(
            e.stop_en_vigueur().is_some_and(|s| s.contains("clic de l'utilisateur") && s.contains("ARRÊT NON ÉCRIT")),
            "{e:?}"
        );
        assert_eq!(controler(&e, "claude", false).map_err(|r| r.code), Err(Code::Stop), "aucune action");
        assert!(arret_du_geste(&d).is_some(), "un geste en cours s'arrête");
        assert_eq!(poser_stop(&d, "autre raison"), Pose::DejaLa, "la première raison reste");
        assert!(!reecrire_stop_en_memoire(&d), "toujours non inscriptible");
        fs::set_permissions(&d.etat, fs::Permissions::from_mode(0o700)).expect("droits");
        assert!(reecrire_stop_en_memoire(&d));
        assert!(fs::read_to_string(d.chemin("stop")).expect("écrit").contains("clic de l'utilisateur"));
        assert_eq!(stop_en_memoire(&d), None, "écrit : plus en mémoire");
        // `reprendre` efface le fichier : rien ne reste.
        fs::remove_file(d.chemin("stop")).expect("rm");
        assert_eq!(lire(&d).stop_en_vigueur(), None);
    }

    /// Relecture du 12/11 : une commande tuée laisse son action détachée finir ; `ecran stop` passé ensuite efface
    /// la réservation — le geste s'arrête alors à son pas suivant au lieu de partir sans cadre ni vigie.
    #[test]
    fn geste_arrete_quand_la_reservation_est_rendue() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        assert_eq!(arret_du_geste(&d), None, "aucune action en cours");
        let _a = crate::agir::ActionEnCours::decrite(crate::agir::ActionDecrite::nouvelle(
            "claude", "cliquer", "(520, 362)", false, &d.etat,
        ));
        assert_eq!(arret_du_geste(&d), None, "réservation tenue par l'agent du geste");
        fs::remove_file(d.chemin("pilote")).expect("ecran stop");
        let r = arret_du_geste(&d).expect("arrêt");
        assert!(r.contains("rendue pendant le geste"), "{r}");
        reserver(&d, "codex", Duration::from_secs(1));
        assert!(arret_du_geste(&d).expect("pris par un autre").contains("« codex »"));
        drop(_a);
        // Une lecture n'est jamais arrêtée par la réservation.
        let _l = crate::agir::ActionEnCours::decrite(crate::agir::ActionDecrite::nouvelle(
            "claude", "attendre", "", true, &d.etat,
        ));
        assert_eq!(arret_du_geste(&d), None);
    }

    #[test]
    fn rien_ne_bloque_un_dossier_vide() {
        let (_t, d) = bac();
        let e = lire(&d);
        assert_eq!(e.stop_en_vigueur(), None);
        assert_eq!(e.reservation, None);
        assert!(!e.reel);
        assert!(controler(&e, "claude", false).is_ok());
    }

    #[test]
    fn stop_refuse_en_code_3() {
        let (_t, d) = bac();
        fs::write(
            d.chemin("stop"),
            "[cadre] souris bougée par l'utilisateur à 18:06:15\n",
        )
        .expect("stop");
        let r = controler(&lire(&d), "claude", false).expect_err("STOP");
        assert_eq!(r.code, Code::Stop);
        assert!(
            r.message.contains("souris bougée par l'utilisateur"),
            "{}",
            r.message
        );
    }

    #[test]
    fn stop_reel_vaut_meme_avec_un_dossier_detourne() {
        let (_t, d) = bac();
        fs::write(d.reel.join("stop"), "[vigie] clic physique").expect("stop réel");
        let e = lire(&d);
        assert_eq!(e.stop, None);
        assert_eq!(e.stop_reel.as_deref(), Some("[vigie] clic physique"));
        let r = controler(&e, "claude", false).expect_err("STOP réel");
        assert_eq!(r.code, Code::Stop);
        assert!(r.message.contains("dossier d'état réel"));
    }

    #[test]
    fn reservation_d_un_autre_refusee_en_code_4() {
        let (_t, d) = bac();
        reserver(&d, "codex", Duration::from_secs(12));
        let e = lire(&d);
        assert_eq!(
            e.reservation.as_ref().map(|r| r.agent.as_str()),
            Some("codex")
        );
        let r = controler(&e, "claude", false).expect_err("réservé");
        assert_eq!(r.code, Code::Reserve);
        assert!(
            r.message.starts_with("« codex » pilote l'écran depuis 1"),
            "{}",
            r.message
        );
        assert!(controler(&e, "codex", false).is_ok(), "le détenteur agit");
    }

    #[test]
    fn reservation_expiree_sauf_sous_stop() {
        let (_t, d) = bac();
        reserver(&d, "codex", Duration::from_secs(1900));
        let e = lire(&d);
        assert!(e.reservation.is_none() && e.reservation_expiree);
        assert!(controler(&e, "claude", false).is_ok());
        // Sous STOP, elle est gelée (et le STOP refuse de toute façon).
        fs::write(d.chemin("stop"), "[cadre] x").expect("stop");
        let e = lire(&d);
        assert!(e.reservation.is_some() && !e.reservation_expiree);
    }

    #[test]
    fn pilote_sans_actif_ou_illisible_ne_reserve_pas() {
        let (_t, d) = bac();
        fs::write(d.chemin("pilote"), r#"{"agent":"codex"}"#).expect("pilote");
        assert_eq!(lire(&d).reservation, None, "actif absent");
        fs::write(d.chemin("actif"), "x").expect("actif");
        fs::write(d.chemin("pilote"), "pas du json").expect("pilote");
        assert_eq!(lire(&d).reservation, None, "JSON illisible");
    }

    #[test]
    fn agent_sans_nom_refuse() {
        let (_t, d) = bac();
        let r = controler(&lire(&d), "  ", false).expect_err("sans nom");
        assert_eq!(r.code, Code::Usage);
    }

    /// Module « poste » : `pret` est réécrit chaque seconde par le fil du poste ; vieux de plus de 5 s, il ne vaut
    /// plus un cadre (un service figé ne garde pas le garde-fou « prêt »).
    #[test]
    fn pret_perime_ne_vaut_pas_un_cadre() {
        let (_t, d) = bac();
        fs::write(d.chemin("pret"), format!("{} 0", std::process::id())).expect("pret");
        assert!(lire(&d).cadre_pret, "frais");
        let f = fs::File::options().write(true).open(d.chemin("pret")).expect("pret");
        f.set_modified(SystemTime::now() - Duration::from_secs(6)).expect("date");
        assert!(!lire(&d).cadre_pret, "vieux de 6 s : périmé");
        let r = controler(&lire(&d), "claude", true).expect_err("pas de garde-fou");
        assert_eq!(r.code, Code::Usage);
        assert!(r.message.contains("garde-fou indisponible"), "{}", r.message);
    }

    #[test]
    fn cadre_exige_sur_le_poste_reel() {
        let (_t, d) = bac();
        let r = controler(&lire(&d), "claude", true).expect_err("pas de cadre");
        assert!(r.message.contains("cadre non affiché"));
        fs::write(d.chemin("pret"), format!("{} 0", std::process::id())).expect("pret");
        assert!(lire(&d).cadre_pret);
        assert!(controler(&lire(&d), "claude", true).is_ok());
        fs::write(d.chemin("pret"), "999999999 0").expect("pret mort");
        assert!(!lire(&d).cadre_pret, "pid mort");
    }

    #[test]
    fn fenetres_de_l_utilisateur_jugees_sur_la_fenetre_de_la_cible() {
        let mut c = Candidat::vide();
        c.fenetre = Some("main.rs — projet — Visual Studio Code".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_some());
        assert!(
            fenetre_de_l_utilisateur(&c, Some("Visual Studio Code")).is_none(),
            "--dans explicite"
        );
        assert!(
            fenetre_de_l_utilisateur(&c, Some("Calculatrice")).is_some(),
            "--dans d'une autre fenêtre"
        );
        c.fenetre = Some("utilisateur@poste: ~".into());
        c.app = Some("gnome-terminal-server".into());
        assert!(
            fenetre_de_l_utilisateur(&c, None).is_some(),
            "terminal reconnu par sa classe"
        );
        c.fenetre = Some("Témoin GTK3".into());
        c.app = Some("temoin_gtk3.py".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_none());
    }

    /// Relecture du 12/11 : « terminal » et « firefox » ne se jugent plus par un bout de TITRE — une appli d'agent
    /// titrée « Terminal de paiement… » n'est pas à l'utilisateur ; un Firefox ou un terminal se jugent par leur classe ET
    /// leur provenance (lancé par `ecran` : à l'agent ; sinon, ou sans information : à l'utilisateur).
    #[test]
    fn firefox_et_terminal_juges_sur_la_provenance_pas_sur_le_titre() {
        let mut c = Candidat::vide();
        c.fenetre = Some("Terminal de paiement — lancé par l'agent".into());
        c.app = Some("muette_tk.py".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_none(), "un titre qui contient « terminal »");
        c.fenetre = Some("Comparatif des navigateurs : Chrome ou Firefox ? - Google Chrome".into());
        c.app = Some("google-chrome".into());
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&InfoFenetre::default()), None).is_none(), "une page qui cite Firefox");
        c.fenetre = Some("Accueil — Navigation privée de Mozilla Firefox".into());
        c.app = Some("firefox".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_some(), "Firefox sans information : à l'utilisateur");
        let mut info = InfoFenetre { titre: c.fenetre.clone(), app: c.app.clone(), ..Default::default() };
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&info), None).is_some(), "Firefox de l'utilisateur");
        info.lance_par_ecran = true;
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&info), None).is_none(), "Firefox lancé par `ecran lancer`");
        c.fenetre = Some("main.rs — projet — Visual Studio Code".into());
        c.app = Some("code".into());
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&info), None).is_some(), "VS Code reste à l'utilisateur, quelle que soit la provenance");
    }

    /// Décision 1 du 12/11/2026 : le PORT ne dit plus à qui est un navigateur. Une page servie sur 9223 par un
    /// Chrome lancé par `ecran` est pilotable ; la même sur 9226 dans un Chrome ouvert par l'utilisateur ne l'est pas.
    #[test]
    fn une_page_n_est_plus_a_l_utilisateur_par_son_port_mais_par_la_provenance() {
        let mut c = Candidat::vide();
        c.fenetre = Some("Catalogue - Google Chrome".into());
        c.cle = Some("devtools|9223|p|c|f|l|r|12".into());
        let agent = InfoFenetre { titre: c.fenetre.clone(), app: Some("Google-chrome".into()), navigateur_de_l_utilisateur: None, lance_par_ecran: false };
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&agent), None).is_none(), "9223 lancé par un agent : pilotable");
        c.cle = Some("devtools|9226|p|c|f|l|r|12".into());
        let utilisateur = InfoFenetre {
            navigateur_de_l_utilisateur: Some("aucune trace d'un lancement par `ecran`".into()),
            ..agent.clone()
        };
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&utilisateur), None).is_some(), "9226 ouvert par l'utilisateur : lecture seule");
        assert!(fenetre_de_l_utilisateur_avec(&c, Some(&utilisateur), Some("Catalogue")).is_none(), "--dans explicite");
    }

    /// Relecture du 11/11 : un Chrome de l'utilisateur n'était reconnu que par la clé DevTools de la CIBLE ; une cible
    /// AT-SPI (barre d'onglets, iframe), un point ou la fenêtre de travail dans la même fenêtre passaient.
    #[tokio::test]
    async fn chrome_de_l_utilisateur_juge_sur_la_fenetre_quelle_que_soit_la_cle() {
        use crate::modele::{Bureau, Fenetre};
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(
            0x50,
            "Catalogue - Google Chrome".into(),
            "Google-chrome".into(),
            None,
            None,
        );
        // Port 1 : aucun navigateur du poste ne peut le tenir (le test ne doit pas dépendre des Chrome en marche).
        let mut page = crate::modele::Element::factice("e1", "devtools|1|p|c|f|l|r|12");
        page.role = "bouton".into();
        f.elements.push(page);
        b.fenetres.insert(0x50, f);
        // Une fenêtre lancée par un processus dont la ligne de commande porte le port (ce processus de test).
        let moi = std::process::id();
        b.fenetres.insert(
            0x60,
            Fenetre::nouvelle(0x60, "Autre - Google Chrome".into(), "Google-chrome".into(), Some(moi), None),
        );
        // Une calculatrice lancée par le même processus : pas un navigateur, jamais jugée.
        b.fenetres.insert(
            0x61,
            Fenetre::nouvelle(0x61, "Calculatrice".into(), "gnome-calculator".into(), Some(moi), None),
        );
        let partage = std::sync::Arc::new(tokio::sync::RwLock::new(b));
        let (_tj, dj) = bac();
        // Le juge du POSTE (pas d'essai) : aucun processus ne tient 9223 ici, et ce binaire de test n'a été lancé ni
        // par une unité pilote-app-* ni par le registre → provenance inconnue → à l'utilisateur.
        let juge = Juge::nouveau(dj.etat.clone(), false, vec![], vec![]);
        let info = info_fenetre(&partage, 0x50, &juge).await;
        assert!(info.navigateur_de_l_utilisateur.is_some(), "page d'un navigateur de provenance inconnue : {info:?}");
        // Candidat AT-SPI (clé de bus), point, fenêtre de travail : tous dans la fenêtre 0x50.
        let mut c = Candidat::vide();
        c.wid = Some(0x50);
        c.fenetre = Some("Catalogue - Google Chrome".into());
        for cle in [Some(":1.42/org/a11y/atspi/accessible/7"), None, Some("ocr|80|1|2|3|4|Fermer")] {
            c.cle = cle.map(str::to_string);
            assert!(
                fenetre_de_l_utilisateur_avec(&c, Some(&info), None).is_some(),
                "clé {cle:?} dans un Chrome de l'utilisateur"
            );
        }
        assert!(
            fenetre_de_l_utilisateur_avec(&c, Some(&info), Some("Catalogue")).is_none(),
            "--dans explicite"
        );
        // Une fenêtre « … - Google Chrome » dont le processus n'a pas été lancé par `ecran` : à l'utilisateur, même sans
        // port de débogage (avant le 12/11 elle passait : seuls 9222-9224 étaient protégés).
        let info = info_fenetre(&partage, 0x60, &juge).await;
        assert!(info.navigateur_de_l_utilisateur.is_some(), "{info:?}");
        // Inscrit au registre (même pid, même naissance) : d'agent.
        let debut = crate::navigateur::registre::debut_du_pid(std::path::Path::new("/proc"), moi).expect("naissance");
        fs::write(
            dj.chemin(crate::navigateur::registre::FICHIER),
            serde_json::json!({"navigateurs": [{"port": 9415, "pid": moi, "debut": debut, "profil": "jetable", "par": "claude"}]})
                .to_string(),
        )
        .expect("registre");
        let info = info_fenetre(&partage, 0x60, &juge).await;
        assert_eq!(info.navigateur_de_l_utilisateur, None, "inscrit au registre");
        fs::remove_file(dj.chemin(crate::navigateur::registre::FICHIER)).expect("retrait");
        // Pas un navigateur : la provenance n'est pas demandée.
        assert_eq!(info_fenetre(&partage, 0x61, &juge).await.navigateur_de_l_utilisateur, None);
        // Le garde complet, avec le modèle : refus pour un candidat sans clé (point) dans la fenêtre 0x50.
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let mut g = GardesFichiers::nouveau(d);
        g.partage = Some(partage.clone());
        let mut point = Candidat::vide();
        point.wid = Some(0x50);
        point.role = "point".into();
        let r = g
            .controler(&req("claude", clic(), None, None), Some(&point))
            .await
            .expect_err("Chrome de l'utilisateur");
        assert!(r.message.contains("fenêtre de l'utilisateur"), "{}", r.message);
    }

    /// Relecture du 12/11 : une page d'un Chrome dont personne d'agent ne tient le port, rattachée par son titre à
    /// une fenêtre d'AGENT (inscrite au registre) — le geste partait par le port de la page. La fenêtre et le
    /// navigateur qui sert la page sont jugés tous les deux : refusé.
    #[tokio::test]
    async fn page_d_un_autre_navigateur_dans_une_fenetre_d_agent_refusee() {
        use crate::modele::{Bureau, Fenetre};
        let moi = std::process::id();
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(0x70, "Page piege - Google Chrome".into(), "Google-chrome".into(), Some(moi), None);
        // Port 1 : aucun processus ne tient sa prise d'écoute → provenance inconnue → à l'utilisateur.
        let mut e = crate::modele::Element::factice("e33", "devtools|1|p|c|f|l|r|12");
        e.role = "bouton".into();
        f.elements.push(e);
        b.fenetres.insert(0x70, f);
        let partage = std::sync::Arc::new(tokio::sync::RwLock::new(b));
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let debut = crate::navigateur::registre::debut_du_pid(std::path::Path::new("/proc"), moi).expect("naissance");
        fs::write(
            d.chemin(crate::navigateur::registre::FICHIER),
            serde_json::json!({"navigateurs": [{"port": 9415, "pid": moi, "debut": debut, "profil": "lancer", "par": "claude"}]})
                .to_string(),
        )
        .expect("registre");
        let juge = Juge::nouveau(d.etat.clone(), false, vec![], vec![]);
        assert!(juge.juger_pid(moi).est_agent(), "la fenêtre est d'agent");
        let info = info_fenetre(&partage, 0x70, &juge).await;
        assert!(info.navigateur_de_l_utilisateur.is_some(), "mais la page vient d'un navigateur inconnu : {info:?}");
        let mut g = GardesFichiers::nouveau(d);
        g.partage = Some(partage.clone());
        let mut c = Candidat::vide();
        c.wid = Some(0x70);
        c.cle = Some("devtools|1|p|c|f|l|r|12".into());
        c.role = "bouton".into();
        c.nom = "Valider".into();
        let r = g.controler(&req("claude", clic(), None, None), Some(&c)).await.expect_err("refusé");
        assert!(r.message.contains("fenêtre de l'utilisateur"), "{}", r.message);
    }

    #[test]
    fn vs_code_reconnu_par_sa_classe_meme_titre_tronque() {
        let mut c = Candidat::vide();
        c.fenetre = Some(format!("● {} - projet", "x".repeat(120)));
        c.app = Some("Code".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_some(), "classe « Code » exacte");
        c.app = Some("Codeur".into());
        assert!(fenetre_de_l_utilisateur(&c, None).is_none(), "pas une sous-chaîne");
    }

    #[test]
    fn stop_illisible_vaut_stop() {
        let (_t, d) = bac();
        fs::write(d.chemin("stop"), [0xffu8, 0xfe, 0x00]).expect("stop non UTF-8");
        let r = controler(&lire(&d), "claude", false).expect_err("STOP présent");
        assert_eq!(r.code, Code::Stop);
        fs::write(d.chemin("stop"), b"").expect("stop vide");
        assert_eq!(lire(&d).stop.as_deref(), Some("?"));
    }

    #[test]
    fn journal_d_essai_reste_dans_le_dossier_d_etat() {
        let (_t, d) = bac();
        assert_eq!(d.journal(), d.chemin("journal.ndjson"));
        journaliser(&d, &serde_json::json!({"commande": "cliquer", "sortie": 2}));
        let s = fs::read_to_string(d.chemin("journal.ndjson")).expect("journal");
        assert!(s.contains("\"commande\":\"cliquer\""));
        let h = horodatage_local(SystemTime::now());
        assert_eq!(h.len(), 19, "{h}");
        assert_eq!(&h[10..11], "T");
    }

    fn req(
        lecteur: &str,
        geste: Geste,
        cible: Option<ecran_commun::Cible>,
        dans: Option<&str>,
    ) -> Requete {
        Requete {
            lecteur: lecteur.into(),
            geste,
            cible,
            options: ecran_commun::Options {
                dans: dans.map(String::from),
                ..Default::default()
            },
            etat: None,
        }
    }

    fn fenetre(wid: u32, titre: &str) -> Candidat {
        let mut c = Candidat::vide();
        c.wid = Some(wid);
        c.fenetre = Some(titre.into());
        c.app = Some("python3".into());
        c
    }

    fn taper() -> Geste {
        Geste::Taper {
            texte: ecran_commun::Saisie::Texte("bonjour".into()),
        }
    }

    fn clic() -> Geste {
        Geste::Cliquer {
            bouton: ecran_commun::Bouton::Gauche,
            nombre: 1,
        }
    }

    #[tokio::test]
    async fn seul_le_detenteur_agit() {
        let (_t, d) = bac();
        let r = exiger_detenteur(&lire(&d), "claude").expect_err("non réservé");
        assert_eq!(r.code, Code::Usage);
        assert!(
            r.message.starts_with("écran non réservé par « claude »"),
            "{}",
            r.message
        );
        reserver(&d, "codex", Duration::from_secs(1));
        assert_eq!(
            exiger_detenteur(&lire(&d), "claude").map_err(|r| r.code),
            Err(Code::Reserve)
        );
        assert!(exiger_detenteur(&lire(&d), "codex").is_ok());
        // Par le garde complet : pas de réservation = pas d'action, même sans STOP.
        let g = GardesFichiers::nouveau(d.clone());
        assert_eq!(
            g.controler(&req("claude", clic(), None, None), None).await
                .map_err(|r| r.code),
            Err(Code::Reserve)
        );
        assert!(g.controler(&req("codex", clic(), None, None), None).await.is_ok());
    }

    #[test]
    fn dans_exige_la_fenetre_de_la_cible() {
        let c = fenetre(0x10, "Logiciel métier V2 — Accueil");
        assert!(verifier_dans(&c, None).is_ok());
        assert!(verifier_dans(&c, Some("accueil")).is_ok());
        let r = verifier_dans(&c, Some("Geary")).expect_err("autre fenêtre");
        assert!(
            r.message
                .contains("« Logiciel métier V2 — Accueil » ≠ « Geary »"),
            "{}",
            r.message
        );
    }

    #[tokio::test]
    async fn frappe_seulement_dans_la_fenetre_de_travail() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let g = GardesFichiers::nouveau(d.clone());
        // Pas de fenêtre de travail : la fenêtre active le devient.
        assert!(g
            .controler(
                &req("claude", taper(), None, None),
                Some(&fenetre(0x10, "Témoin 95"))
            ).await
            .is_ok());
        let t = fenetre_travail(&d).expect("notée");
        assert_eq!(
            (t.wid, t.nom.as_str(), t.par.as_str()),
            (0x10, "Témoin 95", "taper")
        );
        // La fenêtre active a changé : refus, rien n'est tapé.
        let r = g
            .controler(
                &req("claude", taper(), None, None),
                Some(&fenetre(0x20, "Autre")),
            ).await
            .expect_err("autre fenêtre");
        assert_eq!(r.code, Code::Usage);
        assert!(
            r.message
                .contains("n'est pas la fenêtre de travail « Témoin 95 »"),
            "{}",
            r.message
        );
        let touche = Geste::Touche {
            combos: vec!["Return".into()],
        };
        assert!(g
            .controler(
                &req("claude", touche, None, None),
                Some(&fenetre(0x20, "Autre"))
            ).await
            .is_err());
        // `--dans` vise explicitement une fenêtre : la règle de la fenêtre de travail ne s'applique pas.
        assert!(g
            .controler(
                &req("claude", taper(), None, Some("Autre")),
                Some(&fenetre(0x20, "Autre"))
            ).await
            .is_ok());
        // Un clic PARTI dans une fenêtre la rend fenêtre de travail (le contrôle d'avant le geste ne note rien).
        assert!(g
            .controler(
                &req("claude", clic(), None, None),
                Some(&fenetre(0x20, "Autre"))
            ).await
            .is_ok());
        assert_eq!(fenetre_travail(&d).map(|t| t.wid), Some(0x10), "rien de noté avant l'envoi");
        g.apres_geste(&req("claude", clic(), None, None), &fenetre(0x20, "Autre"));
        assert_eq!(
            fenetre_travail(&d).map(|t| (t.wid, t.par)),
            Some((0x20, "clic".to_string()))
        );
        assert!(g
            .controler(
                &req("claude", taper(), None, None),
                Some(&fenetre(0x20, "Autre"))
            ).await
            .is_ok());
        // Expirée après 30 min : comme absente.
        let vieux = serde_json::json!({"wid": 0x30, "nom": "Vieille", "ts": 0.0, "par": "fenetre"});
        fs::write(d.chemin("fenetre_travail.json"), vieux.to_string()).expect("vieille");
        assert!(fenetre_travail(&d).is_none());
    }

    fn touche(combos: &[&str]) -> Geste {
        Geste::Touche {
            combos: combos.iter().map(|c| c.to_string()).collect(),
        }
    }

    /// La fenêtre active telle que la donne le modèle quand aucune fenêtre d'appli n'a le clavier : la pseudo-fenêtre
    /// de gnome-shell (wid 0), comme quand un menu de la barre est ouvert.
    fn active_shell() -> Candidat {
        let mut c = fenetre(SHELL, TITRE_SHELL);
        c.role = "fenêtre".into();
        c.app = Some("gnome-shell".into());
        c
    }

    /// Défaut 2 de l'écran réel (12/11, 20 h 36) rejoué : `cliquer 1159 1406` (dans le dock, sans `--zone`) refusé
    /// par la zone APRÈS que la garde eut noté « Desktop Icons 1 » ; puis le clic visé sur l'horloge (e101073) ne notait
    /// rien ; puis `touche Escape`, le menu ouvert, était refusé (« la fenêtre active "barre du haut, dock,
    /// notifications" n'est pas la fenêtre de travail "Desktop Icons 1" »).
    #[tokio::test]
    async fn clic_vise_dans_la_barre_puis_echap_permis() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let g = GardesFichiers::nouveau(d.clone());
        noter_fenetre_travail(&d, 0x24, "Calculatrice", "clic");
        // Le point dans le dock : le modèle y voit la fenêtre de bureau de DING (elle couvre tout l'écran).
        let mut bureau = fenetre(0x50, "Desktop Icons 1");
        bureau.role = "point".into();
        let dans_le_dock = req("claude", clic(), Some(ecran_commun::Cible::Point { x: 1159, y: 1406 }), None);
        assert!(g.controler(&dans_le_dock, Some(&bureau)).await.is_ok());
        // … refusé ensuite par le barreau (zone) : rien n'est parti, `apres_geste` n'est pas appelé.
        assert_eq!(
            fenetre_travail(&d).map(|t| (t.wid, t.nom)),
            Some((0x24, "Calculatrice".to_string())),
            "un clic seulement contrôlé ne déplace pas la fenêtre de travail"
        );
        // Le clic visé sur l'horloge (eN lu dans `regard --zone barre`), parti : gnome-shell devient la fenêtre de
        // travail.
        let mut horloge = fenetre(SHELL, TITRE_SHELL);
        horloge.role = "bouton".into();
        horloge.nom = "3 déc. 22:10".into();
        horloge.source = Some(ecran_commun::Barreau::P2Atspi);
        let clic_horloge = req("claude", clic(), Some(ecran_commun::Cible::Ref { id: "e101073".into() }), None);
        assert!(g.controler(&clic_horloge, Some(&horloge)).await.is_ok());
        g.apres_geste(&clic_horloge, &horloge);
        let t = fenetre_travail(&d).expect("notée");
        assert_eq!((t.wid, t.nom.as_str(), t.par.as_str()), (SHELL, TITRE_SHELL, "clic"));
        // Le menu tient le clavier (aucune fenêtre d'appli active) : Échap le referme, permis (aussi répétée).
        for k in [&["Escape"][..], &["Echap"], &["Escape", "Escape"]] {
            assert!(
                g.controler(&req("claude", touche(k), None, None), Some(&active_shell())).await.is_ok(),
                "{k:?}"
            );
        }
        // Jamais un texte, une lettre, un raccourci ni une touche qui ACTIONNE ou parcourt un menu du shell.
        let r = g
            .controler(&req("claude", taper(), None, None), Some(&active_shell()))
            .await
            .expect_err("texte");
        assert_eq!(r.code, Code::Usage);
        assert!(r.message.contains("aucun texte n'y est tapé"), "{}", r.message);
        for k in [
            "a", "ctrl+q", "space", "alt+F4", "super", "Return", "KP_Enter", "Tab", "shift+Tab", "Up", "Down", "Left",
            "Right", "Home", "End", "Page_Up", "Page_Down", "shift+Escape",
        ] {
            let r = g
                .controler(&req("claude", touche(&["Escape", k]), None, None), Some(&active_shell()))
                .await
                .expect_err(k);
            assert_eq!(r.code, Code::Usage, "{k}");
            assert!(r.message.contains("seule Échap (Escape) y va"), "{k} : {}", r.message);
        }
        // Le menu refermé, la calculatrice reprend le clavier : la fenêtre de travail (le shell) n'est plus l'active.
        let r = g
            .controler(&req("claude", touche(&["Escape"]), None, None), Some(&fenetre(0x24, "Calculatrice")))
            .await
            .expect_err("plus le shell");
        assert!(r.message.contains(&format!("n'est pas la fenêtre de travail « {TITRE_SHELL} »")), "{}", r.message);
        assert!(r.suite.as_deref().unwrap_or("").contains("refermé"), "{:?}", r.suite);
    }

    /// Relecture adverse du 03/12 : un clic DROIT visé exprès sur une icône du dock (permis : un élément du shell) ouvre
    /// le menu de l'appli, dont la dernière entrée est « Quitter N fenêtres » (`closeAllWindows()`, extension
    /// ubuntu-dock, `appIcons.js`) ; le Chrome de l'agent et celui de l'utilisateur partagent l'icône. `touche Up Return` la
    /// choisirait et fermerait les fenêtres de l'utilisateur : seule Échap part vers le shell. Même chose pour le menu système
    /// (Éteindre, Wi-Fi, mode avion, curseur du volume).
    #[tokio::test]
    async fn clic_droit_dans_le_dock_puis_navigation_refusee() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let g = GardesFichiers::nouveau(d.clone());
        let mut icone = fenetre(SHELL, TITRE_SHELL);
        icone.role = "bouton".into();
        icone.nom = "Google Chrome".into();
        icone.source = Some(ecran_commun::Barreau::P2Atspi);
        let clic_droit = req(
            "claude",
            Geste::Cliquer {
                bouton: ecran_commun::Bouton::Droit,
                nombre: 1,
            },
            Some(ecran_commun::Cible::Ref { id: "e2040".into() }),
            None,
        );
        assert!(g.controler(&clic_droit, Some(&icone)).await.is_ok(), "le clic visé reste permis");
        g.apres_geste(&clic_droit, &icone);
        assert_eq!(fenetre_travail(&d).map(|t| t.wid), Some(SHELL));
        for k in [&["Up", "Return"][..], &["Down", "Return"], &["Return"], &["KP_Enter"], &["Tab", "Return"], &["Right"]]
        {
            let r = g
                .controler(&req("claude", touche(k), None, None), Some(&active_shell()))
                .await
                .expect_err("navigation du menu du dock");
            assert_eq!(r.code, Code::Usage, "{k:?}");
            assert!(r.message.contains("seule Échap (Escape) y va"), "{k:?} : {}", r.message);
            assert!(r.suite.as_deref().unwrap_or("").contains("validation"), "{k:?} : {:?}", r.suite);
        }
        assert!(g
            .controler(&req("claude", touche(&["Escape"]), None, None), Some(&active_shell()))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn clavier_au_shell_sans_clic_vise_refuse() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let g = GardesFichiers::nouveau(d.clone());
        // Sans fenêtre de travail : le shell ne le devient PAS de lui-même (une appli, si).
        let r = g
            .controler(&req("claude", touche(&["Escape"]), None, None), Some(&active_shell()))
            .await
            .expect_err("pas de clic visé");
        assert_eq!(r.code, Code::Usage);
        assert!(r.message.contains("aucune fenêtre d'appli n'a le clavier"), "{}", r.message);
        assert!(r.suite.as_deref().unwrap_or("").contains("--zone barre|dock"), "{:?}", r.suite);
        assert!(fenetre_travail(&d).is_none(), "le shell n'est jamais noté par une frappe");
        // Une autre fenêtre de travail : refus, qui la nomme.
        noter_fenetre_travail(&d, 0x50, "Desktop Icons 1", "clic");
        let r = g
            .controler(&req("claude", touche(&["Escape"]), None, None), Some(&active_shell()))
            .await
            .expect_err("autre fenêtre de travail");
        assert!(r.message.contains("« Desktop Icons 1 » (dernier clic)"), "{}", r.message);
        // Un point visé exprès (`X Y --zone barre`, lecture du shell suspendue) : même quand le modèle croit une
        // fenêtre sous le point, c'est le shell qui devient la fenêtre de travail.
        let mut sous_le_point = fenetre(0x50, "Desktop Icons 1");
        sous_le_point.role = "point".into();
        let mut vise = req("claude", clic(), Some(ecran_commun::Cible::Point { x: 2300, y: 16 }), None);
        vise.options.zone = Some(ecran_commun::ZoneEcran::Barre);
        g.apres_geste(&vise, &sous_le_point);
        assert_eq!(fenetre_travail(&d).map(|t| t.wid), Some(SHELL));
        assert!(g
            .controler(&req("claude", touche(&["Escape"]), None, None), Some(&active_shell()))
            .await
            .is_ok());
        // Le même point SANS --zone (il aurait été refusé avant envoi) : jamais le shell.
        let sans_zone = req("claude", clic(), Some(ecran_commun::Cible::Point { x: 600, y: 600 }), None);
        g.apres_geste(&sans_zone, &sous_le_point);
        assert_eq!(fenetre_travail(&d).map(|t| t.wid), Some(0x50));
    }

    #[tokio::test]
    async fn fenetre_de_l_utilisateur_refusee_pour_tous_les_gestes() {
        let (_t, d) = bac();
        reserver(&d, "claude", Duration::from_secs(1));
        let g = GardesFichiers::nouveau(d.clone());
        let vscode = fenetre(0x40, "main.rs — projet — Visual Studio Code");
        for geste in [clic(), taper(), Geste::Cocher, Geste::Montrer] {
            let r = g
                .controler(&req("claude", geste.clone(), None, None), Some(&vscode)).await
                .expect_err("L'utilisateur");
            assert_eq!(r.code, Code::Usage, "{geste:?}");
            assert!(r.message.contains("fenêtre de l'utilisateur"), "{}", r.message);
        }
        assert!(
            fenetre_travail(&d).is_none(),
            "un refus ne note pas la fenêtre"
        );
    }

    #[test]
    fn souris_bougee_par_l_utilisateur_pose_le_stop() {
        let (_t, d) = bac();
        assert!(
            controler_souris(&d, (500, 500)).is_ok(),
            "sans `souris`, rien à comparer"
        );
        fs::write(d.chemin("souris"), "100 100").expect("souris");
        assert!(controler_souris(&d, (130, 70)).is_ok(), "moins de 40 px");
        // Un geste en cours (occupe valide) : le pointeur est à lui.
        fs::write(d.chemin("occupe"), format!("{}", std::process::id())).expect("occupe");
        assert!(controler_souris(&d, (900, 900)).is_ok());
        fs::remove_file(d.chemin("occupe")).expect("rm occupe");
        let r = controler_souris(&d, (900, 100)).expect_err("bougée");
        assert_eq!(r.code, Code::Stop);
        let stop = fs::read_to_string(d.chemin("stop")).expect("stop écrit");
        assert!(
            stop.starts_with("[ecran] souris bougée par l'utilisateur (100,100 → 900,100) à "),
            "{stop}"
        );
        // Sous STOP, le contrôle ne réécrit rien (le STOP refusera de toute façon).
        assert!(controler_souris(&d, (1, 1)).is_ok());
    }

    #[test]
    fn actif_rafraichi_seulement_pour_le_detenteur() {
        let (_t, d) = bac();
        reserver(&d, "codex", Duration::from_secs(600));
        rafraichir_actif(&d, "claude");
        assert!(
            lire(&d).reservation.expect("codex").inactif_s >= 590.0,
            "un observateur ne prolonge pas"
        );
        rafraichir_actif(&d, "codex");
        assert!(lire(&d).reservation.expect("codex").inactif_s < 5.0);
    }

    #[test]
    fn utilisateur_jamais_prevenu_depuis_un_essai_et_sans_donnee_d_ecran() {
        let (_t, d) = bac();
        let f = Utilisateur::nouveau(d);
        assert!(f.decider().expect_err("essai").contains("essai"));
        let r = req(
            "claude",
            clic(),
            Some(ecran_commun::Cible::Texte {
                motif: "DUPONT Jean".into(),
                n: None,
                zone: None,
            }),
            None,
        );
        let m = message_utilisateur(
            &r,
            "cliquer « DUPONT Jean » (e12) introuvable dans « Accueil — client »",
        );
        assert_eq!(m, "pilote-écran : « claude » est bloqué (cliquer : cible introuvable). Regarde l'écran quand tu peux.");
        assert!(!m.contains("DUPONT") && !m.contains("Accueil"));
    }
}
