//! Les entrées synthétiques (XTest) : pointeur, boutons, molette, clavier Unicode, modificateurs.
//!
//! PROPRIÉTAIRE : module « physique » (avec `agir/physique.rs` et `x11.rs`). Voir `docs/INTERFACES.md` § physique.
//!
//! Règles : une connexion X11 propre (jamais celle du fil de lecture), sur `milieu.display` SEULEMENT ; chaque
//! attente du serveur X bornée ([`FluxBorne`]) ; `occupe` / `souris` / `en-cours` écrits par l'appelant
//! (`agir/physique.rs`) avant / après le geste. Rien n'est jamais envoyé par xdotool ni par le presse-papiers.
//!
//! La frappe d'un texte :
//! 1. l'état XKB RÉEL est lu (groupe effectif, modificateurs verrouillés, tenus, accrochés) avec la table entière
//!    (types de touches, symboles par groupe et par niveau, table des modificateurs) — [`ConnexionX::lire_clavier`] ;
//! 2. chaque caractère reçoit son plan ([`planifier`]) : la touche ET les modificateurs (Maj, AltGr) qui donnent son
//!    niveau dans le groupe effectif, compte tenu des verrous ; à défaut (caractère absent de la disposition, ou
//!    seulement accessible par une touche morte), un keycode LIBRE lui est prêté le temps de la frappe ;
//! 3. le texte est découpé en segments dont les caractères empruntés tiennent dans les keycodes libres
//!    ([`segments`]) : les emprunts d'un segment sont liés AVANT sa frappe, en un lot, jamais réattribués au milieu ;
//! 4. avant de délier ou de réattribuer, l'application doit avoir traduit les touches déjà reçues : aller-retour
//!    `_NET_WM_PING` avec la fenêtre ([`ConnexionX::ping`]), sinon une attente bornée ;
//! 5. les emprunts sont rendus à la fin (et notés dans un fichier pour être rendus après un arrêt brutal).
//!
//! Idées reprises (sans code) : réserve de keycodes libres et « deux colonnes identiques » (enigo, MIT) ; emprunts par
//! lots avec accusé `_NET_WM_PING` et compte exact en cas d'arrêt (Cua, MIT) ; plan sur l'état XKB réel plutôt que sur
//! la colonne 0 (critique d'enigo, carte `depots/13`). Voir `NOTICE.md`.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::reexports::x11rb_protocol::{parse_display, xauth};
use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
use x11rb::utils::RawFdContainer;

/// Attente maximale d'une réponse du serveur X (un serveur local répond en moins d'une milliseconde).
pub const DELAI_REQUETE: Duration = Duration::from_millis(2000);

/// Keysyms utiles.
pub mod ks {
    pub const RETURN: u32 = 0xff0d;
    pub const TAB: u32 = 0xff09;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const ALT_L: u32 = 0xffe9;
    pub const META_L: u32 = 0xffe7;
    pub const SUPER_L: u32 = 0xffeb;
    pub const ISO_LEVEL3_SHIFT: u32 = 0xfe03;
    pub const BACKSPACE: u32 = 0xff08;
    pub const DELETE: u32 = 0xffff;
    pub const ESCAPE: u32 = 0xff1b;
}

/// Vers gnome-shell (barre du haut, dock, leurs menus et ses dialogues), seule Échap part, sans modificateur : elle
/// referme ou annule (menu, vue d'ensemble, dialogue de fin de session). Une lettre irait dans la recherche de la vue
/// d'ensemble, un raccourci dans le shell lui-même ; et Entrée, Tab ou les flèches parcourent et ACTIONNENT des entrées
/// que la règle des zones rend inaccessibles à la souris (relecture adverse du 03/12) : « Quitter N fenêtres » au bas
/// du menu d'une icône du dock (ferme aussi les fenêtres de l'utilisateur de la même appli), Éteindre, Redémarrer, Fermer la
/// session, le Wi-Fi, le mode avion, le curseur du volume (l'utilisateur a coupé le son). La navigation d'un menu du shell
/// attend une validation nommée de l'utilisateur.
pub fn touche_vers_le_shell(c: &Combo) -> bool {
    c.touche == ks::ESCAPE && c.modificateurs.is_empty()
}

/// Masques des modificateurs réels.
pub mod masque {
    #[cfg(test)]
    pub const SHIFT: u16 = 1;
    pub const LOCK: u16 = 2;
}

// ---------------------------------------------------------------------------------------------------------------
// La connexion bornée : chaque attente du serveur (lecture comme écriture) a une limite.

/// Le flux de la connexion, dont chaque `poll` est borné : par [`DELAI_REQUETE`] et par la limite posée par
/// [`ConnexionX::borner`]. Un serveur muet rend `TimedOut` : la connexion est alors abandonnée.
pub struct FluxBorne {
    flux: DefaultStream,
    limite: Mutex<Option<Instant>>,
}

impl FluxBorne {
    fn attente_max(&self) -> Duration {
        let limite = *self.limite.lock().unwrap_or_else(|e| e.into_inner());
        let reste = limite
            .map(|l| l.saturating_duration_since(Instant::now()))
            .unwrap_or(DELAI_REQUETE);
        reste.min(DELAI_REQUETE)
    }
}

impl Stream for FluxBorne {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut evenements: libc::c_short = 0;
        if mode.readable() {
            evenements |= libc::POLLIN;
        }
        if mode.writable() {
            evenements |= libc::POLLOUT;
        }
        let fin = Instant::now() + self.attente_max();
        loop {
            let reste = fin.saturating_duration_since(Instant::now());
            if reste.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "serveur X muet au-delà du délai",
                ));
            }
            let mut pfd = libc::pollfd {
                fd: self.flux.as_raw_fd(),
                events: evenements,
                revents: 0,
            };
            let ms = reste.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
            // SAFETY : `pfd` est une structure locale valide pendant l'appel, le descripteur appartient au flux.
            let r = unsafe { libc::poll(&mut pfd, 1, ms) };
            if r > 0 {
                return Ok(());
            }
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
        }
    }

    fn read(&self, buf: &mut [u8], fd_storage: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.flux.read(buf, fd_storage)
    }

    fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.flux.write(buf, fds)
    }

    fn write_vectored(
        &self,
        bufs: &[io::IoSlice<'_>],
        fds: &mut Vec<RawFdContainer>,
    ) -> io::Result<usize> {
        self.flux.write_vectored(bufs, fds)
    }
}

/// Une connexion X11 à part, pour agir (le fil de lecture de `x11.rs` reste à sens unique).
pub struct ConnexionX {
    conn: RustConnection<FluxBorne>,
    pub racine: xproto::Window,
    pub largeur: i32,
    pub hauteur: i32,
    atomes: Mutex<HashMap<&'static str, u32>>,
    racine_ecoutee: Mutex<bool>,
    xkb: std::sync::atomic::AtomicBool,
}

