//! Entrées synthétiques et fenêtres (MODULE « gestes » — agent B). Signatures FIXÉES par le socle.
//!
//! `SendInput` seulement (souris en coordonnées absolues `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, normalisées
//! sur l'écran virtuel `SM_XVIRTUALSCREEN…` ; clavier : texte en `KEYEVENTF_UNICODE` caractère par caractère — accents
//! et emoji compris, indépendant de la disposition —, touches nommées en codes virtuels). Le service est « Per-Monitor
//! DPI aware v2 » : tout est en pixels physiques.
//!
//! `stop` est consulté entre chaque événement (trajet `lent` de ~2 s, chaque caractère, chaque touche) : s'il rend
//! vrai, on s'arrête net et on dit combien est parti. Les entrées injectées portent le drapeau `LLMHF_INJECTED` /
//! `LLKHF_INJECTED` : la vigie du module poste les distingue de la vraie souris de l'utilisateur. Chacune porte en plus
//! [`SIGNATURE_INJECTION`] dans `dwExtraInfo` : la vigie distingue les NÔTRES de celles d'un logiciel de prise en
//! main à distance.
//!
//! Noms de touches acceptés (ceux de xdotool, que les agents connaissent) : Return, Enter, Tab, Escape, BackSpace,
//! Delete, Insert, Home, End, Page_Up, Prior, Page_Down, Next, Up, Down, Left, Right, F1…F24, space, Menu, Print,
//! Pause, CapsLock (refusé : jamais), lettres et chiffres, ponctuation simple ; modificateurs ctrl, shift, alt,
//! super/win ; combinaisons `ctrl+shift+s`. Un nom inconnu est REFUSÉ avant tout envoi (jamais avalé).
//!
//! Comptes rendus dans [`ErreurEntree`] : pour `taper`, des caractères ; pour `touches`, des combinaisons ; pour
//! `cliquer`, `molette` et `glisser`, les événements de BOUTON ou de MOLETTE (ceux qui atteignent l'application) — le
//! trajet du pointeur n'y compte pas : un STOP pendant le trajet rend `Arrete { envoyes: 0, .. }` (rien n'est parti).
//!
//! Garanties : une touche ou un bouton enfoncé est TOUJOURS relâché (garde [`Tenues`], relâchement au `Drop`, même sur
//! erreur ou STOP) ; une touche de modification déjà tenue (par l'utilisateur ou un autre programme) fait refuser la
//! frappe et le clic avant tout envoi (le geste serait déformé) ; jamais un texte tapé dans un message d'erreur.

#![allow(dead_code)]

use std::thread::sleep;
use std::time::{Duration, Instant};

use ecran_commun::geste::{Bouton, Sens};
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, MapVirtualKeyW, SendInput, VkKeyScanExW, INPUT, INPUT_0,
    INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetAncestor, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
    IsIconic, IsWindow, PeekMessageW, SetForegroundWindow, ShowWindow, GA_ROOT, MSG, PM_NOREMOVE, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE,
};

use crate::modele::Hwnd;

pub use logique::{analyser_combo, modificateurs_de, Combo, Touche, Vk};

/// Signature posée dans `dwExtraInfo` de chaque entrée injectée par le pilote (« PILT »), lue par la vigie.
pub const SIGNATURE_INJECTION: usize = 0x5049_4C54;

/// Un clic : appui tenu, puis écart entre deux clics d'un double / triple (cadence totale bien sous le délai du
/// double-clic de Windows, 500 ms par défaut).
const APPUI: Duration = Duration::from_millis(30);
const ENTRE_CLICS: Duration = Duration::from_millis(70);
/// Après l'arrivée du pointeur : l'application voit le survol avant le bouton.
const POSE: Duration = Duration::from_millis(30);
/// Molette : écart entre deux crans.
const ENTRE_CRANS: Duration = Duration::from_millis(40);
/// Trajet `--lent` : 80 pas de 25 ms (~2 s), accélération et décélération continues.
const PAS_LENT: usize = 80;
const DUREE_PAS_LENT: Duration = Duration::from_millis(25);
/// Glisser : ~20 pas de 30 ms, pauses avant le premier pas et avant le relâchement.
const PAS_GLISSER: usize = 20;
const DUREE_PAS_GLISSER: Duration = Duration::from_millis(30);
const PAUSE_GLISSER: Duration = Duration::from_millis(120);
/// Frappe : une courte pause entre deux caractères, une plus longue tous les 32 (la file de l'application suit).
const ENTRE_CARACTERES: Duration = Duration::from_millis(4);
const SOUFFLE_TOUS_LES: usize = 32;
const SOUFFLE: Duration = Duration::from_millis(20);
/// Une touche nommée : tenue un instant (certaines applis lisent l'état de la touche, pas seulement le message).
const TENUE_TOUCHE: Duration = Duration::from_millis(15);
const ENTRE_COMBOS: Duration = Duration::from_millis(30);
/// `activer` : confirmation par relecture, 1 s au plus en tout.
const CONFIRMATION_ACTIVATION: Duration = Duration::from_secs(1);

/// Pourquoi un geste s'est arrêté.
#[derive(Clone, Debug, PartialEq)]
pub enum ErreurEntree {
    /// Refusé avant tout envoi (touche inconnue, point hors écran…).
    Refuse(String),
    /// STOP vu en route : `envoyes` événements (ou caractères) déjà partis sur `total`.
    Arrete { envoyes: usize, total: usize },
    /// `SendInput` a rendu moins que demandé (bloqué par UIPI : fenêtre d'un processus élevé…).
    Bloque { envoyes: usize, total: usize, raison: String },
}

// ---------------------------------------------------------------------------------------------------------------
// Logique pure (noms de touches, combinaisons, plans) : sans appel système, testée partout.

pub mod logique {
    //! Ce qui se décide sans toucher au système : noms xdotool → codes virtuels, découpe des combinaisons, plan d'un
    //! texte, normalisation des coordonnées absolues, trajet progressif.

    /// Codes virtuels (winuser.h), en clair ici pour que la table se teste sans l'API Windows.
    pub mod vk {
        pub const BACK: u16 = 0x08;
        pub const TAB: u16 = 0x09;
        pub const RETURN: u16 = 0x0D;
        pub const SHIFT: u16 = 0x10;
        pub const CONTROL: u16 = 0x11;
        pub const MENU: u16 = 0x12;
        pub const PAUSE: u16 = 0x13;
        pub const CAPITAL: u16 = 0x14;
        pub const ESCAPE: u16 = 0x1B;
        pub const SPACE: u16 = 0x20;
        pub const PRIOR: u16 = 0x21;
        pub const NEXT: u16 = 0x22;
        pub const END: u16 = 0x23;
        pub const HOME: u16 = 0x24;
        pub const LEFT: u16 = 0x25;
        pub const UP: u16 = 0x26;
        pub const RIGHT: u16 = 0x27;
        pub const DOWN: u16 = 0x28;
        pub const SNAPSHOT: u16 = 0x2C;
        pub const INSERT: u16 = 0x2D;
        pub const DELETE: u16 = 0x2E;
        pub const LWIN: u16 = 0x5B;
        pub const RWIN: u16 = 0x5C;
        pub const APPS: u16 = 0x5D;
        pub const NUMPAD0: u16 = 0x60;
        pub const MULTIPLY: u16 = 0x6A;
        pub const ADD: u16 = 0x6B;
        pub const SEPARATOR: u16 = 0x6C;
        pub const SUBTRACT: u16 = 0x6D;
        pub const DECIMAL: u16 = 0x6E;
        pub const DIVIDE: u16 = 0x6F;
        pub const F1: u16 = 0x70;
        pub const NUMLOCK: u16 = 0x90;
        pub const SCROLL: u16 = 0x91;
        pub const LSHIFT: u16 = 0xA0;
        pub const RSHIFT: u16 = 0xA1;
        pub const LCONTROL: u16 = 0xA2;
        pub const RCONTROL: u16 = 0xA3;
        pub const LMENU: u16 = 0xA4;
        pub const RMENU: u16 = 0xA5;
        pub const BROWSER_BACK: u16 = 0xA6;
        pub const BROWSER_FORWARD: u16 = 0xA7;
        pub const BROWSER_REFRESH: u16 = 0xA8;
        pub const BROWSER_SEARCH: u16 = 0xAA;
        pub const BROWSER_HOME: u16 = 0xAC;
        pub const VOLUME_MUTE: u16 = 0xAD;
        pub const VOLUME_DOWN: u16 = 0xAE;
        pub const VOLUME_UP: u16 = 0xAF;
        pub const MEDIA_NEXT_TRACK: u16 = 0xB0;
        pub const MEDIA_PREV_TRACK: u16 = 0xB1;
        pub const MEDIA_STOP: u16 = 0xB2;
        pub const MEDIA_PLAY_PAUSE: u16 = 0xB3;
        pub const LAUNCH_MAIL: u16 = 0xB4;
    }

