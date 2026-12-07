//! La vigie : « si l'utilisateur bouge la souris, tout s'arrête ».
//!
//! Deux capteurs, qui écrivent le même fichier `stop` (une ligne signée, jamais écrasée) :
//!
//! - **evdev** ([`SourceEvdev`]) : les périphériques PHYSIQUES (`/dev/input/by-id/*-event-*`), lus sans capture
//!   exclusive (l'utilisateur garde la main), relus toutes les 5 s (souris sans fil rebranchée). Un clic ou un cran de
//!   molette de l'utilisateur → STOP toujours ; un mouvement de sa souris → STOP (tout mouvement pendant qu'un agent déplace
//!   le pointeur, au-delà de [`SEUIL`] sinon) ; une touche de son clavier → STOP seulement pendant une frappe
//!   d'agent (`en-cours` = `taper`/`touche`, pid vivant), sinon il ne pourrait plus écrire à l'agent. Les codes de
//!   touche ne sont JAMAIS écrits nulle part. Les gestes du pilote passent par XTest, dans le serveur X : ils ne
//!   produisent aucun événement evdev, donc jamais de STOP par ce capteur.
//! - **le pointeur X** ([`juger_pointeur`], repli sans evdev et second filet avec lui) : la position du pointeur
//!   qui s'écarte de plus de [`SEUIL`] px, sur un axe, de la dernière position posée par le pilote (`souris`), hors
//!   geste en cours (`occupe`). C'est aussi ce qui trahit une injection d'un AUTRE programme (xdotool).
//!
//! Les périphériques ne sont ouverts que pendant qu'un agent tient l'écran (vigie armée) : hors réservation, le
//! service ne lit ni le clavier ni la souris. En essai (banc), evdev n'est jamais ouvert ; une doublure
//! ([`SourceInjectee`], fichier `vigie-injection` du dossier d'état du banc) permet d'éprouver la chaîne entière.
//!
//! Même contrat que `pilote-ecran/vigie.py` et `cadre.py` (cartes 03 § 3.2-3.3, leçons L014-L022).

use std::collections::HashMap;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::agir::gardes::{self, Dossiers};

pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;
/// Boutons (`BTN_MISC` … : souris 0x110-0x117, manettes…) : tout le reste d'`EV_KEY` est une touche de clavier.
pub const BTN_MIN: u16 = 0x100;
pub const BTN_MAX: u16 = 0x2ff;

/// Seuil de mouvement « humain » (`commun.SEUIL`) : pixels pour le pointeur X, pas du capteur pour evdev.
pub const SEUIL: i32 = gardes::SEUIL;
/// Un mouvement physique interrompu plus longtemps repart de zéro (une vibration ne s'additionne pas à la suivante).
const OUBLI_MOUVEMENT: Duration = Duration::from_millis(1500);
/// Les périphériques sont relus à cette période (branchement à chaud).
const RELECTURE: Duration = Duration::from_secs(5);

/// Un événement d'entrée physique : type, code, valeur (les trois champs utiles d'`input_event`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evenement {
    pub genre: u16,
    pub code: u16,
    pub valeur: i32,
}

/// Le mouvement physique accumulé hors geste d'agent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cumul {
    x: i32,
    y: i32,
    dernier: Option<Instant>,
}

impl Cumul {
    pub fn oublier(&mut self) {
        *self = Cumul::default();
    }
}

