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
//!
//! Organisation : la logique pure (bornage d'une zone, découpe en bandes et leurs « cœurs », agrandissement, passage
//! des boîtes de l'OCR à l'écran, assemblage et dédoublonnage des lignes, recherche d'un motif) est testée partout ;
//! les appels Windows (GDI, WinRT) sont dans le sous-module `sys`. Hors Windows, `sys` ne fait que refuser : le
//! fichier se compile et ses tests de logique tournent aussi sous Linux.
//!
//! Bandes : chaque bande garde les mots dont le CENTRE tombe dans son cœur (la bande amputée de la moitié de chaque
//! chevauchement). Un mot plus étroit que le chevauchement est donc lu entier, et une seule fois ; un mot coupé au
//! bord d'une bande a son centre hors du cœur et n'est pas gardé. Une ligne coupée par une couture verticale est
//! recousue (même rangée, écart de moins d'une hauteur et demie). Les lignes restées en double sont retirées.

#![allow(dead_code)]

use std::borrow::Cow;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::modele::{normaliser, Boite};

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

/// Au-dessous de cette hauteur de capture (px), l'image est agrandie avant l'OCR : petites polices mieux lues.
const HAUTEUR_AGRANDIR: u32 = 600;
/// Le facteur de cet agrandissement.
const FACTEUR_AGRANDI: u32 = 2;
/// Chevauchement de deux bandes, en pixels de l'image donnée à l'OCR : un mot plus étroit est toujours lu entier.
const CHEVAUCHEMENT: u32 = 256;
/// `OcrEngine::MaxImageDimension` s'il ne répond pas (valeur de Windows 10/11).
const DIMENSION_MAX_DEFAUT: u32 = 2600;
/// Plafond d'une bande, même si le moteur accepte plus : la mémoire tenue pendant une lecture reste bornée.
const DIMENSION_PLAFOND: u32 = 4096;
/// Le message quand aucune langue n'a de reconnaissance de texte.
pub const SANS_LANGUE: &str = "aucune langue OCR installée : Paramètres → Heure et langue → ajouter le français";

/// L'écran virtuel entier (tous les moniteurs).
pub fn ecran_virtuel() -> Boite {
    sys::ecran_virtuel()
}

/// Capture une zone de l'écran (bornée à l'écran virtuel).
pub fn capturer(zone: Boite) -> Result<Capture, String> {
    let z = zone_bornee(zone, ecran_virtuel())?;
    let bgra = sys::capturer(z)?;
    Ok(Capture { boite: z, largeur: z.w as u32, hauteur: z.h as u32, bgra })
}

/// Écrit la capture en PNG (RGBA).
pub fn ecrire_png(c: &Capture, chemin: &std::path::Path) -> Result<(), String> {
    verifier(c)?;
    let octets = encoder_png(c)?;
    // Écrit à côté puis renomme : un lecteur ne voit jamais une image à moitié écrite. Si le renommage est refusé
    // (l'ancienne image ouverte par une visionneuse), écriture directe.
    let provisoire = chemin.with_extension("png.part");
    std::fs::write(&provisoire, &octets)
        .map_err(|e| format!("png : écriture de {} impossible ({e})", provisoire.display()))?;
    if std::fs::rename(&provisoire, chemin).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&provisoire);
    std::fs::write(chemin, &octets).map_err(|e| format!("png : écriture de {} impossible ({e})", chemin.display()))
}

/// Lit le texte de la capture : lignes numérotées `t1, t2…` de haut en bas, boîtes en pixels écran.
pub fn ocr(c: &Capture) -> Result<Vec<LigneLue>, String> {
    verifier(c)?;
    // `chercher` sur plusieurs motifs relit la même capture : la dernière lecture est gardée, par empreinte des
    // pixels (mêmes pixels, même texte).
    let cle = empreinte(c);
    if let Some((k, lignes)) = MEMOIRE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *k == cle {
            return Ok(lignes.clone());
        }
    }
    let lignes = sys::lire(c, None)?;
    *MEMOIRE.lock().unwrap_or_else(|e| e.into_inner()) = Some((cle, lignes.clone()));
    Ok(lignes)
}

/// Cherche un libellé dans la capture (normalisé : `modele::normaliser`) : rend les occurrences, la boîte réduite
/// aux MOTS qui correspondent (pas toute la ligne), triées par score puis de haut en bas.
pub fn chercher(c: &Capture, motif: &str) -> Result<Vec<LigneLue>, String> {
    if jetons(motif).is_empty() {
        return Ok(vec![]);
    }
    Ok(chercher_dans(&ocr(c)?, motif))
}

/// La dernière lecture : (empreinte des pixels, lignes).
static MEMOIRE: Mutex<Option<(u64, Vec<LigneLue>)>> = Mutex::new(None);

/// Empreinte d'une capture (boîte, taille, pixels).
fn empreinte(c: &Capture) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (c.boite.x, c.boite.y, c.boite.w, c.boite.h, c.largeur, c.hauteur).hash(&mut h);
    c.bgra.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------------------------------------------
// Logique pure : capture et PNG

/// La zone demandée, bornée à l'écran virtuel. Calcul en i64 : une zone venue du JSON ne déborde jamais.
pub(crate) fn zone_bornee(zone: Boite, ecran: Boite) -> Result<Boite, String> {
    if ecran.vide() {
        return Err("écran virtuel vide : cette session n'a pas de bureau ?".into());
    }
    if zone.vide() {
        return Err(format!("zone vide ({}×{})", zone.w, zone.h));
    }
    let (zx0, zy0) = (zone.x as i64, zone.y as i64);
    let (zx1, zy1) = (zx0 + zone.w as i64, zy0 + zone.h as i64);
    let (ex0, ey0) = (ecran.x as i64, ecran.y as i64);
    let (ex1, ey1) = (ex0 + ecran.w as i64, ey0 + ecran.h as i64);
    let (x0, y0, x1, y1) = (zx0.max(ex0), zy0.max(ey0), zx1.min(ex1), zy1.min(ey1));
    if x1 <= x0 || y1 <= y0 {
        return Err(format!(
            "zone {},{} {}×{} hors de l'écran virtuel ({},{} {}×{})",
            zone.x, zone.y, zone.w, zone.h, ecran.x, ecran.y, ecran.w, ecran.h
        ));
    }
    // Bornée à l'écran (des i32) : les conversions sont exactes.
    Ok(Boite { x: x0 as i32, y: y0 as i32, w: (x1 - x0) as i32, h: (y1 - y0) as i32 })
}

/// Taille et tampon cohérents.
fn verifier(c: &Capture) -> Result<(), String> {
    let attendu = (c.largeur as usize).checked_mul(c.hauteur as usize).and_then(|n| n.checked_mul(4));
    match attendu {
        Some(n) if n > 0 && n == c.bgra.len() => Ok(()),
        _ => Err(format!("capture incohérente : {}×{} px pour {} octets", c.largeur, c.hauteur, c.bgra.len())),
    }
}

/// BGRA → RGBA, alpha à 255.
pub(crate) fn en_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(bgra.len());
    for p in bgra.as_chunks::<4>().0 {
        o.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    o
}

/// Le PNG de la capture, en mémoire (les erreurs d'écriture ne se perdent pas dans un tampon lâché).
fn encoder_png(c: &Capture) -> Result<Vec<u8>, String> {
    let rgba = en_rgba(&c.bgra);
    let mut sortie = Vec::new();
    let mut enc = png::Encoder::new(&mut sortie, c.largeur, c.hauteur);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().map_err(|e| format!("png : {e}"))?;
    w.write_image_data(&rgba).map_err(|e| format!("png : {e}"))?;
    w.finish().map_err(|e| format!("png : {e}"))?;
    Ok(sortie)
}

// ---------------------------------------------------------------------------------------------------------------
// Logique pure : bandes, agrandissement, passage à l'écran, assemblage

