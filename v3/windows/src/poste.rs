//! Le poste : réservation, STOP, cadre, vigie, journal (MODULE « garde-fou » — agent C). Signatures FIXÉES.
//!
//! Règles (mêmes que la v3 Linux, `docs/PORTAGE.md` « Réservation, cadre, vigie ») :
//! - un seul pilote : `prendre` réserve pour un agent ; une action d'un autre → code 4 ; réservation implicite à la
//!   première action ; inactive plus de 30 min → expirée (journalisé) ;
//! - le CADRE orange autour de l'écran (étiquette en haut au centre : « CLAUDE PILOTE L'ÉCRAN », nom de l'agent en
//!   majuscules) est affiché tant qu'une réservation existe : quatre bandes de 6 px + une étiquette, fenêtres
//!   `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOACTIVATE` de classe
//!   `PiloteEcranCadre` (cliquer à travers, jamais de focus, absentes de la barre des tâches), exclues des captures
//!   (`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`), remises au premier plan chaque seconde ; ROUGE sous STOP ;
//! - la VIGIE : crochets `WH_MOUSE_LL` et `WH_KEYBOARD_LL` sur le fil du cadre (boucle de messages). Pendant une
//!   réservation, tout événement NON injecté (`LLMHF_INJECTED`/`LLKHF_INJECTED` absent) de l'utilisateur — souris
//!   déplacée de plus de 40 px depuis le début de la réservation ou le dernier geste de l'agent, clic, molette,
//!   touche — pose le STOP : cadre rouge, fichier `stop` (`{ts, agent, raison}`), ligne `arret` au journal, et
//!   toute action est refusée (code 3) jusqu'à `reprendre`. Le crochet ne fait que poser un atomique et poster un
//!   message (il doit rendre en quelques ms : `LowLevelHooksTimeout`). L'événement de l'utilisateur n'est PAS
//!   bloqué (il garde la main) ;
//! - `stop` (commande) libère la réservation et retire le cadre, mais ne lève JAMAIS un STOP posé par l'utilisateur ;
//!   `reprendre` le lève (refusé si la souris bouge pendant 0,5 s), journalisé avec la raison ;
//! - `pret()` = cadre affiché ET vigie armée : sans eux, aucune action (le service le contrôle avant chaque geste).
//!
//! Fichiers dans le dossier d'état : `pilote` (`{agent, ts, implicite}`), `stop`, `journal.jsonl` (une ligne
//! `{ts, agent, commande, args, sortie, fenetre}` par action ; JAMAIS une valeur tapée ni un secret).
//!
//! Organisation (03/12/2026) :
//! - [`machine`] : la machine d'état PURE (réservation, STOP, expiration, messages, fichiers, journal, étiquette,
//!   jugement d'un événement d'entrée), sans Win32 : c'est elle que les tests éprouvent ;
//! - `Interne` : l'état partagé entre le service et le fil du cadre — la machine derrière un `Mutex`, et des
//!   atomiques pour ce qui doit se lire sans attendre (`arret()`, le crochet) ;
//! - le fil du cadre (`fil_du_cadre`) : boucle de messages, fenêtres du cadre (une série par moniteur), crochets de
//!   la vigie, minuterie d'une seconde (premier plan, expiration, battement). Le service lui parle par
//!   `PostThreadMessageW` ; il ne bloque jamais longtemps (les crochets passent par sa boucle).
//!
//! La mémoire fait foi ; les fichiers la suivent. Deux exceptions, toutes deux du côté sûr : un fichier `stop` posé
//! de l'extérieur (par un script de l'utilisateur) est ADOPTÉ (STOP), et un `stop` effacé de l'extérieur est récrit
//! tant que le STOP n'a pas été levé par `reprendre`.
//!
//! Écart voulu avec l'en-tête : `arret()` rend aussi vrai quand la réservation a disparu PENDANT un geste (`stop`,
//! `rendre`, expiration) — le geste s'arrête à son pas suivant au lieu de partir sans cadre (relecture Linux du
//! 12/11) ; et tant qu'un geste vit, le cadre reste et la vigie juge.

#![allow(dead_code)]

use std::cell::{OnceCell, RefCell};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ecran_commun::enveloppe::Code;
use serde_json::{json, Value};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FillRect, GetDC,
    GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_BOLD, HDC, HFONT, HGDIOBJ, HMONITOR, MONITORINFO, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, IsWindowVisible, KillTimer, LoadCursorW, PeekMessageW, PostThreadMessageW, RegisterClassExW,
    SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, HC_ACTION, HHOOK, HTTRANSPARENT,
    HWND_TOPMOST, IDC_ARROW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED,
    LLMHF_LOWER_IL_INJECTED, LWA_ALPHA, MA_NOACTIVATE, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_DISPLAYCHANGE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER, WM_USER, WM_XBUTTONDOWN,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::etat::{self, EXPIRATION_RESERVATION_S};
use machine::{Cause, Entree, Machine, Mode};

/// Refus d'un garde-fou : code (1 usage, 3 STOP, 4 réservé par un autre) et message pour l'agent.
pub type Refus = (Code, String);

// ---------------------------------------------------------------------------------------------------------------
// La machine d'état, pure (aucun appel système hors fichiers) : testable partout.

pub(crate) mod machine {
    use std::path::Path;

    use ecran_commun::enveloppe::Code;
    use serde_json::{json, Value};

    use super::Refus;

    /// Seuil de mouvement « humain » : pixels, sur un axe, depuis le point de référence (`commun.SEUIL` de Linux).
    pub const SEUIL_PX: i64 = 40;
    /// Plus d'une minute sans action : l'étiquette dit « RÉFLÉCHIT » (`PAUSE_CADRE` de Linux).
    pub const PAUSE_CADRE_S: f64 = 60.0;
    /// Clés d'arguments dont la valeur n'est JAMAIS écrite au journal (remplacée par sa longueur).
    const CLES_SECRETES: &[&str] =
        &["texte", "valeur", "secret", "mot_de_passe", "mdp", "password", "contenu", "stdin", "presse_papiers"];

