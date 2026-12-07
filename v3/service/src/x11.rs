//! La couche X11 : les fenêtres clientes (EWMH), leur géométrie écran, l'active, l'empilement,
//! le pointeur, et l'extension Damage (« cette fenêtre vient de se redessiner, là »).
//! Aucun pixel n'est lu : seulement des propriétés et des événements du serveur X.
//! Un fil bloquant possède la connexion et pousse des `Evenement` typés vers le modèle.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use x11rb::connection::Connection;
use x11rb::properties::WmClass;
use x11rb::protocol::damage::{self, ConnectionExt as _, ReportLevel};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, MapState,
    Window,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::NONE;

/// Géométrie écran d'une fenêtre cliente : origine X11 du client, taille, et marges CSD
/// (`_GTK_FRAME_EXTENTS` : ombres dessinées DANS la fenêtre cliente, hors de la zone visible).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Geo {
    pub x: i32,
    pub y: i32,
    pub l: i32,
    pub h: i32,
    /// gauche, droite, haut, bas
    pub marges: (i32, i32, i32, i32),
}

impl Geo {
    /// La boîte réellement visible à l'écran (sans les ombres CSD).
    pub fn visible(&self) -> (i32, i32, i32, i32) {
        let (g, d, h, b) = self.marges;
        (
            self.x + g,
            self.y + h,
            (self.l - g - d).max(0),
            (self.h - h - b).max(0),
        )
    }
}

#[derive(Clone, Debug)]
pub enum Evenement {
    Ecran {
        largeur: i32,
        hauteur: i32,
    },
    Ouverte {
        wid: Window,
        titre: String,
        classe: String,
        pid: Option<u32>,
        geo: Option<Geo>,
    },
    Fermee {
        wid: Window,
    },
    Titre {
        wid: Window,
        titre: String,
    },
    Geometrie {
        wid: Window,
        geo: Geo,
    },
    Active {
        wid: Window,
    },
    Empilement(Vec<Window>),
    Pointeur {
        x: i32,
        y: i32,
    },
    Visibles(Vec<(Window, bool)>),
    /// Une zone redessinée (coordonnées écran), agrégée côté modèle (la boîte est portée pour le diagnostic).
    #[allow(dead_code)]
    Dessin {
        wid: Window,
        x: i32,
        y: i32,
        l: i32,
        h: i32,
    },
    Erreur(String),
}

struct Atomes {
    net_active: Atom,
    net_clients: Atom,
    net_stack: Atom,
    net_name: Atom,
    net_pid: Atom,
    utf8: Atom,
    gtk_extents: Atom,
    wm_state: Atom,
}

/// `WM_STATE` (ICCCM) vaut « iconique » (3) : la fenêtre n'est pas montrée. mutter garde MAPPÉES (« viewable ») les
/// fenêtres réduites et celles des autres bureaux (il les range sous sa fenêtre de garde, pour les vignettes) : la
/// carte seule les dirait affichées — mesuré au banc le 12/11/2026, `WM_STATE` les distingue.
const ETAT_ICONIQUE: u32 = 3;

/// Affichée pour de bon : carte « viewable » ET état ICCCM non iconique.
fn montree(viewable: bool, wm_state: &[u32]) -> bool {
    viewable && wm_state.first() != Some(&ETAT_ICONIQUE)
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
    let r = conn
        .get_property(false, w, atom, AtomEnum::ANY, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;
    if r.format != 8 || r.value.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&r.value).to_string())
}

fn nettoyer(s: &str, n: usize) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    let s = s.trim();
    if s.chars().count() > n {
        let coupe: String = s.chars().take(n).collect();
        format!("{coupe}…")
    } else {
        s.to_string()
    }
}

