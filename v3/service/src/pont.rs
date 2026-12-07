//! Le pont HTTP local (127.0.0.1 seulement).
//!
//! - `GET /regard` : la page pour un agent (texte) ; `/regard.json` : la même, structurée.
//! - `GET /carte`, `/carte/cible?id=`, `/carte/flux` : le contrat qu'`ecran` connaît déjà.
//! - `POST /annonce` : une application déclare ce qu'elle affiche (TPE Tk…).
//! - `POST /agir` : une action (corps `ecran_commun::Requete`) → une `Enveloppe` JSON ; `POST /trouver` : ce que
//!   chaque barreau de perception voit d'une cible ; `GET /journal?n=` : les dernières actions, sans valeurs saisies.
//!   Ces routes refusent un appel de navigateur (en-tête `Origin` ou `Sec-Fetch-*`), un hôte autre que la boucle
//!   locale, et un corps qui n'est pas `application/json` (carte 99, F3).
//! - `POST /navigateur` : les verbes du navigateur de l'agent (module « navigateur », `navigateur/verbes.rs`) : page,
//!   onglets, aller, retour, avancer, recharger, envoyer, telecharger, dialogue, attendre — mêmes garde-fous que `/agir`.
//! - `GET /sante` : état du service (affichage, bus AT-SPI, dossier d'état, essai ou poste réel).
//! - `GET /poste` : le cadre, la vigie (module « poste », `poste/mod.rs`) et le pointeur relu à l'instant.
//! - `GET /zones[?zone=barre|dock[&texte=1]]` : les trois zones de l'écran et, pour une zone, ses éléments (la page
//!   de `ecran regard --zone …`) ; `POST /bureau` : passer sur le bureau du pilote (`ecran prendre --bureau`), avec
//!   les garde-fous d'une action (`poste/zones.rs`, `poste/bureau.rs`, 01-conception § 2 ter).
//! - Le bureau (module « commande + gardes », `pont/bureau.rs`) : `GET /fenetres` (format de `wmctrl -l`, titres
//!   complets), `POST /fenetre` (activer une fenêtre, CONFIRMÉ ; garde-fous comme `/agir`), `GET /selection` (le
//!   texte surligné), `POST /attendre` (un texte qui apparaît ou disparaît, ou le calme, suivi par le flux de deltas).
//!
//! Avant toute action (`/agir` hors lecture, `/fenetre`) : le dossier d'état de l'appelant doit être celui du service,
//! puis le pointeur est relu à l'instant sur le serveur X et comparé à `souris` (l'utilisateur a-t-il bougé la souris ?
//! `gardes::controler_souris`) — comme l'entrée d'`agir` dans l'ancien outil.

pub(crate) mod bureau;

use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};

use std::sync::Arc;

use crate::agir::{gardes, verifier, Moteur, Refus};
use crate::arbre::Demande;
use crate::devtools::Devtools;
use crate::modele::{maintenant, Memoire};
use crate::regard::{self, Options};
use crate::Partage;

#[derive(Clone)]
pub struct Etat {
    pub partage: Partage,
    pub diffusion: broadcast::Sender<Value>,
    pub cibles: mpsc::Sender<Demande>,
    pub devtools: Arc<Devtools>,
    pub demarre: f64,
    pub moteur: Arc<Moteur>,
    pub milieu: &'static crate::milieu::Milieu,
}

/// Seul un programme local (la commande `ecran`, curl) peut demander une action : pas une page web.
/// Un navigateur envoie toujours `Origin` (ou `Sec-Fetch-*`) sur un POST d'une autre origine ; exiger
/// `application/json` force en plus une requête préalable CORS, à laquelle ce pont ne répond pas ; l'hôte doit être
/// la boucle locale (contre le « DNS rebinding »).
pub fn appelant_local(h: &HeaderMap, port: u16) -> Result<(), String> {
    if h.contains_key(header::ORIGIN) || h.keys().any(|k| k.as_str().starts_with("sec-fetch-")) {
        return Err("appel venu d'un navigateur : refusé".into());
    }
    let hote = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let permis = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if !permis.iter().any(|p| p == hote) {
        return Err(format!("hôte « {hote} » refusé : seulement 127.0.0.1:{port}"));
    }
    let json = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase().starts_with("application/json"))
        .unwrap_or(false);
    if !json {
        return Err("corps attendu en application/json".into());
    }
    Ok(())
}

/// Un message d'erreur de lecture JSON qui ne recopie jamais le contenu (une valeur secrète mal formée y
/// apparaîtrait entre guillemets).
fn erreur_json(e: &serde_json::Error) -> String {
    let m = e.to_string();
    if m.contains('"') {
        format!("requête illisible ({:?}, ligne {}, colonne {})", e.classify(), e.line(), e.column())
    } else {
        format!("requête illisible : {m}")
    }
}

async fn agir(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = appelant_local(&h, e.milieu.port) {
        return (StatusCode::FORBIDDEN, Json(ecran_commun::Enveloppe::usage("?", m))).into_response();
    }
    let mut req: ecran_commun::Requete = match serde_json::from_slice(&corps) {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ecran_commun::Enveloppe::usage("?", erreur_json(&err))),
            )
                .into_response()
        }
    };
    // Module image : une ancienne référence (`12`, `t3`, `id:…`) est résolue par la dernière vue du lecteur, puis
    // suit l'échelle normale ; une vue périmée est refusée ici, rien n'est parti.
    let notes_image = match crate::image::refs::avant_agir(&e, &mut req).await {
        Ok(n) => n,
        Err(env) => return Json(*env).into_response(),
    };
    // Une ancienne référence résolue ET vérifiée sur l'image à cet instant : la vérification ne vaut que si le tour
    // ne se fait pas attendre (`Moteur::agir_verifie`).
    let verifiee_a = (!notes_image.is_empty()).then(std::time::Instant::now);
    // Le pointeur relu à l'instant (pas pour une lecture, ni pour un appelant d'un autre dossier d'état : le moteur
    // le refusera lui-même, sans qu'on écrive un `stop` ici pour une requête qui ne nous concerne pas).
    if !req.geste.est_lecture() && meme_dossier_que_le_service(&e, req.etat.as_deref()) {
        if let Err(r) = souris_immobile(&e).await {
            return Json(enveloppe_refus(req.geste.verbe(), r)).into_response();
        }
    }
    // L'action part dans une tâche DÉTACHÉE : un client qui s'en va (commande tuée, `timeout`, Ctrl-C) ne la coupe
    // plus au milieu (frappe tronquée, bouton DevTools resté enfoncé, aucune ligne de journal) ; elle va au bout,
    // est journalisée, et rend son enveloppe même si plus personne ne l'attend.
    let moteur = e.moteur.clone();
    let verbe = req.geste.verbe();
    let action = async move {
        let mut env = moteur.agir_verifie(req, verifiee_a).await;
        crate::image::refs::apres_agir(&mut env, &notes_image);
        env
    };
    match tokio::spawn(action).await {
        Ok(env) => Json(env).into_response(),
        Err(_) => Json(ecran_commun::Enveloppe::usage(
            verbe,
            "l'action s'est arrêtée sans réponse (tâche du service interrompue) : effet inconnu, relis l'écran",
        ))
        .into_response(),
    }
}

