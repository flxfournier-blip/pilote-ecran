//! Les sources X11 de la veille, sur une connexion À PART (jamais celle du modèle ni celle des gestes) :
//! - `fenetre` : activée, ouverte, fermée, titre, géométrie (`veille.py:Fenetres`) ;
//! - `dessin` : X Damage, le moment où une fenêtre redessine une zone — « s'affiche », « redessine », « en continu
//!   N/s », « s'arrête » (`veille.py:AgregeDessin`, `Dessin`) ;
//! - `ecran` : calme / activité / vidéo, et FIGÉ quand plus rien ne change (`veille.py:MachineEcran`, `Ecran`).
//!
//! Rien n'est lu en pixels : des propriétés et des événements du serveur X. Ce que l'application déclare dans la
//! zone redessinée vient du modèle du service (en mémoire), sans un appel de plus à l'application.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use x11rb::connection::Connection;
use x11rb::properties::WmClass;
use x11rb::protocol::damage::{self, ConnectionExt as _, ReportLevel};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, MapState, Window,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::NONE;

use super::{couper, nettoyer, texte, Veille};

/// Secondes sans rien qui change à l'écran avant « figé » ; secondes entre deux rappels « toujours figé ».
pub const FIGE_APRES: f64 = 30.0;
pub const RAPPEL_FIGE: f64 = 300.0;
/// Un champ réécrit à l'identique, une zone redessinée à l'identique : une ligne toutes les 30 répétitions.
pub const REPETITIONS_RESUME: u32 = 30;
/// Part de l'écran (en %) sous laquelle un relevé ne compte pas comme un changement : un curseur de saisie qui
/// clignote ne doit pas empêcher « figé ». C'est le grain de l'ancienne mesure par capture 64 × 36 (une case sur
/// 2 304 = 0,043 %), perdu au passage à Damage (carte 03 § 2.6 : zéro événement `ecran` en 6 h 25).
pub const SEUIL_IMMOBILE: f64 = 0.04;
/// Plafond de sécurité : événements `dessin` publiés par seconde, toutes fenêtres confondues.
const MAX_DESSIN_PAR_S: u32 = 20;
const PERIODE_DESSIN: Duration = Duration::from_millis(250);
const PERIODE_ECRAN: Duration = Duration::from_secs(2);

/// Une boîte `(x1, y1, x2, y2)`.
pub type Boite = (i32, i32, i32, i32);

fn est_cadre(titre: &str) -> bool {
    titre.to_lowercase().contains("pilote l'écran")
}

// ---------------------------------------------------------------------------------------------------------------
// L'agrégat des redessins, par fenêtre.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Calme,
    Actif,
    Continu,
}

impl Phase {
    fn nom(self) -> &'static str {
        match self {
            Phase::Calme => "calme",
            Phase::Actif => "actif",
            Phase::Continu => "continu",
        }
    }
}

struct Trace {
    n: u32,
    bbox: Option<Boite>,
    dernier: Option<f64>,
    phase: Phase,
    depuis: f64,
    hist: Vec<(f64, u32)>,
    annonce: f64,
}

/// Ce qu'une période dit d'une fenêtre.
#[derive(Clone, Debug, PartialEq)]
pub enum Sortie {
    Debut { bbox: Boite, n: u32 },
    Zone { bbox: Boite, n: u32 },
    Continu { bbox: Boite, taux: u32 },
    Arret { etait: &'static str, duree: i64 },
}

/// Le bilan d'une période : les transitions, l'aire redessinée (une boîte par fenêtre), et ces boîtes.
#[derive(Debug, Default, PartialEq)]
pub struct Vidage {
    pub sorties: Vec<(Window, Sortie)>,
    pub aire: i64,
    pub boites: Vec<(Window, Boite)>,
}

/// Par fenêtre : redessins et union des zones sur une période (250 ms), et transitions
/// calme → actif (« s'affiche ») → continu (≥ CONTINU/s : vidéo, jeu) → arrêt (SILENCE s sans redessin).
#[derive(Default)]
pub struct AgregeDessin {
    f: BTreeMap<Window, Trace>,
}

impl AgregeDessin {
    const CONTINU: u32 = 10;
    const SILENCE: f64 = 2.0;
    const RAPPEL: f64 = 30.0;

    pub fn noter(&mut self, wid: Window, x: i32, y: i32, w: i32, h: i32, t: f64) {
        let f = self.f.entry(wid).or_insert(Trace {
            n: 0,
            bbox: None,
            dernier: None,
            phase: Phase::Calme,
            depuis: t,
            hist: vec![],
            annonce: 0.0,
        });
        f.n += 1;
        f.dernier = Some(t);
        f.bbox = Some(match f.bbox {
            None => (x, y, x + w, y + h),
            Some(b) => (b.0.min(x), b.1.min(y), b.2.max(x + w), b.3.max(y + h)),
        });
    }

    pub fn oublier(&mut self, wid: Window) {
        self.f.remove(&wid);
    }

