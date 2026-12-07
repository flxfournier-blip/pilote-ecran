//! `ecran voir` : la capture de l'écran, la liste NUMÉROTÉE des éléments de la fenêtre active et les lignes de texte
//! lues sur la capture (`tN`) — porté de `ecran.py:cmd_voir`.
//!
//! Ce qui change sous le capot : les éléments ne viennent plus d'un parcours de l'arbre AT-SPI refait à chaque
//! appel, mais du MODÈLE du service (arbre AT-SPI et pages DevTools, tenus à jour par les événements). Chaque numéro
//! désigne donc un objet du modèle (`eN`) : `cliquer 12` suit l'échelle normale sur cet objet, relu à l'instant.
//! Ce qui ne change pas : les lignes de sortie (contrat F1 : numéro, rôle, « nom », `centre X,Y`, `L×H`, états entre
//! parenthèses, `⚠ HORS VUE`), les fichiers (`ecran.png`, `ecran.json`, `elements.json`, `texte.json`, `texte.png`),
//! les options, et les conversions (`écran = origine + image ÷ échelle`, dites sur la ligne `Image :`).

use std::collections::HashSet;
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;

use crate::agir::gardes;
use crate::agir::source_de_cle;
use crate::modele::{Element, SHELL};
use crate::pixels::{self, LigneLue};
use crate::pont::Etat;
use ecran_commun::Barreau;

use super::dessin::{self, Marque, Mode};
use super::lecture;
use super::refs::{self, ElementVu, VueElements};
use super::{args, Demande, Sortie, Zone};

/// Plafond de la liste (`ecran.py:MAX_ELEMENTS`) et des lignes de texte affichées (`MAX_LIGNES_VOIR`).
const MAX_ELEMENTS: usize = 400;
const MAX_LIGNES_VOIR: usize = 150;
/// Les rôles listés par l'ancien outil (`ecran.py:ROLES`) : la liste reste lisible et ses mots sont ceux des scripts.
const ROLES: &[&str] = &[
    "bouton",
    "case",
    "radio",
    "interrupteur",
    "menu",
    "barre-menu",
    "liste",
    "élément",
    "cellule",
    "champ",
    "lien",
    "onglet",
    "curseur",
    "compteur",
    "ascenseur",
    "texte",
    "titre",
    "image",
    "icône",
    "barre-outils",
    "dialogue",
    "alerte",
    "notif",
    "terminal",
];
/// Rôles dont le contenu est un texte (`ROLES_TEXTE`) : jamais écartés pour leur taille, texte montré.
const ROLES_TEXTE: &[&str] = &["champ", "terminal"];
/// Les états que l'ancien outil affichait, dans son ordre (`etats_de`) : les scripts cherchent « (focus) », « coché ».
const ETATS: &[&str] = &["focus", "coché", "sélectionné", "déplié", "inactif"];

/// Un élément listé par `voir`.
#[derive(Clone, Debug, PartialEq)]
pub struct Vu {
    pub numero: u32,
    pub id: String,
    pub role: String,
    pub role_atspi: String,
    pub cle_source: String,
    pub source: String,
    pub nom: String,
    pub texte: String,
    pub boite: Zone,
    pub etats: Vec<String>,
    pub wid: u32,
    pub hors_vue: bool,
}

impl Vu {
    fn centre(&self) -> (i32, i32) {
        (
            self.boite.0 + self.boite.2 / 2,
            self.boite.1 + self.boite.3 / 2,
        )
    }
}

/// Le texte d'un champ, comme `nom_de` : 80 caractères, les sauts de ligne en « ⏎ ».
fn texte_court(e: &Element) -> String {
    if !ROLES_TEXTE.contains(&e.role.as_str()) {
        return String::new();
    }
    let brut = e.texte.as_deref().or(e.valeur.as_deref()).unwrap_or("");
    let mut t: String = brut.chars().take(80).collect::<String>().replace('\n', "⏎");
    if brut.chars().count() > 80 {
        t.push('…');
    }
    t
}

/// Les éléments d'une fenêtre retenus par `voir`, numérotés à la suite de `deja` — les filtres de
/// `ecran.py:parcourir` : rôle utile, visible, à l'écran, pas un conteneur géant, pas l'étiquette interne d'un bouton
/// déjà listé, pas un doublon de boîte et de nom, et un nom (ou un texte) sauf pour les contrôles.
pub fn retenir(
    elements: &[Element],
    wid: u32,
    ecran: (i32, i32),
    deja: &mut Vec<Vu>,
    vus: &mut HashSet<(i32, i32, i32, i32, String)>,
) -> bool {
    let (largeur, hauteur) = ecran;
    for e in elements {
        if deja.len() >= MAX_ELEMENTS {
            return true;
        }
        // Un élément lu sur l'image par le service (texte lu, œil) n'est pas un élément de l'arbre : les lignes
        // `tN` de cette vue le montrent.
        if matches!(
            source_de_cle(&e.cle_source),
            Barreau::P3Texte | Barreau::P4Qwen
        ) {
            continue;
        }
        if !ROLES.contains(&e.role.as_str()) || !e.visible_source {
            continue;
        }
        let (x, y, w, h) = (e.x, e.y, e.w, e.h);
        let texte_role = ROLES_TEXTE.contains(&e.role.as_str());
        if w <= 0 || h <= 0 || x + w <= 0 || y + h <= 0 || x >= largeur || y >= hauteur {
            continue;
        }
        if !texte_role && (w as i64 * h as i64) as f64 >= 0.6 * largeur as f64 * hauteur as f64 {
            continue;
        }
        let texte = texte_court(e);
        let doublon = e.role == "texte"
            && deja.iter().rev().take(60).any(|v| {
                v.nom == e.nom
                    && v.boite.0 <= x
                    && v.boite.1 <= y
                    && v.boite.0 + v.boite.2 >= x + w
                    && v.boite.1 + v.boite.3 >= y + h
            });
        let cle = (x, y, w, h, e.nom.clone());
        let utile = !e.nom.is_empty()
            || !texte.is_empty()
            || texte_role
            || !matches!(e.role.as_str(), "texte" | "image");
        if doublon || vus.contains(&cle) || !utile {
            continue;
        }
        vus.insert(cle);
        deja.push(Vu {
            numero: deja.len() as u32 + 1,
            id: e.id.clone(),
            role: e.role.clone(),
            role_atspi: e.role_atspi.clone(),
            cle_source: e.cle_source.clone(),
            source: e.source.clone(),
            nom: e.nom.clone(),
            texte,
            boite: (x, y, w, h),
            etats: ETATS
                .iter()
                .filter(|s| e.etats.iter().any(|x| x == *s))
                .map(|s| s.to_string())
                .collect(),
            wid,
            hors_vue: e.hors_vue,
        });
    }
    false
}