/// Le dossier d'état annoncé par l'appelant est-il celui du service ? (Absent : oui, comme dans le moteur.)
pub(crate) fn meme_dossier_que_le_service(e: &Etat, etat: Option<&str>) -> bool {
    etat.map(|p| gardes::meme_dossier(std::path::Path::new(p), &e.milieu.dossiers.etat))
        .unwrap_or(true)
}

/// Le contrôle « L'utilisateur a bougé la souris » : pointeur relu sur le serveur X (borné à 2 s) contre `souris`.
/// Sans X11 (aucun affichage), rien à comparer : le contrôle passe (les autres garde-fous restent).
pub(crate) async fn souris_immobile(e: &Etat) -> Result<(), Refus> {
    let display = e.milieu.display.clone();
    match bureau::borne(Duration::from_secs(2), move || bureau::pointeur(display.as_deref())).await {
        Ok(p) => gardes::controler_souris(&e.milieu.dossiers, p),
        Err(_) => Ok(()),
    }
}

/// Une enveloppe de refus de garde-fou (rien n'est parti).
fn enveloppe_refus(verbe: &str, r: Refus) -> ecran_commun::Enveloppe {
    let mut env = ecran_commun::Enveloppe::usage(verbe, r.message);
    env.code_sortie = r.code;
    env.effet = ecran_commun::Effet::Refuse;
    env.suite = r.suite;
    env
}

#[derive(serde::Deserialize)]
struct DemandeTrouver {
    cible: ecran_commun::Cible,
    #[serde(default)]
    delai_s: Option<f64>,
}

async fn trouver(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = appelant_local(&h, e.milieu.port) {
        return (StatusCode::FORBIDDEN, Json(json!({"erreur": m}))).into_response();
    }
    let d: DemandeTrouver = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => return (StatusCode::BAD_REQUEST, Json(json!({"erreur": erreur_json(&err)}))).into_response(),
    };
    let delai = d
        .delai_s
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(Duration::from_secs(10));
    Json(e.moteur.trouver(&d.cible, delai).await).into_response()
}

async fn journal(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let n = q
        .get("n")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(1, 300);
    Json(json!({"actions": e.moteur.journal(n)})).into_response()
}

async fn texte_elem(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let Some(id) = q.get("id").cloned() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"erreur": "id manquant"})),
        )
            .into_response();
    };
    let (tx, rx) = oneshot::channel();
    if e.cibles
        .send(Demande::Texte { id, repondre: tx })
        .await
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "lecteur AT-SPI indisponible"})),
        )
            .into_response();
    }
    match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok((code, v))) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::CONFLICT),
            Json(v),
        )
            .into_response(),
        _ => (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "lecture du texte trop longue"})),
        )
            .into_response(),
    }
}

async fn oeil(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let (tx, rx) = oneshot::channel();
    let motif = q.get("fenetre").cloned().filter(|s| !s.is_empty());
    if e.cibles
        .send(Demande::Oeil {
            motif,
            repondre: tx,
        })
        .await
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "lecteur indisponible"})),
        )
            .into_response();
    }
    match tokio::time::timeout(Duration::from_secs(70), rx).await {
        Ok(Ok((code, v))) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::CONFLICT),
            Json(v),
        )
            .into_response(),
        _ => (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "œil trop long"})),
        )
            .into_response(),
    }
}

async fn applis(State(e): State<Etat>) -> Response {
    let (tx, rx) = oneshot::channel();
    if e.cibles
        .send(Demande::Applis { repondre: tx })
        .await
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "lecteur AT-SPI indisponible"})),
        )
            .into_response();
    }
    match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok(v)) => Json(v).into_response(),
        _ => (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "diagnostic trop long"})),
        )
            .into_response(),
    }
}

fn texte(s: String) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], s).into_response()
}

/// Un regard demandé juste après un geste, ou pendant qu'un changement signalé attend sa relecture, attend cette
/// relecture (pressée : sans le repos de la fenêtre), [`verifier::ATTENTE_REGARD`] au plus, avant de rendre sa page
/// (défaut 4 de l'écran réel, 12/11 : la page montrait la valeur d'avant le clic). Rien n'est attendu quand rien n'est
/// en attente. Ce qui n'a pas été relu à temps est noté dans `o` : la page le dit (« relecture en attente »).
async fn relire_avant_regard(e: &Etat, o: &mut Options) {
    let attendues = regard::relectures_attendues(&*e.partage.read().await, o);
    if attendues.is_empty() {
        return;
    }
    let t0 = tokio::time::Instant::now();
    {
        let mut b = e.partage.write().await;
        for (w, _) in &attendues {
            b.presser(*w);
        }
    }
    let restantes =
        verifier::attendre_relectures(&e.partage, &e.diffusion, &attendues, t0 + verifier::ATTENTE_REGARD).await;
    o.attente_ms = t0.elapsed().as_millis() as u64;
    o.en_relecture = restantes.into_iter().collect();
}

