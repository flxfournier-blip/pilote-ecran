//! Entrées synthétiques et fenêtres (MODULE « gestes » — agent B). Signatures FIXÉES par le socle.
//!
//! `SendInput` seulement (souris en coordonnées absolues `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, normalisées
//! sur l'écran virtuel `SM_XVIRTUALSCREEN…` ; clavier : texte en `KEYEVENTF_UNICODE` caractère par caractère — accents
//! et emoji compris, indépendant de la disposition —, touches nommées en codes virtuels). Le service est « Per-Monitor
//! DPI aware v2 » : tout est en pixels physiques.
//!
//! `stop` est consulté entre chaque événement (trajet `lent` de ~2 s, chaque caractère, chaque touche) : s'il rend
//! vrai, on s'arrête net et on dit combien est parti. Les entrées injectées portent le drapeau `LLMHF_INJECTED` /
//! `LLKHF_INJECTED` : la vigie du module poste les distingue de la vraie souris de l'utilisateur.
//!
//! Noms de touches acceptés (ceux de xdotool, que les agents connaissent) : Return, Enter, Tab, Escape, BackSpace,
//! Delete, Insert, Home, End, Page_Up, Prior, Page_Down, Next, Up, Down, Left, Right, F1…F24, space, Menu, Print,
//! Pause, CapsLock (refusé : jamais), lettres et chiffres, ponctuation simple ; modificateurs ctrl, shift, alt,
//! super/win ; combinaisons `ctrl+shift+s`. Un nom inconnu est REFUSÉ avant tout envoi (jamais avalé).

#![allow(dead_code)]

use ecran_commun::geste::{Bouton, Sens};

use crate::modele::Hwnd;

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

/// Vérifie une suite de combinaisons (`["ctrl+s", "Return"]`) sans rien envoyer.
pub fn valider_touches(combos: &[String]) -> Result<(), String> {
    let _ = combos;
    Err("entrees : pas encore écrit".into())
}

/// Déplace le pointeur (trajet progressif ~2 s si `lent`).
pub fn deplacer(x: i32, y: i32, lent: bool, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    let _ = (x, y, lent, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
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
    let _ = (x, y, bouton, nombre, avec, lent, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
}

/// Molette au point (x, y) : `crans` crans dans le sens donné (WHEEL_DELTA = 120 par cran ; horizontal = HWHEEL).
pub fn molette(x: i32, y: i32, sens: Sens, crans: u32, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    let _ = (x, y, sens, crans, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
}

/// Glisser-déposer : appui, trajet progressif, relâché (toujours relâché, même sur STOP).
pub fn glisser(de: (i32, i32), vers: (i32, i32), lent: bool, stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    let _ = (de, vers, lent, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
}

/// Tape un texte dans la fenêtre au premier plan ; `\n` = Entrée (l'appelant a déjà refusé les sauts de ligne non
/// voulus). Rend le nombre de caractères envoyés.
pub fn taper(texte: &str, stop: &dyn Fn() -> bool) -> Result<usize, ErreurEntree> {
    let _ = (texte, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
}

/// Envoie des combinaisons de touches, dans l'ordre.
pub fn touches(combos: &[String], stop: &dyn Fn() -> bool) -> Result<(), ErreurEntree> {
    let _ = (combos, stop);
    Err(ErreurEntree::Refuse("entrees : pas encore écrit".into()))
}

/// La fenêtre au premier plan (racine : `GetAncestor(GA_ROOT)`).
pub fn fenetre_active() -> Hwnd {
    0
}

/// Met une fenêtre au premier plan et le CONFIRME (`GetForegroundWindow` relu, 1 s au plus) : restaure si réduite,
/// `SetForegroundWindow` (avec l'astuce de la touche Alt si Windows refuse le vol de focus). Erreur si non confirmé.
pub fn activer(hwnd: Hwnd) -> Result<(), String> {
    let _ = hwnd;
    Err("entrees : pas encore écrit".into())
}

/// Position du pointeur.
pub fn position_souris() -> (i32, i32) {
    (0, 0)
}

/// Le texte du presse-papiers (CF_UNICODETEXT), s'il y en a.
pub fn presse_papiers_lire() -> Option<String> {
    None
}

/// Remplace le presse-papiers par ce texte (puis le relit).
pub fn presse_papiers_ecrire(texte: &str) -> Result<(), String> {
    let _ = texte;
    Err("entrees : pas encore écrit".into())
}
