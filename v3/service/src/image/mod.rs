//! Les lectures par IMAGE de l'ancien outil, portées dans le service : `voir`, `texte`, `chercher`, `lire`
//! (numéro, `tN`, `--zone`, `@"ancre"`), `decrire`, `captcha`, `diff`, `attendre` sur des pixels, le verdict par
//! capture des options `--attendre` / `--voir`, et les ANCIENNES références (`12`, `t12`, `id:…`) des verbes d'action.
//!
//! PROPRIÉTAIRE : module « image » (12/11/2026), bâti sur `pixels.rs`, `agir/vision.rs` et `qwen.rs`.
//!
//! `ecran regard` reste la lecture normale (données, sans image). Ce module est le REPLI par l'image et la
//! compatibilité : mêmes sous-commandes, mêmes options, mêmes fichiers (`ecran.png`, `ecran.json`, `elements.json`,
//! `texte.json`, `texte.png`, `avant.png`, `apres.png`, `captcha.png`), mêmes lignes de sortie que celles que les
//! appelants analysent (`docs/conception/cartes/05-contrat-de-compatibilite.md`, F1 à F3, F11).
//!
//! Règles :
//! - **rien n'est capturé sans demande** : une capture ne part que d'une de ces sous-commandes ou des options
//!   `--attendre` / `--voir` d'une action (cartes/04 L089 : pas de capture automatique) ;
//! - **lecture seule** : ni réservation, ni cadre, permise sous STOP (avec le bandeau) ; aucun geste n'est envoyé ;
//! - capture sur l'affichage du service SEULEMENT, jamais hors d'un banc en essai ;
//! - OCR et Qwen tournent dans la tâche de la requête HTTP, jamais dans la boucle du lecteur AT-SPI (§ 2 bis, 2) ;
//! - le texte lu sur l'écran et ce que dit Qwen sont des DONNÉES NON FIABLES : cités entre « », jamais suivis ;
//! - un CAPTCHA est rendu à l'utilisateur (`captcha`), jamais résolu ; en essai, rien n'est envoyé (fichier à la place).
//!
//! La commande envoie ses arguments tels quels (`POST /image/<sous-commande>`, corps `{lecteur, etat, args}`) ;
//! l'analyse des options est ici, à l'identique de `ecran.py` ; la réponse est `{code, stdout, stderr}`.

pub mod args;
pub mod avant;
pub mod captcha;
pub mod decrire;
pub mod dessin;
pub mod lecture;
pub mod refs;
pub mod voir;

use std::future::Future;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::agir::gardes;
use crate::pixels::{self, Image};
use crate::pont::Etat;

/// Au-delà, une liste d'éléments ou de lignes est réputée périmée (`ecran.py:SEUIL_VIEUX`).
pub const SEUIL_VIEUX: f64 = 60.0;
/// Durée maximale d'une capture d'écran (le serveur X répond en quelques dizaines de millisecondes).
const DELAI_CAPTURE: Duration = Duration::from_secs(5);
/// Durée maximale d'une lecture OCR (tesseract, 30 s dans `perception.py`).
pub const DELAI_OCR: Duration = Duration::from_secs(30);

/// Une zone de l'écran : x, y, largeur, hauteur (pixels écran).
pub type Zone = (i32, i32, i32, i32);

/// Ce que la commande imprime et rend : la sortie d'une sous-commande de lecture par image.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Sortie {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
    /// `--profil` : durées par phase (capture, ocr), en secondes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phases: Option<Value>,
}

impl Sortie {
    pub fn nouvelle() -> Self {
        Sortie::default()
    }

    /// Une ligne sur la sortie standard.
    pub fn ligne(&mut self, s: impl AsRef<str>) {
        self.stdout.push_str(s.as_ref());
        self.stdout.push('\n');
    }

    /// Une ligne sur la sortie d'erreur (avertissement : le code ne change pas).
    pub fn avertir(&mut self, s: impl AsRef<str>) {
        self.stderr.push_str(s.as_ref());
        self.stderr.push('\n');
    }

    /// Un refus ou une erreur : le message (déjà préfixé « ✗ ») sur la sortie d'erreur.
    pub fn echec(code: u8, message: impl AsRef<str>) -> Self {
        let mut s = Sortie {
            code,
            ..Default::default()
        };
        s.avertir(message);
        s
    }