async fn regard_page(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let mut o = options(&q);
    relire_avant_regard(&e, &mut o).await;
    let memoriser = q.get("memoriser").map(|v| v != "0").unwrap_or(true);
    let pilote = crate::lire_pilote(&e.milieu.dossiers.etat.to_string_lossy());
    let mut b = e.partage.write().await;
    // STOP et réservation lus À L'INSTANT (le modèle ne les relit qu'à son tour) : un regard fait juste après un
    // arrêt le dit en tête de page.
    b.pilote = pilote;
    let page = regard::page(&b, &o);
    if memoriser {
        b.memoriser(&o.lecteur);
    }
    texte(page)
}

async fn regard_json(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let mut o = options(&q);
    relire_avant_regard(&e, &mut o).await;
    let memoriser = q.get("memoriser").map(|v| v != "0").unwrap_or(true);
    let pilote = crate::lire_pilote(&e.milieu.dossiers.etat.to_string_lossy());
    let mut b = e.partage.write().await;
    // STOP et réservation lus À L'INSTANT (le modèle ne les relit qu'à son tour) : un regard fait juste après un
    // arrêt le dit en tête de page.
    b.pilote = pilote;
    let d = b.diff(&o.lecteur);
    let page = regard::page(&b, &o);
    let v = json!({
        "ts": maintenant(), "revision": b.revision, "session": b.session, "lecteur": o.lecteur,
        "page": page,
        "diff": {"premier": d.premier, "depuis": d.depuis, "ajoutes": d.ajoutes, "modifies": d.modifies,
                 "retires": d.retires.iter().map(|e| &e.id).collect::<Vec<_>>(),
                 "fenetres_ouvertes": d.fenetres_ouvertes, "fenetres_fermees": d.fenetres_fermees},
        "fenetre_active": b.fenetre_active().map(|f| f.to_json(maintenant())),
        "contexte": b.contexte(),
        // L'attente de la relecture en attente (0 : rien n'était en attente) et ce qui n'a pas été relu à temps.
        "relecture": {"attente_ms": o.attente_ms,
                      "en_attente": o.en_relecture.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>()},
    });
    if memoriser {
        b.memoriser(&o.lecteur);
    }
    Json(v).into_response()
}

fn options(q: &HashMap<String, String>) -> Options {
    Options {
        lecteur: q
            .get("lecteur")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "anonyme".into()),
        fenetre: q.get("fenetre").cloned().filter(|s| !s.is_empty()),
        element: q.get("element").cloned().filter(|s| !s.is_empty()),
        tout: q.get("tout").map(|v| v == "1").unwrap_or(false),
        lignes: q.get("lignes").and_then(|v| v.parse().ok()).unwrap_or(0),
        ..Default::default()
    }
}

async fn carte(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let b = e.partage.read().await;
    Json(b.instantane(q.get("fenetre").map(|s| s.as_str()))).into_response()
}

async fn cible(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let Some(id) = q.get("id").cloned() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"erreur": "id manquant"})),
        )
            .into_response();
    };
    let (tx, rx) = oneshot::channel();
    if e.cibles
        .send(Demande::Cible { id, repondre: tx })
        .await
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "lecteur AT-SPI indisponible"})),
        )
            .into_response();
    }
    match tokio::time::timeout(Duration::from_secs(8), rx).await {
        Ok(Ok((code, v))) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::CONFLICT),
            Json(v),
        )
            .into_response(),
        _ => (
            StatusCode::CONFLICT,
            Json(json!({"erreur": "vérification de la cible trop longue"})),
        )
            .into_response(),
    }
}

fn concerne(d: &Value, motif: &str) -> bool {
    if motif.is_empty() {
        return true;
    }
    let m = motif.to_lowercase();
    match d.get("type").and_then(|t| t.as_str()) {
        Some("fenetre") | Some("fermeture") => {
            let f = d.get("fenetre").cloned().unwrap_or(Value::Null);
            let t = f
                .get("titre")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            let a = f
                .get("app")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            t.contains(&m) || a.contains(&m)
        }
        _ => true,
    }
}

