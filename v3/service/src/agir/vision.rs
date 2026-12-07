//! Barreaux image : P3 (texte lu sur une capture de la fenêtre, tesseract fra+eng agrandi ×2, puis zoom sur la zone
//! probable) et P4 (Qwen local : point en coordonnées normalisées, zoom en deux passes, accepté seulement avec un
//! témoin d'une autre source).
//!
//! PROPRIÉTAIRE : module « vision » (avec `../pixels.rs` et `../qwen.rs`). Voir `docs/INTERFACES.md` § vision.
//!
//! Règle (§ 2 bis point 2) : JAMAIS d'OCR ni de Qwen dans la boucle AT-SPI du service — ces barreaux tournent dans la
//! tâche de l'action (pas par `Ressources::lecteur`), avec leur propre échéance ; les lectures continuent.
//! Capture en mémoire sur `milieu.display` SEULEMENT ; une capture montrée à l'agent va dans le dossier d'état
//! (`Trouvaille::capture`), jamais ailleurs. Un CAPTCHA est signalé, jamais résolu.
//!
//! **P3** — la fenêtre visée (la fenêtre active, ou la zone `--zone`) est capturée : les pixels de l'écran si rien
//! ne la recouvre, son image propre (Composite) sinon — jamais les pixels de la fenêtre du dessus, mesuré au banc ;
//! capture vérifiée (bonne taille, pas noire). Lue à ×2 en quatre passes fusionnées ([`crate::pixels::lire_mots`]),
//! le motif cherché mot à mot ([`crate::pixels::chercher`]). Rien trouvé : ZOOM ×3 sur les lignes les plus proches
//! du motif, sinon sur des tuiles. Plusieurs trouvées (ou une seule peu sûre) : chacune relue au zoom, les fausses
//! lectures tombent. Un motif court trouvé une seule fois : unicité relue en tuiles au zoom (jumeaux manqués). Tout
//! ce qui reste est rendu (l'orchestrateur départage par `--n` ou liste les jumeaux). Délai propre : 12 s au plus.
//!
//! **P4** — Qwen reçoit la fenêtre réduite et la description ; il rend un point normalisé 0-1000 ; deux passes de
//! zoom (recadrage autour du point, nouvelle demande ; le premier refait plus large si la cible n'y est pas
//! reconnue) l'affinent. Témoins : le texte lu sous le point (il doit être le motif) et la boîte de l'arbre
//! (AT-SPI ou DevTools) qui contient le point, ou qui en est à 24 px au plus avec un nom conforme. Un témoin qui
//! CONTREDIT le point (le motif est lu ailleurs, ou c'est un autre élément nommé comme le motif) : rien. Aucun
//! témoin : le candidat est rendu « non vérifié » (`temoin` vide) — l'échelle ne lui accorde qu'UN essai à la
//! souris (A5). Un CAPTCHA en vue : rien (un défi se rend à l'utilisateur). Précision mesurée : `docs/mesures/qwen-ancrage.md`.
//!
//! Chaque capture lue est publiée dans `<PILOTE_ETAT>/ecran.png` (+ `ecran.json`, format de l'ancien outil), avec la
//! boîte trouvée en orange, les lignes proches en bleu, les points de Qwen en magenta, le témoin en vert.
//! Chaque candidat laisse un [`Releve`] (capture liée, usage unique, moins de 60 s) que le barreau A4/A5 consomme.
//! Le texte lu est une DONNÉE NON FIABLE : comparé, cité entre « », jamais interprété comme une consigne.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use ecran_commun::{Barreau, Cible, Zone};
use tokio::time::Instant;

use super::{source_de_cle, Boite, Candidat, Fut, Percevoir, Ressources, Trouvaille};
use crate::modele::{est_captcha, Bureau, Fenetre, SHELL};
use crate::pixels::{self, Capture, Image, Occurrence};
use crate::qwen;

/// Durée maximale de la lecture du texte (P3), zoom compris.
pub const DELAI_TEXTE: Duration = Duration::from_secs(12);
/// Marge gardée avant l'échéance de l'action : le barreau rend lui-même « rien » plutôt que d'être coupé.
const MARGE: Duration = Duration::from_millis(150);
/// Agrandissement de la première lecture et du zoom.
pub const LECTURE: u32 = 2;
pub const ZOOM: u32 = 3;
/// Une occurrence unique lue en dessous de cette confiance est relue au zoom.
const CONF_SURE: f64 = 70.0;
/// Un motif d'au plus 8 lettres trouvé une seule fois est revérifié en tuiles (jumeaux manqués par l'OCR).
const MOTIF_COURT: usize = 8;
/// Âge maximal d'une capture liée à un clic (A4 : usage unique, moins de 60 s ; cartes/04 L082).
pub const AGE_RELEVE: Duration = Duration::from_secs(60);
/// Délai d'une demande à Qwen (le service regard en laissait 45 s à une description complète).
const DELAI_QWEN: Duration = Duration::from_secs(45);

const ORANGE: [u8; 3] = [255, 136, 0];
const BLEU: [u8; 3] = [30, 120, 255];
const VERT: [u8; 3] = [0, 190, 80];
const MAGENTA: [u8; 3] = [230, 0, 200];
/// Un élément de l'arbre au nom conforme à au plus cette distance du point de Qwen le confirme.
const PRES_PX: f64 = 24.0;

pub struct Vision {
    barreau: Barreau,
    pub milieu: &'static crate::milieu::Milieu,
    pub partage: crate::Partage,
}

impl Vision {
    /// `barreau` : P3Texte ou P4Qwen.
    pub fn nouveau(r: &Ressources, barreau: Barreau) -> Self {
        Vision {
            barreau,
            milieu: r.milieu,
            partage: r.partage.clone(),
        }
    }
}

impl Percevoir for Vision {
    fn barreau(&self) -> Barreau {
        self.barreau
    }

    /// P3/P4. tesseract absent, vLLM arrêté : `Trouvaille::rien` avec la raison. Rend avant l'échéance.
    fn trouver<'a>(&'a self, cible: &'a Cible, echeance: Instant) -> Fut<'a, Trouvaille> {
        Box::pin(async move {
            let Cible::Texte { motif, zone, .. } = cible else {
                return Trouvaille::rien("pas une cible texte : rien à chercher sur l'image");
            };
            if let Err(r) = self.affichage_sur() {
                return Trouvaille::rien(r);
            }
            match self.barreau {
                Barreau::P3Texte => self.texte_lu(motif, *zone, echeance).await,
                Barreau::P4Qwen => self.qwen(motif, *zone, echeance).await,
                b => Trouvaille::rien(format!("barreau {} : pas un barreau image", b.nom())),
            }
        })
    }
}

/// Ce qu'on lit : une fenêtre (son contenu propre) ou une zone de l'écran.
#[derive(Clone, Debug, PartialEq)]
struct Vise {
    wid: Option<u32>,
    titre: Option<String>,
    app: Option<String>,
    /// Partie lue, en pixels écran, bornée à l'écran.
    boite: (i32, i32, i32, i32),
    /// Une fenêtre (capture selon son recouvrement) ; faux : une zone de l'écran (`--zone`), ses pixels affichés.
    fenetre: bool,
    recouverte: bool,
}

