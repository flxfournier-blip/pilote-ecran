//! Le texte lu sur la capture PLEINE RÉSOLUTION, pour n'importe quelle appli (avec ou sans arbre) : `texte`,
//! `chercher`, `lire` (numéro de `voir`, `tN`, `--zone`, `@"ancre"`) et `attendre` sur des pixels — portés de
//! `ecran.py` (`cmd_texte`, `cmd_chercher`, `trouver`, `lire_par_ocr`, `cmd_lire`, `cmd_attendre`) et de
//! `perception.py` (`ocr`, `lignes`, `chercher`, `proches`).
//!
//! Mêmes lignes de sortie (contrat F2, F3) : `  @k  « texte »  centre X,Y  boîte x,y L×H  conf N  [source]` et
//! `   tN  « texte »  centre X,Y  L×H  conf N`. Mêmes fichiers : `texte.json` et `texte.png`.
//! Écarts dits : ni Indra ni la passe « boutons colorés » d'OpenCV (quatre passes tesseract à la place : globale,
//! bloc, deux adaptatives) ; la recherche tolère en plus les mots collés ou coupés par l'OCR (`pixels::chercher`).

use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::agir::gardes;
use crate::arbre::Demande as DemandeLecteur;
use crate::pixels::{self, Image, LigneLue, Mot, Reglages};
use crate::pont::Etat;

use super::refs::{self, LigneVue, VueTexte};
use super::{args, dessin, Demande, Sortie, Zone, SEUIL_VIEUX};

/// Confiance tesseract en dessous de laquelle un mot est ignoré (`perception.CONF_MIN`).
pub const CONF_MIN: i64 = 60;
/// Le texte d'interface fait ~10 px : agrandi ×2 avant lecture (`perception.AGRANDIR`).
const AGRANDIR: u32 = 2;
/// Le cadre écrit son étiquette à l'écran : elle n'est pas du contenu (`ecran.py:SIGNATURES_CADRE`).
const SIGNATURES_CADRE: &[&str] = &[
    "pilote l ecran",
    "bouge la souris pour l arreter",
    "tu as bouge la souris",
];

/// Ce qu'une lecture a rendu.
pub struct Lecture {
    pub img: Image,
    pub origine: (i32, i32),
    pub mots: Vec<Mot>,
    pub lignes: Vec<LigneLue>,
    pub capture_s: f64,
    pub ocr_s: f64,
}

/// « Espèces » = « especes » = « ESPÈCES » ; ponctuation ignorée (`perception.normaliser`).
pub fn normaliser(s: &str) -> String {
    pixels::jetons(s).join(" ")
}

/// Enlève les lignes qui sont l'étiquette du cadre (`ecran.py:retirer_cadre`), puis regroupe en lignes.
pub fn sans_cadre(mots: Vec<Mot>) -> (Vec<Mot>, Vec<LigneLue>) {
    let mut gardes: Vec<Mot> = vec![];
    for li in pixels::regrouper(&mots) {
        let n = normaliser(&li.texte);
        if !SIGNATURES_CADRE.iter().any(|s| n.contains(s)) {
            gardes.extend(li.mots);
        }
    }
    let lignes = pixels::regrouper(&gardes);
    (gardes, lignes)
}

/// Les mots et les lignes d'une image (origine écran `origine`). `psm` : 11 (texte épars) ou 6 (bloc).
pub async fn lire_image(
    img: &Image,
    origine: (i32, i32),
    conf: Option<i64>,
    psm: u8,
) -> Result<(Vec<Mot>, Vec<LigneLue>), String> {
    if !pixels::disponible() {
        return Err("tesseract absent du PATH".into());
    }
    let reglages = Reglages {
        psm,
        bloc: psm != 6,
        adaptatives: true,
        conf_min: conf.unwrap_or(CONF_MIN) as f64,
        symboles: true,
    };
    let mots =
        pixels::lire_mots_regles(img, origine, AGRANDIR, reglages, super::echeance_ocr()).await?;
    Ok(sans_cadre(mots))
}

/// `ecran.py:lire_ecran` : capture de `zone` (l'écran entier par défaut) puis lecture.
pub async fn lire_ecran(
    e: &Etat,
    zone: Option<Zone>,
    conf: Option<i64>,
    psm: u8,
) -> Result<Lecture, String> {
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let t0 = Instant::now();
    let (img, ox, oy) = super::capturer(e, zone.unwrap_or((0, 0, largeur, hauteur))).await?;
    let capture_s = t0.elapsed().as_secs_f64();
    let t1 = Instant::now();
    let (mots, lignes) = lire_image(&img, (ox, oy), conf, psm)
        .await
        .map_err(|m| format!("lecture du texte impossible : {m}"))?;
    Ok(Lecture {
        img,
        origine: (ox, oy),
        mots,
        lignes,
        capture_s,
        ocr_s: t1.elapsed().as_secs_f64(),
    })
}

fn centre(l: &LigneLue) -> (i32, i32) {
    ((l.x + l.x + l.w) / 2, (l.y + l.y + l.h) / 2)
}

