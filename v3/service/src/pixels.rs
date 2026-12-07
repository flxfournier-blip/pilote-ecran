//! Le secours à l'ancienne, intégré : quand aucune source ne décrit une fenêtre (ni arbre, ni
//! DevTools, ni annonce), on lit ses pixels. Capture X11 de la zone visible (en mémoire, jamais
//! écrite sur disque), OCR par tesseract (fra + eng), lignes regroupées. Les éléments obtenus ont
//! une identité ESTIMÉE : avant un clic, la zone est recapturée et relue, et le texte doit y être
//! encore. Jamais pour une fenêtre qui se redessine en continu (vidéo, jeu : l'utilisateur s'en moque).
//! L'image capturée sert aussi à l'œil (`qwen.rs`) et aux empreintes de pixels qui vérifient ses positions.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};

use crate::modele::{Element, Lu};

pub const CONFIANCE_MIN: f64 = 40.0;

/// Une image RVB en mémoire.
#[derive(Clone, Debug)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

pub fn disponible() -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("tesseract").is_file()))
        .unwrap_or(false)
}

/// Les pixels d'une zone de l'écran, bornée à l'écran ; rend l'image et l'origine réellement capturée.
fn capturer(
    display: Option<&str>,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> Result<(Image, i32, i32), String> {
    let (conn, ecran) = x11rb::connect(display).map_err(|e| format!("X11 : {e}"))?;
    let ecran_x = conn
        .setup()
        .roots
        .get(ecran)
        .ok_or("écran X11 introuvable")?;
    let racine = ecran_x.root;
    let (lx, ly) = (
        ecran_x.width_in_pixels as i32,
        ecran_x.height_in_pixels as i32,
    );
    let x0 = x.max(0);
    let y0 = y.max(0);
    let w = ((x + w as i32).min(lx) - x0).max(0) as u32;
    let h = ((y + h as i32).min(ly) - y0).max(0) as u32;
    if w < 8 || h < 8 {
        return Err("zone vide".into());
    }
    let img = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            racine,
            x0 as i16,
            y0 as i16,
            w as u16,
            h as u16,
            !0,
        )
        .map_err(|e| format!("GetImage : {e}"))?
        .reply()
        .map_err(|e| format!("GetImage : {e}"))?;
    let n = (w * h) as usize;
    let par_pixel = img.data.len().checked_div(n).unwrap_or(0);
    if par_pixel < 3 {
        return Err(format!(
            "format d'image inattendu ({par_pixel} octets par pixel)"
        ));
    }
    let mut rgb = Vec::with_capacity(n * 3);
    // ZPixmap 24/32 bits petit-boutiste : B, G, R, (X).
    for p in img.data.chunks_exact(par_pixel) {
        rgb.push(p[2]);
        rgb.push(p[1]);
        rgb.push(p[0]);
    }
    // Le cadre du pilote (module « poste ») n'est pas du contenu : retiré avant toute lecture (texte lu, Qwen).
    crate::poste::cadre::effacer(&mut rgb, w, h, x0, y0);
    Ok((Image { w, h, rgb }, x0, y0))
}

pub async fn capturer_async(
    display: Option<String>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<(Image, i32, i32), String> {
    let (w, h) = (w.max(0) as u32, h.max(0) as u32);
    tokio::task::spawn_blocking(move || capturer(display.as_deref(), x, y, w, h))
        .await
        .map_err(|e| e.to_string())?
}

fn ppm(img: &Image) -> Vec<u8> {
    let mut v = format!("P6\n{} {}\n255\n", img.w, img.h).into_bytes();
    v.extend_from_slice(&img.rgb);
    v
}

/// PNG (pour l'œil : l'API ne lit pas le PPM).
pub fn png(img: &Image) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.w, img.h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        w.write_image_data(&img.rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Réduction par moyenne de blocs à une largeur maximale (multiple de 28, ce que le modèle préfère).
pub fn redimensionner(img: &Image, max_l: u32) -> Image {
    if img.w <= max_l {
        return img.clone();
    }
    let nw = (max_l / 28) * 28;
    let nh = ((img.h as u64 * nw as u64 / img.w as u64) as u32 / 28).max(1) * 28;
    let mut rgb = Vec::with_capacity((nw * nh * 3) as usize);
    for j in 0..nh {
        let y1 = (j as u64 * img.h as u64 / nh as u64) as u32;
        let y2 = (((j + 1) as u64 * img.h as u64 / nh as u64) as u32)
            .max(y1 + 1)
            .min(img.h);
        for i in 0..nw {
            let x1 = (i as u64 * img.w as u64 / nw as u64) as u32;
            let x2 = (((i + 1) as u64 * img.w as u64 / nw as u64) as u32)
                .max(x1 + 1)
                .min(img.w);
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for y in y1..y2 {
                for x in x1..x2 {
                    let k = ((y * img.w + x) * 3) as usize;
                    r += img.rgb[k] as u64;
                    g += img.rgb[k + 1] as u64;
                    b += img.rgb[k + 2] as u64;
                    n += 1;
                }
            }
            rgb.push((r / n) as u8);
            rgb.push((g / n) as u8);
            rgb.push((b / n) as u8);
        }
    }
    Image { w: nw, h: nh, rgb }
}

/// Empreinte d'une boîte (coordonnées image) : 12×6 niveaux de gris, pour vérifier qu'un élément est toujours là.
pub fn vignette(img: &Image, x: i32, y: i32, w: i32, h: i32) -> Vec<u8> {
    let (cx, cy) = (12u32, 6u32);
    let x0 = x.clamp(0, img.w as i32 - 1) as u32;
    let y0 = y.clamp(0, img.h as i32 - 1) as u32;
    let x1 = (x + w).clamp(x0 as i32 + 1, img.w as i32) as u32;
    let y1 = (y + h).clamp(y0 as i32 + 1, img.h as i32) as u32;
    let mut v = Vec::with_capacity((cx * cy) as usize);
    for j in 0..cy {
        let ya = y0 + (y1 - y0) * j / cy;
        let yb = (y0 + (y1 - y0) * (j + 1) / cy).max(ya + 1);
        for i in 0..cx {
            let xa = x0 + (x1 - x0) * i / cx;
            let xb = (x0 + (x1 - x0) * (i + 1) / cx).max(xa + 1);
            let (mut s, mut n) = (0u64, 0u64);
            for yy in ya..yb {
                for xx in xa..xb {
                    let k = ((yy * img.w + xx) * 3) as usize;
                    s += (img.rgb[k] as u64 * 299
                        + img.rgb[k + 1] as u64 * 587
                        + img.rgb[k + 2] as u64 * 114)
                        / 1000;
                    n += 1;
                }
            }
            v.push((s / n.max(1)) as u8);
        }
    }
    v
}

/// Écart moyen entre deux empreintes (0 = identiques, 1 = opposées).
pub fn ecart(a: &[u8], b: &[u8]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 1.0;
    }
    a.iter()
        .zip(b)
        .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as f64)
        .sum::<f64>()
        / (a.len() as f64 * 255.0)
}

#[derive(Clone, Debug)]
pub struct Ligne {
    pub texte: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub confiance: f64,
}