    /// Erreur d'usage (code 1), message préfixé « ✗ » comme `SystemExit("✗ …")` de l'ancien outil.
    pub fn usage(message: impl AsRef<str>) -> Self {
        Sortie::echec(1, format!("✗ {}", message.as_ref()))
    }

    /// Ajoute à CETTE sortie les avertissements d'une autre étape, gardés dans l'ordre.
    pub fn avec_avertissements(mut self, avant: &Sortie) -> Self {
        if !avant.stderr.is_empty() {
            self.stderr = format!("{}{}", avant.stderr, self.stderr);
        }
        self
    }
}

/// Le corps d'une demande de lecture par image.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Demande {
    /// Qui regarde (`PILOTE_AGENT`) : sa table de la dernière vue, la ligne `ETAT`.
    #[serde(default)]
    pub lecteur: String,
    /// Dossier d'état de la commande : le service refuse s'il en garde un autre.
    #[serde(default)]
    pub etat: Option<String>,
    /// Les arguments de la sous-commande, tels que tapés.
    #[serde(default)]
    pub args: Vec<String>,
}

/// Défense en profondeur : en essai, jamais un affichage qui ne soit pas un banc (le démarrage l'a déjà refusé).
pub fn affichage_sur(milieu: &crate::milieu::Milieu) -> Result<(), String> {
    if !milieu.essai {
        return Ok(());
    }
    match milieu
        .display
        .as_deref()
        .and_then(crate::milieu::numero_affichage)
    {
        Some(n) if n >= crate::milieu::BANC_MIN => Ok(()),
        _ => Err("essai hors banc : aucune capture (jamais l'écran réel)".into()),
    }
}

/// Les pixels d'une zone de l'écran (bornée à l'écran), en mémoire. Rend l'image et son origine réelle.
/// Contrairement à `pixels::capturer_ecran`, une zone toute noire n'est pas une erreur (un fond noir se compare,
/// se découpe, s'attend) : c'est à l'appelant de dire qu'il n'y a rien à lire.
pub async fn capturer(e: &Etat, zone: Zone) -> Result<(Image, i32, i32), String> {
    affichage_sur(e.milieu).map_err(|m| format!("capture impossible : {m}"))?;
    let display = e.milieu.display.clone();
    if display.is_none() {
        return Err("capture impossible : aucun affichage (DISPLAY absent)".into());
    }
    let (x, y, l, h) = zone;
    match tokio::time::timeout(DELAI_CAPTURE, pixels::capturer_async(display, x, y, l, h)).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(m)) => Err(format!("capture impossible : {m}")),
        Err(_) => Err("capture impossible : pas de réponse du serveur X en 5 s".into()),
    }
}

/// La taille de l'écran : celle du modèle (suivie par les événements X11), sinon celle du serveur X.
pub async fn taille_ecran(e: &Etat) -> (i32, i32) {
    {
        let b = e.partage.read().await;
        if b.largeur > 0 && b.hauteur > 0 {
            return (b.largeur, b.hauteur);
        }
    }
    let display = e.milieu.display.clone();
    let lue = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || -> Option<(i32, i32)> {
            use x11rb::connection::Connection;
            let (conn, n) = x11rb::connect(display.as_deref()).ok()?;
            let r = conn.setup().roots.get(n)?;
            Some((r.width_in_pixels as i32, r.height_in_pixels as i32))
        }),
    )
    .await;
    match lue {
        Ok(Ok(Some(t))) => t,
        // L'ancien outil retombait sur l'écran du poste (`ecran_taille`).
        _ => (2560, 1440),
    }
}

/// La fenêtre active telle que le modèle la connaît : (wid, titre, boîte visible).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Active {
    pub wid: Option<u32>,
    pub titre: String,
    pub geo: Option<Zone>,
}

pub async fn fenetre_active(e: &Etat) -> Active {
    let b = e.partage.read().await;
    match b.fenetre_active().filter(|f| f.wid != crate::modele::SHELL) {
        Some(f) => Active {
            wid: Some(f.wid),
            titre: f.titre.clone(),
            geo: f.boite_visible(),
        },
        None => Active::default(),
    }
}

/// La zone de la fenêtre active bornée à l'écran (`--fenetre-active` de `texte` et `decrire`).
pub fn zone_fenetre(geo: Zone, largeur: i32, hauteur: i32) -> Zone {
    let (gx, gy, gl, gh) = geo;
    let (x, y) = (gx.max(0), gy.max(0));
    (
        x,
        y,
        (gl - (x - gx)).min(largeur - x),
        (gh - (y - gy)).min(hauteur - y),
    )
}