fn x<E: std::fmt::Display>(quoi: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("X11 ({quoi}) : {e}")
}

impl ConnexionX {
    /// Ouvre une connexion sur CET affichage (jamais un autre ; sans affichage, pas de connexion) et vérifie XTest.
    pub fn ouvrir(display: Option<&str>) -> Result<Self, String> {
        let Some(d) = display.filter(|d| !d.trim().is_empty()) else {
            return Err("pas d'affichage X11 (DISPLAY absent)".into());
        };
        let analyse = parse_display::parse_display(Some(d))
            .map_err(|e| format!("DISPLAY={d} illisible : {e}"))?;
        let ecran = usize::from(analyse.screen);
        let mut derniere = String::from("aucune adresse");
        for adresse in analyse.connect_instruction() {
            match DefaultStream::connect(&adresse) {
                Ok((flux, (famille, adr))) => {
                    let (nom, donnees) = xauth::get_auth(famille, &adr, analyse.display)
                        .unwrap_or(None)
                        .unwrap_or_else(|| (Vec::new(), Vec::new()));
                    let flux = FluxBorne {
                        flux,
                        limite: Mutex::new(None),
                    };
                    let conn =
                        RustConnection::connect_to_stream_with_auth_info(flux, ecran, nom, donnees)
                            .map_err(x("connexion"))?;
                    let setup = conn
                        .setup()
                        .roots
                        .get(ecran)
                        .ok_or_else(|| format!("X11 {d} : écran {ecran} absent"))?;
                    let (racine, largeur, hauteur) = (
                        setup.root,
                        setup.width_in_pixels as i32,
                        setup.height_in_pixels as i32,
                    );
                    let c = ConnexionX {
                        conn,
                        racine,
                        largeur,
                        hauteur,
                        atomes: Mutex::new(HashMap::new()),
                        racine_ecoutee: Mutex::new(false),
                        xkb: std::sync::atomic::AtomicBool::new(false),
                    };
                    c.conn
                        .xtest_get_version(2, 2)
                        .map_err(x("XTest"))?
                        .reply()
                        .map_err(|e| format!("extension XTest absente ou muette : {e}"))?;
                    return Ok(c);
                }
                Err(e) => derniere = e.to_string(),
            }
        }
        Err(format!("X11 {d} injoignable : {derniere}"))
    }

    /// Deux fenêtres appartiennent-elles au même client X (même base d'identifiants : un menu, une bulle d'une
    /// application et sa fenêtre principale) ?
    pub fn meme_client(&self, a: u32, b: u32) -> bool {
        let m = self.conn.setup().resource_id_mask;
        a != 0 && b != 0 && (a & !m) == (b & !m)
    }

    /// La connexion elle-même (requêtes EWMH de `x11.rs`).
    pub fn conn(&self) -> &RustConnection<FluxBorne> {
        &self.conn
    }

    /// Pose (ou retire) une limite absolue aux attentes du serveur : l'échéance de l'action.
    pub fn borner(&self, limite: Option<Instant>) {
        *self
            .conn
            .stream()
            .limite
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = limite;
    }

    /// Un atome (mis en cache).
    pub fn atome(&self, nom: &'static str) -> Result<u32, String> {
        if let Some(a) = self
            .atomes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(nom)
        {
            return Ok(*a);
        }
        let a = self
            .conn
            .intern_atom(false, nom.as_bytes())
            .map_err(x("atome"))?
            .reply()
            .map_err(x("atome"))?
            .atom;
        self.atomes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(nom, a);
        Ok(a)
    }

    /// Tout ce qui précède a été traité par le serveur (aller-retour `GetInputFocus`).
    pub fn synchroniser(&self) -> Result<(), String> {
        self.conn
            .get_input_focus()
            .map_err(x("synchronisation"))?
            .reply()
            .map_err(x("synchronisation"))?;
        Ok(())
    }

    /// La position réelle du pointeur.
    pub fn pointeur(&self) -> Result<(i32, i32), String> {
        let r = self
            .conn
            .query_pointer(self.racine)
            .map_err(x("pointeur"))?
            .reply()
            .map_err(x("pointeur"))?;
        Ok((r.root_x as i32, r.root_y as i32))
    }

    fn faux(&self, type_: u8, detail: u8, px: i16, py: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(type_, detail, 0, self.racine, px, py, 0)
            .map_err(x("XTest"))?;
        Ok(())
    }

    /// Pointeur en (x, y) écran (mouvement absolu), sans synchroniser.
    pub fn bouger(&self, px: i32, py: i32) -> Result<(), String> {
        let (px, py) = (
            px.clamp(0, (self.largeur - 1).max(0)),
            py.clamp(0, (self.hauteur - 1).max(0)),
        );
        self.faux(xproto::MOTION_NOTIFY_EVENT, 0, px as i16, py as i16)
    }