/// tesseract sur une image en mémoire → mots (TSV) → lignes (coordonnées écran grâce à l'origine).
#[allow(clippy::type_complexity)] // accumulateur local (mots, boîte, confiance) par ligne lue
async fn ocr(img: &Image, ox: i32, oy: i32) -> Result<Vec<Ligne>, String> {
    let ppm = ppm(img);
    // Le même quota que les lectures de la vision (8 tesseract à la fois au plus), et un processus tué quand
    // l'appelant renonce (échéance d'une action, délai de 12 s) : jamais d'orphelin qui prend le processeur.
    let _jeton = tokio::time::timeout(Duration::from_secs(12), TESSERACT.acquire())
        .await
        .map_err(|_| "tesseract : file d'attente pleine pendant 12 s".to_string())?
        .map_err(|_| "tesseract : quota fermé".to_string())?;
    let mut enfant = commande_tesseract()
        .args(["stdin", "stdout", "-l", "fra+eng", "--psm", "11", "tsv"])
        .env("OMP_THREAD_LIMIT", "2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("tesseract : {e}"))?;
    let mut entree = enfant.stdin.take().ok_or("tesseract : pas d'entrée")?;
    let ecriture = tokio::spawn(async move {
        let _ = entree.write_all(&ppm).await;
        let _ = entree.shutdown().await;
    });
    let sortie = tokio::time::timeout(Duration::from_secs(12), enfant.wait_with_output()).await;
    let _ = ecriture.await;
    let sortie = match sortie {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(format!("tesseract : {e}")),
        Err(_) => return Err("tesseract : plus de 12 s, abandon".into()),
    };
    let tsv = String::from_utf8_lossy(&sortie.stdout);
    // Regroupement par (bloc, paragraphe, ligne) : la boîte englobante et la confiance moyenne.
    let mut lignes: BTreeMap<(u32, u32, u32), (Vec<String>, i32, i32, i32, i32, f64, u32)> =
        BTreeMap::new();
    for l in tsv.lines().skip(1) {
        let c: Vec<&str> = l.split('\t').collect();
        if c.len() < 12 || c[0] != "5" {
            continue;
        }
        let conf: f64 = c[10].parse().unwrap_or(-1.0);
        let mot = c[11].trim();
        if conf < CONFIANCE_MIN || mot.is_empty() || !mot.chars().any(|ch| ch.is_alphanumeric()) {
            continue;
        }
        let (b, p, li) = (
            c[2].parse().unwrap_or(0),
            c[3].parse().unwrap_or(0),
            c[4].parse().unwrap_or(0),
        );
        let (x, y, w, h): (i32, i32, i32, i32) = (
            c[6].parse().unwrap_or(0),
            c[7].parse().unwrap_or(0),
            c[8].parse().unwrap_or(0),
            c[9].parse().unwrap_or(0),
        );
        let e = lignes
            .entry((b, p, li))
            .or_insert((vec![], i32::MAX, i32::MAX, 0, 0, 0.0, 0));
        e.0.push(mot.to_string());
        let (x2, y2) = (x + w, y + h);
        e.1 = e.1.min(x);
        e.2 = e.2.min(y);
        e.3 = e.3.max(x2);
        e.4 = e.4.max(y2);
        e.5 += conf;
        e.6 += 1;
    }
    let mut out: Vec<Ligne> = lignes
        .into_values()
        .filter(|(mots, ..)| !mots.is_empty())
        .map(|(mots, x1, y1, x2, y2, conf, n)| Ligne {
            texte: mots.join(" "),
            x: ox + x1,
            y: oy + y1,
            w: x2 - x1,
            h: y2 - y1,
            confiance: conf / n as f64,
        })
        .collect();
    out.sort_by_key(|l| (l.y, l.x));
    Ok(out)
}

/// Lit une zone de l'écran en lignes de texte positionnées (coordonnées écran).
pub async fn lire_zone(
    display: Option<String>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<Vec<Ligne>, String> {
    let (img, ox, oy) = capturer_async(display, x, y, w, h).await?;
    ocr(&img, ox, oy).await
}

/// Même chose, en gardant l'image et son origine (pour l'œil et les empreintes).
pub async fn lire_zone_image(
    display: Option<String>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<(Vec<Ligne>, Image, (i32, i32)), String> {
    let (img, ox, oy) = capturer_async(display, x, y, w, h).await?;
    let lignes = ocr(&img, ox, oy).await?;
    Ok((lignes, img, (ox, oy)))
}

/// Les lignes lues deviennent des éléments à identité estimée (clé = position + texte).
pub fn en_elements(wid: u32, lignes: &[Ligne]) -> Vec<Lu> {
    lignes
        .iter()
        .map(|l| Lu {
            cle_source: format!("ocr|{wid}|{}|{}|{}|{}|{}", l.x, l.y, l.w, l.h, l.texte),
            role: "texte".into(),
            role_atspi: "ocr".into(),
            nom: l.texte.clone(),
            texte: None,
            valeur: Some(format!("{:.0} %", l.confiance)),
            etats: vec![],
            x: l.x,
            y: l.y,
            w: l.w,
            h: l.h,
            parent_cle: None,
            profondeur: 1,
            enfants: 0,
            source: Some("ocr".into()),
        })
        .collect()
}

/// Lettres et chiffres seuls, en minuscules, accents repliés (« Espèces » = « especes » = « ESPECES »).
pub fn normaliser(s: &str) -> String {
    replier(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Un élément connu par son nom mais sans position fiable (une icône du bureau, par exemple) : la
/// ligne lue dont le texte correspond lui donne sa position. Rend le nombre d'éléments repositionnés.
pub fn positionner(elements: &mut [Lu], lignes: &[Ligne], mal: &[usize]) -> usize {
    let mut n = 0;
    for &i in mal {
        let nom = normaliser(&elements[i].nom);
        if nom.len() < 3 {
            continue;
        }
        let mut meilleur: Option<(usize, &Ligne)> = None;
        for l in lignes {
            let t = normaliser(&l.texte);
            let ok =
                t.contains(&nom) || (t.len() >= 6 && nom.contains(&t) && t.len() * 3 >= nom.len());
            if ok {
                let ecart = t.len().abs_diff(nom.len());
                if meilleur.map(|m| ecart < m.0).unwrap_or(true) {
                    meilleur = Some((ecart, l));
                }
            }
        }
        if let Some((_, l)) = meilleur {
            let e = &mut elements[i];
            e.x = l.x;
            e.y = l.y;
            e.w = l.w;
            e.h = l.h;
            e.source = Some("atspi+ocr".into());
            n += 1;
        }
    }
    n
}

/// Position jugée non fiable : nulle, ou couvrant presque toute la fenêtre pour un simple texte ou contrôle.
pub fn mal_positionne(l: &Lu, zone: (i32, i32, i32, i32)) -> bool {
    let (_, _, zl, zh) = zone;
    if l.w <= 0 || l.h <= 0 {
        return true;
    }
    let aire = l.w as i64 * l.h as i64;
    let aire_zone = zl as i64 * zh as i64;
    aire_zone > 0
        && aire * 10 >= aire_zone * 6
        && matches!(
            l.role.as_str(),
            "texte" | "titre" | "lien" | "bouton" | "élément" | "image" | "icône"
        )
}

/// Avant un clic sur une ligne lue : on recapture une bande autour d'elle et le texte doit y être encore.
pub async fn verifier(display: Option<String>, e: &Element) -> Option<bool> {
    let marge = 24;
    let lignes = lire_zone(
        display,
        e.x - marge,
        e.y - marge,
        e.w + 2 * marge,
        e.h + 2 * marge,
    )
    .await
    .ok()?;
    let attendu = normaliser(&e.nom);
    if attendu.len() < 2 {
        return Some(false);
    }
    let (cx, cy) = (e.x + e.w / 2, e.y + e.h / 2);
    Some(lignes.iter().any(|l| {
        let t = normaliser(&l.texte);
        (t.contains(&attendu) || attendu.contains(&t) && t.len() * 2 >= attendu.len())
            && cx >= l.x - 8
            && cx <= l.x + l.w + 8
            && cy >= l.y - 8
            && cy <= l.y + l.h + 8
    }))
}

/// Avant un clic sur un élément vu par l'œil : la boîte est recapturée et doit ressembler à son empreinte.
pub async fn verifier_empreinte(
    display: Option<String>,
    e: &Element,
    empreinte: &[u8],
) -> Option<bool> {
    let (img, ox, oy) = capturer_async(display, e.x, e.y, e.w, e.h).await.ok()?;
    let v = vignette(&img, e.x - ox, e.y - oy, e.w, e.h);
    Some(ecart(&v, empreinte) <= 0.08)
}

// =================================================================================================================
// ecran v3 — module vision (11/11/2026) : capture d'une fenêtre, lecture du texte en deux seuillages, fusion,
// lignes, recherche d'un motif, zoom, et la capture montrée à l'agent (`ecran.png` + `ecran.json`).
//
// Méthode reprise de l'ancien `perception.py` (ancienne version, à la racine du dépôt) : capture PLEINE résolution
// agrandie ×2 (le texte d'interface fait ~10 px ; réduit, tesseract ne lit presque rien, cartes/04 L074), lectures
// fusionnées — seuillage global « sombre sur clair » (thème sombre inversé) et seuillage adaptatif local (le seul
// qui lit le gris peu contrasté, L075) —, mots regroupés en lignes, motif cherché comme une suite de mots CONSÉCUTIFS
// d'une ligne. Ajouts mesurés au banc (11/11) : le seuillage global aussi en bloc (`--psm 6`), le seuillage
// adaptatif dans les deux polarités (texte clair sur fond sombre dans une fenêtre claire). Le texte lu est une
// DONNÉE NON FIABLE : il est comparé, cité entre « », jamais suivi.

/// Confiance minimale d'un mot pour la recherche (tesseract, 0 à 100).
pub const CONF_RECHERCHE: f64 = 50.0;
/// Plus grand côté d'une image livrée à l'agent : strictement moins de 2 000 px (cartes/04, L077).
pub const IMAGE_MAX: u32 = 1920;

/// Une capture datée de rien d'autre que son origine : l'image, son coin haut-gauche à l'écran, sa nature.
#[derive(Clone, Debug)]
pub struct Capture {
    pub img: Image,
    pub ox: i32,
    pub oy: i32,
    /// « écran » : les pixels affichés à cet endroit ; « fenêtre recouverte (composite) » : l'image propre d'une
    /// fenêtre que d'autres recouvrent (pixmap gardé par le compositeur).
    pub mode: &'static str,
    /// La fenêtre SEULE que montre cette capture (une fenêtre visée par la vision : rien d'autre dans l'image) ;
    /// `None` : une zone ou l'écran entier (d'autres fenêtres peuvent y paraître). Écrit dans `ecran.json` : la
    /// notification à l'utilisateur ne joint que la capture d'une seule fenêtre d'agent (relecture du 12/11).
    pub fenetre: Option<u32>,
}

/// Format des pixels d'une réponse GetImage.
struct FormatX {
    octets: usize,
    bourrage: usize,
    masques: (u32, u32, u32),
    poids_faible: bool,
}

fn format_x(
    setup: &x11rb::protocol::xproto::Setup,
    profondeur: u8,
    visuel: u32,
) -> Result<FormatX, String> {
    let f = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == profondeur)
        .ok_or_else(|| format!("profondeur {profondeur} inconnue du serveur X"))?;
    let octets = (f.bits_per_pixel as usize) / 8;
    if !(octets == 3 || octets == 4) {
        return Err(format!(
            "{} bits par pixel : format non géré",
            f.bits_per_pixel
        ));
    }
    let mut masques = (0xff_0000, 0xff00, 0xff);
    for r in &setup.roots {
        for d in &r.allowed_depths {
            if let Some(v) = d.visuals.iter().find(|v| v.visual_id == visuel) {
                masques = (v.red_mask, v.green_mask, v.blue_mask);
            }
        }
    }
    Ok(FormatX {
        octets,
        bourrage: (f.scanline_pad as usize).max(8),
        masques,
        poids_faible: setup.image_byte_order == x11rb::protocol::xproto::ImageOrder::LSB_FIRST,
    })
}

/// Le canal d'un masque 8 bits (0xff0000 → décalage 16) ; `None` pour un masque d'une autre largeur.
fn decalage(masque: u32) -> Option<u32> {
    if masque == 0 {
        return None;
    }
    let d = masque.trailing_zeros();
    (masque >> d == 0xff).then_some(d)
}

/// Pixels ZPixmap → RVB, en tenant compte du bourrage de ligne et des masques du visuel.
fn vers_rgb(data: &[u8], w: u32, h: u32, f: &FormatX) -> Result<Vec<u8>, String> {
    let (dr, dg, db) = match (
        decalage(f.masques.0),
        decalage(f.masques.1),
        decalage(f.masques.2),
    ) {
        (Some(r), Some(g), Some(b)) => (r, g, b),
        _ => return Err(format!("masques de couleur non gérés ({:x?})", f.masques)),
    };
    let (w, h) = (w as usize, h as usize);
    let bits = w * f.octets * 8;
    let pas = bits.div_ceil(f.bourrage) * f.bourrage / 8;
    if h == 0 || w == 0 || data.len() < pas * (h - 1) + w * f.octets {
        return Err(format!(
            "image tronquée ({} octets pour {w}×{h})",
            data.len()
        ));
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let ligne = &data[y * pas..y * pas + w * f.octets];
        for p in ligne.chunks_exact(f.octets) {
            let mut v: u32 = 0;
            if f.poids_faible {
                for (i, o) in p.iter().enumerate() {
                    v |= (*o as u32) << (8 * i);
                }
            } else {
                for o in p {
                    v = (v << 8) | *o as u32;
                }
            }
            rgb.push((v >> dr) as u8);
            rgb.push((v >> dg) as u8);
            rgb.push((v >> db) as u8);
        }
    }
    Ok(rgb)
}

/// Le contenu PROPRE d'une fenêtre, même recouverte : le pixmap que le compositeur garde à son cadre (extension
/// Composite, `NameWindowPixmap` sur l'ancêtre de la fenêtre qui est un enfant de la racine). `boite` = la partie à
/// lire, en pixels ÉCRAN. Mesuré au banc (11/11/2026, mutter X11) : juste quand une autre fenêtre la recouvre, alors
/// qu'un GetImage sur la fenêtre elle-même rend ce qui est affiché PAR-DESSUS (les pixels de l'autre fenêtre).
/// Une fenêtre non affichée (réduite) n'a pas de pixmap : erreur.
fn capturer_composite(
    display: Option<&str>,
    wid: u32,
    boite: (i32, i32, u32, u32),
) -> Result<Image, String> {
    use x11rb::protocol::composite::ConnectionExt as _;
    let (conn, ecran) = x11rb::connect(display).map_err(|e| format!("X11 : {e}"))?;
    let racine = conn
        .setup()
        .roots
        .get(ecran)
        .ok_or("écran X11 introuvable")?
        .root;
    conn.composite_query_version(0, 4)
        .map_err(|e| format!("Composite : {e}"))?
        .reply()
        .map_err(|e| format!("Composite absent : {e}"))?;
    // Le cadre : l'ancêtre de la fenêtre qui est un enfant direct de la racine (borné : 32 niveaux).
    let mut cadre = wid;
    for _ in 0..32 {
        let arbre = conn
            .query_tree(cadre)
            .map_err(|e| format!("QueryTree : {e}"))?
            .reply()
            .map_err(|e| format!("QueryTree : {e}"))?;
        if arbre.parent == racine || arbre.parent == x11rb::NONE {
            break;
        }
        cadre = arbre.parent;
    }
    let origine = conn
        .translate_coordinates(cadre, racine, 0, 0)
        .map_err(|e| format!("TranslateCoordinates : {e}"))?
        .reply()
        .map_err(|e| format!("TranslateCoordinates : {e}"))?;
    let geo = conn
        .get_geometry(cadre)
        .map_err(|e| format!("GetGeometry : {e}"))?
        .reply()
        .map_err(|e| format!("GetGeometry : {e}"))?;
    let (dx, dy) = (
        boite.0 - origine.dst_x as i32,
        boite.1 - origine.dst_y as i32,
    );
    let (w, h) = (boite.2, boite.3);
    if dx < 0 || dy < 0 || dx + w as i32 > geo.width as i32 || dy + h as i32 > geo.height as i32 {
        return Err("la zone sort du cadre de la fenêtre".into());
    }
    let pixmap = conn.generate_id().map_err(|e| format!("X11 : {e}"))?;
    conn.composite_name_window_pixmap(cadre, pixmap)
        .map_err(|e| format!("NameWindowPixmap : {e}"))?
        .check()
        .map_err(|e| format!("fenêtre sans image propre (non affichée ?) : {e}"))?;
    let lu = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            i16::try_from(dx).map_err(|_| "coordonnée hors bornes")?,
            i16::try_from(dy).map_err(|_| "coordonnée hors bornes")?,
            u16::try_from(w).map_err(|_| "largeur hors bornes")?,
            u16::try_from(h).map_err(|_| "hauteur hors bornes")?,
            !0,
        )
        .map_err(|e| format!("GetImage : {e}"))
        .and_then(|c| c.reply().map_err(|e| format!("GetImage : {e}")));
    let _ = conn.free_pixmap(pixmap);
    let _ = conn.flush();
    let rep = lu?;
    let f = format_x(conn.setup(), rep.depth, rep.visual)?;
    let rgb = vers_rgb(&rep.data, w, h, &f)?;
    Ok(Image { w, h, rgb })
}

/// Preuve qu'une capture est utilisable : la bonne taille, et pas noire (une fenêtre non dessinée, un rendu GL que
/// GetImage ne voit pas, rendent du noir : on ne lit jamais une image vide comme si elle disait « rien »).
pub fn verifier_image(img: &Image, w: u32, h: u32) -> Result<(), String> {
    if img.w != w || img.h != h || img.rgb.len() != (w as usize) * (h as usize) * 3 {
        return Err(format!("capture de {}×{} au lieu de {w}×{h}", img.w, img.h));
    }
    let clair = img
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .any(|p| (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000 >= 16);
    if !clair {
        return Err("capture noire".into());
    }
    Ok(())
}

/// Capture d'une fenêtre. Rien ne la recouvre : les pixels affichés à sa place (ce que verra un clic). Recouverte :
/// son image propre par Composite ([`capturer_composite`]) ; si elle est illisible, erreur — jamais les pixels de
/// la fenêtre du dessus attribués à celle-ci. `boite` = la partie visible, en pixels écran, déjà bornée à l'écran.
/// Capture vérifiée (bonne taille, pas noire), bornée par `echeance`.
pub async fn capturer_fenetre(
    display: Option<String>,
    wid: u32,
    boite: (i32, i32, i32, i32),
    recouverte: bool,
    echeance: tokio::time::Instant,
) -> Result<Capture, String> {
    let (bx, by, bw, bh) = boite;
    if bw < 8 || bh < 8 {
        return Err("fenêtre hors écran ou trop petite".into());
    }
    if !recouverte {
        return capturer_ecran(display, boite, echeance).await;
    }
    let (w, h) = (bw as u32, bh as u32);
    let propre = tokio::time::timeout_at(
        echeance,
        tokio::task::spawn_blocking(move || {
            capturer_composite(display.as_deref(), wid, (bx, by, w, h))
        }),
    )
    .await
    .map_err(|_| "capture : pas de réponse du serveur X avant l'échéance".to_string())?
    .map_err(|e| format!("capture : {e}"))?;
    let img = propre
        .map_err(|e| format!("fenêtre recouverte, et son image propre est illisible ({e})"))?;
    verifier_image(&img, w, h)
        .map_err(|e| format!("fenêtre recouverte, et son image propre est inutilisable ({e})"))?;
    Ok(Capture {
        img,
        ox: bx,
        oy: by,
        mode: "fenêtre recouverte (composite)",
        fenetre: None,
    })
}

/// Les pixels affichés dans une zone de l'écran (bornée à l'écran), vérifiés, bornés par `echeance`.
pub async fn capturer_ecran(
    display: Option<String>,
    zone: (i32, i32, i32, i32),
    echeance: tokio::time::Instant,
) -> Result<Capture, String> {
    let (x, y, w, h) = zone;
    let r = tokio::time::timeout_at(
        echeance,
        tokio::task::spawn_blocking(move || {
            capturer(display.as_deref(), x, y, w.max(0) as u32, h.max(0) as u32)
        }),
    )
    .await
    .map_err(|_| "capture : pas de réponse du serveur X avant l'échéance".to_string())?
    .map_err(|e| format!("capture : {e}"))??;
    let (img, ox, oy) = r;
    let (iw, ih) = (img.w, img.h);
    verifier_image(&img, iw, ih)?;
    Ok(Capture {
        img,
        ox,
        oy,
        mode: "écran",
        fenetre: None,
    })
}

/// Un morceau d'image (coordonnées IMAGE), borné à l'image.
pub fn rogner(img: &Image, x: i32, y: i32, w: i32, h: i32) -> Image {
    let x0 = x.clamp(0, img.w as i32) as u32;
    let y0 = y.clamp(0, img.h as i32) as u32;
    let x1 = (x + w).clamp(x0 as i32, img.w as i32) as u32;
    let y1 = (y + h).clamp(y0 as i32, img.h as i32) as u32;
    let (nw, nh) = (x1 - x0, y1 - y0);
    let mut rgb = Vec::with_capacity((nw * nh * 3) as usize);
    for yy in y0..y1 {
        let d = ((yy * img.w + x0) * 3) as usize;
        rgb.extend_from_slice(&img.rgb[d..d + (nw * 3) as usize]);
    }
    Image { w: nw, h: nh, rgb }
}

/// Une image en niveaux de gris.
#[derive(Clone, Debug, PartialEq)]
pub struct Gris {
    pub w: u32,
    pub h: u32,
    pub v: Vec<u8>,
}

pub fn gris(img: &Image) -> Gris {
    Gris {
        w: img.w,
        h: img.h,
        v: img
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8)
            .collect(),
    }
}

/// Texte SOMBRE sur fond CLAIR (ce que tesseract lit le mieux) : une interface en thème sombre est inversée.
pub fn sombre_sur_clair(mut g: Gris) -> Gris {
    let n = g.v.len().max(1) as u64;
    let moyenne = g.v.iter().map(|v| *v as u64).sum::<u64>() / n;
    if moyenne < 128 {
        for v in g.v.iter_mut() {
            *v = 255 - *v;
        }
    }
    g
}

/// Seuillage LOCAL, rendu toujours en texte NOIR sur fond BLANC : un pixel est noir s'il s'écarte de la moyenne de
/// son voisinage (`fenetre` px de côté) de plus de `c`, vers le sombre (`texte_clair` faux : texte sombre sur fond
/// clair) ou vers le clair (`texte_clair` vrai : texte clair sur fond sombre, une bande sombre dans une fenêtre
/// claire). Le gris peu contrasté disparaît au seuillage global, pas ici (cartes/04 L075). Moyenne par image
/// intégrale (l'ancien outil prenait une moyenne gaussienne, cv2 ; l'effet recherché est le même).
pub fn seuil_adaptatif(g: &Gris, fenetre: u32, c: i32, texte_clair: bool) -> Gris {
    let (w, h) = (g.w as usize, g.h as usize);
    // Image intégrale en 32 bits, calculée modulo 2^32 : la somme d'un voisinage (31×31 pixels à 255 au plus) est
    // petite, donc exacte même quand les cumuls débordent. Moitié moins de mémoire qu'en 64 bits (15 Mo au lieu de
    // 30 pour l'écran du poste).
    let mut integrale = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut ligne = 0u32;
        for x in 0..w {
            ligne = ligne.wrapping_add(g.v[y * w + x] as u32);
            integrale[(y + 1) * (w + 1) + x + 1] = integrale[y * (w + 1) + x + 1].wrapping_add(ligne);
        }
    }
    let r = (fenetre / 2) as usize;
    let mut v = Vec::with_capacity(w * h);
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s = integrale[y1 * (w + 1) + x1]
                .wrapping_add(integrale[y0 * (w + 1) + x0])
                .wrapping_sub(integrale[y0 * (w + 1) + x1])
                .wrapping_sub(integrale[y1 * (w + 1) + x0]) as u64;
            let n = ((x1 - x0) * (y1 - y0)) as u64;
            let moyenne = (s / n.max(1)) as i32;
            let p = g.v[y * w + x] as i32;
            let texte = if texte_clair {
                p > moyenne + c
            } else {
                p < moyenne - c
            };
            v.push(if texte { 0 } else { 255 });
        }
    }
    Gris { w: g.w, h: g.h, v }
}