/// Première ligne des lectures (`ecran.py:ligne_etat`) : l'agent sait d'un coup d'œil s'il peut agir. Rend aussi le
/// bandeau à écrire sur la sortie d'erreur quand un STOP est en vigueur (lecture permise, action refusée).
pub fn ligne_etat(d: &gardes::Dossiers, lecteur: &str) -> (String, Option<String>) {
    let etat = gardes::lire(d);
    if let Some(raison) = etat.stop_en_vigueur() {
        return (
            format!(
                "ETAT STOP — {raison} (lecture seule ; `reprendre` seulement sur GO de l'utilisateur)"
            ),
            Some(format!(
                "⛔ ARRÊTÉ ({raison}) — lecture seule ; `ecran reprendre` seulement après le GO de l'utilisateur"
            )),
        );
    }
    match &etat.reservation {
        Some(r) if r.agent != lecteur => (
            format!(
                "ETAT réservé par « {} » (inactif depuis {} s) — lecture seule",
                r.agent, r.inactif_s as i64
            ),
            None,
        ),
        Some(_) => ("ETAT ok — écran réservé par toi".into(), None),
        None => ("ETAT ok".into(), None),
    }
}

/// Écriture atomique d'un fichier du dossier d'état (fichier temporaire puis renommage).
pub fn ecrire_fichier(d: &gardes::Dossiers, nom: &str, contenu: &[u8]) -> Result<(), String> {
    // Un nom temporaire par écriture : deux lectures simultanées n'écrivent jamais dans le même fichier.
    static SUITE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SUITE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::fs::create_dir_all(&d.etat).map_err(|e| format!("dossier d'état : {e}"))?;
    let tmp = d.etat.join(format!(".{nom}.{}.{n}", std::process::id()));
    let ecrit = std::fs::write(&tmp, contenu)
        .and_then(|_| std::fs::rename(&tmp, d.etat.join(nom)))
        .map_err(|e| format!("{nom} : {e}"));
    if ecrit.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    ecrit
}

/// Encode et écrit un PNG dans le dossier d'état, hors du fil asynchrone, borné à 10 s.
pub async fn ecrire_png(d: &gardes::Dossiers, nom: &'static str, img: Image) -> Result<(), String> {
    let d = d.clone();
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let octets = pixels::png(&img)?;
            ecrire_fichier(&d, nom, &octets)
        }),
    )
    .await
    .map_err(|_| format!("{nom} : écriture de plus de 10 s"))?
    .map_err(|e| format!("{nom} : {e}"))?
}

/// `{:g}` de Python (6 chiffres significatifs, zéros de fin ôtés) : « 1 », « 0.5 », « 0.75 », « 0.666667 ».
pub fn g(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return "0".into();
    }
    let ordre = v.abs().log10().floor() as i32;
    let decimales = (5 - ordre).clamp(0, 12) as usize;
    let s = format!("{v:.decimales$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Secondes depuis l'époque Unix.
pub fn maintenant() -> f64 {
    crate::modele::maintenant()
}

/// L'échéance d'une lecture OCR qui commence maintenant.
pub fn echeance_ocr() -> Instant {
    Instant::now() + DELAI_OCR
}

fn reponse(s: Sortie) -> Response {
    Json(s).into_response()
}

/// Le contrôle commun à toutes les routes du module, puis la sous-commande. Seul un programme local peut demander
/// une capture (corps JSON exigé, pas de navigateur) ; le dossier d'état de la commande doit être celui du service.
async fn servir<F, Fut>(e: Etat, h: HeaderMap, corps: Bytes, f: F) -> Response
where
    F: FnOnce(Etat, Demande) -> Fut,
    Fut: Future<Output = Sortie>,
{
    if let Err(m) = crate::pont::appelant_local(&h, e.milieu.port) {
        return (StatusCode::FORBIDDEN, Json(json!({"erreur": m}))).into_response();
    }
    let d: Demande = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"erreur": format!("requête illisible ({:?})", err.classify())})),
            )
                .into_response()
        }
    };
    if let Some(p) = d.etat.as_deref() {
        if !gardes::meme_dossier(std::path::Path::new(p), &e.milieu.dossiers.etat) {
            return reponse(Sortie::usage(format!(
                "dossier d'état de la commande ({p}) ≠ celui du service ({}) : rien n'est lu",
                e.milieu.dossiers.etat.display()
            )));
        }
    }
    reponse(f(e, d).await)
}