    /// Appui (`true`) ou relâchement d'un bouton (1 gauche, 2 milieu, 3 droit, 4-7 molette).
    pub fn bouton(&self, b: u8, appui: bool) -> Result<(), String> {
        let t = if appui {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        self.faux(t, b, 0, 0)
    }

    /// Appui ou relâchement d'une touche (keycode).
    pub fn touche(&self, kc: u8, appui: bool) -> Result<(), String> {
        let t = if appui {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.faux(t, kc, 0, 0)
    }

    fn xkb_pret(&self) -> Result<(), String> {
        if self.xkb.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let r = self
            .conn
            .xkb_use_extension(1, 0)
            .map_err(x("XKB"))?
            .reply()
            .map_err(x("XKB"))?;
        if !r.supported {
            return Err("extension XKB non prise en charge".into());
        }
        self.xkb.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// L'état XKB du clavier cœur à l'instant.
    pub fn etat_clavier(&self) -> Result<EtatClavier, String> {
        self.xkb_pret()?;
        let s = self
            .conn
            .xkb_get_state(u16::from(xkb::ID::USE_CORE_KBD))
            .map_err(x("état XKB"))?
            .reply()
            .map_err(x("état XKB"))?;
        Ok(EtatClavier {
            groupe: u8::from(s.group),
            verrouilles: u16::from(s.locked_mods),
            tenus: u16::from(s.base_mods),
            accroches: u16::from(s.latched_mods),
        })
    }

    /// La table XKB entière (types, symboles, modificateurs) et l'état : de quoi planifier une frappe.
    pub fn lire_clavier(&self) -> Result<Clavier, String> {
        let etat = self.etat_clavier()?;
        let parties = xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS | xkb::MapPart::MODIFIER_MAP;
        let r = self
            .conn
            .xkb_get_map(
                u16::from(xkb::ID::USE_CORE_KBD),
                parties,
                0u16.into(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0u16.into(),
                0,
                0,
                0,
                0,
                0,
                0,
            )
            .map_err(x("table XKB"))?
            .reply()
            .map_err(x("table XKB"))?;
        let types = r
            .map
            .types_rtrn
            .unwrap_or_default()
            .into_iter()
            .map(|t| TypeTouche {
                masque: u16::from(t.mods_mask),
                niveaux: t.num_levels,
                entrees: t
                    .map
                    .iter()
                    .filter(|e| e.active)
                    .map(|e| [u16::from(e.mods_mask), e.level as u16])
                    .collect(),
            })
            .collect();
        let mut touches = vec![];
        for (i, m) in r.map.syms_rtrn.unwrap_or_default().into_iter().enumerate() {
            let kc = r.first_key_sym as usize + i;
            if kc > 255 || m.syms.iter().all(|s| *s == 0) {
                continue;
            }
            let n = (m.group_info & 0x0f) as usize;
            touches.push(Touche {
                kc: kc as u8,
                info: m.group_info,
                largeur: m.width,
                types: m.kt_index[..n.min(4)].to_vec(),
                syms: m.syms,
            });
        }
        let modmap = r
            .map
            .modmap_rtrn
            .unwrap_or_default()
            .into_iter()
            .map(|k| [k.keycode as u16, u16::from(k.mods)])
            .collect();
        Ok(Clavier {
            min: r.min_key_code,
            max: r.max_key_code,
            etat,
            types,
            touches,
            modmap,
        })
    }

    /// Lie un keysym à un keycode libre (deux colonnes identiques : insensible à Maj), sans synchroniser.
    pub fn attribuer(&self, kc: u8, keysym: u32) -> Result<(), String> {
        self.conn
            .change_keyboard_mapping(1, kc, 2, &[keysym, keysym])
            .map_err(x("table clavier"))?;
        Ok(())
    }

    /// Rend un keycode emprunté à `NoSymbol`, sans synchroniser.
    pub fn restituer(&self, kc: u8) -> Result<(), String> {
        self.conn
            .change_keyboard_mapping(1, kc, 2, &[0, 0])
            .map_err(x("table clavier"))?;
        Ok(())
    }

    /// Les deux premiers symboles d'un keycode (table cœur), pour savoir si un emprunt est toujours le nôtre.
    pub fn symboles(&self, kc: u8) -> Result<Vec<u32>, String> {
        let r = self
            .conn
            .get_keyboard_mapping(kc, 1)
            .map_err(x("table clavier"))?
            .reply()
            .map_err(x("table clavier"))?;
        Ok(r.keysyms)
    }

    /// Aller-retour `_NET_WM_PING` avec une fenêtre cliente : quand elle répond, elle a traité (et traduit) tous
    /// les événements reçus avant. `Ok(None)` : la fenêtre ne l'annonce pas dans `WM_PROTOCOLS` ; `Ok(Some(false))` :
    /// pas de réponse dans le délai.
    pub fn ping(&self, wid: u32, delai: Duration) -> Result<Option<bool>, String> {
        let protocoles = self.atome("WM_PROTOCOLS")?;
        let ping = self.atome("_NET_WM_PING")?;
        let p = self
            .conn
            .get_property(false, wid, protocoles, AtomEnum::ATOM, 0, 64)
            .map_err(x("WM_PROTOCOLS"))?
            .reply()
            .map_err(x("WM_PROTOCOLS"))?;
        let annonce = p
            .value32()
            .map(|mut it| it.any(|a| a == ping))
            .unwrap_or(false);
        if !annonce {
            return Ok(None);
        }
        {
            let mut ecoute = self
                .racine_ecoutee
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !*ecoute {
                // La réponse est renvoyée à la racine avec SubstructureNotify|SubstructureRedirect : écouter le
                // premier suffit (le second n'appartient qu'au gestionnaire de fenêtres).
                self.conn
                    .change_window_attributes(
                        self.racine,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
                    )
                    .map_err(x("écoute de la racine"))?
                    .check()
                    .map_err(x("écoute de la racine"))?;
                *ecoute = true;
            }
        }
        // Une marque propre à cet aller-retour (le gestionnaire de fenêtres ignore un écho qu'il n'a pas demandé).
        let marque = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(1)
            & 0x7fff_ffff) as u32
            | 1;
        let ev = ClientMessageEvent::new(32, wid, protocoles, [ping, marque, wid, 0, 0]);
        self.conn
            .send_event(false, wid, EventMask::NO_EVENT, ev)
            .map_err(x("ping"))?;
        self.conn.flush().map_err(x("ping"))?;
        let fin = Instant::now() + delai;
        loop {
            while let Some(e) = self.conn.poll_for_event().map_err(x("ping"))? {
                if let Event::ClientMessage(m) = e {
                    let d = m.data.as_data32();
                    if m.type_ == protocoles && d[0] == ping && d[1] == marque && d[2] == wid {
                        return Ok(Some(true));
                    }
                }
            }
            if Instant::now() >= fin {
                return Ok(Some(false));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// La table du clavier, telle que XKB la décrit (sérialisable : les tests la rechargent depuis un enregistrement).

/// L'état XKB : groupe effectif (0 à 3) et modificateurs réels verrouillés, tenus (touches enfoncées) et accrochés.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EtatClavier {
    pub groupe: u8,
    pub verrouilles: u16,
    pub tenus: u16,
    pub accroches: u16,
}

/// Un type de touche : quels modificateurs comptent (`masque`) et quel niveau donne chaque combinaison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeTouche {
    pub masque: u16,
    pub niveaux: u8,
    /// `[modificateurs, niveau]` des entrées actives.
    pub entrees: Vec<[u16; 2]>,
}

impl TypeTouche {
    /// Le niveau produit par un état de modificateurs (règle XKB : entrée dont le masque égale l'état masqué).
    pub fn niveau(&self, mods: u16) -> usize {
        let m = mods & self.masque;
        self.entrees
            .iter()
            .find(|e| e[0] == m)
            .map(|e| e[1] as usize)
            .unwrap_or(0)
    }
}

/// Les symboles d'un keycode : `syms[groupe * largeur + niveau]`, un type par groupe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Touche {
    pub kc: u8,
    /// Nombre de groupes (bits 0-3) et règle hors plage (bits 6-7 : 0 boucler, 0x40 borner, 0x80 rediriger).
    pub info: u8,
    pub largeur: u8,
    pub types: Vec<u8>,
    pub syms: Vec<u32>,
}

impl Touche {
    fn nb_groupes(&self) -> usize {
        ((self.info & 0x0f) as usize).min(self.types.len())
    }

    /// Le groupe réellement utilisé par cette touche quand le groupe effectif est `g`.
    pub fn groupe(&self, g: u8) -> Option<usize> {
        let n = self.nb_groupes();
        if n == 0 {
            return None;
        }
        let g = g as usize;
        if g < n {
            return Some(g);
        }
        Some(match self.info & 0xc0 {
            0x40 => n - 1,
            0x80 => {
                let cible = ((self.info >> 4) & 0x03) as usize;
                if cible < n {
                    cible
                } else {
                    0
                }
            }
            _ => g % n,
        })
    }

    pub fn sym(&self, g: usize, niveau: usize) -> u32 {
        self.syms
            .get(g * self.largeur as usize + niveau)
            .copied()
            .unwrap_or(0)
    }
}

/// Toute la table et l'état au moment de la lecture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clavier {
    pub min: u8,
    pub max: u8,
    pub etat: EtatClavier,
    pub types: Vec<TypeTouche>,
    /// Seulement les keycodes qui portent au moins un symbole.
    pub touches: Vec<Touche>,
    /// `[keycode, modificateurs réels]`.
    pub modmap: Vec<[u16; 2]>,
}

/// Comment produire un symbole : la touche et les touches de modification à tenir pendant l'appui.
/// `Debug` opaque : un plan de frappe EST le texte (keycodes et symboles), il ne s'affiche jamais (S5).
#[derive(Clone, PartialEq, Eq)]
pub struct Appui {
    pub kc: u8,
    /// Keycodes des modificateurs à tenir (Maj, AltGr), dans l'ordre d'appui.
    pub modificateurs: Vec<u8>,
}

/// Un pas de frappe : une touche de la disposition, ou un symbole à prêter à un keycode libre (`Debug` opaque).
#[derive(Clone, PartialEq, Eq)]
pub enum Frappe {
    Appui(Appui),
    Emprunt(u32),
}

/// Un caractère (ou deux pour `\r\n`) et sa frappe (`None` : rien à frapper, `\r` d'un `\r\n`).
#[derive(Clone, PartialEq, Eq)]
pub struct Pas {
    pub caracteres: usize,
    pub frappe: Option<Frappe>,
}

impl std::fmt::Debug for Appui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Appui(<touche masquée>, {} modificateur(s))",
            self.modificateurs.len()
        )
    }
}