/// Le noyau de Catmull-Rom (spline cubique B = 0, C = 0,5), celui de `image::imageops::FilterType::CatmullRom`.
fn catmull_rom(x: f32) -> f32 {
    let a = x.abs();
    let k = if a < 1.0 {
        9.0 * a.powi(3) - 15.0 * a.powi(2) + 6.0
    } else if a < 2.0 {
        -3.0 * a.powi(3) + 15.0 * a.powi(2) - 24.0 * a + 12.0
    } else {
        0.0
    };
    k / 6.0
}

/// Les prises d'un agrandissement Catmull-Rom de `n` à `n_sortie` points : pour chaque point de sortie, le premier
/// point d'entrée, le nombre de points pris (6 au plus) et leurs poids, normalisés — le calcul de
/// `image::imageops::resize` (centre du point de sortie ramené dans l'entrée, support de 2 points).
fn prises(n: usize, n_sortie: usize) -> Vec<(usize, usize, [f32; 6])> {
    let ratio = n as f32 / n_sortie as f32;
    let etendue = if ratio < 1.0 { 1.0 } else { ratio };
    let support = 2.0 * etendue;
    (0..n_sortie)
        .map(|o| {
            let centre = (o as f32 + 0.5) * ratio;
            let gauche = ((centre - support).floor() as i64).clamp(0, n as i64 - 1);
            let droite = ((centre + support).ceil() as i64).clamp(gauche + 1, n as i64);
            let nombre = ((droite - gauche) as usize).min(6);
            let mut poids = [0f32; 6];
            let mut somme = 0.0;
            for (k, p) in poids.iter_mut().enumerate().take(nombre) {
                *p = catmull_rom(((gauche as usize + k) as f32 - (centre - 0.5)) / etendue);
                somme += *p;
            }
            if somme != 0.0 {
                poids.iter_mut().for_each(|p| *p /= somme);
            }
            (gauche as usize, nombre, poids)
        })
        .collect()
}