async fn flux(
    State(e): State<Etat>,
    Query(q): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let motif = q.get("fenetre").cloned().unwrap_or_default();
    let duree: Option<f64> = q
        .get("duree")
        .and_then(|v| v.parse().ok())
        .map(|d: f64| d.min(600.0));
    // Abonnement et instantané sous le même verrou : aucun delta perdu entre les deux.
    let (rx, premier) = {
        let b = e.partage.read().await;
        let rx = e.diffusion.subscribe();
        let mut inst = b.instantane(if motif.is_empty() { None } else { Some(&motif) });
        inst["type"] = json!("instantane");
        (rx, inst)
    };
    let m = motif.clone();
    let suite = stream::unfold(rx, move |mut rx| {
        let m = m.clone();
        async move {
            loop {
                match rx.recv().await {
                    Ok(v) => {
                        if concerne(&v, &m) {
                            return Some((
                                Ok::<Event, Infallible>(
                                    Event::default().event("changement").data(v.to_string()),
                                ),
                                rx,
                            ));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        return Some((
                            Ok(Event::default()
                                .event("resync")
                                .data(json!({"type": "resync"}).to_string())),
                            rx,
                        ));
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    });
    let tout = stream::once(async move {
        Ok::<Event, Infallible>(
            Event::default()
                .event("instantane")
                .data(premier.to_string()),
        )
    })
    .chain(suite);
    let fin = tokio::time::sleep(Duration::from_secs_f64(duree.unwrap_or(1e9)));
    Sse::new(tout.take_until(fin)).keep_alive(KeepAlive::new().interval(Duration::from_secs(1)))
}

/// Bornes d'une annonce (celles du pont de veille, `veille.py:1492-1518`, contrat F13) : titre 100 caractères,
/// 40 lignes de 160 caractères ; `etat` gardé s'il est un objet.
pub fn borner_annonce(v: &Value) -> Value {
    let couper = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mut a = serde_json::Map::new();
    for k in ["app", "titre"] {
        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
            a.insert(k.into(), json!(couper(s, if k == "titre" { 100 } else { 80 })));
        }
    }
    let lignes: Vec<Value> = v
        .get("lignes")
        .and_then(|l| l.as_array())
        .map(|l| {
            l.iter()
                .filter_map(|x| x.as_str())
                .take(40)
                .map(|s| json!(couper(s, 160)))
                .collect()
        })
        .unwrap_or_default();
    a.insert("lignes".into(), json!(lignes));
    if let Some(o) = v.get("etat").filter(|x| x.is_object()) {
        a.insert("etat".into(), o.clone());
    }
    Value::Object(a)
}

/// Pas un navigateur (`Origin`, `Sec-Fetch-*`) : une page web ne doit pas pouvoir écrire dans le modèle. Le TPE
/// (`tpe_simule.py`, urllib) n'envoie ni l'un ni l'autre.
fn pas_un_navigateur(h: &HeaderMap) -> Result<(), String> {
    if h.contains_key(header::ORIGIN) || h.keys().any(|k| k.as_str().starts_with("sec-fetch-")) {
        return Err("appel venu d'un navigateur : refusé".into());
    }
    Ok(())
}

async fn annonce(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = pas_un_navigateur(&h) {
        return (StatusCode::FORBIDDEN, Json(json!({"erreur": m}))).into_response();
    }
    let v: Value = match serde_json::from_slice(&corps) {
        Ok(v @ Value::Object(_)) => borner_annonce(&v),
        Ok(_) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"erreur": "objet JSON attendu"}))).into_response()
        }
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"erreur": erreur_json(&err)}))).into_response()
        }
    };
    let titre = v
        .get("titre")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let app = v
        .get("app")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if titre.is_empty() && app.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"erreur": "titre ou app requis"})),
        )
            .into_response();
    }
    // La veille en fait un événement `annonce/affiche` (seulement si le contenu change).
    crate::veille::annoncer(&v);
    let mut b = e.partage.write().await;
    let mut a = v.clone();
    a["recue_a"] = json!(maintenant());
    if !titre.is_empty() {
        b.annonces.insert(titre.clone(), a.clone());
    }
    if !app.is_empty() {
        b.annonces.insert(app.clone(), a.clone());
    }
    let wids: Vec<u32> = b
        .fenetres
        .values()
        .filter(|f| (!titre.is_empty() && f.titre == titre) || (!app.is_empty() && f.app == app))
        .map(|f| f.wid)
        .collect();
    let mut deltas = vec![];
    for w in wids {
        if let Some(f) = b.fenetres.get_mut(&w) {
            if f.annonce.as_ref() != Some(&a) {
                f.annonce = Some(a.clone());
                if let Some(d) = b.publier_meta(w) {
                    deltas.push(d);
                }
            }
        }
    }
    drop(b);
    for d in deltas {
        let _ = e.diffusion.send(d);
    }
    Json(json!({"ok": true})).into_response()
}

async fn sante(State(e): State<Etat>) -> Response {
    let pages = e.devtools.pages_resume().await;
    let b = e.partage.read().await;
    let lecteurs: HashMap<&String, &Memoire> = b.lecteurs.iter().collect();
    let m = e.milieu;
    Json(json!({
        "ok": true, "session": b.session, "revision": b.revision, "depuis_s": maintenant() - e.demarre,
        "service": "ecran-service", "port": m.port, "affichage": m.display, "bus_atspi": m.bus_choisi(),
        "etat_pilote": m.dossiers.etat, "essai": m.essai, "devtools_ecartes": m.cdp_ecartes,
        "fenetres": b.fenetres.len(), "a_relire": b.a_relire.len(),
        "devtools": {"ports": e.devtools.ports_actifs(), "pages": pages},
        "elements": b.fenetres.values().map(|f| f.elements.len()).sum::<usize>(),
        "lecteurs": lecteurs.iter().map(|(k, m)| (k.to_string(), json!({"revision": m.revision, "instant": m.instant}))).collect::<HashMap<_, _>>(),
        "erreurs": b.erreurs,
        // Finitions : profil AppArmor du service (défaut 1) et mémoire résidente (défaut 4).
        "confinement": crate::finitions::confinement::courant(),
        "memoire": crate::finitions::memoire::mesurer(),
        // L'action qui tient le tour du moteur (relecture du 12/11 : une commande tuée laisse son action finir).
        "action_en_cours": crate::agir::action_courante(&m.dossiers.etat).map(|a| a.json()),
    }))
    .into_response()
}

// ---------------------------------------------------------------------------------------------------------------
// Le bureau : fenêtres, activation, sélection, attentes (module « commande + gardes »).

/// Une lecture locale (GET) : pas un navigateur, hôte de boucle locale (contre le « DNS rebinding » : une page
/// rebindée enverrait son propre nom d'hôte).
fn lecture_locale(h: &HeaderMap, port: u16) -> Result<(), String> {
    pas_un_navigateur(h)?;
    let hote = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let permis = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if !permis.iter().any(|p| p == hote) {
        return Err(format!("hôte « {hote} » refusé : seulement 127.0.0.1:{port}"));
    }
    Ok(())
}

fn refuse(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"erreur": m.into()}))).into_response()
}