impl std::fmt::Debug for Frappe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Frappe::Appui(a) => write!(f, "{a:?}"),
            Frappe::Emprunt(_) => write!(f, "Emprunt(<symbole masqué>)"),
        }
    }
}

impl std::fmt::Debug for Pas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Pas({} caractère(s), {:?})",
            self.caracteres, self.frappe
        )
    }
}

/// Ce qu'on cherche : un caractère (comparé par sa valeur Unicode, pavé numérique exclu) ou un keysym exact.
#[derive(Clone, Copy, Debug)]
enum Recherche {
    Caractere(char),
    Keysym(u32),
}

impl Clavier {
    fn mods_de(&self, kc: u8) -> u16 {
        self.modmap
            .iter()
            .filter(|m| m[0] == kc as u16)
            .fold(0, |a, m| a | m[1])
    }

    /// La touche qui produit ce modificateur (keysym au niveau 1 du groupe 1, modificateur réel dans la table) et le
    /// masque réel qu'elle pose.
    pub fn modificateur(&self, keysym: u32) -> Option<(u8, u16)> {
        let mut meilleur: Option<(u8, u16)> = None;
        for t in &self.touches {
            if t.nb_groupes() == 0 || !(0..t.nb_groupes()).any(|g| t.sym(g, 0) == keysym) {
                continue;
            }
            let m = self.mods_de(t.kc);
            if m == 0 {
                continue;
            }
            if meilleur.map(|(kc, _)| t.kc < kc).unwrap_or(true) {
                meilleur = Some((t.kc, m));
            }
        }
        meilleur
    }

    /// Les keycodes sans aucun symbole ni modificateur : prêtables le temps d'une frappe (jamais le 8).
    pub fn libres(&self) -> Vec<u8> {
        let pris: HashSet<u8> = self.touches.iter().map(|t| t.kc).collect();
        let modifs: HashSet<u16> = self.modmap.iter().map(|m| m[0]).collect();
        (self.min.max(9)..=self.max)
            .filter(|kc| !pris.contains(kc) && !modifs.contains(&(*kc as u16)))
            .collect()
    }

    /// Les combinaisons de modificateurs essayées pour atteindre un niveau : rien, Maj, AltGr, Maj+AltGr.
    fn combinaisons(&self) -> Vec<(Vec<u8>, u16)> {
        let mut c = vec![(vec![], 0u16)];
        let maj = self.modificateur(ks::SHIFT_L);
        let n3 = self.modificateur(ks::ISO_LEVEL3_SHIFT);
        if let Some((kc, m)) = maj {
            c.push((vec![kc], m));
        }
        if let Some((kc, m)) = n3 {
            c.push((vec![kc], m));
        }
        if let (Some((k1, m1)), Some((k2, m2))) = (maj, n3) {
            c.push((vec![k1, k2], m1 | m2));
        }
        c
    }

    fn correspond(sym: u32, r: Recherche) -> bool {
        if sym == 0 {
            return false;
        }
        match r {
            Recherche::Keysym(k) => sym == k,
            Recherche::Caractere(ch) => {
                let s = xkeysym::Keysym::new(sym);
                !s.is_keypad_key() && !s.is_private_keypad_key() && s.key_char() == Some(ch)
            }
        }
    }

    /// La touche et les modificateurs les moins nombreux qui produisent ce symbole dans le groupe effectif, compte
    /// tenu des modificateurs verrouillés (et de `en_plus`, tenus par l'appelant : `ctrl+…`).
    fn chercher(&self, r: Recherche, en_plus: u16) -> Option<Appui> {
        let combis = self.combinaisons();
        let mut meilleur: Option<(usize, u8, Vec<u8>)> = None;
        for t in &self.touches {
            let Some(g) = t.groupe(self.etat.groupe) else {
                continue;
            };
            let Some(ty) = t.types.get(g).and_then(|i| self.types.get(*i as usize)) else {
                continue;
            };
            let niveaux = (ty.niveaux as usize).min(t.largeur as usize);
            for niveau in 0..niveaux {
                if !Self::correspond(t.sym(g, niveau), r) {
                    continue;
                }
                for (kcs, m) in &combis {
                    if ty.niveau(m | en_plus | self.etat.verrouilles) != niveau {
                        continue;
                    }
                    let cout = kcs.len();
                    let mieux = match &meilleur {
                        None => true,
                        Some((c, kc, _)) => cout < *c || (cout == *c && t.kc < *kc),
                    };
                    if mieux {
                        meilleur = Some((cout, t.kc, kcs.clone()));
                    }
                }
            }
        }
        meilleur.map(|(_, kc, modificateurs)| Appui { kc, modificateurs })
    }