    /// Clôt la période : transitions, aire, boîtes ; remet les compteurs de la période.
    pub fn vider(&mut self, t: f64) -> Vidage {
        let mut v = Vidage::default();
        for (&wid, f) in self.f.iter_mut() {
            let (n, bbox) = (f.n, f.bbox.take());
            f.n = 0;
            if let Some(b) = bbox {
                v.aire += (b.2 - b.0) as i64 * (b.3 - b.1) as i64;
                v.boites.push((wid, b));
            }
            f.hist.retain(|(tt, _)| t - tt <= 1.0);
            if n > 0 {
                f.hist.push((t, n));
            }
            let taux: u32 = f.hist.iter().map(|(_, nn)| nn).sum();
            match (n > 0, bbox) {
                (true, Some(bbox)) => {
                    if f.phase == Phase::Calme {
                        f.phase = Phase::Actif;
                        f.depuis = t;
                        f.annonce = t;
                        v.sorties.push((wid, Sortie::Debut { bbox, n }));
                    } else if f.phase == Phase::Actif && taux >= Self::CONTINU && t - f.depuis >= 1.0 {
                        f.phase = Phase::Continu;
                        f.annonce = t;
                        v.sorties.push((wid, Sortie::Continu { bbox, taux }));
                    } else if f.phase == Phase::Actif && taux < Self::CONTINU / 2 {
                        v.sorties.push((wid, Sortie::Zone { bbox, n }));
                    } else if f.phase == Phase::Continu && t - f.annonce >= Self::RAPPEL {
                        f.annonce = t;
                        v.sorties.push((wid, Sortie::Continu { bbox, taux }));
                    }
                }
                _ => {
                    if f.phase != Phase::Calme && f.dernier.map(|d| t - d >= Self::SILENCE).unwrap_or(false) {
                        let etait = f.phase.nom();
                        f.phase = Phase::Calme;
                        v.sorties.push((wid, Sortie::Arret { etait, duree: (t - f.depuis) as i64 }));
                    }
                }
            }
        }
        v
    }
}

// ---------------------------------------------------------------------------------------------------------------
// L'écran : bouge / figé.

/// Ce que la machine d'états dit d'un relevé.
#[derive(Clone, Debug, PartialEq)]
pub enum Constat {
    Etat(&'static str, f64),
    /// Immobile depuis N s ; `true` = suspect (un jeu ou une vidéo qui s'est arrêté), `false` = bureau au repos.
    Fige(i64, bool),
    Reprise(f64),
}

/// calme (< 1 %), activité (1-40 %), vidéo (> 40 %) ; changement d'état confirmé par deux relevés.
/// FIGÉ : rien n'a changé (au-dessus du seuil) depuis `fige_apres` s ; rappel toutes les [`RAPPEL_FIGE`] s.
pub struct MachineEcran {
    etat: Option<&'static str>,
    candidat: (Option<&'static str>, u32),
    dernier_changement: Option<f64>,
    fige_annonce: Option<f64>,
    /// « vidéo » juste avant l'immobilité = un jeu ou une vidéo qui s'est arrêté : suspect.
    dernier_actif: Option<&'static str>,
    fige_apres: f64,
}

fn arrondi(pct: f64) -> f64 {
    (pct * 10.0).round() / 10.0
}

impl MachineEcran {
    pub fn nouvelle(fige_apres: f64) -> Self {
        MachineEcran {
            etat: None,
            candidat: (None, 0),
            dernier_changement: None,
            fige_annonce: None,
            dernier_actif: None,
            fige_apres,
        }
    }

    /// Seuils avec hystérésis : on quitte « vidéo » sous 30 % (entrée > 40), « activité » sous 0,5 % (entrée ≥ 1).
    fn bande(&self, pct: f64) -> &'static str {
        if pct > 40.0 || (self.etat == Some("vidéo") && pct > 30.0) {
            "vidéo"
        } else if pct >= 1.0 || (self.etat == Some("activité") && pct >= 0.5) {
            "activité"
        } else {
            "calme"
        }
    }