    /// Une touche par son code virtuel ; `etendue` : touche du bloc étendu (flèches, Inser, Suppr, Origine, Fin,
    /// Pg. préc./suiv., Ctrl et Alt droits, Windows, Menu, / et Entrée du pavé) → `KEYEVENTF_EXTENDEDKEY`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Vk {
        pub code: u16,
        pub etendue: bool,
    }

    const fn n(code: u16) -> Vk {
        Vk { code, etendue: false }
    }
    const fn e(code: u16) -> Vk {
        Vk { code, etendue: true }
    }

    pub const CTRL: Vk = n(vk::LCONTROL);
    pub const MAJ: Vk = n(vk::LSHIFT);
    pub const ALT: Vk = n(vk::LMENU);
    pub const WIN: Vk = e(vk::LWIN);
    pub const ENTREE: Vk = n(vk::RETURN);
    pub const TABULATION: Vk = n(vk::TAB);

    /// La touche finale d'une combinaison.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Touche {
        /// Une touche du clavier par son code virtuel.
        Vk(Vk),
        /// Un caractère (chiffre, ponctuation, accent, `U20AC`…) : résolu à l'envoi selon la disposition du clavier
        /// de la fenêtre active, ou tapé en Unicode s'il est seul ([`resoudre_caractere`]).
        Caractere(char),
    }

    /// Une combinaison `ctrl+shift+t` : les modificateurs, dans l'ordre d'appui, et la touche finale.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Combo {
        pub modificateurs: Vec<Vk>,
        pub touche: Touche,
    }

    /// Un modificateur (Maj, Ctrl, Alt, Windows), gauche ou droit ?
    pub fn est_modificateur(v: Vk) -> bool {
        matches!(
            v.code,
            vk::SHIFT
                | vk::CONTROL
                | vk::MENU
                | vk::LSHIFT
                | vk::RSHIFT
                | vk::LCONTROL
                | vk::RCONTROL
                | vk::LMENU
                | vk::RMENU
                | vk::LWIN
                | vk::RWIN
        )
    }

    /// Une touche Maj (gauche ou droite) ?
    pub fn est_maj(v: Vk) -> bool {
        matches!(v.code, vk::SHIFT | vk::LSHIFT | vk::RSHIFT)
    }

    /// Le nom lisible d'un modificateur (messages).
    pub fn nom_modificateur(v: Vk) -> &'static str {
        match v.code {
            vk::SHIFT | vk::LSHIFT => "Maj",
            vk::RSHIFT => "Maj droite",
            vk::CONTROL | vk::LCONTROL => "Ctrl",
            vk::RCONTROL => "Ctrl droite",
            vk::MENU | vk::LMENU => "Alt",
            vk::RMENU => "AltGr",
            vk::LWIN | vk::RWIN => "Windows",
            _ => "touche",
        }
    }

    /// Les noms du verrouillage des majuscules : refusés, jamais envoyés.
    fn est_verr_maj(nom_min: &str) -> bool {
        matches!(
            nom_min,
            "capslock" | "caps_lock" | "caps" | "capital" | "verrmaj" | "verr_maj" | "verr.maj" | "shift_lock"
        )
    }

    /// Les caractères nommés à la manière des keysyms X11 (sensible à la casse pour les lettres accentuées).
    fn caractere_nomme(nom: &str) -> Option<char> {
        let exact = match nom {
            "eacute" => Some('é'),
            "Eacute" => Some('É'),
            "egrave" => Some('è'),
            "Egrave" => Some('È'),
            "agrave" => Some('à'),
            "Agrave" => Some('À'),
            "ccedilla" => Some('ç'),
            "Ccedilla" => Some('Ç'),
            "ugrave" => Some('ù'),
            "Ugrave" => Some('Ù'),
            "acircumflex" => Some('â'),
            "ecircumflex" => Some('ê'),
            "icircumflex" => Some('î'),
            "ocircumflex" => Some('ô'),
            "ucircumflex" => Some('û'),
            "ediaeresis" => Some('ë'),
            "idiaeresis" => Some('ï'),
            "udiaeresis" => Some('ü'),
            _ => None,
        };
        if exact.is_some() {
            return exact;
        }
        Some(match nom.to_lowercase().as_str() {
            "plus" => '+',
            "minus" => '-',
            "equal" => '=',
            "comma" => ',',
            "period" => '.',
            "slash" => '/',
            "backslash" => '\\',
            "semicolon" => ';',
            "colon" => ':',
            "apostrophe" | "quoteright" => '\'',
            "quotedbl" => '"',
            "grave" | "quoteleft" => '`',
            "asciitilde" => '~',
            "exclam" => '!',
            "at" => '@',
            "numbersign" => '#',
            "dollar" => '$',
            "percent" => '%',
            "asciicircum" => '^',
            "ampersand" => '&',
            "asterisk" => '*',
            "parenleft" => '(',
            "parenright" => ')',
            "underscore" => '_',
            "bracketleft" => '[',
            "bracketright" => ']',
            "braceleft" => '{',
            "braceright" => '}',
            "bar" => '|',
            "less" => '<',
            "greater" => '>',
            "question" => '?',
            "section" => '§',
            "degree" => '°',
            "sterling" => '£',
            "eurosign" | "euro" => '€',
            "mu" => 'µ',
            "twosuperior" => '²',
            "diaeresis" => '¨',
            _ => return None,
        })
    }

    /// La touche d'un nom xdotool. Erreur : nom inconnu, ou verrouillage des majuscules (jamais).
    pub fn touche_de_nom(nom: &str) -> Result<Touche, String> {
        let nom = nom.trim();
        if nom.is_empty() {
            return Err("touche vide".into());
        }
        let mut cs = nom.chars();
        if let (Some(c), None) = (cs.next(), cs.next()) {
            return Ok(match c {
                ' ' => Touche::Vk(n(vk::SPACE)),
                'a'..='z' => Touche::Vk(n(c.to_ascii_uppercase() as u16)),
                'A'..='Z' => Touche::Vk(n(c as u16)),
                c if c.is_control() => return Err(format!("caractère de contrôle U+{:04X} : nomme la touche", c as u32)),
                c => Touche::Caractere(c),
            });
        }
        let min = nom.to_lowercase();
        if est_verr_maj(&min) {
            return Err(format!(
                "« {nom} » refusée : le verrouillage des majuscules n'est jamais touché (il déformerait toute frappe suivante)"
            ));
        }
        if let Some(v) = touche_nommee(&min) {
            return Ok(Touche::Vk(v));
        }
        if let Some(c) = caractere_nomme(nom) {
            return Ok(Touche::Caractere(c));
        }
        // `U20AC`, `U+20AC` : un point de code.
        if let Some(h) = nom.strip_prefix("U+").or_else(|| nom.strip_prefix('U')) {
            if !h.is_empty() && h.len() <= 6 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return match u32::from_str_radix(h, 16).ok().and_then(char::from_u32) {
                    Some(c) if !c.is_control() => Ok(Touche::Caractere(c)),
                    _ => Err(format!("point de code invalide : « {nom} »")),
                };
            }
        }
        Err(format!("nom de touche inconnu : « {nom} »"))
    }

    /// Les touches nommées (nom en minuscules) : xdotool, puis les noms courants et français.
    fn touche_nommee(min: &str) -> Option<Vk> {
        if let Some(k) = min.strip_prefix('f').and_then(|r| r.parse::<u16>().ok()) {
            return (1..=24).contains(&k).then(|| n(vk::F1 + k - 1));
        }
        if let Some(k) = min.strip_prefix("kp_").and_then(|r| r.parse::<u16>().ok()) {
            return (k <= 9).then(|| n(vk::NUMPAD0 + k));
        }
        Some(match min {
            "return" | "enter" | "entree" | "entrée" | "linefeed" => n(vk::RETURN),
            "kp_enter" => e(vk::RETURN),
            "tab" | "tabulation" => n(vk::TAB),
            "escape" | "esc" | "echap" | "échap" => n(vk::ESCAPE),
            "backspace" | "retour" => n(vk::BACK),
            "delete" | "del" | "suppr" => e(vk::DELETE),
            "insert" | "ins" | "inser" => e(vk::INSERT),
            "home" | "origine" => e(vk::HOME),
            "end" | "fin" => e(vk::END),
            "page_up" | "pageup" | "prior" | "pgup" => e(vk::PRIOR),
            "page_down" | "pagedown" | "next" | "pgdn" => e(vk::NEXT),
            "up" | "haut" => e(vk::UP),
            "down" | "bas" => e(vk::DOWN),
            "left" | "gauche" => e(vk::LEFT),
            "right" | "droite" => e(vk::RIGHT),
            "space" | "espace" => n(vk::SPACE),
            "menu" | "apps" => e(vk::APPS),
            "print" | "sys_req" | "printscreen" | "impr" => e(vk::SNAPSHOT),
            "pause" | "break" => n(vk::PAUSE),
            "scroll_lock" | "scrolllock" => n(vk::SCROLL),
            "num_lock" | "numlock" => e(vk::NUMLOCK),
            "kp_add" => n(vk::ADD),
            "kp_subtract" => n(vk::SUBTRACT),
            "kp_multiply" => n(vk::MULTIPLY),
            "kp_divide" => e(vk::DIVIDE),
            "kp_decimal" => n(vk::DECIMAL),
            "kp_separator" => n(vk::SEPARATOR),
            // Modificateurs.
            "ctrl" | "control" | "ctl" | "control_l" | "ctrl_l" | "lctrl" => n(vk::LCONTROL),
            "control_r" | "ctrl_r" | "rctrl" => e(vk::RCONTROL),
            "shift" | "maj" | "shift_l" | "lshift" => n(vk::LSHIFT),
            "shift_r" | "rshift" => n(vk::RSHIFT),
            "alt" | "alt_l" | "meta" | "meta_l" | "lalt" => n(vk::LMENU),
            "alt_r" | "altgr" | "alt_gr" | "iso_level3_shift" | "ralt" => e(vk::RMENU),
            "super" | "super_l" | "win" | "windows" | "cmd" | "lwin" => e(vk::LWIN),
            "super_r" | "rwin" => e(vk::RWIN),
            // Touches multimédia (noms XF86 de xdotool).
            "xf86audiomute" => e(vk::VOLUME_MUTE),
            "xf86audiolowervolume" => e(vk::VOLUME_DOWN),
            "xf86audioraisevolume" => e(vk::VOLUME_UP),
            "xf86audioplay" | "xf86audiopause" => e(vk::MEDIA_PLAY_PAUSE),
            "xf86audionext" => e(vk::MEDIA_NEXT_TRACK),
            "xf86audioprev" => e(vk::MEDIA_PREV_TRACK),
            "xf86audiostop" => e(vk::MEDIA_STOP),
            "xf86back" => e(vk::BROWSER_BACK),
            "xf86forward" => e(vk::BROWSER_FORWARD),
            "xf86reload" | "xf86refresh" => e(vk::BROWSER_REFRESH),
            "xf86search" => e(vk::BROWSER_SEARCH),
            "xf86homepage" => e(vk::BROWSER_HOME),
            "xf86mail" => e(vk::LAUNCH_MAIL),
            _ => return None,
        })
    }

    /// Analyse une combinaison xdotool. `+` seul (ou en fin, `ctrl++`) désigne la touche « plus ». Une lettre
    /// majuscule ajoute Maj (`ctrl+L` = `ctrl+shift+l`, comme xdotool).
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
        let derniere = morceaux.pop().unwrap_or_default().trim();
        let touche = touche_de_nom(derniere)?;
        let mut modificateurs: Vec<Vk> = vec![];
        for m in morceaux {
            match touche_de_nom(m)? {
                Touche::Vk(v) if est_modificateur(v) => {
                    if !modificateurs.contains(&v) {
                        modificateurs.push(v);
                    }
                }
                _ => return Err(format!("« {} » n'est pas un modificateur (dans « {s} »)", m.trim())),
            }
        }
        let mut cs = derniere.chars();
        if let (Some(c), None) = (cs.next(), cs.next()) {
            if c.is_ascii_uppercase() && !modificateurs.iter().any(|m| est_maj(*m)) {
                modificateurs.push(MAJ);
            }
        }
        Ok(Combo { modificateurs, touche })
    }

    /// Les modificateurs de `--avec` (`ctrl`, `shift`, `alt`, `super`, `ctrl+shift`), sans doublon.
    pub fn modificateurs_de(noms: &[String]) -> Result<Vec<Vk>, String> {
        let mut v = vec![];
        for nom in noms {
            for m in nom.split('+').filter(|m| !m.trim().is_empty()) {
                match touche_de_nom(m) {
                    Ok(Touche::Vk(k)) if est_modificateur(k) => {
                        if !v.contains(&k) {
                            v.push(k);
                        }
                    }
                    Ok(_) => return Err(format!("« {} » n'est pas un modificateur (--avec)", m.trim())),
                    Err(e) => return Err(format!("--avec : {e}")),
                }
            }
        }
        Ok(v)
    }

    /// Le plan d'une combinaison, une fois la disposition du clavier connue.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Plan {
        /// Appuyer les modificateurs dans l'ordre, la touche, puis tout relâcher à l'envers.
        Touches { modificateurs: Vec<Vk>, touche: Vk },
        /// Un caractère seul, tapé en Unicode (indépendant de la disposition et du verrouillage des majuscules).
        Unicode(char),
    }

    /// Résout une combinaison. `scan` : ce que la disposition du clavier dit du caractère (`VkKeyScanExW` : code
    /// virtuel et état — 1 Maj, 2 Ctrl, 4 Alt), `None` s'il n'y est pas ; `verr_maj` : verrouillage actif.
    ///
    /// Règles : un chiffre avec Ctrl / Alt / Windows est la touche du chiffre (`ctrl+1` = premier onglet, quelle que
    /// soit la disposition) ; un caractère seul (ou avec Maj seulement) absent de la disposition, ou qui y demande
    /// AltGr, ou sous verrouillage des majuscules, part en Unicode ; avec Ctrl / Alt / Windows, il doit exister tel
    /// quel sur la disposition, sinon refus (avant tout envoi). Une lettre seule sous verrouillage des majuscules part
    /// en Unicode, à la bonne casse.
    pub fn resoudre(c: &Combo, scan: Option<(u16, u8)>, verr_maj: bool) -> Result<Plan, String> {
        let autres = c.modificateurs.iter().any(|m| !est_maj(*m));
        let avec_maj = c.modificateurs.iter().any(|m| est_maj(*m));
        match c.touche {
            Touche::Vk(v) => {
                let lettre = (b'A' as u16..=b'Z' as u16).contains(&v.code) && !v.etendue;
                if lettre && verr_maj && !autres {
                    let ch = char::from(v.code as u8);
                    return Ok(Plan::Unicode(if avec_maj { ch } else { ch.to_ascii_lowercase() }));
                }
                Ok(Plan::Touches { modificateurs: c.modificateurs.clone(), touche: v })
            }
            Touche::Caractere(ch) => {
                if ch.is_ascii_digit() && autres {
                    return Ok(Plan::Touches { modificateurs: c.modificateurs.clone(), touche: n(ch as u16) });
                }
                let seul = !autres && !avec_maj;
                match scan {
                    _ if seul && verr_maj => Ok(Plan::Unicode(ch)),
                    None if seul => Ok(Plan::Unicode(ch)),
                    None => Err(format!(
                        "« {ch} » n'existe pas sur la disposition du clavier : impossible avec Ctrl, Alt ou Windows"
                    )),
                    Some((code, etat)) => {
                        // Autre chose que Maj (Ctrl+Alt = AltGr, touches japonaises…) : pas une simple touche.
                        if etat & !0x01 != 0 {
                            if seul {
                                return Ok(Plan::Unicode(ch));
                            }
                            return Err(format!(
                                "« {ch} » demande AltGr sur cette disposition : combinaison impossible"
                            ));
                        }
                        let mut modificateurs = c.modificateurs.clone();
                        if etat & 0x01 != 0 && !avec_maj {
                            modificateurs.push(MAJ);
                        }
                        Ok(Plan::Touches { modificateurs, touche: n(code) })
                    }
                }
            }
        }
    }

    /// Un morceau de texte à taper.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Morceau {
        /// Saut de ligne (`\n`, `\r\n` ou `\r`) : la touche Entrée.
        Entree,
        /// Tabulation : la touche Tab.
        Tab,
        /// Un caractère en unités UTF-16 (deux pour une paire de substitution : emoji…).
        Unites(Vec<u16>),
    }

    /// Le plan d'un texte : `(morceau, caractères consommés)` ; `\r\n` compte deux caractères pour une seule Entrée.
    pub fn plan_texte(texte: &str) -> Vec<(Morceau, usize)> {
        let mut v = vec![];
        let mut cs = texte.chars().peekable();
        while let Some(c) = cs.next() {
            match c {
                '\r' if cs.peek() == Some(&'\n') => {
                    cs.next();
                    v.push((Morceau::Entree, 2));
                }
                '\r' | '\n' => v.push((Morceau::Entree, 1)),
                '\t' => v.push((Morceau::Tab, 1)),
                c => {
                    let mut b = [0u16; 2];
                    v.push((Morceau::Unites(c.encode_utf16(&mut b).to_vec()), 1));
                }
            }
        }
        v
    }

    /// Coordonnée absolue normalisée (0 à 65535) de `v` sur l'écran virtuel `[origine, origine + taille)` : le plus
    /// petit `d` tel que `d × taille ÷ 65536` (arrondi bas, la règle de Windows) retombe sur `v`.
    pub fn absolu(v: i32, origine: i32, taille: i32) -> i32 {
        let taille = taille.max(1) as i64;
        let rel = (v as i64 - origine as i64).clamp(0, taille - 1);
        ((rel * 65536 + taille - 1) / taille).clamp(0, 65535) as i32
    }

    /// Le pixel atteint par une coordonnée normalisée (inverse d'[`absolu`], pour les tests).
    pub fn pixel_de(d: i32, origine: i32, taille: i32) -> i32 {
        origine + ((d as i64 * taille.max(1) as i64) / 65536) as i32
    }

    /// Les points d'un trajet progressif de `de` à `vers` en `pas` étapes (accélération puis décélération : courbe
    /// « smoothstep ») ; le dernier point est exactement `vers`.
    pub fn points_trajet(de: (i32, i32), vers: (i32, i32), pas: usize) -> Vec<(i32, i32)> {
        let pas = pas.max(1);
        (1..=pas)
            .map(|i| {
                let t = i as f64 / pas as f64;
                let s = t * t * (3.0 - 2.0 * t);
                (
                    (de.0 as f64 + (vers.0 - de.0) as f64 * s).round() as i32,
                    (de.1 as f64 + (vers.1 - de.1) as f64 * s).round() as i32,
                )
            })
            .collect()
    }
}

