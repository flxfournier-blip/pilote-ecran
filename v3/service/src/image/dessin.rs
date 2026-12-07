//! Ce que l'ancien outil faisait avec PIL et OpenCV, sans eux : le cadrage de l'image livrée (`ecran.py:cadrer`),
//! les marques orange NUMÉROTÉES (`marquer`), la mise à l'échelle, et la comparaison de deux captures
//! (`perception.diff` : pourcentage de pixels changés et zones).

use crate::pixels::Image;

use super::Zone;

/// Plus grand côté horizontal d'une image livrée à l'agent (strictement moins de 2 000 px : cartes/04 L077).
pub const LARGEUR_IMAGE_MAX: i32 = 1920;
/// Largeur de l'aperçu réduit (`voir --apercu`) : l'échelle 0,5 d'un écran de 2 560 px.
pub const LARGEUR_APERCU: i32 = 1280;
/// L'orange des marques (celui du cadre).
pub const ORANGE: [u8; 3] = [240, 138, 36];

/// Quelle partie de la capture devient l'image livrée.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// La fenêtre active à l'échelle 1 (réduite seulement au-delà de 1 920 px) — le défaut.
    Fenetre,
    /// La zone demandée (`--zone`), ou toute la capture.
    Zone,
    /// L'écran entier, 1 920 px au plus (`--plein`).
    Plein,
    /// L'écran entier, 1 280 px au plus (`--apercu`).
    Apercu,
    /// Une case d'une grille : ((colonnes, rangées), numéro à partir de 1) (`--tuile 2x2 3`).
    Tuile((i32, i32), i32),
    /// Un rectangle centré sur un point écran (`--autour REF [LxH]`).
    Autour((i32, i32), (i32, i32)),
}

impl Mode {
    /// Le nom écrit dans `ecran.json` (`mode`), comme l'ancien outil.
    pub fn nom(&self) -> &'static str {
        match self {
            Mode::Fenetre | Mode::Zone => "fenetre",
            Mode::Plein => "plein",
            Mode::Apercu => "apercu",
            Mode::Tuile(..) => "tuile",
            Mode::Autour(..) => "autour",
        }
    }
}

/// Le cadrage : la boîte (x0, y0, x1, y1) dans la capture, l'origine ÉCRAN de l'image, et son échelle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cadrage {
    pub boite: (i32, i32, i32, i32),
    pub origine: (i32, i32),
    pub echelle: f64,
}

fn echelle_pour(largeur: i32, max: i32) -> f64 {
    if largeur <= 0 {
        1.0
    } else {
        (max as f64 / largeur as f64).min(1.0)
    }
}

/// `ecran.py:cadrer` : `taille` et `origine` sont ceux de la capture pleine résolution (écran entier, ou `--zone`).
pub fn cadrer(
    taille: (i32, i32),
    origine: (i32, i32),
    mode: &Mode,
    fenetre: Option<Zone>,
) -> Result<Cadrage, String> {
    let (w, h) = taille;
    let (ox, oy) = origine;
    let entier = |max: i32| Cadrage {
        boite: (0, 0, w, h),
        origine: (ox, oy),
        echelle: echelle_pour(w, max),
    };
    match mode {
        Mode::Apercu => Ok(entier(LARGEUR_APERCU)),
        Mode::Plein | Mode::Zone => Ok(entier(LARGEUR_IMAGE_MAX)),
        Mode::Tuile((c, r), k) => {
            let (c, r, k) = (*c, *r, *k);
            if c < 1 || r < 1 || !(1..=c * r).contains(&k) {
                return Err(format!(
                    "--tuile {c}x{r} : numéro 1…{}",
                    c.max(0) * r.max(0)
                ));
            }
            let (i, j) = ((k - 1) % c, (k - 1) / c);
            let (x0, y0, x1, y1) = (w * i / c, h * j / r, w * (i + 1) / c, h * (j + 1) / r);
            Ok(Cadrage {
                boite: (x0, y0, x1, y1),
                origine: (ox + x0, oy + y0),
                echelle: echelle_pour(x1 - x0, LARGEUR_IMAGE_MAX),
            })
        }
        Mode::Autour(point, (al, ah)) => {
            let (l, hh) = ((*al).min(w), (*ah).min(h));
            let x0 = (point.0 - ox - l / 2).max(0).min(w - l);
            let y0 = (point.1 - oy - hh / 2).max(0).min(h - hh);
            Ok(Cadrage {
                boite: (x0, y0, x0 + l, y0 + hh),
                origine: (ox + x0, oy + y0),
                echelle: echelle_pour(l, LARGEUR_IMAGE_MAX),
            })
        }
        Mode::Fenetre => {
            if let Some((fx, fy, fw, fh)) = fenetre {
                let (x0, y0) = ((fx - ox).max(0), (fy - oy).max(0));
                let (x1, y1) = ((fx - ox + fw).min(w), (fy - oy + fh).min(h));
                if x1 - x0 >= 50 && y1 - y0 >= 50 {
                    return Ok(Cadrage {
                        boite: (x0, y0, x1, y1),
                        origine: (ox + x0, oy + y0),
                        echelle: echelle_pour(x1 - x0, LARGEUR_IMAGE_MAX),
                    });
                }
            }
            Ok(entier(LARGEUR_IMAGE_MAX))
        }
    }
}