/// La raison d'arrêt pour UN événement physique, ou rien. Fonction pure (hors l'accumulation du mouvement) :
/// - appui d'un bouton → toujours ; cran de molette → toujours ;
/// - appui d'une touche → seulement pendant une frappe d'agent (jamais la répétition ni le relâchement) ;
/// - mouvement → toujours pendant un déplacement d'agent ; sinon quand le cumul dépasse [`SEUIL`] sur un axe.
///
/// La raison ne nomme JAMAIS la touche ni le bouton.
pub fn motif_arret(
    e: Evenement,
    frappe_en_cours: bool,
    deplacement_en_cours: bool,
    cumul: &mut Cumul,
    maintenant: Instant,
) -> Option<&'static str> {
    match e.genre {
        EV_KEY if e.valeur == 1 => {
            if (BTN_MIN..=BTN_MAX).contains(&e.code) {
                Some("clic de l'utilisateur")
            } else if frappe_en_cours {
                Some("frappe de l'utilisateur pendant une frappe d'agent")
            } else {
                None
            }
        }
        EV_REL if e.valeur != 0 => match e.code {
            REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES => {
                Some("molette de l'utilisateur")
            }
            REL_X | REL_Y if deplacement_en_cours => {
                Some("mouvement de la souris de l'utilisateur pendant un déplacement d'agent")
            }
            REL_X | REL_Y => {
                if cumul
                    .dernier
                    .is_none_or(|d| maintenant.saturating_duration_since(d) > OUBLI_MOUVEMENT)
                {
                    cumul.x = 0;
                    cumul.y = 0;
                }
                cumul.dernier = Some(maintenant);
                if e.code == REL_X {
                    cumul.x = cumul.x.saturating_add(e.valeur);
                } else {
                    cumul.y = cumul.y.saturating_add(e.valeur);
                }
                if cumul.x.abs() > SEUIL || cumul.y.abs() > SEUIL {
                    Some("mouvement de la souris de l'utilisateur")
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// `en-cours` = « taper <pid> » ou « touche <pid> » posé pendant une frappe d'agent, pid vivant
/// (`vigie.py:frappe_agent_en_cours`).
pub fn frappe_agent_en_cours(d: &Dossiers) -> bool {
    let Ok(s) = std::fs::read_to_string(d.chemin("en-cours")) else {
        return false;
    };
    let mut mots = s.split_whitespace();
    let (Some(cmd), Some(pid)) = (mots.next(), mots.next()) else {
        return false;
    };
    matches!(cmd, "taper" | "touche") && pid.parse::<i64>().is_ok_and(gardes::pid_vivant)
}

/// Pose `stop` SEULEMENT s'il n'existe pas (la première raison n'est jamais écrasée, L022), d'un seul geste
/// ([`gardes::poser_stop`]). Rend vrai si c'est cet appel qui a posé l'arrêt — écrit, ou tenu EN MÉMOIRE quand le
/// dossier d'état n'accepte plus d'écriture (relecture du 12/11 : un clic de l'utilisateur n'arrêtait alors plus rien).
pub fn poser_stop(d: &Dossiers, raison: &str) -> bool {
    !matches!(gardes::poser_stop(d, raison), gardes::Pose::DejaLa)
}

/// `HH:MM:SS` locale (la forme des raisons d'arrêt de l'ancien outil).
pub fn heure() -> String {
    let h = gardes::horodatage_local(std::time::SystemTime::now());
    h.get(11..).unwrap_or(&h).to_string()
}

/// La dernière position laissée par le pilote (`souris` : « x y »).
pub fn souris_notee(d: &Dossiers) -> Option<(i32, i32)> {
    let s = std::fs::read_to_string(d.chemin("souris")).ok()?;
    let mut it = s.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Ce que le capteur « pointeur X » conclut d'un relevé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Rien à dire (immobile, ou le pilote déplace lui-même le pointeur).
    Calme,
    /// Pas de position de référence : la position courante le devient (à écrire dans `souris`).
    Noter((i32, i32)),
    /// L'utilisateur (ou un autre programme) a déplacé le pointeur : la raison à écrire dans `stop`.
    Arret(String),
}

/// Le capteur de repli (`cadre.py:surveiller`, points 4 et 5) : hors geste du pilote (`occupe`), le pointeur ne
/// doit pas s'écarter de plus de [`SEUIL`] px, sur un axe, de la position laissée par le pilote.
pub fn juger_pointeur(
    pointeur: (i32, i32),
    reference: Option<(i32, i32)>,
    deplacement_en_cours: bool,
    heure: &str,
) -> Verdict {
    if deplacement_en_cours {
        return Verdict::Calme;
    }
    let Some((sx, sy)) = reference else {
        return Verdict::Noter(pointeur);
    };
    let (x, y) = pointeur;
    if (x - sx).abs() > SEUIL || (y - sy).abs() > SEUIL {
        Verdict::Arret(format!(
            "[cadre] souris bougée par l'utilisateur ({sx},{sy} → {x},{y}) à {heure}"
        ))
    } else {
        Verdict::Calme
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les sources d'événements physiques : la vraie (evdev), la doublure d'essai, et rien.

/// D'où viennent les événements physiques. Le fil de la vigie ne connaît que ce trait : la vraie source (evdev) et
/// les doublures (essai, tests) passent par le même chemin de décision.
pub trait Source: Send {
    /// Attend au plus `attente` et rend les événements arrivés ; (r)ouvre ses périphériques au besoin.
    fn lire(&mut self, attente: Duration) -> Vec<Evenement>;
    /// Combien de périphériques sont lus en ce moment.
    fn peripheriques(&self) -> usize;
    /// Ferme tout (vigie désarmée : plus rien n'est lu).
    fn fermer(&mut self);
    /// Le nom affiché par `ecran etat`.
    fn nom(&self) -> &'static str;
}

/// Aucune source physique (banc : evdev n'y est jamais ouvert).
pub struct SourceAucune;

impl Source for SourceAucune {
    fn lire(&mut self, attente: Duration) -> Vec<Evenement> {
        std::thread::sleep(attente);
        vec![]
    }
    fn peripheriques(&self) -> usize {
        0
    }
    fn fermer(&mut self) {}
    fn nom(&self) -> &'static str {
        "aucune"
    }
}

/// Les périphériques physiques du poste, par evdev, sans capture exclusive.
pub struct SourceEvdev {
    ouverts: HashMap<PathBuf, evdev::Device>,
    /// Périphériques dont l'échec d'ouverture a déjà été écrit au journal (une ligne par armement, pas une toutes
    /// les 5 s).
    refuses: Vec<PathBuf>,
    relu: Option<Instant>,
    /// Chemins forcés (tests) ; sinon `/dev/input/by-id/*-event-*`.
    forces: Option<Vec<PathBuf>>,
    journal: fn(&str),
}

impl SourceEvdev {
    pub fn nouvelle(journal: fn(&str)) -> Self {
        SourceEvdev {
            ouverts: HashMap::new(),
            refuses: vec![],
            relu: None,
            forces: None,
            journal,
        }
    }

    /// Les périphériques à surveiller : les liens stables de `/dev/input/by-id` qui désignent un nœud `event`,
    /// dédoublonnés par chemin réel (un clavier expose plusieurs liens vers le même nœud).
    fn candidats(&self) -> Vec<PathBuf> {
        if let Some(f) = &self.forces {
            return f.clone();
        }
        candidats_dans(Path::new("/dev/input/by-id"))
    }

    fn relire(&mut self) {
        self.relu = Some(Instant::now());
        for p in self.candidats() {
            if self.ouverts.contains_key(&p) {
                continue;
            }
            match evdev::Device::open(&p) {
                Ok(d) => {
                    // Lecture non bloquante : c'est `poll` qui attend, sur tous les périphériques à la fois.
                    if let Err(e) = d.set_nonblocking(true) {
                        (self.journal)(&format!("[vigie] {} : non bloquant impossible ({e})", p.display()));
                        continue;
                    }
                    (self.journal)(&format!(
                        "[vigie] surveille {}",
                        d.name().unwrap_or("périphérique sans nom")
                    ));
                    self.refuses.retain(|r| r != &p);
                    self.ouverts.insert(p, d);
                }
                Err(e) => {
                    if !self.refuses.contains(&p) {
                        (self.journal)(&format!(
                            "[vigie] {} illisible : {e} (groupe `input` ? sans lui, seul le pointeur est surveillé)",
                            p.display()
                        ));
                        self.refuses.push(p);
                    }
                }
            }
        }
    }
}

/// Les nœuds `event` désignés par les liens `*-event-*` d'un dossier, dédoublonnés par chemin réel, triés.
pub fn candidats_dans(dossier: &Path) -> Vec<PathBuf> {
    let mut vus: Vec<PathBuf> = vec![];
    let Ok(liste) = std::fs::read_dir(dossier) else {
        return vus;
    };
    for entree in liste.flatten() {
        let nom = entree.file_name();
        if !nom.to_string_lossy().contains("-event-") {
            continue;
        }
        if let Ok(reel) = std::fs::canonicalize(entree.path()) {
            if !vus.contains(&reel) {
                vus.push(reel);
            }
        }
    }
    vus.sort();
    vus
}

impl Source for SourceEvdev {
    fn lire(&mut self, attente: Duration) -> Vec<Evenement> {
        if self.relu.is_none_or(|r| r.elapsed() >= RELECTURE) {
            self.relire();
        }
        if self.ouverts.is_empty() {
            std::thread::sleep(attente);
            return vec![];
        }
        let chemins: Vec<PathBuf> = self.ouverts.keys().cloned().collect();
        let mut pfds: Vec<libc::pollfd> = chemins
            .iter()
            .filter_map(|p| self.ouverts.get(p))
            .map(|d| libc::pollfd {
                fd: d.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let ms = attente.as_millis().clamp(1, 1000) as libc::c_int;
        // SAFETY : `pfds` est un tableau local valide pendant l'appel ; les descripteurs appartiennent à `ouverts`.
        let r = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };
        if r <= 0 {
            return vec![];
        }
        let mut evenements = vec![];
        for (p, pfd) in chemins.iter().zip(pfds.iter()) {
            if pfd.revents == 0 {
                continue;
            }
            let mut retirer = pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
            if let Some(d) = self.ouverts.get_mut(p) {
                match d.fetch_events() {
                    Ok(it) => evenements.extend(it.map(|e| Evenement {
                        genre: e.event_type().0,
                        code: e.code(),
                        valeur: e.value(),
                    })),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    // ENODEV : périphérique retiré (souris sans fil éteinte) — oublié, rouvert à la relecture.
                    Err(_) => retirer = true,
                }
            }
            if retirer {
                self.ouverts.remove(p);
                (self.journal)(&format!("[vigie] {} débranché", p.display()));
            }
        }
        evenements
    }

    fn peripheriques(&self) -> usize {
        self.ouverts.len()
    }

    fn fermer(&mut self) {
        self.ouverts.clear();
        self.refuses.clear();
        self.relu = None;
    }

    fn nom(&self) -> &'static str {
        "evdev"
    }
}

/// La doublure d'ESSAI : des événements écrits ligne par ligne (« type code valeur », entiers) dans un fichier du
/// dossier d'état du banc. Jamais construite sur le poste réel ([`choisir_source`]).
pub struct SourceInjectee {
    fichier: PathBuf,
    lu: u64,
}

impl SourceInjectee {
    pub fn nouvelle(fichier: PathBuf) -> Self {
        SourceInjectee { fichier, lu: 0 }
    }
}

/// Une ligne « type code valeur » (décimal, ou hexadécimal `0x…`) → un événement.
pub fn analyser_injection(ligne: &str) -> Option<Evenement> {
    let n = |s: &str| -> Option<i64> {
        match s.strip_prefix("0x") {
            Some(h) => i64::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        }
    };
    let mut it = ligne.split_whitespace();
    let (g, c, v) = (n(it.next()?)?, n(it.next()?)?, n(it.next()?)?);
    Some(Evenement {
        genre: u16::try_from(g).ok()?,
        code: u16::try_from(c).ok()?,
        valeur: i32::try_from(v).ok()?,
    })
}

impl Source for SourceInjectee {
    fn lire(&mut self, attente: Duration) -> Vec<Evenement> {
        use std::io::{Read, Seek, SeekFrom};
        let lire = |lu: &mut u64| -> Vec<Evenement> {
            let Ok(mut f) = std::fs::File::open(&self.fichier) else {
                *lu = 0;
                return vec![];
            };
            let taille = f.metadata().map(|m| m.len()).unwrap_or(0);
            if taille < *lu {
                *lu = 0; // fichier recréé
            }
            if taille == *lu || f.seek(SeekFrom::Start(*lu)).is_err() {
                return vec![];
            }
            let mut s = String::new();
            if f.take(1 << 16).read_to_string(&mut s).is_err() {
                return vec![];
            }
            // Seules les lignes complètes sont consommées (une écriture en cours attend le tour suivant).
            let complet = s.rfind('\n').map(|i| i + 1).unwrap_or(0);
            *lu += complet as u64;
            s[..complet].lines().filter_map(analyser_injection).collect()
        };
        let evs = lire(&mut self.lu);
        if evs.is_empty() {
            std::thread::sleep(attente.min(Duration::from_millis(50)));
        }
        evs
    }

    fn peripheriques(&self) -> usize {
        usize::from(self.fichier.exists())
    }

    fn fermer(&mut self) {
        // Ce qui a été écrit pendant que la vigie était désarmée ne compte pas (comme un geste hors réservation).
        self.lu = std::fs::metadata(&self.fichier).map(|m| m.len()).unwrap_or(0);
    }

    fn nom(&self) -> &'static str {
        "doublure d'essai"
    }
}

/// Le nom du fichier d'injection (dossier d'état d'un banc seulement).
pub const FICHIER_INJECTION: &str = "vigie-injection";

/// La source physique selon le milieu : evdev sur le poste réel ; en essai JAMAIS evdev (un banc ne lit pas les
/// périphériques de l'utilisateur) — la doublure d'injection, qui ne compte un périphérique que si son fichier existe.
pub fn choisir_source(essai: bool, d: &Dossiers, journal: fn(&str)) -> Box<dyn Source> {
    if essai {
        Box::new(SourceInjectee::nouvelle(d.chemin(FICHIER_INJECTION)))
    } else {
        Box::new(SourceEvdev::nouvelle(journal))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le fil de la vigie.

/// Ce que le reste du service voit de la vigie physique.
#[derive(Clone)]
pub struct Vigie {
    /// Vrai tant qu'un agent tient l'écran et que le cadre est affiché : les périphériques ne sont lus qu'alors.
    arme: Arc<AtomicBool>,
    /// Vrai une fois que le FIL a pris l'armement en compte (il dort jusqu'à 50 ms quand il est désarmé) : c'est
    /// seulement alors qu'un geste physique de l'utilisateur est jugé. `ecran reprendre` attend cet état-là.
    juge: Arc<AtomicBool>,
    peripheriques: Arc<AtomicUsize>,
    /// Battement du fil (millisecondes depuis son démarrage) : un fil mort ne bat plus.
    battement: Arc<AtomicUsize>,
    depart: Instant,
    source: &'static str,
}

impl Vigie {
    pub fn armer(&self, arme: bool) {
        self.arme.store(arme, Ordering::SeqCst);
    }

    /// La vigie juge-t-elle pour de bon ? Armée ET prise en compte par son fil. Un fil mort ne retient pas le
    /// garde-fou (le capteur du pointeur reste) : l'armement demandé suffit alors.
    pub fn juge(&self) -> bool {
        self.arme.load(Ordering::SeqCst) && (self.juge.load(Ordering::SeqCst) || !self.vivante())
    }

    pub fn peripheriques(&self) -> usize {
        self.peripheriques.load(Ordering::SeqCst)
    }

    /// Le fil a-t-il battu depuis moins de 3 s ?
    pub fn vivante(&self) -> bool {
        let dernier = self.battement.load(Ordering::SeqCst) as u128;
        self.depart.elapsed().as_millis().saturating_sub(dernier) < 3000
    }

    pub fn source(&self) -> &'static str {
        self.source
    }
}

/// Traite un lot d'événements : au premier motif d'arrêt, `stop` est posé (s'il ne l'est pas déjà). Rend la raison
/// écrite. `en-cours` et `occupe` ne sont relus qu'au besoin, une fois par lot.
pub fn traiter(d: &Dossiers, evenements: &[Evenement], cumul: &mut Cumul) -> Option<String> {
    let (mut frappe, mut deplacement): (Option<bool>, Option<bool>) = (None, None);
    let maintenant = Instant::now();
    for e in evenements {
        let f = if e.genre == EV_KEY {
            *frappe.get_or_insert_with(|| frappe_agent_en_cours(d))
        } else {
            false
        };
        let dep = if e.genre == EV_REL && matches!(e.code, REL_X | REL_Y) {
            *deplacement.get_or_insert_with(|| gardes::occupe_valide(d))
        } else {
            false
        };
        if let Some(motif) = motif_arret(*e, f, dep, cumul, maintenant) {
            cumul.oublier();
            let raison = format!("[vigie] {motif} à {}", heure());
            return match gardes::poser_stop(d, &raison) {
                gardes::Pose::Ecrit => Some(raison),
                gardes::Pose::EnMemoire => Some(format!(
                    "{raison} — ARRÊT NON ÉCRIT (dossier d'état non inscriptible) : tenu en mémoire par le service"
                )),
                gardes::Pose::DejaLa => None,
            };
        }
    }
    None
}

/// Lance le fil de la vigie physique. Désarmée, elle ferme ses périphériques et dort ; armée, elle lit et juge.
pub fn lancer(d: Dossiers, mut source: Box<dyn Source>, journal: fn(&str)) -> Vigie {
    let v = Vigie {
        arme: Arc::new(AtomicBool::new(false)),
        juge: Arc::new(AtomicBool::new(false)),
        peripheriques: Arc::new(AtomicUsize::new(0)),
        battement: Arc::new(AtomicUsize::new(0)),
        depart: Instant::now(),
        source: source.nom(),
    };
    let fil = v.clone();
    let r = std::thread::Builder::new()
        .name("vigie".into())
        .spawn(move || {
            let mut cumul = Cumul::default();
            let mut armee = false;
            loop {
                fil.battement
                    .store(fil.depart.elapsed().as_millis() as usize, Ordering::SeqCst);
                if !fil.arme.load(Ordering::SeqCst) {
                    fil.juge.store(false, Ordering::SeqCst);
                    if armee {
                        armee = false;
                        source.fermer();
                        cumul.oublier();
                        fil.peripheriques.store(0, Ordering::SeqCst);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if !armee {
                    armee = true;
                    // Ce qui précède l'armement ne compte pas.
                    source.fermer();
                    cumul.oublier();
                }
                // À partir d'ici, tout événement physique est lu et jugé.
                fil.juge.store(true, Ordering::SeqCst);
                let evenements = source.lire(Duration::from_millis(200));
                fil.peripheriques
                    .store(source.peripheriques(), Ordering::SeqCst);
                // Sous STOP il n'y a plus rien à arrêter : on vide les files sans juger.
                if evenements.is_empty()
                    || gardes::lire_stop(&d.chemin("stop")).is_some()
                    || gardes::stop_en_memoire(&d).is_some()
                {
                    continue;
                }
                if let Some(raison) = traiter(&d, &evenements, &mut cumul) {
                    journal(&format!("ARRÊT : {raison}"));
                }
            }
        });
    if let Err(e) = r {
        journal(&format!("[vigie] fil impossible à lancer : {e}"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bac() -> (tempfile::TempDir, Dossiers) {
        let t = tempfile::tempdir().expect("dossier temporaire");
        let etat = t.path().join("etat");
        let reel = t.path().join("reel");
        std::fs::create_dir_all(&etat).expect("etat");
        std::fs::create_dir_all(&reel).expect("reel");
        (t, Dossiers { etat, reel })
    }

    fn ev(genre: u16, code: u16, valeur: i32) -> Evenement {
        Evenement {
            genre,
            code,
            valeur,
        }
    }

    fn motif(e: Evenement, frappe: bool, deplacement: bool) -> Option<&'static str> {
        motif_arret(e, frappe, deplacement, &mut Cumul::default(), Instant::now())
    }

    /// Les règles de `vigie.py:motif_arret`, à l'identique.
    #[test]
    fn clic_et_molette_arretent_toujours() {
        for bouton in [0x110, 0x111, 0x112, 0x100, 0x2ff] {
            assert_eq!(motif(ev(EV_KEY, bouton, 1), false, false), Some("clic de l'utilisateur"));
        }
        // Relâchement (0) et répétition (2) : jamais.
        assert_eq!(motif(ev(EV_KEY, 0x110, 0), false, false), None);
        assert_eq!(motif(ev(EV_KEY, 0x110, 2), true, true), None);
        for molette in [REL_WHEEL, REL_HWHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES] {
            assert_eq!(motif(ev(EV_REL, molette, -1), false, false), Some("molette de l'utilisateur"));
            assert_eq!(motif(ev(EV_REL, molette, 0), false, false), None);
        }
    }

    #[test]
    fn le_clavier_de_l_utilisateur_n_arrete_que_pendant_une_frappe_d_agent() {
        // KEY_A = 30 : hors frappe d'agent, l'utilisateur écrit librement (à Claude, dans VS Code).
        assert_eq!(motif(ev(EV_KEY, 30, 1), false, false), None);
        assert_eq!(
            motif(ev(EV_KEY, 30, 1), true, false),
            Some("frappe de l'utilisateur pendant une frappe d'agent")
        );
        // La répétition d'une touche tenue et son relâchement ne comptent pas.
        assert_eq!(motif(ev(EV_KEY, 30, 2), true, false), None);
        assert_eq!(motif(ev(EV_KEY, 30, 0), true, false), None);
    }

    #[test]
    fn mouvement_tout_de_suite_pendant_un_deplacement_d_agent_au_seuil_sinon() {
        assert_eq!(
            motif(ev(EV_REL, REL_X, 1), false, true),
            Some("mouvement de la souris de l'utilisateur pendant un déplacement d'agent")
        );
        // Hors déplacement : une vibration (quelques pas) ne fait rien ; au-delà du seuil sur un axe, arrêt.
        let mut c = Cumul::default();
        let t = Instant::now();
        for _ in 0..SEUIL {
            assert_eq!(motif_arret(ev(EV_REL, REL_Y, 1), false, false, &mut c, t), None);
        }
        assert_eq!(
            motif_arret(ev(EV_REL, REL_Y, 1), false, false, &mut c, t),
            Some("mouvement de la souris de l'utilisateur")
        );
        // Un aller-retour sous le seuil ne s'additionne pas ; une pause remet le cumul à zéro.
        let mut c = Cumul::default();
        for _ in 0..30 {
            assert_eq!(motif_arret(ev(EV_REL, REL_X, 1), false, false, &mut c, t), None);
            assert_eq!(motif_arret(ev(EV_REL, REL_X, -1), false, false, &mut c, t), None);
        }
        let mut c = Cumul::default();
        for _ in 0..30 {
            assert_eq!(motif_arret(ev(EV_REL, REL_X, 1), false, false, &mut c, t), None);
        }
        let plus_tard = t + OUBLI_MOUVEMENT + Duration::from_millis(10);
        for _ in 0..30 {
            assert_eq!(motif_arret(ev(EV_REL, REL_X, 1), false, false, &mut c, plus_tard), None);
        }
    }

    #[test]
    fn autres_evenements_sans_effet() {
        // EV_SYN, EV_MSC (codes de balayage), EV_ABS : jamais un arrêt.
        for genre in [0x00, 0x03, 0x04, 0x11] {
            assert_eq!(motif(ev(genre, 4, 458_756), true, true), None);
        }
    }

    #[test]
    fn stop_pose_une_seule_fois_et_jamais_ecrase() {
        let (_t, d) = bac();
        assert!(poser_stop(&d, "[vigie] clic de l'utilisateur à 10:00:00"));
        assert!(!poser_stop(&d, "[cadre] autre raison"), "déjà posé");
        assert_eq!(
            std::fs::read_to_string(d.chemin("stop")).expect("stop"),
            "[vigie] clic de l'utilisateur à 10:00:00"
        );
        // Aucun fichier temporaire ne reste.
        let restes: Vec<_> = std::fs::read_dir(&d.etat)
            .expect("etat")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(restes.is_empty(), "{restes:?}");
    }

    #[test]
    fn frappe_d_agent_reconnue_par_en_cours_et_un_pid_vivant() {
        let (_t, d) = bac();
        assert!(!frappe_agent_en_cours(&d));
        std::fs::write(d.chemin("en-cours"), format!("taper {}", std::process::id())).expect("en-cours");
        assert!(frappe_agent_en_cours(&d));
        std::fs::write(d.chemin("en-cours"), format!("touche {}", std::process::id())).expect("en-cours");
        assert!(frappe_agent_en_cours(&d));
        std::fs::write(d.chemin("en-cours"), "taper 999999999").expect("en-cours");
        assert!(!frappe_agent_en_cours(&d), "pid mort");
        std::fs::write(d.chemin("en-cours"), format!("cliquer {}", std::process::id())).expect("en-cours");
        assert!(!frappe_agent_en_cours(&d), "ni taper ni touche");
        std::fs::write(d.chemin("en-cours"), "taper").expect("en-cours");
        assert!(!frappe_agent_en_cours(&d), "illisible");
    }

    /// La chaîne de décision avec des événements injectés (la doublure du capteur evdev).
    #[test]
    fn evenements_injectes_posent_le_stop_signe_sans_jamais_nommer_la_touche() {
        let (_t, d) = bac();
        let mut c = Cumul::default();
        // L'utilisateur tape hors frappe d'agent : rien.
        assert_eq!(traiter(&d, &[ev(EV_KEY, 30, 1), ev(EV_KEY, 30, 0)], &mut c), None);
        assert!(!d.chemin("stop").exists());
        // Pendant une frappe d'agent : arrêt, et la raison ne contient ni le code ni le nom de la touche.
        std::fs::write(d.chemin("en-cours"), format!("taper {}", std::process::id())).expect("en-cours");
        let r = traiter(&d, &[ev(0x04, 4, 458_756), ev(EV_KEY, 30, 1)], &mut c).expect("arrêt");
        assert!(r.starts_with("[vigie] frappe de l'utilisateur pendant une frappe d'agent à "), "{r}");
        let ecrit = std::fs::read_to_string(d.chemin("stop")).expect("stop");
        assert_eq!(ecrit, r);
        assert_eq!(
            ecrit.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':'),
            "[vigie] frappe de l'utilisateur pendant une frappe d'agent à ",
            "seulement le motif et l'heure, jamais la touche"
        );
        // Un second motif ne réécrit rien.
        assert_eq!(traiter(&d, &[ev(EV_KEY, 0x110, 1)], &mut c), None);
        assert_eq!(std::fs::read_to_string(d.chemin("stop")).expect("stop"), r);
    }

    #[test]
    fn mouvement_physique_juge_selon_occupe() {
        let (_t, d) = bac();
        let mut c = Cumul::default();
        // Hors geste d'agent : un petit mouvement ne fait rien.
        assert_eq!(traiter(&d, &[ev(EV_REL, REL_X, 3), ev(EV_REL, REL_Y, -2)], &mut c), None);
        // Un agent déplace le pointeur (`occupe` = notre pid, récent) : tout mouvement physique arrête.
        std::fs::write(d.chemin("occupe"), std::process::id().to_string()).expect("occupe");
        let r = traiter(&d, &[ev(EV_REL, REL_X, 1)], &mut c).expect("arrêt");
        assert!(r.contains("pendant un déplacement d'agent"), "{r}");
    }

    #[test]
    fn pointeur_x_seuil_de_40_px_sur_un_axe() {
        let h = "12:00:00";
        assert_eq!(juger_pointeur((100, 100), Some((100, 100)), false, h), Verdict::Calme);
        assert_eq!(juger_pointeur((140, 60), Some((100, 100)), false, h), Verdict::Calme);
        assert_eq!(
            juger_pointeur((141, 100), Some((100, 100)), false, h),
            Verdict::Arret("[cadre] souris bougée par l'utilisateur (100,100 → 141,100) à 12:00:00".into())
        );
        assert!(matches!(
            juger_pointeur((100, 59), Some((100, 100)), false, h),
            Verdict::Arret(_)
        ));
        // Le pilote déplace lui-même le pointeur : jamais d'arrêt, quelle que soit la distance.
        assert_eq!(juger_pointeur((2000, 1000), Some((100, 100)), true, h), Verdict::Calme);
        // Pas de référence : la position courante le devient.
        assert_eq!(juger_pointeur((7, 8), None, false, h), Verdict::Noter((7, 8)));
    }

    #[test]
    fn injection_d_essai_lue_ligne_par_ligne() {
        assert_eq!(analyser_injection("1 272 1"), Some(ev(EV_KEY, 272, 1)));
        assert_eq!(analyser_injection("0x02 0x08 -1"), Some(ev(EV_REL, REL_WHEEL, -1)));
        assert_eq!(analyser_injection("1 272"), None);
        assert_eq!(analyser_injection("un deux trois"), None);
        assert_eq!(analyser_injection("70000 1 1"), None);
        let (_t, d) = bac();
        let f = d.chemin(FICHIER_INJECTION);
        let mut s = SourceInjectee::nouvelle(f.clone());
        assert_eq!(s.peripheriques(), 0);
        assert!(s.lire(Duration::from_millis(1)).is_empty());
        std::fs::write(&f, "1 272 1\n1 272 0\n2 8").expect("injection");
        assert_eq!(s.peripheriques(), 1);
        // La dernière ligne, incomplète, attend son saut de ligne.
        assert_eq!(
            s.lire(Duration::from_millis(1)),
            vec![ev(EV_KEY, 272, 1), ev(EV_KEY, 272, 0)]
        );
        assert!(s.lire(Duration::from_millis(1)).is_empty());
        std::fs::write(&f, "1 272 1\n1 272 0\n2 8 1\n").expect("injection");
        assert_eq!(s.lire(Duration::from_millis(1)), vec![ev(EV_REL, REL_WHEEL, 1)]);
        // Désarmée puis réarmée : ce qui a été écrit entre-temps ne compte pas.
        std::fs::write(&f, "1 272 1\n1 272 0\n2 8 1\n1 273 1\n").expect("injection");
        s.fermer();
        assert!(s.lire(Duration::from_millis(1)).is_empty());
    }

    #[test]
    fn en_essai_jamais_evdev() {
        let (_t, d) = bac();
        assert_eq!(choisir_source(true, &d, |_| {}).nom(), "doublure d'essai");
        assert_eq!(choisir_source(false, &d, |_| {}).nom(), "evdev");
    }

    #[test]
    fn peripheriques_dedoublonnes_par_chemin_reel() {
        let t = tempfile::tempdir().expect("tmp");
        let dev = t.path().join("dev");
        let par_id = t.path().join("by-id");
        std::fs::create_dir_all(&dev).expect("dev");
        std::fs::create_dir_all(&par_id).expect("by-id");
        for n in ["event2", "event3", "mouse0"] {
            std::fs::write(dev.join(n), "").expect("noeud");
        }
        let lier = |cible: &str, nom: &str| {
            std::os::unix::fs::symlink(dev.join(cible), par_id.join(nom)).expect("lien")
        };
        lier("event2", "usb-CLAVIER-event-kbd");
        lier("event2", "usb-CLAVIER-if01-event-kbd");
        lier("event3", "usb-SOURIS-event-mouse");
        lier("mouse0", "usb-SOURIS-mouse");
        let c = candidats_dans(&par_id);
        let noms: Vec<String> = c
            .iter()
            .map(|p| p.file_name().expect("nom").to_string_lossy().to_string())
            .collect();
        assert_eq!(noms, vec!["event2", "event3"]);
        assert!(candidats_dans(&t.path().join("absent")).is_empty());
    }

    /// La vraie source, sans jamais toucher à /dev/input : des chemins forcés qui ne sont pas des périphériques
    /// (fichier ordinaire, chemin absent) sont refusés à l'ouverture, sans panique, et rien n'est lu.
    #[test]
    fn source_evdev_sans_peripherique_lisible() {
        let t = tempfile::tempdir().expect("tmp");
        let ordinaire = t.path().join("event-faux");
        std::fs::write(&ordinaire, b"pas un peripherique").expect("fichier");
        let mut s = SourceEvdev::nouvelle(|_| {});
        s.forces = Some(vec![ordinaire, t.path().join("absent")]);
        assert_eq!(s.nom(), "evdev");
        assert!(s.lire(Duration::from_millis(20)).is_empty());
        assert_eq!(s.peripheriques(), 0);
        assert_eq!(s.refuses.len(), 2, "les deux refus sont notés (et journalisés une seule fois)");
        s.relire();
        assert_eq!(s.refuses.len(), 2);
        s.fermer();
        assert!(s.refuses.is_empty());
        assert!(s.lire(Duration::from_millis(1)).is_empty());
    }

    /// Le fil : désarmé il ne lit rien ; armé il juge les événements d'une source (ici une doublure en mémoire).
    #[test]
    fn le_fil_ne_juge_que_arme() {
        struct Doublure(std::sync::mpsc::Receiver<Evenement>, Arc<AtomicUsize>);
        impl Source for Doublure {
            fn lire(&mut self, attente: Duration) -> Vec<Evenement> {
                self.1.fetch_add(1, Ordering::SeqCst);
                match self.0.recv_timeout(attente.min(Duration::from_millis(20))) {
                    Ok(e) => vec![e],
                    Err(_) => vec![],
                }
            }
            fn peripheriques(&self) -> usize {
                2
            }
            fn fermer(&mut self) {
                while self.0.try_recv().is_ok() {}
            }
            fn nom(&self) -> &'static str {
                "doublure"
            }
        }
        let (_t, d) = bac();
        let (tx, rx) = std::sync::mpsc::channel();
        let lectures = Arc::new(AtomicUsize::new(0));
        let v = lancer(d.clone(), Box::new(Doublure(rx, lectures.clone())), |_| {});
        // Désarmée : un clic de l'utilisateur hors réservation n'est même pas lu.
        tx.send(ev(EV_KEY, 0x110, 1)).expect("envoi");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(lectures.load(Ordering::SeqCst), 0, "rien n'est lu désarmé");
        assert!(!d.chemin("stop").exists());
        assert!(v.vivante());
        // Armée : le clic d'avant a été jeté ; un nouveau clic arrête.
        v.armer(true);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!d.chemin("stop").exists(), "le clic d'avant l'armement ne compte pas");
        assert_eq!(v.peripheriques(), 2);
        tx.send(ev(EV_KEY, 0x110, 1)).expect("envoi");
        let fin = Instant::now() + Duration::from_secs(3);
        while !d.chemin("stop").exists() && Instant::now() < fin {
            std::thread::sleep(Duration::from_millis(10));
        }
        let s = std::fs::read_to_string(d.chemin("stop")).expect("stop posé par le fil");
        assert!(s.starts_with("[vigie] clic de l'utilisateur à "), "{s}");
        v.armer(false);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(v.peripheriques(), 0, "désarmée : plus aucun périphérique lu");
    }
}