/// Le fil X11 : à lancer dans `std::thread`. Ne rend jamais la main ; en cas d'erreur de
/// connexion, l'erreur est envoyée puis le fil attend avant de retenter.
pub fn fil(display: Option<String>, tx: UnboundedSender<Evenement>) {
    loop {
        if let Err(e) = boucle(display.as_deref(), &tx) {
            let _ = tx.send(Evenement::Erreur(format!("X11 : {e}")));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

struct Suivi {
    titre: String,
    #[allow(dead_code)] // gardée avec le titre (copie du service regard)
    classe: String,
    damage: Option<damage::Damage>,
    geo: Option<Geo>,
    dessin_depuis: Instant,
}

fn boucle(
    display: Option<&str>,
    tx: &UnboundedSender<Evenement>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, ecran) = x11rb::connect(display)?;
    let racine = conn.setup().roots[ecran].root;
    let setup = &conn.setup().roots[ecran];
    tx.send(Evenement::Ecran {
        largeur: setup.width_in_pixels as i32,
        hauteur: setup.height_in_pixels as i32,
    })?;
    let atomes = Atomes {
        net_active: atome(&conn, b"_NET_ACTIVE_WINDOW")?,
        net_clients: atome(&conn, b"_NET_CLIENT_LIST")?,
        net_stack: atome(&conn, b"_NET_CLIENT_LIST_STACKING")?,
        net_name: atome(&conn, b"_NET_WM_NAME")?,
        net_pid: atome(&conn, b"_NET_WM_PID")?,
        utf8: atome(&conn, b"UTF8_STRING")?,
        gtk_extents: atome(&conn, b"_GTK_FRAME_EXTENTS")?,
        wm_state: atome(&conn, b"WM_STATE")?,
    };
    let damage_ok = conn
        .damage_query_version(1, 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some();
    if !damage_ok {
        let _ = tx.send(Evenement::Erreur(
            "extension Damage absente : pas de détection des redessins".into(),
        ));
    }
    conn.change_window_attributes(
        racine,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.flush()?;

    let infos = |w: Window| -> (String, String, Option<u32>) {
        let titre = prop_texte(&conn, w, atomes.net_name)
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
        let pid = prop_u32(&conn, w, atomes.net_pid).first().copied();
        (nettoyer(&titre, 100), classe, pid)
    };
    let geometrie = |w: Window| -> Option<Geo> {
        let g = conn.get_geometry(w).ok()?.reply().ok()?;
        let t = conn
            .translate_coordinates(w, racine, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        let m = prop_u32(&conn, w, atomes.gtk_extents);
        let marges = if m.len() == 4 {
            (m[0] as i32, m[1] as i32, m[2] as i32, m[3] as i32)
        } else {
            (0, 0, 0, 0)
        };
        Some(Geo {
            x: t.dst_x as i32,
            y: t.dst_y as i32,
            l: g.width as i32,
            h: g.height as i32,
            marges,
        })
    };
    let suivre = |w: Window| -> Option<damage::Damage> {
        let _ = conn.change_window_attributes(
            w,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        );
        if !damage_ok {
            return None;
        }
        let id = conn.generate_id().ok()?;
        conn.damage_create(id, w, ReportLevel::NON_EMPTY)
            .ok()?
            .check()
            .ok()?;
        Some(id)
    };

    let mut suivis: HashMap<Window, Suivi> = HashMap::new();
    let clients: Vec<Window> = prop_u32(&conn, racine, atomes.net_clients);
    for &w in &clients {
        let (titre, classe, pid) = infos(w);
        let geo = geometrie(w);
        let damage = suivre(w);
        suivis.insert(
            w,
            Suivi {
                titre: titre.clone(),
                classe: classe.clone(),
                damage,
                geo,
                dessin_depuis: Instant::now(),
            },
        );
        tx.send(Evenement::Ouverte {
            wid: w,
            titre,
            classe,
            pid,
            geo,
        })?;
    }
    tx.send(Evenement::Empilement(prop_u32(
        &conn,
        racine,
        atomes.net_stack,
    )))?;
    let mut active = prop_u32(&conn, racine, atomes.net_active)
        .first()
        .copied()
        .unwrap_or(0);
    tx.send(Evenement::Active { wid: active })?;
    conn.flush()?;

    let mut dernier_releve = Instant::now() - Duration::from_secs(1);
    loop {
        if dernier_releve.elapsed() >= Duration::from_millis(250) {
            dernier_releve = Instant::now();
            if let Ok(Ok(p)) = conn.query_pointer(racine).map(|c| c.reply()) {
                tx.send(Evenement::Pointeur {
                    x: p.root_x as i32,
                    y: p.root_y as i32,
                })?;
            }
            let visibles: Vec<(Window, bool)> = suivis
                .keys()
                .map(|&w| {
                    let v = conn
                        .get_window_attributes(w)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .map(|a| a.map_state == MapState::VIEWABLE)
                        .unwrap_or(false);
                    // Réduite ou sur un autre bureau : toujours « viewable » sous mutter, mais iconique.
                    (w, v && montree(v, &prop_u32(&conn, w, atomes.wm_state)))
                })
                .collect();
            tx.send(Evenement::Visibles(visibles))?;
        }
        let ev = match conn.poll_for_event()? {
            Some(ev) => ev,
            None => {
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }
        };
        match ev {
            Event::DamageNotify(e) => {
                let wid = e.drawable;
                let _ = conn.damage_subtract(e.damage, NONE, NONE);
                // Envoyé tout de suite : sans cela la demande attendait le relevé suivant du pointeur (250 ms), la
                // zone restait « abîmée » et le serveur n'annonçait plus rien d'ici là — une animation à 30 images/s
                // paraissait redessiner 4 fois par seconde et `dessin.continu` ne s'enclenchait jamais (constat du
                // module veille, 12/11/2026).
                let _ = conn.flush();
                if let Some(s) = suivis.get_mut(&wid) {
                    // Le premier rapport d'une fenêtre (toute sa surface) n'est pas un redessin.
                    if s.dessin_depuis.elapsed() < Duration::from_millis(500) {
                        continue;
                    }
                    let (ox, oy) = s.geo.map(|g| (g.x, g.y)).unwrap_or((0, 0));
                    tx.send(Evenement::Dessin {
                        wid,
                        x: ox + e.area.x as i32,
                        y: oy + e.area.y as i32,
                        l: e.area.width as i32,
                        h: e.area.height as i32,
                    })?;
                }
            }
            Event::ConfigureNotify(e) => {
                if let Some(s) = suivis.get_mut(&e.window) {
                    if let Some(g) = geometrie(e.window) {
                        if s.geo != Some(g) {
                            s.geo = Some(g);
                            tx.send(Evenement::Geometrie {
                                wid: e.window,
                                geo: g,
                            })?;
                        }
                    }
                }
            }
            Event::PropertyNotify(e) if e.window == racine => {
                if e.atom == atomes.net_active {
                    let a = prop_u32(&conn, racine, atomes.net_active)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    if a != active {
                        active = a;
                        tx.send(Evenement::Active { wid: a })?;
                    }
                } else if e.atom == atomes.net_stack {
                    tx.send(Evenement::Empilement(prop_u32(
                        &conn,
                        racine,
                        atomes.net_stack,
                    )))?;
                } else if e.atom == atomes.net_clients {
                    let nouveaux: Vec<Window> = prop_u32(&conn, racine, atomes.net_clients);
                    for &w in &nouveaux {
                        if let std::collections::hash_map::Entry::Vacant(e) = suivis.entry(w) {
                            let (titre, classe, pid) = infos(w);
                            let geo = geometrie(w);
                            let damage = suivre(w);
                            e.insert(Suivi {
                                titre: titre.clone(),
                                classe: classe.clone(),
                                damage,
                                geo,
                                dessin_depuis: Instant::now(),
                            });
                            tx.send(Evenement::Ouverte {
                                wid: w,
                                titre,
                                classe,
                                pid,
                                geo,
                            })?;
                        }
                    }
                    let fermees: Vec<Window> = suivis
                        .keys()
                        .filter(|w| !nouveaux.contains(w))
                        .copied()
                        .collect();
                    for w in fermees {
                        if let Some(s) = suivis.remove(&w) {
                            if let Some(d) = s.damage {
                                let _ = conn.damage_destroy(d);
                            }
                        }
                        tx.send(Evenement::Fermee { wid: w })?;
                    }
                    conn.flush()?;
                }
            }
            Event::PropertyNotify(e)
                if (e.atom == atomes.net_name || e.atom == Atom::from(AtomEnum::WM_NAME))
                    && suivis.contains_key(&e.window) =>
            {
                let (titre, _, _) = infos(e.window);
                let s = suivis.get_mut(&e.window).unwrap();
                if !titre.is_empty() && titre != s.titre {
                    s.titre = titre.clone();
                    tx.send(Evenement::Titre {
                        wid: e.window,
                        titre,
                    })?;
                }
            }
            _ => {}
        }
        let _ = &atomes.utf8;
        let _ = xproto::PropMode::REPLACE;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// EWMH pour AGIR (module physique) : sur une connexion à part (`entrees::ConnexionX`), jamais celle du fil de lecture.
// Chaque requête est bornée par le flux de la connexion. Rien ici ne bouge le pointeur ni ne frappe.

use crate::agir::Boite;
use crate::entrees::ConnexionX;

fn erreur_x<E: std::fmt::Display>(quoi: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("X11 ({quoi}) : {e}")
}

/// Les entiers d'une propriété (aussi pour le pont : `pont/bureau.rs`, une seule écriture des lectures EWMH).
pub(crate) fn propriete_u32(x: &ConnexionX, w: Window, nom: &'static str) -> Result<Vec<u32>, String> {
    let a = x.atome(nom)?;
    let r = x
        .conn()
        .get_property(false, w, a, AtomEnum::ANY, 0, 4096)
        .map_err(erreur_x("propriété"))?
        .reply()
        .map_err(erreur_x("propriété"))?;
    Ok(r.value32().map(|it| it.collect()).unwrap_or_default())
}

/// La fenêtre active selon le gestionnaire (`_NET_ACTIVE_WINDOW`), 0 si aucune.
pub fn fenetre_active(x: &ConnexionX) -> Result<Window, String> {
    Ok(propriete_u32(x, x.racine, "_NET_ACTIVE_WINDOW")?
        .first()
        .copied()
        .unwrap_or(0))
}

/// Le titre d'une fenêtre (`_NET_WM_NAME`, sinon `WM_NAME`), abrégé à 100 caractères comme dans le modèle.
pub fn titre(x: &ConnexionX, w: Window) -> String {
    nettoyer(&titre_complet(x, w), 100)
}

/// Le titre COMPLET d'une fenêtre, tel que X11 le donne (contrat F6 : `ecran fenetres`).
pub fn titre_complet(x: &ConnexionX, w: Window) -> String {
    let lire = |a: Atom| -> Option<String> {
        let r = x
            .conn()
            .get_property(false, w, a, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        (r.format == 8 && !r.value.is_empty())
            .then(|| String::from_utf8_lossy(&r.value).to_string())
    };
    x.atome("_NET_WM_NAME")
        .ok()
        .and_then(lire)
        .or_else(|| lire(AtomEnum::WM_NAME.into()))
        .unwrap_or_default()
}

/// La géométrie écran d'une fenêtre cliente, relue à l'instant (même calcul que le fil de lecture).
pub fn geometrie(x: &ConnexionX, w: Window) -> Result<Geo, String> {
    let g = x
        .conn()
        .get_geometry(w)
        .map_err(erreur_x("géométrie"))?
        .reply()
        .map_err(erreur_x("géométrie"))?;
    let t = x
        .conn()
        .translate_coordinates(w, x.racine, 0, 0)
        .map_err(erreur_x("géométrie"))?
        .reply()
        .map_err(erreur_x("géométrie"))?;
    let m = propriete_u32(x, w, "_GTK_FRAME_EXTENTS").unwrap_or_default();
    let marges = if m.len() == 4 {
        (m[0] as i32, m[1] as i32, m[2] as i32, m[3] as i32)
    } else {
        (0, 0, 0, 0)
    };
    Ok(Geo {
        x: t.dst_x as i32,
        y: t.dst_y as i32,
        l: g.width as i32,
        h: g.height as i32,
        marges,
    })
}

/// La fenêtre est-elle affichée : ni réduite, ni sur un autre bureau ? Carte « viewable » ET `WM_STATE` non
/// iconique (mutter garde mappées les fenêtres réduites et celles des autres bureaux).
pub fn affichee(x: &ConnexionX, w: Window) -> Result<bool, String> {
    let a = x
        .conn()
        .get_window_attributes(w)
        .map_err(erreur_x("attributs"))?
        .reply()
        .map_err(erreur_x("attributs"))?;
    let viewable = a.map_state == MapState::VIEWABLE;
    if !(viewable && montree(viewable, &propriete_u32(x, w, "WM_STATE").unwrap_or_default())) {
        return Ok(false);
    }
    // Sur un autre bureau ? `_NET_CURRENT_DESKTOP` change à l'instant de la bascule, alors que mutter ne retire les
    // fenêtres de l'ancien bureau qu'à la fin de son animation : pendant 100 à 250 ms, `WM_STATE` les dit encore
    // affichées (mesuré au banc le 12/11 : un clic fait juste après `ecran fenetre` était attribué à une fenêtre
    // restée sur l'autre bureau, puis refusé). Le numéro de bureau, lui, est juste tout de suite.
    if let (Ok(Some(b)), Ok((Some(courant), _))) = (bureau_de(x, w), bureaux(x)) {
        if b != u32::MAX && b != courant {
            return Ok(false);
        }
    }
    Ok(true)
}

/// La fenêtre est-elle en plein écran (`_NET_WM_STATE_FULLSCREEN`) ? Elle couvre alors la barre du haut et le dock,
/// que le bureau cache : tout l'écran est à elle.
pub fn plein_ecran(x: &ConnexionX, w: Window) -> Result<bool, String> {
    let a = x.atome("_NET_WM_STATE_FULLSCREEN")?;
    Ok(propriete_u32(x, w, "_NET_WM_STATE")?.contains(&a))
}

/// Les fenêtres gérées (`_NET_CLIENT_LIST`).
pub fn clientes(x: &ConnexionX) -> Result<Vec<Window>, String> {
    propriete_u32(x, x.racine, "_NET_CLIENT_LIST")
}

/// Les fenêtres gérées, de la plus basse à la plus haute (`_NET_CLIENT_LIST_STACKING`).
pub fn empilement(x: &ConnexionX) -> Result<Vec<Window>, String> {
    propriete_u32(x, x.racine, "_NET_CLIENT_LIST_STACKING")
}

/// Le type d'une fenêtre est-il `nom` (`_NET_WM_WINDOW_TYPE_DOCK`, `_DESKTOP`…) ?
pub fn est_de_type(x: &ConnexionX, w: Window, nom: &'static str) -> Result<bool, String> {
    let a = x.atome(nom)?;
    Ok(propriete_u32(x, w, "_NET_WM_WINDOW_TYPE")?.contains(&a))
}

/// Le processus d'une fenêtre (`_NET_WM_PID`).
pub fn pid_de(x: &ConnexionX, w: Window) -> Option<u32> {
    propriete_u32(x, w, "_NET_WM_PID").ok()?.first().copied()
}

/// Demande au gestionnaire `n` bureaux (`_NET_NUMBER_OF_DESKTOPS`) et relit (1 s au plus) : vrai s'il les accorde.
/// Avec des bureaux dynamiques (GNOME Shell) la demande est ignorée : le dernier bureau y est toujours vide.
pub fn demander_bureaux(x: &ConnexionX, n: u32) -> Result<bool, String> {
    message_racine(x, x.racine, "_NET_NUMBER_OF_DESKTOPS", [n, 0, 0, 0, 0])?;
    let fin = Instant::now() + Duration::from_millis(1000);
    loop {
        if bureaux(x)?.1 == Some(n) {
            return Ok(true);
        }
        if Instant::now() >= fin {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Les ancêtres d'une fenêtre jusqu'à la racine (exclue) : le cadre du gestionnaire, s'il y en a un.
pub fn ancetres(x: &ConnexionX, w: Window) -> Result<Vec<Window>, String> {
    let mut v = vec![];
    let mut courant = w;
    for _ in 0..16 {
        let r = x
            .conn()
            .query_tree(courant)
            .map_err(erreur_x("arbre"))?
            .reply()
            .map_err(erreur_x("arbre"))?;
        if r.parent == 0 || r.parent == x.racine {
            break;
        }
        v.push(r.parent);
        courant = r.parent;
    }
    Ok(v)
}

/// La fenêtre cliente (de `_NET_CLIENT_LIST`) qui recevrait une frappe, d'après le focus clavier du serveur X :
/// `Ok(None)` quand il n'est dans aucune (gnome-shell et son menu ouvert, la fenêtre « sans focus » du gestionnaire, ou
/// aucun focus) ; `Ok(Some(c))` quand il est dans `c`, dans une de ses sous-fenêtres ou sur son cadre ; `Err` quand la
/// destination ne se sait pas (focus « sous le pointeur »). L'erreur du serveur X est l'erreur extérieure.
pub fn cliente_au_clavier(x: &ConnexionX) -> Result<Result<Option<Window>, String>, String> {
    let f = x
        .conn()
        .get_input_focus()
        .map_err(erreur_x("focus"))?
        .reply()
        .map_err(erreur_x("focus"))?
        .focus;
    if f == u32::from(xproto::InputFocus::NONE) {
        return Ok(Ok(None));
    }
    if f == u32::from(xproto::InputFocus::POINTER_ROOT) {
        return Ok(Err("focus clavier « sous le pointeur » (PointerRoot) : destination de la frappe incertaine".into()));
    }
    let clientes = clientes(x)?;
    // Le focus lui-même ou un de ses ancêtres (sous-fenêtre d'une cliente)…
    let mut chaine = vec![f];
    chaine.extend(ancetres(x, f)?);
    if let Some(c) = chaine.into_iter().find(|w| clientes.contains(w)) {
        return Ok(Ok(Some(c)));
    }
    // … ou un de ses enfants (le focus est sur le cadre d'une cliente).
    let enfants = x
        .conn()
        .query_tree(f)
        .map_err(erreur_x("arbre"))?
        .reply()
        .map_err(erreur_x("arbre"))?
        .children;
    Ok(Ok(enfants.into_iter().find(|w| clientes.contains(w))))
}

/// La fenêtre de premier niveau (enfant de la racine) qui reçoit le point : menu, bulle, cadre ou cliente. 0 : rien.
pub fn sous_le_point(x: &ConnexionX, px: i32, py: i32) -> Result<Window, String> {
    let r = x
        .conn()
        .translate_coordinates(x.racine, x.racine, px as i16, py as i16)
        .map_err(erreur_x("sous le point"))?
        .reply()
        .map_err(erreur_x("sous le point"))?;
    Ok(r.child)
}

/// Le point tombe-t-il sur la fenêtre `w` (elle-même, son cadre, ou un menu / une bulle de la MÊME application) ?
/// `Ok(None)` : oui ; `Ok(Some(autre))` : la fenêtre de premier niveau qui le reçoit à sa place (0 : aucune).
pub fn qui_recoit(x: &ConnexionX, w: Window, px: i32, py: i32) -> Result<Option<Window>, String> {
    let haut = sous_le_point(x, px, py)?;
    if haut == w {
        return Ok(None);
    }
    if haut != 0 && ancetres(x, w)?.contains(&haut) {
        return Ok(None);
    }
    if haut != 0 && x.meme_client(haut, w) {
        // Une fenêtre surplombante (menu contextuel, liste déroulante) de la même application : c'est elle que
        // l'agent vise en cliquant une entrée du menu ouvert. Une autre fenêtre gérée de l'appli, non.
        let surplomb = x
            .conn()
            .get_window_attributes(haut)
            .map_err(erreur_x("attributs"))?
            .reply()
            .map_err(erreur_x("attributs"))?
            .override_redirect;
        if surplomb {
            return Ok(None);
        }
    }
    Ok(Some(haut))
}

/// Décrit la fenêtre de premier niveau `w` pour un message (titre de sa cliente, ou « menu ou bulle »).
pub fn decrire_haut(x: &ConnexionX, w: Window) -> String {
    if w == 0 {
        return "le bureau (aucune fenêtre)".into();
    }
    let t = titre(x, w);
    if !t.is_empty() {
        return format!("« {t} »");
    }
    let enfants = x
        .conn()
        .query_tree(w)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.children)
        .unwrap_or_default();
    for e in enfants {
        let t = titre(x, e);
        if !t.is_empty() {
            return format!("« {t} »");
        }
    }
    let surplomb = x
        .conn()
        .get_window_attributes(w)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|a| a.override_redirect)
        .unwrap_or(false);
    if surplomb {
        "un menu, une bulle ou une notification".into()
    } else {
        format!("la fenêtre {w:#x}")
    }
}

pub(crate) fn message_racine(
    x: &ConnexionX,
    w: Window,
    type_: &'static str,
    data: [u32; 5],
) -> Result<(), String> {
    let a = x.atome(type_)?;
    let ev = xproto::ClientMessageEvent::new(32, w, a, data);
    x.conn()
        .send_event(
            false,
            x.racine,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ev,
        )
        .map_err(erreur_x("message au gestionnaire"))?;
    x.conn()
        .flush()
        .map_err(erreur_x("message au gestionnaire"))?;
    Ok(())
}

/// Ce que l'activation a constaté.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Activation {
    pub wid: Window,
    pub titre: String,
    /// Déjà active avant la demande : aucune requête envoyée.
    pub deja_active: bool,
    pub duree_ms: u64,
    /// Nombre de demandes `_NET_ACTIVE_WINDOW` envoyées.
    pub demandes: u32,
}

/// Un horodatage FRAIS du serveur X (ICCCM § 2.1 : une propriété ajoutée, vide, à une fenêtre à nous ; l'heure est
/// celle du `PropertyNotify` qui en revient). EWMH le demande dans `_NET_ACTIVE_WINDOW` ; mutter journalise un
/// horodatage nul comme venant d'un « Buggy client » (vu au banc, GNOME Shell 46) et IGNORE une demande dont
/// l'horodatage est plus ancien que le dernier geste de l'utilisateur (« last_user_time (%u) is more recent;
/// ignoring _NET_ACTIVE_WINDOW message », libmutter 46). 500 ms au plus.
pub fn horodatage_serveur(x: &ConnexionX) -> Result<u32, String> {
    let conn = x.conn();
    let a = x.atome("_ECRAN_HORODATAGE")?;
    let w = conn.generate_id().map_err(erreur_x("horodatage"))?;
    conn.create_window(
        0,
        w,
        x.racine,
        -10,
        -10,
        1,
        1,
        0,
        xproto::WindowClass::INPUT_ONLY,
        0,
        &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(erreur_x("horodatage"))?;
    let resultat = (|| {
        conn.change_property(
            xproto::PropMode::APPEND,
            w,
            a,
            AtomEnum::STRING,
            8,
            0,
            &[],
        )
        .map_err(erreur_x("horodatage"))?;
        conn.flush().map_err(erreur_x("horodatage"))?;
        let fin = Instant::now() + Duration::from_millis(500);
        loop {
            match conn.poll_for_event().map_err(erreur_x("horodatage"))? {
                Some(Event::PropertyNotify(e)) if e.window == w && e.atom == a => return Ok(e.time),
                Some(_) => continue,
                None if Instant::now() >= fin => {
                    return Err("X11 (horodatage) : pas de PropertyNotify en 500 ms".to_string())
                }
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    })();
    let _ = conn.destroy_window(w);
    let _ = conn.flush();
    resultat
}

/// UNE demande `_NET_ACTIVE_WINDOW` (source « pager ») portant l'horodatage `heure` (voir [`horodatage_serveur`]),
/// sans attente ni relecture : l'appelant relit. Un horodatage pris UNE fois et servi à toutes les demandes d'une
/// même activation laisse mutter refuser de lui-même une demande devenue plus ancienne qu'un geste de l'utilisateur ;
/// en relire un à chaque demande contournerait cette protection. Avec un horodatage non nul, mutter peut aussi
/// changer de bureau pour la fenêtre : à réserver à une fenêtre du bureau COURANT (vérifié par l'appelant).
pub fn demander_activation(x: &ConnexionX, w: Window, heure: u32) -> Result<(), String> {
    let actuelle = fenetre_active(x).unwrap_or(0);
    message_racine(x, w, "_NET_ACTIVE_WINDOW", [2, heure, actuelle, 0, 0])
}

/// Active une fenêtre (`_NET_ACTIVE_WINDOW`, source « pager ») et CONFIRME par relecture qu'elle est l'active.
/// Deux demandes au plus ; `limite` borne l'attente (1,5 s au plus). Horodatage nul, comme toujours pour les gestes
/// et `ecran fenetre` (c'est leur comportement éprouvé au banc et sur le poste).
pub fn activer_et_confirmer(
    x: &ConnexionX,
    w: Window,
    limite: Instant,
) -> Result<Activation, String> {
    let debut = Instant::now();
    let titre_w = titre(x, w);
    if fenetre_active(x)? == w {
        return Ok(Activation {
            wid: w,
            titre: titre_w,
            deja_active: true,
            duree_ms: 0,
            demandes: 0,
        });
    }
    let fin = limite.min(debut + Duration::from_millis(1500));
    let mut demandes = 0;
    let mut prochaine = debut;
    loop {
        if Instant::now() >= prochaine && demandes < 2 {
            let actuelle = fenetre_active(x).unwrap_or(0);
            message_racine(x, w, "_NET_ACTIVE_WINDOW", [2, 0, actuelle, 0, 0])?;
            demandes += 1;
            prochaine = Instant::now() + Duration::from_millis(500);
        }
        std::thread::sleep(Duration::from_millis(15));
        if fenetre_active(x)? == w {
            return Ok(Activation {
                wid: w,
                titre: titre_w,
                deja_active: false,
                duree_ms: debut.elapsed().as_millis() as u64,
                demandes,
            });
        }
        if Instant::now() >= fin {
            let a = fenetre_active(x).unwrap_or(0);
            return Err(format!(
                "toujours pas active après {} ms ({} demande(s)) ; active : {}",
                debut.elapsed().as_millis(),
                demandes,
                if a == 0 {
                    "aucune".to_string()
                } else {
                    format!("{} ({a:#x})", titre(x, a))
                }
            ));
        }
    }
}

/// Le bureau courant (`_NET_CURRENT_DESKTOP`) et leur nombre (`_NET_NUMBER_OF_DESKTOPS`).
pub fn bureaux(x: &ConnexionX) -> Result<(Option<u32>, Option<u32>), String> {
    Ok((
        propriete_u32(x, x.racine, "_NET_CURRENT_DESKTOP")?
            .first()
            .copied(),
        propriete_u32(x, x.racine, "_NET_NUMBER_OF_DESKTOPS")?
            .first()
            .copied(),
    ))
}

/// Le bureau d'une fenêtre (`_NET_WM_DESKTOP` ; `0xFFFFFFFF` : sur tous).
pub fn bureau_de(x: &ConnexionX, w: Window) -> Result<Option<u32>, String> {
    Ok(propriete_u32(x, w, "_NET_WM_DESKTOP")?.first().copied())
}

/// Envoie une fenêtre sur le bureau `n` et confirme par relecture (1 s au plus).
pub fn deplacer_vers_bureau(x: &ConnexionX, w: Window, n: u32) -> Result<(), String> {
    message_racine(x, w, "_NET_WM_DESKTOP", [n, 2, 0, 0, 0])?;
    let fin = Instant::now() + Duration::from_millis(1000);
    loop {
        if bureau_de(x, w)? == Some(n) {
            return Ok(());
        }
        if Instant::now() >= fin {
            return Err(format!("fenêtre {w:#x} toujours pas sur le bureau {n}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Passe sur le bureau `n` et confirme (1 s au plus).
pub fn aller_au_bureau(x: &ConnexionX, n: u32) -> Result<(), String> {
    message_racine(x, x.racine, "_NET_CURRENT_DESKTOP", [n, 0, 0, 0, 0])?;
    let fin = Instant::now() + Duration::from_millis(1000);
    loop {
        if bureaux(x)?.0 == Some(n) {
            return Ok(());
        }
        if Instant::now() >= fin {
            return Err(format!("toujours pas sur le bureau {n}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Agrandit une fenêtre (`_NET_WM_STATE` ajout de MAXIMIZED_VERT et _HORZ) et confirme par relecture (1,5 s au plus).
pub fn agrandir(x: &ConnexionX, w: Window) -> Result<(), String> {
    let v = x.atome("_NET_WM_STATE_MAXIMIZED_VERT")?;
    let h = x.atome("_NET_WM_STATE_MAXIMIZED_HORZ")?;
    let deja = |x: &ConnexionX| -> Result<bool, String> {
        let e = propriete_u32(x, w, "_NET_WM_STATE")?;
        Ok(e.contains(&v) && e.contains(&h))
    };
    if deja(x)? {
        return Ok(());
    }
    message_racine(x, w, "_NET_WM_STATE", [1, v, h, 2, 0])?;
    let fin = Instant::now() + Duration::from_millis(1500);
    loop {
        if deja(x)? {
            return Ok(());
        }
        if Instant::now() >= fin {
            return Err(format!(
                "fenêtre {w:#x} non agrandie (refus du gestionnaire ?)"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// La zone de travail du bureau courant (`_NET_WORKAREA`) : l'écran sans la barre du haut ni le dock.
pub fn zone_de_travail(x: &ConnexionX) -> Result<Option<Boite>, String> {
    let z = propriete_u32(x, x.racine, "_NET_WORKAREA")?;
    let i = bureaux(x)?.0.unwrap_or(0) as usize;
    Ok(z.get(4 * i..4 * i + 4).map(|v| Boite {
        x: v[0] as i32,
        y: v[1] as i32,
        w: v[2] as i32,
        h: v[3] as i32,
    }))
}

// ---------------------------------------------------------------------------------------------------------------
// Les trois zones de l'écran (01-conception § 2 ter) : zone de travail, barre du haut, dock.

/// Où tombe un point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    Travail,
    Barre,
    Dock,
    /// Bande hors zone de travail qui n'est ni la barre du haut ni le dock (rien n'y est dessiné).
    Marge,
    Hors,
}

impl Zone {
    pub fn nom(self) -> &'static str {
        match self {
            Zone::Travail => "zone de travail",
            Zone::Barre => "barre du haut",
            Zone::Dock => "dock",
            Zone::Marge => "marge hors zone de travail",
            Zone::Hors => "hors de l'écran",
        }
    }
}

/// Les zones calculées à un instant.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Zones {
    pub ecran: Boite,
    pub travail: Boite,
    /// Bande du haut hors zone de travail (barre de GNOME), si elle existe.
    pub barre: Option<Boite>,
    /// Le dock : sa boîte réelle (lue dans l'arbre de gnome-shell) si on la connaît, sinon toute sa bande.
    pub dock: Option<Boite>,
    /// D'où vient la boîte du dock : « arbre de gnome-shell », « bande entière », ou rien.
    pub dock_source: Option<&'static str>,
}

fn dedans(b: &Boite, px: i32, py: i32) -> bool {
    px >= b.x && px < b.x + b.w && py >= b.y && py < b.y + b.h
}

fn intersection(a: &Boite, b: &Boite) -> Option<Boite> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    (x1 > x0 && y1 > y0).then_some(Boite {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// Calcule les zones : `travail` = `_NET_WORKAREA` (l'écran entier s'il manque) ; la bande du haut est la barre ; les
/// autres bandes (bas, gauche, droite) sont la bande du dock, réduite à `dock_lu` (boîte lue dans l'arbre de
/// gnome-shell) quand elle est connue.
pub fn calculer_zones(
    largeur: i32,
    hauteur: i32,
    travail: Option<Boite>,
    dock_lu: Option<Boite>,
) -> Zones {
    let ecran = Boite {
        x: 0,
        y: 0,
        w: largeur,
        h: hauteur,
    };
    let travail = travail
        .and_then(|t| intersection(&t, &ecran))
        .unwrap_or(ecran);
    let barre = (travail.y > 0).then_some(Boite {
        x: 0,
        y: 0,
        w: largeur,
        h: travail.y,
    });
    let bas = hauteur - (travail.y + travail.h);
    let gauche = travail.x;
    let droite = largeur - (travail.x + travail.w);
    let bande = if bas > 0 {
        Some(Boite {
            x: 0,
            y: travail.y + travail.h,
            w: largeur,
            h: bas,
        })
    } else if gauche > 0 {
        Some(Boite {
            x: 0,
            y: travail.y,
            w: gauche,
            h: travail.h,
        })
    } else if droite > 0 {
        Some(Boite {
            x: travail.x + travail.w,
            y: travail.y,
            w: droite,
            h: travail.h,
        })
    } else {
        None
    };
    let (dock, dock_source) = match (bande, dock_lu) {
        (Some(b), Some(l)) => match intersection(&b, &l) {
            Some(i) => (Some(i), Some("arbre de gnome-shell")),
            None => (Some(b), Some("bande entière")),
        },
        (Some(b), None) => (Some(b), Some("bande entière")),
        (None, _) => (None, None),
    };
    Zones {
        ecran,
        travail,
        barre,
        dock,
        dock_source,
    }
}

impl Zones {
    /// La zone d'un point. Hors de la zone de travail : la barre, le dock, ou la marge de leur bande.
    pub fn zone_de(&self, px: i32, py: i32) -> Zone {
        if !dedans(&self.ecran, px, py) {
            return Zone::Hors;
        }
        if dedans(&self.travail, px, py) {
            return Zone::Travail;
        }
        if self.barre.map(|b| dedans(&b, px, py)).unwrap_or(false) {
            return Zone::Barre;
        }
        if self.dock.map(|b| dedans(&b, px, py)).unwrap_or(false) {
            return Zone::Dock;
        }
        Zone::Marge
    }
}

#[cfg(test)]
mod tests_zones {
    use super::*;

    #[test]
    fn une_fenetre_iconique_n_est_pas_montree() {
        // mutter : réduite ou sur un autre bureau = toujours « viewable », WM_STATE iconique (3).
        assert!(montree(true, &[1, 0]), "état normal");
        assert!(!montree(true, &[3, 0]), "iconique : réduite ou autre bureau");
        assert!(montree(true, &[]), "sans WM_STATE (pas de gestionnaire) : la carte fait foi");
        assert!(!montree(false, &[1, 0]), "non mappée");
    }

    fn b(x: i32, y: i32, w: i32, h: i32) -> Boite {
        Boite { x, y, w, h }
    }

    #[test]
    fn zones_du_poste_de_l_utilisateur() {
        // Relevé du 11/11 : barre 32 px, dock en bas de 67 px, _NET_WORKAREA = 0, 32, 2560 × 1341.
        let z = calculer_zones(2560, 1440, Some(b(0, 32, 2560, 1341)), None);
        assert_eq!(z.barre, Some(b(0, 0, 2560, 32)));
        assert_eq!(z.dock, Some(b(0, 1373, 2560, 67)));
        assert_eq!(z.zone_de(1280, 700), Zone::Travail);
        assert_eq!(z.zone_de(1280, 10), Zone::Barre);
        assert_eq!(z.zone_de(1280, 1400), Zone::Dock);
        assert_eq!(z.zone_de(3000, 10), Zone::Hors);
        // Le dock réel (lu dans gnome-shell) est plus court que la bande : hors de lui, la marge.
        let z = calculer_zones(
            2560,
            1440,
            Some(b(0, 32, 2560, 1341)),
            Some(b(980, 1376, 600, 60)),
        );
        assert_eq!(z.dock, Some(b(980, 1376, 600, 60)));
        assert_eq!(z.dock_source, Some("arbre de gnome-shell"));
        assert_eq!(z.zone_de(1280, 1400), Zone::Dock);
        assert_eq!(z.zone_de(100, 1400), Zone::Marge);
    }

    #[test]
    fn sans_zone_de_travail_tout_l_ecran_travaille() {
        let z = calculer_zones(2560, 1440, None, None);
        assert_eq!(z.barre, None);
        assert_eq!(z.dock, None);
        assert_eq!(z.zone_de(5, 1435), Zone::Travail);
        let z = calculer_zones(
            2560,
            1440,
            Some(b(0, 0, 2560, 1440)),
            Some(b(0, 1380, 10, 10)),
        );
        assert_eq!(z.dock, None, "pas de bande : pas de dock");
    }

    #[test]
    fn dock_a_gauche() {
        let z = calculer_zones(2560, 1440, Some(b(70, 32, 2490, 1408)), None);
        assert_eq!(z.dock, Some(b(0, 32, 70, 1408)));
        assert_eq!(z.zone_de(30, 700), Zone::Dock);
    }
}
