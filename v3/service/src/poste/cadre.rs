//! Le cadre : le signal donné à l'utilisateur qu'un agent tient son écran.
//!
//! Cinq fenêtres X11 sans toolkit (x11rb), posées par le service tant qu'une réservation dure :
//! quatre bandes de [`BORD`] px autour de la zone de travail (`_NET_WORKAREA` : sous la barre du haut, au-dessus du
//! dock) et une étiquette qui nomme l'agent, dans la barre du haut (en bas de la zone de travail s'il n'y a pas de
//! barre). Orange quand l'agent pilote, en tirets quand il « réfléchit » (plus d'une minute sans action), ROUGE
//! sous STOP.
//!
//! Chaque fenêtre est `override-redirect` (hors du gestionnaire de fenêtres : jamais focalisable, jamais dans
//! `_NET_CLIENT_LIST` donc ni dans `ecran fenetres` ni dans le modèle), remontée au-dessus de tout chaque seconde,
//! et sa **région d'entrée est vide** (extension Shape) : un clic sur le cadre atteint l'application dessous, et le
//! serveur X lui-même ne la compte pas « sous le point » (`TranslateCoordinates`, `QueryPointer`).
//! Aucun dessin à entretenir : la couleur est le fond de la fenêtre, le texte un pixmap de fond, les tirets une
//! forme (Shape) — le serveur redessine seul. Le trait plein est AUSSI une forme (un rectangle), jamais une forme
//! retirée : GNOME Shell garderait les tirets à l'écran ([`forme`]).
//!
//! Même contrat que `pilote-ecran/cadre.py` : titre « Claude pilote l'écran » (filtré par le modèle et la veille),
//! mêmes textes d'étiquette, même géométrie, même fichier `pret`. Il n'existe aucun moyen de le désactiver.
//! Les captures prises pour le texte lu et pour Qwen sont nettoyées du cadre ([`effacer`]).
//!
//! « Au-dessus de tout » : les fenêtres du cadre sont remontées chaque seconde dans l'ordre du serveur X. Mesuré au
//! banc le 12/11/2026 (mutter 46) : le compositeur n'applique à l'IMAGE un changement d'ordre entre fenêtres hors
//! gestionnaire qu'au prochain changement d'ordre des fenêtres d'applis — d'ici là, une fenêtre surplombante née
//! après le cadre (menu, bulle) le recouvre là où elle le croise. Sans gravité : le cadre ne capte rien, et une
//! capture nettoyée ([`effacer`]) n'y perd qu'un liseré.
//!
//! Les deux autres zones de l'écran ont chacune LEUR cadre (01-conception § 2 ter) : un trait fin BLEU autour de la
//! barre du haut et autour du dock — celui-ci à la taille réelle du dock, relue chaque seconde : il s'allonge et
//! raccourcit avec lui. Bleu = « l'agent n'y va que s'il le vise exprès » ; il passe à l'ORANGE quelques secondes
//! quand l'agent y agit, au rouge sous STOP. Mêmes fenêtres que le cadre : hors gestionnaire, région d'entrée vide.

use std::sync::{Mutex, OnceLock};

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux,
    ConnectionExt as _, CreateGCAux, CreateWindowAux, ImageFormat, MapState, PropMode, Rectangle,
    StackMode, VisualClass, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use ecran_commun::ZoneEcran;

use crate::entrees::ConnexionX;

/// Épaisseur du trait (`cadre.py:BORD`).
pub const BORD: i32 = 6;
pub const ORANGE: [u8; 3] = [240, 138, 36];
pub const ROUGE: [u8; 3] = [217, 38, 38];
/// Le cadre d'une zone que l'agent ne touche que s'il la vise exprès (barre du haut, dock).
pub const BLEU: [u8; 3] = [53, 132, 228];
/// Épaisseur du trait d'un cadre de zone.
pub const BORD_ZONE: i32 = 3;
/// Couleur du texte de l'étiquette (`cadre.py` : `QColor(12, 12, 12)`).
const ENCRE: [u8; 3] = [12, 12, 12];
/// Le titre des fenêtres du cadre : `main.rs:est_cadre`, `veille.py` et l'ancien `ecran.py` le filtrent par ce nom.
pub const TITRE: &str = "Claude pilote l'écran";
/// `WM_CLASS` des fenêtres du cadre principal, et des cadres de la barre et du dock.
const CLASSE_CADRE: &[u8] = b"pilote-ecran-cadre\0Pilote-ecran-cadre\0";
const CLASSE_BARRE: &[u8] = b"pilote-ecran-zone-barre\0Pilote-ecran-zone\0";
const CLASSE_DOCK: &[u8] = b"pilote-ecran-zone-dock\0Pilote-ecran-zone\0";
/// Taille du texte de l'étiquette, en points (11 pt gras dans l'ancien cadre).
const TAILLE_TEXTE: f32 = 11.0;
/// Tirets du mode « réfléchit » : plein, vide (le trait `DashLine` de Qt pour une épaisseur de 6).
const TIRET: i32 = 24;
const VIDE: i32 = 12;
/// Polices essayées pour l'étiquette, dans l'ordre (la première lisible sert).
const POLICES: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSansBold.ttf",
];

/// Ce que dit le cadre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// L'agent agit : trait plein orange.
    Pilote,
    /// Plus d'une minute sans action : tirets orange, garde-fou toujours armé.
    Reflechit,
    /// STOP : rouge.
    Arret,
}

impl Mode {
    pub fn nom(self) -> &'static str {
        match self {
            Mode::Pilote => "pilote",
            Mode::Reflechit => "reflechit",
            Mode::Arret => "arret",
        }
    }

    pub fn couleur(self) -> [u8; 3] {
        if self == Mode::Arret {
            ROUGE
        } else {
            ORANGE
        }
    }
}

/// Un rectangle en pixels écran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn nouveau(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }

    pub fn tableau(&self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }
}

/// Le nom de l'agent tel qu'il est écrit sur l'étiquette : lettres, chiffres, `-_.` et espaces, 24 caractères au
/// plus (un nom de réservation est un texte libre : rien d'autre ne va à l'écran).
pub fn nom_affiche(agent: &str) -> String {
    let n: String = agent
        .chars()
        .filter(|c| c.is_alphanumeric() || "-_. ".contains(*c))
        .take(24)
        .collect();
    let n = n.trim().to_string();
    if n.is_empty() {
        "?".into()
    } else {
        n
    }
}

/// Ce qui a déclenché l'arrêt, d'après la raison écrite dans `stop` : l'étiquette rouge le dit à l'utilisateur (l'ancien
/// cadre ne connaissait que la souris ; la vigie arrête aussi sur un clic, la molette, le clavier).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Souris,
    Clic,
    Molette,
    Clavier,
    /// Un arrêt posé autrement (cadre non réarmé, essai…).
    Autre,
}

/// La cause lue dans une raison d'arrêt (`[vigie] clic de l'utilisateur à …`, `[cadre] souris bougée par l'utilisateur …`).
pub fn cause_de(raison: &str) -> Cause {
    let r = raison.to_lowercase();
    if r.contains("clic de l'utilisateur") {
        Cause::Clic
    } else if r.contains("molette de l'utilisateur") {
        Cause::Molette
    } else if r.contains("frappe de l'utilisateur") {
        Cause::Clavier
    } else if r.contains("souris") {
        Cause::Souris
    } else {
        Cause::Autre
    }
}