    /// La réservation : qui, depuis quand, prise à la première action (implicite) ou par `prendre`, dernière action.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Reservation {
        pub agent: String,
        pub ts: f64,
        pub implicite: bool,
        pub actif: f64,
    }

    /// Un STOP : quand, l'agent qui tenait l'écran, la raison signée (jamais une touche, jamais un contenu).
    #[derive(Clone, Debug, PartialEq)]
    pub struct Arret {
        pub ts: f64,
        pub agent: String,
        pub raison: String,
    }

    /// Ce que dit le cadre.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Mode {
        Pilote = 1,
        Reflechit = 2,
        Arret = 3,
    }

    /// Ce qui a déclenché un STOP.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Cause {
        Souris = 1,
        Clic = 2,
        Molette = 3,
        Clavier = 4,
        Autre = 5,
    }

    impl Cause {
        pub fn depuis(v: u8) -> Option<Cause> {
            match v {
                1 => Some(Cause::Souris),
                2 => Some(Cause::Clic),
                3 => Some(Cause::Molette),
                4 => Some(Cause::Clavier),
                5 => Some(Cause::Autre),
                _ => None,
            }
        }

        /// Le motif écrit dans la raison du STOP.
        pub fn motif(self) -> &'static str {
            match self {
                Cause::Souris => "souris bougée par l'utilisateur",
                Cause::Clic => "clic de l'utilisateur",
                Cause::Molette => "molette de l'utilisateur",
                Cause::Clavier => "frappe de l'utilisateur au clavier",
                Cause::Autre => "arrêt",
            }
        }
    }

    /// La cause lue dans une raison écrite (celles de la vigie, de Linux, ou d'un `stop` posé à la main).
    pub fn cause_de(raison: &str) -> Cause {
        let r = raison.to_lowercase();
        if r.contains("clic de") {
            Cause::Clic
        } else if r.contains("molette") {
            Cause::Molette
        } else if r.contains("frappe") {
            Cause::Clavier
        } else if r.contains("souris") {
            Cause::Souris
        } else {
            Cause::Autre
        }
    }

    /// Un événement d'entrée vu par la vigie (sans la touche ni le bouton : la vigie ne les connaît pas).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Entree {
        /// Le pointeur irait en (x, y).
        Mouvement(i32, i32),
        /// Un bouton enfoncé.
        Clic,
        /// Un cran de molette (verticale ou horizontale).
        Molette,
        /// Une touche enfoncée.
        Touche,
    }

    /// La cause d'arrêt pour UN événement NON injecté pendant une réservation, ou rien : un mouvement au-delà de
    /// [`SEUIL_PX`] sur un axe depuis la référence, tout clic, toute molette, toute touche.
    pub fn juger(e: Entree, reference: (i32, i32)) -> Option<Cause> {
        match e {
            Entree::Mouvement(x, y) => {
                let dx = (i64::from(x) - i64::from(reference.0)).abs();
                let dy = (i64::from(y) - i64::from(reference.1)).abs();
                (dx > SEUIL_PX || dy > SEUIL_PX).then_some(Cause::Souris)
            }
            Entree::Clic => Some(Cause::Clic),
            Entree::Molette => Some(Cause::Molette),
            Entree::Touche => Some(Cause::Clavier),
        }
    }

    /// La raison signée d'un STOP de la vigie : positions et heure seulement.
    pub fn raison_vigie(cause: Cause, de: (i32, i32), vers: (i32, i32), heure: &str) -> String {
        match cause {
            Cause::Souris => format!("[vigie] {} ({},{} → {},{}) à {heure}", cause.motif(), de.0, de.1, vers.0, vers.1),
            c => format!("[vigie] {} à {heure}", c.motif()),
        }
    }

    /// Le nom de l'agent tel qu'il est écrit sur l'étiquette : lettres, chiffres, `-_.` et espaces, 24 caractères au
    /// plus (un nom de réservation est un texte libre : rien d'autre ne va à l'écran).
    pub fn nom_affiche(agent: &str) -> String {
        let n: String = agent.chars().filter(|c| c.is_alphanumeric() || "-_. ".contains(*c)).take(24).collect();
        let n = n.trim().to_string();
        if n.is_empty() {
            "?".into()
        } else {
            n
        }
    }

    /// Le texte de l'étiquette (ceux de la v3 Linux, le nom en majuscules partout).
    pub fn texte_etiquette(mode: Mode, agent: &str, cause: Cause) -> String {
        let a = nom_affiche(agent).to_uppercase();
        match mode {
            Mode::Arret => match cause {
                Cause::Souris => format!("ARRÊT — tu as bougé la souris, {a} lâche l'écran"),
                Cause::Clic => format!("ARRÊT — tu as cliqué, {a} lâche l'écran"),
                Cause::Molette => format!("ARRÊT — tu as tourné la molette, {a} lâche l'écran"),
                Cause::Clavier => format!("ARRÊT — tu as tapé au clavier, {a} lâche l'écran"),
                Cause::Autre => format!("ARRÊT — {a} est arrêté et lâche l'écran"),
            },
            Mode::Reflechit => format!("{a} RÉFLÉCHIT — l'écran reste à lui, bouge la souris pour l'arrêter"),
            Mode::Pilote => format!("{a} PILOTE L'ÉCRAN — bouge la souris pour l'arrêter"),
        }
    }

    fn secondes(d: f64) -> i64 {
        if d.is_finite() && d > 0.0 {
            d as i64
        } else {
            0
        }
    }

    fn agent_valide(agent: &str) -> Result<(), Refus> {
        if agent.trim().is_empty() {
            Err((
                Code::Usage,
                "aucune action pour un agent sans nom : exporte PILOTE_AGENT=<ton nom> (claude, codex, charli…)".into(),
            ))
        } else {
            Ok(())
        }
    }

    /// Le refus d'une action sous STOP.
    pub fn refus_stop(raison: &str) -> Refus {
        (
            Code::Stop,
            format!(
                "ARRÊTÉ : {raison} — rien n'est exécuté ; attends le GO de l'utilisateur : seul `ecran reprendre` lève \
                 l'arrêt (`ecran regard` reste permis)"
            ),
        )
    }

    /// Le rappel d'un STOP qui reste en vigueur après `prendre`, `rendre`, `stop`.
    pub const RAPPEL_STOP: &str =
        "⛔ un arrêt souris reste en vigueur : la prochaine action sera refusée jusqu'à `ecran reprendre`";

    /// L'état du poste : la réservation, le STOP, le dernier agent qui a tenu l'écran (pour signer un STOP tombé
    /// juste après la fin d'une réservation).
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Machine {
        pub reservation: Option<Reservation>,
        pub stop: Option<Arret>,
        pub dernier_agent: Option<String>,
    }

    impl Machine {
        /// Une réservation inactive depuis plus de `expiration` secondes est retirée — jamais sous STOP (elle est
        /// gelée). Rend la ligne de journal (`expiration`).
        pub fn expirer(&mut self, now: f64, expiration: f64) -> Option<Value> {
            if self.stop.is_some() {
                return None;
            }
            let r = self.reservation.as_ref()?;
            if now - r.actif <= expiration {
                return None;
            }
            let agent = r.agent.clone();
            self.liberer();
            Some(json!({
                "agent": agent, "commande": "expiration",
                "args": [format!("{} min sans action", secondes(expiration) / 60)],
                "sortie": 0, "fenetre": "",
            }))
        }

        fn liberer(&mut self) -> bool {
            match self.reservation.take() {
                Some(r) => {
                    self.dernier_agent = Some(r.agent);
                    true
                }
                None => false,
            }
        }

        /// `prendre` : réserve pour `agent` (le même agent reprend la sienne, qui n'est plus implicite). Rend vrai
        /// si la réservation vient d'être créée.
        pub fn prendre(&mut self, agent: &str, now: f64) -> Result<bool, Refus> {
            agent_valide(agent)?;
            match &mut self.reservation {
                Some(r) if r.agent != agent => {
                    Err((Code::Reserve, format!("⛔ « {} » pilote déjà depuis {} s", r.agent, secondes(now - r.ts))))
                }
                Some(r) => {
                    r.implicite = false;
                    r.actif = now;
                    Ok(false)
                }
                None => {
                    self.reservation =
                        Some(Reservation { agent: agent.to_string(), ts: now, implicite: false, actif: now });
                    self.dernier_agent = Some(agent.to_string());
                    Ok(true)
                }
            }
        }

        /// `rendre` : libère la réservation de `agent`. Rend vrai s'il y en avait une.
        pub fn rendre(&mut self, agent: &str) -> Result<bool, Refus> {
            if let Some(r) = &self.reservation {
                if r.agent != agent {
                    return Err((Code::Reserve, format!("⛔ l'écran est à « {} », pas à toi", r.agent)));
                }
            }
            Ok(self.liberer())
        }

        /// `stop` : libère (celle d'un autre seulement avec `forcer`) ; ne touche JAMAIS au STOP. Rend l'agent évincé.
        pub fn stop(&mut self, agent: &str, forcer: bool) -> Result<Option<String>, Refus> {
            if forcer {
                // Le journal doit nommer qui a forcé.
                agent_valide(agent)?;
            }
            let evince = match &self.reservation {
                Some(r) if r.agent != agent => {
                    if !forcer {
                        return Err((
                            Code::Reserve,
                            format!(
                                "⛔ l'écran est réservé par « {} » : `stop` ne libère pas la réservation d'un autre agent. \
                                 Si c'est voulu et justifié : `ecran stop --forcer` (journalisé).",
                                r.agent
                            ),
                        ));
                    }
                    Some(r.agent.clone())
                }
                _ => None,
            };
            self.liberer();
            Ok(evince)
        }

        /// Avant tout geste : STOP (posé, ou `arret_en_cours` vu par la vigie et pas encore écrit) → 3 ; agent sans
        /// nom → 1 ; réservé par un autre → 4 ; pas de réservation → réservation IMPLICITE. Rend vrai si elle vient
        /// d'être créée. L'activité n'est notée qu'après le contrôle du cadre ([`Machine::noter_activite`]).
        pub fn controler(&mut self, agent: &str, now: f64, arret_en_cours: Option<&str>) -> Result<bool, Refus> {
            if let Some(raison) = self.stop.as_ref().map(|s| s.raison.as_str()).or(arret_en_cours) {
                return Err(refus_stop(raison));
            }
            agent_valide(agent)?;
            match &self.reservation {
                Some(r) if r.agent != agent => Err((
                    Code::Reserve,
                    format!(
                        "« {} » pilote l'écran depuis {} s (inactif depuis {} s) — rien n'est exécuté ; attends qu'il \
                         fasse `ecran stop`, ou demande à l'utilisateur d'arbitrer (`ecran etat`)",
                        r.agent,
                        secondes(now - r.ts),
                        secondes(now - r.actif)
                    ),
                )),
                Some(_) => Ok(false),
                None => {
                    self.reservation =
                        Some(Reservation { agent: agent.to_string(), ts: now, implicite: true, actif: now });
                    self.dernier_agent = Some(agent.to_string());
                    Ok(true)
                }
            }
        }

        /// Repousse l'expiration de la réservation de `agent`.
        pub fn noter_activite(&mut self, agent: &str, now: f64) {
            if let Some(r) = &mut self.reservation {
                if r.agent == agent {
                    r.actif = now;
                }
            }
        }

        /// `ecran api … --rendre` : libère la réservation IMPLICITE que la commande a prise à `ts`, si elle est
        /// toujours à `agent`. Jamais une réservation prise avant (par `prendre`, même du même agent : elle n'est plus
        /// implicite), jamais celle d'un autre, jamais sous STOP (le cadre rouge reste le signal jusqu'à `reprendre`).
        /// Rend vrai si elle est rendue.
        pub fn rendre_si_prise(&mut self, agent: &str, ts: f64) -> bool {
            let la_sienne = matches!(&self.reservation, Some(r) if r.agent == agent && r.ts == ts && r.implicite);
            la_sienne && self.stop.is_none() && self.liberer()
        }

        /// Retire la réservation que `prendre` ou `controler` vient de créer (`ts`) quand le cadre n'a pas pu
        /// s'afficher : pas de réservation sans signal visible.
        pub fn annuler(&mut self, agent: &str, ts: f64) {
            if matches!(&self.reservation, Some(r) if r.agent == agent && r.ts == ts) {
                self.reservation = None;
            }
        }

        /// Pose un STOP (le premier tient : il n'est jamais écrasé). Rend vrai s'il vient d'être posé.
        pub fn poser_stop(&mut self, raison: &str, now: f64) -> bool {
            if self.stop.is_some() {
                return false;
            }
            let agent = self
                .reservation
                .as_ref()
                .map(|r| r.agent.clone())
                .or_else(|| self.dernier_agent.clone())
                .unwrap_or_else(|| "?".into());
            self.stop = Some(Arret { ts: now, agent, raison: raison.to_string() });
            true
        }

        /// `reprendre` est-il permis à `agent` ? (Pas l'arrêt d'un autre.)
        pub fn verifier_reprise(&self, agent: &str) -> Result<(), Refus> {
            agent_valide(agent)?;
            match &self.reservation {
                Some(r) if r.agent != agent => Err((
                    Code::Reserve,
                    format!("⛔ l'écran est réservé par « {} » : ce n'est pas à toi de lever son arrêt.", r.agent),
                )),
                _ => Ok(()),
            }
        }

        /// `reprendre` : lève le STOP (rendu) ; la réservation est reprise (implicite s'il n'y en avait pas).
        pub fn reprendre(&mut self, agent: &str, now: f64) -> Result<Option<Arret>, Refus> {
            self.verifier_reprise(agent)?;
            match &mut self.reservation {
                Some(r) => r.actif = now,
                None => {
                    self.reservation =
                        Some(Reservation { agent: agent.to_string(), ts: now, implicite: true, actif: now })
                }
            }
            self.dernier_agent = Some(agent.to_string());
            Ok(self.stop.take())
        }

        /// Ce que le cadre doit montrer : rien sans réservation (ni geste en cours) ; sinon le mode et l'agent.
        pub fn voulu(&self, now: f64, arret_en_cours: bool, geste_en_cours: bool) -> Option<(Mode, String)> {
            let arret = arret_en_cours || self.stop.is_some();
            match &self.reservation {
                Some(r) => {
                    let mode = if arret {
                        Mode::Arret
                    } else if now - r.actif > PAUSE_CADRE_S {
                        Mode::Reflechit
                    } else {
                        Mode::Pilote
                    };
                    Some((mode, r.agent.clone()))
                }
                None if geste_en_cours => Some((
                    if arret { Mode::Arret } else { Mode::Pilote },
                    self.dernier_agent.clone().unwrap_or_else(|| "?".into()),
                )),
                None => None,
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Fichiers du dossier d'état.

    fn ecrire_atomique(dossier: &Path, nom: &str, contenu: &str) -> Result<(), String> {
        let tmp = dossier.join(format!("{nom}.tmp.{}", std::process::id()));
        std::fs::write(&tmp, contenu).map_err(|e| format!("`{nom}` non écrit : {e}"))?;
        std::fs::rename(&tmp, dossier.join(nom)).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("`{nom}` non écrit : {e}")
        })
    }

    fn effacer(dossier: &Path, nom: &str) -> Result<(), String> {
        match std::fs::remove_file(dossier.join(nom)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("`{nom}` non effacé : {e}")),
        }
    }

    /// Le STOP écrit dans le dossier : `{ts, agent, raison}`, ou un texte libre (posé à la main : il vaut STOP).
    pub fn lire_stop(dossier: &Path) -> Option<Arret> {
        let brut = std::fs::read(dossier.join("stop")).ok()?;
        let texte = String::from_utf8_lossy(&brut).trim().to_string();
        if let Ok(v) = serde_json::from_str::<Value>(&texte) {
            if let Some(o) = v.as_object() {
                let s = |k: &str| o.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
                let raison = s("raison");
                return Some(Arret {
                    ts: o.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    agent: if s("agent").is_empty() { "?".into() } else { s("agent") },
                    raison: if raison.is_empty() { "STOP (raison illisible)".into() } else { raison },
                });
            }
        }
        let raison: String = texte.chars().filter(|c| !c.is_control()).take(300).collect();
        Some(Arret {
            ts: 0.0,
            agent: "?".into(),
            raison: if raison.is_empty() { "STOP posé dans le dossier d'état".into() } else { raison },
        })
    }

    /// L'état laissé sur le disque : réservation (`pilote`) et STOP (`stop`).
    pub fn charger(dossier: &Path) -> Machine {
        let reservation = std::fs::read_to_string(dossier.join("pilote"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                let agent = v.get("agent")?.as_str()?.trim().to_string();
                if agent.is_empty() {
                    return None;
                }
                let ts = v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
                Some(Reservation {
                    agent,
                    ts,
                    implicite: v.get("implicite").and_then(|x| x.as_bool()).unwrap_or(false),
                    actif: v.get("actif").and_then(|x| x.as_f64()).unwrap_or(ts),
                })
            });
        Machine { dernier_agent: reservation.as_ref().map(|r| r.agent.clone()), reservation, stop: lire_stop(dossier) }
    }

    /// Écrit `pilote` (ou l'efface) ; écrit `stop` s'il manque. N'efface JAMAIS `stop` : seul `reprendre` le fait
    /// ([`effacer_stop`]) — un `stop` posé de l'extérieur entre deux lectures n'est jamais perdu.
    pub fn persister(dossier: &Path, m: &Machine) -> Result<(), String> {
        let mut erreurs = vec![];
        let r = match &m.reservation {
            Some(r) => ecrire_atomique(
                dossier,
                "pilote",
                &json!({"agent": r.agent, "ts": r.ts, "implicite": r.implicite, "actif": r.actif}).to_string(),
            ),
            None => effacer(dossier, "pilote"),
        };
        if let Err(e) = r {
            erreurs.push(e);
        }
        if let Some(s) = &m.stop {
            if !dossier.join("stop").exists() {
                if let Err(e) = ecrire_atomique(
                    dossier,
                    "stop",
                    &json!({"ts": s.ts, "agent": s.agent, "raison": s.raison}).to_string(),
                ) {
                    erreurs.push(e);
                }
            }
        }
        if erreurs.is_empty() {
            Ok(())
        } else {
            Err(erreurs.join(" ; "))
        }
    }

    /// Efface `stop` (`reprendre` seulement).
    pub fn effacer_stop(dossier: &Path) -> Result<(), String> {
        effacer(dossier, "stop")
    }

    // -----------------------------------------------------------------------------------------------------------
    // Journal.

    /// Les arguments tels qu'ils vont au journal : la valeur d'une clé secrète (texte tapé, valeur saisie…) est
    /// remplacée par sa longueur, à toute profondeur.
    pub fn masquer(v: Value) -> Value {
        match v {
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, v)| {
                        let secrete = CLES_SECRETES.contains(&k.to_lowercase().as_str());
                        let v = match v {
                            Value::String(s) if secrete => {
                                Value::String(format!("‹{} caractère(s)›", s.chars().count()))
                            }
                            Value::Null | Value::Bool(_) | Value::Number(_) if secrete => v,
                            _ if secrete => Value::String("‹masqué›".into()),
                            autre => masquer(autre),
                        };
                        (k, v)
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.into_iter().map(masquer).collect()),
            autre => autre,
        }
    }

    /// Une valeur écrite comme `json.dumps(…, ensure_ascii=False)` de Python : « , » et « : » suivis d'une espace.
    fn py_json(v: &Value) -> String {
        match v {
            Value::Array(a) => format!("[{}]", a.iter().map(py_json).collect::<Vec<_>>().join(", ")),
            Value::Object(o) => format!(
                "{{{}}}",
                o.iter()
                    .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), py_json(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            autre => autre.to_string(),
        }
    }

    fn py_str(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => "None".into(),
            Some(Value::String(s)) => s.clone(),
            Some(autre) => py_json(autre),
        }
    }

    /// Une ligne du journal, lisible : `ts  agent    commande  {reste}` (le format de la v3). `None` : illisible.
    pub fn ligne_lisible(brute: &str) -> Option<String> {
        let v: Value = serde_json::from_str(brute).ok()?;
        let o = v.as_object()?;
        let reste = o
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "ts" | "agent" | "commande"))
            .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), py_json(v)))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "{}  {:<8} {}  {{{reste}}}",
            py_str(o.get("ts")),
            py_str(o.get("agent")),
            py_str(o.get("commande"))
        ))
    }

    /// Les `n` dernières lignes lisibles d'un journal (les illisibles sont sautées).
    pub fn dernieres_lignes(contenu: &str, n: usize) -> Vec<String> {
        let lignes: Vec<&str> = contenu.lines().filter(|l| !l.trim().is_empty()).collect();
        let debut = lignes.len().saturating_sub(n);
        lignes[debut..].iter().filter_map(|l| ligne_lisible(l)).collect()
    }

    // -----------------------------------------------------------------------------------------------------------
    // `ecran etat`.

    /// Ce que le fil du cadre dit de lui-même.
    #[derive(Clone, Debug, Default)]
    pub struct VueCadre {
        /// Le fil du cadre tourne (et bat).
        pub fil: bool,
        pub affiche: bool,
        pub crochets: bool,
        pub affinite_refusee: bool,
        pub erreur: Option<String>,
    }

    /// Le texte de `ecran etat` pour le poste (format de la v3).
    pub fn etat_texte(m: &Machine, now: f64, v: &VueCadre, arret_en_cours: Option<&str>) -> String {
        let mut l: Vec<String> = vec![];
        let vigie_ok = v.fil && v.crochets;
        let vigie = if !vigie_ok {
            "ABSENTE — aucun arrêt d'urgence : toute action est refusée".to_string()
        } else if m.reservation.is_some() {
            "active (souris déplacée de plus de 40 px, clic, molette, touche : STOP)".to_string()
        } else {
            "en veille (crochets posés : elle juge pendant une réservation)".to_string()
        };
        let pourquoi = v.erreur.clone().unwrap_or_else(|| {
            if v.fil {
                "fenêtres du cadre non affichées".into()
            } else {
                "fil du cadre arrêté".into()
            }
        });
        if v.affiche {
            l.push(format!("cadre : actif · vigie : {vigie}"));
        } else if m.reservation.is_some() {
            l.push(format!(
                "cadre : absent — écran réservé SANS cadre : aucune action ne partira ({pourquoi}) · vigie : {vigie}"
            ));
        } else {
            l.push(format!("cadre : absent · vigie : {vigie}"));
        }
        if v.affinite_refusee {
            l.push(
                "  ⚠ cadre visible sur les captures : SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) refusé \
                 (Windows 10 2004 ou plus récent requis)"
                    .into(),
            );
        }
        if let Some(r) = &m.reservation {
            l.push(format!("écran réservé par : « {} » (inactif depuis {} s)", r.agent, secondes(now - r.actif)));
        }
        if let Some(raison) = m.stop.as_ref().map(|s| s.raison.as_str()).or(arret_en_cours) {
            l.push(format!("⛔ STOP : {raison}\n   (seul `ecran reprendre`, après le GO de l'utilisateur, le lève)"));
        }
        let mut s = l.join("\n");
        s.push('\n');
        s
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Constantes du poste.

/// `prendre`, `controler`, `reprendre` attendent le cadre au plus ce temps.
const ATTENTE_CADRE: Duration = Duration::from_secs(3);
/// `rendre` et `stop` attendent son retrait au plus ce temps.
const ATTENTE_RETRAIT: Duration = Duration::from_secs(1);
/// `reprendre` : la souris doit rester immobile ce temps…
const IMMOBILE: Duration = Duration::from_millis(500);
/// … à ces quelques pixels près.
const TOLERANCE_IMMOBILE: i32 = 3;
/// Un fil du cadre qui n'a pas battu depuis ce temps ne garde pas le garde-fou « prêt ».
const BATTEMENT_PERIME_MS: u64 = 5_000;
/// Un geste « en cours » plus vieux que ça (fin jamais annoncée) n'en est plus un (`--delai` plafonne à 120 s).
const GESTE_MAX_MS: u64 = 130_000;
/// Épaisseur des bandes à 100 % (96 ppp) ; mise à l'échelle du moniteur au-delà.
const BORD_PX: i32 = 6;

/// Messages du fil du cadre.
const WM_MAJ: u32 = WM_APP + 1;
const WM_ARRET: u32 = WM_APP + 2;
const WM_FIN: u32 = WM_APP + 3;

const CLASSE: PCWSTR = w!("PiloteEcranCadre");
const TITRE: PCWSTR = w!("Pilote d'écran — cadre");

/// Couleurs (COLORREF = 0x00BBGGRR) : orange #FF8C00, rouge #D92626, encre #0C0C0C, blanc.
const ORANGE: COLORREF = COLORREF(0x0000_8CFF);
const ROUGE: COLORREF = COLORREF(0x0026_26D9);
const ENCRE: COLORREF = COLORREF(0x000C_0C0C);
const BLANC: COLORREF = COLORREF(0x00FF_FFFF);

/// L'id du fil du cadre, pour le gestionnaire Ctrl+C (0 : aucun).
static FIL_CADRE: AtomicU32 = AtomicU32::new(0);

fn noter(message: &str) {
    // Jamais `eprintln!` : sans console (`--detache`), une écriture ratée ne doit rien faire paniquer.
    let _ = writeln!(std::io::stderr(), "[poste] {message}");
}

fn maintenant_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn paquet(p: (i32, i32)) -> u64 {
    (u64::from(p.0 as u32) << 32) | u64::from(p.1 as u32)
}

fn depaquet(v: u64) -> (i32, i32) {
    ((v >> 32) as u32 as i32, v as u32 as i32)
}

/// L'heure locale : `AAAA-MM-JJTHH:MM:SS` (le format des lignes du journal de la v3).
fn horodatage_local() -> String {
    // SAFETY : `GetLocalTime` n'a aucun argument et rend une structure par valeur.
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn heure_locale() -> String {
    // SAFETY : comme ci-dessus.
    let t = unsafe { GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

/// La position du pointeur (pixels physiques : le service est « Per-Monitor DPI aware v2 »).
fn curseur() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY : `p` est une structure locale valide pendant l'appel.
    unsafe { GetCursorPos(&mut p) }.ok().map(|()| (p.x, p.y))
}

// ---------------------------------------------------------------------------------------------------------------
// L'état partagé entre le service et le fil du cadre.

struct Interne {
    dossier: PathBuf,
    machine: Mutex<Machine>,
    /// Sérialise les ajouts au journal.
    journal: Mutex<()>,
    /// Génération : augmentée (sous le verrou de la machine) à chaque changement.
    gen: AtomicU64,
    // --- la vigie (lue par le crochet : atomiques seulement)
    /// STOP posé (par la vigie, à l'instant ; ou par la machine).
    arret: AtomicBool,
    /// La cause vue par la vigie (`Cause as u8`, 0 : aucune).
    cause: AtomicU8,
    /// Une réservation existe : la vigie juge.
    reserve: AtomicBool,
    /// Le point de référence du pointeur (empaqueté).
    reference: AtomicU64,
    /// Référence et pointeur au moment du STOP (pour la raison).
    reference_arret: AtomicU64,
    point_arret: AtomicU64,
    /// Gestes de l'agent en cours, et début du dernier.
    gestes: AtomicU32,
    debut_geste_ms: AtomicU64,
    /// Un mouvement injecté a été vu depuis le début du geste (la référence l'a suivi).
    vu_injecte: AtomicBool,
    // --- le fil du cadre
    /// Id du fil (0 : pas lancé ou terminé).
    fil: AtomicU32,
    crochets: AtomicBool,
    cadre_affiche: AtomicBool,
    /// `Mode as u8` affiché (0 : rien).
    mode_affiche: AtomicU8,
    gen_affiche: AtomicU64,
    battement_ms: AtomicU64,
    affinite_refusee: AtomicBool,
    erreur_cadre: Mutex<Option<String>>,
}

/// Ce que `attendre_cadre` attend.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Attente {
    /// Cadre affiché (n'importe quel mode) et crochets posés.
    Affiche,
    /// Cadre affiché HORS mode arrêt et crochets posés (`reprendre`).
    Rearme,
    /// Cadre retiré.
    Retire,
}

impl Interne {
    fn nouveau(dossier: PathBuf, machine: Machine) -> Interne {
        Interne {
            dossier,
            machine: Mutex::new(machine),
            journal: Mutex::new(()),
            gen: AtomicU64::new(1),
            arret: AtomicBool::new(false),
            cause: AtomicU8::new(0),
            reserve: AtomicBool::new(false),
            reference: AtomicU64::new(0),
            reference_arret: AtomicU64::new(0),
            point_arret: AtomicU64::new(0),
            gestes: AtomicU32::new(0),
            debut_geste_ms: AtomicU64::new(0),
            vu_injecte: AtomicBool::new(false),
            fil: AtomicU32::new(0),
            crochets: AtomicBool::new(false),
            cadre_affiche: AtomicBool::new(false),
            mode_affiche: AtomicU8::new(0),
            gen_affiche: AtomicU64::new(0),
            battement_ms: AtomicU64::new(0),
            affinite_refusee: AtomicBool::new(false),
            erreur_cadre: Mutex::new(None),
        }
    }

    fn verrou(&self) -> MutexGuard<'_, Machine> {
        self.machine.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Les atomiques d'après la machine chargée au démarrage.
    fn synchroniser_au_demarrage(&self) {
        let m = self.verrou();
        if let Some(s) = &m.stop {
            self.cause.store(machine::cause_de(&s.raison) as u8, Ordering::SeqCst);
            self.arret.store(true, Ordering::SeqCst);
        }
        if m.reservation.is_some() {
            self.recaler();
            self.reserve.store(true, Ordering::SeqCst);
        }
    }

    /// Applique `f` à la machine, après le ménage (STOP posé de l'extérieur adopté, réservation expirée retirée) ;
    /// si elle a changé : fichiers, atomiques, fil du cadre prévenu. Rend le résultat et la génération.
    fn avec<R>(&self, f: impl FnOnce(&mut Machine, f64) -> R) -> (R, u64) {
        let mut m = self.verrou();
        let now = etat::maintenant();
        let avant = m.clone();
        if m.stop.is_none() {
            if let Some(a) = machine::lire_stop(&self.dossier) {
                noter(&format!("STOP posé dans le dossier d'état, adopté : {}", a.raison));
                m.stop = Some(a);
            }
        }
        if let Some(ligne) = m.expirer(now, EXPIRATION_RESERVATION_S as f64) {
            noter("réservation expirée (30 min sans action)");
            self.ecrire_journal(ligne);
        }
        let r = f(&mut m, now);
        if m.stop.is_some() && !self.dossier.join("stop").exists() {
            // Un STOP non levé dont le fichier a disparu (effacé de l'extérieur, dossier plein…) : récrit.
            let _ = machine::persister(&self.dossier, &m);
        }
        let gen = if *m != avant { self.apres_changement(&avant, &m) } else { self.gen.load(Ordering::SeqCst) };
        (r, gen)
    }

    /// Sous le verrou de la machine : fichiers, atomiques, génération, fil du cadre prévenu.
    fn apres_changement(&self, avant: &Machine, m: &Machine) -> u64 {
        if let Err(e) = machine::persister(&self.dossier, m) {
            noter(&format!("état non écrit : {e}"));
        }
        match (&avant.reservation, &m.reservation) {
            (_, None) => self.reserve.store(false, Ordering::SeqCst),
            (precedente, Some(r)) => {
                if precedente.as_ref().map(|p| p.agent.as_str()) != Some(r.agent.as_str()) {
                    // Nouvelle réservation : la référence est le pointeur d'AVANT que la vigie juge.
                    self.recaler();
                }
                self.reserve.store(true, Ordering::SeqCst);
            }
        }
        if let Some(s) = &m.stop {
            let _ =
                self.cause.compare_exchange(0, machine::cause_de(&s.raison) as u8, Ordering::SeqCst, Ordering::SeqCst);
            self.arret.store(true, Ordering::SeqCst);
        }
        // `arret` n'est jamais remis à faux ici : seul `reprendre` le lève (un STOP de la vigie peut être en route).
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.reveiller();
        gen
    }

    /// Le point de référence de la vigie := le pointeur maintenant.
    fn recaler(&self) {
        if let Some(p) = curseur() {
            self.reference.store(paquet(p), Ordering::SeqCst);
        }
    }

    /// Prévient le fil du cadre (l'état a changé).
    fn reveiller(&self) {
        let fil = self.fil.load(Ordering::SeqCst);
        if fil != 0 {
            // SAFETY : message sans pointeur posté à un fil de ce processus ; un fil disparu fait juste échouer.
            let _ = unsafe { PostThreadMessageW(fil, WM_MAJ, WPARAM(0), LPARAM(0)) };
        }
    }

    fn geste_en_cours(&self) -> bool {
        self.gestes.load(Ordering::SeqCst) > 0
            && maintenant_ms().saturating_sub(self.debut_geste_ms.load(Ordering::SeqCst)) < GESTE_MAX_MS
    }

    /// La vigie juge-t-elle ? (Réservation, ou geste de l'agent en cours.)
    fn juge(&self) -> bool {
        self.reserve.load(Ordering::SeqCst) || self.geste_en_cours()
    }

    /// La raison d'un STOP posé par la vigie mais pas encore écrit par le fil du cadre.
    fn raison_en_cours(&self) -> Option<String> {
        if !self.arret.load(Ordering::SeqCst) {
            return None;
        }
        let cause = Cause::depuis(self.cause.load(Ordering::SeqCst)).unwrap_or(Cause::Autre);
        Some(format!("[vigie] {} (arrêt en cours d'écriture)", cause.motif()))
    }

    /// Le crochet : un événement d'entrée. Atomiques et un message posté, rien d'autre (quelques microsecondes).
    fn evenement(&self, entree: Option<Entree>, pt: Option<(i32, i32)>, injecte: bool) {
        if injecte {
            // Un geste injecté (l'agent, ou un autre programme) : jamais un STOP ; la référence suit le pointeur.
            if let Some(p) = pt {
                self.reference.store(paquet(p), Ordering::SeqCst);
                self.vu_injecte.store(true, Ordering::SeqCst);
            }
            return;
        }
        let Some(e) = entree else {
            return;
        };
        if self.arret.load(Ordering::SeqCst) || !self.juge() {
            return;
        }
        let reference = self.reference.load(Ordering::SeqCst);
        let Some(cause) = machine::juger(e, depaquet(reference)) else {
            return;
        };
        if self.arret.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            self.cause.store(cause as u8, Ordering::SeqCst);
            self.reference_arret.store(reference, Ordering::SeqCst);
            self.point_arret.store(paquet(pt.unwrap_or_else(|| depaquet(reference))), Ordering::SeqCst);
            let fil = self.fil.load(Ordering::SeqCst);
            // SAFETY : message sans pointeur posté au fil du cadre (celui qui exécute ce crochet) ; ne bloque pas.
            let _ = unsafe { PostThreadMessageW(fil, WM_ARRET, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Sur le fil du cadre, après `WM_ARRET` : le STOP de la vigie écrit (fichier `stop`, journal `arret`).
    fn ecrire_arret_de_la_vigie(&self) {
        if !self.arret.load(Ordering::SeqCst) {
            return; // levé entre-temps par `reprendre`
        }
        let cause = Cause::depuis(self.cause.load(Ordering::SeqCst)).unwrap_or(Cause::Autre);
        let raison = machine::raison_vigie(
            cause,
            depaquet(self.reference_arret.load(Ordering::SeqCst)),
            depaquet(self.point_arret.load(Ordering::SeqCst)),
            &heure_locale(),
        );
        let (pose, _) = self.avec(|m, now| {
            let pose = m.poser_stop(&raison, now);
            if pose {
                let agent = m.stop.as_ref().map(|s| s.agent.clone()).unwrap_or_default();
                self.ecrire_journal(json!({
                    "agent": agent, "commande": "arret", "stop": raison, "args": [], "sortie": 3, "fenetre": "",
                }));
            }
            pose
        });
        if pose {
            noter(&format!("ARRÊT : {raison}"));
        }
    }

    /// Ajoute une ligne au journal (`ts` posé ici). Les erreurs d'écriture sont avalées : le journal n'empêche
    /// jamais un refus ni une action de répondre.
    fn ecrire_journal(&self, mut entree: Value) {
        if let Some(o) = entree.as_object_mut() {
            o.insert("ts".into(), Value::String(horodatage_local()));
        }
        let ligne = entree.to_string();
        let _g = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(mut f) =
            std::fs::OpenOptions::new().create(true).append(true).open(self.dossier.join("journal.jsonl"))
        {
            let _ = writeln!(f, "{ligne}");
        }
    }

    fn journal_commande(&self, agent: &str, commande: &str, args: Value, code: Code) {
        self.ecrire_journal(json!({
            "agent": agent, "commande": commande, "args": args, "sortie": code.valeur(), "fenetre": "",
        }));
    }

    fn pourquoi(&self) -> String {
        if self.fil.load(Ordering::SeqCst) == 0 {
            return "fil du cadre arrêté".into();
        }
        if !self.crochets.load(Ordering::SeqCst) {
            return "vigie absente : crochets souris et clavier non posés".into();
        }
        if !self.battement_frais() {
            return "fil du cadre figé : plus de battement depuis 5 s".into();
        }
        self.erreur_cadre
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| "fenêtres du cadre non affichées".into())
    }

    fn battement_frais(&self) -> bool {
        maintenant_ms().saturating_sub(self.battement_ms.load(Ordering::SeqCst)) < BATTEMENT_PERIME_MS
    }

    fn pret(&self) -> bool {
        self.fil.load(Ordering::SeqCst) != 0
            && self.crochets.load(Ordering::SeqCst)
            && self.cadre_affiche.load(Ordering::SeqCst)
            && self.battement_frais()
    }

    /// Attend que le fil du cadre ait appliqué la génération `gen` dans l'état voulu.
    fn attendre_cadre(&self, gen: u64, attente: Attente, delai: Duration) -> Result<(), String> {
        let fin = Instant::now() + delai;
        loop {
            if self.fil.load(Ordering::SeqCst) == 0 {
                return if attente == Attente::Retire { Ok(()) } else { Err(self.pourquoi()) };
            }
            // La génération est lue par le fil SOUS le verrou de la machine : s'il a appliqué `gen` (ou plus), il a
            // vu l'état écrit par l'appelant.
            if self.gen_affiche.load(Ordering::SeqCst) >= gen {
                let affiche = self.cadre_affiche.load(Ordering::SeqCst);
                match attente {
                    Attente::Retire => {
                        if !affiche {
                            return Ok(());
                        }
                    }
                    Attente::Affiche | Attente::Rearme => {
                        if !affiche || !self.crochets.load(Ordering::SeqCst) {
                            return Err(self.pourquoi());
                        }
                        if attente == Attente::Rearme && self.mode_affiche.load(Ordering::SeqCst) == Mode::Arret as u8 {
                            return Err("un nouvel arrêt est tombé pendant le réarmement".into());
                        }
                        // Un fil figé ne garde pas le garde-fou : il faut un battement frais (le fil bat à chaque
                        // application, et chaque seconde).
                        if self.battement_frais() {
                            return Ok(());
                        }
                    }
                }
            }
            if Instant::now() >= fin {
                return Err(match attente {
                    Attente::Retire => format!("cadre encore affiché après {} s", delai.as_secs()),
                    _ => format!("le fil du cadre n'a pas répondu en {} s ({})", delai.as_secs(), self.pourquoi()),
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn vue_cadre(&self) -> machine::VueCadre {
        machine::VueCadre {
            fil: self.fil.load(Ordering::SeqCst) != 0 && self.battement_frais(),
            affiche: self.cadre_affiche.load(Ordering::SeqCst),
            crochets: self.crochets.load(Ordering::SeqCst),
            affinite_refusee: self.affinite_refusee.load(Ordering::SeqCst),
            erreur: self.erreur_cadre.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le poste (API du service).

/// Le poste (partagé par tout le service).
pub struct Poste {
    dossier: PathBuf,
    interne: Arc<Interne>,
    fil: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Poste {
    /// Lit l'état laissé sur le disque (réservation, STOP), lance le fil du cadre et de la vigie.
    ///
    /// Un fil du cadre qui démarre mal (crochets refusés, classe non enregistrée) ne fait pas échouer le service :
    /// la lecture reste permise, `pret()` est faux et toute action est refusée (code 1), `ecran etat` dit pourquoi.
    pub fn demarrer(dossier: PathBuf) -> Result<Arc<Poste>, String> {
        let _ = std::fs::create_dir_all(&dossier);
        let interne = Arc::new(Interne::nouveau(dossier.clone(), machine::charger(&dossier)));
        interne.synchroniser_au_demarrage();
        if let Some(s) = &interne.verrou().stop {
            noter(&format!("STOP en vigueur au démarrage : {}", s.raison));
        }
        let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let pour_le_fil = interne.clone();
        let fil = std::thread::Builder::new()
            .name("poste-cadre".into())
            .spawn(move || {
                let i = pour_le_fil.clone();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || fil_du_cadre(pour_le_fil, tx)));
                if r.is_err() {
                    noter("le fil du cadre a paniqué : plus de cadre ni de vigie, toute action est refusée");
                    FIL_CADRE.store(0, Ordering::SeqCst);
                }
                // Quoi qu'il arrive, plus de garde-fou « prêt » (les crochets et fenêtres meurent avec le fil).
                i.fil.store(0, Ordering::SeqCst);
                i.crochets.store(false, Ordering::SeqCst);
                i.cadre_affiche.store(false, Ordering::SeqCst);
                i.mode_affiche.store(0, Ordering::SeqCst);
            })
            .map_err(|e| format!("fil du cadre impossible à lancer : {e}"))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(m)) => noter(&format!("garde-fou incomplet : {m} — toute action sera refusée")),
            Err(_) => noter("le fil du cadre n'a pas répondu en 5 s — toute action sera refusée"),
        }
        // Ctrl+C dans la console du service : crochets retirés et fenêtres détruites avant la fin du processus.
        // SAFETY : la routine est une fonction `extern "system"` statique qui ne touche qu'à des atomiques.
        if unsafe { SetConsoleCtrlHandler(Some(au_signal), true) }.is_err() {
            noter("gestionnaire Ctrl+C non posé (sans gravité : Windows retire crochets et fenêtres à la sortie)");
        }
        Ok(Arc::new(Poste { dossier, interne, fil: Mutex::new(Some(fil)) }))
    }

    /// Arrête le fil du cadre : crochets retirés, fenêtres détruites (attend 2 s au plus). Appelé aussi à la
    /// destruction du poste.
    pub fn arreter(&self) {
        let fil = self.interne.fil.load(Ordering::SeqCst);
        if fil != 0 {
            // SAFETY : message sans pointeur posté au fil du cadre.
            let _ = unsafe { PostThreadMessageW(fil, WM_FIN, WPARAM(0), LPARAM(0)) };
        }
        let poignee = self.fil.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = poignee {
            let fin = Instant::now() + Duration::from_secs(2);
            while !h.is_finished() && Instant::now() < fin {
                std::thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }

    /// Réserve l'écran pour `agent` (affiche le cadre, attend qu'il soit affiché, 3 s au plus).
    pub fn prendre(&self, agent: &str) -> Result<String, Refus> {
        let agent = agent.trim();
        let i = &self.interne;
        let (r, gen) = i.avec(|m, now| m.prendre(agent, now).map(|creee| (creee, now)));
        let (creee, ts) = match r {
            Ok(x) => x,
            Err(refus) => {
                i.journal_commande(agent, "prendre", json!([]), refus.0);
                return Err(refus);
            }
        };
        if let Err(pourquoi) = i.attendre_cadre(gen, Attente::Affiche, ATTENTE_CADRE) {
            if creee {
                // Pas de réservation sans signal visible : celle qu'on vient de créer est retirée.
                i.avec(|m, _| m.annuler(agent, ts));
            }
            i.journal_commande(agent, "prendre", json!([]), Code::Usage);
            return Err((
                Code::Usage,
                format!("✗ cadre non affiché : garde-fou indisponible ({pourquoi}) — écran NON réservé"),
            ));
        }
        i.journal_commande(agent, "prendre", json!([]), Code::Succes);
        let mut s = format!("✓ écran réservé par « {agent} » — libère-le avec `ecran stop`");
        if i.arret.load(Ordering::SeqCst) {
            s.push('\n');
            s.push_str(machine::RAPPEL_STOP);
        }
        Ok(s)
    }

    /// Libère la réservation de `agent` (code 4 si elle est à un autre).
    pub fn rendre(&self, agent: &str) -> Result<String, Refus> {
        let agent = agent.trim();
        let i = &self.interne;
        let (r, gen) = i.avec(|m, _| m.rendre(agent));
        if let Err(refus) = r {
            i.journal_commande(agent, "rendre", json!([]), refus.0);
            return Err(refus);
        }
        let _ = i.attendre_cadre(gen, Attente::Retire, ATTENTE_RETRAIT);
        i.journal_commande(agent, "rendre", json!([]), Code::Succes);
        let mut s = String::from("✓ écran rendu");
        if self.interne.arret.load(Ordering::SeqCst) {
            s.push('\n');
            s.push_str(machine::RAPPEL_STOP);
        }
        Ok(s)
    }

    /// Fin du pilotage : libère, retire le cadre ; `forcer` libère la réservation d'un autre (journalisé).
    /// Ne lève jamais un STOP (le message le rappelle).
    pub fn stop(&self, agent: &str, forcer: bool) -> Result<String, Refus> {
        let agent = agent.trim();
        let i = &self.interne;
        let args = if forcer { json!(["--forcer"]) } else { json!([]) };
        let (r, gen) = i.avec(|m, _| m.stop(agent, forcer));
        let evince = match r {
            Ok(e) => e,
            Err(refus) => {
                i.journal_commande(agent, "stop", args, refus.0);
                return Err(refus);
            }
        };
        if let Some(autre) = &evince {
            i.ecrire_journal(json!({
                "agent": agent, "commande": "stop --forcer", "pilote_evince": autre, "args": [], "sortie": 0,
                "fenetre": "",
            }));
            noter(&format!("« {agent} » a libéré de force l'écran réservé par « {autre} »"));
        }
        let retire = i.attendre_cadre(gen, Attente::Retire, ATTENTE_RETRAIT);
        i.journal_commande(agent, "stop", args, Code::Succes);
        let mut s = match retire {
            Ok(()) => String::from("✓ pilotage terminé, cadre retiré"),
            Err(_) => String::from(
                "✓ pilotage terminé\n⚠ le cadre est encore affiché après 1 s (une action finit son pas en cours ? \
                 `ecran etat`)",
            ),
        };
        if let Some(autre) = &evince {
            s.push_str(&format!("\n  (réservation de « {autre} » libérée de force, journalisé)"));
        }
        if i.arret.load(Ordering::SeqCst) {
            s.push('\n');
            s.push_str(machine::RAPPEL_STOP);
        }
        Ok(s)
    }

    /// Lève un STOP de l'utilisateur, à SA demande (raison journalisée). Refusé si la souris bouge encore.
    pub fn reprendre(&self, agent: &str, raison: &str) -> Result<String, Refus> {
        let agent = agent.trim();
        let raison: String = raison.chars().filter(|c| !c.is_control()).take(300).collect();
        let i = &self.interne;
        let args = if raison.is_empty() { json!([]) } else { json!(["--raison"]) };
        let refuser = |refus: Refus| -> Result<String, Refus> {
            i.ecrire_journal(json!({
                "agent": agent, "commande": "reprendre", "raison": raison, "args": args.clone(),
                "sortie": refus.0.valeur(), "fenetre": "",
            }));
            Err(refus)
        };
        // 1. L'arrêt d'un autre n'est pas à lever ici.
        if let (Err(refus), _) = i.avec(|m, _| m.verifier_reprise(agent)) {
            return refuser(refus);
        }
        // 2. Sans fil du cadre ni crochets, rien ne serait réarmé.
        if i.fil.load(Ordering::SeqCst) == 0 || !i.crochets.load(Ordering::SeqCst) {
            return refuser((
                Code::Usage,
                format!("✗ garde-fou indisponible ({}) : STOP maintenu, rien n'est levé", i.pourquoi()),
            ));
        }
        // 3. La souris doit être immobile 0,5 s (l'utilisateur ne s'en sert pas à cet instant).
        let a = curseur();
        std::thread::sleep(IMMOBILE);
        let b = curseur();
        match (a, b) {
            (Some(a), Some(b))
                if (a.0 - b.0).abs() <= TOLERANCE_IMMOBILE && (a.1 - b.1).abs() <= TOLERANCE_IMMOBILE => {}
            (Some(_), Some(_)) => {
                return refuser((
                    Code::Stop,
                    "⛔ la souris bouge en ce moment (l'utilisateur s'en sert ?) : STOP maintenu, réessaie quand elle \
                     est immobile."
                        .into(),
                ))
            }
            _ => {
                return refuser((
                    Code::Usage,
                    "✗ pointeur illisible (bureau sécurisé, session verrouillée ?) : STOP maintenu, rien n'est levé"
                        .into(),
                ))
            }
        }
        // 4. Lever, sous le verrou : fichier `stop` effacé d'abord (sinon il serait relu et le STOP reviendrait),
        //    référence recalée, puis la vigie rejuge.
        let dossier = self.dossier.clone();
        let (r, gen) = i.avec(|m, now| {
            let leve = m.reprendre(agent, now)?;
            if let Err(e) = machine::effacer_stop(&dossier) {
                m.stop = leve;
                return Err((Code::Usage, format!("✗ {e} : STOP maintenu, rien n'est levé")));
            }
            i.recaler();
            i.cause.store(0, Ordering::SeqCst);
            i.arret.store(false, Ordering::SeqCst);
            Ok(leve)
        });
        let leve = match r {
            Ok(l) => l,
            Err(refus) => return refuser(refus),
        };
        let ancien = leve.as_ref().map(|s| s.raison.clone()).unwrap_or_default();
        // 5. Le garde-fou doit être réarmé (cadre orange affiché, crochets posés), sinon le STOP est reposé.
        if let Err(pourquoi) = i.attendre_cadre(gen, Attente::Rearme, ATTENTE_CADRE) {
            if let Some(provisoire) = i.raison_en_cours() {
                // L'utilisateur a rebougé la souris (ou cliqué, tapé) juste après la levée : nouvel arrêt.
                let raison = i.verrou().stop.as_ref().map(|s| s.raison.clone()).unwrap_or(provisoire);
                return refuser((
                    Code::Stop,
                    format!("⛔ nouvel arrêt pendant le réarmement : {raison} — STOP maintenu"),
                ));
            }
            i.avec(|m, now| m.poser_stop("[ecran] cadre non réaffiché après `reprendre` : STOP reposé", now));
            return refuser((
                Code::Usage,
                format!("✗ cadre non affiché : garde-fou indisponible, rien n'est exécuté ({pourquoi}) — STOP reposé"),
            ));
        }
        i.ecrire_journal(json!({
            "agent": agent, "commande": "reprendre", "stop_leve": ancien, "raison": raison, "args": args,
            "sortie": 0, "fenetre": "",
        }));
        if !ancien.is_empty() {
            noter(&format!("STOP levé par « {agent} » : {ancien}"));
        }
        Ok(if ancien.is_empty() {
            "✓ garde-fou réarmé, cadre affiché".to_string()
        } else {
            format!("✓ garde-fou réarmé, cadre affiché — STOP levé : {ancien}")
        })
    }

    /// Avant tout geste : STOP → code 3 ; réservé par un autre → code 4 ; pas de réservation → réservation implicite
    /// (et cadre affiché) ; cadre ou vigie indisponibles → code 1 ; sinon note l'activité (expiration repoussée).
    pub fn controler(&self, agent: &str) -> Result<(), Refus> {
        self.controler_suivi(agent).map(|_| ())
    }

    /// [`Poste::controler`], et la date de la réservation implicite qu'il vient de créer, s'il en a créé une : c'est
    /// elle, et elle seule, que `ecran api … --rendre` rend après l'appel ([`Poste::rendre_apres_api`]).
    pub fn controler_suivi(&self, agent: &str) -> Result<Option<f64>, Refus> {
        let agent = agent.trim();
        let i = &self.interne;
        let attente = i.raison_en_cours();
        let (r, gen) = i.avec(|m, now| m.controler(agent, now, attente.as_deref()).map(|creee| (creee, now)));
        let (creee, ts) = r?;
        if !i.pret() {
            // Un battement manqué (minuterie absente) se rattrape : le fil bat à chaque application. Un fil figé,
            // lui, ne répond pas : refus.
            i.reveiller();
            if let Err(pourquoi) = i.attendre_cadre(gen, Attente::Affiche, ATTENTE_CADRE) {
                if creee {
                    i.avec(|m, _| m.annuler(agent, ts));
                }
                return Err((
                    Code::Usage,
                    format!(
                        "cadre non affiché ou vigie absente : garde-fou indisponible, rien n'est exécuté ({pourquoi}) \
                         — `ecran etat` dit lequel manque"
                    ),
                ));
            }
        }
        // Un STOP tombé pendant l'attente du cadre.
        if let Some(raison) = i.raison_en_cours() {
            let raison = i.verrou().stop.as_ref().map(|s| s.raison.clone()).unwrap_or(raison);
            return Err(machine::refus_stop(&raison));
        }
        i.avec(|m, now| m.noter_activite(agent, now));
        Ok(creee.then_some(ts))
    }

    /// `ecran api … --rendre` : rend la réservation que la commande a prise ([`Poste::controler_suivi`], date `ts`),
    /// avec l'effet de `ecran rendre` (cadre retiré) et une ligne de journal « rendre après api » — seulement si elle
    /// est toujours à `agent`, toujours implicite et sans STOP ([`machine::Machine::rendre_si_prise`]). Rend vrai si
    /// elle est rendue.
    pub fn rendre_apres_api(&self, agent: &str, ts: f64) -> bool {
        let agent = agent.trim();
        let i = &self.interne;
        let attente = i.raison_en_cours();
        let (rendue, gen) = i.avec(|m, _| attente.is_none() && m.rendre_si_prise(agent, ts));
        if rendue {
            let _ = i.attendre_cadre(gen, Attente::Retire, ATTENTE_RETRAIT);
            i.journal_commande(agent, "rendre après api", json!([]), Code::Succes);
        }
        rendue
    }

    /// STOP posé ? (lu entre chaque événement d'un geste : doit être instantané)
    ///
    /// Vrai aussi quand la réservation a disparu pendant un geste (`stop`, `rendre`, expiration) : le geste s'arrête
    /// à son pas suivant au lieu de continuer sans cadre.
    pub fn arret(&self) -> bool {
        let i = &self.interne;
        i.arret.load(Ordering::SeqCst) || (!i.reserve.load(Ordering::SeqCst) && i.geste_en_cours())
    }

    /// Un geste de l'agent commence / finit : la vigie recale son point de référence de la souris à la fin
    /// (le pointeur a été déplacé par l'agent, pas par l'utilisateur).
    pub fn debut_geste(&self) {
        let i = &self.interne;
        i.vu_injecte.store(false, Ordering::SeqCst);
        i.debut_geste_ms.store(maintenant_ms(), Ordering::SeqCst);
        i.gestes.fetch_add(1, Ordering::SeqCst);
    }

    pub fn fin_geste(&self) {
        let i = &self.interne;
        let mut g = i.gestes.load(Ordering::SeqCst);
        while g > 0 {
            match i.gestes.compare_exchange(g, g - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(v) => g = v,
            }
        }
        // Les mouvements injectés ont déjà déplacé la référence (le crochet la suit, même s'ils sont traités après
        // le retour de `SendInput`) ; sans eux (frappe, UIA), la position actuelle devient la référence.
        if !i.vu_injecte.load(Ordering::SeqCst) {
            i.recaler();
        }
        i.reveiller();
    }

    /// Cadre affiché et vigie armée.
    pub fn pret(&self) -> bool {
        self.interne.pret()
    }

    /// `ecran etat` : réservation (agent, depuis, inactif depuis), STOP (raison), cadre, vigie.
    pub fn etat_texte(&self) -> String {
        let i = &self.interne;
        let attente = i.raison_en_cours();
        let vue = i.vue_cadre();
        let (texte, _) = i.avec(|m, now| machine::etat_texte(m, now, &vue, attente.as_deref()));
        texte
    }

    /// Ajoute une ligne au journal.
    pub fn journaliser(&self, agent: &str, commande: &str, args: serde_json::Value, sortie: &str, fenetre: &str) {
        self.interne.ecrire_journal(json!({
            "agent": agent, "commande": commande, "args": machine::masquer(args), "sortie": sortie,
            "fenetre": fenetre,
        }));
    }

    /// Les `n` dernières lignes du journal, lisibles (`ts  agent  commande  {reste}`).
    pub fn journal(&self, n: usize) -> String {
        let contenu = {
            let _g = self.interne.journal.lock().unwrap_or_else(|e| e.into_inner());
            std::fs::read(self.dossier.join("journal.jsonl")).unwrap_or_default()
        };
        let mut l = machine::dernieres_lignes(&String::from_utf8_lossy(&contenu), n);
        let stop = self.interne.verrou().stop.as_ref().map(|s| s.raison.clone());
        if let Some(raison) = stop.or_else(|| self.interne.raison_en_cours()) {
            l.push(format!("⛔ STOP en vigueur : {raison}"));
        }
        if l.is_empty() {
            return String::new();
        }
        let mut s = l.join("\n");
        s.push('\n');
        s
    }

    /// L'agent qui tient l'écran, s'il y en a un.
    pub fn detenteur(&self) -> Option<String> {
        self.interne.avec(|m, _| m.reservation.as_ref().map(|r| r.agent.clone())).0
    }
}

impl Drop for Poste {
    fn drop(&mut self) {
        self.arreter();
    }
}

/// Ctrl+C, fermeture de la console : le fil du cadre range (crochets, fenêtres), puis le gestionnaire suivant
/// (celui de Windows) termine le processus.
unsafe extern "system" fn au_signal(_genre: u32) -> BOOL {
    let fil = FIL_CADRE.load(Ordering::SeqCst);
    if fil != 0 {
        // SAFETY : message sans pointeur posté au fil du cadre.
        let _ = unsafe { PostThreadMessageW(fil, WM_FIN, WPARAM(0), LPARAM(0)) };
        let fin = Instant::now() + Duration::from_secs(1);
        while FIL_CADRE.load(Ordering::SeqCst) != 0 && Instant::now() < fin {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    BOOL(0)
}

// ---------------------------------------------------------------------------------------------------------------
// Le fil du cadre et de la vigie.

thread_local! {
    /// L'état partagé, pour les crochets (qui s'exécutent sur ce fil).
    static VIGIE: OnceCell<Arc<Interne>> = const { OnceCell::new() };
    /// Ce que peint la procédure des fenêtres du cadre.
    static DESSIN: RefCell<Dessin> = RefCell::new(Dessin::default());
}

#[derive(Default)]
struct Dessin {
    fond: COLORREF,
    encre: COLORREF,
    texte: Vec<u16>,
    /// (fenêtre d'étiquette, sa police).
    polices: Vec<(HWND, HFONT)>,
}

/// Le crochet souris bas niveau. Ne bloque jamais l'événement (`CallNextHookEx`), ne panique jamais.
unsafe extern "system" fn crochet_souris(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY : pour HC_ACTION, `lparam` pointe sur un MSLLHOOKSTRUCT valide pendant l'appel (documentation de
        // LowLevelMouseProc) ; il est copié.
        let info = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        let _ = std::panic::catch_unwind(move || {
            let injecte = info.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0;
            let pt = (info.pt.x, info.pt.y);
            let entree = match message {
                WM_MOUSEMOVE => Some(Entree::Mouvement(pt.0, pt.1)),
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => Some(Entree::Clic),
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Some(Entree::Molette),
                _ => None,
            };
            let _ = VIGIE.try_with(|v| {
                if let Some(i) = v.get() {
                    i.evenement(entree, Some(pt), injecte);
                }
            });
        });
    }
    // SAFETY : l'événement passe au crochet suivant, intact : il n'est jamais bloqué.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Le crochet clavier bas niveau : une touche ENFONCÉE non injectée pendant une réservation. La touche n'est ni lue
/// ni retenue.
unsafe extern "system" fn crochet_clavier(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY : pour HC_ACTION, `lparam` pointe sur un KBDLLHOOKSTRUCT valide pendant l'appel (documentation de
        // LowLevelKeyboardProc) ; seuls les drapeaux en sont copiés.
        let drapeaux = unsafe { (*(lparam.0 as *const KBDLLHOOKSTRUCT)).flags };
        let message = wparam.0 as u32;
        let _ = std::panic::catch_unwind(move || {
            if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let injecte = drapeaux.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0) != 0;
                let _ = VIGIE.try_with(|v| {
                    if let Some(i) = v.get() {
                        i.evenement(Some(Entree::Touche), None, injecte);
                    }
                });
            }
        });
    }
    // SAFETY : l'événement passe au crochet suivant, intact.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// La procédure des fenêtres du cadre : transparentes aux clics, jamais activées, peintes d'une couleur unie (et du
/// texte pour l'étiquette).
unsafe extern "system" fn proc_cadre(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            peindre(hwnd);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            // SAFETY : message sans pointeur posté à ce fil (qui exécute cette procédure).
            let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_MAJ, WPARAM(0), LPARAM(0)) };
            // SAFETY : traitement par défaut, arguments reçus tels quels.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // SAFETY : traitement par défaut, arguments reçus tels quels.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn peindre(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY : `hwnd` est une fenêtre de ce fil en train de recevoir WM_PAINT ; `ps` vit jusqu'à EndPaint.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if !hdc.is_invalid() {
        let h = hwnd.0 as usize;
        let _ = std::panic::catch_unwind(move || dessiner(HWND(h as *mut _), hdc));
    }
    // SAFETY : fin de la peinture commencée ci-dessus (toujours appelée, même si BeginPaint a échoué).
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn dessiner(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    // SAFETY : `rc` est une structure locale ; `hwnd` est une fenêtre de ce fil.
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let _ = DESSIN.try_with(|d| {
        let Ok(d) = d.try_borrow() else {
            return;
        };
        // SAFETY : brosse créée, utilisée puis détruite ici ; `hdc` vient de BeginPaint.
        unsafe {
            let brosse = CreateSolidBrush(d.fond);
            if !brosse.is_invalid() {
                FillRect(hdc, &rc, brosse);
                let _ = DeleteObject(brosse.into());
            }
        }
        if let Some((_, police)) = d.polices.iter().find(|(h, _)| *h == hwnd) {
            let mut texte = d.texte.clone();
            // SAFETY : police vivante (détruite seulement avec les fenêtres), rendue au DC avant la fin ; `texte` et
            // `rc` sont locaux.
            unsafe {
                let ancienne = SelectObject(hdc, (*police).into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, d.encre);
                DrawTextW(
                    hdc,
                    &mut texte,
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                SelectObject(hdc, ancienne);
            }
        }
    });
}

/// Un moniteur : sa boîte (pixels physiques) et sa résolution.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Moniteur {
    boite: (i32, i32, i32, i32),
    dpi: u32,
}

unsafe extern "system" fn rappel_moniteur(h: HMONITOR, _dc: HDC, _r: *mut RECT, donnees: LPARAM) -> BOOL {
    // SAFETY : `donnees` est l'adresse du Vec passé par `moniteurs()`, vivant pendant tout EnumDisplayMonitors.
    let liste = unsafe { &mut *(donnees.0 as *mut Vec<HMONITOR>) };
    if liste.len() < 64 {
        liste.push(h);
    }
    BOOL(1)
}

fn moniteurs() -> Vec<Moniteur> {
    let mut poignees: Vec<HMONITOR> = Vec::with_capacity(64);
    // SAFETY : le rappel ne vit que pendant l'appel et n'écrit que dans `poignees` (capacité réservée).
    let _ = unsafe {
        EnumDisplayMonitors(None, None, Some(rappel_moniteur), LPARAM(&mut poignees as *mut Vec<HMONITOR> as isize))
    };
    poignees
        .into_iter()
        .filter_map(|h| {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            // SAFETY : `h` vient d'EnumDisplayMonitors ; `mi` est local, `cbSize` renseigné.
            if !unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY : sorties locales.
            if unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() || dx == 0 {
                dx = 96;
            }
            let r = mi.rcMonitor;
            (r.right > r.left && r.bottom > r.top)
                .then_some(Moniteur { boite: (r.left, r.top, r.right - r.left, r.bottom - r.top), dpi: dx })
        })
        .collect()
}

/// Les fenêtres du cadre d'un moniteur : quatre bandes (haut, bas, gauche, droite) puis l'étiquette.
struct Ecran {
    moniteur: Moniteur,
    fenetres: Vec<HWND>,
    etiquette: HWND,
    police: HFONT,
}

struct Cadre {
    instance: HINSTANCE,
    classe: Result<(), String>,
    ecrans: Vec<Ecran>,
    /// (mode, texte) affichés.
    vue: Option<(Mode, String)>,
}

impl Cadre {
    fn creer_fenetre(&self, i: &Interne, (x, y, l, h): (i32, i32, i32, i32)) -> Result<HWND, String> {
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOACTIVATE;
        // SAFETY : classe enregistrée par ce fil ; chaînes statiques ; aucun parent ni paramètre de création.
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                CLASSE,
                TITRE,
                WS_POPUP,
                x,
                y,
                l.max(1),
                h.max(1),
                None,
                None,
                Some(self.instance),
                None,
            )
        }
        .map_err(|e| format!("fenêtre du cadre non créée : {e}"))?;
        // SAFETY : `hwnd` vient d'être créée par ce fil.
        if let Err(e) = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) } {
            // SAFETY : idem ; détruite aussitôt.
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!("fenêtre du cadre non opaque : {e}"));
        }
        // SAFETY : `hwnd` vient d'être créée par ce fil. Refusé avant Windows 10 2004 : on continue, `etat` le dit.
        if unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_err() {
            i.affinite_refusee.store(true, Ordering::SeqCst);
        }
        Ok(hwnd)
    }

    fn creer_ecran(&self, i: &Interne, m: Moniteur) -> Result<Ecran, String> {
        let bord = (BORD_PX * m.dpi as i32 / 96).max(BORD_PX);
        let (x, y, l, h) = m.boite;
        let bandes = [
            (x, y, l, bord),
            (x, y + h - bord, l, bord),
            (x, y + bord, bord, h - 2 * bord),
            (x + l - bord, y + bord, bord, h - 2 * bord),
        ];
        let mut e = Ecran { moniteur: m, fenetres: vec![], etiquette: HWND::default(), police: HFONT::default() };
        for b in bandes {
            match self.creer_fenetre(i, b) {
                Ok(w) => e.fenetres.push(w),
                Err(m) => {
                    detruire_ecran(&mut e);
                    return Err(m);
                }
            }
        }
        // 11 pt gras (la v3 Linux), à la résolution du moniteur.
        let hauteur = -((11 * m.dpi as i32 + 36) / 72);
        // SAFETY : création d'une police GDI ; détruite avec les fenêtres (`detruire_ecran`).
        e.police = unsafe {
            CreateFontW(
                hauteur,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                u32::from(DEFAULT_PITCH.0 | FF_SWISS.0),
                w!("Segoe UI"),
            )
        };
        match self.creer_fenetre(i, (x + l / 3, y, l / 3, bord * 4)) {
            Ok(w) => {
                e.etiquette = w;
                e.fenetres.push(w);
                let police = e.police;
                let _ = DESSIN.try_with(|d| {
                    if let Ok(mut d) = d.try_borrow_mut() {
                        d.polices.push((w, police));
                    }
                });
                Ok(e)
            }
            Err(m) => {
                detruire_ecran(&mut e);
                Err(m)
            }
        }
    }

    /// Place l'étiquette en haut au centre du moniteur, à la taille de son texte.
    fn placer_etiquette(e: &Ecran, texte: &[u16]) {
        let m = e.moniteur;
        let echelle = |v: i32| (v * m.dpi as i32 / 96).max(v);
        let bord = echelle(BORD_PX);
        let (tl, th) = mesurer(e.police, texte).unwrap_or((texte.len() as i32 * echelle(8), echelle(18)));
        let (x, y, l, _) = m.boite;
        let largeur = (tl + 2 * echelle(14)).min(l - 2 * bord).max(1);
        let hauteur = th + 2 * echelle(4);
        // SAFETY : fenêtre de ce fil ; jamais activée.
        let _ = unsafe {
            SetWindowPos(e.etiquette, Some(HWND_TOPMOST), x + (l - largeur) / 2, y, largeur, hauteur, SWP_NOACTIVATE)
        };
    }

    fn retirer(&mut self) {
        for mut e in self.ecrans.drain(..) {
            detruire_ecran(&mut e);
        }
        self.vue = None;
    }

    /// Toutes les fenêtres visibles et non masquées par le gestionnaire de bureaux (`DWMWA_CLOAKED`).
    fn visible(&self) -> bool {
        !self.ecrans.is_empty()
            && self.ecrans.iter().flat_map(|e| e.fenetres.iter()).all(|&w| {
                // SAFETY : fenêtre de ce fil.
                let vue = unsafe { IsWindowVisible(w) }.as_bool();
                let mut cache = 0u32;
                // SAFETY : `cache` est un u32 local de la taille annoncée.
                let lu = unsafe {
                    DwmGetWindowAttribute(
                        w,
                        DWMWA_CLOAKED,
                        &mut cache as *mut u32 as *mut core::ffi::c_void,
                        std::mem::size_of::<u32>() as u32,
                    )
                };
                vue && (lu.is_err() || cache == 0)
            })
    }

    /// Affiche (ou met à jour) le cadre : fenêtres (re)créées si les moniteurs ont changé ou si elles sont masquées
    /// (autre bureau virtuel), couleur et texte, remise au premier plan.
    fn afficher(&mut self, i: &Interne, mode: Mode, texte: &str) -> Result<(), String> {
        self.classe.clone()?;
        let liste = moniteurs();
        if liste.is_empty() {
            return Err("aucun moniteur".into());
        }
        let memes = self.ecrans.len() == liste.len() && self.ecrans.iter().zip(&liste).all(|(e, m)| e.moniteur == *m);
        if !memes || (self.vue.is_some() && !self.visible()) {
            self.retirer();
            for m in liste {
                let e = self.creer_ecran(i, m)?;
                self.ecrans.push(e);
            }
        }
        let utf16: Vec<u16> = texte.encode_utf16().collect();
        let change = self.vue.as_ref() != Some(&(mode, texte.to_string()));
        if change {
            let (fond, encre) = if mode == Mode::Arret { (ROUGE, BLANC) } else { (ORANGE, ENCRE) };
            let _ = DESSIN.try_with(|d| {
                if let Ok(mut d) = d.try_borrow_mut() {
                    d.fond = fond;
                    d.encre = encre;
                    d.texte = utf16.clone();
                }
            });
            for e in &self.ecrans {
                Self::placer_etiquette(e, &utf16);
            }
        }
        for &w in self.ecrans.iter().flat_map(|e| e.fenetres.iter()) {
            // SAFETY : fenêtres de ce fil ; montrées sans activation, remises au-dessus des fenêtres « au premier
            // plan », sans déplacement ni activation.
            unsafe {
                if change {
                    let _ = InvalidateRect(Some(w), None, true);
                }
                if !IsWindowVisible(w).as_bool() {
                    let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
                }
                let _ = SetWindowPos(w, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        self.vue = Some((mode, texte.to_string()));
        if self.visible() {
            Ok(())
        } else {
            Err("fenêtres du cadre créées mais non visibles".into())
        }
    }

    /// Met le cadre d'accord avec l'état (appelé à chaque changement et chaque seconde).
    fn appliquer(&mut self, i: &Interne) {
        let (voulu, cause, gen) = {
            let m = i.verrou();
            let now = etat::maintenant();
            let voulu = m.voulu(now, i.arret.load(Ordering::SeqCst), i.geste_en_cours());
            let cause = m
                .stop
                .as_ref()
                .map(|s| machine::cause_de(&s.raison))
                .or_else(|| Cause::depuis(i.cause.load(Ordering::SeqCst)))
                .unwrap_or(Cause::Autre);
            (voulu, cause, i.gen.load(Ordering::SeqCst))
        };
        let mut erreur = None;
        match voulu {
            None => {
                self.retirer();
                i.cadre_affiche.store(false, Ordering::SeqCst);
                i.mode_affiche.store(0, Ordering::SeqCst);
            }
            Some((mode, agent)) => {
                let texte = machine::texte_etiquette(mode, &agent, cause);
                match self.afficher(i, mode, &texte) {
                    Ok(()) => {
                        i.mode_affiche.store(mode as u8, Ordering::SeqCst);
                        i.cadre_affiche.store(true, Ordering::SeqCst);
                    }
                    Err(m) => {
                        self.retirer();
                        i.cadre_affiche.store(false, Ordering::SeqCst);
                        i.mode_affiche.store(0, Ordering::SeqCst);
                        erreur = Some(m);
                    }
                }
            }
        }
        {
            let mut e = i.erreur_cadre.lock().unwrap_or_else(|e| e.into_inner());
            if erreur.is_some() && *e != erreur {
                noter(&format!("cadre : {}", erreur.as_deref().unwrap_or("")));
            }
            *e = erreur;
        }
        i.battement_ms.store(maintenant_ms(), Ordering::SeqCst);
        i.gen_affiche.fetch_max(gen, Ordering::SeqCst);
    }
}

fn detruire_ecran(e: &mut Ecran) {
    for w in e.fenetres.drain(..) {
        let _ = DESSIN.try_with(|d| {
            if let Ok(mut d) = d.try_borrow_mut() {
                d.polices.retain(|(h, _)| *h != w);
            }
        });
        // SAFETY : fenêtre créée par ce fil, détruite une seule fois (retirée de la liste).
        let _ = unsafe { DestroyWindow(w) };
    }
    if !e.police.is_invalid() {
        // SAFETY : police créée par ce fil, plus utilisée par aucune fenêtre.
        let _ = unsafe { DeleteObject(HGDIOBJ::from(e.police)) };
        e.police = HFONT::default();
    }
}

/// La taille du texte dans cette police (pixels).
fn mesurer(police: HFONT, texte: &[u16]) -> Option<(i32, i32)> {
    if police.is_invalid() || texte.is_empty() {
        return None;
    }
    // SAFETY : DC de l'écran pris et rendu ici ; la police d'origine est remise avant de le rendre.
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let ancienne = SelectObject(dc, police.into());
        let mut s = SIZE::default();
        let ok = GetTextExtentPoint32W(dc, texte, &mut s).as_bool();
        SelectObject(dc, ancienne);
        ReleaseDC(None, dc);
        ok.then_some((s.cx, s.cy))
    }
}

fn enregistrer_classe(instance: HINSTANCE) -> Result<(), String> {
    let classe = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(proc_cadre),
        hInstance: instance,
        // SAFETY : curseur système partagé.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: CLASSE,
        ..Default::default()
    };
    // SAFETY : structure locale complète ; la procédure est une fonction statique.
    if unsafe { RegisterClassExW(&classe) } == 0 {
        // SAFETY : lecture de la dernière erreur de ce fil.
        let e = unsafe { GetLastError() };
        if e != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("classe PiloteEcranCadre non enregistrée (erreur {})", e.0));
        }
    }
    Ok(())
}

/// Le corps du fil : file de messages, classe, crochets, minuterie, boucle ; puis le ménage.
fn fil_du_cadre(i: Arc<Interne>, pret: mpsc::SyncSender<Result<(), String>>) {
    let mut msg = MSG::default();
    // SAFETY : crée la file de messages de ce fil (PostThreadMessageW échoue tant qu'elle n'existe pas) ; rien n'est
    // retiré.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY : sans argument.
    let tid = unsafe { GetCurrentThreadId() };
    i.fil.store(tid, Ordering::SeqCst);
    FIL_CADRE.store(tid, Ordering::SeqCst);
    let _ = VIGIE.try_with(|v| v.set(i.clone()));

    // SAFETY : le module de l'exécutable (jamais libéré).
    let instance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }.map(HINSTANCE::from).unwrap_or_default();
    let classe = enregistrer_classe(instance);
    let mut erreurs: Vec<String> = vec![];
    if let Err(e) = &classe {
        erreurs.push(e.clone());
    }
    let module = (!instance.is_invalid()).then_some(instance);
    // SAFETY : crochets globaux bas niveau ; les procédures sont statiques et s'exécutent sur CE fil (qui pompe ses
    // messages) ; retirés à la fin du fil.
    let souris = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(crochet_souris), module, 0) };
    // SAFETY : idem.
    let clavier = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(crochet_clavier), module, 0) };
    let mut crochets: Vec<HHOOK> = vec![];
    match souris {
        Ok(h) => crochets.push(h),
        Err(e) => erreurs.push(format!("crochet souris refusé : {e}")),
    }
    match clavier {
        Ok(h) => crochets.push(h),
        Err(e) => erreurs.push(format!("crochet clavier refusé : {e}")),
    }
    i.crochets.store(crochets.len() == 2, Ordering::SeqCst);
    // SAFETY : minuterie de fil (WM_TIMER posté à ce fil, hwnd nul), arrêtée à la fin.
    let minuterie = unsafe { SetTimer(None, 0, 1000, None) };
    if minuterie == 0 {
        erreurs.push("minuterie refusée : cadre non remis au premier plan chaque seconde".into());
    }
    let _ = pret.send(if erreurs.is_empty() { Ok(()) } else { Err(erreurs.join(" ; ")) });

    let mut cadre = Cadre { instance, classe, ecrans: vec![], vue: None };
    cadre.appliquer(&i);
    loop {
        // SAFETY : `msg` est local ; tous les messages de ce fil (fenêtres et fil).
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        if msg.hwnd.is_invalid() {
            match msg.message {
                WM_FIN => break,
                WM_MAJ => {
                    cadre.appliquer(&i);
                    continue;
                }
                WM_ARRET => {
                    cadre.appliquer(&i); // rouge tout de suite, avant l'écriture des fichiers
                    i.ecrire_arret_de_la_vigie();
                    cadre.appliquer(&i);
                    continue;
                }
                WM_TIMER => {
                    // Expiration, STOP posé de l'extérieur, fichiers, premier plan, battement.
                    let _ = i.avec(|_, _| ());
                    cadre.appliquer(&i);
                    continue;
                }
                _ => {}
            }
        }
        // SAFETY : message retiré par GetMessageW juste au-dessus.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Ménage : plus de garde-fou « prêt » AVANT de retirer quoi que ce soit.
    i.crochets.store(false, Ordering::SeqCst);
    i.cadre_affiche.store(false, Ordering::SeqCst);
    i.mode_affiche.store(0, Ordering::SeqCst);
    for h in crochets {
        // SAFETY : crochets posés par ce fil, retirés une fois.
        let _ = unsafe { UnhookWindowsHookEx(h) };
    }
    cadre.retirer();
    if minuterie != 0 {
        // SAFETY : minuterie de ce fil.
        let _ = unsafe { KillTimer(None, minuterie) };
    }
    if !instance.is_invalid() {
        // SAFETY : plus aucune fenêtre de cette classe.
        let _ = unsafe { UnregisterClassW(CLASSE, Some(instance)) };
    }
    i.fil.store(0, Ordering::SeqCst);
    let _ = FIL_CADRE.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------------------------------------------
// Tests de la machine d'état (sans fenêtre).

#[cfg(test)]
mod tests {
    use super::machine::*;
    use ecran_commun::enveloppe::Code;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const EXPIRATION: f64 = 30.0 * 60.0;

    /// Un dossier d'état neuf (std seulement : aucune dépendance d'essai).
    fn dossier() -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "poste-essai-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dossier d'essai");
        d
    }

    #[test]
    fn prendre_rendre_et_autre_agent() {
        let mut m = Machine::default();
        assert_eq!(m.prendre("claude", 100.0), Ok(true));
        assert_eq!(m.prendre("claude", 110.0), Ok(false), "le même agent reprend la sienne");
        let (code, msg) = m.prendre("codex", 130.0).expect_err("réservé par un autre");
        assert_eq!(code, Code::Reserve);
        assert_eq!(msg, "⛔ « claude » pilote déjà depuis 30 s");
        let (code, msg) = m.rendre("codex").expect_err("pas à lui");
        assert_eq!(code, Code::Reserve);
        assert_eq!(msg, "⛔ l'écran est à « claude », pas à toi");
        assert_eq!(m.rendre("claude"), Ok(true));
        assert_eq!(m.reservation, None);
        assert_eq!(m.rendre("claude"), Ok(false), "rien à rendre : pas une erreur");
        assert_eq!(m.prendre("codex", 140.0), Ok(true));
        assert_eq!(m.prendre("  ", 140.0).map_err(|r| r.0), Err(Code::Usage), "agent sans nom");
    }

    #[test]
    fn reservation_implicite_a_la_premiere_action() {
        let mut m = Machine::default();
        assert_eq!(m.controler("claude", 10.0, None), Ok(true));
        let r = m.reservation.clone().expect("réservation");
        assert!(r.implicite);
        assert_eq!((r.agent.as_str(), r.ts, r.actif), ("claude", 10.0, 10.0));
        assert_eq!(m.controler("claude", 20.0, None), Ok(false));
        m.noter_activite("claude", 20.0);
        assert_eq!(m.reservation.as_ref().map(|r| r.actif), Some(20.0));
        let (code, msg) = m.controler("codex", 25.0, None).expect_err("autre agent");
        assert_eq!(code, Code::Reserve);
        assert!(msg.starts_with("« claude » pilote l'écran depuis 15 s (inactif depuis 5 s)"), "{msg}");
        // `prendre` par le même agent : plus implicite.
        assert_eq!(m.prendre("claude", 30.0), Ok(false));
        assert!(!m.reservation.as_ref().expect("réservation").implicite);
        // Cadre absent : la réservation implicite créée est retirée, pas une autre.
        let mut m = Machine::default();
        assert_eq!(m.controler("charli", 50.0, None), Ok(true));
        m.annuler("charli", 49.0);
        assert!(m.reservation.is_some(), "pas la même réservation");
        m.annuler("charli", 50.0);
        assert_eq!(m.reservation, None);
        assert_eq!(m.controler("", 1.0, None).map_err(|r| r.0), Err(Code::Usage));
    }

    /// `ecran api … --rendre` : seule la réservation implicite prise par la commande (même agent, même date) est
    /// rendue ; jamais une réservation explicite, ni celle d'un autre, ni sous STOP.
    #[test]
    fn rendre_apres_api_seulement_la_sienne() {
        // Prise par la commande (implicite, à 10) : rendue, une seule fois.
        let mut m = Machine::default();
        assert_eq!(m.controler("surveillance", 10.0, None), Ok(true));
        assert!(!m.rendre_si_prise("surveillance", 9.0), "pas la même date");
        assert!(!m.rendre_si_prise("claude", 10.0), "pas le même agent");
        assert!(m.rendre_si_prise("surveillance", 10.0));
        assert_eq!(m.reservation, None);
        assert_eq!(m.dernier_agent.as_deref(), Some("surveillance"));
        assert!(!m.rendre_si_prise("surveillance", 10.0), "déjà rendue");
        // Prise AVANT la commande (`prendre`) : gardée ; reprise par `prendre` pendant la commande : gardée aussi.
        let mut m = Machine::default();
        m.prendre("claude", 20.0).expect("prendre");
        assert_eq!(m.controler("claude", 21.0, None), Ok(false));
        assert!(!m.rendre_si_prise("claude", 20.0));
        assert!(m.reservation.is_some());
        let mut m = Machine::default();
        assert_eq!(m.controler("claude", 30.0, None), Ok(true));
        m.prendre("claude", 31.0).expect("prendre");
        assert!(!m.rendre_si_prise("claude", 30.0), "devenue explicite");
        // Celle d'un autre agent : jamais touchée.
        let mut m = Machine::default();
        assert_eq!(m.controler("codex", 40.0, None), Ok(true));
        assert!(!m.rendre_si_prise("claude", 40.0));
        assert_eq!(m.reservation.as_ref().map(|r| r.agent.as_str()), Some("codex"));
        // Sous STOP : gardée (le cadre rouge reste le signal jusqu'à `reprendre`).
        let mut m = Machine::default();
        assert_eq!(m.controler("surveillance", 50.0, None), Ok(true));
        assert!(m.poser_stop("[vigie] souris bougée par l'utilisateur", 51.0));
        assert!(!m.rendre_si_prise("surveillance", 50.0));
        assert!(m.reservation.is_some());
    }

    #[test]
    fn stop_persistant_et_jamais_leve_par_la_commande_stop() {
        let d = dossier();
        let mut m = Machine::default();
        m.prendre("claude", 100.0).expect("prendre");
        assert!(m.poser_stop("[vigie] clic de l'utilisateur à 18:06:03", 105.0));
        assert!(!m.poser_stop("[vigie] molette de l'utilisateur à 18:06:04", 106.0), "le premier STOP tient");
        persister(&d, &m).expect("persister");
        // Après un redémarrage du service : le STOP et la réservation sont relus.
        let mut relue = charger(&d);
        assert_eq!(relue.stop.as_ref().map(|s| s.raison.as_str()), Some("[vigie] clic de l'utilisateur à 18:06:03"));
        assert_eq!(relue.stop.as_ref().map(|s| s.agent.as_str()), Some("claude"));
        assert_eq!(relue.reservation.as_ref().map(|r| r.agent.as_str()), Some("claude"));
        // Toute action est refusée, code 3.
        let (code, msg) = relue.controler("claude", 110.0, None).expect_err("STOP");
        assert_eq!(code, Code::Stop);
        assert!(msg.starts_with("ARRÊTÉ : [vigie] clic de l'utilisateur à 18:06:03 — rien n'est exécuté"), "{msg}");
        // `stop` libère mais ne lève pas.
        assert_eq!(relue.stop("claude", false), Ok(None));
        assert!(relue.reservation.is_none());
        assert!(relue.stop.is_some());
        persister(&d, &relue).expect("persister");
        assert!(d.join("stop").exists(), "le fichier stop reste");
        assert!(!d.join("pilote").exists());
        // Sans réservation, le STOP refuse encore (même un autre agent).
        assert_eq!(relue.controler("codex", 120.0, None).map_err(|r| r.0), Err(Code::Stop));
        // Le STOP vu par la vigie mais pas encore écrit refuse aussi.
        let mut neuve = Machine::default();
        assert_eq!(neuve.controler("claude", 1.0, Some("[vigie] clic")).map_err(|r| r.0), Err(Code::Stop));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stop_d_une_reservation_d_un_autre() {
        let mut m = Machine::default();
        m.prendre("codex", 1.0).expect("prendre");
        let (code, msg) = m.stop("claude", false).expect_err("pas à lui");
        assert_eq!(code, Code::Reserve);
        assert!(msg.contains("« codex »") && msg.contains("--forcer"), "{msg}");
        assert!(m.reservation.is_some());
        assert_eq!(m.stop(" ", true).map_err(|r| r.0), Err(Code::Usage), "forcer exige un nom (journal)");
        assert!(m.reservation.is_some());
        assert_eq!(m.stop("claude", true), Ok(Some("codex".into())));
        assert!(m.reservation.is_none());
    }

    #[test]
    fn expiration_apres_30_minutes_journalisee_et_jamais_sous_stop() {
        let mut m = Machine::default();
        m.prendre("codex", 0.0).expect("prendre");
        assert_eq!(m.expirer(EXPIRATION, EXPIRATION), None, "30 min pile : pas encore");
        // Sous STOP : gelée.
        m.poser_stop("[vigie] clic de l'utilisateur à 10:00:00", 10.0);
        assert_eq!(m.expirer(EXPIRATION + 100.0, EXPIRATION), None);
        assert!(m.reservation.is_some());
        m.stop = None;
        let ligne = m.expirer(EXPIRATION + 1.0, EXPIRATION).expect("expirée");
        assert_eq!(ligne["commande"], "expiration");
        assert_eq!(ligne["agent"], "codex");
        assert_eq!(ligne["args"][0], "30 min sans action");
        assert!(m.reservation.is_none());
        assert_eq!(m.dernier_agent.as_deref(), Some("codex"));
        // Une réservation active n'expire pas.
        m.prendre("claude", 5000.0).expect("prendre");
        m.noter_activite("claude", 6000.0);
        assert_eq!(m.expirer(6000.0 + EXPIRATION - 1.0, EXPIRATION), None);
        // Une fois expirée, un autre agent peut prendre l'écran.
        assert!(m.expirer(6000.0 + EXPIRATION + 1.0, EXPIRATION).is_some());
        assert_eq!(m.prendre("codex", 9000.0), Ok(true));
    }

    #[test]
    fn reprendre_leve_le_stop_et_reprend_la_reservation() {
        let mut m = Machine::default();
        m.prendre("codex", 0.0).expect("prendre");
        m.poser_stop("[vigie] souris bougée par l'utilisateur (1,2 → 300,400) à 10:00:00", 5.0);
        // Pas l'arrêt d'un autre.
        let (code, msg) = m.reprendre("claude", 10.0).expect_err("pas à lui");
        assert_eq!(code, Code::Reserve);
        assert!(msg.contains("ce n'est pas à toi de lever son arrêt"), "{msg}");
        assert!(m.stop.is_some());
        let leve = m.reprendre("codex", 10.0).expect("levé").expect("il y avait un STOP");
        assert_eq!(leve.agent, "codex");
        assert!(m.stop.is_none());
        assert_eq!(m.reservation.as_ref().map(|r| r.actif), Some(10.0));
        assert_eq!(m.controler("codex", 11.0, None), Ok(false));
        // Après `stop` (réservation libérée, STOP gardé) : `reprendre` réserve implicitement.
        let mut m = Machine::default();
        m.prendre("claude", 0.0).expect("prendre");
        m.poser_stop("[vigie] clic de l'utilisateur à 10:00:00", 1.0);
        m.stop("claude", false).expect("stop");
        let leve = m.reprendre("claude", 20.0).expect("levé");
        assert!(leve.is_some());
        let r = m.reservation.clone().expect("réservation implicite");
        assert!(r.implicite);
        assert_eq!(r.agent, "claude");
        // Sans STOP : rien à lever, la réservation est reprise.
        assert_eq!(m.reprendre("claude", 30.0), Ok(None));
    }

    #[test]
    fn stop_signe_par_le_dernier_agent_apres_la_fin_de_reservation() {
        let mut m = Machine::default();
        m.prendre("charli", 0.0).expect("prendre");
        m.rendre("charli").expect("rendre");
        assert!(m.poser_stop("[vigie] clic de l'utilisateur à 10:00:00", 1.0));
        assert_eq!(m.stop.as_ref().map(|s| s.agent.as_str()), Some("charli"));
    }

    #[test]
    fn fichiers_pilote_et_stop() {
        let d = dossier();
        let mut m = Machine::default();
        m.controler("claude", 12.5, None).expect("implicite");
        persister(&d, &m).expect("persister");
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(d.join("pilote")).expect("pilote")).expect("json");
        assert_eq!(v["agent"], "claude");
        assert_eq!(v["ts"], 12.5);
        assert_eq!(v["implicite"], true);
        assert_eq!(charger(&d).reservation, m.reservation);
        // Un `stop` posé à la main (texte libre) vaut STOP.
        std::fs::write(d.join("stop"), "arrêt demandé par l'utilisateur\n").expect("stop");
        let s = lire_stop(&d).expect("STOP");
        assert_eq!(s.raison, "arrêt demandé par l'utilisateur");
        // Un `stop` vide aussi.
        std::fs::write(d.join("stop"), "").expect("stop");
        assert!(lire_stop(&d).is_some());
        // `persister` n'efface jamais `stop` (seul `reprendre` le fait).
        persister(&d, &Machine::default()).expect("persister");
        assert!(d.join("stop").exists());
        assert!(!d.join("pilote").exists());
        effacer_stop(&d).expect("effacer");
        assert!(lire_stop(&d).is_none());
        effacer_stop(&d).expect("déjà effacé : pas une erreur");
        // Un `pilote` illisible ou sans agent : pas de réservation.
        std::fs::write(d.join("pilote"), "{\"agent\": \"\"}").expect("pilote");
        assert!(charger(&d).reservation.is_none());
        std::fs::write(d.join("pilote"), "n'importe quoi").expect("pilote");
        assert!(charger(&d).reservation.is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn vigie_seuils_et_causes() {
        let r = (1000, 500);
        assert_eq!(juger(Entree::Mouvement(1040, 540), r), None, "40 px pile : toléré");
        assert_eq!(juger(Entree::Mouvement(960, 460), r), None);
        assert_eq!(juger(Entree::Mouvement(1041, 500), r), Some(Cause::Souris));
        assert_eq!(juger(Entree::Mouvement(1000, 459), r), Some(Cause::Souris));
        assert_eq!(juger(Entree::Mouvement(i32::MIN, i32::MAX), (i32::MAX, i32::MIN)), Some(Cause::Souris));
        assert_eq!(juger(Entree::Clic, r), Some(Cause::Clic));
        assert_eq!(juger(Entree::Molette, r), Some(Cause::Molette));
        assert_eq!(juger(Entree::Touche, r), Some(Cause::Clavier));
        for c in [Cause::Souris, Cause::Clic, Cause::Molette, Cause::Clavier, Cause::Autre] {
            assert_eq!(Cause::depuis(c as u8), Some(c));
            let raison = raison_vigie(c, (1, 2), (300, 400), "18:06:15");
            assert_eq!(cause_de(&raison), c, "{raison}");
        }
        assert_eq!(
            raison_vigie(Cause::Souris, (1, 2), (300, 400), "18:06:15"),
            "[vigie] souris bougée par l'utilisateur (1,2 → 300,400) à 18:06:15"
        );
        assert_eq!(raison_vigie(Cause::Clic, (1, 2), (1, 2), "18:06:03"), "[vigie] clic de l'utilisateur à 18:06:03");
        // Les raisons de la v3 Linux se lisent aussi.
        assert_eq!(cause_de("[vigie] clic de Félix à 18:06:03"), Cause::Clic);
        assert_eq!(cause_de("[cadre] souris bougée par Félix (1,2 → 3,4) à 18:06:15"), Cause::Souris);
        assert_eq!(cause_de("[ecran] cadre non réaffiché après `reprendre` : STOP reposé"), Cause::Autre);
    }

    #[test]
    fn textes_de_l_etiquette() {
        assert_eq!(
            texte_etiquette(Mode::Pilote, "claude", Cause::Autre),
            "CLAUDE PILOTE L'ÉCRAN — bouge la souris pour l'arrêter"
        );
        assert_eq!(
            texte_etiquette(Mode::Arret, "claude", Cause::Souris),
            "ARRÊT — tu as bougé la souris, CLAUDE lâche l'écran"
        );
        assert_eq!(texte_etiquette(Mode::Arret, "codex", Cause::Clic), "ARRÊT — tu as cliqué, CODEX lâche l'écran");
        assert_eq!(
            texte_etiquette(Mode::Arret, "codex", Cause::Molette),
            "ARRÊT — tu as tourné la molette, CODEX lâche l'écran"
        );
        assert_eq!(
            texte_etiquette(Mode::Arret, "codex", Cause::Clavier),
            "ARRÊT — tu as tapé au clavier, CODEX lâche l'écran"
        );
        assert_eq!(texte_etiquette(Mode::Arret, "codex", Cause::Autre), "ARRÊT — CODEX est arrêté et lâche l'écran");
        assert!(texte_etiquette(Mode::Reflechit, "charli", Cause::Autre).starts_with("CHARLI RÉFLÉCHIT"));
        // Un nom libre ne met rien d'autre à l'écran.
        assert_eq!(nom_affiche("a\u{7}<b>\nc"), "abc");
        assert_eq!(nom_affiche("\n"), "?");
        assert_eq!(nom_affiche(&"x".repeat(100)).len(), 24);
    }

    #[test]
    fn ce_que_montre_le_cadre() {
        let mut m = Machine::default();
        assert_eq!(m.voulu(0.0, false, false), None, "personne ne pilote : pas de cadre");
        assert_eq!(m.voulu(0.0, true, false), None, "un STOP sans réservation ne montre rien");
        m.prendre("claude", 0.0).expect("prendre");
        assert_eq!(m.voulu(10.0, false, false), Some((Mode::Pilote, "claude".into())));
        assert_eq!(m.voulu(61.0, false, false), Some((Mode::Reflechit, "claude".into())));
        assert_eq!(m.voulu(10.0, true, false), Some((Mode::Arret, "claude".into())), "STOP vu par la vigie");
        m.poser_stop("x", 5.0);
        assert_eq!(m.voulu(10.0, false, false).map(|v| v.0), Some(Mode::Arret));
        // Réservation rendue pendant un geste : le cadre reste tant que le geste vit.
        let mut m = Machine::default();
        m.prendre("codex", 0.0).expect("prendre");
        m.stop("codex", false).expect("stop");
        assert_eq!(m.voulu(1.0, false, true), Some((Mode::Pilote, "codex".into())));
        assert_eq!(m.voulu(1.0, false, false), None);
    }

    #[test]
    fn journal_lisible_et_sans_valeur_tapee() {
        let brute = r#"{"agent":"claude","args":{"cible":"e12","texte":"mot de passe"},"commande":"taper","fenetre":"Bloc-notes","sortie":"ok","ts":"2026-12-03T10:00:00"}"#;
        assert_eq!(
            ligne_lisible(brute).as_deref(),
            Some(
                r#"2026-12-03T10:00:00  claude   taper  {"args": {"cible": "e12", "texte": "mot de passe"}, "fenetre": "Bloc-notes", "sortie": "ok"}"#
            )
        );
        assert_eq!(ligne_lisible("pas du json"), None);
        let v = masquer(serde_json::json!({"cible": "e12", "texte": "mot de passe", "imbrique": {"Valeur": "1234"},
                                            "liste": [{"secret": "x"}], "n": 3}));
        assert_eq!(v["cible"], "e12");
        assert_eq!(v["texte"], "‹12 caractère(s)›");
        assert_eq!(v["imbrique"]["Valeur"], "‹4 caractère(s)›");
        assert_eq!(v["liste"][0]["secret"], "‹1 caractère(s)›");
        assert_eq!(v["n"], 3);
        assert!(!v.to_string().contains("mot de passe"));
        let contenu = format!("{brute}\nillisible\n\n{brute}\n");
        assert_eq!(dernieres_lignes(&contenu, 1).len(), 1);
        assert_eq!(dernieres_lignes(&contenu, 20).len(), 2, "la ligne illisible est sautée");
    }

    #[test]
    fn etat_au_format_de_la_v3() {
        let mut m = Machine::default();
        let vue = VueCadre { fil: true, affiche: true, crochets: true, ..Default::default() };
        m.prendre("claude", 100.0).expect("prendre");
        let t = etat_texte(&m, 112.0, &vue, None);
        let l: Vec<&str> = t.lines().collect();
        assert!(l[0].starts_with("cadre : actif · vigie : active"), "{t}");
        assert_eq!(l[1], "écran réservé par : « claude » (inactif depuis 12 s)");
        m.poser_stop("[vigie] clic de l'utilisateur à 18:06:03", 113.0);
        let t = etat_texte(&m, 114.0, &vue, None);
        assert!(t.contains(
            "⛔ STOP : [vigie] clic de l'utilisateur à 18:06:03\n   (seul `ecran reprendre`, après le GO de l'utilisateur, le lève)"
        ));
        // Sans crochets : vigie ABSENTE.
        let sans = VueCadre { fil: true, affiche: false, crochets: false, ..Default::default() };
        let t = etat_texte(&m, 114.0, &sans, None);
        assert!(t.starts_with("cadre : absent — écran réservé SANS cadre"), "{t}");
        assert!(t.contains("ABSENTE — aucun arrêt d'urgence"), "{t}");
        // Personne ne pilote.
        let t =
            etat_texte(&Machine::default(), 0.0, &VueCadre { fil: true, crochets: true, ..Default::default() }, None);
        assert_eq!(t, "cadre : absent · vigie : en veille (crochets posés : elle juge pendant une réservation)\n");
        // Capture non exclue : dit.
        let v = VueCadre { fil: true, affiche: true, crochets: true, affinite_refusee: true, erreur: None };
        assert!(etat_texte(&m, 0.0, &v, None).contains("WDA_EXCLUDEFROMCAPTURE"));
    }
}