/// Le facteur d'agrandissement avant l'OCR, d'après la hauteur de la capture.
pub(crate) fn facteur(hauteur: u32) -> u32 {
    if hauteur < HAUTEUR_AGRANDIR {
        FACTEUR_AGRANDI
    } else {
        1
    }
}

/// Coupe `[0, longueur)` en segments `(début, longueur)` d'au plus `max`, chacun chevauchant le suivant d'au moins
/// `chevauchement`, le dernier finissant à `longueur`. Un seul segment si tout tient.
pub(crate) fn decouper(longueur: u32, max: u32, chevauchement: u32) -> Vec<(u32, u32)> {
    if longueur == 0 {
        return vec![];
    }
    let max = max.max(1);
    if longueur <= max {
        return vec![(0, longueur)];
    }
    let o = u64::from(if chevauchement >= max { max / 4 } else { chevauchement });
    let (l, m) = (u64::from(longueur), u64::from(max));
    // n segments de `seg` : n·(m − o) ≥ l − o garantit seg ≤ m et un pas ≤ seg − o.
    let n = (l - o).div_ceil(m - o).max(2);
    let seg = (l + (n - 1) * o).div_ceil(n);
    (0..n).map(|i| ((i * (l - seg) / (n - 1)) as u32, seg as u32)).collect()
}

/// Le cœur de chaque segment `[début, fin)` : les coutures au milieu de chaque chevauchement. Les cœurs se suivent
/// sans trou ni recouvrement de 0 à `longueur`.
pub(crate) fn coeurs(segments: &[(u32, u32)], longueur: u32) -> Vec<(u32, u32)> {
    let couture = |i: usize| (segments[i + 1].0 + segments[i].0 + segments[i].1) / 2;
    (0..segments.len())
        .map(|i| {
            let debut = if i == 0 { 0 } else { couture(i - 1) };
            let fin = if i + 1 == segments.len() { longueur } else { couture(i) };
            (debut, fin)
        })
        .collect()
}

/// Un morceau de la capture lu d'un coup par l'OCR (pixels de la capture).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tuile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// `[x0, y0, x1, y1)` : la part dont cette tuile répond (les cœurs de toutes les tuiles pavent la capture).
    pub coeur: [u32; 4],
}

impl Tuile {
    fn dans_coeur(&self, x: i32, y: i32) -> bool {
        let [x0, y0, x1, y1] = self.coeur.map(|v| v as i64);
        let (x, y) = (x as i64, y as i64);
        x >= x0 && x < x1 && y >= y0 && y < y1
    }
}

/// Les tuiles d'une capture `largeur × hauteur` : au plus `max` px de côté, chevauchement `chevauchement`, de haut
/// en bas puis de gauche à droite.
pub(crate) fn tuiles(largeur: u32, hauteur: u32, max: u32, chevauchement: u32) -> Vec<Tuile> {
    let (sx, sy) = (decouper(largeur, max, chevauchement), decouper(hauteur, max, chevauchement));
    let (cx, cy) = (coeurs(&sx, largeur), coeurs(&sy, hauteur));
    let mut out = Vec::with_capacity(sx.len() * sy.len());
    for (&(y, h), &(y0, y1)) in sy.iter().zip(&cy) {
        for (&(x, w), &(x0, x1)) in sx.iter().zip(&cx) {
            out.push(Tuile { x, y, w, h, coeur: [x0, y0, x1, y1] });
        }
    }
    out
}

/// Les pixels BGRA d'une tuile, agrandis ×`k` (bilinéaire), alpha à 255 : l'image donnée à l'OCR, et sa taille.
/// Sans découpe, ni agrandissement, ni alpha à corriger : la capture elle-même, sans copie.
pub(crate) fn preparer<'a>(bgra: &'a [u8], largeur: u32, t: &Tuile, k: u32) -> (Cow<'a, [u8]>, u32, u32) {
    let k = k.max(1);
    if t.w == 0 || t.h == 0 {
        return (Cow::Owned(vec![]), 0, 0);
    }
    let entiere = t.x == 0 && t.y == 0 && t.w == largeur && bgra.len() == t.w as usize * t.h as usize * 4;
    if k == 1 && entiere && bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
        return (Cow::Borrowed(bgra), t.w, t.h);
    }
    let ligne = largeur as usize * 4;
    let gauche = t.x as usize * 4;
    if k == 1 {
        let mut o = Vec::with_capacity(t.w as usize * t.h as usize * 4);
        for y in t.y..t.y + t.h {
            let d = y as usize * ligne + gauche;
            o.extend_from_slice(&bgra[d..d + t.w as usize * 4]);
        }
        for p in o.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        return (Cow::Owned(o), t.w, t.h);
    }
    // Pour chaque pixel de sortie : les deux pixels source voisins sur l'axe et le poids du second.
    let axe = |n: u32| -> Vec<(usize, usize, f32)> {
        (0..n * k)
            .map(|o| {
                let s = ((o as f32 + 0.5) / k as f32 - 0.5).max(0.0);
                let i0 = (s.floor() as u32).min(n - 1);
                let i1 = (i0 + 1).min(n - 1);
                (i0 as usize, i1 as usize, (s - i0 as f32).clamp(0.0, 1.0))
            })
            .collect()
    };
    let (colonnes, rangs) = (axe(t.w), axe(t.h));
    let (w, h) = (t.w * k, t.h * k);
    let mut o = vec![0u8; w as usize * h as usize * 4];
    for (oy, &(r0, r1, fy)) in rangs.iter().enumerate() {
        let l0 = (t.y as usize + r0) * ligne + gauche;
        let l1 = (t.y as usize + r1) * ligne + gauche;
        let base = oy * w as usize * 4;
        for (ox, &(c0, c1, fx)) in colonnes.iter().enumerate() {
            let d = base + ox * 4;
            for ch in 0..3 {
                let p = |l: usize, c: usize| bgra[l + c * 4 + ch] as f32;
                let haut = p(l0, c0) + (p(l0, c1) - p(l0, c0)) * fx;
                let bas = p(l1, c0) + (p(l1, c1) - p(l1, c0)) * fx;
                o[d + ch] = (haut + (bas - haut) * fy).round().clamp(0.0, 255.0) as u8;
            }
            o[d + 3] = 255;
        }
    }
    (Cow::Owned(o), w, h)
}

/// Un mot tel que l'OCR le rend : boîte `(x, y, largeur, hauteur)` dans l'image donnée à l'OCR (tuile agrandie).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MotBrut {
    pub texte: String,
    pub rect: (f32, f32, f32, f32),
}

/// Une ligne telle que l'OCR la rend.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LigneBrute {
    pub texte: String,
    pub mots: Vec<MotBrut>,
}

/// Une boîte de l'image agrandie ×`k` ramenée à l'échelle 1 (boîte englobante : bords arrondis vers l'extérieur),
/// puis décalée de `decalage`.
pub(crate) fn vers_ecran(r: (f32, f32, f32, f32), k: u32, decalage: (i32, i32)) -> Boite {
    let k = k.max(1) as f32;
    let (x0, y0) = ((r.0 / k).floor(), (r.1 / k).floor());
    let (x1, y1) = (((r.0 + r.2.max(0.0)) / k).ceil(), ((r.1 + r.3.max(0.0)) / k).ceil());
    Boite {
        x: decalage.0.saturating_add(x0 as i32),
        y: decalage.1.saturating_add(y0 as i32),
        w: ((x1 - x0) as i32).max(1),
        h: ((y1 - y0) as i32).max(1),
    }
}