/// Le texte de l'étiquette (`cadre.py:paintEvent`, au mot près pour les trois textes de l'ancien cadre).
pub fn texte_etiquette(mode: Mode, agent: &str, cause: Cause) -> String {
    let agent = nom_affiche(agent);
    match mode {
        Mode::Arret => match cause {
            Cause::Souris => format!("ARRÊT — tu as bougé la souris, {agent} lâche l'écran"),
            Cause::Clic => format!("ARRÊT — tu as cliqué, {agent} lâche l'écran"),
            Cause::Molette => format!("ARRÊT — tu as tourné la molette, {agent} lâche l'écran"),
            Cause::Clavier => format!("ARRÊT — tu as tapé au clavier, {agent} lâche l'écran"),
            Cause::Autre => format!("ARRÊT — {agent} est arrêté et lâche l'écran"),
        },
        Mode::Reflechit => format!(
            "{} RÉFLÉCHIT — l'écran reste à lui, bouge la souris pour l'arrêter",
            agent.to_uppercase()
        ),
        Mode::Pilote => format!(
            "{} PILOTE L'ÉCRAN — bouge la souris pour l'arrêter",
            agent.to_uppercase()
        ),
    }
}

/// Où va chaque fenêtre du cadre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Haut, bas, gauche, droite.
    pub bandes: [Rect; 4],
    pub etiquette: Rect,
}

/// (x, y, hauteur) de l'étiquette (`commun.position_etiquette`) : dans la barre du haut, à gauche de l'horloge ;
/// sans barre (20 px ou moins), en bas de la zone de travail.
pub fn position_etiquette(haut_barre: i32, bas_travail: i32) -> (i32, i32, i32) {
    if haut_barre >= 20 {
        (120, 0, haut_barre)
    } else {
        (120, bas_travail - 36, 32)
    }
}

/// La géométrie du cadre autour de la zone de travail, bornée à l'écran.
pub fn plan(zone: Rect, ecran: (i32, i32), largeur_etiquette: i32) -> Plan {
    let b = BORD.min(zone.w / 2).min(zone.h / 2).max(1);
    let (ex, ey, eh) = position_etiquette(zone.y, zone.y + zone.h);
    let ex = ex.min((ecran.0 - 40).max(0));
    Plan {
        bandes: [
            Rect::nouveau(zone.x, zone.y, zone.w, b),
            Rect::nouveau(zone.x, zone.y + zone.h - b, zone.w, b),
            Rect::nouveau(zone.x, zone.y + b, b, (zone.h - 2 * b).max(1)),
            Rect::nouveau(zone.x + zone.w - b, zone.y + b, b, (zone.h - 2 * b).max(1)),
        ],
        etiquette: Rect::nouveau(
            ex,
            ey.max(0),
            largeur_etiquette.clamp(1, (ecran.0 - ex).max(1)),
            eh.max(1),
        ),
    }
}

/// Les tirets d'une bande de `w`×`h` px (le long de son grand côté), en coordonnées de la bande.
pub fn tirets(w: i32, h: i32) -> Vec<Rectangle> {
    let horizontal = w >= h;
    let longueur = if horizontal { w } else { h };
    let mut v = vec![];
    let mut debut = 0;
    while debut < longueur {
        let l = TIRET.min(longueur - debut);
        v.push(if horizontal {
            Rectangle {
                x: debut as i16,
                y: 0,
                width: l as u16,
                height: h.max(1) as u16,
            }
        } else {
            Rectangle {
                x: 0,
                y: debut as i16,
                width: w.max(1) as u16,
                height: l as u16,
            }
        });
        debut += TIRET + VIDE;
    }
    v
}

/// La forme (Shape, contour) d'une bande de `w`×`h` px dans ce mode : les tirets quand l'agent réfléchit, sinon UN
/// rectangle qui couvre toute la bande — jamais « pas de forme ».
///
/// Pourquoi pas simplement retirer la forme (`shape_mask(SET, BOUNDING, NONE)`) pour revenir au trait plein : mutter 46
/// (le compositeur de GNOME Shell) tient, pour une fenêtre découpée, un MASQUE tiré de sa forme ; quand la forme est
/// retirée il garde l'ancien masque (`update_shape_region` ne refait le masque que si la fenêtre a encore une forme).
/// Le cadre restait donc en tirets à l'écran après « réfléchit » alors que le serveur X ne lui voyait plus aucune forme
/// (défaut 1 du 12/11). Un rectangle plein, lui, est une forme : mutter refait son masque, plein. Une fenêtre hors
/// gestionnaire n'est pas « décorée » : mutter garde ce rectangle tel quel au lieu de l'ignorer.
pub fn forme(mode: Mode, w: i32, h: i32) -> Vec<Rectangle> {
    if mode == Mode::Reflechit {
        tirets(w, h)
    } else {
        vec![Rectangle {
            x: 0,
            y: 0,
            width: w.clamp(1, 32767) as u16,
            height: h.clamp(1, 32767) as u16,
        }]
    }
}

/// Le cadre voulu pour une zone hors zone de travail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CadreZone {
    pub zone: ZoneEcran,
    /// La boîte de la zone à l'écran (le dock : sa taille réelle).
    pub boite: Rect,
    /// L'agent y agit en ce moment : orange.
    pub allumee: bool,
}

/// La couleur du cadre d'une zone : rouge sous STOP, orange quand l'agent y agit, bleu sinon.
pub fn couleur_zone(mode: Mode, allumee: bool) -> [u8; 3] {
    if mode == Mode::Arret {
        ROUGE
    } else if allumee {
        ORANGE
    } else {
        BLEU
    }
}

/// Les quatre bandes (haut, bas, gauche, droite) du cadre d'une zone, DANS sa boîte, bornées à l'écran.
/// `None` : boîte vide ou hors de l'écran.
pub fn bandes_zone(boite: Rect, ecran: (i32, i32)) -> Option<[Rect; 4]> {
    let x0 = boite.x.max(0);
    let y0 = boite.y.max(0);
    let x1 = (boite.x + boite.w).min(ecran.0);
    let y1 = (boite.y + boite.h).min(ecran.1);
    let (w, h) = (x1 - x0, y1 - y0);
    if w < 2 || h < 2 {
        return None;
    }
    let b = BORD_ZONE.min(w / 2).min(h / 2).max(1);
    Some([
        Rect::nouveau(x0, y0, w, b),
        Rect::nouveau(x0, y1 - b, w, b),
        Rect::nouveau(x0, y0 + b, b, (h - 2 * b).max(1)),
        Rect::nouveau(x1 - b, y0 + b, b, (h - 2 * b).max(1)),
    ])
}

/// Un texte dessiné : couverture (0 à 255) par pixel, ligne par ligne.
pub struct Texte {
    pub w: u32,
    pub h: u32,
    pub couverture: Vec<u8>,
}