    /// Le plan d'un keysym exact (touches nommées : `Return`, `F5`, `ctrl+l`…).
    pub fn plan_keysym(&self, keysym: u32, en_plus: u16) -> Frappe {
        match self.chercher(Recherche::Keysym(keysym), en_plus) {
            Some(a) => Frappe::Appui(a),
            None => Frappe::Emprunt(keysym),
        }
    }

    /// Ce qui empêche une frappe fidèle : une touche tenue ou accrochée par quelqu'un, ou Verr. Maj.
    pub fn obstacle(&self) -> Option<String> {
        obstacle(&self.etat)
    }
}

/// Ce qui empêche une frappe fidèle dans cet état du clavier.
pub fn obstacle(e: &EtatClavier) -> Option<String> {
    if e.tenus != 0 {
        return Some(format!(
            "une touche de modification est tenue (masque {:#x}) : quelqu'un tient le clavier",
            e.tenus
        ));
    }
    if e.accroches != 0 {
        return Some(format!(
            "un modificateur est accroché (masque {:#x}, touches rémanentes)",
            e.accroches
        ));
    }
    if e.verrouilles & masque::LOCK != 0 {
        return Some(
            "verrouillage des majuscules actif : la frappe serait déformée (`ecran touche Caps_Lock` pour l'ôter)"
                .into(),
        );
    }
    None
}

/// Ce qui empêche des combinaisons (`touche`) : une touche tenue ou accrochée par quelqu'un. Verr. Maj n'en est pas
/// un : le plan d'un keysym en tient compte, et `touche Caps_Lock` doit rester possible pour l'ôter.
pub fn obstacle_touches(e: &EtatClavier) -> Option<String> {
    let mut sans_verrou = *e;
    sans_verrou.verrouilles = 0;
    obstacle(&sans_verrou)
}

/// Le plan d'un texte, caractère par caractère. Refuse un caractère de contrôle autre que `\n`, `\t`, `\r`.
pub fn planifier(texte: &str, clavier: &Clavier) -> Result<Vec<Pas>, String> {
    let mut pas = vec![];
    let mut it = texte.chars().peekable();
    while let Some(c) = it.next() {
        let frappe = match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                    pas.push(Pas {
                        caracteres: 2,
                        frappe: Some(clavier.plan_keysym(ks::RETURN, 0)),
                    });
                    continue;
                }
                clavier.plan_keysym(ks::RETURN, 0)
            }
            '\n' => clavier.plan_keysym(ks::RETURN, 0),
            '\t' => clavier.plan_keysym(ks::TAB, 0),
            c if c.is_control() => {
                return Err(format!(
                    "caractère de contrôle U+{:04X} : non tapable",
                    c as u32
                ))
            }
            c => match clavier.chercher(Recherche::Caractere(c), 0) {
                Some(a) => Frappe::Appui(a),
                None => {
                    let k = xkeysym::Keysym::from_char(c);
                    if k == xkeysym::NO_SYMBOL {
                        return Err(format!("caractère U+{:04X} sans symbole X11", c as u32));
                    }
                    Frappe::Emprunt(k.raw())
                }
            },
        };
        pas.push(Pas {
            caracteres: 1,
            frappe: Some(frappe),
        });
    }
    Ok(pas)
}

/// Découpe le plan en segments dont les symboles empruntés DISTINCTS tiennent dans `libres` keycodes.
pub fn segments(pas: &[Pas], libres: usize) -> Result<Vec<std::ops::Range<usize>>, String> {
    let mut out = vec![];
    let mut debut = 0;
    let mut vus: HashSet<u32> = HashSet::new();
    for (i, p) in pas.iter().enumerate() {
        if let Some(Frappe::Emprunt(k)) = &p.frappe {
            if libres == 0 {
                return Err(
                    "caractère absent de la disposition et aucun keycode libre à lui prêter".into(),
                );
            }
            if !vus.contains(k) && vus.len() == libres {
                out.push(debut..i);
                debut = i;
                vus.clear();
            }
            vus.insert(*k);
        }
    }
    if debut < pas.len() || out.is_empty() {
        out.push(debut..pas.len());
    }
    Ok(out)
}

/// Les symboles empruntés d'un segment, sans doublon, dans l'ordre d'apparition.
pub fn emprunts_de(pas: &[Pas]) -> Vec<u32> {
    let mut v: Vec<u32> = vec![];
    for p in pas {
        if let Some(Frappe::Emprunt(k)) = &p.frappe {
            if !v.contains(k) {
                v.push(*k);
            }
        }
    }
    v
}

// ---------------------------------------------------------------------------------------------------------------
// Les emprunts de keycodes, notés dans un fichier pour être rendus même après un arrêt brutal.

/// Les keycodes prêtés pendant une frappe. Rendus par [`Emprunts::rendre`] (après l'accusé de l'application), et
/// à défaut au `Drop`.
pub struct Emprunts<'a> {
    x: &'a ConnexionX,
    fichier: Option<PathBuf>,
    libres: Vec<u8>,
    liens: Vec<(u8, u32)>,
}

impl<'a> Emprunts<'a> {
    pub fn nouveau(x: &'a ConnexionX, libres: Vec<u8>, fichier: Option<PathBuf>) -> Self {
        Emprunts {
            x,
            fichier,
            libres,
            liens: vec![],
        }
    }

    fn noter(&self) {
        let Some(f) = &self.fichier else {
            return;
        };
        if self.liens.is_empty() {
            let _ = std::fs::remove_file(f);
            return;
        }
        let s: String = self
            .liens
            .iter()
            .map(|(kc, k)| format!("{kc} {k}\n"))
            .collect();
        let tmp = f.with_extension(format!("tmp.{}", std::process::id()));
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, f);
        }
    }

    /// Lie ces symboles à des keycodes libres (tous ceux d'avant sont rendus d'abord) ; synchronise.
    pub fn lier(&mut self, symboles: &[u32]) -> Result<HashMap<u32, u8>, String> {
        if symboles.len() > self.libres.len() {
            return Err(format!(
                "{} symboles à prêter pour {} keycodes libres",
                symboles.len(),
                self.libres.len()
            ));
        }
        self.rendre()?;
        let mut table = HashMap::new();
        for (k, kc) in symboles.iter().zip(self.libres.iter()) {
            self.liens.push((*kc, *k));
            self.noter();
            self.x.attribuer(*kc, *k)?;
            table.insert(*k, *kc);
        }
        self.x.synchroniser()?;
        Ok(table)
    }

    /// Rend tous les keycodes prêtés ; synchronise.
    pub fn rendre(&mut self) -> Result<(), String> {
        if self.liens.is_empty() {
            return Ok(());
        }
        let mut erreur = None;
        for (kc, _) in &self.liens {
            if let Err(e) = self.x.restituer(*kc) {
                erreur.get_or_insert(e);
            }
        }
        if let Err(e) = self.x.synchroniser() {
            erreur.get_or_insert(e);
        }
        match erreur {
            None => {
                self.liens.clear();
                self.noter();
                Ok(())
            }
            Some(e) => Err(e),
        }
    }
}