/// `ecran.py:hors_vue` : le centre tombe hors de la zone visible de sa fenêtre, ou hors de l'écran.
pub fn hors_vue(v: &Vu, geo: Option<Zone>, ecran: (i32, i32)) -> bool {
    let (cx, cy) = v.centre();
    if !(cx >= 0 && cx < ecran.0 && cy >= 0 && cy < ecran.1) {
        return true;
    }
    match geo {
        Some((gx, gy, gl, gh)) => !(cx >= gx && cx < gx + gl && cy >= gy && cy < gy + gh),
        None => false,
    }
}

/// Une ligne de la liste (contrat F1) : `{numéro:>4}  {rôle:<12} {« nom »:<44} centre X,Y  L×H[  [texte : …]][  (états)][  ⚠ HORS VUE…]`.
pub fn ligne_element(v: &Vu, hors: bool) -> String {
    let nom = if v.nom.is_empty() {
        String::new()
    } else {
        format!("« {} »", v.nom)
    };
    let texte = if v.texte.is_empty() {
        String::new()
    } else {
        format!("  [texte : {}]", v.texte)
    };
    let etats = if v.etats.is_empty() {
        String::new()
    } else {
        format!("  ({})", v.etats.join(", "))
    };
    let (cx, cy) = v.centre();
    format!(
        "{:>4}  {:<12} {:<44} centre {cx},{cy}  {}×{}{texte}{etats}{}",
        v.numero,
        v.role,
        nom,
        v.boite.2,
        v.boite.3,
        if hors {
            "  ⚠ HORS VUE (défiler avant de cliquer)"
        } else {
            ""
        }
    )
}

/// Les options de `voir`, après analyse.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub rapide: bool,
    pub avec_ocr: bool,
    pub zone: Option<Zone>,
    pub tout: bool,
    pub motif: Option<String>,
    pub sans_marques: bool,
    /// fenetre | plein | apercu | tuile | autour (la zone n'est pas un mode : elle borne la capture).
    pub mode: ModeVoulu,
    pub avertissements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModeVoulu {
    Fenetre,
    Plein,
    Apercu,
    Tuile((i32, i32), i32),
    /// La référence (`tN`, `@"texte"`, numéro, `X,Y`) et la taille du cadre.
    Autour(String, (i32, i32)),
}

/// L'analyse des arguments de `voir`, dans l'ordre et avec les refus de `ecran.py:cmd_voir`.
pub fn analyser(args_: &[String], largeur: i32, hauteur: i32) -> Result<Options, String> {
    args::options_valides(
        args_,
        &[
            "--zone",
            "--plein",
            "--tout",
            "--fenetre",
            "--sans-marques",
            "--sans-ocr",
            "--apercu",
            "--tuile",
            "--autour",
            "--rapide",
        ],
        "voir",
    )?;
    let mut a = args_.to_vec();
    let rapide = args::retirer(&mut a, "--rapide");
    if rapide && a.iter().any(|x| x == "--fenetre" || x == "--tout") {
        return Err("--rapide ne lit pas les arbres : retire --fenetre/--tout".into());
    }
    let avec_ocr = !args::retirer(&mut a, "--sans-ocr") && !rapide;
    let mut mode = ModeVoulu::Fenetre;
    if args::retirer(&mut a, "--apercu") {
        mode = ModeVoulu::Apercu;
    }
    if let Some(i) = a.iter().position(|x| x == "--tuile") {
        let grille = a.get(i + 1).and_then(|g| args::taille(g));
        let numero = a.get(i + 2).and_then(|k| k.trim().parse::<i32>().ok());
        let (Some(grille), Some(numero)) = (grille, numero) else {
            return Err("--tuile attend une grille et un numéro : --tuile 2x2 3".into());
        };
        mode = ModeVoulu::Tuile(grille, numero);
        a.drain(i..i + 3);
    }
    if let Some(i) = a.iter().position(|x| x == "--autour") {
        let Some(reference) = a.get(i + 1).cloned() else {
            return Err("--autour attend tN, @\"texte\", un id ou X,Y [LxH]".into());
        };
        let mut fin = i + 2;
        let mut taille = (1200, 600);
        if let Some(t) = a.get(fin).and_then(|t| args::taille(t)) {
            taille = t;
            fin += 1;
        }
        mode = ModeVoulu::Autour(reference, taille);
        a.drain(i..fin);
    }
    let (mut zone, mut tout, mut sans_marques, mut motif) = (None, false, false, None);
    let mut avertissements = vec![];
    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "--zone" => {
                let fin = (i + 5).min(a.len());
                let (z, rognee) = args::zone_bornee(&a[i + 1..fin], largeur, hauteur)?;
                zone = Some(z);
                avertissements.extend(rognee);
                i += 4;
            }
            "--plein" => mode = ModeVoulu::Plein,
            "--tout" => tout = true,
            "--fenetre" => match a.get(i + 1) {
                Some(m) if !m.starts_with("--") => {
                    motif = Some(m.clone());
                    i += 1;
                }
                _ => return Err("--fenetre attend un motif : --fenetre Calculatrice".into()),
            },
            "--sans-marques" => sans_marques = true,
            autre => return Err(format!("argument inattendu : {autre}")),
        }
        i += 1;
    }
    if rapide {
        if let ModeVoulu::Autour(r, _) = &mode {
            if point_xy(r).is_none() {
                return Err(
                    "--rapide --autour attend X,Y ; les ids nécessitent une lecture complète"
                        .into(),
                );
            }
        }
    }
    Ok(Options {
        rapide,
        avec_ocr,
        zone,
        tout,
        motif,
        sans_marques,
        mode,
        avertissements,
    })
}