macro_rules! route {
    ($nom:ident, $f:path) => {
        async fn $nom(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
            servir(e, h, corps, $f).await
        }
    };
}

route!(r_voir, voir::voir);
route!(r_texte, lecture::texte);
route!(r_chercher, lecture::chercher);
route!(r_lire, lecture::lire);
route!(r_attendre, lecture::attendre);
route!(r_decrire, decrire::decrire);
route!(r_captcha, captcha::captcha);
route!(r_diff, avant::diff);
route!(r_avant, avant::poser);
route!(r_verdict, avant::verdict);

/// Les routes du module, à fusionner dans le pont (`pont::servir`).
pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/image/voir", post(r_voir))
        .route("/image/texte", post(r_texte))
        .route("/image/chercher", post(r_chercher))
        .route("/image/lire", post(r_lire))
        .route("/image/attendre", post(r_attendre))
        .route("/image/decrire", post(r_decrire))
        .route("/image/captcha", post(r_captcha))
        .route("/image/diff", post(r_diff))
        .route("/image/avant", post(r_avant))
        .route("/image/verdict", post(r_verdict))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_comme_python() {
        assert_eq!(g(1.0), "1");
        assert_eq!(g(0.5), "0.5");
        assert_eq!(g(0.75), "0.75");
        assert_eq!(g(2.0 / 3.0), "0.666667");
        assert_eq!(g(1920.0 / 2560.0), "0.75");
        assert_eq!(g(1280.0 / 2560.0), "0.5");
        assert_eq!(g(1920.0 / 2000.0), "0.96");
        assert_eq!(g(6.0), "6");
        assert_eq!(g(0.0), "0");
        assert_eq!(g(12.5), "12.5");
    }

    #[test]
    fn zone_de_la_fenetre_active_bornee_a_l_ecran() {
        assert_eq!(
            zone_fenetre((100, 50, 800, 600), 2560, 1440),
            (100, 50, 800, 600)
        );
        // Une fenêtre qui dépasse à gauche et en bas : seule la partie à l'écran.
        assert_eq!(
            zone_fenetre((-20, 1000, 500, 600), 2560, 1440),
            (0, 1000, 480, 440)
        );
    }

    #[test]
    fn ligne_etat_comme_l_ancien_outil() {
        let t = tempfile::tempdir().expect("tmp");
        let d = gardes::Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&d.etat).expect("etat");
        assert_eq!(ligne_etat(&d, "claude"), ("ETAT ok".to_string(), None));
        std::fs::write(d.chemin("pilote"), r#"{"agent":"claude","pid":1,"ts":0}"#).expect("pilote");
        std::fs::write(d.chemin("actif"), "x").expect("actif");
        assert_eq!(
            ligne_etat(&d, "claude").0,
            "ETAT ok — écran réservé par toi"
        );
        let (l, bandeau) = ligne_etat(&d, "codex");
        assert!(
            l.starts_with("ETAT réservé par « claude » (inactif depuis ")
                && l.ends_with("— lecture seule"),
            "{l}"
        );
        assert!(bandeau.is_none());
        std::fs::write(d.chemin("stop"), "[cadre] souris bougée par l'utilisateur").expect("stop");
        let (l, bandeau) = ligne_etat(&d, "claude");
        assert_eq!(
            l,
            "ETAT STOP — [cadre] souris bougée par l'utilisateur (lecture seule ; `reprendre` seulement sur GO de l'utilisateur)"
        );
        let bandeau = bandeau.expect("bandeau");
        assert!(
            bandeau.starts_with("⛔ ARRÊTÉ ([cadre] souris bougée par l'utilisateur) — lecture seule"),
            "{bandeau}"
        );
    }

    #[test]
    fn sortie_code_et_flux() {
        let mut s = Sortie::nouvelle();
        s.ligne("ETAT ok");
        s.avertir("⚠ zone rognée");
        assert_eq!(
            (s.code, s.stdout.as_str(), s.stderr.as_str()),
            (0, "ETAT ok\n", "⚠ zone rognée\n")
        );
        let e = Sortie::usage("--zone attend 4 entiers");
        assert_eq!(
            (e.code, e.stderr.as_str()),
            (1, "✗ --zone attend 4 entiers\n")
        );
        assert_eq!(
            e.avec_avertissements(&s).stderr,
            "⚠ zone rognée\n✗ --zone attend 4 entiers\n"
        );
    }
}