impl Drop for Emprunts<'_> {
    fn drop(&mut self) {
        let _ = self.rendre();
    }
}

/// Après un arrêt brutal : rend les keycodes notés dans `fichier` qui portent encore NOTRE symbole.
pub fn reparer_emprunts(x: &ConnexionX, fichier: &Path) -> Result<usize, String> {
    let Ok(s) = std::fs::read_to_string(fichier) else {
        return Ok(0);
    };
    let mut rendus = 0;
    for l in s.lines() {
        let mut it = l.split_whitespace();
        let (Some(kc), Some(k)) = (
            it.next().and_then(|v| v.parse::<u8>().ok()),
            it.next().and_then(|v| v.parse::<u32>().ok()),
        ) else {
            continue;
        };
        if x.symboles(kc)?.first() == Some(&k) {
            x.restituer(kc)?;
            rendus += 1;
        }
    }
    x.synchroniser()?;
    let _ = std::fs::remove_file(fichier);
    Ok(rendus)
}

// ---------------------------------------------------------------------------------------------------------------
// Les noms de touches à la manière de xdotool : `Return`, `ctrl+l`, `alt+F4`, `F5`, `Escape`, `Tab`, `U20AC`, `é`.

fn table_des_noms() -> &'static HashMap<String, u32> {
    static T: OnceLock<HashMap<String, u32>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = HashMap::new();
        for raw in (0u32..=0xffff).chain(0x1008_fe00..=0x1008_ffff) {
            if let Some(n) = xkeysym::Keysym::new(raw).name() {
                let n = n
                    .strip_prefix("XK_")
                    .map(str::to_string)
                    .or_else(|| n.strip_prefix("XF86XK_").map(|r| format!("XF86{r}")));
                if let Some(n) = n {
                    t.entry(n).or_insert(raw);
                }
            }
        }
        t
    })
}

fn table_minuscule() -> &'static HashMap<String, u32> {
    static T: OnceLock<HashMap<String, u32>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = HashMap::new();
        for (n, k) in table_des_noms() {
            t.entry(n.to_lowercase()).or_insert(*k);
        }
        t
    })
}

/// Les alias de xdotool et les noms courants (insensibles à la casse).
fn alias(nom: &str) -> Option<u32> {
    Some(match nom.to_lowercase().as_str() {
        "ctrl" | "control" | "ctl" | "control_l" => ks::CONTROL_L,
        "shift" | "maj" => ks::SHIFT_L,
        "alt" => ks::ALT_L,
        "meta" => ks::META_L,
        "super" | "win" | "windows" | "cmd" => ks::SUPER_L,
        "altgr" | "alt_gr" => ks::ISO_LEVEL3_SHIFT,
        "enter" | "entree" | "entrée" | "return" => ks::RETURN,
        "esc" | "echap" | "échap" => 0xff1b,
        "del" | "suppr" => ks::DELETE,
        "backspace" | "retour" => ks::BACKSPACE,
        "ins" | "inser" => 0xff63,
        "pageup" | "page_up" | "pgup" | "prior" => 0xff55,
        "pagedown" | "page_down" | "pgdn" | "next" => 0xff56,
        "space" | "espace" => 0x20,
        "tab" => ks::TAB,
        "menu" => 0xff67,
        _ => return None,
    })
}

/// Le keysym d'un nom de touche xdotool. `None` : nom inconnu.
pub fn keysym_de_nom(nom: &str) -> Option<u32> {
    let nom = nom.trim();
    if nom.is_empty() {
        return None;
    }
    let mut cs = nom.chars();
    if let (Some(c), None) = (cs.next(), cs.next()) {
        let k = xkeysym::Keysym::from_char(c);
        return (k != xkeysym::NO_SYMBOL).then_some(k.raw());
    }
    if let Some(k) = alias(nom) {
        return Some(k);
    }
    if let Some(k) = table_des_noms().get(nom) {
        return Some(*k);
    }
    // `U20AC`, `U+20AC` : un point de code ; `0xff0d` : un keysym brut.
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    if let Some(h) = nom
        .strip_prefix("U+")
        .or_else(|| nom.strip_prefix('U'))
        .and_then(hex)
    {
        return char::from_u32(h).map(|c| xkeysym::Keysym::from_char(c).raw());
    }
    if let Some(h) = nom
        .strip_prefix("0x")
        .or_else(|| nom.strip_prefix("0X"))
        .and_then(hex)
    {
        return Some(h);
    }
    table_minuscule().get(&nom.to_lowercase()).copied()
}

/// Une combinaison `ctrl+shift+t` : les modificateurs (keysyms) et la touche finale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Combo {
    pub modificateurs: Vec<u32>,
    pub touche: u32,
}

fn est_modificateur(k: u32) -> bool {
    xkeysym::Keysym::new(k).is_modifier_key() || k == ks::ISO_LEVEL3_SHIFT
}

/// Analyse un combo xdotool. `+` seul (ou en fin, `ctrl++`) désigne la touche « plus ».
pub fn analyser_combo(s: &str) -> Result<Combo, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("touche vide".into());
    }
    let mut morceaux: Vec<&str> = if s == "+" {
        vec!["+"]
    } else if let Some(debut) = s.strip_suffix("++") {
        let mut v: Vec<&str> = debut.split('+').collect();
        v.push("+");
        v
    } else {
        s.split('+').collect()
    };
    if morceaux.iter().any(|m| m.trim().is_empty()) {
        return Err(format!("combinaison mal formée : « {s} »"));
    }
    let derniere = morceaux.pop().unwrap_or_default();
    let touche =
        keysym_de_nom(derniere).ok_or_else(|| format!("nom de touche inconnu : « {derniere} »"))?;
    let mut modificateurs = vec![];
    for m in morceaux {
        let k = keysym_de_nom(m).ok_or_else(|| format!("modificateur inconnu : « {m} »"))?;
        if !est_modificateur(k) {
            return Err(format!("« {m} » n'est pas un modificateur (dans « {s} »)"));
        }
        modificateurs.push(k);
    }
    Ok(Combo {
        modificateurs,
        touche,
    })
}