/// La boîte qui englobe toutes celles-ci.
fn englobante(boites: impl IntoIterator<Item = Boite>) -> Boite {
    let mut it = boites.into_iter();
    let Some(b) = it.next() else { return Boite::default() };
    let (mut x0, mut y0, mut x1, mut y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
    for b in it {
        x0 = x0.min(b.x);
        y0 = y0.min(b.y);
        x1 = x1.max(b.x + b.w);
        y1 = y1.max(b.y + b.h);
    }
    Boite { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// Deux boîtes qui se recouvrent sur au moins la moitié de la plus petite.
fn recouvre_moitie(a: &Boite, b: &Boite) -> bool {
    let i = a.inter(b);
    let petite = (a.w as i64 * a.h as i64).min(b.w as i64 * b.h as i64);
    petite > 0 && 2 * (i.w as i64 * i.h as i64) >= petite
}

fn joindre(mots: &[MotLu]) -> String {
    mots.iter().map(|m| m.texte.as_str()).collect::<Vec<_>>().join(" ")
}

/// Les lectures de chaque tuile → les lignes en pixels écran, numérotées `t1, t2…` de haut en bas.
/// `k` : l'agrandissement appliqué avant l'OCR ; `origine` : le coin de la capture à l'écran.
pub(crate) fn assembler(lus: &[(Tuile, Vec<LigneBrute>)], k: u32, origine: (i32, i32)) -> Vec<LigneLue> {
    struct Segment {
        tuile: usize,
        texte: String,
        mots: Vec<MotLu>,
        boite: Boite,
    }
    // 1. Dans chaque tuile, les mots dont le centre est dans son cœur, en pixels écran.
    let mut segments: Vec<Segment> = vec![];
    for (i, (t, lignes)) in lus.iter().enumerate() {
        for l in lignes {
            let mut mots = vec![];
            let mut tous = true;
            for m in &l.mots {
                let texte = m.texte.trim();
                if texte.is_empty() {
                    continue;
                }
                let local = vers_ecran(m.rect, k, (t.x as i32, t.y as i32));
                let (cx, cy) = local.centre();
                if t.dans_coeur(cx, cy) {
                    let boite = Boite { x: local.x + origine.0, y: local.y + origine.1, ..local };
                    mots.push(MotLu { texte: texte.to_string(), boite });
                } else {
                    tous = false;
                }
            }
            if mots.is_empty() {
                continue;
            }
            let texte = if tous && !l.texte.trim().is_empty() { l.texte.trim().to_string() } else { joindre(&mots) };
            let boite = englobante(mots.iter().map(|m| m.boite));
            segments.push(Segment { tuile: i, texte, mots, boite });
        }
    }
    // 2. Une ligne coupée par une couture verticale est recousue : morceaux de tuiles DIFFÉRENTES, même rangée
    //    (recouvrement vertical ≥ moitié de la plus petite hauteur), écart horizontal entre −1 et 1,5 hauteur.
    let mut rangees: Vec<Vec<Segment>> = vec![];
    if lus.len() > 1 {
        segments.sort_by_key(|s| (s.boite.x, s.boite.y));
        for s in segments {
            let b = s.boite;
            let mut place: Option<(usize, i32)> = None;
            for (i, r) in rangees.iter().enumerate() {
                let Some(d) = r.last() else { continue };
                if d.tuile == s.tuile {
                    continue;
                }
                let db = d.boite;
                let haut = db.h.max(b.h);
                let vertical = (db.y + db.h).min(b.y + b.h) - db.y.max(b.y);
                let ecart = b.x - (db.x + db.w);
                if vertical * 2 >= db.h.min(b.h)
                    && ecart >= -haut
                    && ecart * 2 <= 3 * haut
                    && place.is_none_or(|(_, e)| ecart < e)
                {
                    place = Some((i, ecart));
                }
            }
            match place {
                Some((i, _)) => rangees[i].push(s),
                None => rangees.push(vec![s]),
            }
        }
    } else {
        rangees = segments.into_iter().map(|s| vec![s]).collect();
    }
    let lignes: Vec<LigneLue> = rangees
        .into_iter()
        .map(|r| {
            let texte = r.iter().map(|s| s.texte.as_str()).collect::<Vec<_>>().join(" ");
            let mots: Vec<MotLu> = r.into_iter().flat_map(|s| s.mots).collect();
            LigneLue { id: String::new(), texte, boite: englobante(mots.iter().map(|m| m.boite)), mots }
        })
        .collect();
    // 3. Dédoublonnage : même texte (normalisé) au même endroit → une seule ligne.
    let mut uniques: Vec<LigneLue> = Vec::with_capacity(lignes.len());
    for l in lignes {
        let n = normaliser(&l.texte);
        if !uniques.iter().any(|u| recouvre_moitie(&u.boite, &l.boite) && normaliser(&u.texte) == n) {
            uniques.push(l);
        }
    }
    // 4. De haut en bas, puis de gauche à droite ; `t1, t2…`.
    uniques.sort_by_key(|l| (l.boite.y, l.boite.x));
    for (i, l) in uniques.iter_mut().enumerate() {
        l.id = format!("t{}", i + 1);
    }
    uniques
}

// ---------------------------------------------------------------------------------------------------------------
// Logique pure : recherche

/// Les jetons d'un texte : normalisé (`modele::normaliser`), coupé sur tout ce qui n'est ni lettre ni chiffre
/// (« l'ordonnance » → « l », « ordonnance » ; « 12,50 € » → « 12 », « 50 », « € »).
pub(crate) fn jetons(s: &str) -> Vec<String> {
    normaliser(s)
        .split(|c: char| !(c.is_alphanumeric() || c == '€'))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Un jeton LU égal au jeton voulu : `Some(false)` tel quel, `Some(true)` une fois corrigées les confusions
/// classiques de l'OCR dans un jeton qui mêle lettres et chiffres (« 0K » pour « ok », « c1ient » pour « client »).
/// Un jeton tout en chiffres n'est jamais corrigé, le motif jamais.
fn egal_lu(lu: &str, voulu: &str) -> Option<bool> {
    if lu == voulu {
        return Some(false);
    }
    let lettre = lu.chars().any(|c| c.is_alphabetic());
    let chiffre = lu.chars().any(|c| c.is_ascii_digit());
    let corrige = lu.chars().map(|c| match c {
        '0' => 'o',
        '1' => 'l',
        _ => c,
    });
    (lettre && chiffre && corrige.eq(voulu.chars())).then_some(true)
}

/// Où est `motif` dans ces lignes ? Une occurrence = une suite de mots CONSÉCUTIFS d'une ligne dont les jetons sont
/// ceux du motif (un petit jeton de 3 caractères au plus peut être sauté après le premier), ou dont la concaténation
/// est celle du motif (l'OCR colle « Tierspayant » ou coupe « Enregis trer »). Jamais d'à-peu-près au-delà :
/// « Valider » ne trouve pas « Validé ».
///
/// Chaque occurrence est rendue comme une `LigneLue` : `id` de la ligne qui la porte, texte et boîte des SEULS mots
/// pris. Score (comme `modele::score_libelle`) : toute la ligne 1,0 > début de ligne 0,8 > ailleurs 0,6, moins 0,05
/// si l'OCR a dû être corrigé ; tri par score, puis de haut en bas, puis de gauche à droite.
pub(crate) fn chercher_dans(lignes: &[LigneLue], motif: &str) -> Vec<LigneLue> {
    let cible = jetons(motif);
    if cible.is_empty() {
        return vec![];
    }
    let colle: String = cible.concat();
    let mut trouves: Vec<(f64, LigneLue)> = vec![];
    for li in lignes {
        let toks: Vec<(String, usize)> =
            li.mots.iter().enumerate().flat_map(|(i, m)| jetons(&m.texte).into_iter().map(move |t| (t, i))).collect();
        let mut prises: Vec<(Vec<usize>, bool)> = vec![];
        for depart in 0..toks.len() {
            // Suite de jetons égaux, un petit jeton sauté au plus.
            let (mut j, mut k, mut saute, mut corrige) = (depart, 0, false, false);
            let mut pris: Vec<usize> = vec![];
            while k < cible.len() && j < toks.len() {
                match egal_lu(&toks[j].0, &cible[k]) {
                    Some(c) => {
                        corrige |= c;
                        if pris.last() != Some(&toks[j].1) {
                            pris.push(toks[j].1);
                        }
                        j += 1;
                        k += 1;
                    }
                    None if !pris.is_empty() && !saute && toks[j].0.chars().count() <= 3 => {
                        saute = true;
                        j += 1;
                    }
                    None => break,
                }
            }
            if k == cible.len() {
                prises.push((pris, corrige));
                continue;
            }
            // Concaténation égale (mots collés ou coupés par l'OCR).
            if !colle.starts_with(toks[depart].0.as_str()) {
                continue;
            }
            let (mut acc, mut j) = (String::new(), depart);
            let mut pris: Vec<usize> = vec![];
            while j < toks.len() && acc.len() < colle.len() {
                acc.push_str(&toks[j].0);
                if pris.last() != Some(&toks[j].1) {
                    pris.push(toks[j].1);
                }
                j += 1;
            }
            if acc == colle {
                prises.push((pris, true));
            }
        }
        // Les mots qui portent du texte (une ponctuation seule ne compte pas pour « toute la ligne »).
        let utiles: Vec<usize> =
            li.mots.iter().enumerate().filter(|(_, m)| !jetons(&m.texte).is_empty()).map(|(i, _)| i).collect();
        for (pris, corrige) in prises {
            let mots: Vec<MotLu> = pris.iter().filter_map(|i| li.mots.get(*i).cloned()).collect();
            if mots.is_empty() {
                continue;
            }
            let place = if utiles.iter().all(|u| pris.contains(u)) {
                1.0
            } else if utiles.first() == pris.first() {
                0.8
            } else {
                0.6
            };
            let score = if corrige { place - 0.05 } else { place };
            let boite = englobante(mots.iter().map(|m| m.boite));
            trouves.push((score, LigneLue { id: li.id.clone(), texte: joindre(&mots), boite, mots }));
        }
    }
    trouves.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.boite.y.cmp(&b.1.boite.y)).then(a.1.boite.x.cmp(&b.1.boite.x)));
    // Deux stratégies sur les mêmes mots : une seule occurrence, la mieux notée.
    let mut out: Vec<LigneLue> = vec![];
    for (_, o) in trouves {
        if !out.iter().any(|d| recouvre_moitie(&d.boite, &o.boite)) {
            out.push(o);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------
// Appels Windows : GDI (capture) et WinRT (OCR)

#[cfg(windows)]
mod sys {
    use std::cell::Cell;
    use std::sync::Mutex;

    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
    };
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    use super::{
        assembler, facteur, preparer, tuiles, Capture, LigneBrute, LigneLue, MotBrut, CHEVAUCHEMENT,
        DIMENSION_MAX_DEFAUT, DIMENSION_PLAFOND, SANS_LANGUE,
    };
    use crate::modele::Boite;

    pub(super) fn ecran_virtuel() -> Boite {
        // SAFETY : GetSystemMetrics ne prend qu'un indice et rend un entier : ni pointeur, ni ressource à rendre.
        // Le service est « Per-Monitor DPI aware v2 » : ces valeurs sont en pixels physiques.
        unsafe {
            Boite {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    // --- Capture GDI : chaque ressource a son gardien, rendue même quand une étape échoue. -----------------------

    /// Le DC de l'écran (`GetDC(NULL)`), rendu par `ReleaseDC`.
    struct DcEcran(HDC);
    impl Drop for DcEcran {
        fn drop(&mut self) {
            // SAFETY : le DC vient de GetDC(None), vérifié non nul, et n'est rendu qu'ici, une seule fois.
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }

    /// Un DC mémoire (`CreateCompatibleDC`), détruit par `DeleteDC`.
    struct DcMemoire(HDC);
    impl Drop for DcMemoire {
        fn drop(&mut self) {
            // SAFETY : le DC vient de CreateCompatibleDC, vérifié non nul ; détruit ici seulement, après que le
            // gardien `Selection` (déclaré après lui, donc lâché avant) y a remis l'objet d'origine.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }

    /// Un bitmap (`CreateCompatibleBitmap`), détruit par `DeleteObject`.
    struct Bitmap(HBITMAP);
    impl Drop for Bitmap {
        fn drop(&mut self) {
            // SAFETY : le bitmap vient de CreateCompatibleBitmap, vérifié non nul ; il n'est plus sélectionné dans
            // aucun DC quand ce gardien est lâché (`Selection` l'a désélectionné avant).
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }

    /// L'objet d'origine d'un DC, remis en place par `SelectObject` à la fin.
    struct Selection {
        dc: HDC,
        ancien: HGDIOBJ,
    }
    impl Drop for Selection {
        fn drop(&mut self) {
            // SAFETY : `ancien` est ce que SelectObject a rendu pour ce même DC, encore vivant (son gardien est
            // déclaré avant celui-ci, donc lâché après).
            unsafe {
                let _ = SelectObject(self.dc, self.ancien);
            }
        }
    }

    /// Les pixels BGRA de `z` (bornée à l'écran virtuel par l'appelant), de haut en bas, alpha à 255.
    pub(super) fn capturer(z: Boite) -> Result<Vec<u8>, String> {
        let (w, h) = (z.w, z.h);
        let taille = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| format!("capture : zone trop grande ({w}×{h})"))?;
        // SAFETY : GetDC(None) rend le DC de tout l'écran virtuel (ou nul) ; il est confié aussitôt à son gardien.
        let ecran = unsafe { GetDC(None) };
        if ecran.is_invalid() {
            return Err("capture : GetDC a échoué (session sans bureau ?)".into());
        }
        let ecran = DcEcran(ecran);
        // SAFETY : DC source valide (gardé ci-dessus) ; le DC rendu (ou nul) est confié à son gardien.
        let memoire = unsafe { CreateCompatibleDC(Some(ecran.0)) };
        if memoire.is_invalid() {
            return Err("capture : CreateCompatibleDC a échoué".into());
        }
        let memoire = DcMemoire(memoire);
        // SAFETY : DC valide, taille strictement positive (zone bornée non vide) ; bitmap confié à son gardien.
        let bitmap = unsafe { CreateCompatibleBitmap(ecran.0, w, h) };
        if bitmap.is_invalid() {
            return Err(format!("capture : CreateCompatibleBitmap {w}×{h} a échoué (mémoire GDI ?)"));
        }
        let bitmap = Bitmap(bitmap);
        // SAFETY : DC mémoire et bitmap valides ; l'objet d'origine rendu est remis en place par `Selection`.
        let ancien = unsafe { SelectObject(memoire.0, bitmap.0.into()) };
        if ancien.is_invalid() {
            return Err("capture : SelectObject a échoué".into());
        }
        let selection = Selection { dc: memoire.0, ancien };
        // SAFETY : deux DC valides ; la destination fait exactement w×h ; la source est l'écran virtuel, dont `z`
        // est une partie (coordonnées écran, négatives possibles à gauche ou au-dessus de l'écran principal).
        // CAPTUREBLT : les fenêtres superposées (« layered ») sont prises aussi.
        unsafe { BitBlt(memoire.0, 0, 0, w, h, Some(ecran.0), z.x, z.y, SRCCOPY | CAPTUREBLT) }
            .map_err(|e| format!("capture : BitBlt a échoué ({})", e.message()))?;
        // GetDIBits exige que le bitmap ne soit plus sélectionné dans un DC.
        drop(selection);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Hauteur négative : lignes de haut en bas.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; taille];
        // SAFETY : le tampon fait exactement w×h×4 octets, ce que décrit `info` (32 bits, h lignes, sans
        // compression) ; DC et bitmap valides, le bitmap désélectionné.
        let lignes = unsafe {
            GetDIBits(ecran.0, bitmap.0, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS)
        };
        if lignes != h {
            return Err(format!("capture : GetDIBits a rendu {lignes} lignes sur {h}"));
        }
        // GDI laisse l'octet alpha à 0 : l'image est opaque.
        for p in bgra.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        Ok(bgra)
    }

    // --- OCR WinRT ---------------------------------------------------------------------------------------------

    thread_local! {
        /// L'appartement COM de ce fil : 0 pas encore vu, 1 MTA (initialisé par nous ou déjà), 2 STA (pas à nous).
        static APPARTEMENT: Cell<u8> = const { Cell::new(0) };
    }

    /// WinRT initialisé en MTA sur le fil appelant (une fois par fil). `Ok(false)` : le fil est déjà STA.
    /// Jamais de `RoUninitialize` : les fils du pool `spawn_blocking` sont réutilisés, l'appartement vit avec eux.
    fn fil_mta() -> Result<bool, String> {
        match APPARTEMENT.with(Cell::get) {
            1 => return Ok(true),
            2 => return Ok(false),
            _ => {}
        }
        // SAFETY : RoInitialize ne prend qu'une constante ; S_FALSE (déjà initialisé en MTA) est un succès.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => {
                APPARTEMENT.with(|a| a.set(1));
                Ok(true)
            }
            Err(e) if e.code() == RPC_E_CHANGED_MODE => {
                APPARTEMENT.with(|a| a.set(2));
                Ok(false)
            }
            Err(e) => Err(format!("OCR : RoInitialize a échoué ({})", e.message())),
        }
    }

    /// Le moteur, créé à la première lecture et gardé. Le verrou est tenu pendant toute une lecture : une seule à la
    /// fois pour tout le service (mémoire bornée à une bande, moteur jamais partagé entre deux lectures en cours).
    static MOTEUR: Mutex<Option<OcrEngine>> = Mutex::new(None);

    /// Langues du profil, sinon français, sinon anglais.
    fn creer_moteur() -> Result<OcrEngine, String> {
        // Un moteur absent revient comme un objet nul (erreur sans code) ; une vraie panne a un code.
        let mut panne: Option<String> = None;
        let mut noter = |e: windows::core::Error| {
            if e.code().is_err() && panne.is_none() {
                panne = Some(e.message());
            }
        };
        match OcrEngine::TryCreateFromUserProfileLanguages() {
            Ok(m) => return Ok(m),
            Err(e) => noter(e),
        }
        for etiquette in ["fr-FR", "en-US"] {
            match Language::CreateLanguage(&HSTRING::from(etiquette)).and_then(|l| OcrEngine::TryCreateFromLanguage(&l))
            {
                Ok(m) => return Ok(m),
                Err(e) => noter(e),
            }
        }
        Err(match panne {
            Some(p) => format!("OCR Windows indisponible ({p}) — {SANS_LANGUE}"),
            None => SANS_LANGUE.to_string(),
        })
    }

    /// Lit la capture. `max_impose` remplace `OcrEngine::MaxImageDimension` (essais du découpage en bandes).
    pub(super) fn lire(c: &Capture, max_impose: Option<u32>) -> Result<Vec<LigneLue>, String> {
        if fil_mta()? {
            return lire_mta(c, max_impose);
        }
        // Fil déjà STA (pas un fil du pool) : `.get()` y attendrait sans pomper les messages. Lecture sur un fil à part.
        std::thread::scope(|s| {
            s.spawn(|| {
                if fil_mta()? {
                    lire_mta(c, max_impose)
                } else {
                    Err("OCR : impossible d'obtenir un fil MTA".to_string())
                }
            })
            .join()
            .unwrap_or_else(|_| Err("OCR : le fil de lecture s'est arrêté net".to_string()))
        })
    }

    fn lire_mta(c: &Capture, max_impose: Option<u32>) -> Result<Vec<LigneLue>, String> {
        let mut garde = MOTEUR.lock().unwrap_or_else(|e| e.into_inner());
        let moteur = match garde.as_ref() {
            Some(m) => m.clone(),
            None => {
                let m = creer_moteur()?;
                *garde = Some(m.clone());
                m
            }
        };
        let max = match max_impose {
            Some(m) => m.max(2),
            None => OcrEngine::MaxImageDimension()
                .ok()
                .filter(|m| *m >= 512)
                .unwrap_or(DIMENSION_MAX_DEFAUT)
                .min(DIMENSION_PLAFOND),
        };
        let k = facteur(c.hauteur);
        let mut lus = vec![];
        for t in tuiles(c.largeur, c.hauteur, max / k, CHEVAUCHEMENT / k) {
            let (pixels, w, h) = preparer(&c.bgra, c.largeur, &t, k);
            let lignes = reconnaitre(&moteur, &pixels, w, h)?;
            lus.push((t, lignes));
        }
        drop(garde);
        Ok(assembler(&lus, k, (c.boite.x, c.boite.y)))
    }

    /// Une image BGRA (alpha 255) passée au moteur : ses lignes et ses mots, boîtes dans cette image.
    fn reconnaitre(moteur: &OcrEngine, bgra: &[u8], w: u32, h: u32) -> Result<Vec<LigneBrute>, String> {
        let err = |quoi: &str, e: windows::core::Error| format!("OCR : {quoi} a échoué ({})", e.message());
        let ecrivain = DataWriter::new().map_err(|e| err("DataWriter", e))?;
        ecrivain.WriteBytes(bgra).map_err(|e| err("DataWriter.WriteBytes", e))?;
        let tampon = ecrivain.DetachBuffer().map_err(|e| err("DataWriter.DetachBuffer", e))?;
        // Alpha à 255 partout : « prémultiplié » ne change rien aux couleurs.
        let image = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &tampon,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
            BitmapAlphaMode::Premultiplied,
        )
        .map_err(|e| err("SoftwareBitmap", e))?;
        let resultat = moteur
            .RecognizeAsync(&image)
            .map_err(|e| err("RecognizeAsync", e))?
            .get()
            .map_err(|e| err("reconnaissance", e))?;
        let mut lignes = vec![];
        for l in resultat.Lines().map_err(|e| err("OcrResult.Lines", e))? {
            let mut mots = vec![];
            for m in l.Words().map_err(|e| err("OcrLine.Words", e))? {
                let r = m.BoundingRect().map_err(|e| err("OcrWord.BoundingRect", e))?;
                let texte = m.Text().map_err(|e| err("OcrWord.Text", e))?.to_string_lossy();
                mots.push(MotBrut { texte, rect: (r.X, r.Y, r.Width, r.Height) });
            }
            let texte = l.Text().map_err(|e| err("OcrLine.Text", e))?.to_string_lossy();
            lignes.push(LigneBrute { texte, mots });
        }
        // Les pixels rendus tout de suite, sans attendre la dernière référence.
        let _ = image.Close();
        Ok(lignes)
    }
}

/// Hors Windows (vérification du dépôt sous Linux) : la logique pure se compile et se teste, rien ne se capture.
#[cfg(not(windows))]
mod sys {
    use super::{Capture, LigneLue};
    use crate::modele::Boite;

    const HORS_WINDOWS: &str = "capture et OCR : Windows seulement";

    pub(super) fn ecran_virtuel() -> Boite {
        Boite::default()
    }
    pub(super) fn capturer(_: Boite) -> Result<Vec<u8>, String> {
        Err(HORS_WINDOWS.into())
    }
    pub(super) fn lire(_: &Capture, _: Option<u32>) -> Result<Vec<LigneLue>, String> {
        Err(HORS_WINDOWS.into())
    }
}

// ---------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: i32, y: i32, w: i32, h: i32) -> Boite {
        Boite { x, y, w, h }
    }

    fn mot(t: &str, x: i32, y: i32, w: i32, h: i32) -> MotLu {
        MotLu { texte: t.into(), boite: b(x, y, w, h) }
    }

    /// Une ligne lue faite à la main : mots de largeur 10 px par caractère, espacés de 8 px.
    fn ligne(id: &str, y: i32, x: i32, texte: &str) -> LigneLue {
        let mut mots = vec![];
        let mut cx = x;
        for m in texte.split(' ') {
            let w = 10 * m.chars().count() as i32;
            mots.push(mot(m, cx, y, w, 16));
            cx += w + 8;
        }
        LigneLue { id: id.into(), texte: texte.into(), boite: englobante(mots.iter().map(|m| m.boite)), mots }
    }

    fn brut(t: &str, x: f32, y: f32, w: f32, h: f32) -> MotBrut {
        MotBrut { texte: t.into(), rect: (x, y, w, h) }
    }

    fn ligne_brute(mots: Vec<MotBrut>) -> LigneBrute {
        LigneBrute { texte: mots.iter().map(|m| m.texte.as_str()).collect::<Vec<_>>().join(" "), mots }
    }

    #[test]
    fn zone_bornee_a_l_ecran_virtuel() {
        // Deux écrans : le second à gauche de l'écran principal (x négatifs).
        let ecran = b(-1920, 0, 4480, 1440);
        assert_eq!(zone_bornee(b(-2000, -10, 300, 100), ecran), Ok(b(-1920, 0, 220, 90)));
        assert_eq!(zone_bornee(b(2500, 1400, 500, 500), ecran), Ok(b(2500, 1400, 60, 40)));
        assert_eq!(zone_bornee(ecran, ecran), Ok(ecran));
        assert!(zone_bornee(b(5000, 0, 10, 10), ecran).unwrap_err().contains("hors de l'écran"));
        assert!(zone_bornee(b(0, 0, 0, 10), ecran).unwrap_err().contains("zone vide"));
        assert!(zone_bornee(b(0, 0, 10, 10), Boite::default()).is_err());
        // Valeurs extrêmes venues du JSON : pas de débordement.
        assert_eq!(zone_bornee(b(i32::MAX, i32::MAX, i32::MAX, i32::MAX), ecran).ok(), None);
        assert_eq!(zone_bornee(b(i32::MIN, i32::MIN, i32::MAX, i32::MAX), ecran).ok(), None);
        assert_eq!(zone_bornee(b(-5000, -5000, i32::MAX, i32::MAX), ecran), Ok(ecran));
    }

    #[test]
    fn capture_verifiee_et_png() {
        let mut c = Capture { boite: b(10, 20, 3, 2), largeur: 3, hauteur: 2, bgra: vec![] };
        for i in 0..6u8 {
            c.bgra.extend_from_slice(&[i, 10 + i, 20 + i, 0]);
        }
        assert!(verifier(&c).is_ok());
        assert_eq!(&en_rgba(&c.bgra)[..8], &[20, 10, 0, 255, 21, 11, 1, 255]);
        // Aller-retour PNG.
        let dossier = std::env::temp_dir().join(format!("ecran-image-essai-{}", std::process::id()));
        std::fs::create_dir_all(&dossier).expect("dossier d'essai");
        let chemin = dossier.join("ecran.png");
        ecrire_png(&c, &chemin).expect("png écrit");
        ecrire_png(&c, &chemin).expect("png réécrit par-dessus");
        let fichier = std::fs::File::open(&chemin).expect("png relu");
        let mut lecteur = png::Decoder::new(fichier).read_info().expect("en-tête png");
        let mut pixels = vec![0u8; lecteur.output_buffer_size()];
        let info = lecteur.next_frame(&mut pixels).expect("image png");
        assert_eq!((info.width, info.height, info.color_type), (3, 2, png::ColorType::Rgba));
        assert_eq!(&pixels[..info.buffer_size()], en_rgba(&c.bgra).as_slice());
        assert!(!dossier.join("ecran.png.part").exists());
        let _ = std::fs::remove_dir_all(&dossier);
        // Tampon de la mauvaise taille : refusé, rien n'est écrit.
        c.bgra.pop();
        assert!(verifier(&c).is_err());
        assert!(ecrire_png(&c, &chemin).is_err());
    }

    #[test]
    fn decoupe_en_bandes() {
        assert_eq!(decouper(0, 2600, 256), vec![]);
        assert_eq!(decouper(2560, 2600, 256), vec![(0, 2560)]);
        assert_eq!(decouper(3840, 2600, 256), vec![(0, 2048), (1792, 2048)]);
        for l in (1..6000).step_by(37) {
            for m in [300u32, 1300, 2600] {
                for o in [0u32, 64, 128, 256] {
                    let s = decouper(l, m, o);
                    assert_eq!(s.first().map(|x| x.0), Some(0), "{l} {m} {o}");
                    let (d, n) = s[s.len() - 1];
                    assert_eq!(d + n, l, "fin {l} {m} {o} : {s:?}");
                    for (a, z) in s.iter().zip(s.iter().skip(1)) {
                        assert!(z.0 > a.0, "{l} {m} {o} : {s:?}");
                        assert!(a.0 + a.1 >= z.0 + o, "chevauchement {l} {m} {o} : {s:?}");
                    }
                    assert!(s.iter().all(|x| x.1 <= m && x.1 > 0), "{l} {m} {o} : {s:?}");
                }
            }
        }
        // Chevauchement absurde (≥ max) : ramené à un quart, la découpe finit quand même.
        let s = decouper(1000, 100, 100);
        assert_eq!(s.last().map(|x| x.0 + x.1), Some(1000));
    }

    #[test]
    fn coeurs_pavent_sans_trou() {
        for l in [700u32, 3840, 5121] {
            let s = decouper(l, 1000, 256);
            let c = coeurs(&s, l);
            assert_eq!(c[0].0, 0);
            assert_eq!(c[c.len() - 1].1, l);
            for (a, z) in c.iter().zip(c.iter().skip(1)) {
                assert_eq!(a.1, z.0, "{c:?}");
            }
            // Chaque cœur est à au moins un demi-chevauchement des bords intérieurs de son segment.
            for (i, (&(d, n), &(c0, c1))) in s.iter().zip(&c).enumerate() {
                if i > 0 {
                    assert!(c0 >= d + 128, "{s:?} {c:?}");
                }
                if i + 1 < s.len() {
                    assert!(d + n >= c1 + 128, "{s:?} {c:?}");
                }
            }
        }
    }

    #[test]
    fn tuiles_en_grille() {
        let t = tuiles(800, 600, 2600, 256);
        assert_eq!(t, vec![Tuile { x: 0, y: 0, w: 800, h: 600, coeur: [0, 0, 800, 600] }]);
        let t = tuiles(3840, 2160, 1300, 128);
        assert_eq!(t.len(), 4 * 2);
        // Chaque point de la capture est dans le cœur d'UNE seule tuile, et dans cette tuile.
        for y in (0..2160).step_by(53) {
            for x in (0..3840).step_by(71) {
                let qui: Vec<&Tuile> = t.iter().filter(|u| u.dans_coeur(x, y)).collect();
                assert_eq!(qui.len(), 1, "{x},{y}");
                let u = qui[0];
                assert!(x as u32 >= u.x && (x as u32) < u.x + u.w && y as u32 >= u.y && (y as u32) < u.y + u.h);
            }
        }
    }

    #[test]
    fn agrandir_et_decouper_les_pixels() {
        // 2×2 : noir, blanc / blanc, noir ; alpha 0 (corrigé à 255).
        let px = [0u8, 0, 0, 0, 255, 255, 255, 0, 255, 255, 255, 0, 0, 0, 0, 0];
        let entiere = Tuile { x: 0, y: 0, w: 2, h: 2, coeur: [0, 0, 2, 2] };
        let (o, w, h) = preparer(&px, 2, &entiere, 1);
        assert!(matches!(o, Cow::Owned(_)), "alpha à corriger : copie");
        assert_eq!((w, h), (2, 2));
        assert!(o.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let (o, w, h) = preparer(&px, 2, &entiere, 2);
        assert_eq!((w, h, o.len()), (4, 4, 64));
        // Les coins gardent leur couleur, le milieu est un mélange ; jamais hors de [0, 255].
        assert_eq!(&o[0..4], &[0, 0, 0, 255]);
        assert_eq!(&o[12..16], &[255, 255, 255, 255]);
        let milieu = o[(4 + 1) * 4];
        assert!(milieu > 0 && milieu < 255, "{milieu}");
        // Uni reste uni.
        let uni: Vec<u8> = [40u8, 80, 120, 255].repeat(6 * 4);
        let t = Tuile { x: 1, y: 1, w: 3, h: 2, coeur: [1, 1, 4, 3] };
        let (o, w, h) = preparer(&uni, 6, &t, 2);
        assert_eq!((w, h), (6, 4));
        assert!(o.as_chunks::<4>().0.iter().all(|p| *p == [40, 80, 120, 255]));
        // Découpe sans agrandissement : les bons pixels.
        let num: Vec<u8> = (0..4 * 3).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let t = Tuile { x: 1, y: 1, w: 2, h: 2, coeur: [1, 1, 3, 3] };
        let (o, _, _) = preparer(&num, 4, &t, 1);
        assert_eq!(o.as_chunks::<4>().0.iter().map(|p| p[0]).collect::<Vec<_>>(), vec![5, 6, 9, 10]);
        // Capture entière, opaque, à l'échelle 1 : aucune copie.
        let (o, _, _) = preparer(&uni, 6, &Tuile { x: 0, y: 0, w: 6, h: 4, coeur: [0, 0, 6, 4] }, 1);
        assert!(matches!(o, Cow::Borrowed(_)));
    }

    #[test]
    fn boites_ramenees_a_l_ecran() {
        assert_eq!(vers_ecran((20.0, 40.0, 60.0, 20.0), 2, (100, -50)), b(110, -30, 30, 10));
        // Bords arrondis vers l'extérieur : la boîte couvre tout le mot.
        assert_eq!(vers_ecran((11.0, 21.0, 30.0, 9.0), 2, (0, 0)), b(5, 10, 16, 5));
        assert_eq!(vers_ecran((7.0, 3.0, 0.0, 0.0), 1, (1, 1)), b(8, 4, 1, 1));
    }

    #[test]
    fn assembler_une_tuile() {
        let t = tuiles(400, 300, 2600, 256);
        let lus = vec![(
            t[0],
            vec![
                ligne_brute(vec![brut("Valider", 20.0, 400.0, 70.0, 20.0)]),
                ligne_brute(vec![brut("Fichier", 20.0, 40.0, 60.0, 20.0), brut("Édition", 100.0, 40.0, 60.0, 20.0)]),
            ],
        )];
        let l = assembler(&lus, 2, (100, 50));
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].id.as_str(), l[0].texte.as_str()), ("t1", "Fichier Édition"));
        assert_eq!(l[0].mots[0].boite, b(110, 70, 30, 10));
        assert_eq!(l[0].mots[1].boite, b(150, 70, 30, 10));
        assert_eq!(l[0].boite, b(110, 70, 70, 10));
        assert_eq!((l[1].id.as_str(), l[1].texte.as_str()), ("t2", "Valider"));
        assert_eq!(l[1].boite, b(110, 250, 35, 10));
    }

    #[test]
    fn assembler_bandes_horizontales_sans_doublon() {
        let t = tuiles(400, 800, 600, 256);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].y, t[0].h, t[1].y, t[1].h), (0, 528, 272, 528));
        // « Au milieu » est dans le chevauchement (y 380-400) : lu par les deux bandes, gardé une fois.
        // « Plus bas » (y 450-470) aussi. « Coupé » : le bas de la bande 0 tranche une ligne (centre hors cœur).
        let lus = vec![
            (
                t[0],
                vec![
                    ligne_brute(vec![brut("Au", 10.0, 380.0, 20.0, 20.0), brut("milieu", 40.0, 380.0, 60.0, 20.0)]),
                    ligne_brute(vec![brut("Plus", 10.0, 450.0, 40.0, 20.0), brut("bas", 60.0, 450.0, 30.0, 20.0)]),
                    ligne_brute(vec![brut("Coupé", 10.0, 520.0, 50.0, 8.0)]),
                ],
            ),
            (
                t[1],
                vec![
                    ligne_brute(vec![brut("Au", 10.0, 108.0, 20.0, 20.0), brut("milieu", 40.0, 108.0, 60.0, 20.0)]),
                    ligne_brute(vec![brut("Plus", 10.0, 178.0, 40.0, 20.0), brut("bas", 60.0, 178.0, 30.0, 20.0)]),
                    ligne_brute(vec![brut("Coupé", 10.0, 248.0, 50.0, 20.0)]),
                ],
            ),
        ];
        let l = assembler(&lus, 1, (0, 0));
        let textes: Vec<&str> = l.iter().map(|x| x.texte.as_str()).collect();
        assert_eq!(textes, vec!["Au milieu", "Plus bas", "Coupé"]);
        assert_eq!(l[1].boite, b(10, 450, 80, 20));
        assert_eq!(l[2].boite, b(10, 520, 50, 20));
        assert_eq!(l.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["t1", "t2", "t3"]);
    }

    #[test]
    fn assembler_recoud_une_ligne_coupee_verticalement() {
        let t = tuiles(800, 100, 600, 256);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].coeur[2], t[1].coeur[0], t[1].x), (400, 400, 272));
        let lus = vec![
            (
                t[0],
                vec![
                    ligne_brute(vec![
                        brut("Fichier", 300.0, 10.0, 60.0, 20.0),
                        brut("Edition", 380.0, 10.0, 60.0, 20.0),
                        brut("Affich", 450.0, 10.0, 78.0, 20.0),
                    ]),
                    ligne_brute(vec![brut("Ailleurs", 20.0, 60.0, 80.0, 20.0)]),
                ],
            ),
            (
                t[1],
                vec![
                    ligne_brute(vec![
                        brut("chier", 0.0, 10.0, 88.0, 20.0),
                        brut("Edition", 108.0, 10.0, 60.0, 20.0),
                        brut("Affichage", 178.0, 10.0, 90.0, 20.0),
                    ]),
                    // Même rangée que « Ailleurs », mais loin : reste une ligne à part.
                    ligne_brute(vec![brut("Droite", 400.0, 60.0, 60.0, 20.0)]),
                ],
            ),
        ];
        let l = assembler(&lus, 1, (1000, 0));
        let textes: Vec<&str> = l.iter().map(|x| x.texte.as_str()).collect();
        assert_eq!(textes, vec!["Fichier Edition Affichage", "Ailleurs", "Droite"]);
        assert_eq!(l[0].boite, b(1300, 10, 240, 20));
        assert_eq!(l[0].mots.len(), 3);
        assert_eq!(l[2].boite, b(1672, 60, 60, 20));
    }

    #[test]
    fn chercher_reduit_aux_mots() {
        let lignes = vec![
            ligne("t1", 10, 0, "Tout valider maintenant"),
            ligne("t2", 50, 0, "Valider la commande"),
            ligne("t3", 90, 300, "VALIDER"),
            ligne("t4", 130, 0, "Commande validée"),
        ];
        let r = chercher_dans(&lignes, "valider");
        let ids: Vec<&str> = r.iter().map(|o| o.id.as_str()).collect();
        // Toute la ligne > début de ligne > ailleurs ; « validée » n'est pas « valider ».
        assert_eq!(ids, vec!["t3", "t2", "t1"]);
        assert_eq!(r[2].texte, "valider");
        // La boîte du seul mot « valider » de « Tout valider maintenant » (« Tout » : 40 px + 8).
        assert_eq!(r[2].boite, b(48, 10, 70, 16));
        assert_eq!(r[2].mots.len(), 1);
        // Motif de plusieurs mots : suite consécutive, boîte de ces mots seulement.
        let r = chercher_dans(&lignes, "la Commande");
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].id.as_str(), r[0].texte.as_str()), ("t2", "la commande"));
        assert_eq!(r[0].boite, b(78, 50, 108, 16));
        // Des mots présents mais pas consécutifs : rien.
        assert!(chercher_dans(&lignes, "tout maintenant").is_empty());
        assert!(chercher_dans(&lignes, "  ").is_empty());
        assert!(chercher_dans(&lignes, "absent").is_empty());
    }

    #[test]
    fn chercher_tolere_l_ocr() {
        let lignes = vec![
            ligne("t1", 10, 0, "Tierspayant intégral"),
            ligne("t2", 40, 0, "Enregis trer"),
            ligne("t3", 70, 0, "0K"),
            ligne("t4", 100, 0, "OK"),
            ligne("t5", 130, 0, "Total : 12,50 €"),
            ligne("t6", 160, 0, "Éléments À VOIR"),
            ligne("t7", 190, 0, "10"),
        ];
        assert_eq!(chercher_dans(&lignes, "Tiers payant")[0].texte, "Tierspayant");
        assert_eq!(chercher_dans(&lignes, "Enregistrer")[0].texte, "Enregis trer");
        // Le vrai « OK » avant le « 0K » corrigé.
        let ok: Vec<String> = chercher_dans(&lignes, "ok").into_iter().map(|o| o.id).collect();
        assert_eq!(ok, vec!["t4", "t3"]);
        // Montant : la virgule coupe les jetons, l'euro en est un.
        let r = chercher_dans(&lignes, "12,50 €");
        assert_eq!((r[0].id.as_str(), r[0].texte.as_str()), ("t5", "12,50 €"));
        assert_eq!(chercher_dans(&lignes, "elements a voir")[0].id, "t6");
        // Un nombre n'est jamais corrigé.
        assert!(chercher_dans(&lignes, "lo").is_empty());
    }

    #[test]
    fn chercher_un_petit_mot_saute() {
        // « Carte de Vitale » lu pour « Carte Vitale » : un petit mot sauté après le premier.
        let lignes = vec![ligne("t1", 0, 0, "Lire la Carte de Vitale")];
        let r = chercher_dans(&lignes, "carte vitale");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].texte, "Carte Vitale");
        // La boîte va du premier au dernier mot pris (« Lire » 40 px, « la » 20 px, 8 px entre les mots).
        assert_eq!(r[0].boite.x, 76);
        assert_eq!(r[0].boite.x + r[0].boite.w, 76 + 50 + 8 + 20 + 8 + 60);
    }

    /// Le test exigé sur Windows : une vraie capture de 100×100 px.
    #[cfg(windows)]
    #[test]
    fn capture_100_px() {
        let e = ecran_virtuel();
        assert!(!e.vide(), "écran virtuel vide : {e:?}");
        let c = capturer(Boite { x: e.x, y: e.y, w: 100, h: 100 }).expect("capture de 100×100");
        assert_eq!((c.largeur, c.hauteur), (100, 100));
        assert_eq!(c.boite, Boite { x: e.x, y: e.y, w: 100, h: 100 });
        assert_eq!(c.bgra.len(), 100 * 100 * 4);
        assert!(c.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // Une zone qui déborde est bornée à l'écran virtuel.
        let c = capturer(Boite { x: e.x - 50, y: e.y - 50, w: 100, h: 100 }).expect("capture bornée");
        assert_eq!((c.boite, c.bgra.len()), (Boite { x: e.x, y: e.y, w: 50, h: 50 }, 50 * 50 * 4));
    }
}