use logique::{vk, Morceau, Plan};

// ---------------------------------------------------------------------------------------------------------------
// Envoi des entrées.

fn entree_souris(dx: i32, dy: i32, donnee: i32, drapeaux: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                // La molette porte un delta signé dans un champ non signé (−120 = un cran vers le bas).
                mouseData: donnee as u32,
                dwFlags: drapeaux,
                time: 0,
                dwExtraInfo: SIGNATURE_INJECTION,
            },
        },
    }
}

fn entree_clavier(code: u16, scan: u16, drapeaux: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(code),
                wScan: scan,
                dwFlags: drapeaux,
                time: 0,
                dwExtraInfo: SIGNATURE_INJECTION,
            },
        },
    }
}

/// Envoie un lot d'entrées ; rend le nombre accepté par Windows (moins que demandé : UIPI, bureau sécurisé…).
fn envoyer(lot: &[INPUT]) -> usize {
    if lot.is_empty() {
        return 0;
    }
    // SAFETY : `lot` est une tranche d'INPUT entièrement initialisés ; la taille passée est celle d'un INPUT.
    unsafe { SendInput(lot, std::mem::size_of::<INPUT>() as i32) as usize }
}

fn raison_bloque() -> String {
    "Windows n'a pas pris l'entrée (fenêtre d'un processus administrateur — UIPI —, bureau sécurisé ou écran verrouillé ?)"
        .to_string()
}