async fn fenetres(State(e): State<Etat>, h: HeaderMap) -> Response {
    if let Err(m) = lecture_locale(&h, e.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    let display = e.milieu.display.clone();
    match bureau::borne(Duration::from_secs(5), move || bureau::lister(display.as_deref())).await {
        Ok(l) => Json(json!(l)).into_response(),
        Err(m) => refuse(StatusCode::CONFLICT, m),
    }
}

#[derive(serde::Deserialize)]
struct DemandeFenetre {
    /// Sous-chaîne du titre, ou `0x…`.
    motif: String,
    lecteur: String,
    #[serde(default)]
    etat: Option<String>,
    /// `--dans "Titre"` : seule levée de la règle des fenêtres de l'utilisateur (sur sa demande explicite).
    #[serde(default)]
    dans: Option<String>,
    /// Agrandir la fenêtre après l'activation (fenêtres lancées par `ecran lancer`).
    #[serde(default)]
    agrandir: bool,
    /// La fenêtre vient d'être ouverte par `ecran lancer` : la placer sur le bureau du pilote (sauf `prendre --ici`,
    /// et jamais une fenêtre de l'utilisateur).
    #[serde(default)]
    bureau: bool,
}

/// Une ligne du journal des actions, au format de l'ancien outil (`{ts, agent, commande, args, sortie, fenetre}`).
fn journaliser_bureau(e: &Etat, agent: &str, commande: &str, args: Vec<String>, sortie: u8, fenetre: &str) {
    gardes::journaliser(
        &e.milieu.dossiers,
        &json!({
            "ts": gardes::horodatage_local(std::time::SystemTime::now()), "agent": agent, "commande": commande,
            "args": args, "sortie": sortie, "fenetre": fenetre, "par": "ecran-service",
        }),
    );
}

/// `ecran fenetre MOTIF | 0xID` : dans une tâche détachée (un client parti ne coupe pas l'activation au milieu).
async fn fenetre(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = appelant_local(&h, e.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    match tokio::spawn(fenetre_detachee(e, corps)).await {
        Ok(r) => r,
        Err(_) => refuse(StatusCode::CONFLICT, "activation interrompue : effet inconnu, relis `ecran fenetres`"),
    }
}

/// Garde-fous (STOP, réservation du détenteur, cadre, souris), choix de la fenêtre (`bureau::choisir`), règle des
/// fenêtres de l'utilisateur jugée sur la FENÊTRE (modèle : titre, classe, Chrome de l'utilisateur), tour du moteur, garde-fous
/// RELUS après l'attente du tour, activation CONFIRMÉE, fenêtre de travail, journal.
async fn fenetre_detachee(e: Etat, corps: Bytes) -> Response {
    let d: DemandeFenetre = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => return refuse(StatusCode::BAD_REQUEST, erreur_json(&err)),
    };
    let reponse = |code: ecran_commun::Code, message: String, suite: Option<String>, plus: Value| {
        let mut v = json!({"ok": code == ecran_commun::Code::Succes, "code": code.valeur(), "message": message,
                           "suite": suite});
        if let (Some(o), Value::Object(p)) = (v.as_object_mut(), plus) {
            o.extend(p);
        }
        Json(v).into_response()
    };
    if !meme_dossier_que_le_service(&e, d.etat.as_deref()) {
        return reponse(
            ecran_commun::Code::Usage,
            format!(
                "dossier d'état de la commande ≠ celui du service ({}) : rien n'est envoyé",
                e.milieu.dossiers.etat.display()
            ),
            Some("vérifie PILOTE_ETAT et PILOTE_REGARD_PORT".into()),
            json!({}),
        );
    }
    let dossiers = &e.milieu.dossiers;
    let mut garde = gardes::GardesFichiers::nouveau(dossiers.clone());
    garde.partage = Some(e.partage.clone());
    garde.juge = crate::navigateur::registre::Juge::du_milieu(e.milieu);
    let controler_tout = || {
        let etat_pilote = gardes::lire(dossiers);
        gardes::controler(&etat_pilote, &d.lecteur, garde.exiger_cadre)
            .and_then(|_| gardes::exiger_detenteur(&etat_pilote, &d.lecteur))
    };
    if let Err(r) = controler_tout() {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], r.code.valeur(), "");
        return reponse(r.code, r.message, r.suite, json!({}));
    }
    if let Err(r) = souris_immobile(&e).await {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], r.code.valeur(), "");
        return reponse(r.code, r.message, r.suite, json!({}));
    }
    let display = e.milieu.display.clone();
    let liste = match bureau::borne(Duration::from_secs(5), {
        let display = display.clone();
        move || bureau::lister(display.as_deref())
    })
    .await
    {
        Ok(l) => l,
        Err(m) => return reponse(ecran_commun::Code::Usage, m, None, json!({})),
    };
    let pile: Vec<u32> = e.partage.read().await.empilement.clone();
    let (choisie, avertissement) = match bureau::choisir(&liste.fenetres, &pile, &d.motif) {
        Ok((f, a)) => (f.clone(), a),
        Err(m) => {
            journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 2, "");
            return reponse(ecran_commun::Code::Introuvable, m, None, json!({}));
        }
    };
    let mut c = crate::agir::Candidat::vide();
    c.wid = Some(choisie.wid);
    c.fenetre = Some(choisie.titre.clone());
    c.app = Some(choisie.classe.clone());
    let info = garde.info(c.wid).await;
    if let Some(f) = gardes::fenetre_de_l_utilisateur_avec(&c, info.as_ref(), d.dans.as_deref()) {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 1, "");
        return reponse(
            ecran_commun::Code::Usage,
            format!("« {f} » est une fenêtre de l'utilisateur : elle n'est pas activée (règle 4)"),
            Some(format!("`ecran fenetre \"{}\" --dans \"{f}\"` seulement sur sa demande explicite", d.motif)),
            json!({}),
        );
    }
    let wid = choisie.wid;
    // L'utilisateur, avec ou sans `--dans` : sa fenêtre n'est jamais déplacée (ni vers le bureau du pilote, ni vers le
    // bureau courant en dernier recours de l'activation).
    let de_l_utilisateur = gardes::fenetre_de_l_utilisateur_avec(&c, info.as_ref(), None).is_some();
    // Une seule chose à la fois sur l'écran : l'activation attend la fin d'une action en cours (tour du moteur).
    let _tour = match e.moteur.tour_pour(false, Duration::from_secs(10)).await {
        Ok(t) => t,
        Err(refus) => {
            journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 2, "");
            let (m, suite) = match refus {
                crate::agir::TourRefuse::GesteEnCours(a) => (
                    format!("{} : rien n'est activé", a.refus_second_geste("fenetre")),
                    "attends sa fin (`ecran journal`), puis relis l'écran",
                ),
                crate::agir::TourRefuse::Echeance => {
                    ("une autre action est en cours : rien n'est activé".to_string(), "réessaie dans un instant")
                }
            };
            return reponse(ecran_commun::Code::Introuvable, m, Some(suite.into()), json!({}));
        }
    };
    let _en_cours = crate::agir::ActionEnCours::decrite(crate::agir::ActionDecrite::nouvelle(
        &d.lecteur,
        "fenetre",
        &d.motif,
        false,
        &dossiers.etat,
    ));
    // L'attente du tour a pu durer (jusqu'à 10 s) : STOP, réservation et souris RELUS avant d'activer.
    if let Err(r) = controler_tout() {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], r.code.valeur(), "");
        return reponse(r.code, r.message, r.suite, json!({}));
    }
    if let Err(r) = souris_immobile(&e).await {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], r.code.valeur(), "");
        return reponse(r.code, r.message, r.suite, json!({}));
    }
    // Le bureau du pilote : la fenêtre que `lancer` vient d'ouvrir y est placée, puis la vue suit.
    let mut accueil = Value::Null;
    if d.bureau && !de_l_utilisateur && crate::poste::bureau::mode(dossiers) == crate::poste::bureau::Mode::Pilote {
        let (dd, disp, agent) = (dossiers.clone(), display.clone(), d.lecteur.clone());
        accueil = match bureau::borne(Duration::from_secs(4), move || {
            crate::poste::bureau::accueillir(&dd, disp.as_deref(), wid, &agent)
        })
        .await
        {
            Ok(c) => json!(c),
            Err(m) => json!({"erreur": m}),
        };
    }
    let act = match bureau::borne(Duration::from_secs(6), {
        let display = display.clone();
        move || bureau::activer(display.as_deref(), wid, !de_l_utilisateur)
    })
    .await
    {
        Ok(a) => a,
        Err(m) => {
            journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 2, "");
            return reponse(
                ecran_commun::Code::Introuvable,
                format!("activation de « {} » ({}) : {m} — effet inconnu", choisie.titre, choisie.id),
                Some("`ecran fenetres` pour relire la fenêtre active".into()),
                json!({}),
            );
        }
    };
    let base = json!({"wid": choisie.wid, "id": choisie.id, "titre": choisie.titre, "avertissement": avertissement,
                      "titre_actif": act.titre_actif, "active": bureau::id_wmctrl(act.active), "essais": act.essais});
    if !act.ok {
        journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 2, &act.titre_actif);
        let actif = if act.titre_actif.is_empty() { "aucune".to_string() } else { act.titre_actif.clone() };
        return reponse(
            ecran_commun::Code::Introuvable,
            format!("focus NON obtenu pour « {} » ({}) — fenêtre active : « {actif} »", choisie.titre, choisie.id),
            Some("clique dans la fenêtre (zone neutre) puis vérifie `ecran etat`".into()),
            base,
        );
    }
    gardes::noter_fenetre_travail(dossiers, choisie.wid, &choisie.titre, "fenetre");
    let mut agrandie = Value::Null;
    if d.agrandir {
        agrandie = json!(bureau::borne(Duration::from_secs(3), move || bureau::agrandir(display.as_deref(), wid))
            .await
            .unwrap_or(false));
    }
    journaliser_bureau(&e, &d.lecteur, "fenetre", vec![d.motif.clone()], 0, &act.titre_actif);
    let mut plus = base;
    plus["agrandie"] = agrandie;
    plus["bureau"] = accueil;
    reponse(ecran_commun::Code::Succes, String::new(), None, plus)
}