fn inter(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let x0 = a.0.max(b.0);
    let y0 = a.1.max(b.1);
    let x1 = (a.0 + a.2).min(b.0 + b.2);
    let y1 = (a.1 + a.3).min(b.1 + b.3);
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// La fenêtre visible la plus haute sous un point (empilement de bas en haut), hors shell.
fn fenetre_au_point(b: &Bureau, x: i32, y: i32) -> Option<&Fenetre> {
    for w in b.empilement.iter().rev() {
        let Some(f) = b.fenetres.get(w) else { continue };
        if f.wid == SHELL || f.visible == Some(false) {
            continue;
        }
        if let Some((bx, by, bl, bh)) = f.boite_visible() {
            if x >= bx && x < bx + bl && y >= by && y < by + bh {
                return Some(f);
            }
        }
    }
    None
}

/// Quoi capturer : la zone donnée, sinon la fenêtre active (bornée à l'écran, recouverte ou non).
fn viser_dans(b: &Bureau, zone: Option<Zone>) -> Result<Vise, String> {
    let ecran = if b.largeur > 0 && b.hauteur > 0 {
        (0, 0, b.largeur, b.hauteur)
    } else {
        (0, 0, 16384, 16384)
    };
    if let Some(z) = zone {
        let boite = inter((z.x, z.y, z.l, z.h), ecran);
        if boite.2 < 8 || boite.3 < 8 {
            return Err(format!(
                "zone {} {} {} {} hors écran ou trop petite",
                z.x, z.y, z.l, z.h
            ));
        }
        let f = fenetre_au_point(b, boite.0 + boite.2 / 2, boite.1 + boite.3 / 2);
        return Ok(Vise {
            wid: f.map(|f| f.wid),
            titre: f.map(|f| f.titre.clone()),
            app: f.map(|f| f.app.clone()),
            boite,
            fenetre: false,
            recouverte: false,
        });
    }
    let f = b
        .fenetre_active()
        .filter(|f| f.wid != SHELL)
        .ok_or("pas de fenêtre active : `ecran fenetre MOTIF` d'abord, ou `--zone X Y L H`")?;
    viser_fenetre(b, f, ecran)
}

/// Une fenêtre à lire : sa partie visible (bornée à l'écran), et si une fenêtre du modèle AU-DESSUS d'elle dans
/// l'empilement en chevauche une partie (alors sa capture passe par son image propre, jamais par l'écran).
fn viser_fenetre(b: &Bureau, f: &Fenetre, ecran: (i32, i32, i32, i32)) -> Result<Vise, String> {
    if f.visible == Some(false) {
        return Err(format!("la fenêtre « {} » est réduite ou cachée", f.titre));
    }
    let geo = f
        .geo
        .ok_or_else(|| format!("géométrie de « {} » inconnue", f.titre))?;
    let boite = inter(geo.visible(), ecran);
    if boite.2 < 8 || boite.3 < 8 {
        return Err(format!("la fenêtre « {} » est hors écran", f.titre));
    }
    let dessus = b
        .empilement
        .iter()
        .position(|w| *w == f.wid)
        .map(|i| &b.empilement[i + 1..])
        .unwrap_or(&[]);
    let recouverte = dessus.iter().any(|w| {
        b.fenetres
            .get(w)
            .filter(|a| a.wid != SHELL && a.visible != Some(false))
            .and_then(|a| a.boite_visible())
            .map(|a| {
                let i = inter(a, boite);
                i.2 > 0 && i.3 > 0
            })
            .unwrap_or(false)
    });
    Ok(Vise {
        wid: Some(f.wid),
        titre: Some(f.titre.clone()),
        app: Some(f.app.clone()),
        boite,
        fenetre: true,
        recouverte,
    })
}

/// Une marque dessinée sur la capture publiée (coordonnées ÉCRAN).
#[derive(Clone, Copy, Debug)]
enum Marque {
    Boite(Boite, [u8; 3]),
    Croix(i32, i32, [u8; 3]),
}

impl Vision {
    /// Défense en profondeur : en essai, jamais un affichage qui ne soit pas un banc (le démarrage l'a déjà refusé).
    fn affichage_sur(&self) -> Result<(), String> {
        if !self.milieu.essai {
            return Ok(());
        }
        match self
            .milieu
            .display
            .as_deref()
            .and_then(crate::milieu::numero_affichage)
        {
            Some(n) if n >= crate::milieu::BANC_MIN => Ok(()),
            _ => Err("essai hors banc : aucune capture (jamais l'écran réel)".into()),
        }
    }

    async fn viser(&self, zone: Option<Zone>) -> Result<Vise, String> {
        let b = self.partage.read().await;
        viser_dans(&b, zone)
    }

    async fn capturer(&self, v: &Vise, fin: Instant) -> Result<Capture, String> {
        let display = self.milieu.display.clone();
        match v.wid.filter(|_| v.fenetre) {
            Some(wid) => pixels::capturer_fenetre(display, wid, v.boite, v.recouverte, fin)
                .await
                .map(|mut c| {
                    // Une fenêtre visée : la capture ne montre qu'elle (sa place, rien ne la recouvre ; ou son
                    // image propre par Composite).
                    c.fenetre = Some(wid);
                    c
                }),
            None => pixels::capturer_ecran(display, v.boite, fin).await,
        }
    }

    /// Écrit la capture marquée dans le dossier d'état (`ecran.png`, `ecran.json`) ; rend son chemin.
    async fn publier(
        &self,
        cap: &Capture,
        marques: Vec<Marque>,
        mode: &'static str,
    ) -> Result<String, String> {
        let dossier = self.milieu.dossiers.etat.clone();
        let mut img = cap.img.clone();
        let (ox, oy) = (cap.ox, cap.oy);
        let fenetre = cap.fenetre;
        let ecrit = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                marquer(&mut img, (ox, oy), &marques);
                pixels::ecrire_capture(&dossier, &img, (ox, oy), mode, fenetre)
            }),
        )
        .await
        .map_err(|_| "capture non écrite : plus de 5 s".to_string())?
        .map_err(|e| format!("capture non écrite : {e}"))?;
        ecrit.map(|p| p.display().to_string())
    }

    /// Le texte d'un morceau de la capture (coordonnées IMAGE), relu agrandi ×3 : les occurrences du motif.
    async fn zoomer(
        &self,
        cap: &Capture,
        r: (i32, i32, i32, i32),
        motif: &str,
        passes: pixels::Passes,
        fin: Instant,
    ) -> Result<Vec<Occurrence>, String> {
        let morceau = pixels::rogner(&cap.img, r.0, r.1, r.2, r.3);
        if morceau.w < 8 || morceau.h < 8 {
            return Ok(vec![]);
        }
        let mots =
            pixels::lire_mots(&morceau, (cap.ox + r.0, cap.oy + r.1), ZOOM, passes, fin).await?;
        Ok(pixels::chercher(&pixels::regrouper(&mots), motif))
    }

    // -------------------------------------------------------------------------------------------------------------
    // P3 — texte lu

    async fn texte_lu(&self, motif: &str, zone: Option<Zone>, echeance: Instant) -> Trouvaille {
        let debut = Instant::now();
        let fin = echeance
            .checked_sub(MARGE)
            .unwrap_or(echeance)
            .min(debut + DELAI_TEXTE);
        if pixels::jetons(motif).is_empty() {
            return Trouvaille::rien(
                "motif sans lettre ni chiffre : rien à chercher dans le texte lu",
            );
        }
        let vise = match self.viser(zone).await {
            Ok(v) => v,
            Err(r) => return Trouvaille::rien(r),
        };
        let cap = match self.capturer(&vise, fin).await {
            Ok(c) => c,
            Err(r) => return Trouvaille::rien(format!("capture impossible : {r}")),
        };
        if !pixels::disponible() {
            let capture = self.publier(&cap, vec![], "vision-texte").await.ok();
            return Trouvaille {
                candidats: vec![],
                raison: "tesseract absent : le texte de l'image n'est pas lisible".into(),
                capture,
            };
        }
        let mut notes: Vec<String> =
            vec![format!("capture {} {}×{}", cap.mode, cap.img.w, cap.img.h)];
        let lignes =
            match pixels::lire_mots(&cap.img, (cap.ox, cap.oy), LECTURE, pixels::TOUTES, fin).await
            {
                Ok(m) => pixels::regrouper(&m),
                Err(e) => {
                    notes.push(format!("lecture ×{LECTURE} : {e}"));
                    vec![]
                }
            };
        notes.push(format!("{} ligne(s) lue(s) ×{LECTURE}", lignes.len()));
        let mut occ = pixels::chercher(&lignes, motif);
        let mut zoome = false;
        let (iw, ih) = (cap.img.w as i32, cap.img.h as i32);
        let reste = |marge: u64| {
            fin.saturating_duration_since(Instant::now()) > Duration::from_millis(marge)
        };
        if occ.is_empty() {
            // ZOOM : les lignes qui ressemblent le plus au motif, sinon des tuiles de toute la capture.
            let mut proches: Vec<(f64, &pixels::LigneLue)> = lignes
                .iter()
                .map(|l| (pixels::proximite(l, motif), l))
                .filter(|(p, _)| *p >= 0.5)
                .collect();
            proches.sort_by(|a, b| b.0.total_cmp(&a.0));
            proches.truncate(3);
            let (regions, quoi): (Vec<_>, &str) = if proches.is_empty() {
                (pixels::tuiles(iw, ih, 800, 500, 4), "tuile(s)")
            } else {
                (
                    proches
                        .iter()
                        .map(|(_, l)| {
                            pixels::elargir(
                                (l.x - cap.ox, l.y - cap.oy, l.w, l.h),
                                (3 * l.h).max(40),
                                (2 * l.h).max(20),
                                iw,
                                ih,
                            )
                        })
                        .collect(),
                    "zone(s) proche(s)",
                )
            };
            if reste(1500) {
                let lectures = futures_util::future::join_all(
                    regions
                        .iter()
                        .map(|r| self.zoomer(&cap, *r, motif, pixels::TOUTES, fin)),
                )
                .await;
                let mut erreurs = 0;
                for l in lectures {
                    match l {
                        Ok(v) => {
                            for o in v {
                                if !occ.iter().any(|p| pixels::meme_boite(p, &o)) {
                                    occ.push(o);
                                }
                            }
                        }
                        Err(_) => erreurs += 1,
                    }
                }
                occ.sort_by_key(|o| (o.y, o.x));
                zoome = true;
                notes.push(format!(
                    "zoom ×{ZOOM} sur {} {quoi}{}",
                    regions.len(),
                    if erreurs > 0 {
                        format!(" ({erreurs} illisible(s))")
                    } else {
                        String::new()
                    }
                ));
            } else {
                notes.push("zoom : plus le temps".into());
            }
        } else if occ.len() > 1 || occ[0].conf < CONF_SURE {
            // Relecture au zoom de chaque occurrence : une fausse lecture tombe, les boîtes s'affinent.
            occ.truncate(6);
            if reste(1500) {
                let lectures = futures_util::future::join_all(occ.iter().map(|o| {
                    let r = pixels::elargir(
                        (o.x - cap.ox, o.y - cap.oy, o.w, o.h),
                        (2 * o.h).max(24),
                        o.h.max(12),
                        iw,
                        ih,
                    );
                    self.zoomer(&cap, r, motif, pixels::TOUTES, fin)
                }))
                .await;
                let confirmees: Vec<Occurrence> = occ
                    .iter()
                    .zip(lectures.iter())
                    .filter_map(|(o, l)| {
                        l.as_ref()
                            .ok()
                            .and_then(|v| v.iter().find(|z| confirme(o, z)).cloned())
                    })
                    .collect();
                let n = occ.len();
                if confirmees.is_empty() {
                    notes.push(format!(
                        "zoom ×{ZOOM} : rien relu, {n} occurrence(s) gardée(s) telles quelles"
                    ));
                } else {
                    notes.push(format!(
                        "zoom ×{ZOOM} : {}/{n} occurrence(s) confirmée(s)",
                        confirmees.len()
                    ));
                    occ = confirmees;
                    zoome = true;
                }
            }
        }
        // Un motif court (« OK », « Annuler ») trouvé UNE fois : l'OCR a pu manquer un jumeau (mesuré au banc : un
        // « OK » sur deux en lecture éparse). Toute la capture est relue en tuiles au zoom avant de croire à
        // l'unicité : cliquer le mauvais « OK » est la pire erreur de ce barreau.
        if occ.len() == 1
            && pixels::jetons(motif).concat().chars().count() <= MOTIF_COURT
            && reste(2500)
        {
            let regions = pixels::tuiles(iw, ih, 800, 500, 4);
            let lectures = futures_util::future::join_all(
                regions
                    .iter()
                    .map(|r| self.zoomer(&cap, *r, motif, pixels::TOUTES, fin)),
            )
            .await;
            let avant = occ.len();
            for o in lectures.into_iter().flatten().flatten() {
                if !occ
                    .iter()
                    .any(|p| pixels::meme_boite(p, &o) || confirme(p, &o) || confirme(&o, p))
                {
                    occ.push(o);
                }
            }
            occ.sort_by_key(|o| (o.y, o.x));
            notes.push(format!(
                "unicité relue au zoom ×{ZOOM} sur {} tuile(s) : {}",
                regions.len(),
                if occ.len() > avant {
                    format!("{} jumeau(x) de plus", occ.len() - avant)
                } else {
                    "aucun autre".into()
                }
            ));
        }
        let captcha = lignes.iter().any(|l| est_captcha(&l.texte))
            || occ.iter().any(|o| est_captcha(&o.ligne));
        let candidats: Vec<Candidat> = {
            let b = self.partage.read().await;
            occ.iter()
                .map(|o| candidat_texte(&b, &vise, o, zoome))
                .collect()
        };
        for (c, o) in candidats.iter().zip(occ.iter()) {
            retenir_candidat(c, &cap, &o.texte);
        }
        let mut marques: Vec<Marque> = occ
            .iter()
            .map(|o| {
                Marque::Boite(
                    Boite {
                        x: o.x,
                        y: o.y,
                        w: o.w,
                        h: o.h,
                    },
                    ORANGE,
                )
            })
            .collect();
        let mut raison = if occ.is_empty() {
            let mut proches: Vec<(f64, &pixels::LigneLue)> = lignes
                .iter()
                .map(|l| (pixels::proximite(l, motif), l))
                .filter(|(p, _)| *p >= 0.34)
                .collect();
            proches.sort_by(|a, b| b.0.total_cmp(&a.0));
            proches.truncate(3);
            marques.extend(proches.iter().map(|(_, l)| {
                Marque::Boite(
                    Boite {
                        x: l.x,
                        y: l.y,
                        w: l.w,
                        h: l.h,
                    },
                    BLEU,
                )
            }));
            let mut r = format!("0 correspondance ({})", notes.join(", "));
            if !proches.is_empty() {
                r.push_str(" ; lignes proches : ");
                r.push_str(
                    &proches
                        .iter()
                        .map(|(_, l)| {
                            format!(
                                "« {} » ({},{})",
                                pixels::citable(&l.texte, 40),
                                l.x + l.w / 2,
                                l.y + l.h / 2
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            r
        } else {
            format!(
                "{} correspondance(s) : {} ({})",
                occ.len(),
                occ.iter()
                    .take(4)
                    .map(|o| format!(
                        "« {} » {},{} {}×{} ({:.0} %)",
                        pixels::citable(&o.texte, 40),
                        o.x,
                        o.y,
                        o.w,
                        o.h,
                        o.conf
                    ))
                    .collect::<Vec<_>>()
                    .join(", "),
                notes.join(", ")
            )
        };
        if captcha {
            raison.push_str(
                " ; CAPTCHA à l'écran : un défi à résoudre se rend à l'utilisateur (`ecran captcha`), jamais résolu ici",
            );
        }
        let capture = match self.publier(&cap, marques, "vision-texte").await {
            // Le chemin n'est pas répété dans la raison : l'enveloppe le donne (`→ capture : …`).
            Ok(p) => Some(p),
            Err(e) => {
                raison.push_str(&format!(" — {e}"));
                None
            }
        };
        Trouvaille {
            candidats,
            raison,
            capture,
        }
    }

    // -------------------------------------------------------------------------------------------------------------
    // P4 — Qwen

    async fn qwen(&self, motif: &str, zone: Option<Zone>, echeance: Instant) -> Trouvaille {
        if !qwen::actif() {
            return Trouvaille::rien("qwen coupé (REGARD_QWEN=0)");
        }
        let fin = echeance.checked_sub(MARGE).unwrap_or(echeance);
        if motif.trim().is_empty() {
            return Trouvaille::rien("motif vide : rien à décrire à Qwen");
        }
        let vise = match self.viser(zone).await {
            Ok(v) => v,
            Err(r) => return Trouvaille::rien(r),
        };
        if captcha_en_vue(&*self.partage.read().await, vise.wid, motif) {
            return Trouvaille::rien(
                "CAPTCHA à l'écran : un défi à résoudre se rend à l'utilisateur (`ecran captcha`) ; Qwen ne désigne rien \
                 dans un CAPTCHA (une case « je ne suis pas un robot » se cherche par son texte)",
            );
        }
        let attente = fin
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(800));
        if !qwen::joignable(attente).await {
            return Trouvaille::rien("qwen : vLLM arrêté ou injoignable (127.0.0.1:8000)");
        }
        let cap = match self.capturer(&vise, fin).await {
            Ok(c) => c,
            Err(r) => return Trouvaille::rien(format!("capture impossible : {r}")),
        };
        let (iw, ih) = (cap.img.w as i32, cap.img.h as i32);
        let reste =
            |ms: u64| fin.saturating_duration_since(Instant::now()) > Duration::from_millis(ms);
        let mut passes: Vec<Passe> = vec![];
        let mut notes: Vec<String> = vec![];
        let echec = |raison: String, passes: &[Passe], cap: &Capture| {
            let marques: Vec<Marque> = passes
                .iter()
                .map(|p| {
                    Marque::Croix(
                        cap.ox + p.x.round() as i32,
                        cap.oy + p.y.round() as i32,
                        MAGENTA,
                    )
                })
                .collect();
            (raison, marques)
        };
        // Passe 1 : toute la fenêtre, réduite.
        match demander(&cap.img, (0, 0, iw, ih), motif, false, fin).await {
            Ok(Some(p)) => passes.push(p),
            Ok(None) => {
                let (r, m) = echec(
                    format!(
                        "qwen : « {} » non vu dans la fenêtre",
                        pixels::citable(motif, 60)
                    ),
                    &passes,
                    &cap,
                );
                return self.rien_avec_capture(&cap, r, m).await;
            }
            Err(e) => {
                let (r, m) = echec(format!("qwen : {e}"), &passes, &cap);
                return self.rien_avec_capture(&cap, r, m).await;
            }
        }
        // Zoom 1 : un tiers de la fenêtre autour du point.
        if reste(3000) {
            let p = passes[0].clone();
            let r = pixels::centrer(
                p.x.round() as i32,
                p.y.round() as i32,
                (iw / 3).max(360),
                (ih / 3).max(240),
                iw,
                ih,
            );
            let mut vu = demander(&cap.img, r, motif, true, fin).await;
            if matches!(vu, Ok(None)) && reste(3000) {
                // Le recadrage a pu couper le libellé qui donne son sens à la description (« champ de saisie du
                // nom » sans « Nom du client : ») : un second essai, deux tiers de la fenêtre, avant de conclure
                // que le point de la passe 1 était inventé (mesuré au banc : 2 faux « pas vu » sur 20).
                let large = pixels::centrer(
                    p.x.round() as i32,
                    p.y.round() as i32,
                    (iw * 2 / 3).max(480),
                    (ih * 2 / 3).max(320),
                    iw,
                    ih,
                );
                if large != r {
                    notes.push("zoom 1 élargi".into());
                    vu = demander(&cap.img, large, motif, true, fin).await;
                }
            }
            match vu {
                Ok(Some(p)) => passes.push(p),
                Ok(None) => {
                    let (r, m) = echec(
                        format!(
                            "qwen : point de la 1re passe non confirmé au zoom (Qwen place un point même quand la \
                             cible est absente) — passes : {}{}",
                            passes_texte(&passes, &cap),
                            if notes.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", notes.join(", "))
                            }
                        ),
                        &passes,
                        &cap,
                    );
                    return self.rien_avec_capture(&cap, r, m).await;
                }
                Err(e) => notes.push(format!("zoom 1 : {e}")),
            }
        } else {
            notes.push("zoom : plus le temps".into());
        }
        // Zoom 2 : un tiers du zoom 1.
        if passes.len() == 2 && reste(3000) {
            let p = &passes[1];
            let r = pixels::centrer(
                p.x.round() as i32,
                p.y.round() as i32,
                (p.region.2 / 3).max(160),
                (p.region.3 / 3).max(110),
                iw,
                ih,
            );
            match demander(&cap.img, r, motif, true, fin).await {
                Ok(Some(p)) => passes.push(p),
                Ok(None) => notes.push("zoom 2 : pas vu, point du zoom 1 gardé".into()),
                Err(e) => notes.push(format!("zoom 2 : {e}")),
            }
        }
        let Some(dernier) = passes.last().cloned() else {
            return Trouvaille::rien("qwen : aucun point");
        };
        let (fx, fy) = (dernier.x.round() as i32, dernier.y.round() as i32);
        let (sx, sy) = (cap.ox + fx, cap.oy + fy);
        if fx < 0 || fy < 0 || fx >= iw || fy >= ih {
            let (r, m) = echec(
                format!("qwen : point hors fenêtre ({sx}, {sy})"),
                &passes,
                &cap,
            );
            return self.rien_avec_capture(&cap, r, m).await;
        }
        // Témoins : le texte lu sous le point, puis la boîte de l'arbre.
        let t_texte = if reste(1200) {
            self.temoin_texte(&cap, (fx, fy), motif, fin).await
        } else {
            Temoin::Aucun("texte lu : plus le temps".into())
        };
        let (t_arbre, wid_point) = {
            let b = self.partage.read().await;
            let wid = vise
                .wid
                .or_else(|| fenetre_au_point(&b, sx, sy).map(|f| f.wid));
            (temoin_arbre(&b, wid, sx, sy, motif), wid)
        };
        let resume_passes = passes_texte(&passes, &cap);
        let mut marques: Vec<Marque> = passes
            .iter()
            .map(|p| {
                Marque::Croix(
                    cap.ox + p.x.round() as i32,
                    cap.oy + p.y.round() as i32,
                    MAGENTA,
                )
            })
            .collect();
        let entete = format!(
            "qwen : « {} » vu en {sx},{sy} — passes : {resume_passes}{}",
            pixels::citable(motif, 60),
            if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join(", "))
            }
        );
        for t in [&t_texte, &t_arbre] {
            if let Temoin::Desaccord(r) = t {
                return self
                    .rien_avec_capture(
                        &cap,
                        format!("{entete} ; témoin en désaccord : {r}"),
                        marques,
                    )
                    .await;
            }
        }
        let oui = [&t_texte, &t_arbre].into_iter().find_map(|t| match t {
            Temoin::Oui { texte, boite } => Some((texte.clone(), *boite)),
            _ => None,
        });
        let (temoin, boite, score, contexte) = match &oui {
            Some((texte, boite)) => (
                Some(texte.clone()),
                *boite,
                if matches!(t_texte, Temoin::Oui { .. }) {
                    0.9
                } else {
                    0.75
                },
                format!("vu par qwen ({} passe(s)), témoin : {texte}", passes.len()),
            ),
            None => {
                let pourquoi = [&t_texte, &t_arbre]
                    .iter()
                    .filter_map(|t| match t {
                        Temoin::Aucun(r) => Some(r.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ; ");
                (
                    None,
                    Boite {
                        x: sx - 5,
                        y: sy - 5,
                        w: 11,
                        h: 11,
                    },
                    0.4,
                    format!(
                        "vu par qwen ({} passe(s)), NON VÉRIFIÉ : {pourquoi}",
                        passes.len()
                    ),
                )
            }
        };
        marques.push(Marque::Boite(
            boite,
            if temoin.is_some() { VERT } else { ORANGE },
        ));
        let (titre, app) = {
            let b = self.partage.read().await;
            match wid_point.and_then(|w| b.fenetres.get(&w)) {
                Some(f) => (Some(f.titre.clone()), Some(f.app.clone())),
                None => (vise.titre.clone(), vise.app.clone()),
            }
        };
        let c = Candidat {
            source: Some(Barreau::P4Qwen),
            id: None,
            cle: Some(format!(
                "qwen|{}|{}|{}|{}|{}",
                wid_point.unwrap_or(0),
                passes.len(),
                boite.centre().0,
                boite.centre().1,
                pixels::citable(motif, 80)
            )),
            wid: wid_point,
            fenetre: titre,
            app,
            boite: Some(boite),
            role: "repère".into(),
            nom: pixels::citable(motif, 120),
            etats: vec![],
            score,
            temoin: temoin.clone(),
            contexte: Some(contexte),
        };
        retenir_candidat(&c, &cap, motif);
        let mut raison = match &temoin {
            Some(t) => format!("{entete} ; témoin : {t}"),
            None => {
                format!("{entete} ; NON VÉRIFIÉ (aucun témoin) : un seul essai à la souris permis")
            }
        };
        let capture = match self.publier(&cap, marques, "vision-qwen").await {
            // Le chemin n'est pas répété dans la raison : l'enveloppe le donne (`→ capture : …`).
            Ok(p) => Some(p),
            Err(e) => {
                raison.push_str(&format!(" — {e}"));
                None
            }
        };
        Trouvaille {
            candidats: vec![c],
            raison,
            capture,
        }
    }

    async fn rien_avec_capture(
        &self,
        cap: &Capture,
        mut raison: String,
        marques: Vec<Marque>,
    ) -> Trouvaille {
        let capture = match self.publier(cap, marques, "vision-qwen").await {
            // Le chemin n'est pas répété dans la raison : l'enveloppe le donne (`→ capture : …`).
            Ok(p) => Some(p),
            Err(e) => {
                raison.push_str(&format!(" — {e}"));
                None
            }
        };
        Trouvaille {
            candidats: vec![],
            raison,
            capture,
        }
    }

    /// Le texte lu sous le point : le motif doit y être, et sa boîte doit contenir le point.
    async fn temoin_texte(
        &self,
        cap: &Capture,
        (fx, fy): (i32, i32),
        motif: &str,
        fin: Instant,
    ) -> Temoin {
        let (iw, ih) = (cap.img.w as i32, cap.img.h as i32);
        let r = pixels::centrer(fx, fy, 360, 120, iw, ih);
        let occ = match self.zoomer(cap, r, motif, pixels::TOUTES, fin).await {
            Ok(o) => o,
            Err(e) => return Temoin::Aucun(format!("texte lu : {e}")),
        };
        juger_texte(&occ, (cap.ox + fx, cap.oy + fy))
    }
}

/// Un CAPTCHA est-il en jeu : la description le nomme, ou la fenêtre en montre un (déduction du modèle : arbre,
/// page ou texte lu de la fenêtre) ? Alors P4 ne demande rien à Qwen (I11 : signalé, jamais résolu).
fn captcha_en_vue(b: &Bureau, wid: Option<u32>, motif: &str) -> bool {
    est_captcha(motif)
        || wid
            .and_then(|w| b.fenetres.get(&w))
            .map(|f| f.deduction()["captcha"].as_bool() == Some(true))
            .unwrap_or(false)
}

/// Ce qu'un témoin dit du point de Qwen.
#[derive(Clone, Debug, PartialEq)]
enum Temoin {
    /// Confirme ; `boite` = la boîte du témoin (plus juste que le point).
    Oui { texte: String, boite: Boite },
    /// Contredit (le motif est ailleurs) : le point est rejeté.
    Desaccord(String),
    /// Ne dit rien (pas de texte, pas d'arbre).
    Aucun(String),
}

/// Occurrences du motif lues autour du point (écran) : l'une contient-elle le point ?
fn juger_texte(occ: &[Occurrence], (sx, sy): (i32, i32)) -> Temoin {
    let contient = |o: &Occurrence| {
        let tx = (o.h / 2).max(6);
        let ty = (o.h / 2).max(6);
        sx >= o.x - tx && sx <= o.x + o.w + tx && sy >= o.y - ty && sy <= o.y + o.h + ty
    };
    if let Some(o) = occ.iter().find(|o| contient(o)) {
        return Temoin::Oui {
            texte: format!(
                "texte lu « {} » sous le point ({:.0} %)",
                pixels::citable(&o.texte, 60),
                o.conf
            ),
            boite: Boite {
                x: o.x,
                y: o.y,
                w: o.w,
                h: o.h,
            },
        };
    }
    if let Some(o) = occ
        .iter()
        .min_by_key(|o| (o.centre().0 - sx).abs() + (o.centre().1 - sy).abs())
    {
        let d = (((o.centre().0 - sx).pow(2) + (o.centre().1 - sy).pow(2)) as f64).sqrt();
        return Temoin::Desaccord(format!(
            "« {} » est lu à {:.0} px du point, en {},{}",
            pixels::citable(&o.texte, 60),
            d,
            o.centre().0,
            o.centre().1
        ));
    }
    Temoin::Aucun("texte lu : le motif n'est pas lu sous le point".into())
}

/// La plus petite boîte de l'arbre (AT-SPI, DevTools ; jamais l'OCR ni l'œil) qui contient le point.
fn temoin_arbre(b: &Bureau, wid: Option<u32>, x: i32, y: i32, motif: &str) -> Temoin {
    let Some(f) = wid.and_then(|w| b.fenetres.get(&w)) else {
        return Temoin::Aucun("arbre : pas de fenêtre connue sous le point".into());
    };
    let aire_f = f
        .boite_visible()
        .map(|(_, _, w, h)| w as i64 * h as i64)
        .unwrap_or(0);
    let de_l_arbre = |e: &&crate::modele::Element| {
        matches!(
            source_de_cle(&e.cle_source),
            Barreau::P1Devtools | Barreau::P2Atspi
        ) && !e.source.contains("ocr")
            && !e.source.contains("qwen")
            && !e.source.contains("oeil")
            && !e.hors_vue
            && e.w > 0
            && e.h > 0
    };
    let elements: Vec<&crate::modele::Element> = f.elements.iter().filter(de_l_arbre).collect();
    if elements.is_empty() {
        return Temoin::Aucun("arbre : fenêtre sans arbre (muette)".into());
    }
    let sous = elements
        .iter()
        .filter(|e| x >= e.x && x < e.x + e.w && y >= e.y && y < e.y + e.h)
        .filter(|e| aire_f == 0 || (e.w as i64 * e.h as i64) * 100 <= aire_f * 15)
        .min_by_key(|e| e.w as i64 * e.h as i64);
    let m = pixels::normaliser(motif);
    let conforme = |nom: &str| {
        let n = pixels::normaliser(nom);
        m.len() >= 2 && n.len() >= 2 && (n.contains(&m) || m.contains(&n))
    };
    let boite = |e: &crate::modele::Element| Boite {
        x: e.x,
        y: e.y,
        w: e.w,
        h: e.h,
    };
    if let Some(e) = sous.filter(|e| conforme(&e.nom)) {
        return Temoin::Oui {
            texte: format!(
                "boîte de l'arbre : {} « {} » ({}) contient le point, nom conforme",
                e.role,
                pixels::citable(&e.nom, 60),
                e.id
            ),
            boite: boite(e),
        };
    }
    if let Some(e) = sous.filter(|e| !pixels::normaliser(&e.nom).is_empty()) {
        // Le point tombe sur un élément nommé autrement alors qu'un AUTRE porte le nom du motif : à côté.
        if let Some(autre) = elements
            .iter()
            .find(|a| a.id != e.id && m.len() >= 2 && pixels::normaliser(&a.nom) == m)
        {
            return Temoin::Desaccord(format!(
                "le point tombe sur {} « {} » ({}), le motif est {} « {} » ({})",
                e.role,
                pixels::citable(&e.nom, 40),
                e.id,
                autre.role,
                pixels::citable(&autre.nom, 40),
                autre.id
            ));
        }
    }
    // Le point tombe JUSTE à côté d'un élément au nom conforme (une case de 13 px manquée de 4 px, mesuré au banc) :
    // l'arbre confirme la cible et donne sa vraie boîte. Nom d'au moins 3 lettres (« OK » ne suffit pas).
    let pres = elements
        .iter()
        .filter(|e| pixels::normaliser(&e.nom).chars().count() >= 3 && conforme(&e.nom))
        .filter(|e| (e.w as i64 * e.h as i64) * 100 <= aire_f.max(1) * 15 || aire_f == 0)
        .map(|e| (ecart_boite(x, y, boite(e)), e))
        .filter(|(d, _)| *d <= PRES_PX)
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((d, e)) = pres {
        return Temoin::Oui {
            texte: format!(
                "boîte de l'arbre : {} « {} » ({}) à {:.0} px du point, nom conforme",
                e.role,
                pixels::citable(&e.nom, 60),
                e.id,
                d
            ),
            boite: boite(e),
        };
    }
    match sous {
        None => Temoin::Aucun("arbre : aucune boîte d'élément sous le point".into()),
        Some(e) => Temoin::Oui {
            texte: format!(
                "boîte de l'arbre : {} « {} » ({}) contient le point",
                e.role,
                pixels::citable(&e.nom, 60),
                e.id
            ),
            boite: boite(e),
        },
    }
}

/// Distance d'un point à une boîte (0 dedans).
fn ecart_boite(x: i32, y: i32, b: Boite) -> f64 {
    let dx = (b.x - x).max(x - (b.x + b.w - 1)).max(0) as f64;
    let dy = (b.y - y).max(y - (b.y + b.h - 1)).max(0) as f64;
    (dx * dx + dy * dy).sqrt()
}

/// Les points de chaque passe, en pixels écran, avec les valeurs brutes rendues par Qwen.
fn passes_texte(passes: &[Passe], cap: &Capture) -> String {
    passes
        .iter()
        .enumerate()
        .map(|(i, p)| {
            format!(
                "{} ({},{}) brut ({:.0},{:.0}) {}",
                i + 1,
                cap.ox + p.x.round() as i32,
                cap.oy + p.y.round() as i32,
                p.brut.0,
                p.brut.1,
                p.convention
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Une passe de Qwen : la région envoyée (coordonnées IMAGE) et le point rendu (coordonnées IMAGE).
#[derive(Clone, Debug, PartialEq)]
struct Passe {
    region: (i32, i32, i32, i32),
    x: f64,
    y: f64,
    brut: (f64, f64),
    convention: &'static str,
}

/// Le point normalisé (0-1) d'une région → coordonnées de l'image capturée.
fn vers_image(region: (i32, i32, i32, i32), u: f64, v: f64) -> (f64, f64) {
    (
        region.0 as f64 + u.clamp(0.0, 1.0) * region.2 as f64,
        region.1 as f64 + v.clamp(0.0, 1.0) * region.3 as f64,
    )
}

/// Agrandissement d'un morceau montré à Qwen : vers ~1 100 px au plus grand côté, ×1 à ×4.
fn facteur_zoom(w: u32, h: u32) -> u32 {
    (1100 / w.max(h).max(1)).clamp(1, 4)
}

/// Une demande de point sur une région (coordonnées IMAGE) : 3 essais au plus si la réponse est illisible.
/// `Ok(None)` : Qwen dit ne pas voir la cible.
async fn demander(
    img: &Image,
    region: (i32, i32, i32, i32),
    motif: &str,
    zoom: bool,
    fin: Instant,
) -> Result<Option<Passe>, String> {
    let morceau = if region == (0, 0, img.w as i32, img.h as i32) {
        img.clone()
    } else {
        pixels::rogner(img, region.0, region.1, region.2, region.3)
    };
    let region = (region.0, region.1, morceau.w as i32, morceau.h as i32);
    let envoi = if zoom {
        pixels::agrandir_rgb(&morceau, facteur_zoom(morceau.w, morceau.h))
    } else {
        pixels::redimensionner(&morceau, qwen::LARGEUR)
    };
    let mut derniere = String::new();
    for essai in 0..3 {
        let reste = fin.saturating_duration_since(Instant::now());
        if reste < Duration::from_millis(500) {
            return Err("échéance atteinte".into());
        }
        match qwen::pointer(&envoi, motif, zoom, essai > 0, reste.min(DELAI_QWEN)).await {
            Ok(qwen::Reponse::Vu(p)) => {
                if !(-0.01..=1.01).contains(&p.u) || !(-0.01..=1.01).contains(&p.v) {
                    return Err(format!(
                        "point hors fenêtre (brut {:.0}, {:.0})",
                        p.brut.0, p.brut.1
                    ));
                }
                let (x, y) = vers_image(region, p.u, p.v);
                return Ok(Some(Passe {
                    region,
                    x,
                    y,
                    brut: p.brut,
                    convention: p.convention,
                }));
            }
            Ok(qwen::Reponse::PasVu) => return Ok(None),
            Ok(qwen::Reponse::Illisible(d)) => derniere = d,
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "réponse illisible après 3 essais : « {} »",
        pixels::citable(&derniere, 80)
    ))
}

/// Une occurrence relue au zoom confirme l'occurrence d'origine (même endroit).
fn confirme(o: &Occurrence, z: &Occurrence) -> bool {
    let (cx, cy) = z.centre();
    pixels::meme_boite(o, z)
        || (cx >= o.x - 4 && cx <= o.x + o.w + 4 && cy >= o.y - 4 && cy <= o.y + o.h + 4)
}

/// Une occurrence lue → un candidat P3 (pixels écran, clé `ocr|…`, fenêtre de la cible).
fn candidat_texte(b: &Bureau, v: &Vise, o: &Occurrence, zoome: bool) -> Candidat {
    let (cx, cy) = o.centre();
    let (wid, titre, app) = if v.fenetre {
        (v.wid, v.titre.clone(), v.app.clone())
    } else {
        match fenetre_au_point(b, cx, cy) {
            Some(f) => (Some(f.wid), Some(f.titre.clone()), Some(f.app.clone())),
            None => (v.wid, v.titre.clone(), v.app.clone()),
        }
    };
    let texte = pixels::citable(&o.texte, 120);
    let contexte = format!(
        "{} « {} », lu à {:.0} %{}",
        if o.entiere { "libellé seul" } else { "ligne" },
        pixels::citable(&o.ligne, 60),
        o.conf,
        if zoome {
            format!(" au zoom ×{ZOOM}")
        } else {
            String::new()
        }
    );
    Candidat {
        source: Some(Barreau::P3Texte),
        id: None,
        cle: Some(format!(
            "ocr|{}|{}|{}|{}|{}|{texte}",
            wid.unwrap_or(0),
            o.x,
            o.y,
            o.w,
            o.h
        )),
        wid,
        fenetre: titre,
        app,
        boite: Some(Boite {
            x: o.x,
            y: o.y,
            w: o.w,
            h: o.h,
        }),
        role: "texte".into(),
        nom: texte,
        etats: vec![],
        score: (o.conf / 100.0).clamp(0.0, 1.0),
        temoin: None,
        contexte: Some(contexte),
    }
}

/// Dessine les marques (coordonnées écran) sur l'image d'origine `origine`.
fn marquer(img: &mut Image, origine: (i32, i32), marques: &[Marque]) {
    for m in marques {
        match *m {
            Marque::Boite(b, c) => pixels::encadrer(
                img,
                (b.x - origine.0 - 2, b.y - origine.1 - 2, b.w + 4, b.h + 4),
                c,
                2,
            ),
            Marque::Croix(x, y, c) => pixels::croix(img, x - origine.0, y - origine.1, c),
        }
    }
}

// -----------------------------------------------------------------------------------------------------------------
// Relevés : la capture liée à un candidat image (A4 : usage unique, moins de 60 s).

/// Ce qui a été lu sur l'image pour un candidat : de quoi vérifier, juste avant le clic, que c'est toujours là.
#[derive(Clone, Debug, PartialEq)]
pub struct Releve {
    pub cle: String,
    pub wid: Option<u32>,
    pub boite: Boite,
    /// Le texte lu (ou le motif décrit à Qwen) : donnée non fiable, pour les messages seulement.
    pub texte: String,
    /// Empreinte 12×6 des pixels de la boîte au moment de la lecture ([`pixels::vignette`]).
    pub empreinte: Vec<u8>,
    pub lu_a: std::time::Instant,
}

static RELEVES: Mutex<VecDeque<Releve>> = Mutex::new(VecDeque::new());
const RELEVES_MAX: usize = 64;

fn retenir(r: Releve) {
    let mut v = RELEVES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|x| x.cle != r.cle);
    v.push_back(r);
    while v.len() > RELEVES_MAX {
        v.pop_front();
    }
}

fn retenir_candidat(c: &Candidat, cap: &Capture, texte: &str) {
    let (Some(cle), Some(b)) = (&c.cle, c.boite) else {
        return;
    };
    retenir(Releve {
        cle: cle.clone(),
        wid: c.wid,
        boite: b,
        texte: pixels::citable(texte, 120),
        empreinte: pixels::vignette(&cap.img, b.x - cap.ox, b.y - cap.oy, b.w, b.h),
        lu_a: std::time::Instant::now(),
    });
}

/// Pour le barreau A4/A5 : prend le relevé d'un candidat image (UNE fois), s'il a moins de 60 s.
#[allow(dead_code)] // interface pour le module physique (A4/A5), branchée à l'intégration
pub fn consommer(cle: &str) -> Result<Releve, String> {
    consommer_a(cle, std::time::Instant::now())
}

fn consommer_a(cle: &str, maintenant: std::time::Instant) -> Result<Releve, String> {
    let mut v = RELEVES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(i) = v.iter().position(|r| r.cle == cle) else {
        return Err(
            "aucune capture liée à cette cible (déjà utilisée, ou jamais lue) : relis".into(),
        );
    };
    let r = v.remove(i).ok_or("relevé introuvable")?;
    let age = maintenant.saturating_duration_since(r.lu_a);
    if age > AGE_RELEVE {
        return Err(format!(
            "capture vieille de {:.0} s (plus de {} s) : relis avant d'agir",
            age.as_secs_f64(),
            AGE_RELEVE.as_secs()
        ));
    }
    Ok(r)
}

/// Juste avant le clic : la boîte est recapturée et doit ressembler à ce qui a été lu (écart d'empreinte ≤ 8 %).
#[allow(dead_code)] // interface pour le module physique (A4/A5), branchée à l'intégration
pub async fn toujours_la(
    display: Option<String>,
    r: &Releve,
    echeance: Instant,
) -> Result<(), String> {
    let b = r.boite;
    let cap = pixels::capturer_ecran(display, (b.x, b.y, b.w, b.h), echeance).await?;
    if cap.ox != b.x || cap.oy != b.y || cap.img.w as i32 != b.w || cap.img.h as i32 != b.h {
        return Err("la boîte sort de l'écran depuis la lecture".into());
    }
    let v = pixels::vignette(&cap.img, 0, 0, b.w, b.h);
    let e = pixels::ecart(&v, &r.empreinte);
    if e > 0.08 {
        return Err(format!(
            "la zone a changé depuis la lecture (écart {:.0} %) : relis",
            e * 100.0
        ));
    }
    Ok(())
}

/// Une capture pour l'utilisateur (P5/A6) quand aucun barreau image n'en a pris : la fenêtre `wid` (sinon l'active, sinon
/// l'écran entier), publiée dans le dossier d'état. Rend son chemin.
#[allow(dead_code)] // interface pour gardes::Utilisateur / l'orchestrateur, branchée à l'intégration
pub async fn capturer_pour_humain(
    milieu: &'static crate::milieu::Milieu,
    partage: &crate::Partage,
    wid: Option<u32>,
    echeance: Instant,
) -> Result<String, String> {
    let v = Vision {
        barreau: Barreau::P5Humain,
        milieu,
        partage: partage.clone(),
    };
    v.affichage_sur()?;
    let vise = {
        let b = partage.read().await;
        let ecran = (0, 0, b.largeur.max(8), b.hauteur.max(8));
        match wid
            .and_then(|w| b.fenetres.get(&w))
            .filter(|f| f.wid != SHELL)
        {
            Some(f) => viser_fenetre(&b, f, ecran),
            None => viser_dans(&b, None),
        }
        .unwrap_or(Vise {
            wid: None,
            titre: None,
            app: None,
            boite: ecran,
            fenetre: false,
            recouverte: false,
        })
    };
    let cap = v.capturer(&vise, echeance).await?;
    v.publier(&cap, vec![], "humain").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::{Element, Fenetre};
    use crate::x11::Geo;

    fn element(id: &str, cle: &str, role: &str, nom: &str, b: (i32, i32, i32, i32)) -> Element {
        Element {
            id: id.into(),
            cle_source: cle.into(),
            role: role.into(),
            role_atspi: role.into(),
            nom: nom.into(),
            texte: None,
            valeur: None,
            etats: vec![],
            x: b.0,
            y: b.1,
            w: b.2,
            h: b.3,
            parent: None,
            profondeur: 2,
            enfants: 0,
            source: "atspi".into(),
            identite: "stable".into(),
            visible_source: true,
            hors_vue: false,
            wid: "0x7".into(),
            actions: vec![],
            interfaces: vec![],
            libelle: None,
            description: None,
        }
    }

    fn bureau(elements: Vec<Element>) -> Bureau {
        let mut b = Bureau::nouveau();
        b.largeur = 2560;
        b.hauteur = 1440;
        let mut f = Fenetre::nouvelle(
            7,
            "Témoin".into(),
            "temoin".into(),
            None,
            Some(Geo {
                x: 190,
                y: 140,
                l: 660,
                h: 340,
                marges: (10, 10, 10, 10),
            }),
        );
        f.visible = Some(true);
        f.elements = elements;
        b.fenetres.insert(7, f);
        b.empilement = vec![7];
        b.active = 7;
        b
    }

    fn occ(texte: &str, x: i32, y: i32, w: i32, h: i32) -> Occurrence {
        Occurrence {
            texte: texte.into(),
            x,
            y,
            w,
            h,
            conf: 91.0,
            ligne: texte.into(),
            entiere: true,
        }
    }

    #[test]
    fn viser_la_fenetre_active_sans_ombres() {
        let b = bureau(vec![]);
        let v = viser_dans(&b, None).expect("fenêtre active");
        assert_eq!(v.wid, Some(7));
        assert_eq!(
            v.boite,
            (200, 150, 640, 320),
            "boîte visible, ombres CSD retirées"
        );
        assert!(v.fenetre);
        assert!(!v.recouverte);
    }

    #[test]
    fn viser_une_zone_bornee_a_l_ecran() {
        let b = bureau(vec![]);
        let z = Zone {
            x: 2500,
            y: 1400,
            l: 400,
            h: 400,
        };
        let v = viser_dans(&b, Some(z)).expect("zone");
        assert_eq!(v.boite, (2500, 1400, 60, 40));
        assert!(!v.fenetre, "une zone se lit sur les pixels de l'écran");
        let hors = Zone {
            x: 3000,
            y: 10,
            l: 50,
            h: 50,
        };
        assert!(viser_dans(&b, Some(hors)).is_err());
    }

    #[test]
    fn viser_sans_fenetre_active_refuse_proprement() {
        let mut b = bureau(vec![]);
        b.active = 99;
        let e = viser_dans(&b, None).expect_err("rien d'actif");
        assert!(e.contains("ecran fenetre"), "{e}");
        let mut b = bureau(vec![]);
        b.active = SHELL;
        assert!(
            viser_dans(&b, None).is_err(),
            "la barre de GNOME n'est pas une fenêtre à lire"
        );
    }

    #[test]
    fn viser_detecte_une_fenetre_qui_recouvre() {
        let mut b = bureau(vec![]);
        let mut dessus = Fenetre::nouvelle(
            8,
            "Dessus".into(),
            "autre".into(),
            None,
            Some(Geo {
                x: 450,
                y: 250,
                l: 200,
                h: 120,
                marges: (0, 0, 0, 0),
            }),
        );
        dessus.visible = Some(true);
        b.fenetres.insert(8, dessus);
        b.empilement = vec![7, 8];
        let v = viser_dans(&b, None).expect("fenêtre active");
        assert!(
            v.recouverte,
            "la fenêtre 8 couvre le centre (520, 310) de la fenêtre active"
        );
        // Sous la fenêtre active dans l'empilement : elle ne la recouvre pas.
        b.empilement = vec![8, 7];
        assert!(!viser_dans(&b, None).expect("active").recouverte);
    }

    #[test]
    fn qwen_ne_touche_pas_a_un_captcha() {
        let b = bureau(vec![element(
            "e1",
            ":1.5/o/1",
            "case",
            "Je ne suis pas un robot",
            (300, 300, 20, 20),
        )]);
        assert!(captcha_en_vue(&b, Some(7), "les images avec des feux"));
        let sans = bureau(vec![element(
            "e1",
            ":1.5/o/1",
            "bouton",
            "Valider",
            (300, 300, 90, 30),
        )]);
        assert!(!captcha_en_vue(&sans, Some(7), "icône engrenage"));
        assert!(captcha_en_vue(&sans, Some(7), "la case du captcha"));
        assert!(!captcha_en_vue(&sans, None, "rond rouge"));
    }

    #[test]
    fn conversion_des_points_de_qwen() {
        // Région de zoom (100, 50) 300×200 de l'image ; point normalisé (0,5 ; 0,25) → (250, 100).
        assert_eq!(vers_image((100, 50, 300, 200), 0.5, 0.25), (250.0, 100.0));
        // Bornée à la région.
        assert_eq!(vers_image((0, 0, 100, 100), 1.2, -0.3), (100.0, 0.0));
        assert_eq!(facteur_zoom(360, 240), 3);
        assert_eq!(facteur_zoom(1600, 900), 1);
        assert_eq!(facteur_zoom(160, 110), 4);
    }

    #[test]
    fn temoin_texte_sous_le_point_ou_en_desaccord() {
        let o = vec![occ("Valider", 400, 300, 80, 20)];
        match juger_texte(&o, (440, 310)) {
            Temoin::Oui { boite, .. } => assert_eq!(
                boite,
                Boite {
                    x: 400,
                    y: 300,
                    w: 80,
                    h: 20
                }
            ),
            t => panic!("attendu Oui : {t:?}"),
        }
        assert!(matches!(juger_texte(&o, (600, 310)), Temoin::Desaccord(_)));
        assert!(matches!(juger_texte(&[], (600, 310)), Temoin::Aucun(_)));
    }

    #[test]
    fn temoin_de_l_arbre() {
        let b = bureau(vec![
            element("e1", ":1.5/o/1", "bouton", "Valider", (300, 300, 90, 30)),
            element("e2", ":1.5/o/2", "bouton", "Annuler", (400, 300, 90, 30)),
            element("e3", ":1.5/o/3", "bouton", "", (500, 300, 30, 30)),
            element(
                "e4",
                "ocr|7|600|300|60|20|Lu",
                "texte",
                "Lu",
                (600, 300, 60, 20),
            ),
            element("e5", ":1.5/o/5", "panneau", "", (200, 150, 640, 320)),
        ]);
        match temoin_arbre(&b, Some(7), 340, 310, "Valider") {
            Temoin::Oui { texte, .. } => assert!(texte.contains("nom conforme"), "{texte}"),
            t => panic!("{t:?}"),
        }
        // Le point tombe sur « Annuler » alors que « Valider » existe : désaccord.
        assert!(matches!(
            temoin_arbre(&b, Some(7), 440, 310, "Valider"),
            Temoin::Desaccord(_)
        ));
        // Une icône sans nom : témoin (la boîte), sans conformité de nom.
        match temoin_arbre(&b, Some(7), 510, 310, "engrenage") {
            Temoin::Oui { texte, boite } => {
                assert!(!texte.contains("conforme"));
                assert_eq!(boite.w, 30);
            }
            t => panic!("{t:?}"),
        }
        // Une ligne lue par l'OCR n'est pas un témoin de l'arbre ; le grand panneau non plus.
        assert!(matches!(
            temoin_arbre(&b, Some(7), 620, 305, "Lu"),
            Temoin::Aucun(_)
        ));
        assert!(matches!(
            temoin_arbre(&b, Some(7), 700, 400, "x"),
            Temoin::Aucun(_)
        ));
        // Juste à côté d'une case au nom conforme (mesuré au banc : point à 4 px d'une case de 13 px) : confirmée,
        // avec la vraie boîte ; un nom de 2 lettres ne suffit pas (« OK » est partout).
        let b = bureau(vec![
            element("e6", ":1.5/o/6", "case", "Tiers payant", (284, 410, 13, 13)),
            element("e7", ":1.5/o/7", "bouton", "OK", (600, 410, 40, 30)),
        ]);
        match temoin_arbre(&b, Some(7), 280, 412, "case à cocher Tiers payant") {
            Temoin::Oui { texte, boite } => {
                assert!(texte.contains("à 4 px"), "{texte}");
                assert_eq!(
                    boite,
                    Boite {
                        x: 284,
                        y: 410,
                        w: 13,
                        h: 13
                    }
                );
            }
            t => panic!("{t:?}"),
        }
        assert!(matches!(
            temoin_arbre(&b, Some(7), 250, 412, "case à cocher Tiers payant"),
            Temoin::Aucun(_)
        ));
        assert!(matches!(
            temoin_arbre(&b, Some(7), 596, 420, "bouton OK"),
            Temoin::Aucun(_)
        ));
        // Fenêtre muette.
        let muette = bureau(vec![]);
        assert!(matches!(
            temoin_arbre(&muette, Some(7), 340, 310, "Valider"),
            Temoin::Aucun(_)
        ));
    }

    #[test]
    fn candidat_texte_porte_sa_fenetre_et_sa_preuve() {
        let b = bureau(vec![]);
        let v = viser_dans(&b, None).expect("active");
        let mut o = occ("Valider", 400, 300, 80, 20);
        o.ligne = "Valider la commande".into();
        o.entiere = false;
        let c = candidat_texte(&b, &v, &o, true);
        assert_eq!(c.source, Some(Barreau::P3Texte));
        assert_eq!(c.wid, Some(7));
        assert_eq!(
            c.boite,
            Some(Boite {
                x: 400,
                y: 300,
                w: 80,
                h: 20
            })
        );
        assert_eq!(
            source_de_cle(c.cle.as_deref().unwrap_or("")),
            Barreau::P3Texte
        );
        let ctx = c.contexte.unwrap_or_default();
        assert!(
            ctx.contains("ligne « Valider la commande »") && ctx.contains("zoom ×3"),
            "{ctx}"
        );
        assert!((c.score - 0.91).abs() < 1e-9);
    }

    #[test]
    fn releve_usage_unique_et_perime_a_60_s() {
        let t0 = std::time::Instant::now();
        let r = |cle: &str| Releve {
            cle: cle.into(),
            wid: Some(7),
            boite: Boite {
                x: 1,
                y: 2,
                w: 3,
                h: 4,
            },
            texte: "OK".into(),
            empreinte: vec![0; 72],
            lu_a: t0,
        };
        retenir(r("test-releve-a"));
        assert!(consommer_a("test-releve-a", t0 + Duration::from_secs(5)).is_ok());
        assert!(
            consommer_a("test-releve-a", t0 + Duration::from_secs(6)).is_err(),
            "usage unique"
        );
        retenir(r("test-releve-b"));
        let e = consommer_a("test-releve-b", t0 + Duration::from_secs(61)).expect_err("périmé");
        assert!(e.contains("60 s"), "{e}");
        assert!(consommer_a("test-releve-inconnu", t0).is_err());
    }

    #[test]
    fn marques_bornees_a_l_image() {
        let mut img = Image {
            w: 50,
            h: 40,
            rgb: vec![0; 50 * 40 * 3],
        };
        marquer(
            &mut img,
            (100, 100),
            &[
                Marque::Boite(
                    Boite {
                        x: 110,
                        y: 110,
                        w: 10,
                        h: 10,
                    },
                    ORANGE,
                ),
                Marque::Croix(90, 90, MAGENTA),
                Marque::Boite(
                    Boite {
                        x: 140,
                        y: 130,
                        w: 100,
                        h: 100,
                    },
                    BLEU,
                ),
            ],
        );
        // Le cadre orange passe en (8, 8) (boîte − 2 px).
        let k = (8 * 50 + 8) * 3;
        assert_eq!(&img.rgb[k..k + 3], &ORANGE);
    }
}