/// Un événement d'une touche virtuelle (scan code joint : certaines applis ne lisent que lui).
fn evenement_touche(v: Vk, relache: bool) -> INPUT {
    // SAFETY : appel sans pointeur ; rend 0 si la touche n'a pas de scan code.
    let scan = unsafe { MapVirtualKeyW(v.code as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut d = KEYBD_EVENT_FLAGS(0);
    if v.etendue {
        d |= KEYEVENTF_EXTENDEDKEY;
    }
    if relache {
        d |= KEYEVENTF_KEYUP;
    }
    entree_clavier(v.code, scan, d)
}

fn drapeaux_bouton(b: Bouton, relache: bool) -> MOUSE_EVENT_FLAGS {
    match (b, relache) {
        (Bouton::Gauche, false) => MOUSEEVENTF_LEFTDOWN,
        (Bouton::Gauche, true) => MOUSEEVENTF_LEFTUP,
        (Bouton::Milieu, false) => MOUSEEVENTF_MIDDLEDOWN,
        (Bouton::Milieu, true) => MOUSEEVENTF_MIDDLEUP,
        (Bouton::Droit, false) => MOUSEEVENTF_RIGHTDOWN,
        (Bouton::Droit, true) => MOUSEEVENTF_RIGHTUP,
    }
}

/// Ce qui est enfoncé par le pilote : TOUT est relâché au `Drop` (erreur, STOP, panique), boutons d'abord, puis les
/// touches dans l'ordre inverse de l'appui. Une touche est notée AVANT d'être envoyée : relâcher une touche qui
/// n'était pas enfoncée est sans effet, en laisser une enfoncée ne l'est pas.
#[derive(Default)]
struct Tenues {
    touches: Vec<Vk>,
    boutons: Vec<Bouton>,
}

impl Tenues {
    fn appuyer_touche(&mut self, v: Vk) -> Result<(), String> {
        self.touches.push(v);
        if envoyer(&[evenement_touche(v, false)]) == 1 {
            Ok(())
        } else {
            Err(raison_bloque())
        }
    }

    fn relacher_touche(&mut self, v: Vk) -> Result<(), String> {
        let ok = envoyer(&[evenement_touche(v, true)]) == 1 || envoyer(&[evenement_touche(v, true)]) == 1;
        if let Some(i) = self.touches.iter().rposition(|t| *t == v) {
            self.touches.remove(i);
        }
        if ok {
            Ok(())
        } else {
            Err(raison_bloque())
        }
    }

    fn appuyer_bouton(&mut self, b: Bouton) -> Result<(), String> {
        self.boutons.push(b);
        if envoyer(&[entree_souris(0, 0, 0, drapeaux_bouton(b, false))]) == 1 {
            Ok(())
        } else {
            Err(raison_bloque())
        }
    }

    fn relacher_bouton(&mut self, b: Bouton) -> Result<(), String> {
        let lot = [entree_souris(0, 0, 0, drapeaux_bouton(b, true))];
        let ok = envoyer(&lot) == 1 || envoyer(&lot) == 1;
        if let Some(i) = self.boutons.iter().rposition(|t| *t == b) {
            self.boutons.remove(i);
        }
        if ok {
            Ok(())
        } else {
            Err(raison_bloque())
        }
    }

    fn tout_relacher(&mut self) {
        while let Some(b) = self.boutons.last().copied() {
            let _ = self.relacher_bouton(b);
        }
        while let Some(t) = self.touches.last().copied() {
            let _ = self.relacher_touche(t);
        }
    }
}

impl Drop for Tenues {
    fn drop(&mut self) {
        self.tout_relacher();
    }
}

/// Une touche de modification déjà enfoncée (par l'utilisateur ou un autre programme) déformerait le geste.
fn touche_tenue() -> Option<&'static str> {
    [vk::LSHIFT, vk::RSHIFT, vk::LCONTROL, vk::RCONTROL, vk::LMENU, vk::RMENU, vk::LWIN, vk::RWIN]
        .into_iter()
        .find(|k| {
            // SAFETY : appel sans pointeur ; le bit de poids fort dit « enfoncée maintenant ».
            let etat = unsafe { GetAsyncKeyState(*k as i32) };
            etat < 0
        })
        .map(|k| logique::nom_modificateur(Vk { code: k, etendue: false }))
}

fn refus_touche_tenue() -> Result<(), ErreurEntree> {
    match touche_tenue() {
        Some(t) => Err(ErreurEntree::Refuse(format!(
            "la touche {t} est enfoncée (par l'utilisateur ou un autre programme) : le geste serait déformé, rien n'est parti"
        ))),
        None => Ok(()),
    }
}

/// Le verrouillage des majuscules est-il actif ?
fn verr_maj_actif() -> bool {
    // SAFETY : appel sans pointeur ; le bit 0 dit « basculée ».
    unsafe { GetKeyState(vk::CAPITAL as i32) & 1 == 1 }
}

// ---------------------------------------------------------------------------------------------------------------
// Écran et pointeur.

#[derive(Clone, Copy, Debug)]
struct Virtuel {
    x: i32,
    y: i32,
    l: i32,
    h: i32,
}

fn ecran_virtuel() -> Virtuel {
    // SAFETY : appels sans pointeur.
    unsafe {
        Virtuel {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            l: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Le point est-il sur un écran (et pas dans un trou entre deux moniteurs) ?
pub fn sur_un_ecran(x: i32, y: i32) -> bool {
    // SAFETY : appel par valeur ; MONITOR_DEFAULTTONULL rend un HMONITOR nul hors de tout écran.
    !unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

fn verifier_point(x: i32, y: i32) -> Result<(), ErreurEntree> {
    if sur_un_ecran(x, y) {
        Ok(())
    } else {
        let v = ecran_virtuel();
        Err(ErreurEntree::Refuse(format!(
            "({x}, {y}) n'est sur aucun écran (écran virtuel {},{} {}×{}) : rien n'est parti",
            v.x, v.y, v.l, v.h
        )))
    }
}

/// Un déplacement absolu du pointeur ; faux si Windows ne l'a pas pris.
fn aller(x: i32, y: i32) -> bool {
    let v = ecran_virtuel();
    let dx = logique::absolu(x, v.x, v.l);
    let dy = logique::absolu(y, v.y, v.h);
    envoyer(&[entree_souris(dx, dy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]) == 1
}

/// Le pointeur est-il (à un pixel près) au point visé ?
fn au_point(x: i32, y: i32) -> bool {
    let (px, py) = position_souris();
    (px - x).abs() <= 1 && (py - y).abs() <= 1
}

/// Amène le pointeur en (x, y) : en un saut, ou par un trajet progressif (`lent`, STOP relu à chaque pas). La
/// position est RELUE à l'arrivée (un saut corrigé au besoin).
fn trajet(x: i32, y: i32, lent: bool, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    if lent {
        let de = position_souris();
        let points = logique::points_trajet(de, (x, y), PAS_LENT);
        let total = points.len();
        for (i, (px, py)) in points.into_iter().enumerate() {
            if stop() {
                return Err(ErreurEntree::Arrete { envoyes: i, total });
            }
            if !aller(px, py) {
                return Err(ErreurEntree::Bloque { envoyes: i, total, raison: raison_bloque() });
            }
            sleep(DUREE_PAS_LENT);
        }
    }
    if stop() {
        return Err(ErreurEntree::Arrete { envoyes: 0, total: 1 });
    }
    if !aller(x, y) {
        return Err(ErreurEntree::Bloque { envoyes: 0, total: 1, raison: raison_bloque() });
    }
    if !au_point(x, y) {
        // Un écart d'arrondi sur un écran virtuel exotique : un second saut, puis on constate.
        sleep(Duration::from_millis(10));
        let _ = aller(x, y);
    }
    if !au_point(x, y) {
        let (px, py) = position_souris();
        return Err(ErreurEntree::Bloque {
            envoyes: 1,
            total: 1,
            raison: format!("pointeur relu en ({px}, {py}) au lieu de ({x}, {y}) (retenu par un autre programme ?)"),
        });
    }
    Ok(())
}

/// Un STOP ou un blocage pendant le trajet qui précède un geste : rien n'est encore parti vers l'application.
fn avant_geste(e: ErreurEntree, total: usize) -> ErreurEntree {
    match e {
        ErreurEntree::Arrete { .. } => ErreurEntree::Arrete { envoyes: 0, total },
        ErreurEntree::Bloque { raison, .. } => ErreurEntree::Bloque { envoyes: 0, total, raison },
        r => r,
    }
}

/// Vérifie une suite de combinaisons (`["ctrl+s", "Return"]`) sans rien envoyer.
pub fn valider_touches(combos: &[String]) -> Result<(), String> {
    if combos.is_empty() {
        return Err("aucune touche donnée".into());
    }
    for c in combos {
        analyser_combo(c)?;
    }
    Ok(())
}

/// Déplace le pointeur (trajet progressif ~2 s si `lent`).
pub fn deplacer(x: i32, y: i32, lent: bool, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    verifier_point(x, y)?;
    trajet(x, y, lent, stop)?;
    sleep(POSE);
    Ok(())
}

/// Déplace puis clique `nombre` fois ; `avec` = modificateurs tenus (`ctrl`, `shift`, `alt`, `super`).
pub fn cliquer(
    x: i32,
    y: i32,
    bouton: Bouton,
    nombre: u8,
    avec: &[String],
    lent: bool,
    stop: &dyn Fn() -> bool,
) -> Result<(), ErreurEntree> {
    if !(1..=3).contains(&nombre) {
        return Err(ErreurEntree::Refuse(format!("nombre de clics invalide : {nombre} (1 à 3)")));
    }
    let mods = modificateurs_de(avec).map_err(ErreurEntree::Refuse)?;
    verifier_point(x, y)?;
    refus_touche_tenue()?;
    let total = 2 * nombre as usize;
    trajet(x, y, lent, stop).map_err(|e| avant_geste(e, total))?;
    sleep(POSE);
    if stop() {
        return Err(ErreurEntree::Arrete { envoyes: 0, total });
    }
    if !au_point(x, y) {
        return Err(ErreurEntree::Refuse(format!(
            "le pointeur a quitté ({x}, {y}) avant le clic : rien n'est parti"
        )));
    }
    let mut tenues = Tenues::default();
    for m in &mods {
        tenues
            .appuyer_touche(*m)
            .map_err(|raison| ErreurEntree::Bloque { envoyes: 0, total, raison })?;
    }
    let mut envoyes = 0;
    for i in 0..nombre {
        if stop() {
            return Err(ErreurEntree::Arrete { envoyes, total });
        }
        tenues
            .appuyer_bouton(bouton)
            .map_err(|raison| ErreurEntree::Bloque { envoyes, total, raison })?;
        envoyes += 1;
        sleep(APPUI);
        tenues
            .relacher_bouton(bouton)
            .map_err(|raison| ErreurEntree::Bloque { envoyes, total, raison })?;
        envoyes += 1;
        if i + 1 < nombre {
            sleep(ENTRE_CLICS);
        }
    }
    tenues.tout_relacher();
    Ok(())
}

/// Molette au point (x, y) : `crans` crans dans le sens donné (WHEEL_DELTA = 120 par cran ; horizontal = HWHEEL).
pub fn molette(x: i32, y: i32, sens: Sens, crans: u32, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    if crans == 0 {
        return Err(ErreurEntree::Refuse("0 cran de molette : rien à faire".into()));
    }
    let crans = crans.min(50) as usize;
    verifier_point(x, y)?;
    refus_touche_tenue()?;
    trajet(x, y, false, stop).map_err(|e| avant_geste(e, crans))?;
    sleep(POSE);
    let (drapeau, delta) = match sens {
        Sens::Haut => (MOUSEEVENTF_WHEEL, 120),
        Sens::Bas => (MOUSEEVENTF_WHEEL, -120),
        Sens::Droite => (MOUSEEVENTF_HWHEEL, 120),
        Sens::Gauche => (MOUSEEVENTF_HWHEEL, -120),
    };
    for i in 0..crans {
        if stop() {
            return Err(ErreurEntree::Arrete { envoyes: i, total: crans });
        }
        if envoyer(&[entree_souris(0, 0, delta, drapeau)]) != 1 {
            return Err(ErreurEntree::Bloque { envoyes: i, total: crans, raison: raison_bloque() });
        }
        sleep(ENTRE_CRANS);
    }
    Ok(())
}

/// Glisser-déposer : appui, trajet progressif, relâché (toujours relâché, même sur STOP).
pub fn glisser(de: (i32, i32), vers: (i32, i32), lent: bool, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    verifier_point(de.0, de.1)?;
    verifier_point(vers.0, vers.1)?;
    refus_touche_tenue()?;
    let total = 2;
    trajet(de.0, de.1, lent, stop).map_err(|e| avant_geste(e, total))?;
    sleep(POSE);
    if stop() {
        return Err(ErreurEntree::Arrete { envoyes: 0, total });
    }
    let mut tenues = Tenues::default();
    tenues
        .appuyer_bouton(Bouton::Gauche)
        .map_err(|raison| ErreurEntree::Bloque { envoyes: 0, total, raison })?;
    sleep(PAUSE_GLISSER);
    let (pas, duree) = if lent { (PAS_LENT, DUREE_PAS_LENT) } else { (PAS_GLISSER, DUREE_PAS_GLISSER) };
    for (px, py) in logique::points_trajet(de, vers, pas) {
        if stop() {
            // Le bouton est relâché là où est le pointeur (garde) : le dépôt a peut-être eu lieu en route.
            return Err(ErreurEntree::Arrete { envoyes: 1, total });
        }
        if !aller(px, py) {
            return Err(ErreurEntree::Bloque { envoyes: 1, total, raison: raison_bloque() });
        }
        sleep(duree);
    }
    let _ = aller(vers.0, vers.1);
    sleep(PAUSE_GLISSER);
    tenues
        .relacher_bouton(Bouton::Gauche)
        .map_err(|raison| ErreurEntree::Bloque { envoyes: 1, total, raison })?;
    Ok(())
}

/// Une unité UTF-16 en `KEYEVENTF_UNICODE` (appui puis relâché, le relâché renvoyé s'il a manqué).
fn frapper_unite(u: u16) -> bool {
    let bas = entree_clavier(0, u, KEYEVENTF_UNICODE);
    let haut = entree_clavier(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    match envoyer(&[bas, haut]) {
        2 => true,
        1 => {
            let _ = envoyer(&[haut]);
            false
        }
        _ => false,
    }
}

/// Une touche virtuelle appuyée puis relâchée (relâchée quoi qu'il arrive).
fn frapper_vk(v: Vk) -> Result<(), String> {
    let mut tenues = Tenues::default();
    tenues.appuyer_touche(v)?;
    tenues.relacher_touche(v)
}

/// Tape un texte dans la fenêtre au premier plan ; `\n` = Entrée (l'appelant a déjà refusé les sauts de ligne non
/// voulus). Rend le nombre de caractères envoyés.
pub fn taper(texte: &str, stop: &dyn Fn() -> bool) -> Result<usize, ErreurEntree> {
    let plan = logique::plan_texte(texte);
    let total = texte.chars().count();
    if total == 0 {
        return Ok(0);
    }
    refus_touche_tenue()?;
    let mut faits = 0usize;
    for (i, (morceau, n)) in plan.iter().enumerate() {
        if stop() {
            return Err(ErreurEntree::Arrete { envoyes: faits, total });
        }
        let ok = match morceau {
            Morceau::Entree => frapper_vk(logique::ENTREE).is_ok(),
            Morceau::Tab => frapper_vk(logique::TABULATION).is_ok(),
            Morceau::Unites(u) => u.iter().all(|x| frapper_unite(*x)),
        };
        if !ok {
            return Err(ErreurEntree::Bloque { envoyes: faits, total, raison: raison_bloque() });
        }
        faits += n;
        sleep(if (i + 1) % SOUFFLE_TOUS_LES == 0 { SOUFFLE } else { ENTRE_CARACTERES });
    }
    Ok(faits)
}

/// La disposition du clavier de la fenêtre au premier plan (celle qui recevra les touches).
fn disposition_active() -> windows::Win32::UI::Input::KeyboardAndMouse::HKL {
    // SAFETY : appels sans pointeur (le pid n'est pas demandé) ; un fil 0 donne la disposition du fil appelant.
    unsafe {
        let fil = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetKeyboardLayout(fil)
    }
}

/// Le plan d'une combinaison sur la disposition du clavier donnée (aucun envoi).
fn planifier(c: &Combo, hkl: windows::Win32::UI::Input::KeyboardAndMouse::HKL, verr: bool) -> Result<Plan, String> {
    let scan = match c.touche {
        Touche::Caractere(ch) => {
            let mut b = [0u16; 2];
            let unites = ch.encode_utf16(&mut b);
            if unites.len() == 1 {
                // SAFETY : appel par valeur ; −1 = caractère absent de la disposition.
                let r = unsafe { VkKeyScanExW(unites[0], hkl) };
                (r != -1).then_some(((r as u16) & 0xFF, ((r as u16) >> 8) as u8))
            } else {
                None
            }
        }
        Touche::Vk(_) => None,
    };
    logique::resoudre(c, scan, verr)
}

fn executer_plan(p: &Plan) -> Result<(), String> {
    match p {
        Plan::Unicode(ch) => {
            let mut b = [0u16; 2];
            if ch.encode_utf16(&mut b).iter().all(|u| frapper_unite(*u)) {
                Ok(())
            } else {
                Err(raison_bloque())
            }
        }
        Plan::Touches { modificateurs, touche } => {
            let mut tenues = Tenues::default();
            for m in modificateurs {
                tenues.appuyer_touche(*m)?;
            }
            tenues.appuyer_touche(*touche)?;
            sleep(TENUE_TOUCHE);
            tenues.relacher_touche(*touche)?;
            tenues.tout_relacher();
            Ok(())
        }
    }
}

/// Envoie des combinaisons de touches, dans l'ordre.
pub fn touches(combos: &[String], stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    if combos.is_empty() {
        return Err(ErreurEntree::Refuse("aucune touche donnée".into()));
    }
    let analyses: Vec<Combo> =
        combos.iter().map(|c| analyser_combo(c)).collect::<Result<_, _>>().map_err(ErreurEntree::Refuse)?;
    let hkl = disposition_active();
    let verr = verr_maj_actif();
    let plans: Vec<Plan> =
        analyses.iter().map(|c| planifier(c, hkl, verr)).collect::<Result<_, _>>().map_err(ErreurEntree::Refuse)?;
    refus_touche_tenue()?;
    let total = plans.len();
    for (i, p) in plans.iter().enumerate() {
        if stop() {
            return Err(ErreurEntree::Arrete { envoyes: i, total });
        }
        executer_plan(p).map_err(|raison| ErreurEntree::Bloque { envoyes: i, total, raison })?;
        if i + 1 < total {
            sleep(ENTRE_COMBOS);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Fenêtres.

fn hwnd_de(h: Hwnd) -> HWND {
    HWND(h as *mut core::ffi::c_void)
}

fn racine(h: HWND) -> Hwnd {
    if h.is_invalid() {
        return 0;
    }
    // SAFETY : appel sans pointeur sur un HWND (éventuellement périmé : GetAncestor rend alors NULL).
    let r = unsafe { GetAncestor(h, GA_ROOT) };
    if r.is_invalid() {
        h.0 as Hwnd
    } else {
        r.0 as Hwnd
    }
}

/// La fenêtre au premier plan (racine : `GetAncestor(GA_ROOT)`).
pub fn fenetre_active() -> Hwnd {
    // SAFETY : appel sans pointeur ; un HWND nul (bureau sécurisé, transition) est un résultat valide.
    racine(unsafe { GetForegroundWindow() })
}

/// Attend (au plus jusqu'à `limite`) que `h` soit au premier plan et non réduite.
fn confirmer(h: Hwnd, limite: Instant) -> bool {
    loop {
        // SAFETY : appel sans pointeur sur un HWND vérifié par IsWindow plus haut (périmé : rend faux).
        let reduite = unsafe { IsIconic(hwnd_de(h)) }.as_bool();
        if fenetre_active() == h && !reduite {
            return true;
        }
        if Instant::now() >= limite {
            return false;
        }
        sleep(Duration::from_millis(25));
    }
}

/// Premier essai : la demande directe.
fn essai_direct(h: HWND) {
    // SAFETY : appel sans pointeur ; un refus de Windows rend faux, sans effet de bord.
    let _ = unsafe { SetForegroundWindow(h) };
}

/// Deuxième essai : une entrée factice (souris immobile, injectée et marquée) lève le verrou de premier plan.
fn essai_entree_factice(h: HWND) {
    let _ = envoyer(&[entree_souris(0, 0, 0, MOUSEEVENTF_MOVE)]);
    // SAFETY : appel sans pointeur.
    let _ = unsafe { SetForegroundWindow(h) };
}

/// Troisième essai : rattacher la file d'entrée du fil appelant à celle du premier plan le temps de la demande
/// (toujours détachée ensuite).
fn essai_attache(h: HWND) {
    // SAFETY : `msg` est une variable locale valide ; PeekMessage sans retrait crée seulement la file du fil.
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    // SAFETY : appels sans pointeur (le pid n'est pas demandé).
    let (moi, devant) = unsafe { (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None)) };
    // SAFETY : appel sans pointeur ; un échec laisse les files séparées.
    let attache = devant != 0 && devant != moi && unsafe { AttachThreadInput(moi, devant, true) }.as_bool();
    // SAFETY : appels sans pointeur.
    unsafe {
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
    }
    if attache {
        // SAFETY : détache ce qui a été attaché juste au-dessus.
        let _ = unsafe { AttachThreadInput(moi, devant, false) };
    }
}

/// Quatrième essai : deux appuis brefs sur Alt (le second referme le mode menu que le premier a pu ouvrir dans la
/// fenêtre au premier plan), puis la demande.
fn essai_alt(h: HWND) {
    for _ in 0..2 {
        let _ = frapper_vk(logique::ALT);
    }
    // SAFETY : appel sans pointeur.
    let _ = unsafe { SetForegroundWindow(h) };
}

/// Un essai d'activation, nommé (le message d'échec dit lesquels ont été tentés).
type Essai = (&'static str, fn(HWND));

/// Met une fenêtre au premier plan et le CONFIRME (`GetForegroundWindow` relu, 1 s au plus) : restaure si réduite,
/// `SetForegroundWindow` (avec l'astuce de la touche Alt si Windows refuse le vol de focus). Erreur si non confirmé.
pub fn activer(hwnd: Hwnd) -> Result<(), String> {
    let h = hwnd_de(hwnd);
    // SAFETY : appel sans pointeur ; un HWND périmé rend faux.
    if hwnd == 0 || !unsafe { IsWindow(Some(h)) }.as_bool() {
        return Err(format!("fenêtre 0x{hwnd:08X} disparue"));
    }
    let limite = Instant::now() + CONFIRMATION_ACTIVATION;
    // SAFETY : appel sans pointeur sur un HWND vivant.
    if unsafe { IsIconic(h) }.as_bool() {
        // SAFETY : idem ; ShowWindow rend l'état de visibilité précédent, pas une erreur.
        let _ = unsafe { ShowWindow(h, SW_RESTORE) };
    }
    if confirmer(hwnd, Instant::now() + Duration::from_millis(60)) {
        return Ok(());
    }
    let essais: [Essai; 4] = [
        ("demande directe", essai_direct),
        ("entrée factice", essai_entree_factice),
        ("files d'entrée rattachées", essai_attache),
        ("touche Alt", essai_alt),
    ];
    let mut faits = vec![];
    for (nom, essai) in essais {
        if Instant::now() >= limite {
            break;
        }
        essai(h);
        faits.push(nom);
        let fin = (Instant::now() + Duration::from_millis(250)).min(limite);
        if confirmer(hwnd, fin) {
            return Ok(());
        }
    }
    // SAFETY : appel sans pointeur.
    let reduite = unsafe { IsIconic(h) }.as_bool();
    Err(format!(
        "premier plan refusé par Windows après {} essai(s) en 1 s ({}) — fenêtre active : 0x{:08X}{}",
        faits.len(),
        faits.join(", "),
        fenetre_active(),
        if reduite { ", la fenêtre est encore réduite" } else { "" }
    ))
}

/// Position du pointeur.
pub fn position_souris() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY : `p` est une variable locale valide pour l'écriture.
    match unsafe { GetCursorPos(&mut p) } {
        Ok(()) => (p.x, p.y),
        Err(_) => (0, 0),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Presse-papiers.

/// Le presse-papiers ouvert : refermé au `Drop`, quoi qu'il arrive.
struct PressePapiers;

impl PressePapiers {
    /// Ouvre le presse-papiers (un autre programme peut le tenir un instant : 20 essais sur ~300 ms).
    fn ouvrir() -> Result<PressePapiers, String> {
        for _ in 0..20 {
            // SAFETY : sans fenêtre propriétaire (le contenu posé reste valable après fermeture).
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(PressePapiers);
            }
            sleep(Duration::from_millis(15));
        }
        Err("presse-papiers tenu par un autre programme".into())
    }

    fn lire(&self) -> Option<String> {
        let format = CF_UNICODETEXT.0 as u32;
        // SAFETY : le presse-papiers est ouvert par ce fil (garde `self`) ; la mémoire rendue par GetClipboardData
        // appartient au système, elle est lue sous GlobalLock, dans les bornes de GlobalSize, puis déverrouillée.
        unsafe {
            IsClipboardFormatAvailable(format).ok()?;
            let h = GetClipboardData(format).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let n = GlobalSize(g) / 2;
            let unites = std::slice::from_raw_parts(p, n);
            let fin = unites.iter().position(|u| *u == 0).unwrap_or(n);
            let s = String::from_utf16_lossy(&unites[..fin]);
            let _ = GlobalUnlock(g);
            Some(s)
        }
    }

    /// Pose un bloc mémoire mobile dans le format donné (la mémoire passe au système si c'est accepté).
    fn poser(&self, format: u32, octets: &[u8]) -> Result<(), String> {
        // SAFETY : le presse-papiers est ouvert par ce fil ; le bloc alloué est assez grand pour `octets`, écrit sous
        // GlobalLock puis déverrouillé ; libéré par nous seulement si SetClipboardData le refuse.
        unsafe {
            let g = GlobalAlloc(GMEM_MOVEABLE, octets.len().max(1)).map_err(|e| format!("mémoire : {e}"))?;
            let p = GlobalLock(g) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                return Err("mémoire du presse-papiers non verrouillable".into());
            }
            std::ptr::copy_nonoverlapping(octets.as_ptr(), p, octets.len());
            let _ = GlobalUnlock(g);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(g.0))) {
                let _ = GlobalFree(Some(g));
                return Err(format!("presse-papiers non écrit : {e}"));
            }
        }
        Ok(())
    }
}

impl Drop for PressePapiers {
    fn drop(&mut self) {
        // SAFETY : ferme ce que `ouvrir` a ouvert sur ce fil.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Le texte du presse-papiers (CF_UNICODETEXT), s'il y en a.
pub fn presse_papiers_lire() -> Option<String> {
    PressePapiers::ouvrir().ok()?.lire()
}

fn ecrire(texte: &str, secret: bool) -> Result<(), String> {
    {
        let pp = PressePapiers::ouvrir()?;
        // SAFETY : le presse-papiers est ouvert par ce fil (garde `pp`).
        unsafe { EmptyClipboard() }.map_err(|e| format!("presse-papiers non vidé : {e}"))?;
        if !texte.is_empty() {
            let octets: Vec<u8> = texte.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
            pp.poser(CF_UNICODETEXT.0 as u32, &octets)?;
            if secret {
                // Un secret ne va ni dans l'historique du presse-papiers (Win+V) ni dans le nuage, et les programmes
                // qui surveillent le presse-papiers sont priés de l'ignorer.
                let zero = 0u32.to_le_bytes();
                // SAFETY : les noms sont des chaînes UTF-16 statiques terminées par NUL (`w!`).
                let (exclure, historique, nuage) = unsafe {
                    (
                        RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                        RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                        RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                    )
                };
                for f in [exclure, historique, nuage].into_iter().filter(|f| *f != 0) {
                    pp.poser(f, &zero)?;
                }
            }
        }
    }
    let relu = presse_papiers_lire().unwrap_or_default();
    if relu == texte {
        Ok(())
    } else if texte.is_empty() {
        Err("presse-papiers relu NON vide après l'avoir vidé (un autre programme l'a rempli ?)".into())
    } else {
        Err(format!(
            "presse-papiers relu différent de ce qui a été écrit ({} caractère(s) relus sur {}) : un autre programme l'a changé ?",
            relu.chars().count(),
            texte.chars().count()
        ))
    }
}

/// Remplace le presse-papiers par ce texte (puis le relit).
pub fn presse_papiers_ecrire(texte: &str) -> Result<(), String> {
    ecrire(texte, false)
}

/// Comme [`presse_papiers_ecrire`], pour un SECRET : exclu de l'historique (Win+V), du presse-papiers dans le nuage
/// et des programmes qui surveillent le presse-papiers.
pub fn presse_papiers_ecrire_secret(texte: &str) -> Result<(), String> {
    ecrire(texte, true)
}

#[cfg(test)]
mod tests {
    use super::logique::*;

    fn vk_de(nom: &str) -> Vk {
        match touche_de_nom(nom) {
            Ok(Touche::Vk(v)) => v,
            autre => panic!("{nom} : {autre:?}"),
        }
    }

    #[test]
    fn table_des_noms_xdotool() {
        assert_eq!(vk_de("Return").code, vk::RETURN);
        assert_eq!(vk_de("return").code, vk::RETURN);
        assert_eq!(vk_de("Enter").code, vk::RETURN);
        assert!(vk_de("KP_Enter").etendue);
        assert_eq!(vk_de("Tab").code, vk::TAB);
        assert_eq!(vk_de("Escape").code, vk::ESCAPE);
        assert_eq!(vk_de("BackSpace").code, vk::BACK);
        assert_eq!(vk_de("Delete"), Vk { code: vk::DELETE, etendue: true });
        assert_eq!(vk_de("Insert"), Vk { code: vk::INSERT, etendue: true });
        assert_eq!(vk_de("Home").code, vk::HOME);
        assert_eq!(vk_de("End").code, vk::END);
        assert_eq!(vk_de("Page_Up").code, vk::PRIOR);
        assert_eq!(vk_de("Prior").code, vk::PRIOR);
        assert_eq!(vk_de("Page_Down").code, vk::NEXT);
        assert_eq!(vk_de("Next").code, vk::NEXT);
        for (nom, code) in [("Up", vk::UP), ("Down", vk::DOWN), ("Left", vk::LEFT), ("Right", vk::RIGHT)] {
            assert_eq!(vk_de(nom), Vk { code, etendue: true }, "{nom}");
        }
        assert_eq!(vk_de("F1").code, 0x70);
        assert_eq!(vk_de("F5").code, 0x74);
        assert_eq!(vk_de("F24").code, 0x87);
        assert!(touche_de_nom("F25").is_err());
        assert!(touche_de_nom("F0").is_err());
        assert_eq!(vk_de("space").code, vk::SPACE);
        assert_eq!(vk_de("Menu").code, vk::APPS);
        assert_eq!(vk_de("Print").code, vk::SNAPSHOT);
        assert_eq!(vk_de("Pause").code, vk::PAUSE);
        assert_eq!(vk_de("KP_5").code, vk::NUMPAD0 + 5);
        assert_eq!(vk_de("XF86AudioMute").code, vk::VOLUME_MUTE);
        assert_eq!(vk_de("a").code, b'A' as u16);
        assert_eq!(vk_de("Z").code, b'Z' as u16);
        assert_eq!(touche_de_nom("1"), Ok(Touche::Caractere('1')));
        assert_eq!(touche_de_nom("é"), Ok(Touche::Caractere('é')));
        assert_eq!(touche_de_nom("eacute"), Ok(Touche::Caractere('é')));
        assert_eq!(touche_de_nom("Eacute"), Ok(Touche::Caractere('É')));
        assert_eq!(touche_de_nom("comma"), Ok(Touche::Caractere(',')));
        assert_eq!(touche_de_nom("plus"), Ok(Touche::Caractere('+')));
        assert_eq!(touche_de_nom("EuroSign"), Ok(Touche::Caractere('€')));
        assert_eq!(touche_de_nom("U20AC"), Ok(Touche::Caractere('€')));
        assert_eq!(touche_de_nom("U+1F600"), Ok(Touche::Caractere('😀')));
        assert!(touche_de_nom("pas_une_touche").is_err());
        assert!(touche_de_nom("").is_err());
        assert!(touche_de_nom("UZZZZ").is_err());
    }

    #[test]
    fn verrouillage_des_majuscules_jamais() {
        for nom in ["CapsLock", "Caps_Lock", "capslock", "VerrMaj"] {
            let e = touche_de_nom(nom).expect_err(nom);
            assert!(e.contains("jamais"), "{e}");
        }
        assert!(analyser_combo("shift+Caps_Lock").is_err());
    }

    #[test]
    fn modificateurs() {
        assert_eq!(vk_de("ctrl"), CTRL);
        assert_eq!(vk_de("control"), CTRL);
        assert_eq!(vk_de("shift"), MAJ);
        assert_eq!(vk_de("alt"), ALT);
        assert_eq!(vk_de("super"), WIN);
        assert_eq!(vk_de("win"), WIN);
        assert_eq!(vk_de("altgr"), Vk { code: vk::RMENU, etendue: true });
        assert!(est_modificateur(vk_de("Control_R")));
        assert!(!est_modificateur(vk_de("a")));
    }

    #[test]
    fn decoupe_des_combinaisons() {
        assert_eq!(
            analyser_combo("ctrl+l"),
            Ok(Combo { modificateurs: vec![CTRL], touche: Touche::Vk(Vk { code: b'L' as u16, etendue: false }) })
        );
        assert_eq!(analyser_combo("alt+F4").map(|c| (c.modificateurs, c.touche)), Ok((vec![ALT], Touche::Vk(vk_de("F4")))));
        assert_eq!(analyser_combo("ctrl+shift+t").map(|c| c.modificateurs), Ok(vec![CTRL, MAJ]));
        // Une majuscule ajoute Maj, comme xdotool.
        assert_eq!(analyser_combo("ctrl+L").map(|c| c.modificateurs), Ok(vec![CTRL, MAJ]));
        assert_eq!(analyser_combo("ctrl+shift+L").map(|c| c.modificateurs), Ok(vec![CTRL, MAJ]));
        assert_eq!(analyser_combo("ctrl++").map(|c| c.touche), Ok(Touche::Caractere('+')));
        assert_eq!(analyser_combo("+").map(|c| c.touche), Ok(Touche::Caractere('+')));
        assert_eq!(analyser_combo("super").map(|c| c.touche), Ok(Touche::Vk(WIN)));
        assert_eq!(analyser_combo(" ctrl + s ").map(|c| c.modificateurs), Ok(vec![CTRL]));
        assert_eq!(analyser_combo("ctrl+ctrl+s").map(|c| c.modificateurs), Ok(vec![CTRL]), "sans doublon");
        assert!(analyser_combo("a+b").is_err(), "a n'est pas un modificateur");
        assert!(analyser_combo("ctrl+").is_err(), "touche finale manquante");
        assert!(analyser_combo("ctrl+inconnue").is_err());
        assert!(analyser_combo("").is_err());
        assert!(analyser_combo("ctrl++s").is_err());
        assert_eq!(modificateurs_de(&["ctrl+shift".into(), "ctrl".into()]), Ok(vec![CTRL, MAJ]));
        assert!(modificateurs_de(&["x".into()]).is_err());
        assert!(modificateurs_de(&["Return".into()]).is_err());
    }

    #[test]
    fn resolution_selon_la_disposition() {
        let c = |s: &str| analyser_combo(s).expect(s);
        // Lettre : la touche, Verr. Maj actif et seule → Unicode à la bonne casse.
        assert_eq!(
            resoudre(&c("a"), None, false),
            Ok(Plan::Touches { modificateurs: vec![], touche: Vk { code: b'A' as u16, etendue: false } })
        );
        assert_eq!(resoudre(&c("a"), None, true), Ok(Plan::Unicode('a')));
        assert_eq!(resoudre(&c("A"), None, true), Ok(Plan::Unicode('A')));
        assert!(matches!(resoudre(&c("ctrl+a"), None, true), Ok(Plan::Touches { .. })));
        // Chiffre avec Ctrl : la touche du chiffre, quelle que soit la disposition (AZERTY : '1' demande Maj).
        assert_eq!(
            resoudre(&c("ctrl+1"), Some((0x31, 1)), false),
            Ok(Plan::Touches { modificateurs: vec![CTRL], touche: Vk { code: 0x31, etendue: false } })
        );
        // Chiffre seul sur AZERTY : Maj + touche.
        assert_eq!(
            resoudre(&c("1"), Some((0x31, 1)), false),
            Ok(Plan::Touches { modificateurs: vec![MAJ], touche: Vk { code: 0x31, etendue: false } })
        );
        // Caractère absent de la disposition : seul → Unicode ; avec Ctrl → refus avant tout envoi.
        assert_eq!(resoudre(&c("€"), None, false), Ok(Plan::Unicode('€')));
        assert!(resoudre(&c("ctrl+€"), None, false).is_err());
        // AltGr exigé : seul → Unicode ; avec Ctrl → refus.
        assert_eq!(resoudre(&c("@"), Some((0x30, 6)), false), Ok(Plan::Unicode('@')));
        assert!(resoudre(&c("ctrl+@"), Some((0x30, 6)), false).is_err());
        // Ponctuation avec Ctrl, sans Maj : telle quelle.
        assert_eq!(
            resoudre(&c("ctrl+comma"), Some((0xBC, 0)), false),
            Ok(Plan::Touches { modificateurs: vec![CTRL], touche: Vk { code: 0xBC, etendue: false } })
        );
        // Sous Verr. Maj, un caractère seul part en Unicode (la touche serait déformée).
        assert_eq!(resoudre(&c("é"), Some((0x32, 0)), true), Ok(Plan::Unicode('é')));
    }

    #[test]
    fn plan_d_un_texte() {
        let p = plan_texte("Bé\n\r\nx\ty😀");
        let morceaux: Vec<&Morceau> = p.iter().map(|(m, _)| m).collect();
        assert_eq!(morceaux.len(), 8);
        assert_eq!(*morceaux[0], Morceau::Unites(vec![b'B' as u16]));
        assert_eq!(*morceaux[1], Morceau::Unites(vec![0xE9]));
        assert_eq!(*morceaux[2], Morceau::Entree);
        assert_eq!(*morceaux[3], Morceau::Entree, "\\r\\n = une seule Entrée");
        assert_eq!(p[3].1, 2, "\\r\\n compte deux caractères");
        assert_eq!(*morceaux[5], Morceau::Tab);
        assert_eq!(*morceaux[7], Morceau::Unites(vec![0xD83D, 0xDE00]), "paire de substitution");
        let total: usize = p.iter().map(|(_, n)| n).sum();
        assert_eq!(total, "Bé\n\r\nx\ty😀".chars().count(), "\\r\\n compte deux caractères");
    }

    #[test]
    fn coordonnees_absolues_retombent_sur_le_pixel() {
        for (origine, taille) in [(0, 1920), (-1920, 4480), (0, 2560), (-1280, 3840), (0, 1), (0, 7)] {
            let dernier = origine + taille - 1;
            for v in [origine, (origine + 1).min(dernier), origine + taille / 3, origine + taille / 2, dernier] {
                let d = absolu(v, origine, taille);
                assert!((0..=65535).contains(&d), "{d}");
                assert_eq!(pixel_de(d, origine, taille), v, "v={v} origine={origine} taille={taille}");
            }
        }
        assert_eq!(absolu(-5000, 0, 1920), 0, "hors écran : borné");
    }

    #[test]
    fn trajet_progressif() {
        let p = points_trajet((0, 0), (100, 50), 80);
        assert_eq!(p.len(), 80);
        assert_eq!(*p.last().expect("dernier"), (100, 50));
        let pas: Vec<i32> = p.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!(pas[0] < pas[40], "accélère");
        assert!(pas[78] < pas[40], "décélère");
        assert_eq!(points_trajet((3, 3), (3, 3), 0), vec![(3, 3)]);
    }
}