/// Dessine `texte` sur une ligne de `hauteur` px avec la première police lisible de [`POLICES`]. La police est lue
/// pour ce dessin puis lâchée, et seuls les glyphes du texte sont tracés (ab_glyph lit les contours à la demande :
/// moins d'un Mo, contre 19 Mo de mémoire résidente quand toute la police était analysée — le service vit sous un
/// plafond de 300 Mo).
pub fn dessiner_texte(texte: &str, hauteur: u32) -> Option<Texte> {
    use ab_glyph::{Font, FontRef, ScaleFont};
    let octets = POLICES.iter().find_map(|p| std::fs::read(p).ok())?;
    let police = FontRef::try_from_slice(&octets).ok()?;
    let echelle = police.pt_to_px_scale(TAILLE_TEXTE)?;
    let p = police.as_scaled(echelle);
    let glyphes: Vec<ab_glyph::GlyphId> = texte.chars().map(|c| police.glyph_id(c)).collect();
    let mut largeur = 0.0f32;
    let mut precedent: Option<ab_glyph::GlyphId> = None;
    for id in &glyphes {
        if let Some(avant) = precedent {
            largeur += p.kern(avant, *id);
        }
        largeur += p.h_advance(*id);
        precedent = Some(*id);
    }
    let w = largeur.ceil().clamp(1.0, 4096.0) as u32;
    let h = hauteur.max(1);
    // Ligne de base : le texte (montée + descente, celle-ci négative) centré dans la hauteur.
    let base = ((h as f32 + p.ascent() + p.descent()) / 2.0).round();
    let mut couverture = vec![0u8; (w * h) as usize];
    let mut plume = 0.0f32;
    let mut precedent: Option<ab_glyph::GlyphId> = None;
    for id in glyphes {
        if let Some(avant) = precedent {
            plume += p.kern(avant, id);
        }
        let glyphe = id.with_scale_and_position(echelle, ab_glyph::point(plume, base));
        if let Some(contour) = police.outline_glyph(glyphe) {
            let boite = contour.px_bounds();
            contour.draw(|x, y, c| {
                let (px, py) = (boite.min.x as i32 + x as i32, boite.min.y as i32 + y as i32);
                if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                    let i = (py as u32 * w + px as u32) as usize;
                    let v = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                    couverture[i] = couverture[i].max(v);
                }
            });
        }
        plume += p.h_advance(id);
        precedent = Some(id);
    }
    Some(Texte { w, h, couverture })
}

// ---------------------------------------------------------------------------------------------------------------
// Ce que le cadre occupe à l'écran, pour que les captures (texte lu, Qwen) ne le prennent pas pour du contenu.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Genre {
    Gauche,
    Droite,
    Haut,
    Bas,
    Etiquette,
}

fn affiches() -> &'static Mutex<Vec<(Rect, Genre)>> {
    static A: OnceLock<Mutex<Vec<(Rect, Genre)>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(vec![]))
}

/// Publie (ou retire, avec `None`) les rectangles occupés par le cadre et par les cadres des zones.
fn publier(p: Option<&Plan>, zones: &[[Rect; 4]]) {
    let mut a = affiches().lock().unwrap_or_else(|e| e.into_inner());
    a.clear();
    if let Some(p) = p {
        a.extend(ordre_d_effacement_zones(zones));
        a.extend(ordre_d_effacement(p));
    }
}

/// Les cadres des zones s'effacent AVANT le cadre principal : l'étiquette, posée dans la barre du haut, recopie la
/// colonne qui la précède — elle doit déjà être nettoyée du trait de la barre. Côtés d'abord, puis haut et bas.
fn ordre_d_effacement_zones(zones: &[[Rect; 4]]) -> Vec<(Rect, Genre)> {
    let mut v = vec![];
    for b in zones {
        v.push((b[2], Genre::Gauche));
        v.push((b[3], Genre::Droite));
    }
    for b in zones {
        v.push((b[0], Genre::Haut));
        v.push((b[1], Genre::Bas));
    }
    v
}

/// L'ordre compte : les côtés d'abord, puis l'étiquette, puis le haut et le bas — qui recopient des lignes déjà
/// nettoyées dans les coins et, sans barre du haut, sous l'étiquette (elle touche alors la bande du bas).
fn ordre_d_effacement(p: &Plan) -> Vec<(Rect, Genre)> {
    vec![
        (p.bandes[2], Genre::Gauche),
        (p.bandes[3], Genre::Droite),
        (p.etiquette, Genre::Etiquette),
        (p.bandes[0], Genre::Haut),
        (p.bandes[1], Genre::Bas),
    ]
}

/// Retire le cadre d'une capture d'écran RGB (`w`×`h`, origine écran `ox`,`oy`) : chaque bande est recouverte par
/// la ligne (ou la colonne) de l'écran qui la borde vers l'intérieur, l'étiquette par la colonne qui la précède —
/// le fond voisin, jamais un contenu inventé. Sans cadre affiché, ou hors de la capture : rien.
pub fn effacer(rgb: &mut [u8], w: u32, h: u32, ox: i32, oy: i32) {
    let zones = affiches().lock().unwrap_or_else(|e| e.into_inner()).clone();
    effacer_zones(rgb, w, h, ox, oy, &zones);
}