/// Les modificateurs de `--avec` (`ctrl`, `shift`, `alt`, `super`, `ctrl+shift`) en keysyms.
pub fn modificateurs_de(noms: &[String]) -> Result<Vec<u32>, String> {
    let mut v = vec![];
    for n in noms {
        for m in n.split('+').filter(|m| !m.trim().is_empty()) {
            let k = keysym_de_nom(m).ok_or_else(|| format!("modificateur inconnu : « {m} »"))?;
            if !est_modificateur(k) {
                return Err(format!("« {m} » n'est pas un modificateur"));
            }
            if !v.contains(&k) {
                v.push(k);
            }
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La table XKB du banc (Xvfb + `setxkbmap fr latin9`, celle du poste), enregistrée par
    /// `enregistrer_le_clavier_du_banc` le 11/11/2026.
    fn fr_latin9() -> Clavier {
        serde_json::from_str(include_str!("donnees/clavier-fr-latin9.json"))
            .expect("table enregistrée lisible")
    }

    fn appui(c: &Clavier, ch: char) -> Option<Appui> {
        c.chercher(Recherche::Caractere(ch), 0)
    }

    #[test]
    fn la_table_enregistree_est_celle_d_un_azerty() {
        let c = fr_latin9();
        assert_eq!(c.etat.groupe, 0);
        // a sur la touche 24 (AZERTY), q sur 38, sans modificateur.
        assert_eq!(
            appui(&c, 'a').map(|a| (a.kc, a.modificateurs.len())),
            Some((24, 0))
        );
        assert_eq!(
            appui(&c, 'q').map(|a| (a.kc, a.modificateurs.len())),
            Some((38, 0))
        );
        let maj = c.modificateur(ks::SHIFT_L).expect("Maj").0;
        let n3 = c.modificateur(ks::ISO_LEVEL3_SHIFT).expect("AltGr").0;
        // Les chiffres demandent Maj sur un AZERTY ; é, è, à, ç, ù sont directs.
        assert_eq!(appui(&c, '1').map(|a| a.modificateurs), Some(vec![maj]));
        for ch in ['é', 'è', 'à', 'ç', 'ù'] {
            assert_eq!(
                appui(&c, ch).map(|a| a.modificateurs.len()),
                Some(0),
                "{ch} direct"
            );
        }
        // € par AltGr+e, @ par AltGr+à, majuscule par Maj.
        assert_eq!(
            appui(&c, '€').map(|a| (a.kc, a.modificateurs.clone())),
            Some((26, vec![n3]))
        );
        assert_eq!(appui(&c, '@').map(|a| a.modificateurs), Some(vec![n3]));
        assert_eq!(appui(&c, 'A').map(|a| a.modificateurs), Some(vec![maj]));
        assert!(!c.libres().is_empty(), "des keycodes libres à prêter");
    }

    #[test]
    fn plan_d_un_texte_francais_complet() {
        let c = fr_latin9();
        let texte = "àâäçéèêëîïôöùûüÿœæ€«»—…’ Ça coûte 12 € !\n\tFin.";
        let plan = planifier(texte, &c).expect("plan");
        assert_eq!(
            plan.iter().map(|p| p.caracteres).sum::<usize>(),
            texte.chars().count(),
            "chaque caractère est compté une fois"
        );
        let emprunts = emprunts_de(&plan);
        // latin9 porte â ä ê ë î ï ô ö û ü ÿ au niveau 3 ou 4 (AltGr, Maj+AltGr), œ sur la touche ², ’ aussi : seuls le
        // tiret cadratin et les points de suspension manquent et sont prêtés à un keycode libre.
        let attendus: Vec<u32> = ['—', '…']
            .iter()
            .map(|c| xkeysym::Keysym::from_char(*c).raw())
            .collect();
        assert_eq!(emprunts, attendus);
        let n3 = c.modificateur(ks::ISO_LEVEL3_SHIFT).expect("AltGr").0;
        let maj = c.modificateur(ks::SHIFT_L).expect("Maj").0;
        assert_eq!(
            appui(&c, 'â').map(|a| (a.kc, a.modificateurs)),
            Some((24, vec![n3]))
        );
        assert_eq!(
            appui(&c, 'ä').map(|a| (a.kc, a.modificateurs)),
            Some((24, vec![maj, n3]))
        );
        assert_eq!(
            appui(&c, 'œ').map(|a| (a.kc, a.modificateurs.len())),
            Some((49, 0))
        );
        assert!(appui(&c, '’').is_some(), "’ sur la disposition");
        let ret = plan.iter().find(|p| {
            p.caracteres == 1 && matches!(p.frappe, Some(Frappe::Appui(Appui { kc: 36, .. })))
        });
        assert!(ret.is_some(), "\\n frappé par Return (keycode 36)");
        let segs = segments(&plan, c.libres().len()).expect("segments");
        assert_eq!(segs.len(), 1, "tient en un segment");
    }

    #[test]
    fn un_plan_ne_s_affiche_jamais() {
        let c = fr_latin9();
        let plan = planifier("motdepasse—é", &c).expect("plan");
        let d = format!("{plan:?}");
        assert!(
            !d.contains("24") && !d.contains("8212") && !d.contains("0x2014"),
            "{d}"
        );
        assert!(d.contains("masqué"), "{d}");
    }

    #[test]
    fn crlf_compte_deux_caracteres_et_une_touche() {
        let c = fr_latin9();
        let plan = planifier("a\r\nb", &c).expect("plan");
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[1].caracteres, 2);
        assert!(planifier("a\u{7}b", &c).is_err(), "cloche refusée");
    }

    #[test]
    fn segments_respectent_les_keycodes_libres() {
        let e = |k: u32| Pas {
            caracteres: 1,
            frappe: Some(Frappe::Emprunt(k)),
        };
        let d = Pas {
            caracteres: 1,
            frappe: Some(Frappe::Appui(Appui {
                kc: 24,
                modificateurs: vec![],
            })),
        };
        let plan = vec![e(1), d.clone(), e(2), e(1), e(3), d.clone(), e(2), e(4)];
        let s = segments(&plan, 2).expect("segments");
        assert_eq!(s, vec![0..4, 4..7, 7..8]);
        for r in &s {
            assert!(emprunts_de(&plan[r.clone()]).len() <= 2);
        }
        assert_eq!(segments(&plan, 10).expect("un seul"), vec![0..8]);
        assert!(segments(&plan, 0).is_err());
        assert_eq!(segments(&[d], 0).expect("sans emprunt"), vec![0..1]);
        assert_eq!(segments(&[], 3).expect("vide"), vec![0..0]);
    }

    #[test]
    fn verrouillage_et_touches_tenues_empechent_la_frappe() {
        let mut e = EtatClavier::default();
        assert!(obstacle(&e).is_none());
        e.verrouilles = 0x10; // Verr. Num : sans effet hors pavé
        assert!(obstacle(&e).is_none());
        e.verrouilles |= masque::LOCK;
        assert!(obstacle(&e).unwrap_or_default().contains("majuscules"));
        assert!(
            obstacle_touches(&e).is_none(),
            "`touche Caps_Lock` reste possible"
        );
        let e = EtatClavier {
            tenus: masque::SHIFT,
            ..Default::default()
        };
        assert!(obstacle(&e).is_some());
    }

    #[test]
    fn verr_num_ne_change_pas_le_plan_des_chiffres() {
        let mut c = fr_latin9();
        let avant = appui(&c, '1');
        c.etat.verrouilles = 0x10;
        assert_eq!(
            appui(&c, '1'),
            avant,
            "le pavé numérique n'est jamais choisi"
        );
    }

    #[test]
    fn noms_de_touches_xdotool() {
        assert_eq!(keysym_de_nom("Return"), Some(0xff0d));
        assert_eq!(keysym_de_nom("return"), Some(0xff0d));
        assert_eq!(keysym_de_nom("Escape"), Some(0xff1b));
        assert_eq!(keysym_de_nom("Tab"), Some(0xff09));
        assert_eq!(keysym_de_nom("F5"), Some(0xffc2));
        assert_eq!(keysym_de_nom("BackSpace"), Some(0xff08));
        assert_eq!(keysym_de_nom("Page_Up"), Some(0xff55));
        assert_eq!(keysym_de_nom("Next"), Some(0xff56));
        assert_eq!(keysym_de_nom("Home"), Some(0xff50));
        assert_eq!(keysym_de_nom("space"), Some(0x20));
        assert_eq!(keysym_de_nom("a"), Some(0x61));
        assert_eq!(keysym_de_nom("A"), Some(0x41));
        assert_eq!(keysym_de_nom("é"), Some(0xe9));
        assert_eq!(keysym_de_nom("eacute"), Some(0xe9));
        assert_eq!(keysym_de_nom("EuroSign"), Some(0x20ac));
        assert_eq!(keysym_de_nom("U20AC"), Some(0x20ac));
        assert_eq!(keysym_de_nom("KP_Enter"), Some(0xff8d));
        assert_eq!(keysym_de_nom("XF86AudioMute"), Some(0x1008_ff12));
        assert_eq!(keysym_de_nom("pas_une_touche"), None);
    }

    #[test]
    fn vers_le_shell_seulement_echap() {
        let shell = |s: &str| touche_vers_le_shell(&analyser_combo(s).expect(s));
        for s in ["Escape", "Echap"] {
            assert!(shell(s), "{s} referme un menu du shell");
        }
        // Entrée, Tab, les flèches parcourent et ACTIONNENT un menu du shell (« Quitter N fenêtres », Éteindre…) ; une
        // lettre, un espace, un chiffre écriraient (recherche de la vue d'ensemble) ; un raccourci agirait.
        for s in [
            "Return", "KP_Enter", "Tab", "shift+Tab", "ISO_Left_Tab", "Up", "Down", "Left", "Right", "Home", "End",
            "Page_Up", "Page_Down", "a", "space", "1", "BackSpace", "Delete", "ctrl+a", "ctrl+Return", "alt+F4",
            "super", "shift+Escape", "ctrl+Escape", "alt+Escape", "F1", "Menu",
        ] {
            assert!(!shell(s), "{s} ne va pas vers le shell");
        }
    }

    #[test]
    fn combos_xdotool() {
        assert_eq!(
            analyser_combo("ctrl+l"),
            Ok(Combo {
                modificateurs: vec![ks::CONTROL_L],
                touche: 0x6c
            })
        );
        assert_eq!(
            analyser_combo("alt+F4"),
            Ok(Combo {
                modificateurs: vec![ks::ALT_L],
                touche: 0xffc1
            })
        );
        assert_eq!(
            analyser_combo("ctrl+shift+t").map(|c| c.modificateurs),
            Ok(vec![ks::CONTROL_L, ks::SHIFT_L])
        );
        assert_eq!(analyser_combo("ctrl++").map(|c| c.touche), Ok(0x2b));
        assert_eq!(analyser_combo("+").map(|c| c.touche), Ok(0x2b));
        assert_eq!(analyser_combo("super").map(|c| c.touche), Ok(ks::SUPER_L));
        assert!(
            analyser_combo("a+b").is_err(),
            "a n'est pas un modificateur"
        );
        assert!(analyser_combo("ctrl+").is_err(), "touche finale manquante");
        assert!(analyser_combo("ctrl+inconnue").is_err());
        assert!(analyser_combo("").is_err());
        assert_eq!(
            modificateurs_de(&["ctrl+shift".into(), "ctrl".into()]),
            Ok(vec![ks::CONTROL_L, ks::SHIFT_L])
        );
        assert!(modificateurs_de(&["x".into()]).is_err());
    }

    #[test]
    fn combo_ctrl_majuscule_ajoute_maj() {
        let c = fr_latin9();
        let ctrl = c.modificateur(ks::CONTROL_L).expect("Ctrl").1;
        let maj = c.modificateur(ks::SHIFT_L).expect("Maj").0;
        match c.plan_keysym(0x4c, ctrl) {
            Frappe::Appui(a) => assert_eq!(a.modificateurs, vec![maj], "ctrl+L = ctrl+Maj+l"),
            f => panic!("L introuvable : {f:?}"),
        }
        match c.plan_keysym(0xffc2, ctrl) {
            Frappe::Appui(a) => assert!(a.modificateurs.is_empty(), "F5 direct"),
            f => panic!("F5 introuvable : {f:?}"),
        }
    }

    #[test]
    fn groupe_hors_plage_suit_la_regle_de_la_touche() {
        let mut t = Touche {
            kc: 30,
            info: 1,
            largeur: 2,
            types: vec![0],
            syms: vec![0x61, 0x41],
        };
        assert_eq!(t.groupe(0), Some(0));
        assert_eq!(t.groupe(2), Some(0), "boucle");
        t.info = 0x40 | 1;
        assert_eq!(t.groupe(3), Some(0), "bornée");
        t.info = 0;
        assert_eq!(t.groupe(0), None, "sans groupe");
    }

    /// À lancer DANS un banc seulement (jamais l'écran réel) : enregistre la table XKB du banc.
    ///   banc.sh dans 93 env ENREGISTRER_CLAVIER=/chemin.json <binaire de test> --ignored enregistrer
    #[test]
    #[ignore]
    fn enregistrer_le_clavier_du_banc() {
        let d = std::env::var("DISPLAY").expect("DISPLAY");
        let n = crate::milieu::numero_affichage(&d).expect("affichage local");
        assert!(n >= crate::milieu::BANC_MIN, "jamais l'écran réel : {d}");
        let sortie = std::env::var("ENREGISTRER_CLAVIER").expect("ENREGISTRER_CLAVIER");
        let x = ConnexionX::ouvrir(Some(&d)).expect("connexion au banc");
        let c = x.lire_clavier().expect("table");
        std::fs::write(&sortie, serde_json::to_string(&c).expect("json")).expect("écriture");
    }
}