/// Agrandissement ×k (bicubique, Catmull-Rom) : le texte d'interface fait ~10 px, tesseract le lit mieux à 20-30 px.
///
/// Même résultat que `image::imageops::resize(…, CatmullRom)` (à l'arrondi flottant près), sans son image
/// intermédiaire en quatre canaux flottants : pour un écran de 2 560×1 440 agrandi ×2, elle pesait 118 Mo par appel
/// (mesuré le 12/11/2026 : pic de 357 Mo pour une lecture plein écran, et la mémoire n'était pas rendue — le « défaut
/// de mémoire » de l'essai réel). Ici : une ligne flottante de travail, et l'image de sortie.
pub fn agrandir(g: &Gris, k: u32) -> Gris {
    if k <= 1 || g.w == 0 || g.h == 0 || g.v.len() != (g.w as usize) * (g.h as usize) {
        return g.clone();
    }
    let (w, h) = (g.w as usize, g.h as usize);
    let (ow, oh) = (w * k as usize, h * k as usize);
    let (prises_x, prises_y) = (prises(w, ow), prises(h, oh));
    let mut v = vec![0u8; ow * oh];
    let mut ligne = vec![0f32; w];
    for (oy, (haut, nombre, poids)) in prises_y.iter().enumerate() {
        // Passe verticale : la ligne de sortie, encore à la largeur d'entrée, en flottants.
        ligne.fill(0.0);
        for (j, p) in poids.iter().enumerate().take(*nombre) {
            let source = &g.v[(haut + j) * w..(haut + j + 1) * w];
            for (acc, s) in ligne.iter_mut().zip(source) {
                *acc += *s as f32 * p;
            }
        }
        // Passe horizontale, arrondie et bornée à l'octet.
        let sortie = &mut v[oy * ow..(oy + 1) * ow];
        for (pixel, (gauche, nombre, poids)) in sortie.iter_mut().zip(&prises_x) {
            let mut t = 0f32;
            for (i, p) in poids.iter().enumerate().take(*nombre) {
                t += ligne[gauche + i] * p;
            }
            *pixel = t.clamp(0.0, 255.0).round() as u8;
        }
    }
    Gris {
        w: ow as u32,
        h: oh as u32,
        v,
    }
}

/// Agrandissement d'une image couleur (pour montrer un détail à Qwen).
pub fn agrandir_rgb(img: &Image, k: u32) -> Image {
    if k <= 1 || img.w == 0 || img.h == 0 {
        return img.clone();
    }
    match image::RgbImage::from_raw(img.w, img.h, img.rgb.clone()) {
        Some(src) => {
            let grand = image::imageops::resize(
                &src,
                img.w * k,
                img.h * k,
                image::imageops::FilterType::CatmullRom,
            );
            Image {
                w: grand.width(),
                h: grand.height(),
                rgb: grand.into_raw(),
            }
        }
        None => img.clone(),
    }
}

/// Réduction à `max` px au plus grand côté (rend l'échelle appliquée, 1 si rien à réduire).
pub fn reduire(img: &Image, max: u32) -> (Image, f64) {
    let grand = img.w.max(img.h);
    if grand <= max || grand == 0 {
        return (img.clone(), 1.0);
    }
    let echelle = max as f64 / grand as f64;
    let (nw, nh) = (
        ((img.w as f64 * echelle).round() as u32).max(1),
        ((img.h as f64 * echelle).round() as u32).max(1),
    );
    match image::RgbImage::from_raw(img.w, img.h, img.rgb.clone()) {
        Some(src) => {
            let petit =
                image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle);
            (
                Image {
                    w: petit.width(),
                    h: petit.height(),
                    rgb: petit.into_raw(),
                },
                echelle,
            )
        }
        None => (img.clone(), 1.0),
    }
}

/// Un mot lu, boîte en pixels ÉCRAN.
#[derive(Clone, Debug, PartialEq)]
pub struct Mot {
    pub texte: String,
    pub conf: f64,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Mot {
    pub fn centre(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// La sortie TSV de tesseract → les mots (niveau 5) d'au moins `conf_min`, ramenés de l'image agrandie (`facteur`)
/// à l'écran (`origine`). Les lignes mal formées sont ignorées (jamais de panique sur une sortie inattendue).
#[cfg_attr(not(test), allow(dead_code))] // forme d'origine, gardée pour les tests du module vision
pub fn analyser_tsv(tsv: &str, facteur: f64, origine: (i32, i32), conf_min: f64) -> Vec<Mot> {
    analyser_tsv_regles(tsv, facteur, origine, conf_min, false)
}

/// Comme [`analyser_tsv`] ; `symboles` garde aussi les mots sans lettre ni chiffre (« = », « × » d'une
/// calculatrice : la passe globale de l'ancien `perception.ocr` les gardait pour `voir` et `texte`).
pub fn analyser_tsv_regles(
    tsv: &str,
    facteur: f64,
    origine: (i32, i32),
    conf_min: f64,
    symboles: bool,
) -> Vec<Mot> {
    let f = if facteur > 0.0 { facteur } else { 1.0 };
    let mut mots = vec![];
    for l in tsv.lines() {
        let c: Vec<&str> = l.split('\t').collect();
        if c.len() < 12 || c[0] != "5" {
            continue;
        }
        let Ok(conf) = c[10].trim().parse::<f64>() else {
            continue;
        };
        let texte = c[11..].join(" ").trim().to_string();
        if conf < conf_min
            || texte.is_empty()
            || !(symboles || texte.chars().any(|ch| ch.is_alphanumeric()))
        {
            continue;
        }
        let n = |s: &str| s.trim().parse::<f64>().ok();
        let (Some(x), Some(y), Some(w), Some(h)) = (n(c[6]), n(c[7]), n(c[8]), n(c[9])) else {
            continue;
        };
        mots.push(Mot {
            texte,
            conf,
            x: origine.0 + (x / f).round() as i32,
            y: origine.1 + (y / f).round() as i32,
            w: ((w / f).round() as i32).max(1),
            h: ((h / f).round() as i32).max(1),
        });
    }
    mots
}

/// Au plus 2 tesseract à la fois pour tout le service (un zoom sur 4 tuiles en lancerait 16). Relecture du 12/11 :
/// il en permettait 8, et une lecture plein écran (4 passes sur 5120×2880) en lançait 4 de 160 à 190 Mo chacun —
/// près d'1 Go dans le groupe de contrôle de l'unité, plafonnée à 300 Mo : le noyau tuait, systemd arrêtait TOUT
/// (cadre et vigie compris). Les passes d'une lecture se suivent donc deux par deux.
pub const TESSERACT_SIMULTANES: usize = 2;
static TESSERACT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(TESSERACT_SIMULTANES);

/// `tesseract`, lancé pour mourir LE PREMIER si la mémoire manque : `oom_score_adj` = 1000 (le plus haut), posé
/// dans l'enfant avant `exec`. Sous un plafond (unité systemd), le noyau tue alors l'OCR — qui échoue proprement,
/// « texte lu : rien » — et jamais le service, son cadre ni sa vigie.
pub fn commande_tesseract() -> tokio::process::Command {
    tokio_commande_oom("tesseract")
}

fn tokio_commande_oom(programme: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(programme);
    // SAFETY : la fermeture ne fait que des appels système sûrs après `fork` (open, write, close sur un chemin
    // constant), sans allocation ni verrou ; une erreur est ignorée (l'OCR part quand même).
    unsafe {
        c.pre_exec(|| {
            let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd >= 0 {
                let _ = libc::write(fd, b"1000".as_ptr().cast(), 4);
                libc::close(fd);
            }
            Ok(())
        });
    }
    c
}

/// tesseract en SOUS-PROCESSUS (fra+eng, sortie TSV, `psm` 11 texte épars ou 6 bloc), borné par `echeance`, tué
/// s'il la dépasse (le processus meurt avec le futur : `kill_on_drop`).
async fn tesseract_tsv(
    image: std::sync::Arc<Gris>,
    psm: u8,
    echeance: tokio::time::Instant,
) -> Result<String, String> {
    let _jeton = tokio::time::timeout_at(echeance, TESSERACT.acquire())
        .await
        .map_err(|_| "tesseract : file d'attente jusqu'à l'échéance".to_string())?
        .map_err(|_| "tesseract : file fermée".to_string())?;
    let psm = psm.to_string();
    let mut enfant = commande_tesseract()
        .args([
            "stdin",
            "stdout",
            "-l",
            "fra+eng",
            "--psm",
            psm.as_str(),
            "tsv",
        ])
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("tesseract : {e}"))?;
    let mut entree = enfant.stdin.take().ok_or("tesseract : pas d'entrée")?;
    // L'image part en PGM : l'en-tête, puis les pixels tels qu'ils sont en mémoire (aucune copie de l'image).
    let ecriture = tokio::spawn(async move {
        let entete = format!("P5\n{} {}\n255\n", image.w, image.h);
        if entree.write_all(entete.as_bytes()).await.is_ok() {
            let _ = entree.write_all(&image.v).await;
        }
        let _ = entree.shutdown().await;
    });
    let sortie = tokio::time::timeout_at(echeance, enfant.wait_with_output()).await;
    ecriture.abort();
    match sortie {
        Ok(Ok(s)) if s.status.success() => Ok(String::from_utf8_lossy(&s.stdout).into_owned()),
        Ok(Ok(s)) => Err(format!("tesseract : sortie {}", s.status)),
        Ok(Err(e)) => Err(format!("tesseract : {e}")),
        Err(_) => Err("tesseract : échéance atteinte, abandon".into()),
    }
}

fn recouvre(a: &Mot, b: &Mot, taux: f64) -> bool {
    let ix = ((a.x + a.w).min(b.x + b.w) - a.x.max(b.x)).max(0) as i64;
    let iy = ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)).max(0) as i64;
    let petite = ((a.w as i64) * (a.h as i64)).min((b.w as i64) * (b.h as i64));
    petite > 0 && (ix * iy) as f64 >= taux * petite as f64
}