#[derive(serde::Deserialize)]
struct DemandeBureau {
    lecteur: String,
    #[serde(default)]
    etat: Option<String>,
}

/// `ecran prendre --bureau` : passer tout de suite sur le bureau du pilote. Tâche détachée, comme `/fenetre`.
async fn bureau_pilote(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = appelant_local(&h, e.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    match tokio::spawn(bureau_detache(e, corps)).await {
        Ok(r) => r,
        Err(_) => refuse(StatusCode::CONFLICT, "changement de bureau interrompu : effet inconnu, relis `ecran etat`"),
    }
}

/// Mêmes garde-fous qu'une action (dossier d'état, STOP, réservation du détenteur, cadre, souris, tour du moteur,
/// le tout RELU après l'attente du tour) : sous STOP on ne change plus de bureau.
async fn bureau_detache(e: Etat, corps: Bytes) -> Response {
    let d: DemandeBureau = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => return refuse(StatusCode::BAD_REQUEST, erreur_json(&err)),
    };
    let reponse = |code: ecran_commun::Code, message: String, plus: Value| {
        let mut v = json!({"ok": code == ecran_commun::Code::Succes, "code": code.valeur(), "message": message});
        if let (Some(o), Value::Object(p)) = (v.as_object_mut(), plus) {
            o.extend(p);
        }
        Json(v).into_response()
    };
    if !meme_dossier_que_le_service(&e, d.etat.as_deref()) {
        return reponse(
            ecran_commun::Code::Usage,
            format!(
                "dossier d'état de la commande ≠ celui du service ({}) : rien n'est fait",
                e.milieu.dossiers.etat.display()
            ),
            json!({}),
        );
    }
    let dossiers = &e.milieu.dossiers;
    let garde = gardes::GardesFichiers::nouveau(dossiers.clone());
    let controler_tout = || {
        let etat_pilote = gardes::lire(dossiers);
        gardes::controler(&etat_pilote, &d.lecteur, garde.exiger_cadre)
            .and_then(|_| gardes::exiger_detenteur(&etat_pilote, &d.lecteur))
    };
    let refus = |r: Refus| {
        journaliser_bureau(&e, &d.lecteur, "bureau", vec![], r.code.valeur(), "");
        reponse(r.code, r.message, json!({"suite": r.suite}))
    };
    if let Err(r) = controler_tout() {
        return refus(r);
    }
    if crate::poste::bureau::mode(dossiers) == crate::poste::bureau::Mode::Ici {
        return reponse(
            ecran_commun::Code::Usage,
            "réservation prise avec --ici : le pilote reste sur le bureau courant".into(),
            json!({}),
        );
    }
    if let Err(r) = souris_immobile(&e).await {
        return refus(r);
    }
    let Ok(_tour) = e.moteur.tour_pour(false, Duration::from_secs(10)).await else {
        return reponse(
            ecran_commun::Code::Introuvable,
            "une autre action est en cours : le bureau n'a pas changé".into(),
            json!({}),
        );
    };
    if let Err(r) = controler_tout() {
        return refus(r);
    }
    let (dd, disp, agent) = (dossiers.clone(), e.milieu.display.clone(), d.lecteur.clone());
    match bureau::borne(Duration::from_secs(4), move || {
        crate::poste::bureau::aller(&dd, disp.as_deref(), &agent)
    })
    .await
    {
        Ok(c) => {
            journaliser_bureau(&e, &d.lecteur, "bureau", vec![format!("{}", c.pilote)], 0, "");
            reponse(ecran_commun::Code::Succes, String::new(), json!(c))
        }
        Err(m) => {
            journaliser_bureau(&e, &d.lecteur, "bureau", vec![], 2, "");
            reponse(ecran_commun::Code::Introuvable, m, json!({}))
        }
    }
}

