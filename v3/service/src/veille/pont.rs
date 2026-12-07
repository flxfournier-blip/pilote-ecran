//! Le pont HTTP de la veille (`veille.py:Pont`), servi par le service unique.
//!
//! - Sur le port du service : sous `/veille/…` (`/veille/etat`, `/veille/evenements?n=&src=`, `/veille/flux?src=`
//!   en SSE, `/veille/texte?tout=1`, `/veille/oeil`) — c'est ce qu'appelle la commande `ecran veille`.
//! - Sur le port de COMPATIBILITÉ (`ECRAN_PORT_VEILLE`, 8792 sur le poste : le TPE simulé ne connaît que lui) : les
//!   routes de l'ancien pont sous leurs anciens noms — `/`, `/etat`, `/evenements`, `/flux`, `/texte`, `/oeil`, et,
//!   branchées par `pont.rs`, `/carte`, `/carte/flux`, `/carte/cible`, `POST /annonce`.
//!
//! Lecture seule (aucune route n'agit), 127.0.0.1 seulement, et les contrôles d'en-têtes du pont du service
//! (`garde_locale` : pas un navigateur, hôte de boucle locale) appliqués par celui qui monte ces routes.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Query;
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use super::{filtre_depuis, retenu, Veille};

fn veille() -> Result<&'static Arc<Veille>, Box<Response>> {
    super::get().ok_or_else(|| {
        Box::new((StatusCode::SERVICE_UNAVAILABLE, Json(json!({"erreur": "veille non démarrée"}))).into_response())
    })
}

fn json_brut(corps: String) -> Response {
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], corps).into_response()
}

async fn aide() -> Response {
    Json(json!({
        "pont": "veille", "lecture_seule": true, "service": "ecran-service",
        "images_autorisees": super::get().map(|v| v.reglages.oeil_auto).unwrap_or(false),
        "routes": ["/etat", "/carte?fenetre=MOTIF", "/carte/flux?fenetre=MOTIF&duree=60 (SSE)", "/carte/cible?id=ID",
                   "/texte?tout=1", "/oeil", "/evenements?n=50&src=a,b", "/flux?src=a,b (SSE)",
                   "POST /annonce {app, titre, lignes[], etat{}}"],
    }))
    .into_response()
}

async fn etat() -> Response {
    match veille() {
        Ok(v) => json_brut(v.bus.instantane()),
        Err(r) => *r,
    }
}

async fn evenements(Query(q): Query<HashMap<String, String>>) -> Response {
    let v = match veille() {
        Ok(v) => v.clone(),
        Err(r) => return *r,
    };
    let n = q.get("n").and_then(|x| x.parse::<usize>().ok()).unwrap_or(50).clamp(1, 2000);
    let filtre = filtre_depuis(q.get("src").map(String::as_str).unwrap_or(""));
    // Le journal fait jusqu'à 4 Mo : lu hors de la boucle des tâches.
    match tokio::task::spawn_blocking(move || v.bus.evenements(n, &filtre)).await {
        Ok(evs) => Json(evs).into_response(),
        Err(_) => (StatusCode::CONFLICT, Json(json!({"erreur": "lecture du journal interrompue"}))).into_response(),
    }
}