/// Même mot lu par deux passes : boîtes qui se recouvrent, ou centre de l'un dans la boîte de l'autre.
fn meme_mot(a: &Mot, b: &Mot) -> bool {
    let (cx, cy) = a.centre();
    recouvre(a, b, 0.3)
        || (cx >= b.x - 2 && cx <= b.x + b.w + 2 && cy >= b.y - 2 && cy <= b.y + b.h + 2)
}

/// Fusion de la passe globale (`base`) et de la passe adaptative (`autre`) : un mot vu par la seconde seulement est
/// ajouté, s'il contient une lettre ou un chiffre (le seuillage local fait ressortir les BORDS des boutons, lus
/// « | », « — », qui recolleraient tous les boutons d'une barre en une fausse ligne).
pub fn fusionner(mut base: Vec<Mot>, autre: Vec<Mot>) -> Vec<Mot> {
    let ajouts: Vec<Mot> = autre
        .into_iter()
        .filter(|m| m.texte.chars().any(|c| c.is_alphanumeric()))
        .filter(|m| !base.iter().any(|n| meme_mot(m, n)))
        .collect();
    base.extend(ajouts);
    base
}

/// Les lectures d'une image : quelles passes tesseract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Passes {
    /// Seuillage global en bloc (`--psm 6`) en plus du texte épars : lit un « OK » de bouton que `--psm 11` rate
    /// (mesuré au banc : « _w » 29 % en épars, « OK » 95 % en bloc, sur la même tuile).
    pub bloc: bool,
    /// Les deux seuillages adaptatifs (texte sombre sur clair, texte clair sur sombre).
    pub adaptatives: bool,
}

/// Toutes les passes (4 processus en parallèle) : première lecture d'une fenêtre comme lecture d'un morceau zoomé.
/// Mesuré au banc (fenêtre Tk 960×660 ×2) : en épars seul, un « OK » sur deux est lu, et pas le gris sur sombre ;
/// avec le bloc, les deux « OK » à 95 %, en 0,2 s de plus au plus (les passes tournent ensemble).
pub const TOUTES: Passes = Passes {
    bloc: true,
    adaptatives: true,
};

/// Les réglages d'une lecture (module image : `voir`, `texte`, `lire --zone` de l'ancien outil).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reglages {
    /// Mode de page de tesseract pour la passe de base et les adaptatives : 11 (texte épars) ou 6 (bloc, l'ordre
    /// de lecture est gardé : `lire --zone`).
    pub psm: u8,
    /// Une passe globale en bloc (`--psm 6`) EN PLUS, quand `psm` vaut 11.
    pub bloc: bool,
    pub adaptatives: bool,
    /// Confiance minimale d'un mot (0 à 100).
    pub conf_min: f64,
    /// La passe de base garde les mots sans lettre ni chiffre (« = », « × »).
    pub symboles: bool,
}

/// Lit les mots d'une image (origine écran `origine`), agrandie ×`k`, en plusieurs passes EN PARALLÈLE fusionnées :
/// seuillage global « sombre sur clair » (la base), puis ce que les autres passes lisent EN PLUS (bloc, texte clair
/// sur sombre, texte sombre sur clair). Une passe en échec n'empêche pas les autres ; toutes en échec : l'erreur.
pub async fn lire_mots(
    img: &Image,
    origine: (i32, i32),
    k: u32,
    passes: Passes,
    echeance: tokio::time::Instant,
) -> Result<Vec<Mot>, String> {
    lire_mots_regles(
        img,
        origine,
        k,
        Reglages {
            psm: 11,
            bloc: passes.bloc,
            adaptatives: passes.adaptatives,
            conf_min: CONF_RECHERCHE,
            symboles: false,
        },
        echeance,
    )
    .await
}

/// [`lire_mots`] avec ses réglages : mode de page, confiance minimale, symboles gardés par la passe de base.
pub async fn lire_mots_regles(
    img: &Image,
    origine: (i32, i32),
    k: u32,
    r: Reglages,
    echeance: tokio::time::Instant,
) -> Result<Vec<Mot>, String> {
    // Chaque image préparée part à tesseract dès qu'elle est prête, puis est lâchée : la mémoire tenue est celle
    // d'une ou deux images agrandies, pas des trois à la fois (la passe en bloc PARTAGE l'image de la passe globale).
    let preparer = |f: fn(&Gris, u32) -> Gris, brut: std::sync::Arc<Gris>| async move {
        tokio::time::timeout_at(
            echeance,
            tokio::task::spawn_blocking(move || std::sync::Arc::new(f(&brut, k))),
        )
        .await
        .map_err(|_| "préparation de l'image : échéance atteinte".to_string())?
        .map_err(|e| format!("préparation de l'image : {e}"))
    };
    let source = img.clone();
    let brut = tokio::time::timeout_at(
        echeance,
        tokio::task::spawn_blocking(move || std::sync::Arc::new(gris(&source))),
    )
    .await
    .map_err(|_| "préparation de l'image : échéance atteinte".to_string())?
    .map_err(|e| format!("préparation de l'image : {e}"))?;
    let psm = if r.psm == 6 { 6 } else { 11 };
    // Les passes tournent en tâches : lâcher ce futur (échéance de l'action, client parti) les arrête toutes, et
    // leurs tesseract avec (`JoinSet` abandonne ses tâches, `kill_on_drop` tue les processus).
    let mut passes = tokio::task::JoinSet::new();
    let mut lancer = |rang: usize, image: std::sync::Arc<Gris>, psm: u8| {
        passes.spawn(async move { (rang, tesseract_tsv(image, psm, echeance).await) });
    };
    let globale = preparer(|g, k| agrandir(&sombre_sur_clair(g.clone()), k), brut.clone()).await?;
    lancer(0, globale.clone(), psm);
    if r.bloc && psm != 6 {
        lancer(1, globale.clone(), 6);
    }
    drop(globale);
    if r.adaptatives {
        let clair = preparer(|g, k| agrandir(&seuil_adaptatif(g, 31, 10, true), k), brut.clone()).await?;
        lancer(2, clair, psm);
        let sombre = preparer(|g, k| agrandir(&seuil_adaptatif(g, 31, 10, false), k), brut.clone()).await?;
        lancer(3, sombre, psm);
    }
    drop(brut);
    // Dans l'ordre des passes (la globale est la base de la fusion), quel que soit l'ordre d'arrivée.
    let mut recues: Vec<(usize, Result<String, String>)> = vec![];
    while let Some(fin) = passes.join_next().await {
        match fin {
            Ok(r) => recues.push(r),
            Err(e) => recues.push((usize::MAX, Err(format!("tesseract : tâche interrompue ({e})")))),
        }
    }
    recues.sort_by_key(|(rang, _)| *rang);
    let lectures: Vec<Result<String, String>> = recues.into_iter().map(|(_, l)| l).collect();
    let mut mots: Option<Vec<Mot>> = None;
    let mut erreur = None;
    for l in lectures {
        match l {
            Ok(t) => {
                // Seule la passe de base (la première) garde les symboles : les autres font ressortir des bords.
                let base = mots.is_none();
                let lus = analyser_tsv_regles(&t, k as f64, origine, r.conf_min, r.symboles && base);
                mots = Some(match mots {
                    None => lus,
                    Some(base) => fusionner(base, lus),
                });
            }
            Err(e) => erreur = erreur.or(Some(e)),
        }
    }
    mots.ok_or_else(|| erreur.unwrap_or_else(|| "aucune passe".into()))
}

/// Une ligne de mots.
#[derive(Clone, Debug, PartialEq)]
pub struct LigneLue {
    pub mots: Vec<Mot>,
    pub texte: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub conf: f64,
}