/// `X,Y` (deux entiers séparés par une virgule).
fn point_xy(s: &str) -> Option<(i32, i32)> {
    let (x, y) = s.split_once(',')?;
    let est = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    if !(est(x) && est(y)) {
        return None;
    }
    Some((x.parse().ok()?, y.parse().ok()?))
}

/// Ce que le modèle dit des fenêtres à lister.
struct Lu {
    active: super::Active,
    /// (appli, source de la lecture) des fenêtres listées.
    fenetres: Vec<(String, String)>,
    elements: Vec<Vu>,
    /// Géométrie visible de chaque fenêtre listée.
    geos: std::collections::HashMap<u32, Option<Zone>>,
    /// Éléments du modèle examinés.
    noeuds: usize,
    coupe: bool,
    en_relecture: bool,
}

/// Laisse au modèle le temps de suivre ce qui vient de se passer : l'ancien `voir` reparcourait l'arbre à chaque appel,
/// et les scripts de la campagne lisent l'effet d'un clic dans la liste qui suit (`grep "case .*coché"`,
/// `grep "champ .*(focus)"`). Un court répit (l'application met quelques millisecondes à annoncer son changement),
/// puis la relecture en attente de la fenêtre active, 1,5 s au plus. Contrat rejoué le 12/11 : sans cela, la liste
/// demandée juste après un clic montrait une fois sur trois l'état d'avant.
async fn attendre_relecture(e: &Etat) {
    let fin = Instant::now() + std::time::Duration::from_millis(1500);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    loop {
        let en_attente = {
            let b = e.partage.read().await;
            b.fenetre_active()
                .is_some_and(|f| f.wid != SHELL && (f.etat == "a_relire" || b.a_relire.contains_key(&f.wid)))
        };
        if !en_attente || Instant::now() >= fin {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
}

/// Lit le modèle : la fenêtre active (ou toutes, ou celles du motif), tel qu'il est à l'instant — comme `regard`.
/// Le modèle suit les événements des applications ; la relecture en attente de la fenêtre active est attendue un
/// court instant ([`attendre_relecture`]) ; au-delà, une relecture demandée depuis plus de 1,5 s et pas encore faite
/// est DITE (« relecture en attente ») : un numéro reste sûr, l'échelle relit l'objet avant d'agir.
async fn lire_modele(e: &Etat, o: &Options, ecran: (i32, i32)) -> Lu {
    let b = e.partage.read().await;
    let maintenant = super::maintenant();
    let active = match b.fenetre_active().filter(|f| f.wid != SHELL) {
        Some(f) => super::Active {
            wid: Some(f.wid),
            titre: f.titre.clone(),
            geo: f.boite_visible(),
        },
        None => super::Active::default(),
    };
    let motif = o.motif.as_ref().map(|m| m.to_lowercase());
    let mut lu = Lu {
        active,
        fenetres: vec![],
        elements: vec![],
        geos: Default::default(),
        noeuds: 0,
        coupe: false,
        en_relecture: false,
    };
    let mut vus = HashSet::new();
    // L'ordre de l'empilement, du haut vers le bas : la fenêtre active d'abord.
    let mut ordre: Vec<u32> = b.empilement.iter().rev().copied().collect();
    for w in b.fenetres.keys() {
        if !ordre.contains(w) {
            ordre.push(*w);
        }
    }
    for w in ordre {
        let Some(f) = b.fenetres.get(&w) else {
            continue;
        };
        if f.wid == SHELL || f.visible == Some(false) {
            continue;
        }
        let choisie = if o.tout {
            true
        } else if let Some(m) = &motif {
            f.titre.to_lowercase().contains(m) || f.app.to_lowercase().contains(m)
        } else {
            Some(f.wid) == lu.active.wid
        };
        if !choisie {
            continue;
        }
        lu.fenetres.push((
            f.app.clone(),
            f.source.clone().unwrap_or_else(|| "aucune source".into()),
        ));
        lu.geos.insert(f.wid, f.boite_visible());
        lu.noeuds += f.elements.len();
        lu.coupe |= f.tronquee;
        lu.en_relecture |=
            f.etat == "a_relire" && f.observe_a.is_some_and(|t| maintenant - t > 1.5);
        lu.coupe |= retenir(&f.elements, f.wid, ecran, &mut lu.elements, &mut vus);
    }
    lu
}

/// `ecran voir [--rapide] [--zone X Y L H] [--plein] [--apercu] [--tuile CxR K] [--autour REF [LxH]] [--tout]
/// [--fenetre MOTIF] [--sans-marques] [--sans-ocr]`.
pub async fn voir(e: Etat, d: Demande) -> Sortie {
    match voir_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn voir_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let o = analyser(&d.args, largeur, hauteur).map_err(Sortie::usage)?;
    for a in &o.avertissements {
        s.avertir(a);
    }
    let dossiers = &e.milieu.dossiers;
    let (etat, bandeau) = super::ligne_etat(dossiers, &d.lecteur);
    if let Some(b) = bandeau {
        s.avertir(b);
    }
    gardes::rafraichir_actif(dossiers, &d.lecteur);
    let t0 = Instant::now();
    let mut lu = if o.rapide {
        refs::oublier(&d.lecteur);
        for f in ["elements.json", "texte.json", "ecran.json"] {
            let _ = std::fs::remove_file(dossiers.chemin(f));
        }
        Lu {
            active: super::fenetre_active(e).await,
            fenetres: vec![],
            elements: vec![],
            geos: Default::default(),
            noeuds: 0,
            coupe: false,
            en_relecture: false,
        }
    } else {
        attendre_relecture(e).await;
        lire_modele(e, &o, (largeur, hauteur)).await
    };
    let duree_modele = t0.elapsed().as_secs_f64();
    noter_fenetre_travail(dossiers, &d.lecteur, &lu.active);

    // Le point de `--autour` se résout avant la capture (tN, @texte : à l'instant ; numéro : la liste qu'on vient de lire).
    let mode = match &o.mode {
        ModeVoulu::Fenetre if o.zone.is_some() => Mode::Zone,
        ModeVoulu::Fenetre => Mode::Fenetre,
        ModeVoulu::Plein => Mode::Plein,
        ModeVoulu::Apercu => Mode::Apercu,
        ModeVoulu::Tuile(g, k) => Mode::Tuile(*g, *k),
        ModeVoulu::Autour(r, taille) => {
            let p = point_de_reference(e, &d.lecteur, r, &lu.elements)
                .await
                .map_err(|x| x.avec_avertissements(&s))?;
            Mode::Autour(p, *taille)
        }
    };
    // Pixels capturés APRÈS la lecture de l'arbre (cartes/04 L080) ; si la fenêtre active a changé entre-temps,
    // aucun repère de l'ancienne fenêtre sur la nouvelle.
    let ts_capture = super::maintenant();
    let t_capture = Instant::now();
    let (pleine, cx, cy) = super::capturer(e, o.zone.unwrap_or((0, 0, largeur, hauteur)))
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    let capture_s = t_capture.elapsed().as_secs_f64();
    let apres = super::fenetre_active(e).await;
    if apres.wid != lu.active.wid {
        lu.elements.clear();
        s.avertir(
            "⚠ fenêtre changée pendant la lecture : repères AT-SPI écartés ; utilise le texte de la capture ou refais `voir`",
        );
        lu.active = apres;
    }
    let active = lu.active.clone();
    let geo_capture = active.geo;
    let geo = (mode == Mode::Fenetre && !o.tout && o.motif.is_none())
        .then_some(geo_capture)
        .flatten();
    let cadrage = dessin::cadrer((pleine.w as i32, pleine.h as i32), (cx, cy), &mode, geo)
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    // `--zone` FILTRE l'affichage sans renuméroter (L079) : les numéros restent ceux de la liste complète.
    let affiches: Vec<&Vu> = lu
        .elements
        .iter()
        .filter(|v| match o.zone {
            Some((zx, zy, zw, zh)) => {
                v.boite.0 + v.boite.2 > zx
                    && v.boite.0 < zx + zw
                    && v.boite.1 + v.boite.3 > zy
                    && v.boite.1 < zy + zh
            }
            None => true,
        })
        .collect();
    let (bx0, by0, bx1, by1) = cadrage.boite;
    let (ox, oy) = cadrage.origine;
    let marques: Vec<Marque> = affiches
        .iter()
        .filter(|v| {
            v.boite.0 + v.boite.2 > ox
                && v.boite.0 < ox + (bx1 - bx0)
                && v.boite.1 + v.boite.3 > oy
                && v.boite.1 < oy + (by1 - by0)
        })
        .map(|v| Marque {
            numero: v.numero,
            boite: v.boite,
        })
        .collect();
    let sans_marques = o.sans_marques;
    let echelle = cadrage.echelle;
    // La découpe d'abord (une copie de la seule partie livrée), puis l'échelle et les marques hors du fil asynchrone.
    let decoupe = pixels::rogner(&pleine, bx0, by0, bx1 - bx0, by1 - by0);
    let image = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let mut img = dessin::a_l_echelle(&decoupe, echelle);
            if !sans_marques && !marques.is_empty() {
                dessin::marquer(&mut img, echelle, (ox, oy), &marques);
            }
            img
        }),
    )
    .await
    .map_err(|_| Sortie::usage("image non préparée en 10 s"))?
    .map_err(|x| Sortie::usage(format!("image non préparée : {x}")))?;
    let (iw, ih) = (image.w, image.h);
    super::ecrire_png(dossiers, "ecran.png", image)
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    let png = dossiers.chemin("ecran.png");
    super::ecrire_fichier(
        dossiers,
        "ecran.json",
        json!({"ts": ts_capture, "origine": [ox, oy], "echelle": echelle, "taille": [iw, ih],
               "mode": mode.nom(), "par": "ecran-service"})
        .to_string()
        .as_bytes(),
    )
    .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    if o.motif.is_some() && lu.fenetres.is_empty() {
        s.avertir(format!(
            "⚠ aucune fenêtre ne correspond à « {} » — liste d'éléments vidée (le motif compare le titre de la fenêtre ou le nom de l'appli, pas un onglet)",
            o.motif.as_deref().unwrap_or("")
        ));
    }
    let wid_texte = active.wid.map(|w| w.to_string());
    let elements_json: Vec<serde_json::Value> = lu
        .elements
        .iter()
        .map(|v| {
            json!({"id": v.numero, "ref": v.id, "role": v.role, "source": v.source, "cle_source": v.cle_source,
                   "role_atspi": v.role_atspi, "nom": v.nom, "texte": v.texte,
                   "x": v.boite.0, "y": v.boite.1, "w": v.boite.2, "h": v.boite.3,
                   "etats": v.etats, "wid": v.wid})
        })
        .collect();
    super::ecrire_fichier(
        dossiers,
        "elements.json",
        json!({"ts": ts_capture, "fenetre": active.titre, "wid": wid_texte, "echelle": echelle,
               "zone": o.zone.map(|z| [z.0, z.1, z.2, z.3]), "elements": elements_json,
               "agent": d.lecteur, "par": "ecran-service"})
        .to_string()
        .as_bytes(),
    )
    .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    if !o.rapide {
        refs::retenir_elements(
            &d.lecteur,
            VueElements {
                ts: ts_capture,
                wid_actif: active.wid,
                titre: active.titre.clone(),
                elements: lu
                    .elements
                    .iter()
                    .map(|v| ElementVu {
                        numero: v.numero,
                        id: v.id.clone(),
                        nom: v.nom.clone(),
                        role: v.role.clone(),
                        wid: v.wid,
                        boite: v.boite,
                    })
                    .collect(),
            },
        );
    }
    // Couche texte : la capture PLEINE résolution, lue quelle que soit l'appli ; l'arbre n'est qu'un bonus.
    let mut lignes_ocr: Vec<LigneLue> = vec![];
    let mut ocr_s = 0.0;
    if o.avec_ocr {
        let t1 = Instant::now();
        // Une lecture impossible (tesseract absent, délai) n'enlève ni l'image ni la liste : on le dit, c'est tout.
        let (mots, lignes) = match lecture::lire_image(&pleine, (cx, cy), None, 11).await {
            Ok(lu) => lu,
            Err(m) => {
                s.avertir(format!(
                    "⚠ texte de la capture non lu ({m}) : la liste et l'image restent valables ; `--sans-ocr` pour s'en passer"
                ));
                (vec![], vec![])
            }
        };
        ocr_s = t1.elapsed().as_secs_f64();
        let lue = lecture::Lecture {
            img: pleine,
            origine: (cx, cy),
            mots,
            lignes,
            capture_s,
            ocr_s,
        };
        lecture::memoriser_texte(e, &d.lecteur, &lue, o.zone, ts_capture)
            .await
            .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
        lignes_ocr = lue.lignes;
    } else if o.zone.is_none() {
        // Sans lecture du texte, la capture plein écran reste la référence de `ecran diff`.
        let _ = super::avant::retenir_reference(e, pleine).await;
    }
    if o.avec_ocr && o.zone.is_none() {
        let _ = super::avant::reference_depuis_texte(e).await;
    }
    s.phases = Some(json!({"modele": duree_modele, "capture": capture_s, "ocr": ocr_s}));

    s.ligne(etat);
    s.ligne(format!(
        "Fenêtre active : « {} » ({}) — écran {largeur}×{hauteur}",
        active.titre,
        active
            .wid
            .map(|w| w.to_string())
            .unwrap_or_else(|| "None".into())
    ));
    let quoi = match &mode {
        Mode::Fenetre => "fenêtre active".to_string(),
        Mode::Zone => "zone".to_string(),
        Mode::Plein => "écran entier".to_string(),
        Mode::Apercu => "aperçu réduit".to_string(),
        Mode::Tuile((c, r), k) => format!("tuile {k} de {c}x{r}"),
        Mode::Autour(..) => match &o.mode {
            ModeVoulu::Autour(r, _) => format!("autour de {r}"),
            _ => "autour".to_string(),
        },
    };
    let ech = super::g(echelle);
    s.ligne(format!(
        "Image : {} ({iw}×{ih}, {quoi}, origine {ox},{oy}, échelle {ech}) → écran = origine + image ÷ {ech} ; `ecran cliquer X Y --img` convertit tout seul",
        png.display()
    ));
    s.ligne(format!(
        "Capture prise il y a {:.1} s (lecture OCR comprise)",
        (super::maintenant() - ts_capture).max(0.0)
    ));
    if o.rapide {
        s.ligne("Vue rapide : sans OCR ni AT-SPI ; anciens ids invalidés. Inspecte l’image avant d’agir.");
        return Ok(s);
    }
    let portee = if o.tout {
        "toutes fenêtres".to_string()
    } else if let Some(m) = &o.motif {
        format!("fenêtres « {m} »")
    } else {
        "fenêtre active".to_string()
    };
    let mut applis: Vec<String> = lu
        .fenetres
        .iter()
        .map(|(a, src)| format!("{a} par {src}"))
        .collect();
    applis.sort();
    applis.dedup();
    let applis = if applis.is_empty() {
        "aucune fenêtre décrite par le service".to_string()
    } else {
        applis.join(", ")
    };
    s.ligne(format!(
        "Éléments ({portee} : {applis}) — {} retenus{}, {} lus dans le modèle du service en {:.1} s{}{}",
        affiches.len(),
        if o.zone.is_some() {
            format!(" dans la zone (sur {}, numéros de la liste complète)", lu.elements.len())
        } else {
            String::new()
        },
        lu.noeuds,
        duree_modele,
        if lu.en_relecture { " · relecture en attente" } else { "" },
        if lu.coupe { " ⚠ liste coupée (plafond) : cible une fenêtre avec --fenetre" } else { "" }
    ));
    if affiches.is_empty() {
        s.ligne(
            "  (0 élément — pas une panne : fenêtre que les applis ne décrivent pas (Tk, Geary, jeu, vidéo), ou arbre pas encore lu. Le TEXTE ci-dessous est lu sur la capture : `cliquer tN` / `cliquer @\"texte\"`)",
        );
    }
    for v in &affiches {
        let geo_v = lu.geos.get(&v.wid).copied().flatten();
        let hors = v.hors_vue || hors_vue(v, geo_v, (largeur, hauteur));
        s.ligne(ligne_element(v, hors));
    }
    if o.avec_ocr {
        afficher_texte(
            &mut s,
            &lignes_ocr,
            &lu.elements,
            ocr_s,
            o.zone.is_some() || o.tout || o.motif.is_some() || active.wid.is_none(),
            geo_capture,
        );
    }
    Ok(s)
}