/// `GET /flux?src=a,b` : chaque événement à la seconde où il arrive (`data: {…}`), un `: ping` toutes les 15 s.
async fn flux(Query(q): Query<HashMap<String, String>>) -> Response {
    let v = match veille() {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let filtre = filtre_depuis(q.get("src").map(String::as_str).unwrap_or(""));
    Sse::new(flux_d_evenements(v.bus.abonner(), filtre))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
        .into_response()
}

fn flux_d_evenements(
    rx: broadcast::Receiver<Arc<str>>,
    filtre: Vec<String>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let suite = stream::unfold((rx, filtre), |(mut rx, filtre)| async move {
        loop {
            match rx.recv().await {
                Ok(ligne) => {
                    if !filtre.is_empty() {
                        let d: Value = serde_json::from_str(&ligne).unwrap_or(Value::Null);
                        let t = |k: &str| d.get(k).and_then(|x| x.as_str()).unwrap_or("");
                        if !retenu(t("src"), t("ev"), &filtre) {
                            continue;
                        }
                    }
                    return Some((Ok(Event::default().data(&*ligne)), (rx, filtre)));
                }
                // Un abonné trop lent a perdu des lignes (comme la file pleine de l'ancien pont) : on continue.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    stream::once(async { Ok(Event::default().comment("pont veille")) }).chain(suite)
}

async fn texte(Query(q): Query<HashMap<String, String>>) -> Response {
    match veille() {
        Ok(v) => Json(super::texte::lire(&v.partage, q.get("tout").map(|t| t == "1").unwrap_or(false)).await)
            .into_response(),
        Err(r) => *r,
    }
}

/// L'œil à la demande. Le regard part dans une tâche détachée : un client qui s'en va ne le coupe pas au milieu
/// (l'œil resterait « en cours »).
async fn oeil(Query(q): Query<HashMap<String, String>>) -> Response {
    let v = match veille() {
        Ok(v) => v.clone(),
        Err(r) => return *r,
    };
    let raison = q.get("raison").cloned().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "demande via le pont".into());
    match tokio::spawn(async move { super::oeil::regarder_maintenant(&v, &raison).await }).await {
        Ok((code, corps)) => (StatusCode::from_u16(code).unwrap_or(StatusCode::CONFLICT), Json(corps)).into_response(),
        Err(_) => (StatusCode::CONFLICT, Json(json!({"erreur": "regard interrompu"}))).into_response(),
    }
}

/// `POST /veille/oeil` sur le port du service : une capture et un passage par Qwen ne se déclenchent que d'un
/// programme local (corps JSON exigé), comme `POST /oeil`.
async fn oeil_local(h: axum::http::HeaderMap, q: Query<HashMap<String, String>>) -> Response {
    let port = super::get().map(|v| v.lieu.port).unwrap_or(0);
    if let Err(m) = crate::pont::appelant_local(&h, port) {
        return (StatusCode::FORBIDDEN, Json(json!({"erreur": m}))).into_response();
    }
    oeil(q).await
}

/// Les routes de la veille sur le port du service, sous `/veille/…`.
pub fn routes() -> Router {
    Router::new()
        .route("/veille/etat", get(etat))
        .route("/veille/evenements", get(evenements))
        .route("/veille/flux", get(flux))
        .route("/veille/texte", get(texte))
        .route("/veille/oeil", axum::routing::post(oeil_local))
}

/// Les routes de l'ancien pont 8792 sous leurs anciens noms (la carte et l'annonce sont ajoutées par `pont.rs`).
pub fn routes_compat() -> Router {
    Router::new()
        .route("/", get(aide))
        .route("/etat", get(etat))
        .route("/evenements", get(evenements))
        .route("/flux", get(flux))
        .route("/texte", get(texte))
        .route("/oeil", get(oeil))
}

/// Le port de compatibilité de la veille, s'il doit être ouvert.
pub fn port_compat() -> Option<u16> {
    super::get().and_then(|v| v.reglages.port_compat)
}

/// Ouvre le port de compatibilité (127.0.0.1 seulement) et y sert `app`. Au redémarrage, l'ancien processus peut
/// tenir le port une seconde : dix essais, puis une ligne `veille/erreur` — le service, lui, continue.
pub fn lancer_compat(app: Router) {
    let Some(v) = super::get().cloned() else { return };
    let Some(port) = v.reglages.port_compat else {
        if let Some(pourquoi) = &v.reglages.compat_refuse {
            v.emettre("veille", "pont", &format!("pont de compatibilité fermé : {pourquoi}"), json!({}));
        }
        return;
    };
    tokio::spawn(async move {
        let mut erreur = String::new();
        for _ in 0..10 {
            match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                Ok(ecoute) => {
                    v.emettre(
                        "veille",
                        "pont",
                        &format!(
                            "pont HTTP ouvert sur 127.0.0.1:{port} (/etat /carte /texte /oeil /evenements /flux, POST \
                             /annonce), lecture seule"
                        ),
                        json!({}),
                    );
                    if let Err(e) = axum::serve(ecoute, app).await {
                        v.emettre("veille", "erreur", &super::couper(&format!("pont HTTP arrêté sur le port {port} : {e}"), 160), json!({}));
                    }
                    return;
                }
                Err(e) => erreur = e.to_string(),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        v.emettre(
            "veille",
            "erreur",
            &super::couper(&format!("pont HTTP impossible sur le port {port} : {erreur}"), 160),
            json!({}),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::veille::Bus;

    /// Port de la partie « flux » de `test_veille.py:PontTest` : le filtre par source, la forme SSE.
    #[tokio::test]
    async fn flux_filtre_par_source() {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let bus = Bus::nouveau(d.path().join("veille.jsonl"));
        let mut f = std::pin::pin!(flux_d_evenements(bus.abonner(), filtre_depuis("audio")));
        // L'ancien pont ouvrait le flux par un commentaire « pont veille ».
        assert!(f.next().await.is_some());
        bus.emettre("gpu", "charge", "ignore par le filtre", json!({"util": 1}));
        bus.emettre("audio", "joue", "audio : Spotify joue", json!({"app": "Spotify"}));
        let suivant = tokio::time::timeout(Duration::from_secs(2), f.next()).await.expect("un événement").expect("flux ouvert");
        // `Event` ne se relit pas : on le rend en réponse SSE et on lit ses octets.
        let rendu = format!("{suivant:?}");
        assert!(rendu.contains("audio : Spotify joue"), "{rendu}");
        assert!(!rendu.contains("ignore par le filtre"), "{rendu}");
    }

    #[tokio::test]
    async fn sans_veille_les_routes_repondent_503() {
        // Les tests unitaires ne démarrent pas la veille : chaque route le dit au lieu de paniquer.
        if super::super::get().is_none() {
            assert_eq!(etat().await.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(texte(Query(HashMap::new())).await.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(port_compat(), None);
        }
        assert_eq!(aide().await.status(), StatusCode::OK);
    }
}