/// Regroupe les mots en lignes : même bande verticale (recouvrement ≥ 50 % de la plus petite hauteur) et écart
/// horizontal entre −1 et 1,5 hauteur. Deux colonnes d'un tableau restent séparées. Les mots sont pris de gauche à
/// droite (trier par hauteur d'abord cassait « Carte Vitale » quand « Vitale » est 1 px plus haut, perception.py).
pub fn regrouper(mots: &[Mot]) -> Vec<LigneLue> {
    let mut tries: Vec<&Mot> = mots.iter().collect();
    tries.sort_by_key(|m| (m.x, m.y + m.h / 2));
    let mut lignes: Vec<Vec<Mot>> = vec![];
    for m in tries {
        let mut place: Option<(usize, i32)> = None;
        for (i, li) in lignes.iter().enumerate() {
            let Some(d) = li.last() else { continue };
            let haut = d.h.max(m.h);
            let vertical = (d.y + d.h).min(m.y + m.h) - d.y.max(m.y);
            let ecart = m.x - (d.x + d.w);
            if vertical * 2 >= d.h.min(m.h)
                && ecart >= -haut
                && ecart * 2 <= 3 * haut
                && place.map(|(_, e)| ecart < e).unwrap_or(true)
            {
                place = Some((i, ecart));
            }
        }
        match place {
            Some((i, _)) => lignes[i].push(m.clone()),
            None => lignes.push(vec![m.clone()]),
        }
    }
    let mut out: Vec<LigneLue> = lignes
        .into_iter()
        .map(|ms| {
            let x0 = ms.iter().map(|m| m.x).min().unwrap_or(0);
            let y0 = ms.iter().map(|m| m.y).min().unwrap_or(0);
            let x1 = ms.iter().map(|m| m.x + m.w).max().unwrap_or(0);
            let y1 = ms.iter().map(|m| m.y + m.h).max().unwrap_or(0);
            let conf = ms.iter().map(|m| m.conf).sum::<f64>() / ms.len().max(1) as f64;
            LigneLue {
                texte: ms
                    .iter()
                    .map(|m| m.texte.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                mots: ms,
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
                conf,
            }
        })
        .collect();
    out.sort_by_key(|l| (l.y, l.x));
    out
}

/// Minuscules, accents et ligatures repliés : « Espèces » → « especes », « Œuvre » → « oeuvre », « ﬁn » → « fin ».
/// (`unicode-normalization` a été écarté pour sa licence : table à la main, latin courant.)
pub fn replier(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(|c| c.to_lowercase()) {
        let r = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'ç' | 'ć' | 'č' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => "i",
            'ñ' | 'ń' | 'ň' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => "u",
            'ý' | 'ÿ' => "y",
            'ś' | 'š' => "s",
            'ź' | 'ż' | 'ž' => "z",
            'ł' => "l",
            'œ' => "oe",
            'æ' => "ae",
            'ß' => "ss",
            'ﬁ' => "fi",
            'ﬂ' => "fl",
            'ﬀ' => "ff",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.push_str(r);
    }
    out
}

/// Les jetons d'un texte : repliés, coupés sur tout ce qui n'est ni lettre ni chiffre (« l'ordonnance » → « l »,
/// « ordonnance » ; la ponctuation et les apostrophes typographiques ne comptent pas).
pub fn jetons(s: &str) -> Vec<String> {
    replier(s)
        .split(|c: char| !(c.is_alphanumeric() || c == '€'))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Une occurrence du motif dans les lignes lues (boîte écran couvrant les mots pris).
#[derive(Clone, Debug, PartialEq)]
pub struct Occurrence {
    pub texte: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// La plus faible confiance des mots pris.
    pub conf: f64,
    /// La ligne qui la porte (contexte des jumeaux).
    pub ligne: String,
    /// Vrai si l'occurrence est toute la ligne (un libellé seul, pas un morceau de phrase).
    pub entiere: bool,
}

impl Occurrence {
    pub fn centre(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// Où est `motif` ? Suites de mots CONSÉCUTIFS d'une même ligne dont les jetons sont ceux du motif (un petit mot de
/// 3 lettres au plus mal lu peut être sauté après le premier), ou dont la concaténation est celle du motif (l'OCR
/// colle « Tierspayant » ou coupe « Enregis trer »). Insensible à la casse, aux accents, à la ponctuation. Jamais
/// d'à-peu-près au-delà : « Valider » ne trouve pas « Validé ».
pub fn chercher(lignes: &[LigneLue], motif: &str) -> Vec<Occurrence> {
    let cible = jetons(motif);
    if cible.is_empty() {
        return vec![];
    }
    let colle: String = cible.concat();
    let mut out: Vec<Occurrence> = vec![];
    for li in lignes {
        let toks: Vec<(String, usize)> = li
            .mots
            .iter()
            .enumerate()
            .flat_map(|(i, m)| jetons(&m.texte).into_iter().map(move |t| (t, i)))
            .collect();
        let mut prises: Vec<Vec<usize>> = vec![];
        for i in 0..toks.len() {
            // Suite de jetons égaux, un petit jeton sauté au plus.
            let (mut j, mut k, mut saute) = (i, 0, false);
            let mut pris: Vec<usize> = vec![];
            while k < cible.len() && j < toks.len() {
                if egal_lu(&toks[j].0, &cible[k]) {
                    if pris.last() != Some(&toks[j].1) {
                        pris.push(toks[j].1);
                    }
                    j += 1;
                    k += 1;
                } else if !pris.is_empty() && !saute && toks[j].0.chars().count() <= 3 {
                    saute = true;
                    j += 1;
                } else {
                    break;
                }
            }
            if k == cible.len() {
                prises.push(pris);
                continue;
            }
            // Concaténation égale (mots collés ou coupés par l'OCR).
            if !colle.starts_with(toks[i].0.as_str()) {
                continue;
            }
            let (mut acc, mut j) = (String::new(), i);
            let mut pris: Vec<usize> = vec![];
            while j < toks.len() && acc.len() < colle.len() {
                acc.push_str(&toks[j].0);
                if pris.last() != Some(&toks[j].1) {
                    pris.push(toks[j].1);
                }
                j += 1;
            }
            if acc == colle {
                prises.push(pris);
            }
        }
        for pris in prises {
            if pris.is_empty() {
                continue;
            }
            let ms: Vec<&Mot> = pris.iter().filter_map(|i| li.mots.get(*i)).collect();
            let x0 = ms.iter().map(|m| m.x).min().unwrap_or(0);
            let y0 = ms.iter().map(|m| m.y).min().unwrap_or(0);
            let x1 = ms.iter().map(|m| m.x + m.w).max().unwrap_or(0);
            let y1 = ms.iter().map(|m| m.y + m.h).max().unwrap_or(0);
            let occ = Occurrence {
                texte: mots_texte(li, &pris),
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
                conf: ms.iter().map(|m| m.conf).fold(100.0, f64::min),
                ligne: li.texte.clone(),
                entiere: pris.len() == li.mots.len(),
            };
            // Deux passes ou deux stratégies sur les mêmes mots : une seule occurrence.
            if !out.iter().any(|o| meme_boite(o, &occ)) {
                out.push(occ);
            }
        }
    }
    out.sort_by_key(|o| (o.y, o.x));
    out
}

/// Un jeton LU égal au jeton voulu, ou égal une fois corrigées les confusions classiques de l'OCR quand il mêle
/// lettres et chiffres (« 0K » pour « OK », « c1ient » pour « client ») ; un jeton tout en chiffres n'est jamais
/// corrigé (« 10 » reste « 10 »), et le motif ne l'est jamais (« A1 » cherche « a1 »).
fn egal_lu(lu: &str, voulu: &str) -> bool {
    if lu == voulu {
        return true;
    }
    let lettre = lu.chars().any(|c| c.is_alphabetic() && !c.is_ascii_digit());
    let chiffre = lu.chars().any(|c| c.is_ascii_digit());
    lettre
        && chiffre
        && lu
            .chars()
            .map(|c| match c {
                '0' => 'o',
                '1' => 'l',
                _ => c,
            })
            .eq(voulu.chars())
}

fn mots_texte(li: &LigneLue, pris: &[usize]) -> String {
    pris.iter()
        .filter_map(|i| li.mots.get(*i))
        .map(|m| m.texte.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Deux occurrences de la même chose (boîtes qui se recouvrent à plus de 50 %).
pub fn meme_boite(a: &Occurrence, b: &Occurrence) -> bool {
    let ix = ((a.x + a.w).min(b.x + b.w) - a.x.max(b.x)).max(0) as i64;
    let iy = ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)).max(0) as i64;
    let petite = ((a.w as i64) * (a.h as i64)).min((b.w as i64) * (b.h as i64));
    petite > 0 && ix * iy * 2 >= petite
}

/// Distance d'édition (caractères).
pub fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prec: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cour = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cour[j + 1] = (prec[j] + usize::from(ca != cb))
                .min(prec[j + 1] + 1)
                .min(cour[j] + 1);
        }
        prec = cour;
    }
    prec[b.len()]
}

/// Ressemblance (0 à 1) entre le motif et le meilleur morceau d'une ligne : pour choisir où zoomer, et pour un
/// « introuvable » qui montre les lignes proches au lieu de rester muet.
pub fn proximite(li: &LigneLue, motif: &str) -> f64 {
    let cible: String = jetons(motif).concat();
    if cible.is_empty() {
        return 0.0;
    }
    let toks: Vec<String> = li.mots.iter().flat_map(|m| jetons(&m.texte)).collect();
    let mut meilleur = 0.0f64;
    for i in 0..toks.len() {
        let mut acc = String::new();
        for t in &toks[i..] {
            acc.push_str(t);
            let (la, lb) = (acc.chars().count(), cible.chars().count());
            if la * 2 >= lb {
                let r = 1.0 - distance(&acc, &cible) as f64 / la.max(lb) as f64;
                meilleur = meilleur.max(r);
            }
            if la >= lb * 2 {
                break;
            }
        }
    }
    meilleur
}

/// Une boîte élargie de (mx, my) de chaque côté, bornée à (0, 0, lw, lh). Coordonnées de l'image.
pub fn elargir(
    b: (i32, i32, i32, i32),
    mx: i32,
    my: i32,
    lw: i32,
    lh: i32,
) -> (i32, i32, i32, i32) {
    let x0 = (b.0 - mx).clamp(0, lw.max(0));
    let y0 = (b.1 - my).clamp(0, lh.max(0));
    let x1 = (b.0 + b.2 + mx).clamp(x0, lw.max(0));
    let y1 = (b.1 + b.3 + my).clamp(y0, lh.max(0));
    (x0, y0, x1 - x0, y1 - y0)
}

/// Une boîte de taille (w, h) centrée sur (cx, cy), glissée pour rester dans (0, 0, lw, lh).
pub fn centrer(cx: i32, cy: i32, w: i32, h: i32, lw: i32, lh: i32) -> (i32, i32, i32, i32) {
    let (w, h) = (w.min(lw).max(1), h.min(lh).max(1));
    let x = (cx - w / 2).clamp(0, (lw - w).max(0));
    let y = (cy - h / 2).clamp(0, (lh - h).max(0));
    (x, y, w, h)
}

/// Découpage d'une image (w × h) en au plus `max_n` tuiles d'environ (tl × th), qui se recouvrent de 15 % : un
/// libellé coupé par une frontière est entier dans la tuile voisine. Coordonnées de l'image.
pub fn tuiles(w: i32, h: i32, tl: i32, th: i32, max_n: usize) -> Vec<(i32, i32, i32, i32)> {
    if w <= 0 || h <= 0 {
        return vec![];
    }
    let (mut tl, mut th) = (tl.max(64), th.max(64));
    let (mut nx, mut ny);
    loop {
        nx = ((w + tl - 1) / tl).max(1);
        ny = ((h + th - 1) / th).max(1);
        if (nx * ny) as usize <= max_n.max(1) {
            break;
        }
        tl += tl / 4;
        th += th / 4;
    }
    let (pw, ph) = ((w + nx - 1) / nx, (h + ny - 1) / ny);
    let (rx, ry) = (
        if nx > 1 { pw * 15 / 100 } else { 0 },
        if ny > 1 { ph * 15 / 100 } else { 0 },
    );
    let mut out = vec![];
    for j in 0..ny {
        for i in 0..nx {
            let x0 = (i * pw - rx).max(0);
            let y0 = (j * ph - ry).max(0);
            let x1 = ((i + 1) * pw + rx).min(w);
            let y1 = ((j + 1) * ph + ry).min(h);
            out.push((x0, y0, x1 - x0, y1 - y0));
        }
    }
    out
}

/// Un cadre de couleur dans l'image (coordonnées de l'image), borné à l'image.
pub fn encadrer(img: &mut Image, b: (i32, i32, i32, i32), couleur: [u8; 3], epaisseur: i32) {
    let (w, h) = (img.w as i32, img.h as i32);
    let mut point = |x: i32, y: i32| {
        if x >= 0 && y >= 0 && x < w && y < h {
            let k = ((y * w + x) * 3) as usize;
            img.rgb[k..k + 3].copy_from_slice(&couleur);
        }
    };
    let (x0, y0, x1, y1) = (b.0, b.1, b.0 + b.2, b.1 + b.3);
    for e in 0..epaisseur.max(1) {
        for x in (x0 - e)..=(x1 + e) {
            point(x, y0 - e);
            point(x, y1 + e);
        }
        for y in (y0 - e)..=(y1 + e) {
            point(x0 - e, y);
            point(x1 + e, y);
        }
    }
}

/// Une croix de couleur centrée sur (x, y) (coordonnées de l'image).
pub fn croix(img: &mut Image, x: i32, y: i32, couleur: [u8; 3]) {
    encadrer(img, (x - 14, y - 1, 28, 2), couleur, 1);
    encadrer(img, (x - 1, y - 14, 2, 28), couleur, 1);
}

/// Écrit la capture montrée à l'agent : `ecran.png` (réduite sous 1 920 px si besoin) et son descripteur
/// `ecran.json` au format de l'ancien outil (`ts`, `origine`, `echelle`, `taille`, `mode` : `cliquer --img X Y`
/// convertit écran = origine + image / échelle). Écriture atomique (fichier temporaire puis renommage).
pub fn ecrire_capture(
    dossier: &std::path::Path,
    img: &Image,
    origine: (i32, i32),
    mode: &str,
    fenetre: Option<u32>,
) -> Result<std::path::PathBuf, String> {
    let (petite, echelle) = reduire(img, IMAGE_MAX);
    let octets = png(&petite)?;
    std::fs::create_dir_all(dossier).map_err(|e| format!("dossier d'état : {e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let descripteur = serde_json::json!({
        "ts": ts, "origine": [origine.0, origine.1], "echelle": echelle,
        "taille": [petite.w, petite.h], "mode": mode, "par": "ecran-service", "fenetre": fenetre,
    });
    let chemin = dossier.join("ecran.png");
    let ecrire = |nom: &str, contenu: &[u8]| -> Result<(), String> {
        let tmp = dossier.join(format!(".{nom}.{}", std::process::id()));
        std::fs::write(&tmp, contenu).map_err(|e| format!("{nom} : {e}"))?;
        std::fs::rename(&tmp, dossier.join(nom)).map_err(|e| format!("{nom} : {e}"))
    };
    ecrire("ecran.png", &octets)?;
    ecrire("ecran.json", descripteur.to_string().as_bytes())?;
    Ok(chemin)
}

/// La fenêtre seule que montre une capture publiée (`ecran.png` → `ecran.json`, champ `fenetre`) ; `None` : une
/// zone, l'écran entier, ou un descripteur illisible (dans le doute : pas une fenêtre précise).
pub fn fenetre_de_la_capture(png: &std::path::Path) -> Option<u32> {
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(png.with_extension("json")).ok()?).ok()?;
    j.get("fenetre")?.as_u64().and_then(|w| u32::try_from(w).ok()).filter(|w| *w != 0)
}

