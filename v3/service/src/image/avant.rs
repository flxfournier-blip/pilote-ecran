//! Ce qui a changé à l'écran, par les pixels : `ecran diff`, et le verdict par capture des options `--attendre S`
//! et `--voir` d'une action (`ecran.py:verdict`, `cmd_diff`, `perception.stable`).
//!
//! **Rien n'est capturé d'office** (cartes/04 L089) : une action ordinaire ne prend aucune image. La capture
//! « avant » (`avant.png`) vient de l'une de ces demandes explicites :
//! - une vue PLEIN ÉCRAN (`voir` ou `texte` sans `--zone`) : c'est l'écran d'avant ton prochain geste ;
//! - une action lancée avec `--attendre S` ou `--voir` : la commande demande la capture d'avant (`/image/avant`),
//!   agit, puis demande le verdict (`/image/verdict`) — écran stabilisé (S secondes au plus), « changement 3,2 % —
//!   2 zone(s) : … » ou « aucun changement visible », `avant.png` et `apres.png` écrits comme par l'ancien outil.
//!
//! `ecran diff` compare `avant.png` à l'écran de l'instant. Le résultat est un INDICE (un survol change aussi des
//! pixels), jamais une preuve : le résultat attendu se relit (`ecran regard`, `ecran lire`, `--verifier`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;

use crate::agir::gardes;
use crate::pixels::{self, Image};
use crate::pont::Etat;

use super::dessin::{self, Mode};
use super::{args, lecture, refs, Demande, Sortie};

/// Les écritures d'`avant.png` et sa lecture par `diff` ne se croisent pas.
static ECRITURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// La capture d'avant une action avec `--attendre` / `--voir`, par lecteur, en attendant le verdict.
static EN_ATTENTE: Mutex<Option<HashMap<String, (Image, std::time::Instant)>>> = Mutex::new(None);
/// Une capture d'avant qui n'a pas reçu son verdict en deux minutes est oubliée.
const ATTENTE_MAX: Duration = Duration::from_secs(120);
/// Au plus ce nombre de captures d'avant gardées (une par lecteur, ~11 Mo chacune sur l'écran du poste).
const ATTENTES_MAX: usize = 3;
/// Attente par défaut du verdict (`ecran.py:options_action`), pas de recapture et seuil de stabilité
/// (`perception.stable`).
const ATTENDRE_DEFAUT: f64 = 1.5;
const PAS_STABLE: Duration = Duration::from_millis(150);
const SEUIL_STABLE_PCT: f64 = 0.05;

fn poser_attente(lecteur: &str, img: Image) {
    let mut g = EN_ATTENTE.lock().unwrap_or_else(|e| e.into_inner());
    let t = g.get_or_insert_with(HashMap::new);
    t.retain(|_, (_, quand)| quand.elapsed() < ATTENTE_MAX);
    if !t.contains_key(lecteur) && t.len() >= ATTENTES_MAX {
        t.clear();
    }
    t.insert(lecteur.to_string(), (img, std::time::Instant::now()));
}

fn prendre_attente(lecteur: &str) -> Option<Image> {
    let mut g = EN_ATTENTE.lock().unwrap_or_else(|e| e.into_inner());
    let (img, quand) = g.as_mut()?.remove(lecteur)?;
    (quand.elapsed() < ATTENTE_MAX).then_some(img)
}

/// Une capture plein écran devient la référence de `diff` (`avant.png`).
pub async fn retenir_reference(e: &Etat, pleine: Image) -> Result<(), String> {
    let _ecriture = ECRITURE.lock().await;
    super::ecrire_png(&e.milieu.dossiers, "avant.png", pleine).await
}

/// La lecture de texte vient d'écrire `texte.png` (la même capture plein écran) : elle devient la référence de `diff`
/// sans être encodée une seconde fois.
pub async fn reference_depuis_texte(e: &Etat) -> Result<(), String> {
    let _ecriture = ECRITURE.lock().await;
    let d = e.milieu.dossiers.clone();
    tokio::task::spawn_blocking(move || {
        let tmp = d.chemin(&format!(".avant.png.{}", std::process::id()));
        std::fs::copy(d.chemin("texte.png"), &tmp)
            .and_then(|_| std::fs::rename(&tmp, d.chemin("avant.png")))
            .map_err(|x| format!("avant.png : {x}"))
    })
    .await
    .map_err(|x| format!("avant.png : {x}"))?
}