fn effacer_zones(rgb: &mut [u8], w: u32, h: u32, ox: i32, oy: i32, zones: &[(Rect, Genre)]) {
    let (w, h) = (w as i32, h as i32);
    if rgb.len() < (w * h * 3) as usize {
        return;
    }
    for (r, genre) in zones {
        let (x0, y0) = ((r.x - ox).max(0), (r.y - oy).max(0));
        let (x1, y1) = ((r.x + r.w - ox).min(w), (r.y + r.h - oy).min(h));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        // La ligne ou la colonne source, en coordonnées image ; hors de la capture : on ne sait pas, rien n'est touché.
        let (ligne, colonne) = match genre {
            Genre::Haut => (Some(r.y + r.h - oy), None),
            Genre::Bas => (Some(r.y - 1 - oy), None),
            Genre::Gauche => (None, Some(r.x + r.w - ox)),
            Genre::Droite => (None, Some(r.x - 1 - ox)),
            Genre::Etiquette => {
                let avant = r.x - 1 - ox;
                (
                    None,
                    Some(if (0..w).contains(&avant) {
                        avant
                    } else {
                        r.x + r.w - ox
                    }),
                )
            }
        };
        if ligne.is_some_and(|l| !(0..h).contains(&l)) || colonne.is_some_and(|c| !(0..w).contains(&c)) {
            continue;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let (sx, sy) = (colonne.unwrap_or(x), ligne.unwrap_or(y));
                let (s, d) = (((sy * w + sx) * 3) as usize, ((y * w + x) * 3) as usize);
                rgb.copy_within(s..s + 3, d);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les fenêtres.

/// Ce qui est affiché en ce moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vue {
    pub mode: Mode,
    pub agent: String,
    pub zone: Rect,
    pub plan: Plan,
    pub texte: String,
    /// Haut, bas, gauche, droite, étiquette.
    pub fenetres: [u32; 5],
}

/// Le cadre d'une zone tel qu'il est affiché.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneVue {
    pub zone: ZoneEcran,
    pub boite: Rect,
    pub couleur: [u8; 3],
    pub bandes: [Rect; 4],
    /// Haut, bas, gauche, droite.
    pub fenetres: [u32; 4],
}

/// Le cadre sur un affichage : une connexion X11 bornée, et ses fenêtres quand il est affiché.
pub struct Cadre {
    x: ConnexionX,
    /// Le visuel des fenêtres du cadre. De préférence ARGB 32 bits (présent dès qu'un compositeur tourne) : mutter
    /// n'ajoute pas d'ombre portée autour d'une fenêtre à canal alpha — mesuré au banc : avec le visuel de la
    /// racine, chaque bande de 6 px traînait une ombre de ~14 px sur le contenu voisin. À défaut, celui de la racine.
    profondeur: u8,
    visuel: u32,
    palette: u32,
    argb: bool,
    /// Octets par pixel d'une image `ZPixmap` à cette profondeur, si le visuel est en vraies couleurs 0xRRGGBB
    /// (sinon l'étiquette est écrite avec la police du serveur).
    octets_par_pixel: Option<usize>,
    vue: Option<Vue>,
    /// Les cadres des zones (barre du haut, dock) affichés avec le cadre principal.
    zones: Vec<ZoneVue>,
}

fn err<E: std::fmt::Display>(quoi: &'static str) -> impl Fn(E) -> String {
    move |e| format!("cadre ({quoi}) : {e}")
}

impl Cadre {
    /// Ouvre la connexion du cadre sur CET affichage (jamais un autre) et vérifie l'extension Shape (région
    /// d'entrée vide : sans elle le cadre capterait les clics — on refuse plutôt).
    pub fn ouvrir(display: Option<&str>) -> Result<Self, String> {
        let x = ConnexionX::ouvrir(display)?;
        let version = x
            .conn()
            .shape_query_version()
            .map_err(err("extension Shape"))?
            .reply()
            .map_err(|e| format!("cadre : extension Shape absente ({e}) — le cadre capterait les clics"))?;
        if (version.major_version, version.minor_version) < (1, 1) {
            return Err(format!(
                "cadre : extension Shape {}.{} sans région d'entrée — le cadre capterait les clics",
                version.major_version, version.minor_version
            ));
        }
        let setup = x.conn().setup();
        let ecran = setup
            .roots
            .iter()
            .find(|r| r.root == x.racine)
            .ok_or("cadre : écran X11 introuvable")?;
        let rvb = |v: &x11rb::protocol::xproto::Visualtype| {
            v.class == VisualClass::TRUE_COLOR
                && v.red_mask == 0xff0000
                && v.green_mask == 0xff00
                && v.blue_mask == 0xff
        };
        let alpha = ecran
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| rvb(v))
            .map(|v| v.visual_id);
        let (profondeur, visuel, argb, vraies_couleurs) = match alpha {
            Some(v) => (32u8, v, true, true),
            None => (
                ecran.root_depth,
                ecran.root_visual,
                false,
                ecran
                    .allowed_depths
                    .iter()
                    .flat_map(|d| d.visuals.iter())
                    .find(|v| v.visual_id == ecran.root_visual)
                    .is_some_and(rvb),
            ),
        };
        let octets_par_pixel = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == profondeur)
            .map(|f| usize::from(f.bits_per_pixel / 8))
            .filter(|n| vraies_couleurs && (*n == 4 || *n == 3))
            .filter(|_| setup.image_byte_order == x11rb::protocol::xproto::ImageOrder::LSB_FIRST);
        let (racine, palette_racine) = (ecran.root, ecran.default_colormap);
        let palette = if argb {
            // Un visuel autre que celui de la racine veut sa propre palette.
            let p = x.conn().generate_id().map_err(err("identifiant"))?;
            x.conn()
                .create_colormap(ColormapAlloc::NONE, p, racine, visuel)
                .map_err(err("palette"))?
                .check()
                .map_err(err("palette"))?;
            p
        } else {
            palette_racine
        };
        Ok(Cadre {
            x,
            profondeur,
            visuel,
            palette,
            argb,
            octets_par_pixel,
            vue: None,
            zones: vec![],
        })
    }

    /// Borne toutes les attentes du serveur X jusqu'à `limite`.
    pub fn borner(&self, limite: std::time::Instant) {
        self.x.borner(Some(limite));
    }

    pub fn pointeur(&self) -> Result<(i32, i32), String> {
        self.x.pointeur()
    }

    pub fn vue(&self) -> Option<&Vue> {
        self.vue.as_ref()
    }

    /// Les cadres des zones affichés en ce moment.
    pub fn zones_vues(&self) -> &[ZoneVue] {
        &self.zones
    }

    /// Les trois zones de l'écran à l'instant (`_NET_WORKAREA` relu) ; `dock` rend la boîte réelle du dock dans sa
    /// bande, si elle est connue (arbre de gnome-shell).
    pub fn zones_de_l_ecran(
        &self,
        dock: impl FnOnce(crate::agir::Boite) -> Option<crate::agir::Boite>,
    ) -> Result<crate::x11::Zones, String> {
        let travail = crate::x11::zone_de_travail(&self.x)?;
        let z0 = crate::x11::calculer_zones(self.x.largeur, self.x.hauteur, travail, None);
        let lu = z0.dock.and_then(dock);
        Ok(match lu {
            Some(_) => crate::x11::calculer_zones(self.x.largeur, self.x.hauteur, travail, lu),
            None => z0,
        })
    }

    /// Le bureau courant, le nombre de bureaux et la fenêtre active (0 : aucune).
    pub fn bureaux(&self) -> Result<(Option<u32>, Option<u32>, u32), String> {
        let (courant, nombre) = crate::x11::bureaux(&self.x)?;
        Ok((courant, nombre, crate::x11::fenetre_active(&self.x).unwrap_or(0)))
    }

    /// La zone de travail (`_NET_WORKAREA` du bureau courant) ; sans gestionnaire de fenêtres : tout l'écran.
    pub fn zone_de_travail(&self) -> Result<Rect, String> {
        let ecran = Rect::nouveau(0, 0, self.x.largeur, self.x.hauteur);
        let lire = |nom: &'static str, n: u32| -> Result<Vec<u32>, String> {
            let a = self.x.atome(nom)?;
            Ok(self
                .x
                .conn()
                .get_property(false, self.x.racine, a, AtomEnum::CARDINAL, 0, n)
                .map_err(err("zone de travail"))?
                .reply()
                .map_err(err("zone de travail"))?
                .value32()
                .map(|v| v.collect())
                .unwrap_or_default())
        };
        let bureau = lire("_NET_CURRENT_DESKTOP", 1)?.first().copied().unwrap_or(0) as usize;
        let zones = lire("_NET_WORKAREA", 4 * 64)?;
        let quadruplets = zones.as_chunks::<4>().0;
        let z = quadruplets.get(bureau).or_else(|| quadruplets.first());
        Ok(match z {
            Some(&[x, y, w, h]) if w >= 64 && h >= 64 => Rect::nouveau(
                x as i32,
                y as i32,
                (w as i32).min(ecran.w - x as i32),
                (h as i32).min(ecran.h - y as i32),
            ),
            _ => ecran,
        })
    }

    fn pixel(&self, c: [u8; 3]) -> Result<u32, String> {
        if self.argb {
            // Opaque : alpha plein, couleurs telles quelles.
            return Ok(0xff00_0000 | u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2]));
        }
        let k = |v: u8| u16::from(v) * 257;
        Ok(self
            .x
            .conn()
            .alloc_color(self.palette, k(c[0]), k(c[1]), k(c[2]))
            .map_err(err("couleur"))?
            .reply()
            .map_err(err("couleur"))?
            .pixel)
    }

    /// Crée une fenêtre du cadre : hors gestionnaire, sans entrée, sans événement, nommée. `classe` : l'instance
    /// et la classe X (`WM_CLASS`, terminées par NUL) — le cadre principal et ceux des zones se distinguent par là.
    fn creer(&self, r: Rect, pixel: u32, classe: &[u8]) -> Result<u32, String> {
        let c = self.x.conn();
        let w = c.generate_id().map_err(err("identifiant"))?;
        c.create_window(
            self.profondeur,
            w,
            self.x.racine,
            r.x as i16,
            r.y as i16,
            r.w.clamp(1, 32767) as u16,
            r.h.clamp(1, 32767) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            self.visuel,
            // `border_pixel` et `colormap` sont obligatoires pour un visuel autre que celui du parent.
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(pixel)
                .border_pixel(pixel)
                .colormap(self.palette)
                .save_under(0),
        )
        .map_err(err("création"))?
        .check()
        .map_err(err("création"))?;
        // Région d'entrée VIDE : aucun clic, aucun survol n'atteint le cadre — tout passe à l'application dessous.
        c.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            w,
            0,
            0,
            &[],
        )
        .map_err(err("région d'entrée"))?
        .check()
        .map_err(err("région d'entrée"))?;
        let utf8 = self.x.atome("UTF8_STRING")?;
        c.change_property8(
            PropMode::REPLACE,
            w,
            self.x.atome("_NET_WM_NAME")?,
            utf8,
            TITRE.as_bytes(),
        )
        .map_err(err("titre"))?;
        c.change_property8(
            PropMode::REPLACE,
            w,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"Claude pilote l'ecran",
        )
        .map_err(err("titre"))?;
        c.change_property8(
            PropMode::REPLACE,
            w,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            classe,
        )
        .map_err(err("classe"))?;
        c.change_property32(
            PropMode::REPLACE,
            w,
            self.x.atome("_NET_WM_WINDOW_TYPE")?,
            AtomEnum::ATOM,
            &[self.x.atome("_NET_WM_WINDOW_TYPE_NOTIFICATION")?],
        )
        .map_err(err("type"))?;
        // WM_HINTS : `input = False` (jamais le focus), pour un gestionnaire qui la regarderait quand même.
        c.change_property32(
            PropMode::REPLACE,
            w,
            AtomEnum::WM_HINTS,
            AtomEnum::WM_HINTS,
            &[1, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .map_err(err("indications"))?;
        Ok(w)
    }

    fn placer(&self, w: u32, r: Rect) -> Result<(), String> {
        self.x
            .conn()
            .configure_window(
                w,
                &ConfigureWindowAux::new()
                    .x(r.x)
                    .y(r.y)
                    .width(r.w.clamp(1, 32767) as u32)
                    .height(r.h.clamp(1, 32767) as u32),
            )
            .map_err(err("placement"))?;
        Ok(())
    }

    /// La couleur de fond et la forme (plein ou tirets, voir [`forme`]) d'une bande. Toujours APRÈS `placer` : la
    /// forme est à la taille de la bande, et une forme n'en suit pas seule les changements de taille.
    fn peindre_bande(&self, w: u32, r: Rect, mode: Mode, pixel: u32) -> Result<(), String> {
        let c = self.x.conn();
        c.change_window_attributes(
            w,
            &ChangeWindowAttributesAux::new()
                .background_pixel(pixel)
                .border_pixel(pixel),
        )
        .map_err(err("couleur"))?;
        let quoi = if mode == Mode::Reflechit { "tirets" } else { "trait plein" };
        c.shape_rectangles(
            shape::SO::SET,
            shape::SK::BOUNDING,
            ClipOrdering::UNSORTED,
            w,
            0,
            0,
            &forme(mode, r.w, r.h),
        )
        .map_err(err(quoi))?;
        c.clear_area(false, w, 0, 0, 0, 0).map_err(err("fond"))?;
        Ok(())
    }

    /// Le fond de l'étiquette : la couleur du mode et le texte, dans un pixmap que le serveur redessine seul.
    fn peindre_etiquette(&self, w: u32, r: Rect, mode: Mode, pixel: u32, texte: &str, dessin: Option<&Texte>) -> Result<(), String> {
        let c = self.x.conn();
        let (lw, lh) = (r.w.clamp(1, 4096) as u16, r.h.clamp(1, 512) as u16);
        let pixmap = c.generate_id().map_err(err("identifiant"))?;
        c.create_pixmap(self.profondeur, pixmap, w, lw, lh)
            .map_err(err("pixmap"))?;
        let gc = c.generate_id().map_err(err("identifiant"))?;
        c.create_gc(
            gc,
            pixmap,
            &CreateGCAux::new().foreground(pixel).background(pixel),
        )
        .map_err(err("contexte"))?;
        c.poly_fill_rectangle(
            pixmap,
            gc,
            &[Rectangle {
                x: 0,
                y: 0,
                width: lw,
                height: lh,
            }],
        )
        .map_err(err("fond"))?;
        match (dessin, self.octets_par_pixel) {
            (Some(t), Some(opp)) => {
                // Le texte centré, mêlé au fond selon sa couverture ; envoyé par tranches (requêtes courtes).
                let fond = mode.couleur();
                let dx = (i32::from(lw) - t.w as i32) / 2;
                let lignes_par_envoi = (16_384 / (usize::from(lw) * opp)).clamp(1, usize::from(lh));
                let mut y = 0usize;
                while y < usize::from(lh) {
                    let n = lignes_par_envoi.min(usize::from(lh) - y);
                    let mut data = Vec::with_capacity(n * usize::from(lw) * opp);
                    for ly in y..y + n {
                        for lx in 0..usize::from(lw) {
                            let tx = lx as i32 - dx;
                            let a = if tx >= 0 && (tx as u32) < t.w && (ly as u32) < t.h {
                                u32::from(t.couverture[ly * t.w as usize + tx as usize])
                            } else {
                                0
                            };
                            let mele = |f: u8, e: u8| -> u8 {
                                ((u32::from(f) * (255 - a) + u32::from(e) * a) / 255) as u8
                            };
                            data.push(mele(fond[2], ENCRE[2]));
                            data.push(mele(fond[1], ENCRE[1]));
                            data.push(mele(fond[0], ENCRE[0]));
                            if opp == 4 {
                                data.push(if self.argb { 0xff } else { 0 });
                            }
                        }
                    }
                    c.put_image(
                        ImageFormat::Z_PIXMAP,
                        pixmap,
                        gc,
                        lw,
                        n as u16,
                        0,
                        y as i16,
                        0,
                        self.profondeur,
                        &data,
                    )
                    .map_err(err("texte"))?;
                    y += n;
                }
            }
            _ => {
                // Repli : la police « fixed » du serveur X (Latin-1 ; le tiret long devient un tiret).
                let police = c.generate_id().map_err(err("identifiant"))?;
                if c.open_font(police, b"fixed").is_ok() {
                    let encre = self.pixel(ENCRE)?;
                    let _ = c.change_gc(
                        gc,
                        &x11rb::protocol::xproto::ChangeGCAux::new()
                            .foreground(encre)
                            .background(pixel)
                            .font(police),
                    );
                    let latin: Vec<u8> = texte
                        .chars()
                        .map(|ch| match ch {
                            '—' => b'-',
                            ch if (ch as u32) < 256 => ch as u32 as u8,
                            _ => b'?',
                        })
                        .take(250)
                        .collect();
                    let _ = c.image_text8(pixmap, gc, 14, (i32::from(lh) / 2 + 4) as i16, &latin);
                    let _ = c.close_font(police);
                }
            }
        }
        c.change_window_attributes(w, &ChangeWindowAttributesAux::new().background_pixmap(pixmap))
            .map_err(err("fond"))?;
        c.clear_area(false, w, 0, 0, 0, 0).map_err(err("fond"))?;
        c.free_gc(gc).map_err(err("contexte"))?;
        c.free_pixmap(pixmap).map_err(err("pixmap"))?;
        Ok(())
    }

    /// Affiche le cadre (ou le met à jour) pour ce mode et cet agent. `relire` : relit la zone de travail (le dock
    /// a pu changer), remonte les fenêtres au-dessus de tout et VÉRIFIE qu'elles sont affichées. Une erreur laisse
    /// le cadre dans un état inconnu : l'appelant le lâche (la connexion fermée détruit ses fenêtres).
    pub fn afficher(
        &mut self,
        mode: Mode,
        agent: &str,
        cause: Cause,
        relire: bool,
        zones: &[CadreZone],
    ) -> Result<&Vue, String> {
        let zone = match &self.vue {
            Some(v) if !relire => v.zone,
            _ => self.zone_de_travail()?,
        };
        let texte = texte_etiquette(mode, agent, cause);
        let inchange = self
            .vue
            .as_ref()
            .is_some_and(|v| v.mode == mode && v.zone == zone && v.texte == texte);
        if !inchange {
            let pixel = self.pixel(mode.couleur())?;
            // Le texte est dessiné à la hauteur réelle de l'étiquette (celle de la barre du haut).
            let (_, _, hauteur) = position_etiquette(zone.y, zone.y + zone.h);
            let dessin = match self.octets_par_pixel {
                Some(_) => dessiner_texte(&texte, hauteur.max(1) as u32),
                None => None,
            };
            let largeur = match &dessin {
                Some(t) => t.w as i32 + 28,
                None => texte.chars().count() as i32 * 6 + 28,
            };
            let plan = plan(zone, (self.x.largeur, self.x.hauteur), largeur);
            let fenetres = match &self.vue {
                Some(v) => v.fenetres,
                None => {
                    let mut f = [0u32; 5];
                    for (i, r) in plan.bandes.iter().enumerate() {
                        f[i] = self.creer(*r, pixel, CLASSE_CADRE)?;
                    }
                    f[4] = self.creer(plan.etiquette, pixel, CLASSE_CADRE)?;
                    f
                }
            };
            for (i, r) in plan.bandes.iter().enumerate() {
                self.placer(fenetres[i], *r)?;
                self.peindre_bande(fenetres[i], *r, mode, pixel)?;
            }
            self.placer(fenetres[4], plan.etiquette)?;
            self.peindre_etiquette(fenetres[4], plan.etiquette, mode, pixel, &texte, dessin.as_ref())?;
            for w in fenetres {
                self.x.conn().map_window(w).map_err(err("affichage"))?;
            }
            self.vue = Some(Vue {
                mode,
                agent: agent.to_string(),
                zone,
                plan,
                texte,
                fenetres,
            });
        }
        let zones_changees = self.tenir_zones(mode, zones)?;
        if relire || !inchange || zones_changees {
            self.remonter_et_verifier()?;
        } else {
            self.x.conn().flush().map_err(err("envoi"))?;
        }
        let bandes: Vec<[Rect; 4]> = self.zones.iter().map(|z| z.bandes).collect();
        let vue = self.vue.as_ref().ok_or("cadre : rien d'affiché")?;
        publier(Some(&vue.plan), &bandes);
        Ok(vue)
    }

    /// Tient les cadres des zones d'accord avec `voulues` : crée, déplace, recolore, retire. Rend vrai si quelque
    /// chose a changé (les fenêtres sont alors à remonter).
    fn tenir_zones(&mut self, mode: Mode, voulues: &[CadreZone]) -> Result<bool, String> {
        let ecran = (self.x.largeur, self.x.hauteur);
        let mut change = false;
        // Celles qui ne sont plus voulues (plus de dock, plus de barre).
        let (gardees, retirees): (Vec<ZoneVue>, Vec<ZoneVue>) = std::mem::take(&mut self.zones)
            .into_iter()
            .partition(|z| voulues.iter().any(|v| v.zone == z.zone && bandes_zone(v.boite, ecran).is_some()));
        self.zones = gardees;
        for z in retirees {
            for w in z.fenetres {
                let _ = self.x.conn().destroy_window(w);
            }
            change = true;
        }
        for v in voulues {
            let Some(bandes) = bandes_zone(v.boite, ecran) else {
                continue;
            };
            let couleur = couleur_zone(mode, v.allumee);
            let pixel = self.pixel(couleur)?;
            match self.zones.iter().position(|z| z.zone == v.zone) {
                Some(i) => {
                    let z = self.zones[i].clone();
                    if z.bandes != bandes {
                        for (w, r) in z.fenetres.iter().zip(bandes.iter()) {
                            self.placer(*w, *r)?;
                        }
                    }
                    if z.couleur != couleur || z.bandes != bandes {
                        for (w, r) in z.fenetres.iter().zip(bandes.iter()) {
                            self.peindre_bande(*w, *r, Mode::Pilote, pixel)?;
                        }
                        change = true;
                    }
                    self.zones[i] = ZoneVue {
                        boite: v.boite,
                        couleur,
                        bandes,
                        ..z
                    };
                }
                None => {
                    let classe = match v.zone {
                        ZoneEcran::Barre => CLASSE_BARRE,
                        ZoneEcran::Dock => CLASSE_DOCK,
                    };
                    let mut f = [0u32; 4];
                    for (i, r) in bandes.iter().enumerate() {
                        f[i] = self.creer(*r, pixel, classe)?;
                    }
                    for w in f {
                        self.x.conn().map_window(w).map_err(err("affichage"))?;
                    }
                    self.zones.push(ZoneVue {
                        zone: v.zone,
                        boite: v.boite,
                        couleur,
                        bandes,
                        fenetres: f,
                    });
                    change = true;
                }
            }
        }
        Ok(change)
    }

    /// Remonte les fenêtres du cadre au-dessus de tout, puis relit leur état : affichées, hors gestionnaire.
    fn remonter_et_verifier(&self) -> Result<(), String> {
        let Some(v) = &self.vue else {
            return Err("cadre : rien d'affiché".into());
        };
        let c = self.x.conn();
        // Les cadres des zones d'abord, le cadre principal ensuite : l'étiquette, posée dans la barre du haut, reste
        // au-dessus du trait de la barre.
        let toutes: Vec<u32> = self
            .zones
            .iter()
            .flat_map(|z| z.fenetres)
            .chain(v.fenetres)
            .collect();
        for w in &toutes {
            c.configure_window(*w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
                .map_err(err("empilement"))?;
        }
        for w in toutes {
            let a = c
                .get_window_attributes(w)
                .map_err(err("relecture"))?
                .reply()
                .map_err(err("relecture"))?;
            if a.map_state != MapState::VIEWABLE || !a.override_redirect {
                return Err(format!("cadre : la fenêtre {w:#x} n'est pas affichée"));
            }
        }
        Ok(())
    }

    /// Retire le cadre de l'écran.
    pub fn retirer(&mut self) {
        publier(None, &[]);
        let zones: Vec<u32> = std::mem::take(&mut self.zones)
            .iter()
            .flat_map(|z| z.fenetres)
            .collect();
        let principal: Vec<u32> = self.vue.take().map(|v| v.fenetres.to_vec()).unwrap_or_default();
        if zones.is_empty() && principal.is_empty() {
            return;
        }
        for w in zones.into_iter().chain(principal) {
            let _ = self.x.conn().destroy_window(w);
        }
        let _ = self.x.synchroniser();
    }
}

impl Drop for Cadre {
    fn drop(&mut self) {
        // La connexion qui se ferme détruit les fenêtres ; les captures ne doivent plus les compter.
        publier(None, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textes_de_l_ancien_cadre_au_mot_pres() {
        assert_eq!(
            texte_etiquette(Mode::Pilote, "claude", Cause::Autre),
            "CLAUDE PILOTE L'ÉCRAN — bouge la souris pour l'arrêter"
        );
        assert_eq!(
            texte_etiquette(Mode::Reflechit, "charli", Cause::Autre),
            "CHARLI RÉFLÉCHIT — l'écran reste à lui, bouge la souris pour l'arrêter"
        );
        assert_eq!(
            texte_etiquette(Mode::Arret, "codex", Cause::Souris),
            "ARRÊT — tu as bougé la souris, codex lâche l'écran"
        );
        // La vigie arrête aussi sur un clic, la molette, le clavier : l'étiquette dit lequel.
        for (raison, texte) in [
            ("[cadre] souris bougée par l'utilisateur (1,2 → 300,400) à 18:06:15", "ARRÊT — tu as bougé la souris, codex lâche l'écran"),
            ("[ecran] souris bougée par l'utilisateur pendant la frappe (1,2 → 3,4) à 08:00:00", "ARRÊT — tu as bougé la souris, codex lâche l'écran"),
            ("[vigie] mouvement de la souris de l'utilisateur à 18:06:15", "ARRÊT — tu as bougé la souris, codex lâche l'écran"),
            ("[vigie] clic de l'utilisateur à 18:06:03", "ARRÊT — tu as cliqué, codex lâche l'écran"),
            ("[vigie] molette de l'utilisateur à 18:06:03", "ARRÊT — tu as tourné la molette, codex lâche l'écran"),
            ("[vigie] frappe de l'utilisateur pendant une frappe d'agent à 18:06:03", "ARRÊT — tu as tapé au clavier, codex lâche l'écran"),
            ("[ecran] cadre non démarré après `reprendre` : STOP reposé", "ARRÊT — codex est arrêté et lâche l'écran"),
        ] {
            assert_eq!(texte_etiquette(Mode::Arret, "codex", cause_de(raison)), texte, "{raison}");
        }
        // Le titre des fenêtres est celui que le modèle et la veille filtrent.
        assert!(TITRE.to_lowercase().contains("pilote l'écran"));
    }

    #[test]
    fn le_nom_d_agent_affiche_est_nettoye() {
        assert_eq!(nom_affiche("claude-f97b"), "claude-f97b");
        assert_eq!(nom_affiche("  codex \n"), "codex");
        assert_eq!(nom_affiche("a<script>\u{1b}[31m"), "ascript31m");
        assert_eq!(nom_affiche(""), "?");
        assert_eq!(nom_affiche(&"x".repeat(80)).chars().count(), 24);
    }

    #[test]
    fn geometrie_du_poste_et_du_banc() {
        // Le poste : barre du haut de 32 px, dock de 67 px en bas (relevé du 11/11).
        let zone = Rect::nouveau(0, 32, 2560, 1341);
        let p = plan(zone, (2560, 1440), 640);
        assert_eq!(p.bandes[0], Rect::nouveau(0, 32, 2560, 6), "haut");
        assert_eq!(p.bandes[1], Rect::nouveau(0, 1367, 2560, 6), "bas");
        assert_eq!(p.bandes[2], Rect::nouveau(0, 38, 6, 1329), "gauche");
        assert_eq!(p.bandes[3], Rect::nouveau(2554, 38, 6, 1329), "droite");
        // L'étiquette est DANS la barre du haut : elle ne recouvre rien de la zone de travail.
        assert_eq!(p.etiquette, Rect::nouveau(120, 0, 640, 32));
        // Un banc sans barre : l'étiquette en bas de la zone de travail.
        let p = plan(Rect::nouveau(0, 0, 2560, 1440), (2560, 1440), 640);
        assert_eq!(p.etiquette, Rect::nouveau(120, 1404, 640, 32));
        assert_eq!(p.bandes[1], Rect::nouveau(0, 1434, 2560, 6));
        // Les bandes ne se recouvrent pas et bordent exactement la zone.
        let aire: i32 = p.bandes.iter().map(|r| r.w * r.h).sum();
        assert_eq!(aire, 2560 * 1440 - (2560 - 12) * (1440 - 12));
        // Une étiquette plus large que l'écran est bornée.
        let p = plan(Rect::nouveau(0, 32, 800, 500), (800, 600), 2000);
        assert_eq!(p.etiquette.x + p.etiquette.w, 800);
    }

    #[test]
    fn tirets_du_mode_reflechit() {
        let h = tirets(100, 6);
        assert_eq!(h.len(), 3);
        assert_eq!((h[0].x, h[0].width, h[0].height), (0, 24, 6));
        assert_eq!((h[1].x, h[1].width), (36, 24));
        assert_eq!((h[2].x, h[2].width), (72, 24));
        let v = tirets(6, 50);
        assert_eq!(v.len(), 2);
        assert_eq!((v[1].y, v[1].height, v[1].width), (36, 14, 6));
        assert!(tirets(0, 0).is_empty());
    }

    /// Défaut 1 du 12/11 : après « réfléchit », le trait plein se pose par UN rectangle couvrant la bande — retirer la
    /// forme laissait à GNOME Shell (mutter 46) son masque en tirets. Jamais de forme vide (la bande disparaîtrait).
    #[test]
    fn le_trait_plein_est_une_forme_d_un_rectangle_pas_une_forme_retiree() {
        let plein = |r: &[Rectangle]| r.iter().map(|r| (r.x, r.y, r.width, r.height)).collect::<Vec<_>>();
        for mode in [Mode::Pilote, Mode::Arret] {
            assert_eq!(plein(&forme(mode, 2560, 6)), vec![(0, 0, 2560, 6)], "{mode:?} haut");
            assert_eq!(plein(&forme(mode, 6, 1329)), vec![(0, 0, 6, 1329)], "{mode:?} côté");
            // Bornée comme `placer` (jamais 0, jamais au-delà de u16).
            assert_eq!(plein(&forme(mode, 0, 0)), vec![(0, 0, 1, 1)]);
            assert_eq!(plein(&forme(mode, 40_000, 6)), vec![(0, 0, 32767, 6)]);
        }
        assert_eq!(plein(&forme(Mode::Reflechit, 100, 6)), plein(&tirets(100, 6)));
        assert!(forme(Mode::Reflechit, 2560, 6).len() > 1);
    }

    #[test]
    fn texte_dessine_avec_une_police_du_systeme() {
        // Sans police installée (machine de construction nue), l'étiquette passe par la police du serveur X.
        let Some(t) = dessiner_texte("CLAUDE PILOTE L'ÉCRAN — bouge la souris pour l'arrêter", 32) else {
            eprintln!("aucune police de POLICES sur cette machine : test sans objet");
            return;
        };
        assert_eq!(t.h, 32);
        assert!(t.w > 300 && t.w < 900, "largeur {}", t.w);
        assert_eq!(t.couverture.len(), (t.w * t.h) as usize);
        let encre = t.couverture.iter().filter(|c| **c > 128).count();
        assert!(encre > 500, "du texte est dessiné ({encre} px)");
        // Rien sur la première ni la dernière ligne : le texte est centré dans la hauteur.
        assert!(t.couverture[..t.w as usize].iter().all(|c| *c == 0));
        assert!(t.couverture[(t.w * (t.h - 1)) as usize..].iter().all(|c| *c == 0));
        // Un texte plus long est plus large.
        let t2 = dessiner_texte("CLAUDE", 32).expect("même police");
        assert!(t2.w < t.w);
    }

    fn image(w: u32, h: u32, f: impl Fn(i32, i32) -> [u8; 3]) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                v.extend_from_slice(&f(x, y));
            }
        }
        v
    }

    fn pixel(rgb: &[u8], w: u32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y * w as i32 + x) * 3) as usize;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    }

    /// Une capture qui contient le cadre en sort nettoyée : chaque bande prend la couleur du contenu qui la borde.
    #[test]
    fn le_cadre_est_retire_des_captures() {
        let zone = Rect::nouveau(0, 20, 200, 100);
        let p = plan(zone, (200, 140), 60);
        let zones = ordre_d_effacement(&p);
        let dans = |r: &Rect, x: i32, y: i32| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        // L'écran : un fond dont la couleur dépend de la colonne et de la ligne, et le cadre orange par-dessus.
        let fond = |x: i32, y: i32| [(x % 251) as u8, (y % 241) as u8, 77];
        let ecran = |x: i32, y: i32| {
            if p.bandes.iter().any(|r| dans(r, x, y)) || dans(&p.etiquette, x, y) {
                ORANGE
            } else {
                fond(x, y)
            }
        };
        // Capture de tout l'écran.
        let mut rgb = image(200, 140, ecran);
        effacer_zones(&mut rgb, 200, 140, 0, 0, &zones);
        for y in 0..140 {
            for x in 0..200 {
                assert_ne!(pixel(&rgb, 200, x, y), ORANGE, "orange resté en {x},{y}");
            }
        }
        // Haut : la ligne juste dessous ; gauche : la colonne juste à droite ; hors cadre : intact.
        assert_eq!(pixel(&rgb, 200, 100, 22), fond(100, 26));
        assert_eq!(pixel(&rgb, 200, 2, 60), fond(6, 60));
        assert_eq!(pixel(&rgb, 200, 197, 60), fond(193, 60));
        assert_eq!(pixel(&rgb, 200, 100, 117), fond(100, 113));
        assert_eq!(pixel(&rgb, 200, 100, 60), fond(100, 60));
        // Capture d'une zone décalée (origine 50,10) : mêmes pixels, en coordonnées image.
        let mut zone_rgb = image(100, 60, |x, y| ecran(x + 50, y + 10));
        effacer_zones(&mut zone_rgb, 100, 60, 50, 10, &zones);
        assert_eq!(pixel(&zone_rgb, 100, 30, 12), fond(80, 26));
        assert_eq!(pixel(&zone_rgb, 100, 30, 40), fond(80, 50));
        // Une capture qui ne contient QUE la bande (pas de voisin) reste telle quelle ; hors du cadre : inchangée.
        let mut bande = image(50, 4, |_, _| ORANGE);
        effacer_zones(&mut bande, 50, 4, 20, 21, &zones);
        assert_eq!(pixel(&bande, 50, 10, 2), ORANGE);
        let mut ailleurs = image(20, 20, |x, y| fond(x + 60, y + 50));
        let avant = ailleurs.clone();
        effacer_zones(&mut ailleurs, 20, 20, 60, 50, &zones);
        assert_eq!(ailleurs, avant);
        // Sans barre du haut (un banc), l'étiquette est en bas et TOUCHE la bande du bas : rien ne doit rester.
        let p2 = plan(Rect::nouveau(0, 0, 200, 140), (200, 140), 60);
        assert_eq!(p2.etiquette, Rect::nouveau(120, 104, 60, 32));
        let ecran2 = |x: i32, y: i32| {
            if p2.bandes.iter().any(|r| dans(r, x, y)) || dans(&p2.etiquette, x, y) {
                ORANGE
            } else {
                fond(x, y)
            }
        };
        let mut rgb = image(200, 140, ecran2);
        effacer_zones(&mut rgb, 200, 140, 0, 0, &ordre_d_effacement(&p2));
        for y in 0..140 {
            for x in 0..200 {
                assert_ne!(pixel(&rgb, 200, x, y), ORANGE, "orange resté en {x},{y} (banc)");
            }
        }
        // Une image trop courte n'est pas touchée (jamais de débordement).
        let mut court = vec![0u8; 10];
        effacer_zones(&mut court, 200, 140, 0, 0, &zones);
        assert_eq!(court, vec![0u8; 10]);
    }

    #[test]
    fn cadres_des_zones_geometrie_et_couleurs() {
        // La barre du haut du poste : 32 px, trait de 3 px DANS la zone.
        let b = bandes_zone(Rect::nouveau(0, 0, 2560, 32), (2560, 1440)).expect("barre");
        assert_eq!(b[0], Rect::nouveau(0, 0, 2560, 3), "haut");
        assert_eq!(b[1], Rect::nouveau(0, 29, 2560, 3), "bas");
        assert_eq!(b[2], Rect::nouveau(0, 3, 3, 26), "gauche");
        assert_eq!(b[3], Rect::nouveau(2557, 3, 3, 26), "droite");
        // Le dock à sa taille réelle : le cadre le suit.
        let court = bandes_zone(Rect::nouveau(980, 1376, 600, 60), (2560, 1440)).expect("dock");
        let long = bandes_zone(Rect::nouveau(920, 1376, 720, 60), (2560, 1440)).expect("dock");
        assert_eq!(court[0], Rect::nouveau(980, 1376, 600, 3));
        assert_eq!(long[0], Rect::nouveau(920, 1376, 720, 3));
        assert_eq!(court[3], Rect::nouveau(1577, 1379, 3, 54));
        // Borné à l'écran ; une boîte vide ou hors de l'écran n'a pas de cadre.
        let b = bandes_zone(Rect::nouveau(2500, 1400, 200, 100), (2560, 1440)).expect("borné");
        assert_eq!(b[1], Rect::nouveau(2500, 1437, 60, 3));
        assert_eq!(bandes_zone(Rect::nouveau(0, 0, 0, 32), (2560, 1440)), None);
        assert_eq!(bandes_zone(Rect::nouveau(3000, 0, 100, 32), (2560, 1440)), None);
        // Bleu au repos, orange quand l'agent y agit, rouge sous STOP — jamais de tirets.
        assert_eq!(couleur_zone(Mode::Pilote, false), BLEU);
        assert_eq!(couleur_zone(Mode::Reflechit, false), BLEU);
        assert_eq!(couleur_zone(Mode::Pilote, true), ORANGE);
        assert_eq!(couleur_zone(Mode::Arret, false), ROUGE);
        assert_eq!(couleur_zone(Mode::Arret, true), ROUGE);
        assert_ne!(BLEU, ORANGE);
    }

    /// Les cadres des zones sortent aussi des captures, étiquette comprise (elle est posée dans la barre).
    #[test]
    fn les_cadres_des_zones_sont_retires_des_captures() {
        let zone = Rect::nouveau(0, 32, 400, 300);
        let p = plan(zone, (400, 400), 120);
        let barre = bandes_zone(Rect::nouveau(0, 0, 400, 32), (400, 400)).expect("barre");
        let dock = bandes_zone(Rect::nouveau(100, 336, 200, 60), (400, 400)).expect("dock");
        let mut zones = ordre_d_effacement_zones(&[barre, dock]);
        zones.extend(ordre_d_effacement(&p));
        let dans = |r: &Rect, x: i32, y: i32| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let fond = |x: i32, y: i32| [(x % 251) as u8, (y % 241) as u8, 77];
        let ecran = |x: i32, y: i32| {
            if p.bandes.iter().any(|r| dans(r, x, y)) || dans(&p.etiquette, x, y) {
                ORANGE
            } else if barre.iter().chain(dock.iter()).any(|r| dans(r, x, y)) {
                BLEU
            } else {
                fond(x, y)
            }
        };
        let mut rgb = image(400, 400, ecran);
        effacer_zones(&mut rgb, 400, 400, 0, 0, &zones);
        for y in 0..400 {
            for x in 0..400 {
                let c = pixel(&rgb, 400, x, y);
                assert!(c != ORANGE && c != BLEU, "cadre resté en {x},{y} : {c:?}");
            }
        }
        // Le contenu du dock et de la barre, hors des traits, est intact.
        assert_eq!(pixel(&rgb, 400, 200, 366), fond(200, 366));
        assert_eq!(pixel(&rgb, 400, 300, 16), fond(300, 16));
    }

    #[test]
    fn sans_cadre_publie_les_captures_sont_intactes() {
        let mut rgb = image(40, 40, |_, _| ORANGE);
        let avant = rgb.clone();
        effacer_zones(&mut rgb, 40, 40, 0, 0, &[]);
        assert_eq!(rgb, avant);
    }
}