/// Un texte lu sur l'écran, rendu citable : sans caractère de contrôle, espaces resserrés, tronqué à `max`.
pub fn citable(s: &str, max: usize) -> String {
    let propre: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if propre.chars().count() > max {
        let mut t: String = propre.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    } else {
        propre
    }
}

#[cfg(test)]
mod tests_agrandir {
    use super::*;

    /// Une image de test non triviale : dégradés, damier fin, bords francs (du « texte »).
    fn motif(w: u32, h: u32) -> Gris {
        let mut v = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let damier = if (x / 3 + y / 2) % 2 == 0 { 40 } else { 215 };
                let bande = if (x % 17) < 2 || (y % 11) < 1 { 0 } else { 255 };
                v.push(((x * 7 + y * 13) % 256).min(damier).max(bande / 3) as u8);
            }
        }
        Gris { w, h, v }
    }

    /// L'agrandissement sobre rend les MÊMES pixels que `image::imageops::resize(…, CatmullRom)` (à une unité près,
    /// l'ordre des sommes flottantes) : la lecture du texte ne change pas, seule la mémoire tenue change.
    #[test]
    fn agrandir_comme_la_bibliotheque_image_sans_son_intermediaire() {
        for (w, h, k) in [(64u32, 40u32, 2u32), (37, 23, 3), (5, 3, 2), (1, 1, 2), (200, 7, 2)] {
            let g = motif(w, h);
            let a = agrandir(&g, k);
            assert_eq!((a.w, a.h, a.v.len()), (w * k, h * k, (w * k * h * k) as usize));
            let reference = image::imageops::resize(
                &image::GrayImage::from_raw(w, h, g.v.clone()).expect("image"),
                w * k,
                h * k,
                image::imageops::FilterType::CatmullRom,
            )
            .into_raw();
            let ecart_max = a.v.iter().zip(&reference).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap_or(0);
            let differents = a.v.iter().zip(&reference).filter(|(x, y)| x != y).count();
            assert!(ecart_max <= 1, "{w}×{h} ×{k} : écart maximal {ecart_max}");
            assert!(
                differents * 100 <= a.v.len(),
                "{w}×{h} ×{k} : {differents} pixels diffèrent d'une unité sur {}",
                a.v.len()
            );
        }
        // Sans agrandissement, ou image vide : telle quelle.
        let g = motif(8, 8);
        assert_eq!(agrandir(&g, 1), g);
        let vide = Gris { w: 0, h: 0, v: vec![] };
        assert_eq!(agrandir(&vide, 2), vide);
    }

    #[test]
    fn prises_normalisees_et_bornees() {
        for (n, n_sortie) in [(10usize, 20usize), (7, 21), (1, 2), (2560, 5120)] {
            for (gauche, nombre, poids) in prises(n, n_sortie) {
                assert!(nombre >= 1 && gauche + nombre <= n, "{n}→{n_sortie} : {gauche}+{nombre}");
                let somme: f32 = poids.iter().take(nombre).sum();
                assert!((somme - 1.0).abs() < 1e-4, "{n}→{n_sortie} : somme {somme}");
            }
        }
    }
}

#[cfg(test)]
mod tests_vision {
    use super::*;

    /// Relecture du 12/11 : tesseract meurt le premier si la mémoire manque (oom_score_adj 1000), et deux au plus
    /// tournent à la fois.
    #[tokio::test]
    async fn l_ocr_part_pour_mourir_le_premier() {
        assert_eq!(TESSERACT_SIMULTANES, 2);
        let sortie = tokio_commande_oom("sh")
            .args(["-c", "cat /proc/self/oom_score_adj"])
            .output()
            .await
            .expect("sh");
        assert_eq!(String::from_utf8_lossy(&sortie.stdout).trim(), "1000");
    }

    fn mot(t: &str, x: i32, y: i32, w: i32, h: i32) -> Mot {
        Mot {
            texte: t.into(),
            conf: 90.0,
            x,
            y,
            w,
            h,
        }
    }