    /// `indices_jeu` : ce que le bus sait par ailleurs (carte graphique chargée, audio en cours) ; avec la mémoire
    /// de l'état « vidéo » juste avant l'arrêt, ça distingue un écran FIGÉ d'un bureau simplement immobile.
    pub fn observer(&mut self, pct: f64, t: f64, indices_jeu: bool) -> Vec<Constat> {
        let mut evts = vec![];
        let bouge = pct > SEUIL_IMMOBILE;
        if bouge || self.dernier_changement.is_none() {
            self.dernier_changement = Some(t);
        }
        let b = self.bande(pct);
        if b != "calme" {
            self.dernier_actif = Some(b);
        }
        if Some(b) != self.etat {
            self.candidat = if self.candidat.0 == Some(b) {
                (Some(b), self.candidat.1 + 1)
            } else {
                (Some(b), 1)
            };
            if self.candidat.1 >= 2 || self.etat.is_none() {
                self.etat = Some(b);
                self.candidat = (None, 0);
                evts.push(Constat::Etat(b, arrondi(pct)));
            }
        } else {
            self.candidat = (None, 0);
        }
        let immobile = t - self.dernier_changement.unwrap_or(t);
        if bouge && self.fige_annonce.is_some() {
            self.fige_annonce = None;
            evts.push(Constat::Reprise(arrondi(pct)));
        } else if immobile >= self.fige_apres
            && self.fige_annonce.map(|a| t - a >= RAPPEL_FIGE).unwrap_or(true)
        {
            self.fige_annonce = Some(t);
            evts.push(Constat::Fige(
                immobile as i64,
                indices_jeu || self.dernier_actif == Some("vidéo"),
            ));
        }
        evts
    }
}

/// L'aire qui se VOIT d'une boîte redessinée (coordonnées écran) : bornée à l'écran, nulle si la fenêtre n'est pas
/// affichée ou si une fenêtre affichée au-dessus d'elle recouvre toute la boîte. `dessus` = les boîtes écran des
/// fenêtres affichées au-dessus.
pub fn aire_visible(b: Boite, ecran: (i32, i32), affichee: bool, dessus: &[Boite]) -> i64 {
    if !affichee {
        return 0;
    }
    let (x1, y1, x2, y2) = (b.0.max(0), b.1.max(0), b.2.min(ecran.0), b.3.min(ecran.1));
    if x2 <= x1 || y2 <= y1 {
        return 0;
    }
    if dessus.iter().any(|d| d.0 <= x1 && d.1 <= y1 && d.2 >= x2 && d.3 >= y2) {
        return 0;
    }
    (x2 - x1) as i64 * (y2 - y1) as i64
}

/// Part de l'écran redessinée : la plus grande période des `fenetre_s` dernières secondes (plafonnée à 100 %).
pub fn pct_recent(aires: &mut Vec<(f64, i64)>, t: f64, fenetre_s: f64, ecran: (i32, i32)) -> f64 {
    aires.retain(|(tt, _)| t - tt <= fenetre_s);
    let pire = aires.iter().map(|(_, a)| *a).max().unwrap_or(0);
    let surface = (ecran.0.max(1) as f64) * (ecran.1.max(1) as f64);
    (100.0 * pire as f64 / surface).min(100.0)
}

// ---------------------------------------------------------------------------------------------------------------
// Le fil X11.

struct Suivi {
    titre: String,
    classe: String,
    pid: Option<u32>,
    /// (x, y, l, h) écran de la fenêtre cliente.
    geo: Option<(i32, i32, i32, i32)>,
    damage: Option<damage::Damage>,
    creee: Instant,
    affichee: bool,
    /// Une géométrie qui change (déplacement à la souris) : la valeur d'avant, et l'instant du dernier changement ;
    /// l'événement part quand elle s'est posée.
    geo_avant: Option<((i32, i32, i32, i32), Instant)>,
    /// Dernière zone publiée (boîte écran, lignes) et nombre de répétitions à l'identique.
    signature: Option<(Boite, Vec<String>)>,
    repetitions: u32,
    /// Fenêtre sans arbre lisible : on ne lui redemande pas ses lignes avant une minute.
    sans_arbre: Option<Instant>,
}

struct Atomes {
    net_active: Atom,
    net_clients: Atom,
    net_stack: Atom,
    net_name: Atom,
    net_pid: Atom,
}

fn atome(conn: &RustConnection, nom: &[u8]) -> Result<Atom, Box<dyn std::error::Error>> {
    Ok(conn.intern_atom(false, nom)?.reply()?.atom)
}

fn prop_u32(conn: &RustConnection, w: Window, atom: Atom) -> Vec<u32> {
    conn.get_property(false, w, atom, AtomEnum::ANY, 0, u32::MAX)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|it| it.collect()))
        .unwrap_or_default()
}

fn prop_texte(conn: &RustConnection, w: Window, atom: Atom) -> Option<String> {
    let r = conn.get_property(false, w, atom, AtomEnum::ANY, 0, u32::MAX).ok()?.reply().ok()?;
    if r.format != 8 || r.value.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&r.value).to_string())
}

/// Attend qu'il y ait quelque chose à lire sur la connexion, au plus `ms` millisecondes.
fn attendre_lisible(fd: std::os::fd::RawFd, ms: i32) {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY : `p` est une structure locale, valide pendant tout l'appel ; un seul descripteur, délai borné.
    unsafe {
        libc::poll(&mut p, 1, ms);
    }
}

fn hex(wid: Window) -> String {
    format!("{wid:#x}")
}