/// La fenêtre regardée devient la fenêtre de travail (`ecran.py:noter_fenetre_travail`) — seulement si le lecteur
/// tient l'écran ou si personne ne le tient : un observateur ne déplace pas la fenêtre de travail d'un autre.
fn noter_fenetre_travail(d: &gardes::Dossiers, lecteur: &str, active: &super::Active) {
    let Some(wid) = active.wid else { return };
    let etat = gardes::lire(d);
    if etat.stop_en_vigueur().is_some() {
        return;
    }
    if etat.reservation.as_ref().is_none_or(|r| r.agent == lecteur) {
        gardes::noter_fenetre_travail(d, wid, &active.titre, "voir");
    }
}

/// `ecran.py:point_de_reference` : le centre écran de `--autour`.
async fn point_de_reference(
    e: &Etat,
    lecteur: &str,
    reference: &str,
    elements: &[Vu],
) -> Result<(i32, i32), Sortie> {
    if let Some(p) = point_xy(reference) {
        return Ok(p);
    }
    if args::est_ligne(reference) {
        return refs::resoudre_ligne(e, lecteur, reference)
            .await
            .map(|(p, _)| p)
            .map_err(|x| Sortie::echec(x.code.valeur(), format!("✗ --autour : {}", x.message)));
    }
    if let Some(motif) = reference.strip_prefix('@') {
        let (res, _) = lecture::trouver(e, lecteur, motif.trim(), None, false)
            .await
            .map_err(Sortie::usage)?;
        return match res.first() {
            Some(o) => Ok((o.cx, o.cy)),
            None => Err(Sortie::echec(
                2,
                format!("✗ --autour : « {} » introuvable à l'écran", motif.trim()),
            )),
        };
    }
    elements
        .iter()
        .find(|v| v.numero.to_string() == reference)
        .map(Vu::centre)
        .ok_or_else(|| {
            Sortie::usage(format!(
                "--autour {reference} : ni tN, ni @texte, ni id connu, ni X,Y"
            ))
        })
}