/// `POST /image/avant` : la commande s'apprête à agir avec `--attendre` ou `--voir` — l'écran d'avant est capturé et
/// gardé en mémoire pour le verdict. Une capture impossible n'empêche jamais l'action : on le dit, c'est tout.
pub async fn poser(e: Etat, d: Demande) -> Sortie {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(&e).await;
    match super::capturer(&e, (0, 0, largeur, hauteur)).await {
        Ok((img, _, _)) => poser_attente(&d.lecteur, img),
        Err(m) => s.avertir(format!(
            "⚠ pas de capture d'avant ({m}) : le verdict dira seulement si l'écran est stable"
        )),
    }
    s
}

/// Recapture jusqu'à deux images successives quasi identiques, ou `max_s` écoulées (`perception.stable`).
/// Rend (dernière image, stable ?, durée).
async fn stabiliser(e: &Etat, zone: super::Zone, max_s: f64) -> Result<(Image, bool, f64), String> {
    let debut = Instant::now();
    let mut precedente = super::capturer(e, zone).await?.0;
    loop {
        tokio::time::sleep(PAS_STABLE).await;
        let courante = super::capturer(e, zone).await?.0;
        let pct = dessin::comparer(&precedente, &courante, &[], (0, 0))
            .map(|d| d.pct)
            .unwrap_or(100.0);
        let duree = debut.elapsed().as_secs_f64();
        if pct < SEUIL_STABLE_PCT {
            return Ok((courante, true, duree));
        }
        if duree >= max_s {
            return Ok((courante, false, duree));
        }
        precedente = courante;
    }
}

fn zones_texte(zones: &[super::Zone], n: usize) -> String {
    zones
        .iter()
        .take(n)
        .map(|(x, y, l, h)| format!("{x},{y} {l}×{h}"))
        .collect::<Vec<_>>()
        .join(" ; ")
}

/// `POST /image/verdict` : après une action lancée avec `--attendre S` et/ou `--voir` (`ecran.py:verdict`).
/// Arguments : `--attendre S`, `--voir`, `--abandon` (l'action n'est pas partie : la capture d'avant est oubliée).
pub async fn verdict(e: Etat, d: Demande) -> Sortie {
    match verdict_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn verdict_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let mut reste = d.args.clone();
    let attendre = match args::extraire_option(&mut reste, "--attendre").map_err(Sortie::usage)? {
        Some(v) => {
            args::entier(&v, "--attendre (s)", Some(0), Some(30)).map_err(Sortie::usage)? as f64
        }
        None => ATTENDRE_DEFAUT,
    };
    args::options_valides(&reste, &["--voir", "--abandon"], "verdict").map_err(Sortie::usage)?;
    let avant = prendre_attente(&d.lecteur);
    if reste.iter().any(|a| a == "--abandon") {
        return Ok(s);
    }
    let voir = reste.iter().any(|a| a == "--voir");
    let dossiers = &e.milieu.dossiers;
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let ts = super::maintenant();
    let (apres, stable, duree) = stabiliser(e, (0, 0, largeur, hauteur), attendre)
        .await
        .map_err(|m| {
            Sortie::echec(
                0,
                format!("⚠ verdict impossible ({m}) : relis l'écran (`ecran regard`)"),
            )
        })?;
    let active = super::fenetre_active(e).await;
    let mut desc = match &avant {
        Some(a) => match dessin::comparer(a, &apres, &dessin::zones_ignorees(largeur), (0, 0)) {
            Ok(ecart) if !ecart.zones.is_empty() => format!(
                "changement {:.1} % — {} zone(s) : {}{}",
                ecart.pct,
                ecart.zones.len(),
                zones_texte(&ecart.zones, 3),
                if ecart.zones.len() > 3 { " …" } else { "" }
            ),
            Ok(_) => "aucun changement visible".to_string(),
            Err(m) => format!("comparaison impossible ({m})"),
        },
        None => "pas de capture d'avant : changement non mesuré".to_string(),
    };
    if !stable {
        desc.push_str(&format!(
            " (l'écran bougeait encore après {duree:.1} s : `ecran attendre --stable 1`)"
        ));
    }
    s.ligne(format!("   → {desc} — fenêtre « {} »", active.titre));
    if voir {
        // L'image d'après l'action, sans nouvelle lecture : les anciens repères ne valent plus pour elle.
        refs::oublier(&d.lecteur);
        for f in ["elements.json", "texte.json"] {
            let _ = std::fs::remove_file(dossiers.chemin(f));
        }
        let cadrage = dessin::cadrer(
            (apres.w as i32, apres.h as i32),
            (0, 0),
            &Mode::Fenetre,
            active.geo,
        )
        .map_err(Sortie::usage)?;
        let (bx0, by0, bx1, by1) = cadrage.boite;
        let decoupe = pixels::rogner(&apres, bx0, by0, bx1 - bx0, by1 - by0);
        let img = dessin::a_l_echelle(&decoupe, cadrage.echelle);
        let (iw, ih) = (img.w, img.h);
        super::ecrire_png(dossiers, "ecran.png", img)
            .await
            .map_err(Sortie::usage)?;
        super::ecrire_fichier(
            dossiers,
            "ecran.json",
            json!({"ts": ts, "origine": [cadrage.origine.0, cadrage.origine.1], "echelle": cadrage.echelle,
                   "taille": [iw, ih], "mode": "apres-action", "par": "ecran-service"})
            .to_string()
            .as_bytes(),
        )
        .map_err(Sortie::usage)?;
        s.ligne(format!(
            "Image après action : {} ({iw}×{ih}, origine {},{}, échelle {}) — fenêtre « {} »",
            dossiers.chemin("ecran.png").display(),
            cadrage.origine.0,
            cadrage.origine.1,
            super::g(cadrage.echelle),
            active.titre
        ));
        s.ligne(format!(
            "Capture prise il y a {:.1} s ; inspecte cette image avant l’action suivante. Coordonnées image : --img.",
            (super::maintenant() - ts).max(0.0)
        ));
    }
    // `avant.png` et `apres.png`, comme le verdict de l'ancien outil : `ecran diff` repart de cet « avant ».
    if let Some(a) = avant {
        if let Err(m) = retenir_reference(e, a).await {
            s.avertir(format!("⚠ {m}"));
        }
    }
    if let Err(m) = super::ecrire_png(dossiers, "apres.png", apres).await {
        s.avertir(format!("⚠ {m}"));
    }
    Ok(s)
}