/// `GET /zones` : les trois zones de l'écran à l'instant ; `?zone=barre|dock` : les éléments de cette zone, relus
/// (`&texte=1` : la page de `ecran regard --zone …`). Lecture seule, permise sous STOP et sans réservation.
async fn zones(State(e): State<Etat>, Query(q): Query<HashMap<String, String>>) -> Response {
    let visee = match q.get("zone").map(|z| (z, ecran_commun::ZoneEcran::depuis_mot(z))) {
        None => None,
        Some((_, Some(v))) => Some(v),
        Some((z, None)) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("zone inconnue « {} » : barre ou dock", z.chars().take(20).collect::<String>()),
            )
        }
    };
    let echeance = tokio::time::Instant::now() + Duration::from_secs(4);
    if visee.is_some() {
        crate::poste::zones::rafraichir_shell(&e.partage, echeance).await;
    }
    let z = match crate::agir::physique::zones(e.milieu, &e.partage, echeance).await {
        Ok(z) => z,
        Err(m) => return refuse(StatusCode::CONFLICT, m),
    };
    let b = e.partage.read().await;
    match visee {
        Some(v) if q.contains_key("texte") => texte(crate::poste::zones::page(&b, &z, v)),
        _ => Json(crate::poste::zones::json(&b, &z, visee)).into_response(),
    }
}