/// L'image à l'échelle `echelle` (inférieure à 1 : réduite ; sinon telle quelle).
pub fn a_l_echelle(img: &Image, echelle: f64) -> Image {
    if echelle >= 1.0 || img.w == 0 || img.h == 0 {
        return img.clone();
    }
    let nw = ((img.w as f64 * echelle).round() as u32).max(1);
    let nh = ((img.h as f64 * echelle).round() as u32).max(1);
    redimensionner(img, nw, nh, false)
}

/// Redimensionne à (nw, nh) : moyenne (réduction) ou, pour un agrandissement « net » (captcha), Lanczos.
pub fn redimensionner(img: &Image, nw: u32, nh: u32, net: bool) -> Image {
    match image::RgbImage::from_raw(img.w, img.h, img.rgb.clone()) {
        Some(src) => {
            let filtre = if net {
                image::imageops::FilterType::Lanczos3
            } else {
                image::imageops::FilterType::Triangle
            };
            let r = image::imageops::resize(&src, nw.max(1), nh.max(1), filtre);
            Image {
                w: r.width(),
                h: r.height(),
                rgb: r.into_raw(),
            }
        }
        None => img.clone(),
    }
}

/// Un PNG du dossier d'état relu en image RVB (la capture « avant » de `diff`).
pub fn lire_png(chemin: &std::path::Path) -> Result<Image, String> {
    let octets = std::fs::read(chemin).map_err(|e| e.to_string())?;
    let img = image::load_from_memory_with_format(&octets, image::ImageFormat::Png)
        .map_err(|e| format!("PNG illisible : {e}"))?
        .to_rgb8();
    Ok(Image {
        w: img.width(),
        h: img.height(),
        rgb: img.into_raw(),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Marques numérotées

/// Chiffres 5×7 (un octet par rangée, bit de poids fort à gauche sur 5 bits), dessinés ×2 : 10×14 px.
const CHIFFRES: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ],
];
const GROS: i32 = 2;
/// Hauteur d'une étiquette : 14 px de chiffre et 1 px de marge en haut et en bas.
pub const HAUT_ETIQUETTE: i32 = 7 * GROS + 2;

/// Largeur de l'étiquette d'un numéro.
pub fn largeur_etiquette(numero: u32) -> i32 {
    let n = numero.to_string().len() as i32;
    n * (5 * GROS + 2) + 2
}

fn point(img: &mut Image, x: i32, y: i32, c: [u8; 3]) {
    if x >= 0 && y >= 0 && x < img.w as i32 && y < img.h as i32 {
        let k = ((y * img.w as i32 + x) * 3) as usize;
        img.rgb[k..k + 3].copy_from_slice(&c);
    }
}

fn rectangle_plein(img: &mut Image, x: i32, y: i32, l: i32, h: i32, c: [u8; 3]) {
    for yy in y..y + h {
        for xx in x..x + l {
            point(img, xx, yy, c);
        }
    }
}

fn contour(img: &mut Image, x: i32, y: i32, l: i32, h: i32, c: [u8; 3]) {
    for xx in x..=x + l {
        point(img, xx, y, c);
        point(img, xx, y + h, c);
    }
    for yy in y..=y + h {
        point(img, x, yy, c);
        point(img, x + l, yy, c);
    }
}

/// L'étiquette d'un numéro (aplat orange, chiffres noirs), coin haut-gauche en (x, y).
pub fn etiquette(img: &mut Image, x: i32, y: i32, numero: u32) {
    rectangle_plein(img, x, y, largeur_etiquette(numero), HAUT_ETIQUETTE, ORANGE);
    let mut cx = x + 2;
    for ch in numero.to_string().bytes() {
        let glyphe = &CHIFFRES[(ch - b'0') as usize];
        for (j, rangee) in glyphe.iter().enumerate() {
            for i in 0..5 {
                if rangee & (0b10000 >> i) != 0 {
                    rectangle_plein(
                        img,
                        cx + i * GROS,
                        y + 1 + j as i32 * GROS,
                        GROS,
                        GROS,
                        [0, 0, 0],
                    );
                }
            }
        }
        cx += 5 * GROS + 2;
    }
}

/// Une marque : le numéro et la boîte ÉCRAN de l'élément.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marque {
    pub numero: u32,
    pub boite: Zone,
}