/// Essais de l'OCR sur Windows, sur du texte dessiné en mémoire par GDI (aucun écran nécessaire). Sans langue OCR
/// sur la machine, ils le disent et s'arrêtent sans échouer.
#[cfg(all(test, windows))]
mod essais_windows {
    use windows::core::w;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush, SelectObject, SetBkMode,
        SetTextColor, TextOutW, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
        DEFAULT_CHARSET, DIB_RGB_COLORS, FW_NORMAL, OUT_DEFAULT_PRECIS, TRANSPARENT,
    };

    use super::*;

    /// Une « capture » fabriquée : texte noir sur blanc (Arial, 40 px) aux positions données de l'image.
    fn texte_dessine(origine: (i32, i32), largeur: u32, hauteur: u32, textes: &[(i32, i32, &str)]) -> Capture {
        let n = largeur as usize * hauteur as usize * 4;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: largeur as i32,
                biHeight: -(hauteur as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; n];
        // SAFETY (essai) : chaque objet GDI créé ici est désélectionné puis détruit avant la sortie ; `bits` pointe
        // sur les n octets de la section DIB tant qu'elle vit, lus après GdiFlush.
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid(), "CreateCompatibleDC");
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("CreateDIBSection");
            assert!(!bits.is_null());
            let ancien_bitmap = SelectObject(dc, dib.into());
            std::ptr::write_bytes(bits.cast::<u8>(), 0xFF, n);
            let police = CreateFontW(
                -40,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Arial"),
            );
            assert!(!police.is_invalid(), "CreateFontW");
            let ancienne_police = SelectObject(dc, police.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0));
            for &(x, y, t) in textes {
                let u: Vec<u16> = t.encode_utf16().collect();
                assert!(TextOutW(dc, x, y, &u).as_bool(), "TextOutW");
            }
            let _ = GdiFlush();
            std::ptr::copy_nonoverlapping(bits.cast::<u8>(), bgra.as_mut_ptr(), n);
            let _ = SelectObject(dc, ancienne_police);
            let _ = DeleteObject(police.into());
            let _ = SelectObject(dc, ancien_bitmap);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
        }
        for p in bgra.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        Capture {
            boite: Boite { x: origine.0, y: origine.1, w: largeur as i32, h: hauteur as i32 },
            largeur,
            hauteur,
            bgra,
        }
    }

    fn ou_rien(r: Result<Vec<LigneLue>, String>) -> Option<Vec<LigneLue>> {
        match r {
            Ok(l) => Some(l),
            Err(e) if e.contains(SANS_LANGUE) => {
                eprintln!("OCR absent sur cette machine, essai arrêté : {e}");
                None
            }
            Err(e) => panic!("OCR : {e}"),
        }
    }

    // Mots choisis sans « l » ni « I » (identiques en Arial) : le moteur du runner est souvent anglais.
    #[test]
    fn ocr_lit_un_texte_dessine() {
        let c = texte_dessine((1000, 2000), 640, 200, &[(20, 30, "Bonjour tout un monde"), (20, 120, "Envoyer")]);
        let Some(lignes) = ou_rien(ocr(&c)) else { return };
        assert!(lignes.len() >= 2, "{lignes:?}");
        assert_eq!(lignes[0].id, "t1");
        let haut = lignes.iter().position(|l| normaliser(&l.texte).contains("bonjour"));
        let bas = lignes.iter().position(|l| normaliser(&l.texte).contains("envoyer"));
        assert!(haut.is_some() && bas.is_some() && haut < bas, "{lignes:?}");
        // Pixels écran : origine (1000, 2000) ajoutée, agrandissement ×2 (hauteur < 600) retiré.
        let v = chercher(&c, "Envoyer").expect("chercher");
        assert_eq!(v.len(), 1, "{lignes:?}");
        let b = v[0].boite;
        assert!((1010..=1040).contains(&b.x) && (2110..=2175).contains(&b.y), "{b:?}");
        assert!((60..=250).contains(&b.w) && (15..=60).contains(&b.h), "{b:?}");
    }

    #[test]
    fn ocr_en_bandes_recoud_les_lignes() {
        let c = texte_dessine((0, 0), 900, 200, &[(20, 60, "Bonjour tout un monde entier")]);
        // Dimension maximale imposée : trois bandes de 386 px de capture (×2 pour l'OCR), coutures dans la phrase.
        assert_eq!(tuiles(c.largeur, c.hauteur, 1000 / 2, CHEVAUCHEMENT / 2).len(), 3);
        let Some(lignes) = ou_rien(sys::lire(&c, Some(1000))) else { return };
        let r = chercher_dans(&lignes, "bonjour tout un monde entier");
        assert_eq!(r.len(), 1, "{lignes:?}");
        assert!(r[0].boite.x >= 15 && r[0].boite.x + r[0].boite.w <= 900, "{:?}", r[0].boite);
    }
}