/// `ecran diff [--texte] [--zone X Y L H] [--json]` : ce qui a changé depuis la capture « avant ».
pub async fn diff(e: Etat, d: Demande) -> Sortie {
    match diff_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn diff_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (largeur, hauteur) = super::taille_ecran(e).await;
    let mut reste = d.args.clone();
    let (zone, rognee) =
        args::extraire_zone(&mut reste, largeur, hauteur).map_err(Sortie::usage)?;
    if let Some(r) = rognee {
        s.avertir(r);
    }
    args::options_valides(&reste, &["--texte", "--json"], "diff").map_err(Sortie::usage)?;
    let dossiers = &e.milieu.dossiers;
    let chemin = dossiers.chemin("avant.png");
    let (avant, age) = {
        let _ecriture = ECRITURE.lock().await;
        let age = std::fs::metadata(&chemin)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs_f64());
        let lu = tokio::task::spawn_blocking(move || dessin::lire_png(&chemin)).await;
        match (lu, age) {
            (Ok(Ok(img)), Some(age)) => (img, age),
            _ => {
                return Err(Sortie::usage(
                    "pas de capture « avant » : ni vue plein écran (`ecran voir`, `ecran texte`) ni action avec `--attendre` ou `--voir` — regarde, agis, puis `ecran diff`",
                ))
            }
        }
    };
    let (etat, bandeau) = super::ligne_etat(dossiers, &d.lecteur);
    if let Some(b) = bandeau {
        s.avertir(b);
    }
    gardes::rafraichir_actif(dossiers, &d.lecteur);
    let (maintenant, _, _) = super::capturer(e, (0, 0, largeur, hauteur))
        .await
        .map_err(|m| Sortie::usage(m).avec_avertissements(&s))?;
    if (avant.w, avant.h) != (maintenant.w, maintenant.h) {
        return Err(Sortie::usage(format!(
            "la capture « avant » ({}×{}) n'a plus la taille de l'écran ({}×{}) : refais `ecran voir`",
            avant.w, avant.h, maintenant.w, maintenant.h
        )));
    }
    let exclure = dessin::zones_ignorees(avant.w as i32);
    let (avant, maintenant, origine) = match zone {
        Some((x, y, l, h)) => (
            pixels::rogner(&avant, x, y, l, h),
            pixels::rogner(&maintenant, x, y, l, h),
            (x, y),
        ),
        None => (avant, maintenant, (0, 0)),
    };
    let ecart = dessin::comparer(&avant, &maintenant, &exclure, origine).map_err(Sortie::usage)?;
    let mut changes: Vec<(&'static str, String)> = vec![];
    if reste.iter().any(|a| a == "--texte") {
        for (x, y, l, h) in ecart.zones.iter().take(5) {
            // Zone élargie à la ligne : un mot changé se lit dans sa phrase. Marge verticale d'au moins 20 px (à
            // 6 px, tesseract perdait « Compté » et le chiffre d'un texte de 24 px, mesuré le 26/09).
            let mv = (*h).max(20);
            let (bx0, by0) = ((x - 300).max(origine.0), (y - mv).max(origine.1));
            let bx1 = (x + l + 300).min(origine.0 + avant.w as i32);
            let by1 = (y + h + mv).min(origine.1 + avant.h as i32);
            let cadre = (bx0 - origine.0, by0 - origine.1, bx1 - bx0, by1 - by0);
            let mut lus: Vec<Vec<(String, String)>> = vec![];
            for img in [&avant, &maintenant] {
                let morceau = pixels::rogner(img, cadre.0, cadre.1, cadre.2, cadre.3);
                let lignes = match lecture::lire_image(&morceau, (bx0, by0), None, 11).await {
                    Ok((_, lignes)) => lignes,
                    Err(m) => {
                        return Err(Sortie::usage(format!("lecture du texte impossible : {m}"))
                            .avec_avertissements(&s))
                    }
                };
                lus.push(
                    lignes
                        .iter()
                        .map(|li| (lecture::normaliser(&li.texte), li.texte.clone()))
                        .collect(),
                );
            }
            let (a, b) = (&lus[0], &lus[1]);
            for (k, t) in b {
                if !a.iter().any(|(ka, _)| ka == k) {
                    changes.push(("+", t.clone()));
                }
            }
            for (k, t) in a {
                if !b.iter().any(|(kb, _)| kb == k) {
                    changes.push(("−", t.clone()));
                }
            }
        }
    }
    if reste.iter().any(|a| a == "--json") {
        s.ligne(
            json!({"etat": etat, "depuis_s": (age * 10.0).round() / 10.0, "pct": ecart.pct,
                   "zones": ecart.zones.iter().map(|z| [z.0, z.1, z.2, z.3]).collect::<Vec<_>>(),
                   "texte": changes.iter().map(|(sens, t)| json!({"sens": sens, "texte": t})).collect::<Vec<_>>()})
            .to_string(),
        );
        return Ok(s);
    }
    s.ligne(etat);
    if ecart.zones.is_empty() {
        s.ligne(format!(
            "aucun changement visible depuis la capture d'il y a {age:.0} s"
        ));
    } else {
        s.ligne(format!(
            "changement {:.1} % depuis la capture d'il y a {age:.0} s — {} zone(s) : {}",
            ecart.pct,
            ecart.zones.len(),
            zones_texte(&ecart.zones, 5)
        ));
    }
    for (sens, t) in &changes {
        s.ligne(format!("  {sens} « {t} »"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_d_avant_gardee_pour_un_seul_verdict() {
        let img = Image {
            w: 2,
            h: 2,
            rgb: vec![9; 12],
        };
        poser_attente("lecteur-avant", img.clone());
        assert_eq!(
            prendre_attente("lecteur-avant").map(|i| i.rgb),
            Some(vec![9; 12])
        );
        assert!(
            prendre_attente("lecteur-avant").is_none(),
            "prise une seule fois"
        );
        assert!(prendre_attente("lecteur-jamais").is_none());
        // Un autre lecteur ne prend pas la capture du premier.
        poser_attente("lecteur-a", img);
        assert!(prendre_attente("lecteur-b").is_none());
        assert!(prendre_attente("lecteur-a").is_some());
    }

    #[test]
    fn zones_au_format_de_l_ancien_outil() {
        let z = vec![
            (10, 20, 300, 40),
            (500, 600, 12, 18),
            (1, 2, 3, 4),
            (5, 6, 7, 8),
        ];
        assert_eq!(zones_texte(&z, 3), "10,20 300×40 ; 500,600 12×18 ; 1,2 3×4");
        assert_eq!(zones_texte(&z[..1], 5), "10,20 300×40");
    }
}