/// `ecran.py:marquer` : contour orange et étiquette numérotée au-dessus du coin haut-gauche de chaque élément
/// (dans la boîte quand il n'y a pas la place au-dessus). `origine` et `echelle` : ceux de l'image livrée.
pub fn marquer(img: &mut Image, echelle: f64, origine: (i32, i32), marques: &[Marque]) {
    for m in marques {
        let (bx, by, bl, bh) = m.boite;
        let x = ((bx - origine.0) as f64 * echelle).round() as i32;
        let y = ((by - origine.1) as f64 * echelle).round() as i32;
        let l = (bl as f64 * echelle).round() as i32;
        let h = (bh as f64 * echelle).round() as i32;
        contour(img, x, y, l, h, ORANGE);
        let ey = if y - HAUT_ETIQUETTE >= 0 {
            y - HAUT_ETIQUETTE
        } else {
            y
        };
        etiquette(img, x.max(0), ey, m.numero);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Comparaison de deux captures

/// Ce qui a changé entre deux captures de même taille (`perception.diff`).
#[derive(Clone, Debug, PartialEq)]
pub struct Ecart {
    /// Pourcentage de pixels changés (arrondi à 0,01).
    pub pct: f64,
    /// Zones changées (x, y, l, h) en pixels ÉCRAN, de la plus grande à la plus petite.
    pub zones: Vec<Zone>,
}

/// Seuil de différence de gris au-delà duquel un pixel a « changé », aire minimale d'une zone, rayon de regroupement.
const SEUIL_GRIS: i32 = 30;
const AIRE_MIN: i64 = 60;
const RAYON: usize = 7;

fn gris_de(img: &Image) -> Vec<u8> {
    crate::pixels::gris(img).v
}

/// Pourcentage de pixels changés et zones, entre deux captures de MÊME taille. `exclure` : boîtes écran à ignorer
/// (la barre du haut et son horloge) ; `origine` : coin haut-gauche des images à l'écran. Seul le bruit (moins de
/// 60 px²) est écarté : un chiffre qui change fait ~12×18 px.
pub fn comparer(
    avant: &Image,
    apres: &Image,
    exclure: &[Zone],
    origine: (i32, i32),
) -> Result<Ecart, String> {
    if avant.w != apres.w || avant.h != apres.h {
        return Err(format!(
            "captures de tailles différentes : {}×{} ≠ {}×{}",
            avant.w, avant.h, apres.w, apres.h
        ));
    }
    let (w, h) = (avant.w as usize, avant.h as usize);
    if w == 0 || h == 0 {
        return Ok(Ecart {
            pct: 0.0,
            zones: vec![],
        });
    }
    let (a, b) = (gris_de(avant), gris_de(apres));
    let mut masque: Vec<u8> = a
        .iter()
        .zip(&b)
        .map(|(x, y)| u8::from((*x as i32 - *y as i32).abs() > SEUIL_GRIS))
        .collect();
    for (ex, ey, el, eh) in exclure {
        let (x0, y0) = (
            (ex - origine.0).max(0) as usize,
            (ey - origine.1).max(0) as usize,
        );
        let x1 = ((ex - origine.0 + el).max(0) as usize).min(w);
        let y1 = ((ey - origine.1 + eh).max(0) as usize).min(h);
        for y in y0..y1 {
            for v in &mut masque[y * w + x0.min(x1)..y * w + x1] {
                *v = 0;
            }
        }
    }
    let changes: usize = masque.iter().map(|v| *v as usize).sum();
    let pct = ((100.0 * changes as f64 / (w * h) as f64) * 100.0).round() / 100.0;
    if changes == 0 {
        return Ok(Ecart { pct, zones: vec![] });
    }
    // Dilatation 15×15 (séparable) : les pixels voisins d'une même zone se rejoignent.
    let mut horizontal = vec![0u8; w * h];
    for y in 0..h {
        let ligne = &masque[y * w..(y + 1) * w];
        let mut compte = 0usize;
        for v in ligne.iter().take(RAYON.min(w)) {
            compte += *v as usize;
        }
        for x in 0..w {
            if x + RAYON < w {
                compte += ligne[x + RAYON] as usize;
            }
            if x > RAYON {
                compte -= ligne[x - RAYON - 1] as usize;
            }
            horizontal[y * w + x] = u8::from(compte > 0);
        }
    }
    let mut grossi = vec![0u8; w * h];
    for x in 0..w {
        let mut compte = 0usize;
        for y in 0..RAYON.min(h) {
            compte += horizontal[y * w + x] as usize;
        }
        for y in 0..h {
            if y + RAYON < h {
                compte += horizontal[(y + RAYON) * w + x] as usize;
            }
            if y > RAYON {
                compte -= horizontal[(y - RAYON - 1) * w + x] as usize;
            }
            grossi[y * w + x] = u8::from(compte > 0);
        }
    }
    // Composantes connexes (8 voisins) du masque grossi ; boîte ramenée aux VRAIS pixels changés.
    let mut etiquettes = vec![0u32; w * h];
    let mut boites: Vec<(usize, usize, usize, usize)> = vec![];
    let mut pile: Vec<usize> = vec![];
    for depart in 0..w * h {
        if grossi[depart] == 0 || etiquettes[depart] != 0 {
            continue;
        }
        let numero = boites.len() as u32 + 1;
        let mut boite = (usize::MAX, usize::MAX, 0usize, 0usize);
        etiquettes[depart] = numero;
        pile.push(depart);
        while let Some(k) = pile.pop() {
            let (x, y) = (k % w, k / w);
            if masque[k] == 1 {
                boite = (
                    boite.0.min(x),
                    boite.1.min(y),
                    boite.2.max(x),
                    boite.3.max(y),
                );
            }
            for dy in [-1i64, 0, 1] {
                for dx in [-1i64, 0, 1] {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let v = ny as usize * w + nx as usize;
                    if grossi[v] == 1 && etiquettes[v] == 0 {
                        etiquettes[v] = numero;
                        pile.push(v);
                    }
                }
            }
        }
        boites.push(boite);
    }
    let mut zones: Vec<Zone> = boites
        .into_iter()
        .filter(|b| b.0 != usize::MAX)
        .map(|(x0, y0, x1, y1)| {
            (
                x0 as i32 + origine.0,
                y0 as i32 + origine.1,
                (x1 - x0 + 1) as i32,
                (y1 - y0 + 1) as i32,
            )
        })
        .filter(|z| z.2 as i64 * z.3 as i64 >= AIRE_MIN)
        .collect();
    zones.sort_by_key(|z| -(z.2 as i64 * z.3 as i64));
    Ok(Ecart { pct, zones })
}

/// Les zones à ne jamais compter comme un changement : la barre GNOME du haut (son horloge tourne).
pub fn zones_ignorees(largeur: i32) -> Vec<Zone> {
    vec![(0, 0, largeur, 32)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unie(w: u32, h: u32, c: [u8; 3]) -> Image {
        Image {
            w,
            h,
            rgb: c
                .iter()
                .copied()
                .cycle()
                .take((w * h * 3) as usize)
                .collect(),
        }
    }

    fn pixel(img: &Image, x: u32, y: u32) -> [u8; 3] {
        let k = ((y * img.w + x) * 3) as usize;
        [img.rgb[k], img.rgb[k + 1], img.rgb[k + 2]]
    }

    #[test]
    fn cadrage_comme_l_ancien_outil() {
        let ecran = (2560, 1440);
        // Fenêtre active à l'échelle 1.
        let c = cadrer(ecran, (0, 0), &Mode::Fenetre, Some((874, 418, 812, 604))).expect("fenêtre");
        assert_eq!(
            c,
            Cadrage {
                boite: (874, 418, 1686, 1022),
                origine: (874, 418),
                echelle: 1.0
            }
        );
        // Fenêtre plus large que 1 920 px : réduite.
        let c = cadrer(ecran, (0, 0), &Mode::Fenetre, Some((0, 32, 2560, 1341))).expect("large");
        assert_eq!(c.boite, (0, 32, 2560, 1373));
        assert_eq!(c.echelle, 0.75);
        // Sans fenêtre (ou trop petite) : l'écran entier, 1 920 px au plus.
        let c = cadrer(ecran, (0, 0), &Mode::Fenetre, None).expect("sans fenêtre");
        assert_eq!(
            c,
            Cadrage {
                boite: (0, 0, 2560, 1440),
                origine: (0, 0),
                echelle: 0.75
            }
        );
        let c = cadrer(ecran, (0, 0), &Mode::Fenetre, Some((10, 10, 40, 40))).expect("minuscule");
        assert_eq!(c.boite, (0, 0, 2560, 1440));
        // `--zone` : l'image EST la zone, à l'échelle 1 (jusqu'à 1 920 px de large).
        let c = cadrer((300, 200), (10, 20), &Mode::Zone, None).expect("zone");
        assert_eq!(
            c,
            Cadrage {
                boite: (0, 0, 300, 200),
                origine: (10, 20),
                echelle: 1.0
            }
        );
        // `--apercu` : 1 280 px, donc l'échelle 0,5 sur l'écran du poste ; `--plein` : 0,75.
        assert_eq!(
            cadrer(ecran, (0, 0), &Mode::Apercu, None)
                .expect("aperçu")
                .echelle,
            0.5
        );
        assert_eq!(
            cadrer(ecran, (0, 0), &Mode::Plein, None)
                .expect("plein")
                .echelle,
            0.75
        );
    }

    #[test]
    fn tuile_et_autour() {
        let ecran = (2560, 1440);
        let c = cadrer(ecran, (0, 0), &Mode::Tuile((2, 2), 3), None).expect("tuile");
        assert_eq!(
            c,
            Cadrage {
                boite: (0, 720, 1280, 1440),
                origine: (0, 720),
                echelle: 1.0
            }
        );
        let c = cadrer(ecran, (0, 0), &Mode::Tuile((2, 2), 4), None).expect("tuile");
        assert_eq!(c.origine, (1280, 720));
        assert_eq!(
            cadrer(ecran, (0, 0), &Mode::Tuile((2, 2), 5), None),
            Err("--tuile 2x2 : numéro 1…4".into())
        );
        // Autour d'un point : 1 200×600 par défaut, glissé pour rester dans l'écran.
        let c =
            cadrer(ecran, (0, 0), &Mode::Autour((1400, 900), (1200, 600)), None).expect("autour");
        assert_eq!(
            c,
            Cadrage {
                boite: (800, 600, 2000, 1200),
                origine: (800, 600),
                echelle: 1.0
            }
        );
        let c = cadrer(ecran, (0, 0), &Mode::Autour((10, 10), (1200, 600)), None).expect("coin");
        assert_eq!(c.boite, (0, 0, 1200, 600));
        let c = cadrer(
            ecran,
            (0, 0),
            &Mode::Autour((2550, 1430), (1200, 600)),
            None,
        )
        .expect("coin bas");
        assert_eq!(c.boite, (1360, 840, 2560, 1440));
    }

    #[test]
    fn marque_numerotee_dans_l_image() {
        let mut img = unie(200, 100, [255, 255, 255]);
        marquer(
            &mut img,
            1.0,
            (1000, 500),
            &[Marque {
                numero: 12,
                boite: (1040, 540, 80, 30),
            }],
        );
        // Contour orange aux quatre coins de la boîte (40,40)-(120,70).
        for (x, y) in [(40, 40), (120, 40), (40, 70), (120, 70), (80, 40), (40, 55)] {
            assert_eq!(pixel(&img, x, y), ORANGE, "contour en {x},{y}");
        }
        // Étiquette au-dessus du coin haut-gauche : aplat orange, chiffres noirs dedans.
        assert_eq!(pixel(&img, 40, 40 - HAUT_ETIQUETTE as u32), ORANGE);
        let noirs = (0..largeur_etiquette(12) as u32)
            .flat_map(|i| {
                (0..HAUT_ETIQUETTE as u32).map(move |j| (40 + i, 40 - HAUT_ETIQUETTE as u32 + j))
            })
            .filter(|(x, y)| pixel(&img, *x, *y) == [0, 0, 0])
            .count();
        assert!(noirs > 40, "chiffres dessinés : {noirs} pixels noirs");
        // L'intérieur de la boîte n'est pas touché.
        assert_eq!(pixel(&img, 80, 55), [255, 255, 255]);
        // Boîte collée en haut : l'étiquette passe dans la boîte, rien hors de l'image, pas de panique.
        let mut haut = unie(60, 40, [255, 255, 255]);
        marquer(
            &mut haut,
            0.5,
            (0, 0),
            &[Marque {
                numero: 7,
                boite: (-10, 0, 300, 200),
            }],
        );
        assert_eq!(pixel(&haut, 1, 1), ORANGE);
    }

    #[test]
    fn deux_chiffres_differents_ne_se_ressemblent_pas() {
        for (a, ga) in CHIFFRES.iter().enumerate() {
            for (b, gb) in CHIFFRES.iter().enumerate().skip(a + 1) {
                assert_ne!(ga, gb, "{a} et {b}");
            }
        }
        assert_eq!(largeur_etiquette(7), 14);
        assert_eq!(largeur_etiquette(123), 38);
    }

    #[test]
    fn comparaison_pourcentage_et_zones() {
        let avant = unie(400, 300, [255, 255, 255]);
        let mut apres = avant.clone();
        // Deux zones changées, loin l'une de l'autre : 20×10 et 12×18.
        for (x0, y0, l, h) in [(50u32, 60u32, 20u32, 10u32), (300, 200, 12, 18)] {
            for y in y0..y0 + h {
                for x in x0..x0 + l {
                    let k = ((y * 400 + x) * 3) as usize;
                    apres.rgb[k..k + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        let e = comparer(&avant, &apres, &[], (1000, 500)).expect("comparables");
        assert_eq!(
            e.zones,
            vec![(1300, 700, 12, 18), (1050, 560, 20, 10)],
            "écran, la plus grande d'abord"
        );
        assert_eq!(
            e.pct,
            ((100.0 * (200.0 + 216.0) / 120_000.0) * 100.0f64).round() / 100.0
        );
        // Deux pixels voisins d'une même zone (à moins de 15 px) : une seule zone.
        let mut voisins = avant.clone();
        for (x0, y0) in [(100u32, 100u32), (112, 100)] {
            for y in y0..y0 + 8 {
                for x in x0..x0 + 8 {
                    let k = ((y * 400 + x) * 3) as usize;
                    voisins.rgb[k..k + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        let e = comparer(&avant, &voisins, &[], (0, 0)).expect("comparables");
        assert_eq!(e.zones, vec![(100, 100, 20, 8)]);
        // Rien n'a changé ; le bruit (moins de 60 px²) n'est pas une zone ; une zone exclue ne compte pas.
        assert_eq!(
            comparer(&avant, &avant, &[], (0, 0)).expect("mêmes"),
            Ecart {
                pct: 0.0,
                zones: vec![]
            }
        );
        let mut bruit = avant.clone();
        bruit.rgb[0..3].copy_from_slice(&[0, 0, 0]);
        assert!(comparer(&avant, &bruit, &[], (0, 0))
            .expect("bruit")
            .zones
            .is_empty());
        let e = comparer(&avant, &apres, &[(1000, 500, 400, 100)], (1000, 500)).expect("exclusion");
        assert_eq!(
            e.zones,
            vec![(1300, 700, 12, 18)],
            "la zone du haut est exclue"
        );
        // Tailles différentes : erreur, jamais une comparaison fausse.
        assert!(comparer(&avant, &unie(10, 10, [0, 0, 0]), &[], (0, 0)).is_err());
    }

    #[test]
    fn echelle_et_relecture_png() {
        let img = unie(200, 100, [10, 20, 30]);
        let r = a_l_echelle(&img, 0.5);
        assert_eq!((r.w, r.h), (100, 50));
        assert_eq!(pixel(&r, 10, 10), [10, 20, 30]);
        assert_eq!(a_l_echelle(&img, 1.0).w, 200, "jamais agrandie");
        let grand = redimensionner(&img, 600, 300, true);
        assert_eq!((grand.w, grand.h), (600, 300));
        let t = tempfile::tempdir().expect("tmp");
        let p = t.path().join("x.png");
        std::fs::write(&p, crate::pixels::png(&img).expect("png")).expect("écrit");
        let relu = lire_png(&p).expect("relu");
        assert_eq!((relu.w, relu.h, relu.rgb), (200, 100, img.rgb));
        assert!(lire_png(&t.path().join("absent.png")).is_err());
    }
}