    #[test]
    fn tsv_mots_ramenes_a_l_ecran() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   1\t1\t0\t0\t0\t0\t0\t0\t1000\t600\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t200\t100\t140\t40\t95.5\tValider\n\
                   5\t1\t1\t1\t1\t2\t360\t100\t60\t40\t30.0\txx\n\
                   5\t1\t1\t1\t1\t3\t500\t100\t10\t40\t90\t|\n\
                   4\t1\t1\t1\t1\t0\t200\t100\t300\t40\t-1\t\n\
                   5\t1\t2\t1\t1\t1\t200\t300\t180\t40\t88\tEspèces\n\
                   n'importe quoi\n\
                   5\t1\t2\t1\t1\t2\tabc\t300\t180\t40\t88\tMal\n";
        let m = analyser_tsv(tsv, 2.0, (1000, 500), 50.0);
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(
            m[0],
            Mot {
                texte: "Valider".into(),
                conf: 95.5,
                x: 1100,
                y: 550,
                w: 70,
                h: 20
            }
        );
        assert_eq!(
            (m[1].texte.as_str(), m[1].x, m[1].y, m[1].w),
            ("Espèces", 1100, 650, 90)
        );
    }

    #[test]
    fn normalisation_casse_accents_ligatures() {
        assert_eq!(jetons("Paramètres avancés"), vec!["parametres", "avances"]);
        assert_eq!(replier("ŒUVRE Ça"), "oeuvre ca");
        assert_eq!(jetons("l’ordonnance"), vec!["l", "ordonnance"]);
        assert_eq!(normaliser("Espèces !"), "especes");
        assert_eq!(replier("ﬁchier"), "fichier");
        assert_eq!(jetons("  -- "), Vec::<String>::new());
        assert_eq!(jetons("12,50 €"), vec!["12", "50", "€"]);
    }

    #[test]
    fn lignes_de_gauche_a_droite_et_colonnes_separees() {
        let m = vec![
            mot("Vitale", 160, 34, 50, 18),
            mot("Carte", 100, 35, 50, 18),
            mot("Total", 600, 35, 40, 18),
            mot("Prix", 100, 80, 40, 18),
        ];
        let l = regrouper(&m);
        let textes: Vec<&str> = l.iter().map(|l| l.texte.as_str()).collect();
        assert_eq!(textes, vec!["Carte Vitale", "Total", "Prix"]);
        assert_eq!((l[0].x, l[0].y, l[0].w, l[0].h), (100, 34, 110, 19));
    }

    #[test]
    fn recherche_suite_de_mots_consecutifs() {
        let m = vec![
            mot("Nom", 10, 10, 30, 18),
            mot("du", 45, 10, 18, 18),
            mot("client", 68, 10, 60, 18),
            mot("Tiers", 10, 50, 40, 18),
            mot("payant", 55, 50, 55, 18),
            mot("Enregis", 10, 90, 60, 18),
            mot("trer", 72, 90, 30, 18),
            mot("le", 106, 90, 14, 18),
            mot("dossier", 124, 90, 60, 18),
            mot("Validé", 10, 130, 50, 18),
            mot("Voir", 10, 170, 35, 18),
            mot("l'", 48, 170, 8, 18),
            mot("ordonnance", 60, 170, 90, 18),
            mot("OK", 10, 210, 25, 18),
            mot("OK", 300, 250, 25, 18),
        ];
        let l = regrouper(&m);
        let o = chercher(&l, "tiers PAYANT");
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].x, o[0].y, o[0].w, o[0].h), (10, 50, 100, 18));
        assert!(o[0].entiere);
        // Mot coupé par l'OCR : la concaténation suffit.
        let o = chercher(&l, "Enregistrer le dossier");
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!(o[0].texte, "Enregis trer le dossier");
        // Jamais d'à-peu-près.
        assert!(chercher(&l, "Valider").is_empty());
        assert_eq!(
            chercher(&l, "valide").len(),
            1,
            "« Validé » replié = « valide »"
        );
        // Un petit mot mal lu sauté.
        assert_eq!(chercher(&l, "Voir ordonnance").len(), 1);
        // Pas à cheval sur deux lignes ; un morceau de ligne n'est pas « entier ».
        assert!(chercher(&l, "client Tiers").is_empty());
        let p = chercher(&l, "client");
        assert_eq!(p.len(), 1);
        assert!(!p[0].entiere);
        assert_eq!(p[0].ligne, "Nom du client");
        // Confusions de l'OCR dans un jeton mixte seulement.
        let c = regrouper(&[
            mot("0K", 10, 300, 25, 18),
            mot("10", 60, 340, 20, 18),
            mot("A1", 10, 380, 20, 18),
        ]);
        assert_eq!(chercher(&c, "OK").len(), 1, "« 0K » lu pour « OK »");
        assert!(
            chercher(&c, "lo").is_empty(),
            "un nombre n'est jamais corrigé"
        );
        assert_eq!(chercher(&c, "A1").len(), 1, "le motif n'est jamais corrigé");
        // Jumeaux : tous rendus, dans l'ordre de lecture.
        let ok = chercher(&l, "ok");
        assert_eq!(ok.len(), 2);
        assert!(ok[0].y < ok[1].y);
        assert!(chercher(&l, "  ").is_empty());
    }

    #[test]
    fn fusion_des_deux_passes() {
        let base = vec![mot("Valider", 100, 100, 70, 20)];
        let autre = vec![
            mot("Valider", 102, 101, 68, 19),
            mot("Exporter", 300, 100, 80, 20),
            mot("|", 400, 100, 4, 20),
        ];
        let f = fusionner(base, autre);
        let t: Vec<&str> = f.iter().map(|m| m.texte.as_str()).collect();
        assert_eq!(t, vec!["Valider", "Exporter"]);
    }

    #[test]
    fn proximite_et_distance() {
        assert_eq!(distance("chat", "chats"), 1);
        assert_eq!(distance("", "abc"), 3);
        let l = regrouper(&[mot("Valide", 0, 0, 50, 18)]);
        assert!(proximite(&l[0], "Valider") > 0.8);
        let l = regrouper(&[mot("Bonjour", 0, 0, 50, 18)]);
        assert!(proximite(&l[0], "Valider") < 0.5);
    }

    #[test]
    fn zones_de_zoom_bornees() {
        assert_eq!(elargir((10, 10, 20, 10), 5, 5, 100, 100), (5, 5, 30, 20));
        assert_eq!(elargir((0, 0, 10, 10), 5, 5, 12, 12), (0, 0, 12, 12));
        assert_eq!(centrer(5, 5, 40, 20, 100, 100), (0, 0, 40, 20));
        assert_eq!(centrer(95, 95, 40, 20, 100, 100), (60, 80, 40, 20));
        assert_eq!(centrer(50, 50, 200, 200, 100, 100), (0, 0, 100, 100));
        assert_eq!(tuiles(500, 300, 800, 500, 4), vec![(0, 0, 500, 300)]);
        for (w, h) in [(1600, 1000), (4000, 3000), (2560, 1400)] {
            let t = tuiles(w, h, 800, 500, 4);
            assert!(!t.is_empty() && t.len() <= 4, "{w}×{h} : {t:?}");
            // Tout point de l'image est dans une tuile.
            for (x, y) in [
                (0, 0),
                (w - 1, h - 1),
                (w / 2, h / 2),
                (w - 1, 0),
                (0, h - 1),
            ] {
                assert!(
                    t.iter()
                        .any(|(tx, ty, tw, th)| x >= *tx && x < tx + tw && y >= *ty && y < ty + th),
                    "{w}×{h} : ({x}, {y}) hors tuiles {t:?}"
                );
            }
        }
    }

    #[test]
    fn capture_verifiee_ni_noire_ni_de_travers() {
        let noire = Image {
            w: 4,
            h: 4,
            rgb: vec![0; 48],
        };
        assert!(verifier_image(&noire, 4, 4).unwrap_err().contains("noire"));
        let mut claire = noire.clone();
        claire.rgb[5] = 200;
        claire.rgb[3] = 200;
        claire.rgb[4] = 200;
        assert!(verifier_image(&claire, 4, 4).is_ok());
        assert!(verifier_image(&claire, 5, 4).is_err(), "mauvaise taille");
    }

    #[test]
    fn seuillages_gris_sur_sombre() {
        // Fond sombre (30), bloc gris (80) : le texte gris peu contrasté doit ressortir en noir sur blanc.
        let (w, h) = (60u32, 40u32);
        let mut v = vec![30u8; (w * h) as usize];
        for y in 15..25 {
            for x in 25..35 {
                v[(y * w + x) as usize] = 80;
            }
        }
        let g = sombre_sur_clair(Gris { w, h, v });
        assert_eq!(g.v[0], 225, "thème sombre inversé");
        let s = seuil_adaptatif(&g, 31, 10, false);
        assert_eq!(s.v[(20 * w + 30) as usize], 0, "le gris devient noir");
        assert_eq!(s.v[(5 * w + 5) as usize], 255, "le fond devient blanc");
        // Sur l'image brute (fond 30, bloc 80), la polarité « texte clair » isole le bloc.
        let mut brut = vec![30u8; (w * h) as usize];
        for y in 15..25 {
            for x in 25..35 {
                brut[(y * w + x) as usize] = 80;
            }
        }
        let c = seuil_adaptatif(
            &Gris {
                w,
                h,
                v: brut.clone(),
            },
            31,
            10,
            true,
        );
        assert_eq!(
            c.v[(20 * w + 30) as usize],
            0,
            "texte clair sur sombre → noir"
        );
        assert_eq!(c.v[(5 * w + 5) as usize], 255);
        let s2 = seuil_adaptatif(&Gris { w, h, v: brut }, 31, 10, false);
        assert_eq!(
            s2.v[(20 * w + 30) as usize],
            255,
            "mauvaise polarité : rien"
        );
        let clair = sombre_sur_clair(Gris {
            w: 2,
            h: 1,
            v: vec![250, 10],
        });
        assert_eq!(clair.v, vec![250, 10], "déjà sombre sur clair");
        let a = agrandir(&g, 2);
        assert_eq!((a.w, a.h, a.v.len()), (120, 80, 9600));
    }

    #[test]
    fn pixels_x11_vers_rgb() {
        let f32 = FormatX {
            octets: 4,
            bourrage: 32,
            masques: (0xff_0000, 0xff00, 0xff),
            poids_faible: true,
        };
        // 2×1 BGRX.
        let rgb = vers_rgb(&[3, 2, 1, 0, 30, 20, 10, 0], 2, 1, &f32).expect("32 bits");
        assert_eq!(rgb, vec![1, 2, 3, 10, 20, 30]);
        // 24 bits tassés, 3 pixels par ligne (9 octets) bourrés à 12.
        let f24 = FormatX { octets: 3, ..f32 };
        let mut d = vec![0u8; 24];
        d[0..3].copy_from_slice(&[3, 2, 1]);
        d[12..15].copy_from_slice(&[6, 5, 4]);
        let rgb = vers_rgb(&d, 3, 2, &f24).expect("24 bits");
        assert_eq!(&rgb[0..3], &[1, 2, 3]);
        assert_eq!(&rgb[9..12], &[4, 5, 6]);
        assert!(vers_rgb(&[0; 4], 2, 2, &f24).is_err(), "tronquée");
        let bizarre = FormatX {
            masques: (0xf800, 0x7e0, 0x1f),
            ..f24
        };
        assert!(vers_rgb(&d, 3, 2, &bizarre).is_err(), "16 bits : non géré");
    }

    #[test]
    fn capture_publiee_reduite_et_decrite() {
        let dossier = tempfile::tempdir().expect("dossier temporaire");
        let img = Image {
            w: 2560,
            h: 100,
            rgb: vec![128; 2560 * 100 * 3],
        };
        let p = ecrire_capture(dossier.path(), &img, (10, 20), "vision-texte", Some(7)).expect("écrite");
        let octets = std::fs::read(&p).expect("png");
        assert_eq!(&octets[1..4], b"PNG");
        let d: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dossier.path().join("ecran.json")).expect("json"),
        )
        .expect("json valide");
        assert_eq!(d["origine"], serde_json::json!([10, 20]));
        assert_eq!(d["taille"], serde_json::json!([1920, 75]));
        assert!((d["echelle"].as_f64().unwrap_or(0.0) - 0.75).abs() < 1e-9);
        assert_eq!(d["mode"], "vision-texte");
        // Rien d'autre que les deux fichiers (les temporaires sont renommés).
        assert_eq!(
            std::fs::read_dir(dossier.path())
                .map(|r| r.count())
                .unwrap_or(0),
            2
        );
    }

    #[test]
    fn rogner_et_citer() {
        let img = Image {
            w: 10,
            h: 10,
            rgb: (0..300).map(|v| v as u8).collect(),
        };
        let r = rogner(&img, 8, 8, 10, 10);
        assert_eq!((r.w, r.h), (2, 2));
        assert_eq!(
            &r.rgb[0..3],
            &img.rgb[(8 * 10 + 8) * 3..(8 * 10 + 8) * 3 + 3]
        );
        let r = rogner(&img, -5, -5, 3, 3);
        assert_eq!((r.w, r.h), (0, 0));
        assert_eq!(citable("a\nb\u{7}  c", 50), "a b c");
        assert_eq!(citable("abcdefgh", 5), "abcd…");
    }
}