/// Le fil X11 de la veille : ne rend jamais la main ; une erreur de connexion est publiée, puis on retente.
pub fn fil(v: Arc<Veille>) {
    let mut dite = String::new();
    let mut indisponible_dit = false;
    loop {
        if let Err(e) = boucle(&v) {
            let m = couper(&format!("fenêtres X11 : {e}"), 200);
            if m != dite {
                v.emettre("fenetre", "erreur", &m, json!({}));
                dite = m;
            }
            if !indisponible_dit {
                indisponible_dit = true;
                v.emettre(
                    "ecran",
                    "indisponible",
                    "activité visuelle inconnue : X Damage absent, captures désactivées",
                    json!({}),
                );
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn boucle(v: &Arc<Veille>) -> Result<(), Box<dyn std::error::Error>> {
    // DISPLAY fait foi (règle S1) : celui du milieu, jamais un « affichage vivant » cherché ailleurs.
    let display = v.lieu.display.clone().ok_or("pas de DISPLAY")?;
    let (conn, numero) = x11rb::connect(Some(&display))?;
    let ecran_x = conn.setup().roots.get(numero).ok_or("écran X11 absent")?;
    let racine = ecran_x.root;
    let ecran = (ecran_x.width_in_pixels as i32, ecran_x.height_in_pixels as i32);
    let at = Atomes {
        net_active: atome(&conn, b"_NET_ACTIVE_WINDOW")?,
        net_clients: atome(&conn, b"_NET_CLIENT_LIST")?,
        net_stack: atome(&conn, b"_NET_CLIENT_LIST_STACKING")?,
        net_name: atome(&conn, b"_NET_WM_NAME")?,
        net_pid: atome(&conn, b"_NET_WM_PID")?,
    };
    let damage_ok = conn.damage_query_version(1, 1).ok().and_then(|c| c.reply().ok()).is_some();
    conn.change_window_attributes(
        racine,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.flush()?;
    let fd = conn.stream().as_raw_fd();

    let infos = |w: Window| -> (String, String, Option<u32>) {
        let titre = prop_texte(&conn, w, at.net_name)
            .or_else(|| prop_texte(&conn, w, AtomEnum::WM_NAME.into()))
            .unwrap_or_default();
        let classe = WmClass::get(&conn, w)
            .ok()
            .and_then(|c| c.reply().ok())
            .flatten()
            .map(|c| {
                let cl = String::from_utf8_lossy(c.class()).to_string();
                if cl.is_empty() {
                    String::from_utf8_lossy(c.instance()).to_string()
                } else {
                    cl
                }
            })
            .unwrap_or_default();
        (nettoyer(&titre, 100), classe, prop_u32(&conn, w, at.net_pid).first().copied())
    };
    let geometrie = |w: Window| -> Option<(i32, i32, i32, i32)> {
        let g = conn.get_geometry(w).ok()?.reply().ok()?;
        let t = conn.translate_coordinates(w, racine, 0, 0).ok()?.reply().ok()?;
        Some((t.dst_x as i32, t.dst_y as i32, g.width as i32, g.height as i32))
    };
    let est_affichee = |w: Window| -> bool {
        conn.get_window_attributes(w)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|a| a.map_state == MapState::VIEWABLE)
            .unwrap_or(false)
    };
    let suivre = |w: Window| -> Suivi {
        let _ = conn.change_window_attributes(
            w,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        );
        let (titre, classe, pid) = infos(w);
        // Les rectangles nouveaux à chaque redessin (comme l'ancienne veille) ; le cadre du pilote n'est pas suivi.
        let damage = (damage_ok && !est_cadre(&titre))
            .then(|| {
                let id = conn.generate_id().ok()?;
                conn.damage_create(id, w, ReportLevel::DELTA_RECTANGLES).ok()?.check().ok()?;
                Some(id)
            })
            .flatten();
        Suivi {
            titre,
            classe,
            pid,
            geo: geometrie(w),
            damage,
            creee: Instant::now(),
            affichee: est_affichee(w),
            geo_avant: None,
            signature: None,
            repetitions: 0,
            sans_arbre: None,
        }
    };
    let qui = |s: &Suivi| -> String {
        format!("{} « {} »", if s.classe.is_empty() { "?" } else { &s.classe }, s.titre)
    };
    let annoncer_actif = |wid: Window, suivis: &HashMap<Window, Suivi>, initial: bool| {
        if wid == 0 {
            v.emettre("fenetre", "activee", "fenêtre active : aucune", json!({}));
            return;
        }
        let (titre, classe, pid) = match suivis.get(&wid) {
            Some(s) => (s.titre.clone(), s.classe.clone(), s.pid),
            None => infos(wid),
        };
        if est_cadre(&titre) {
            return;
        }
        v.emettre(
            "fenetre",
            "activee",
            &format!(
                "{}fenêtre active : {} « {titre} »",
                if initial { "au démarrage, " } else { "" },
                if classe.is_empty() { "?" } else { &classe }
            ),
            json!({"app": classe, "titre": titre, "pid": pid, "wid": hex(wid)}),
        );
    };

    let mut suivis: HashMap<Window, Suivi> = HashMap::new();
    for w in prop_u32(&conn, racine, at.net_clients) {
        let s = suivre(w);
        if !est_cadre(&s.titre) {
            // L'état instantané connaît les fenêtres déjà ouvertes, sans événement au journal.
            let mut e = serde_json::Map::new();
            for (k, val) in [
                ("src", json!("fenetre")),
                ("ev", json!("ouverte")),
                ("app", json!(s.classe)),
                ("titre", json!(s.titre)),
                ("pid", json!(s.pid)),
                ("wid", json!(hex(w))),
                ("msg", json!("")),
            ] {
                e.insert(k.into(), val);
            }
            v.bus.etat.lock().unwrap_or_else(|p| p.into_inner()).maj(&e);
        }
        suivis.insert(w, s);
    }
    let mut empilement: Vec<Window> = prop_u32(&conn, racine, at.net_stack);
    let mut actif = prop_u32(&conn, racine, at.net_active).first().copied().unwrap_or(0);
    annoncer_actif(actif, &suivis, true);
    conn.flush()?;
    if damage_ok {
        v.emettre(
            "dessin",
            "pret",
            "dessin : chaque fenêtre signale ses zones redessinées (X Damage) ; plus de capture périodique",
            json!({}),
        );
    } else {
        v.emettre(
            "ecran",
            "indisponible",
            "activité visuelle inconnue : X Damage absent, captures désactivées",
            json!({}),
        );
    }

    let origine = Instant::now();
    let horloge = || origine.elapsed().as_secs_f64();
    let mut agrege = AgregeDessin::default();
    let mut aires: Vec<(f64, i64)> = vec![];
    let mut machine = MachineEcran::nouvelle(v.reglages.fige_apres);
    let mut prochain_dessin = Instant::now() + PERIODE_DESSIN;
    let mut prochain_ecran = Instant::now() + PERIODE_ECRAN;
    let mut derniere_lecture: Option<Instant> = None;
    let mut plafond = (Instant::now(), 0u32);

    loop {
        attendre_lisible(fd, 100);
        let mut a_envoyer = false;
        while let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::DamageNotify(e) => {
                    // Le premier rapport d'une fenêtre couvre toute sa surface : ce n'est pas un redessin.
                    if let Some(s) = suivis.get(&e.drawable) {
                        if s.creee.elapsed() >= Duration::from_millis(500) {
                            agrege.noter(
                                e.drawable,
                                e.area.x as i32,
                                e.area.y as i32,
                                e.area.width as i32,
                                e.area.height as i32,
                                horloge(),
                            );
                        }
                    }
                    // Le bit de poids fort du niveau = « d'autres rectangles suivent » : on ne vide qu'au dernier.
                    if u8::from(e.level) & 0x80 == 0 {
                        let _ = conn.damage_subtract(e.damage, NONE, NONE);
                        a_envoyer = true;
                    }
                }
                Event::ConfigureNotify(e) => {
                    if let Some(s) = suivis.get_mut(&e.window) {
                        if let Some(g) = geometrie(e.window) {
                            match s.geo {
                                None => s.geo = Some(g),
                                // Le placement d'une fenêtre qui vient de naître (le gestionnaire la pose, lui
                                // ajoute sa barre de titre) n'est pas un déplacement.
                                Some(_) if s.creee.elapsed() < Duration::from_millis(1500) => s.geo = Some(g),
                                Some(avant) if avant != g => {
                                    let depart = s.geo_avant.map(|(a, _)| a).unwrap_or(avant);
                                    s.geo_avant = Some((depart, Instant::now()));
                                    s.geo = Some(g);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Event::MapNotify(e) => {
                    if let Some(s) = suivis.get_mut(&e.window) {
                        s.affichee = true;
                    }
                }
                Event::UnmapNotify(e) => {
                    if let Some(s) = suivis.get_mut(&e.window) {
                        s.affichee = false;
                    }
                }
                Event::PropertyNotify(e) if e.window == racine => {
                    if e.atom == at.net_active {
                        let a = prop_u32(&conn, racine, at.net_active).first().copied().unwrap_or(0);
                        if a != actif {
                            actif = a;
                            annoncer_actif(a, &suivis, false);
                        }
                    } else if e.atom == at.net_stack {
                        empilement = prop_u32(&conn, racine, at.net_stack);
                    } else if e.atom == at.net_clients {
                        let nouveaux: Vec<Window> = prop_u32(&conn, racine, at.net_clients);
                        for &w in &nouveaux {
                            if suivis.contains_key(&w) {
                                continue;
                            }
                            let s = suivre(w);
                            if !est_cadre(&s.titre) {
                                v.emettre(
                                    "fenetre",
                                    "ouverte",
                                    &format!("fenêtre ouverte : {}", qui(&s)),
                                    json!({"app": s.classe, "titre": s.titre, "pid": s.pid, "wid": hex(w)}),
                                );
                            }
                            suivis.insert(w, s);
                        }
                        let fermees: Vec<Window> =
                            suivis.keys().filter(|w| !nouveaux.contains(w)).copied().collect();
                        for w in fermees {
                            if let Some(s) = suivis.remove(&w) {
                                if let Some(d) = s.damage {
                                    let _ = conn.damage_destroy(d);
                                }
                                agrege.oublier(w);
                                if !est_cadre(&s.titre) {
                                    v.emettre(
                                        "fenetre",
                                        "fermee",
                                        &format!("fenêtre fermée : {}", qui(&s)),
                                        json!({"app": s.classe, "titre": s.titre, "wid": hex(w)}),
                                    );
                                }
                            }
                        }
                        conn.flush()?;
                    }
                }
                Event::PropertyNotify(e)
                    if (e.atom == at.net_name || e.atom == Atom::from(AtomEnum::WM_NAME))
                        && suivis.contains_key(&e.window) =>
                {
                    let (titre, classe, _) = infos(e.window);
                    if let Some(s) = suivis.get_mut(&e.window) {
                        if !titre.is_empty() && titre != s.titre && !est_cadre(&titre) {
                            s.titre = titre.clone();
                            if !classe.is_empty() {
                                s.classe = classe;
                            }
                            v.emettre(
                                "fenetre",
                                "titre",
                                &format!("titre : {}", qui(s)),
                                json!({"app": s.classe, "titre": titre, "wid": hex(e.window)}),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        // Les « zone vidée » doivent PARTIR tout de suite : x11rb garde les requêtes sans réponse dans son tampon, et
        // tant que le serveur n'a pas vidé la zone il n'annonce pas le redessin suivant (une vidéo passerait pour
        // quelques redessins par seconde).
        if a_envoyer {
            conn.flush()?;
        }
        let now = Instant::now();
        // Une fenêtre déplacée ou redimensionnée : un seul événement, quand elle s'est posée (300 ms sans bouger).
        for (&w, s) in suivis.iter_mut() {
            let Some((avant, quand)) = s.geo_avant else { continue };
            if now.duration_since(quand) < Duration::from_millis(300) {
                continue;
            }
            s.geo_avant = None;
            let Some(g) = s.geo else { continue };
            if g == avant || est_cadre(&s.titre) {
                continue;
            }
            let (taille, place) = ((g.2, g.3) != (avant.2, avant.3), (g.0, g.1) != (avant.0, avant.1));
            let quoi = match (place, taille) {
                (true, false) => "déplacée",
                (false, true) => "redimensionnée",
                _ => "déplacée et redimensionnée",
            };
            let mut msg = format!(
                "fenêtre {quoi} : {} — x {}→{}, y {}→{}, {}×{}",
                qui(s),
                avant.0,
                g.0,
                avant.1,
                g.1,
                g.2,
                g.3
            );
            if taille {
                msg.push_str(&format!(" (était {}×{})", avant.2, avant.3));
            }
            v.emettre(
                "fenetre",
                "geometrie",
                &msg,
                json!({"app": s.classe, "titre": s.titre, "wid": hex(w), "x": g.0, "y": g.1, "l": g.2, "h": g.3,
                       "avant": [avant.0, avant.1, avant.2, avant.3]}),
            );
        }
        if damage_ok && now >= prochain_dessin {
            prochain_dessin = now + PERIODE_DESSIN;
            let t = horloge();
            let vidage = agrege.vider(t);
            // L'aire qui compte pour « l'écran bouge » : ce qui se voit (fenêtre affichée, zone non recouverte).
            let mut aire = 0i64;
            for (w, b) in &vidage.boites {
                let Some(s) = suivis.get(w) else { continue };
                let Some((ox, oy, _, _)) = s.geo else { continue };
                let boite = (ox + b.0, oy + b.1, ox + b.2, oy + b.3);
                let dessus: Vec<Boite> = empilement
                    .iter()
                    .skip_while(|x| *x != w)
                    .skip(1)
                    .filter_map(|x| suivis.get(x))
                    .filter(|a| a.affichee)
                    .filter_map(|a| a.geo.map(|(x, y, l, h)| (x, y, x + l, y + h)))
                    .collect();
                aire += aire_visible(boite, ecran, s.affichee, &dessus);
            }
            aires.push((t, aire));
            for (w, sortie) in vidage.sorties {
                if plafond.0.elapsed() >= Duration::from_secs(1) {
                    plafond = (Instant::now(), 0);
                }
                plafond.1 += 1;
                if plafond.1 > MAX_DESSIN_PAR_S {
                    continue;
                }
                if let Some(s) = suivis.get_mut(&w) {
                    publier(v, w, s, sortie, &mut derniere_lecture);
                }
            }
        }
        if now >= prochain_ecran {
            prochain_ecran = now + PERIODE_ECRAN;
            // L'état « affichée » est tenu par MapNotify / UnmapNotify ; relu ici pour rattraper un oubli.
            for (&w, s) in suivis.iter_mut() {
                s.affichee = est_affichee(w);
            }
            if damage_ok {
                let pct = pct_recent(&mut aires, horloge(), 2.0, ecran);
                let indices = v.bus.etat.lock().unwrap_or_else(|p| p.into_inner()).indices_jeu();
                let titre = suivis.get(&actif).map(|s| s.titre.clone()).unwrap_or_default();
                for c in machine.observer(pct, crate::modele::maintenant(), indices) {
                    publier_ecran(v, c, &titre);
                }
            }
        }
    }
}

/// Publie un constat de la machine d'états. Les parts d'écran s'écrivent comme en Python (`0.0`, `55.0`).
fn publier_ecran(v: &Veille, c: Constat, titre: &str) {
    match c {
        Constat::Etat(etat, pct) => v.emettre(
            "ecran",
            "etat",
            &format!("écran : {etat} ({pct:?} % de la surface change)"),
            json!({"etat": etat, "pct": pct, "fenetre": titre}),
        ),
        Constat::Fige(depuis, true) => v.emettre(
            "ecran",
            "fige",
            &format!("écran : FIGÉ depuis {depuis} s (fenêtre active « {titre} »)"),
            json!({"depuis": depuis, "fenetre": titre, "suspect": true}),
        ),
        Constat::Fige(depuis, false) => v.emettre(
            "ecran",
            "fige",
            &format!("écran : immobile depuis {depuis} s, rien ne se passe (fenêtre active « {titre} »)"),
            json!({"depuis": depuis, "fenetre": titre, "suspect": false}),
        ),
        Constat::Reprise(pct) => v.emettre(
            "ecran",
            "reprise",
            &format!("écran : bouge à nouveau ({pct:?} %)"),
            json!({"pct": pct, "fenetre": titre}),
        ),
    };
}

/// Publie une transition de dessin d'une fenêtre (`veille.py:Dessin.publier`, application et titre remis à l'endroit).
fn publier(v: &Veille, wid: Window, s: &mut Suivi, sortie: Sortie, derniere_lecture: &mut Option<Instant>) {
    let qui = format!("{} « {} »", if s.classe.is_empty() { "?" } else { &s.classe }, s.titre);
    let (ox, oy) = s.geo.map(|g| (g.0, g.1)).unwrap_or((0, 0));
    let ecran = |b: Boite| -> (Boite, String) {
        let (l, h) = (b.2 - b.0, b.3 - b.1);
        let e = (ox + b.0, oy + b.1, ox + b.0 + l, oy + b.1 + h);
        (e, format!("zone {l}×{h} en ({},{})", e.0, e.1))
    };
    let liste = |b: Boite| json!([b.0, b.1, b.2, b.3]);
    match sortie {
        Sortie::Continu { bbox, taux } => {
            let (b, zone) = ecran(bbox);
            v.emettre(
                "dessin",
                "continu",
                &format!("en continu : {qui} — {taux} redessins/s, {zone}"),
                json!({"app": s.classe, "titre": s.titre, "wid": hex(wid), "taux": taux, "bbox": liste(b)}),
            );
        }
        Sortie::Arret { etait, duree } => {
            v.emettre(
                "dessin",
                "arret",
                &format!("s'arrête : {qui} après {duree} s ({etait})"),
                json!({"app": s.classe, "titre": s.titre, "wid": hex(wid), "duree": duree, "etait": etait}),
            );
        }
        Sortie::Debut { bbox, .. } | Sortie::Zone { bbox, .. } => {
            let est_zone = matches!(sortie, Sortie::Zone { .. });
            let (b, zone) = ecran(bbox);
            // Ce que l'application déclare dans la zone : au plus une lecture par seconde, et pas avant une minute
            // pour une fenêtre sans arbre.
            let mut lignes: Vec<String> = vec![];
            let attendre_arbre = s.sans_arbre.map(|t| t.elapsed() < Duration::from_secs(60)).unwrap_or(false);
            let trop_tot = derniere_lecture.map(|t| t.elapsed() < Duration::from_secs(1)).unwrap_or(false);
            if !attendre_arbre && !trop_tot {
                *derniere_lecture = Some(Instant::now());
                match texte::lignes_zone(&v.partage, wid, b) {
                    texte::Zone::Lignes(l) => lignes = l,
                    texte::Zone::SansArbre => s.sans_arbre = Some(Instant::now()),
                    // Modèle occupé, ou fenêtre pas encore lue : on redemandera au prochain redessin.
                    texte::Zone::PasEncore => *derniere_lecture = None,
                }
            }
            let signature = (b, lignes.clone());
            if est_zone && s.signature.as_ref() == Some(&signature) {
                s.repetitions += 1;
                if s.repetitions.is_multiple_of(REPETITIONS_RESUME) {
                    v.emettre(
                        "dessin",
                        "repete",
                        &format!("redessine la même zone ×{} : {qui} — {zone}", s.repetitions),
                        json!({"app": s.classe, "titre": s.titre, "wid": hex(wid), "repetitions": s.repetitions,
                               "bbox": liste(b)}),
                    );
                }
                return;
            }
            s.signature = Some(signature);
            s.repetitions = 0;
            let mut msg = format!("{}{qui} — {zone}", if est_zone { "redessine : " } else { "s'affiche : " });
            if !lignes.is_empty() {
                msg.push_str(&format!(" : {}", lignes.join(" | ")));
            }
            v.emettre(
                "dessin",
                if est_zone { "zone" } else { "debut" },
                &msg,
                json!({"app": s.classe, "titre": s.titre, "wid": hex(wid), "bbox": liste(b), "lignes": lignes}),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port de `test_veille.py:DessinTest.test_transitions_d_une_fenetre`.
    #[test]
    fn transitions_d_une_fenetre() {
        let mut a = AgregeDessin::default();
        a.noter(7, 10, 10, 100, 20, 0.1);
        a.noter(7, 50, 15, 100, 20, 0.2);
        let v = a.vider(0.25);
        assert_eq!(v.sorties, vec![(7, Sortie::Debut { bbox: (10, 10, 150, 35), n: 2 })]);
        assert_eq!(v.aire, 140 * 25);
        assert_eq!(v.boites, vec![(7, (10, 10, 150, 35))]);
        assert_eq!(a.vider(0.5), Vidage::default(), "rien redessiné : silence");
        a.noter(7, 0, 0, 10, 10, 0.6);
        let v = a.vider(0.75);
        assert_eq!(v.sorties, vec![(7, Sortie::Zone { bbox: (0, 0, 10, 10), n: 1 })], "lent : la zone est lisible");
        assert_eq!(v.aire, 100);
        assert_eq!(a.vider(2.0), Vidage::default());
        assert_eq!(a.vider(2.7).sorties, vec![(7, Sortie::Arret { etait: "actif", duree: 2 })]);
        assert_eq!(a.vider(3.0), Vidage::default());
    }

    /// Port de `test_veille.py:DessinTest.test_video_en_continu_puis_arret`.
    #[test]
    fn video_en_continu_puis_arret() {
        let mut a = AgregeDessin::default();
        let mut t = 0.0;
        let mut sorties = vec![];
        for pas in 0..12 {
            // 3 s à 16 redessins par 250 ms
            t = 0.25 * (pas + 1) as f64;
            for _ in 0..16 {
                a.noter(9, 0, 0, 1920, 1080, t - 0.01);
            }
            let v = a.vider(t);
            assert_eq!(v.aire, 1920 * 1080, "l'aire d'une période : la boîte, pas 16 fois la boîte");
            sorties.extend(v.sorties);
        }
        assert!(matches!(sorties[0].1, Sortie::Debut { .. }));
        let continus = sorties.iter().filter(|(_, s)| matches!(s, Sortie::Continu { .. })).count();
        assert_eq!(continus, 1, "annoncé une fois, rappel à 30 s");
        assert!(!sorties.iter().any(|(_, s)| matches!(s, Sortie::Zone { .. })));
        assert_eq!(a.vider(t + 2.5).sorties, vec![(9, Sortie::Arret { etait: "continu", duree: 5 })]);
    }

    /// Port de `test_veille.py:EcranTest.test_etats_confirmes_par_deux_releves_et_fige`.
    #[test]
    fn etats_confirmes_par_deux_releves_et_fige() {
        let mut m = MachineEcran::nouvelle(FIGE_APRES);
        let t = 1000.0;
        assert_eq!(m.observer(0.0, t, false), vec![Constat::Etat("calme", 0.0)]);
        assert_eq!(m.observer(60.0, t + 2.0, false), vec![], "1er relevé vidéo : candidat");
        assert_eq!(m.observer(55.0, t + 4.0, false), vec![Constat::Etat("vidéo", 55.0)], "confirmé");
        assert_eq!(m.observer(0.0, t + 6.0, false), vec![]);
        let mut evts = vec![];
        for i in 1..15 {
            let quand = t + 6.0 + 2.0 * i as f64;
            evts = m.observer(0.0, quand, false);
            if i == 1 {
                assert_eq!(evts, vec![Constat::Etat("calme", 0.0)]);
            } else if quand - (t + 4.0) >= FIGE_APRES {
                break;
            } else {
                assert_eq!(evts, vec![]);
            }
        }
        assert_eq!(evts, vec![Constat::Fige(30, true)], "« vidéo » juste avant : suspect");
        assert_eq!(m.observer(0.0, t + 40.0, false), vec![], "pas de rappel avant RAPPEL_FIGE");
        assert_eq!(m.observer(3.0, t + 42.0, false), vec![Constat::Reprise(3.0)]);
        assert_eq!(m.observer(3.0, t + 44.0, false), vec![Constat::Etat("activité", 3.0)]);
    }

    /// Port de `test_veille.py:EcranTest.test_bureau_immobile_n_est_pas_fige`.
    #[test]
    fn bureau_immobile_n_est_pas_fige() {
        let mut m = MachineEcran::nouvelle(FIGE_APRES);
        m.observer(0.0, 0.0, false);
        assert_eq!(m.observer(0.0, 31.0, false), vec![Constat::Fige(31, false)]);
        let mut m2 = MachineEcran::nouvelle(FIGE_APRES);
        m2.observer(0.0, 0.0, false);
        assert_eq!(m2.observer(0.0, 31.0, true), vec![Constat::Fige(31, true)]);
    }

    /// Le défaut mesuré le 11/11 (zéro événement `ecran` en 6 h 25) : un curseur qui clignote, une fenêtre cachée
    /// qui se redessine ne doivent plus empêcher « figé ».
    #[test]
    fn fige_malgre_un_curseur_qui_clignote_et_une_fenetre_cachee() {
        let mut m = MachineEcran::nouvelle(FIGE_APRES);
        m.observer(0.0, 0.0, false);
        let mut vu = vec![];
        for i in 1..=16 {
            // Un curseur de 2 × 20 px sur 2560 × 1440 : 0,001 % de l'écran, toutes les 2 s.
            vu.extend(m.observer(0.001, 2.0 * i as f64, false));
        }
        assert_eq!(vu, vec![Constat::Fige(30, false)]);
        assert_eq!(m.observer(0.2, 34.0, false), vec![Constat::Reprise(0.2)], "au-dessus du seuil : ça bouge");
        let ecran = (2560, 1440);
        assert_eq!(aire_visible((0, 0, 100, 50), ecran, true, &[]), 5000);
        assert_eq!(aire_visible((0, 0, 100, 50), ecran, false, &[]), 0, "fenêtre réduite ou sur un autre bureau");
        assert_eq!(aire_visible((10, 10, 100, 50), ecran, true, &[(0, 0, 2560, 1440)]), 0, "recouverte");
        assert_eq!(aire_visible((10, 10, 100, 50), ecran, true, &[(50, 0, 2560, 1440)]), 90 * 40, "en partie visible");
        assert_eq!(aire_visible((-50, -50, 50, 50), ecran, true, &[]), 2500, "bornée à l'écran");
        assert_eq!(aire_visible((3000, 0, 3100, 50), ecran, true, &[]), 0, "hors écran");
    }

    /// Port de `test_veille.py:DessinTest.test_pct_recent_depuis_les_zones`.
    #[test]
    fn pct_recent_depuis_les_zones() {
        let ecran = (2560, 1440);
        let surface = 2560i64 * 1440;
        let mut aires = vec![(90.0, 1_000_000_000i64), (99.5, surface / 4), (99.8, surface / 2)];
        let pct = pct_recent(&mut aires, 100.0, 2.0, ecran);
        assert!((pct - 50.0).abs() < 1e-3, "la pire période des 2 dernières secondes : {pct}");
        assert_eq!(aires.len(), 2, "les périodes anciennes sont oubliées");
        let mut aires = vec![(100.0, 1_000_000_000i64)];
        assert_eq!(pct_recent(&mut aires, 100.0, 2.0, ecran), 100.0);
        assert_eq!(pct_recent(&mut vec![], 100.0, 2.0, ecran), 0.0);
    }

    #[test]
    fn le_cadre_du_pilote_n_est_pas_une_fenetre() {
        assert!(est_cadre("Claude pilote l'écran"));
        assert!(est_cadre("CODEX PILOTE L'ÉCRAN — bouge la souris"));
        assert!(!est_cadre("Témoin 103"));
    }
}