async fn selection(State(e): State<Etat>, h: HeaderMap) -> Response {
    if let Err(m) = lecture_locale(&h, e.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    let display = e.milieu.display.clone();
    match bureau::borne(Duration::from_secs(4), move || {
        bureau::selection_primaire(display.as_deref(), Duration::from_secs(2))
    })
    .await
    {
        Ok(t) => Json(json!({"texte": t, "longueur": t.as_ref().map(|s| s.chars().count())})).into_response(),
        Err(m) => refuse(StatusCode::CONFLICT, m),
    }
}

#[derive(serde::Deserialize)]
struct DemandeAttendre {
    #[serde(default)]
    texte: Option<String>,
    #[serde(default)]
    disparu: bool,
    /// `--stable S` : les fenêtres visées n'ont plus changé depuis S secondes.
    #[serde(default)]
    stable_s: Option<f64>,
    #[serde(default)]
    max_s: Option<f64>,
    #[serde(default)]
    fenetre: Option<String>,
    #[serde(default)]
    lecteur: String,
}

/// `ecran attendre --texte|--disparu|--stable`, `ecran regard --attendre|--disparu` : suivi par le flux de deltas
/// (`verifier.rs`). Lecture : permise sous STOP, sans réservation ; le détenteur reste « actif » pendant l'attente.
async fn attendre(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = appelant_local(&h, e.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    let d: DemandeAttendre = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => return refuse(StatusCode::BAD_REQUEST, erreur_json(&err)),
    };
    let max = d.max_s.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(60.0).min(3600.0);
    let echeance = tokio::time::Instant::now() + Duration::from_secs_f64(max);
    let fenetre = d.fenetre.clone().filter(|f| !f.trim().is_empty());
    let dossiers = e.milieu.dossiers.clone();
    let lecteur = d.lecteur.clone();
    let mut dernier = std::time::Instant::now();
    let mut pendant = move || {
        if dernier.elapsed() >= Duration::from_secs(10) {
            dernier = std::time::Instant::now();
            gardes::rafraichir_actif(&dossiers, &lecteur);
        }
    };
    if let Some(s) = d.stable_s {
        if !(s.is_finite() && s > 0.0) {
            return refuse(StatusCode::BAD_REQUEST, "stable_s invalide");
        }
        let debut = std::time::Instant::now();
        let (ok, revision, deltas) = verifier::attendre_calme(
            &e.partage,
            &e.diffusion,
            Duration::from_secs_f64(s),
            fenetre.as_deref(),
            echeance,
            &mut pendant,
        )
        .await;
        return Json(json!({"ok": ok, "stable_s": s, "revision": revision, "deltas": deltas,
                           "duree_ms": debut.elapsed().as_millis() as u64}))
        .into_response();
    }
    let Some(motif) = d.texte.clone().filter(|t| !t.trim().is_empty()) else {
        return refuse(StatusCode::BAD_REQUEST, "texte ou stable_s requis");
    };
    let a = verifier::attendre_texte(
        &e.partage,
        &e.diffusion,
        &motif,
        d.disparu,
        fenetre.as_deref(),
        echeance,
        &mut pendant,
    )
    .await;
    Json(verifier::attendu_json(&a, &motif, d.disparu)).into_response()
}

/// `GET /poste` : le cadre et la vigie tels que le fil du poste les tient (`poste.json`), et le pointeur relu À
/// L'INSTANT sur le serveur X (`ecran reprendre` exige une souris immobile, `ecran etat` l'affiche). Lecture seule.
async fn poste(State(e): State<Etat>) -> Response {
    let display = e.milieu.display.clone();
    let pointeur = bureau::borne(Duration::from_secs(2), move || bureau::pointeur(display.as_deref()))
        .await
        .ok();
    let mut v = crate::poste::instantane();
    if !v.is_object() {
        v = json!({});
    }
    v["pointeur"] = json!(pointeur.map(|(x, y)| [x, y]));
    Json(v).into_response()
}

/// Toutes les routes, lectures et SSE comprises : pas un navigateur (`Origin`, `Sec-Fetch-*`), hôte de boucle
/// locale (contre le « DNS rebinding » : une page rebindée vers 127.0.0.1 enverrait son propre nom d'hôte et lirait
/// `/regard?tout=1` en même origine ; un `fetch` POST sans CORS déclencherait `/oeil`). Les routes d'action exigent
/// en plus un corps JSON (`appelant_local`).
async fn garde_locale(
    State(port): State<u16>,
    req: axum::extract::Request,
    suite: axum::middleware::Next,
) -> Response {
    if let Err(m) = lecture_locale(req.headers(), port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    suite.run(req).await
}

/// `/oeil` : une capture et un passage par Qwen ne se déclenchent que d'un programme local (corps JSON exigé).
async fn oeil_local(
    etat: State<Etat>,
    h: HeaderMap,
    q: Query<HashMap<String, String>>,
) -> Response {
    if let Err(m) = appelant_local(&h, etat.milieu.port) {
        return refuse(StatusCode::FORBIDDEN, m);
    }
    oeil(etat, q).await
}

pub async fn servir(etat: Etat, port: u16) -> std::io::Result<()> {
    // Le port de compatibilité de l'ancienne veille (8792 sur le poste) : ses routes, la carte, l'annonce.
    crate::veille::pont::lancer_compat(app_compat_veille(etat.clone()));
    let app = Router::new()
        .route("/regard", get(regard_page))
        .route("/regard.json", get(regard_json))
        .route("/carte", get(carte))
        .route("/carte/cible", get(cible))
        .route("/carte/flux", get(flux))
        .route("/annonce", post(annonce))
        .route("/texte", get(texte_elem))
        .route("/oeil", post(oeil_local))
        .route("/applis", get(applis))
        .route("/sante", get(sante))
        .route("/agir", post(agir))
        .route("/trouver", post(trouver))
        .route("/journal", get(journal))
        .route("/fenetres", get(fenetres))
        .route("/fenetre", post(fenetre))
        .route("/selection", get(selection))
        .route("/attendre", post(attendre))
        .route("/poste", get(poste))
        .route("/zones", get(zones))
        .route("/bureau", post(bureau_pilote))
        .route("/navigateur", post(crate::navigateur::verbes::route))
        // Module image : voir, texte, chercher, lire, decrire, captcha, diff, attendre sur des pixels (`/image/…`).
        .merge(crate::image::routes())
        // Finitions : le presse-papiers (lecture ouverte ; charger et vider exigent le jeton).
        .route(
            "/presse-papiers",
            get(crate::finitions::presse::route_lire).post(crate::finitions::presse::route_ecrire),
        )
        // Finitions : `fenetre --deplacer DX DY` (exige le jeton, comme tout ce qui agit).
        .route("/deplacer", post(crate::finitions::deplacer::route))
        .with_state(etat)
        // La veille (`/veille/etat`, `/veille/evenements`, `/veille/flux`, `/veille/texte`, `/veille/oeil`).
        .merge(crate::veille::pont::routes())
        // Décision 2 du 12/11 : toute route qui agit exige le jeton du service (`finitions::jeton`), après le
        // contrôle de l'appelant local (la couche ajoutée en dernier passe en premier). Les POST des modules
        // poste (`/bureau`), navigateur, image (`/image/…` : capture d'écran, captcha envoyé à l'utilisateur) et veille
        // (`/veille/oeil`) l'exigent aussi : la commande le présente sur tout POST.
        .layer(axum::middleware::from_fn(crate::finitions::jeton::garde))
        .layer(axum::middleware::from_fn_with_state(port, garde_locale));
    let ecoute = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    axum::serve(ecoute, app).await
}

/// L'application servie sur le port de compatibilité de la veille (`ECRAN_PORT_VEILLE`, 8792 sur le poste) : les
/// routes de l'ancien pont de `veille.py` sous leurs anciens noms (`veille/pont.rs`), la carte et `POST /annonce`
/// de ce pont-ci (le TPE simulé ne connaît que ce port), derrière les MÊMES contrôles d'en-têtes (`garde_locale`).
/// Aucune route qui agit : ni `/agir`, ni `/fenetre`.
fn app_compat_veille(etat: Etat) -> Router {
    let port = crate::veille::pont::port_compat().unwrap_or(0);
    Router::new()
        .route("/carte", get(carte))
        .route("/carte/cible", get(cible))
        .route("/carte/flux", get(flux))
        .route("/annonce", post(annonce))
        .with_state(etat)
        .merge(crate::veille::pont::routes_compat())
        .layer(axum::middleware::from_fn_with_state(port, garde_locale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// Relecture du 11/11 : `/regard`, `/carte`, `/sante`, `/carte/flux`… ne contrôlaient ni l'hôte ni l'origine ;
    /// une page rebindée vers 127.0.0.1 les lisait. La couche `garde_locale` applique ce contrôle à TOUTES les routes.
    #[test]
    fn lecture_locale_refuse_rebinding_et_navigateur() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8793"));
        assert!(lecture_locale(&h, 8793).is_ok(), "la commande, curl, urllib");
        h.insert(header::HOST, HeaderValue::from_static("site-piege.example:8793"));
        assert!(lecture_locale(&h, 8793).is_err(), "nom rebindé vers 127.0.0.1");
        h.insert(header::HOST, HeaderValue::from_static("localhost:8793"));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://site-piege.example"));
        assert!(lecture_locale(&h, 8793).is_err(), "appel d'une page web");
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8793"));
        h.insert("sec-fetch-mode", HeaderValue::from_static("no-cors"));
        assert!(lecture_locale(&h, 8793).is_err(), "fetch no-cors (POST /oeil)");
    }
}