/// `ecran.py:afficher_ligne` (contrat F3).
pub fn afficher_ligne(id: &str, l: &LigneLue) -> String {
    let (cx, cy) = centre(l);
    format!(
        "{id:>5}  « {} »  centre {cx},{cy}  {}×{}  conf {}",
        l.texte,
        l.w,
        l.h,
        l.conf.round() as i64
    )
}

/// Une ligne au format de `texte.json` (sans ses mots).
pub fn ligne_json(id: &str, l: &LigneLue) -> Value {
    let (cx, cy) = centre(l);
    json!({"texte": l.texte, "x": l.x, "y": l.y, "l": l.w, "h": l.h, "cx": cx, "cy": cy,
           "conf": l.conf.round() as i64, "id": id})
}

fn mot_json(m: &Mot) -> Value {
    let (cx, cy) = m.centre();
    json!({"texte": m.texte, "conf": m.conf.round() as i64, "x": m.x, "y": m.y, "l": m.w, "h": m.h,
           "cx": cx, "cy": cy, "source": "ocr"})
}

/// `ecran.py:memoriser_texte` : `texte.json` + l'image de référence `texte.png`, et la table des lignes du lecteur
/// (`cliquer tN` vérifie ensuite que la ligne est toujours là, au même endroit, avant de cliquer).
pub async fn memoriser_texte(
    e: &Etat,
    lecteur: &str,
    lu: &Lecture,
    zone: Option<Zone>,
    ts: f64,
) -> Result<(), String> {
    let d = &e.milieu.dossiers;
    super::ecrire_png(d, "texte.png", lu.img.clone()).await?;
    let lignes: Vec<Value> = lu
        .lignes
        .iter()
        .enumerate()
        .map(|(k, l)| ligne_json(&format!("t{}", k + 1), l))
        .collect();
    let doc = json!({
        "ts": ts, "zone": zone.map(|z| [z.0, z.1, z.2, z.3]), "image": "texte.png", "agent": lecteur,
        "lignes": lignes, "mots": lu.mots.iter().map(mot_json).collect::<Vec<_>>(), "par": "ecran-service",
    });
    super::ecrire_fichier(d, "texte.json", doc.to_string().as_bytes())?;
    let active = super::fenetre_active(e).await;
    let (ox, oy) = lu.origine;
    let vues = lu
        .lignes
        .iter()
        .enumerate()
        .map(|(k, l)| {
            let temoin = (k < refs::TEMOINS_MAX).then(|| {
                // 4 px de marge autour de la ligne, bornés à la capture (`ecran.py:resoudre_texte`).
                let x0 = (l.x - 4).max(ox);
                let y0 = (l.y - 4).max(oy);
                let x1 = (l.x + l.w + 4).min(ox + lu.img.w as i32);
                let y1 = (l.y + l.h + 4).min(oy + lu.img.h as i32);
                (
                    pixels::rogner(&lu.img, x0 - ox, y0 - oy, x1 - x0, y1 - y0),
                    (x0, y0),
                )
            });
            LigneVue {
                id: format!("t{}", k + 1),
                texte: l.texte.clone(),
                boite: (l.x, l.y, l.w, l.h),
                centre: centre(l),
                temoin,
            }
        })
        .collect();
    refs::retenir_texte(
        lecteur,
        VueTexte {
            ts,
            wid_actif: active.wid,
            titre: active.titre,
            lignes: vues,
        },
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// texte

/// `ecran texte [--zone X Y L H | --fenetre-active] [--conf N] [--json]`.
pub async fn texte(e: Etat, d: Demande) -> Sortie {
    match texte_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn texte_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let mut reste = d.args.clone();
    let (mut zone, rognee) =
        args::extraire_zone(&mut reste, largeur, hauteur).map_err(Sortie::usage)?;
    if let Some(r) = rognee {
        s.avertir(r);
    }
    let conf = match args::extraire_option(&mut reste, "--conf").map_err(Sortie::usage)? {
        Some(v) => Some(args::entier(&v, "--conf", Some(0), Some(100)).map_err(Sortie::usage)?),
        None => None,
    };
    args::options_valides(&reste, &["--fenetre-active", "--json"], "texte")
        .map_err(Sortie::usage)?;
    if let Some(mot) = args::libres(&reste).first() {
        return Err(Sortie::usage(format!("argument inattendu : {mot}")).avec_avertissements(&s));
    }
    if reste.iter().any(|a| a == "--fenetre-active") {
        if zone.is_some() {
            return Err(Sortie::usage("--zone et --fenetre-active sont exclusifs"));
        }
        if let Some(g) = super::fenetre_active(e).await.geo {
            zone = Some(super::zone_fenetre(g, largeur, hauteur));
        }
    }
    let (etat, bandeau) = super::ligne_etat(&e.milieu.dossiers, &d.lecteur);
    if let Some(b) = bandeau {
        s.avertir(b);
    }
    gardes::rafraichir_actif(&e.milieu.dossiers, &d.lecteur);
    let t0 = Instant::now();
    let lu = lire_ecran(e, zone, conf, 11)
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    memoriser_texte(e, &d.lecteur, &lu, zone, super::maintenant())
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    if zone.is_none() {
        // Une lecture plein écran est aussi la référence de `ecran diff` (l'écran d'avant le prochain geste).
        let _ = super::avant::reference_depuis_texte(e).await;
    }
    s.phases = Some(json!({"capture": lu.capture_s, "ocr": lu.ocr_s}));
    if reste.iter().any(|a| a == "--json") {
        let lignes: Vec<Value> = lu
            .lignes
            .iter()
            .enumerate()
            .map(|(k, l)| ligne_json(&format!("t{}", k + 1), l))
            .collect();
        s.ligne(
            json!({"etat": etat, "zone": zone.map(|z| [z.0, z.1, z.2, z.3]), "lignes": lignes})
                .to_string(),
        );
    } else {
        s.ligne(etat);
        let ou = match zone {
            Some(z) => format!("zone {}×{} à {},{}", z.2, z.3, z.0, z.1),
            None => format!("écran {largeur}×{hauteur}"),
        };
        s.ligne(format!(
            "Texte lu ({ou}) — {} lignes, {} mots en {:.1} s ; `cliquer tN`, `lire tN`",
            lu.lignes.len(),
            lu.mots.len(),
            t0.elapsed().as_secs_f64()
        ));
        for (k, l) in lu.lignes.iter().enumerate() {
            s.ligne(afficher_ligne(&format!("t{}", k + 1), l));
        }
    }
    if lu.lignes.is_empty() {
        s.code = 2;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------------------------
// chercher

/// Une occurrence d'un motif (`perception.chercher`, ou un nom d'élément de la dernière vue).
#[derive(Clone, Debug, PartialEq)]
pub struct Occ {
    pub texte: String,
    pub x: i32,
    pub y: i32,
    pub l: i32,
    pub h: i32,
    pub cx: i32,
    pub cy: i32,
    pub conf: i64,
    pub source: String,
}

impl Occ {
    pub fn json(&self) -> Value {
        json!({"texte": self.texte, "x": self.x, "y": self.y, "l": self.l, "h": self.h,
               "cx": self.cx, "cy": self.cy, "conf": self.conf, "source": self.source})
    }
}

/// `ecran.py:afficher_occurrence` (contrat F2).
pub fn afficher_occurrence(k: usize, o: &Occ) -> String {
    format!(
        "  @{k}  « {} »  centre {},{}  boîte {},{} {}×{}  conf {}  [{}]",
        o.texte, o.cx, o.cy, o.x, o.y, o.l, o.h, o.conf, o.source
    )
}

/// Recherche EXACTE (`--exact`) : suite de mots consécutifs d'une ligne, casse et accents compris ; un petit mot
/// de 3 lettres au plus mal lu peut être sauté après le premier (`perception.chercher`, `exact=True`).
pub fn chercher_exact(lignes: &[LigneLue], motif: &str) -> Vec<Occ> {
    let cible: Vec<&str> = motif.split_whitespace().collect();
    if cible.is_empty() {
        return vec![];
    }
    let mut out = vec![];
    for li in lignes {
        let jetons: Vec<(&str, usize)> = li
            .mots
            .iter()
            .enumerate()
            .flat_map(|(i, m)| m.texte.split_whitespace().map(move |j| (j, i)))
            .collect();
        for i in 0..jetons.len() {
            let (mut j, mut k, mut saute) = (i, 0, false);
            let mut pris: Vec<usize> = vec![];
            while k < cible.len() && j < jetons.len() {
                if jetons[j].0 == cible[k] {
                    if pris.last() != Some(&jetons[j].1) {
                        pris.push(jetons[j].1);
                    }
                    j += 1;
                    k += 1;
                } else if !pris.is_empty() && !saute && jetons[j].0.chars().count() <= 3 {
                    saute = true;
                    j += 1;
                } else {
                    break;
                }
            }
            if k == cible.len() {
                let ms: Vec<&Mot> = pris.iter().filter_map(|p| li.mots.get(*p)).collect();
                let x0 = ms.iter().map(|m| m.x).min().unwrap_or(0);
                let y0 = ms.iter().map(|m| m.y).min().unwrap_or(0);
                let x1 = ms.iter().map(|m| m.x + m.w).max().unwrap_or(0);
                let y1 = ms.iter().map(|m| m.y + m.h).max().unwrap_or(0);
                out.push(Occ {
                    texte: ms
                        .iter()
                        .map(|m| m.texte.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    x: x0,
                    y: y0,
                    l: x1 - x0,
                    h: y1 - y0,
                    cx: (x0 + x1) / 2,
                    cy: (y0 + y1) / 2,
                    conf: ms.iter().map(|m| m.conf).fold(100.0, f64::min).round() as i64,
                    source: "ocr".into(),
                });
            }
        }
    }
    out
}

/// Où est `motif` dans les lignes lues ?
pub fn chercher_lignes(lignes: &[LigneLue], motif: &str, exact: bool) -> Vec<Occ> {
    if exact {
        return chercher_exact(lignes, motif);
    }
    pixels::chercher(lignes, motif)
        .into_iter()
        .map(|o| Occ {
            cx: (o.x + o.x + o.w) / 2,
            cy: (o.y + o.y + o.h) / 2,
            texte: o.texte,
            x: o.x,
            y: o.y,
            l: o.w,
            h: o.h,
            conf: o.conf.round() as i64,
            source: "ocr".into(),
        })
        .collect()
}

/// Les `n` lignes lues qui ressemblent le plus au motif : un « introuvable » utile plutôt que muet.
pub fn proches<'a>(lignes: &'a [LigneLue], motif: &str, n: usize) -> Vec<&'a LigneLue> {
    let mut notes: Vec<(f64, &LigneLue)> = lignes
        .iter()
        .map(|l| (pixels::proximite(l, motif), l))
        .collect();
    notes.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    notes.into_iter().take(n).map(|(_, l)| l).collect()
}

fn ligne_proche(l: &LigneLue) -> String {
    let (cx, cy) = centre(l);
    format!("     proche : « {} » centre {cx},{cy}", l.texte)
}

/// La liste d'éléments de la dernière `voir` du lecteur, si elle vaut encore pour chercher un nom
/// (`ecran.py:elements_frais`) : moins de 60 s, aucune action depuis, et toujours la même fenêtre active.
async fn elements_frais(e: &Etat, lecteur: &str) -> Option<refs::VueElements> {
    let v = refs::elements(lecteur)?;
    if super::maintenant() - v.ts > SEUIL_VIEUX || refs::derniere_action() > v.ts {
        return None;
    }
    let vue = v.wid_actif?;
    (super::fenetre_active(e).await.wid == Some(vue)).then_some(v)
}

/// `ecran.py:trouver` : les noms de la dernière vue d'abord (fraîche, fenêtre active, nom identique), sinon capture
/// pleine résolution + lecture à l'instant. Rend les occurrences et, si l'image a été lue, ses lignes.
pub async fn trouver(
    e: &Etat,
    lecteur: &str,
    motif: &str,
    zone: Option<Zone>,
    exact: bool,
) -> Result<(Vec<Occ>, Option<Lecture>), String> {
    if let Some(v) = elements_frais(e, lecteur).await {
        let voulu = if exact {
            motif.to_string()
        } else {
            normaliser(motif)
        };
        let res: Vec<Occ> = v
            .elements
            .iter()
            .filter(|el| {
                let nom = if exact {
                    el.nom.clone()
                } else {
                    normaliser(&el.nom)
                };
                let (cx, cy) = (el.boite.0 + el.boite.2 / 2, el.boite.1 + el.boite.3 / 2);
                !el.nom.is_empty()
                    && nom == voulu
                    && zone
                        .is_none_or(|z| cx >= z.0 && cx < z.0 + z.2 && cy >= z.1 && cy < z.1 + z.3)
            })
            .map(|el| Occ {
                texte: el.nom.clone(),
                x: el.boite.0,
                y: el.boite.1,
                l: el.boite.2,
                h: el.boite.3,
                cx: el.boite.0 + el.boite.2 / 2,
                cy: el.boite.1 + el.boite.3 / 2,
                conf: 100,
                source: format!("atspi #{} {}", el.numero, el.role),
            })
            .collect();
        if !res.is_empty() {
            return Ok((res, None));
        }
    }
    let lu = lire_ecran(e, zone, None, 11).await?;
    Ok((chercher_lignes(&lu.lignes, motif, exact), Some(lu)))
}

/// `ecran chercher "texte" ["texte2"…] [--zone X Y L H] [--exact] [--json]`.
pub async fn chercher(e: Etat, d: Demande) -> Sortie {
    match chercher_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn chercher_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let mut reste = d.args.clone();
    let (zone, rognee) =
        args::extraire_zone(&mut reste, largeur, hauteur).map_err(Sortie::usage)?;
    if let Some(r) = rognee {
        s.avertir(r);
    }
    args::options_valides(&reste, &["--exact", "--json"], "chercher").map_err(Sortie::usage)?;
    let motifs = args::libres(&reste);
    if motifs.is_empty() {
        return Err(Sortie::usage(
            "usage : ecran chercher \"texte\" [\"texte2\"…] [--zone X Y L H] [--exact]",
        ));
    }
    let exact = reste.iter().any(|a| a == "--exact");
    let (etat, bandeau) = super::ligne_etat(&e.milieu.dossiers, &d.lecteur);
    if let Some(b) = bandeau {
        s.avertir(b);
    }
    gardes::rafraichir_actif(&e.milieu.dossiers, &d.lecteur);
    // Une seule capture et une seule lecture pour tous les motifs.
    let mut lu: Option<Lecture> = None;
    let mut resultats: Vec<(String, Vec<Occ>)> = vec![];
    for m in &motifs {
        let res = match &lu {
            Some(l) => chercher_lignes(&l.lignes, m, exact),
            None => {
                let (res, lecture) = trouver(e, &d.lecteur, m, zone, exact)
                    .await
                    .map_err(|err| Sortie::usage(err).avec_avertissements(&s))?;
                lu = lecture;
                res
            }
        };
        resultats.push((m.clone(), res));
    }
    let manque = resultats.iter().any(|(_, r)| r.is_empty());
    if reste.iter().any(|a| a == "--json") {
        let mut carte = serde_json::Map::new();
        for (m, r) in &resultats {
            carte.insert(
                m.clone(),
                json!(r.iter().map(Occ::json).collect::<Vec<_>>()),
            );
        }
        s.ligne(json!({"etat": etat, "resultats": carte}).to_string());
    } else {
        s.ligne(etat);
        for (m, res) in &resultats {
            if res.is_empty() {
                s.ligne(format!("« {m} » : INTROUVABLE à l'écran"));
                if lu.is_none() {
                    lu = lire_ecran(e, zone, None, 11).await.ok();
                }
                if let Some(l) = &lu {
                    for li in proches(&l.lignes, m, 3) {
                        s.ligne(ligne_proche(li));
                    }
                }
            } else {
                s.ligne(format!(
                    "« {m} » : {} occurrence(s){}",
                    res.len(),
                    if res.len() > 1 {
                        "  → `cliquer @\"…\" --n K` pour choisir"
                    } else {
                        ""
                    }
                ));
                for (k, o) in res.iter().enumerate() {
                    s.ligne(afficher_occurrence(k + 1, o));
                }
            }
        }
    }
    if let Some(l) = &lu {
        s.phases = Some(json!({"capture": l.capture_s, "ocr": l.ocr_s}));
    }
    if manque {
        s.code = 2;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------------------------
// lire

/// `ecran lire <numéro> | tN | --zone X Y L H | @"ancre" [--autour LxH]` (`lire eN` reste servi par `GET /texte`).
pub async fn lire(e: Etat, d: Demande) -> Sortie {
    match lire_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn lire_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    const USAGE: &str =
        "usage : ecran lire <id> | eN | tN | --zone X Y L H | @\"ancre\" [--autour LxH]";
    if d.args.is_empty() {
        return Err(Sortie::usage(USAGE));
    }
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let mut reste = d.args.clone();
    let (zone, rognee) =
        args::extraire_zone(&mut reste, largeur, hauteur).map_err(Sortie::usage)?;
    if let Some(r) = rognee {
        s.avertir(r);
    }
    let autour = args::extraire_option(&mut reste, "--autour").map_err(Sortie::usage)?;
    args::options_valides(&reste, &[], "lire").map_err(Sortie::usage)?;
    let refs_ = args::libres(&reste);
    let premiere = refs_.first().map(String::as_str);
    let par_image =
        zone.is_some() || premiere.is_some_and(|r| r.starts_with('@') || args::est_ligne(r));
    if par_image {
        if zone.is_some() && !refs_.is_empty() {
            return Err(Sortie::usage(
                "--zone OU une référence (tN, @texte), pas les deux",
            ));
        }
        return lire_par_image(
            e,
            d,
            s,
            zone,
            premiere,
            autour.as_deref(),
            (largeur, hauteur),
        )
        .await;
    }
    if autour.is_some() {
        return Err(Sortie::usage("--autour ne s'utilise qu'avec @\"ancre\""));
    }
    let Some(numero) = premiere else {
        return Err(Sortie::usage(USAGE));
    };
    if !args::est_numero(numero) {
        return Err(Sortie::usage(format!(
            "référence illisible : « {numero} » — {USAGE}"
        )));
    }
    lire_numero(e, d, s, numero).await
}

/// `lire <numéro>` : le texte complet de l'élément numéroté par la dernière `voir`, lu par son `eN` (interface
/// Texte de l'objet ou DOM de la page) — sans image.
async fn lire_numero(e: &Etat, d: &Demande, mut s: Sortie, numero: &str) -> Result<Sortie, Sortie> {
    let Some(vue) = refs::elements(&d.lecteur) else {
        return Err(Sortie::usage(
            "pas de liste d'éléments : lance d'abord `ecran voir`",
        ));
    };
    let age = super::maintenant() - vue.ts;
    if age > SEUIL_VIEUX {
        s.avertir(format!(
            "⚠ liste d'éléments vieille de {} s — l'écran a pu changer",
            age as i64
        ));
    }
    let n: u32 = numero.parse().unwrap_or(0);
    let Some(el) = vue.elements.iter().find(|x| x.numero == n) else {
        return Err(Sortie::usage(format!("élément {numero} inconnu")).avec_avertissements(&s));
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let demande = DemandeLecteur::Texte {
        id: el.id.clone(),
        repondre: tx,
    };
    if e.cibles.send(demande).await.is_err() {
        return Err(Sortie::usage(
            "lecteur AT-SPI indisponible : relance dans un instant",
        ));
    }
    let (code, v) = match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(r)) => r,
        _ => return Err(Sortie::usage("lecture du texte trop longue (plus de 10 s)")),
    };
    let texte = v.get("texte").and_then(|t| t.as_str()).unwrap_or("");
    if code == 200 && !texte.is_empty() {
        s.ligne(texte);
        return Ok(s);
    }
    if code == 200 || code == 204 {
        return Err(Sortie::usage(format!(
            "élément {numero} « {} » ({}) : aucun texte exposé par l'application — `ecran lire --zone {} {} {} {}` lit ses pixels",
            el.nom, el.id, el.boite.0, el.boite.1, el.boite.2, el.boite.3
        ))
        .avec_avertissements(&s));
    }
    Err(
        Sortie::usage("élément introuvable (écran changé ?) — refais `ecran voir`")
            .avec_avertissements(&s),
    )
}

/// `ecran.py:lire_par_ocr` : le texte de la zone, lu en mode bloc (`--psm 6`, l'ordre de lecture est gardé).
async fn lire_par_image(
    e: &Etat,
    d: &Demande,
    mut s: Sortie,
    zone: Option<Zone>,
    reference: Option<&str>,
    autour: Option<&str>,
    (largeur, hauteur): (i32, i32),
) -> Result<Sortie, Sortie> {
    let zone = match (zone, reference) {
        (Some(z), _) => z,
        (None, Some(r)) if r.starts_with('@') => {
            let (l, h) = match autour {
                Some(a) => args::taille(a).ok_or_else(|| {
                    Sortie::usage("--autour attend LARGEURxHAUTEUR, ex. --autour 1200x300")
                })?,
                None => (1000, 200),
            };
            let ancre = r[1..].trim();
            let (res, _) = trouver(e, &d.lecteur, ancre, None, false)
                .await
                .map_err(Sortie::usage)?;
            if res.is_empty() {
                return Err(Sortie::echec(
                    2,
                    format!("✗ ancre « {ancre} » introuvable à l'écran"),
                ));
            }
            if res.len() > 1 {
                let mut m = format!(
                    "✗ ancre « {ancre} » ambiguë ({} occurrences) — prends une zone : `lire --zone X Y L H`",
                    res.len()
                );
                for (k, o) in res.iter().enumerate() {
                    m.push('\n');
                    m.push_str(&afficher_occurrence(k + 1, o));
                }
                return Err(Sortie::echec(2, m));
            }
            let (x, y) = ((res[0].cx - l / 2).max(0), (res[0].cy - h / 2).max(0));
            (x, y, l.min(largeur - x), h.min(hauteur - y))
        }
        (None, Some(r)) => {
            if autour.is_some() {
                return Err(Sortie::usage("--autour ne s'utilise qu'avec @\"ancre\""));
            }
            let Some((vue, ligne)) = refs::ligne(&d.lecteur, r) else {
                return Err(Sortie::usage(
                    "pas de lignes lues : lance d'abord `ecran texte` ou `ecran voir`",
                ));
            };
            let Some(li) = ligne else {
                return Err(Sortie::usage(format!(
                    "ligne {r} inconnue (t1…t{})",
                    vue.lignes.len()
                )));
            };
            let (x, y) = ((li.boite.0 - 6).max(0), (li.boite.1 - 4).max(0));
            (
                x,
                y,
                (li.boite.2 + 12).min(largeur - x),
                (li.boite.3 + 8).min(hauteur - y),
            )
        }
        (None, None) => return Err(Sortie::usage("lire : --zone X Y L H, tN ou @\"ancre\"")),
    };
    let (etat, bandeau) = super::ligne_etat(&e.milieu.dossiers, &d.lecteur);
    if let Some(b) = bandeau {
        s.avertir(b);
    }
    gardes::rafraichir_actif(&e.milieu.dossiers, &d.lecteur);
    let lu = lire_ecran(e, Some(zone), None, 6)
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    s.phases = Some(json!({"capture": lu.capture_s, "ocr": lu.ocr_s}));
    s.ligne(etat);
    let conf = if lu.mots.is_empty() {
        0
    } else {
        (lu.mots.iter().map(|m| m.conf).sum::<f64>() / lu.mots.len() as f64).round() as i64
    };
    s.ligne(format!(
        "[OCR psm 6, zone {}×{} à {},{}, {} lignes, conf moy {conf}]",
        zone.2,
        zone.3,
        zone.0,
        zone.1,
        lu.lignes.len()
    ));
    for l in &lu.lignes {
        s.ligne(&l.texte);
    }
    if lu.lignes.is_empty() {
        s.code = 2;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------------------------
// attendre (sur des pixels)

/// `ecran attendre --texte "…" | --disparu "…" | --stable S [--zone X Y L H] [--max S] [--pas MS]` quand l'attente
/// porte sur une zone de pixels ou cumule des conditions (`ecran.py:cmd_attendre`) : capture, lecture si un texte est
/// attendu, comparaison si l'immobilité est attendue ; plusieurs conditions = toutes. Lecture seule, permise sous STOP.
pub async fn attendre(e: Etat, d: Demande) -> Sortie {
    match attendre_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn attendre_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let mut reste = d.args.clone();
    let (zone, rognee) =
        args::extraire_zone(&mut reste, largeur, hauteur).map_err(Sortie::usage)?;
    if let Some(r) = rognee {
        s.avertir(r);
    }
    let texte = args::extraire_option(&mut reste, "--texte").map_err(Sortie::usage)?;
    let disparu = args::extraire_option(&mut reste, "--disparu").map_err(Sortie::usage)?;
    let borne =
        |v: Option<String>, nom: &str, mini: i64, maxi: i64| -> Result<Option<i64>, Sortie> {
            v.map(|x| args::entier(&x, nom, Some(mini), Some(maxi)).map_err(Sortie::usage))
                .transpose()
        };
    let immobile = borne(
        args::extraire_option(&mut reste, "--stable").map_err(Sortie::usage)?,
        "--stable (s)",
        1,
        60,
    )?
    .map(|v| v as f64);
    let maxi = borne(
        args::extraire_option(&mut reste, "--max").map_err(Sortie::usage)?,
        "--max (s)",
        1,
        600,
    )?;
    let pas = borne(
        args::extraire_option(&mut reste, "--pas").map_err(Sortie::usage)?,
        "--pas (ms)",
        200,
        10_000,
    )?;
    args::options_valides(&reste, &[], "attendre").map_err(Sortie::usage)?;
    let libres = args::libres(&reste);
    if texte.is_none() && disparu.is_none() && immobile.is_none() {
        if zone.is_some() || maxi.is_some() || pas.is_some() {
            return Err(Sortie::usage(
                "--zone/--max/--pas vont avec --texte, --disparu ou --stable",
            ));
        }
        let secs = match libres.first() {
            Some(v) => {
                args::entier(v, "durée (s)", Some(0), Some(60)).map_err(Sortie::usage)? as f64
            }
            None => 1.0,
        };
        tokio::time::sleep(Duration::from_secs_f64(secs)).await;
        s.ligne(format!("✓ attendu {} s", super::g(secs)));
        return Ok(s);
    }
    if !libres.is_empty() {
        return Err(Sortie::usage(
            "durée ET condition : la durée maximale se donne par --max S",
        ));
    }
    let maxi = maxi.unwrap_or(60) as f64;
    let pas = Duration::from_millis(pas.unwrap_or(500) as u64);
    let debut = Instant::now();
    let capture = zone.unwrap_or((0, 0, largeur, hauteur));
    let mut precedente: Option<(Image, Instant)> = None;
    let mut immobile_depuis: Option<Instant> = None;
    let mut lignes: Vec<LigneLue> = vec![];
    let mut vu: Vec<Occ> = vec![];
    let mut dernier_actif = Instant::now() - Duration::from_secs(60);
    loop {
        if dernier_actif.elapsed() >= Duration::from_secs(10) {
            dernier_actif = Instant::now();
            gardes::rafraichir_actif(&e.milieu.dossiers, &d.lecteur);
        }
        let (img, ox, oy) = super::capturer(e, capture)
            .await
            .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
        let mut conditions: Vec<bool> = vec![];
        if texte.is_some() || disparu.is_some() {
            lignes = lire_image(&img, (ox, oy), None, 11)
                .await
                .map_err(|m| Sortie::usage(format!("lecture du texte impossible : {m}")))?
                .1;
        }
        if let Some(t) = &texte {
            vu = chercher_lignes(&lignes, t, false);
            conditions.push(!vu.is_empty());
        }
        if let Some(t) = &disparu {
            conditions.push(chercher_lignes(&lignes, t, false).is_empty());
        }
        if let Some(duree) = immobile {
            let maintenant = Instant::now();
            let pareil = precedente.as_ref().is_some_and(|(p, _)| {
                dessin::comparer(p, &img, &dessin::zones_ignorees(largeur), (ox, oy))
                    .map(|d| d.pct < 0.05)
                    .unwrap_or(false)
            });
            if pareil {
                immobile_depuis = immobile_depuis.or(precedente.as_ref().map(|(_, t)| *t));
            } else {
                immobile_depuis = None;
            }
            precedente = Some((img, maintenant));
            conditions.push(
                immobile_depuis
                    .is_some_and(|d| maintenant.duration_since(d).as_secs_f64() >= duree),
            );
        }
        let duree = debut.elapsed().as_secs_f64();
        if conditions.iter().all(|c| *c) {
            let mut quoi = vec![];
            if let (Some(t), Some(o)) = (&texte, vu.first()) {
                quoi.push(format!("« {t} » vu en {},{}", o.cx, o.cy));
            }
            if let Some(t) = &disparu {
                quoi.push(format!("« {t} » disparu"));
            }
            if let Some(i) = immobile {
                quoi.push(format!("écran immobile depuis {} s", super::g(i)));
            }
            s.ligne(format!("✓ {} — après {duree:.1} s", quoi.join(" ; ")));
            return Ok(s);
        }
        if duree >= maxi {
            let mut m = format!("✗ condition non remplie en {} s", super::g(maxi));
            if let Some(t) = texte.as_ref().filter(|_| vu.is_empty()) {
                m.push_str(&format!(" : « {t} » pas vu"));
            }
            if let Some(t) = disparu
                .as_ref()
                .filter(|t| !chercher_lignes(&lignes, t, false).is_empty())
            {
                m.push_str(&format!(" : « {t} » toujours là"));
            }
            if immobile.is_some() && immobile_depuis.is_none() {
                m.push_str(" : l'écran bouge encore");
            }
            s.ligne(m);
            if let Some(t) = &texte {
                for li in proches(&lignes, t, 3) {
                    s.ligne(ligne_proche(li));
                }
            }
            s.code = 2;
            return Ok(s);
        }
        tokio::time::sleep(pas).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mot(texte: &str, x: i32, y: i32, w: i32, conf: f64) -> Mot {
        Mot {
            texte: texte.into(),
            conf,
            x,
            y,
            w,
            h: 14,
        }
    }

    fn lignes() -> Vec<LigneLue> {
        pixels::regrouper(&[
            mot("Nouveau", 100, 50, 70, 96.0),
            mot("passage", 176, 50, 66, 91.4),
            mot("Total", 100, 120, 40, 88.0),
            mot("12,50", 150, 120, 44, 80.0),
            mot("€", 200, 120, 10, 75.0),
            mot("Valider", 400, 300, 60, 97.0),
            mot("valider", 400, 400, 60, 93.0),
        ])
    }

    #[test]
    fn ligne_au_format_f3() {
        let l = lignes();
        assert_eq!(
            afficher_ligne("t1", &l[0]),
            "   t1  « Nouveau passage »  centre 171,57  142×14  conf 94"
        );
        assert_eq!(
            afficher_ligne("t12", &l[1]),
            "  t12  « Total 12,50 € »  centre 155,127  110×14  conf 81"
        );
        // Ce que les scripts de campagne en font : `sed 's/^ *t[0-9]* *//'` puis le centre.
        let sans_id = afficher_ligne("t7", &l[2]);
        assert!(
            sans_id
                .trim_start()
                .starts_with("t7  « Valider »  centre 430,307"),
            "{sans_id}"
        );
        let j = ligne_json("t2", &l[1]);
        assert_eq!(j["id"], "t2");
        assert_eq!(
            (
                j["cx"].as_i64(),
                j["cy"].as_i64(),
                j["l"].as_i64(),
                j["h"].as_i64()
            ),
            (Some(155), Some(127), Some(110), Some(14))
        );
        assert_eq!(j["conf"], 81);
    }

    #[test]
    fn occurrence_au_format_f2() {
        let l = lignes();
        let res = chercher_lignes(&l, "nouveau PASSAGE", false);
        assert_eq!(res.len(), 1);
        assert_eq!(
            afficher_occurrence(1, &res[0]),
            "  @1  « Nouveau passage »  centre 171,57  boîte 100,50 142×14  conf 91  [ocr]"
        );
        // Ce que les scripts en font : `grep -o "centre [0-9]*,[0-9]*" | head -1 | cut -d, -f2`.
        let ligne = afficher_occurrence(1, &res[0]);
        let centre = ligne
            .split("centre ")
            .nth(1)
            .and_then(|r| r.split_whitespace().next())
            .expect("centre");
        assert_eq!(centre, "171,57");
        // Insensible à la casse et aux accents : deux « valider ».
        assert_eq!(chercher_lignes(&l, "VALIDER", false).len(), 2);
        // `--exact` : la casse compte.
        let exact = chercher_lignes(&l, "Valider", true);
        assert_eq!(exact.len(), 1);
        assert_eq!((exact[0].cx, exact[0].cy, exact[0].conf), (430, 307, 97));
        assert!(chercher_lignes(&l, "VALIDER", true).is_empty());
        assert!(chercher_lignes(&l, "Absent", false).is_empty());
        assert_eq!(res[0].json()["source"], "ocr");
    }

    #[test]
    fn lignes_proches_d_un_introuvable() {
        let l = lignes();
        let p = proches(&l, "Nouveau pasage", 3);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].texte, "Nouveau passage");
        assert_eq!(
            ligne_proche(p[0]),
            "     proche : « Nouveau passage » centre 171,57"
        );
    }

    #[test]
    fn l_etiquette_du_cadre_n_est_pas_du_contenu() {
        let (mots, lignes) = sans_cadre(vec![
            mot("Claude", 900, 4, 50, 95.0),
            mot("pilote", 956, 4, 44, 95.0),
            mot("l'écran", 1006, 4, 50, 95.0),
            mot("Valider", 400, 300, 60, 97.0),
        ]);
        assert_eq!(mots.len(), 1);
        assert_eq!(lignes.len(), 1);
        assert_eq!(lignes[0].texte, "Valider");
        assert_eq!(normaliser("ESPÈCES : 12,50 €"), "especes 12 50 €");
    }
}