fn recouvre(l: &LigneLue, v: &Vu, taux: f64) -> bool {
    let ix = ((l.x + l.w).min(v.boite.0 + v.boite.2) - l.x.max(v.boite.0)).max(0) as i64;
    let iy = ((l.y + l.h).min(v.boite.1 + v.boite.3) - l.y.max(v.boite.1)).max(0) as i64;
    let petite = (l.w as i64 * l.h as i64).min(v.boite.2 as i64 * v.boite.3 as i64);
    (ix * iy) as f64 >= taux * petite as f64
}

/// `ecran.py:afficher_ocr_voir` : les lignes lues de la fenêtre active (toutes avec `--zone`/`--tout`/`--fenetre`),
/// sans celles qu'un élément nommé de l'arbre couvre déjà (à 80 %), 150 au plus ; toutes restent dans `texte.json`.
fn afficher_texte(
    s: &mut Sortie,
    lignes: &[LigneLue],
    elements: &[Vu],
    duree: f64,
    tout_afficher: bool,
    geo_capture: Option<Zone>,
) {
    let boite = if tout_afficher { None } else { geo_capture };
    let dans_fenetre = |l: &LigneLue| match boite {
        None => true,
        Some((bx, by, bl, bh)) => {
            let (cx, cy) = ((l.x + l.x + l.w) / 2, (l.y + l.y + l.h) / 2);
            cx >= bx && cx < bx + bl && cy >= by && cy < by + bh
        }
    };
    let couverte = |l: &LigneLue| {
        elements.iter().any(|v| {
            !v.nom.is_empty()
                && !ROLES_TEXTE.contains(&v.role.as_str())
                && v.boite.2 as i64 * v.boite.3 as i64 <= 40_000
                && recouvre(l, v, 0.8)
                && lecture::normaliser(&v.nom).contains(&lecture::normaliser(&l.texte))
        })
    };
    let montrees: Vec<(usize, &LigneLue)> = lignes
        .iter()
        .enumerate()
        .filter(|(_, l)| dans_fenetre(l) && !couverte(l))
        .collect();
    s.ligne(format!(
        "Texte lu sur la capture (OCR) — {} lignes à l'écran, {} {}, {duree:.1} s",
        lignes.len(),
        montrees.len(),
        if boite.is_none() {
            "affichées"
        } else {
            "dans la fenêtre active, hors AT-SPI"
        }
    ));
    for (k, l) in montrees.iter().take(MAX_LIGNES_VOIR) {
        s.ligne(lecture::afficher_ligne(&format!("t{}", k + 1), l));
    }
    if montrees.len() > MAX_LIGNES_VOIR {
        s.ligne(format!(
            "  … {} lignes de plus : `ecran texte` ou `ecran chercher \"…\"`",
            montrees.len() - MAX_LIGNES_VOIR
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn element(id: &str, role: &str, nom: &str, b: Zone) -> Element {
        let mut e = Element::factice(id, &format!(":1.9/a/{id}"));
        e.role = role.into();
        e.role_atspi = "push button".into();
        e.nom = nom.into();
        (e.x, e.y, e.w, e.h) = b;
        e.source = "atspi".into();
        e
    }

    fn vu(numero: u32, role: &str, nom: &str, b: Zone) -> Vu {
        Vu {
            numero,
            id: format!("e{numero}"),
            role: role.into(),
            role_atspi: String::new(),
            cle_source: String::new(),
            source: "atspi".into(),
            nom: nom.into(),
            texte: String::new(),
            boite: b,
            etats: vec![],
            wid: 7,
            hors_vue: false,
        }
    }

    /// Contrat F1 : la ligne telle que les scripts de la campagne la découpent (`awk '$2=="case" && index(…)'`,
    /// `awk '/bouton/ && index($0,t){print $1}'`, `grep -c 'bouton +« Copier »'`, `grep -q "champ .*(focus)"`,
    /// `grep -c "case .*Sélectionner ATT-.*coché"`).
    #[test]
    fn ligne_au_format_f1() {
        let l = ligne_element(&vu(12, "bouton", "Valider", (1340, 884, 120, 32)), false);
        assert_eq!(
            l,
            "  12  bouton       « Valider »                                  centre 1400,900  120×32"
        );
        let champs: Vec<&str> = l.split_whitespace().collect();
        assert_eq!((champs[0], champs[1]), ("12", "bouton"), "awk $1 et $2");
        let mut case = vu(3, "case", "Sélectionner ATT-0042", (10, 10, 20, 20));
        case.etats = vec!["coché".into()];
        let l = ligne_element(&case, false);
        assert!(
            l.starts_with("   3  case         « Sélectionner ATT-0042 »"),
            "{l}"
        );
        assert!(l.ends_with("centre 20,20  20×20  (coché)"), "{l}");
        let mut champ = vu(140, "champ", "", (100, 200, 300, 28));
        champ.texte = "bonjour⏎monde".into();
        champ.etats = vec!["focus".into()];
        let l = ligne_element(&champ, true);
        assert_eq!(
            l,
            " 140  champ                                                     centre 250,214  300×28  [texte : bonjour⏎monde]  (focus)  ⚠ HORS VUE (défiler avant de cliquer)"
        );
        assert!(l.contains("champ ") && l.contains("(focus)"));
    }

    #[test]
    fn filtres_de_la_liste_et_numerotation() {
        let ecran = (2560, 1440);
        let mut focus = element("e5", "champ", "Nom", (100, 300, 300, 28));
        focus.etats = vec!["focus".into(), "éditable".into(), "requis".into()];
        focus.texte = Some("ligne un\nligne deux".into());
        let mut cache = element("e6", "bouton", "Caché", (100, 400, 80, 30));
        cache.visible_source = false;
        let mut lu_sur_image = element("e7", "texte", "Lu sur l'image", (100, 500, 80, 14));
        lu_sur_image.cle_source = "ocr|7|100|500|80|14|Lu sur l'image".into();
        let elements = vec![
            element("e1", "bouton", "Valider", (100, 100, 120, 32)),
            // L'étiquette interne du bouton : même nom, boîte incluse → pas numérotée.
            element("e2", "texte", "Valider", (110, 105, 60, 20)),
            // Un conteneur géant (plus de 60 % de l'écran) : écarté.
            element("e3", "liste", "Tout", (0, 0, 2560, 1400)),
            // Un texte sans nom : écarté ; hors écran : écarté ; rôle inconnu de l'ancien outil : écarté.
            element("e4", "texte", "", (100, 200, 50, 14)),
            element("e8", "bouton", "Hors écran", (3000, 100, 80, 30)),
            element("e9", "progression", "Chargement", (100, 600, 200, 10)),
            focus,
            cache,
            lu_sur_image,
            element("e10", "bouton", "Annuler", (300, 100, 120, 32)),
        ];
        let (mut liste, mut vus) = (vec![], HashSet::new());
        assert!(!retenir(&elements, 7, ecran, &mut liste, &mut vus));
        let resume: Vec<(u32, &str, &str)> = liste
            .iter()
            .map(|v| (v.numero, v.id.as_str(), v.nom.as_str()))
            .collect();
        assert_eq!(
            resume,
            vec![
                (1, "e1", "Valider"),
                (2, "e5", "Nom"),
                (3, "e10", "Annuler")
            ]
        );
        // Les états : seulement ceux de l'ancien outil, dans son ordre ; le texte du champ sur une ligne.
        assert_eq!(liste[1].etats, vec!["focus".to_string()]);
        assert_eq!(liste[1].texte, "ligne un⏎ligne deux");
        // Un second passage (autre fenêtre) continue la numérotation et ne relist pas un doublon.
        assert!(!retenir(&elements[..1], 8, ecran, &mut liste, &mut vus));
        assert_eq!(liste.len(), 3);
        assert!(!retenir(
            &[element("e20", "lien", "Aide", (10, 10, 40, 14))],
            8,
            ecran,
            &mut liste,
            &mut vus
        ));
        assert_eq!((liste[3].numero, liste[3].wid), (4, 8));
    }

    #[test]
    fn hors_vue_de_sa_fenetre_ou_de_l_ecran() {
        let ecran = (2560, 1440);
        let dans = vu(1, "bouton", "Valider", (100, 100, 80, 30));
        assert!(!hors_vue(&dans, Some((0, 32, 2560, 1341)), ecran));
        // Le « Valider » d'un site bancaire annoncé en y = 1391 sous une fenêtre finissant en 1373.
        let sous = vu(2, "bouton", "Valider", (1000, 1376, 120, 30));
        assert!(hors_vue(&sous, Some((0, 32, 2560, 1341)), ecran));
        assert!(!hors_vue(&sous, None, ecran));
        assert!(hors_vue(
            &vu(3, "bouton", "Loin", (2600, 10, 20, 20)),
            None,
            ecran
        ));
    }

    #[test]
    fn options_comme_l_ancien_outil() {
        let o = analyser(
            &v(&["--zone", "10", "20", "300", "200", "--sans-marques"]),
            2560,
            1440,
        )
        .expect("zone");
        assert_eq!(o.zone, Some((10, 20, 300, 200)));
        assert!(o.sans_marques && o.avec_ocr && !o.rapide && o.mode == ModeVoulu::Fenetre);
        let o = analyser(
            &v(&["--sans-ocr", "--sans-marques", "--fenetre", "Logiciel métier V2"]),
            2560,
            1440,
        )
        .expect("campagne");
        assert!(!o.avec_ocr && o.motif.as_deref() == Some("Logiciel métier V2"));
        let o = analyser(&v(&["--tuile", "2x2", "3", "--tout"]), 2560, 1440).expect("tuile");
        assert_eq!(o.mode, ModeVoulu::Tuile((2, 2), 3));
        assert!(o.tout);
        let o = analyser(&v(&["--autour", "t3", "800x400", "--plein"]), 2560, 1440)
            .expect("autour puis plein");
        assert_eq!(
            o.mode,
            ModeVoulu::Plein,
            "--plein, lu après, l'emporte comme dans l'ancien outil"
        );
        let o = analyser(&v(&["--autour", "@Total"]), 2560, 1440).expect("autour");
        assert_eq!(o.mode, ModeVoulu::Autour("@Total".into(), (1200, 600)));
        let o = analyser(&v(&["--rapide", "--autour", "1400,900"]), 2560, 1440).expect("rapide");
        assert!(o.rapide && !o.avec_ocr);
        let o = analyser(&v(&["--apercu"]), 2560, 1440).expect("aperçu");
        assert_eq!(o.mode, ModeVoulu::Apercu);
        // Zone qui dépasse : rognée, et on le dit.
        let o =
            analyser(&v(&["--zone", "2500", "1400", "200", "100"]), 2560, 1440).expect("rognée");
        assert_eq!(o.zone, Some((2500, 1400, 60, 40)));
        assert_eq!(
            o.avertissements,
            vec!["⚠ zone rognée à l'écran : 60×40".to_string()]
        );
        // Les refus de l'ancien outil, mot pour mot.
        for (a, attendu) in [
            (v(&["--bidon"]), "option inconnue pour `voir` : --bidon"),
            (
                v(&["--rapide", "--tout"]),
                "--rapide ne lit pas les arbres : retire --fenetre/--tout",
            ),
            (
                v(&["--tuile", "2x2"]),
                "--tuile attend une grille et un numéro : --tuile 2x2 3",
            ),
            (
                v(&["--autour"]),
                "--autour attend tN, @\"texte\", un id ou X,Y [LxH]",
            ),
            (
                v(&["--zone", "1", "2", "3"]),
                "--zone attend 4 entiers : --zone X Y LARGEUR HAUTEUR",
            ),
            (
                v(&["--fenetre"]),
                "--fenetre attend un motif : --fenetre Calculatrice",
            ),
            (v(&["mot"]), "argument inattendu : mot"),
            (
                v(&["--rapide", "--autour", "t3"]),
                "--rapide --autour attend X,Y ; les ids nécessitent une lecture complète",
            ),
        ] {
            let e = analyser(&a, 2560, 1440).expect_err("refus");
            assert!(e.starts_with(attendu), "{a:?} : {e}");
        }
        assert_eq!(point_xy("1400,900"), Some((1400, 900)));
        assert_eq!(point_xy("1400"), None);
        assert_eq!(point_xy("a,b"), None);
    }

    #[test]
    fn lignes_de_texte_filtrees_par_la_fenetre_et_l_arbre() {
        let mot = |t: &str, x: i32, y: i32, w: i32| pixels::Mot {
            texte: t.into(),
            conf: 90.0,
            x,
            y,
            w,
            h: 14,
        };
        let lignes = pixels::regrouper(&[
            mot("Valider", 110, 108, 60),   // couvert par le bouton « Valider »
            mot("Bienvenue", 100, 300, 90), // dans la fenêtre, pas dans l'arbre
            mot("Ailleurs", 1500, 900, 70), // hors de la fenêtre active
        ]);
        let elements = vec![vu(1, "bouton", "Valider", (100, 100, 120, 32))];
        let mut s = Sortie::nouvelle();
        afficher_texte(
            &mut s,
            &lignes,
            &elements,
            0.8,
            false,
            Some((50, 50, 800, 600)),
        );
        let sortie: Vec<&str> = s.stdout.lines().collect();
        assert_eq!(
            sortie[0],
            "Texte lu sur la capture (OCR) — 3 lignes à l'écran, 1 dans la fenêtre active, hors AT-SPI, 0.8 s"
        );
        // Le numéro tN reste celui de la liste COMPLÈTE (texte.json) : « Bienvenue » est t2.
        assert_eq!(
            sortie[1],
            "   t2  « Bienvenue »  centre 145,307  90×14  conf 90"
        );
        assert_eq!(sortie.len(), 2);
        // Avec --zone / --tout / --fenetre : tout est affiché, hors ce que l'arbre couvre.
        let mut s = Sortie::nouvelle();
        afficher_texte(
            &mut s,
            &lignes,
            &elements,
            0.8,
            true,
            Some((50, 50, 800, 600)),
        );
        assert!(
            s.stdout.starts_with(
                "Texte lu sur la capture (OCR) — 3 lignes à l'écran, 2 affichées, 0.8 s"
            ),
            "{}",
            s.stdout
        );
        assert!(s.stdout.contains("   t3  « Ailleurs »"));
    }
}
