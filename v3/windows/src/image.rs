//! Capture et texte lu sur l'image (MODULE « image » — agent D). Signatures FIXÉES par le socle.
//!
//! Le REPLI quand UI Automation ne voit rien (appli muette, jeu, image) : capture GDI (`GetDC(NULL)` + `BitBlt` de
//! l'écran virtuel, ou d'une zone, en BGRA ; le cadre du pilote est exclu des captures par le module poste) et OCR
//! intégré à Windows (`Windows.Media.Ocr.OcrEngine::TryCreateFromUserProfileLanguages`, sinon `fr-FR`, sinon `en-US` ;
//! `SoftwareBitmap::CreateCopyFromBuffer` en `Bgra8` ; `RecognizeAsync(...).get()` hors fil STA). Aucun Tesseract,
//! rien à installer. Une image plus grande que `OcrEngine::MaxImageDimension` est découpée en bandes qui se
//! chevauchent (lignes dédoublonnées). Petites polices : agrandir ×2 avant l'OCR (puis ramener les boîtes à l'écran).
//!
//! Coordonnées rendues : TOUJOURS en pixels écran (origine de la capture ajoutée, échelle retirée).

#![allow(dead_code)]

use serde::{Deserialize, Serialize};

use crate::modele::Boite;

/// Une capture en mémoire.
#[derive(Clone, Debug)]
pub struct Capture {
    /// Ce qui a été capturé, en pixels écran.
    pub boite: Boite,
    pub largeur: u32,
    pub hauteur: u32,
    /// BGRA, ligne par ligne, de haut en bas.
    pub bgra: Vec<u8>,
}

/// Une ligne lue par l'OCR (`tN` dans `voir`), avec ses mots.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LigneLue {
    pub id: String,
    pub texte: String,
    pub boite: Boite,
    pub mots: Vec<MotLu>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MotLu {
    pub texte: String,
    pub boite: Boite,
}

/// L'écran virtuel entier (tous les moniteurs).
pub fn ecran_virtuel() -> Boite {
    Boite::default()
}

/// Capture une zone de l'écran (bornée à l'écran virtuel).
pub fn capturer(zone: Boite) -> Result<Capture, String> {
    let _ = zone;
    Err("image : pas encore écrit".into())
}

/// Écrit la capture en PNG (RGBA).
pub fn ecrire_png(c: &Capture, chemin: &std::path::Path) -> Result<(), String> {
    let _ = (c, chemin);
    Err("image : pas encore écrit".into())
}

/// Lit le texte de la capture : lignes numérotées `t1, t2…` de haut en bas, boîtes en pixels écran.
pub fn ocr(c: &Capture) -> Result<Vec<LigneLue>, String> {
    let _ = c;
    Err("image : pas encore écrit".into())
}

/// Cherche un libellé dans la capture (normalisé : `modele::normaliser`) : rend les occurrences, la boîte réduite
/// aux MOTS qui correspondent (pas toute la ligne), triées par score puis de haut en bas.
pub fn chercher(c: &Capture, motif: &str) -> Result<Vec<LigneLue>, String> {
    let _ = (c, motif);
    Err("image : pas encore écrit".into())
}
