//! Le service (SOCLE) : état partagé, pont HTTP local, routes. Les modules font le travail ; ce fichier ne fait que
//! les relier. Toutes les routes sauf `/sante` exigent le jeton (`X-Ecran-Jeton`) et refusent une requête qui porte
//! un en-tête `Origin` (une page web ne pilote jamais le poste).
//!
//! | Route | Corps / paramètres | Réponse |
//! |---|---|---|
//! | `GET /sante` | — | JSON `{ok, plateforme, version, pid, port, pret}` |
//! | `GET /regard` | `lecteur, fenetre, element, tout, lignes, sans_memoire` | texte (la page) |
//! | `GET /regard.json` | `fenetre` | JSON `Carte` |
//! | `GET /fenetres` | — | texte |
//! | `GET /champs` | `fenetre, tout, json` | texte, ou JSON `Carte` |
//! | `GET /texte` | `id` (eN), `max` | texte (404 si inconnu, 403 si secret) |
//! | `POST /agir` | `Requete` (ecran-commun) | JSON `Enveloppe` |
//! | `POST /attendre` | `{lecteur, texte, disparu, fenetre, max_s}` | JSON `Enveloppe` |
//! | `POST /fenetre` | `{lecteur, motif, dans}` | JSON `Reponse` |
//! | `POST /lancer` | `{lecteur, programme, args}` | JSON `Reponse` |
//! | `POST /prendre` `/rendre` `/stop` `/reprendre` | `{lecteur, forcer, raison}` | JSON `Reponse` |
//! | `GET /etat` | — | texte |
//! | `GET /journal` | `n` | texte |
//! | `POST /image/voir` | `{zone, fenetre_active, ocr}` | JSON `{png, origine, lignes}` |
//! | `POST /image/texte` | `{zone, fenetre_active}` | JSON `{origine, lignes}` |
//! | `POST /image/chercher` | `{motifs, zone, fenetre_active}` | JSON `{origine, resultats: {motif: [LigneLue]}}` |
//! | `GET /presse-papiers` / `POST /presse-papiers` | `{texte}` ou `{vider: true}` | texte / JSON `Reponse` |

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ecran_commun::enveloppe::Code;
use ecran_commun::requete::Requete;
use serde::{Deserialize, Serialize};

use crate::modele::{normaliser, Boite, Carte, Fenetre, Hwnd, Memoire, Registre};
use crate::poste::Poste;
use crate::uia::Uia;
use crate::{actions, entrees, etat, image, regard};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// L'état partagé du service.
pub struct Etat {
    pub uia: Uia,
    pub poste: Arc<Poste>,
    pub registre: Mutex<Registre>,
    pub memoires: Mutex<HashMap<String, Memoire>>,
    /// Pids des fenêtres lancées par un agent (`ecran lancer`) : à lui.
    pub lances: Mutex<Vec<u32>>,
    /// Fenêtres nées d'un lancement dans un processus partagé : à l'agent, elles seules.
    pub fenetres_agent: Mutex<Vec<Hwnd>>,
    /// Clés UIA des champs remplis avec `--secret` : jamais leur valeur, même si l'appli ne les déclare pas.
    pub secrets: Mutex<HashSet<String>>,
    pub jeton: String,
    pub dossier: PathBuf,
    pub port: u16,
    rev: AtomicU64,
}

pub type Partage = Arc<Etat>;

/// Réponse simple d'une commande de poste ou de fenêtre.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reponse {
    pub code: u8,
    pub message: String,
}

impl Reponse {
    pub fn de(r: Result<String, (Code, String)>) -> Reponse {
        match r {
            Ok(m) => Reponse { code: 0, message: m },
            Err((c, m)) => Reponse { code: c.valeur(), message: m },
        }
    }
}

impl Etat {
    /// Le pid est-il à un agent ?
    pub fn est_a_agent(&self, pid: u32) -> bool {
        self.lances.lock().map(|l| l.contains(&pid)).unwrap_or(false)
    }

    /// Retient un pid comme « à l'agent » (appelé par `actions::lancer` pour chaque fenêtre NÉE du lancement :
    /// sous Windows 11, `notepad.exe` rend la main à un autre processus, le pid lancé ne suffit pas).
    pub fn retenir_lance(&self, pid: u32) {
        if let Ok(mut l) = self.lances.lock() {
            if !l.contains(&pid) {
                l.push(pid);
            }
        }
    }

    /// Retient UNE fenêtre comme « à l'agent » (née d'un lancement dans un processus partagé).
    pub fn retenir_fenetre(&self, hwnd: Hwnd) {
        if let Ok(mut l) = self.fenetres_agent.lock() {
            if !l.contains(&hwnd) {
                l.push(hwnd);
            }
        }
    }

    /// Marque un champ comme secret pour toute la vie du service.
    pub fn marquer_secret(&self, cle: &str) {
        if let Ok(mut s) = self.secrets.lock() {
            s.insert(cle.to_string());
        }
    }

    /// Les fenêtres, `a_agent` posé (par pid lancé, ou par fenêtre retenue).
    pub async fn fenetres(&self) -> Result<Vec<Fenetre>, String> {
        let mut f = self.uia.fenetres().await?;
        let retenues = self.fenetres_agent.lock().map(|l| l.clone()).unwrap_or_default();
        for w in f.iter_mut() {
            w.a_agent = self.est_a_agent(w.pid) || retenues.contains(&w.hwnd);
        }
        Ok(f)
    }

    /// La fenêtre désignée : `0xHWND` > titre exact > titre qui contient (normalisé) > processus ; sans motif,
    /// l'active, sinon la plus en avant non réduite.
    pub fn choisir<'a>(fenetres: &'a [Fenetre], motif: Option<&str>) -> Option<&'a Fenetre> {
        match motif.map(str::trim).filter(|m| !m.is_empty()) {
            // La barre des tâches est toujours au premier plan : jamais choisie par défaut (seulement nommée).
            None => fenetres.iter().find(|f| f.active).or_else(|| {
                fenetres.iter().find(|f| !f.reduite && !matches!(f.classe.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"))
            }),
            Some(m) => {
                if let Some(h) = m.strip_prefix("0x").and_then(|h| isize::from_str_radix(h, 16).ok()) {
                    return fenetres.iter().find(|f| f.hwnd == h);
                }
                let n = normaliser(m);
                fenetres
                    .iter()
                    .find(|f| normaliser(&f.titre) == n)
                    .or_else(|| fenetres.iter().find(|f| normaliser(&f.titre).contains(&n)))
                    .or_else(|| fenetres.iter().find(|f| normaliser(&f.processus).trim_end_matches(".exe") == n))
            }
        }
    }

    /// Lit l'écran : toutes les fenêtres et l'arbre de la fenêtre désignée, références `eN` posées.
    pub async fn carte(&self, motif: Option<&str>, max_noeuds: usize) -> Result<Carte, String> {
        let t0 = std::time::Instant::now();
        let fenetres = self.fenetres().await?;
        let active = fenetres.iter().find(|f| f.active).map(|f| f.hwnd);
        let cible = match Self::choisir(&fenetres, motif) {
            Some(f) => Some(f.hwnd),
            None if motif.is_some() => return Err(format!("aucune fenêtre ne correspond à « {} »", motif.unwrap_or(""))),
            None => None,
        };
        let (mut noeuds, tronque) = match cible {
            Some(h) => self.uia.arbre(h, max_noeuds, 4000).await?,
            None => (vec![], false),
        };
        if let Ok(mut r) = self.registre.lock() {
            r.attribuer(&mut noeuds);
        }
        if let Ok(secrets) = self.secrets.lock() {
            for n in noeuds.iter_mut().filter(|n| secrets.contains(&n.cle)) {
                n.valeur = None;
                if !n.est_secret() {
                    n.etats.push("secret".into());
                }
            }
        }
        Ok(Carte {
            rev: self.rev.fetch_add(1, Ordering::Relaxed) + 1,
            ts: etat::maintenant(),
            fenetres,
            active,
            cible,
            noeuds,
            tronque,
            duree_ms: t0.elapsed().as_millis() as u64,
        })
    }

    /// La clé UIA et la fenêtre d'un `eN`.
    pub fn cle_de(&self, id: &str) -> Option<(String, Hwnd)> {
        self.registre.lock().ok()?.cle_de(id)
    }

}

// ---------------------------------------------------------------------------------------------------------------
// Démarrage

/// `ecran service [--port N]`.
pub fn principal(args: &[String]) -> i32 {
    let mut port = etat::port();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                port = match args[i + 1].parse() {
                    Ok(p) => p,
                    Err(_) => {
                        eprintln!("✗ --port : nombre attendu");
                        return 1;
                    }
                };
                i += 1;
            }
            // Lancé à l'ouverture de session (clé Run) : lâche la console, aucune fenêtre ne reste ouverte.
            // SAFETY : FreeConsole n'a pas de précondition ; au pire elle échoue (pas de console) et on l'ignore.
            "--detache" => unsafe {
                let _ = windows::Win32::System::Console::FreeConsole();
            },
            a => {
                eprintln!("✗ option inconnue pour « service » : {a}");
                return 1;
            }
        }
        i += 1;
    }
    if let Err(e) = session_interactive() {
        eprintln!("✗ {e}");
        return 1;
    }
    // SAFETY : appel sans pointeur, fait une seule fois au démarrage avant toute fenêtre ; un échec est sans danger.
    unsafe {
        // Pixels physiques partout (UIA, SendInput, captures) : sinon tout est faux sur un écran à 125 % / 150 %.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let dossier = etat::dossier();
    let jeton = match etat::jeton_ou_creer() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("✗ {e}");
            return 1;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("✗ tokio : {e}");
            return 1;
        }
    };
    rt.block_on(async move {
        let ecoute = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("✗ 127.0.0.1:{port} indisponible ({e}) : un service tourne déjà ?");
                return 1;
            }
        };
        let poste = match Poste::demarrer(dossier.clone()) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("✗ poste : {e}");
                return 1;
            }
        };
        let uia = match Uia::demarrer() {
            Ok(u) => u,
            Err(e) => {
                eprintln!("✗ UI Automation : {e}");
                return 1;
            }
        };
        let etat = Arc::new(Etat {
            uia,
            poste,
            registre: Mutex::new(Registre::default()),
            memoires: Mutex::new(HashMap::new()),
            lances: Mutex::new(vec![]),
            fenetres_agent: Mutex::new(vec![]),
            secrets: Mutex::new(HashSet::new()),
            jeton,
            dossier: dossier.clone(),
            port,
            rev: AtomicU64::new(0),
        });
        let _ = std::fs::write(
            dossier.join("service.json"),
            serde_json::json!({"pid": std::process::id(), "port": port, "depuis": etat::maintenant(), "version": VERSION})
                .to_string(),
        );
        eprintln!("ecran (Windows) {VERSION} : service à l'écoute sur 127.0.0.1:{port}, état dans {}", dossier.display());
        let app = routes(etat.clone());
        match axum::serve(ecoute, app).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("✗ serveur : {e}");
                1
            }
        }
    })
}

/// Le service doit tourner dans une session qui a un bureau (pas la session 0 des services ni d'une session SSH).
fn session_interactive() -> Result<(), String> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut s = 0u32;
    // SAFETY : `s` est une variable locale valide pendant l'appel, seul pointeur passé.
    unsafe {
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut s).is_ok() && s == 0 {
            return Err("session 0 (service Windows ou SSH) : pas de bureau. Lance `ecran service` dans la session \
                        ouverte de l'utilisateur (`ecran installer` l'inscrit à l'ouverture de session)."
                .into());
        }
    }
    Ok(())
}

pub fn routes(etat: Partage) -> Router {
    Router::new()
        .route("/sante", get(sante))
        .route("/regard", get(regard_page))
        .route("/regard.json", get(regard_json))
        .route("/fenetres", get(fenetres))
        .route("/champs", get(champs))
        .route("/texte", get(texte))
        .route("/agir", post(agir))
        .route("/attendre", post(attendre))
        .route("/fenetre", post(fenetre))
        .route("/lancer", post(lancer))
        .route("/prendre", post(prendre))
        .route("/rendre", post(rendre))
        .route("/stop", post(stop))
        .route("/reprendre", post(reprendre))
        .route("/etat", get(etat_texte))
        .route("/journal", get(journal))
        .route("/image/voir", post(image_voir))
        .route("/image/texte", post(image_texte))
        .route("/image/chercher", post(image_chercher))
        .route("/presse-papiers", get(presse_lire).post(presse_ecrire))
        .layer(middleware::from_fn_with_state(etat.clone(), garde_jeton))
        .with_state(etat)
}

async fn garde_jeton(State(e): State<Partage>, req: Request, next: Next) -> Response {
    if req.uri().path() == "/sante" {
        return next.run(req).await;
    }
    if req.headers().contains_key(header::ORIGIN) {
        return (StatusCode::FORBIDDEN, "refusé : requête venue d'une page web\n").into_response();
    }
    let ok = req
        .headers()
        .get(etat::ENTETE_JETON)
        .and_then(|v| v.to_str().ok())
        .map(|v| etat::jeton_egal(v.trim(), &e.jeton))
        .unwrap_or(false);
    if !ok {
        return (StatusCode::UNAUTHORIZED, "jeton absent ou faux (en-tête X-Ecran-Jeton)\n").into_response();
    }
    next.run(req).await
}

fn texte_brut(s: String) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], s).into_response()
}

fn erreur(code: StatusCode, s: impl Into<String>) -> Response {
    let mut m: String = s.into();
    if !m.ends_with('\n') {
        m.push('\n');
    }
    (code, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], m).into_response()
}

// ---------------------------------------------------------------------------------------------------------------
// Lecture

async fn sante(State(e): State<Partage>) -> Response {
    Json(serde_json::json!({
        "ok": true, "plateforme": "windows", "version": VERSION, "pid": std::process::id(), "port": e.port,
        "pret": e.poste.pret(),
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct ParamsRegard {
    #[serde(default)]
    lecteur: Option<String>,
    #[serde(default)]
    fenetre: Option<String>,
    #[serde(default)]
    element: Option<String>,
    #[serde(default)]
    tout: Option<String>,
    #[serde(default)]
    lignes: Option<usize>,
    #[serde(default)]
    sans_memoire: Option<String>,
    #[serde(default)]
    json: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    max: Option<usize>,
    #[serde(default)]
    n: Option<usize>,
}

fn vrai(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("1") | Some("true") | Some("oui") | Some(""))
}

async fn regard_page(State(e): State<Partage>, Query(p): Query<ParamsRegard>) -> Response {
    let tout = vrai(&p.tout);
    let carte = match e.carte(p.fenetre.as_deref(), if tout { 8000 } else { 2500 }).await {
        Ok(c) => c,
        Err(m) => return erreur(StatusCode::NOT_FOUND, m),
    };
    let lecteur = p.lecteur.clone().unwrap_or_else(|| "inconnu".into());
    let sans_memoire = vrai(&p.sans_memoire);
    let delta = if sans_memoire {
        None
    } else {
        e.memoires.lock().ok().map(|mut m| m.entry(lecteur.clone()).or_default().comparer(carte.cible, &carte.noeuds))
    };
    let o = regard::OptionsRegard {
        lecteur,
        fenetre: p.fenetre.clone(),
        element: p.element.clone(),
        tout,
        lignes: p.lignes.unwrap_or(150),
        sans_memoire,
    };
    texte_brut(regard::rendre_page(&carte, delta.as_ref(), &o))
}

async fn regard_json(State(e): State<Partage>, Query(p): Query<ParamsRegard>) -> Response {
    match e.carte(p.fenetre.as_deref(), if vrai(&p.tout) { 8000 } else { 2500 }).await {
        Ok(c) => Json(c).into_response(),
        Err(m) => erreur(StatusCode::NOT_FOUND, m),
    }
}

async fn fenetres(State(e): State<Partage>) -> Response {
    match e.fenetres().await {
        Ok(f) => texte_brut(regard::rendre_fenetres(&f)),
        Err(m) => erreur(StatusCode::SERVICE_UNAVAILABLE, m),
    }
}

async fn champs(State(e): State<Partage>, Query(p): Query<ParamsRegard>) -> Response {
    match e.carte(p.fenetre.as_deref(), 8000).await {
        Ok(c) if vrai(&p.json) => Json(c).into_response(),
        Ok(c) => texte_brut(regard::rendre_champs(&c, vrai(&p.tout))),
        Err(m) => erreur(StatusCode::NOT_FOUND, m),
    }
}

async fn texte(State(e): State<Partage>, Query(p): Query<ParamsRegard>) -> Response {
    let id = p.id.unwrap_or_default();
    let Some((cle, _)) = e.cle_de(&id) else {
        return erreur(StatusCode::NOT_FOUND, format!("{id} inconnu : relis l'écran (`ecran regard`)"));
    };
    let marque = e.secrets.lock().map(|s| s.contains(&cle)).unwrap_or(true);
    match e.uia.relire(&cle).await {
        _ if marque => return erreur(StatusCode::FORBIDDEN, format!("{id} est un secret : jamais lu")),
        Ok(Some(n)) if n.est_secret() => return erreur(StatusCode::FORBIDDEN, format!("{id} est un secret : jamais lu")),
        Ok(None) => return erreur(StatusCode::NOT_FOUND, format!("{id} a disparu : relis l'écran")),
        _ => {}
    }
    match e.uia.texte(&cle, p.max.unwrap_or(200_000)).await {
        Ok(t) => texte_brut(t),
        Err(m) => erreur(StatusCode::NOT_FOUND, m),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Actions

async fn agir(State(e): State<Partage>, Json(req): Json<Requete>) -> Response {
    Json(actions::agir(&e, req).await).into_response()
}

#[derive(Deserialize, Default)]
struct CorpsAttendre {
    #[serde(default)]
    lecteur: String,
    texte: String,
    #[serde(default)]
    disparu: bool,
    #[serde(default)]
    fenetre: Option<String>,
    #[serde(default)]
    max_s: Option<f64>,
}

async fn attendre(State(e): State<Partage>, Json(c): Json<CorpsAttendre>) -> Response {
    let max = c.max_s.unwrap_or(10.0).clamp(0.1, 600.0);
    Json(actions::attendre(&e, &c.lecteur, &c.texte, c.disparu, c.fenetre.as_deref(), max).await).into_response()
}

#[derive(Deserialize, Default)]
struct CorpsFenetre {
    #[serde(default)]
    lecteur: String,
    motif: String,
    #[serde(default)]
    dans: Option<String>,
}

async fn fenetre(State(e): State<Partage>, Json(c): Json<CorpsFenetre>) -> Response {
    Json(Reponse::de(actions::fenetre(&e, &c.lecteur, &c.motif, c.dans.as_deref()).await)).into_response()
}

#[derive(Deserialize, Default)]
struct CorpsLancer {
    #[serde(default)]
    lecteur: String,
    programme: String,
    #[serde(default)]
    args: Vec<String>,
}

async fn lancer(State(e): State<Partage>, Json(c): Json<CorpsLancer>) -> Response {
    Json(Reponse::de(actions::lancer(&e, &c.lecteur, &c.programme, &c.args).await)).into_response()
}

#[derive(Deserialize, Default)]
struct CorpsPoste {
    #[serde(default)]
    lecteur: String,
    #[serde(default)]
    forcer: bool,
    #[serde(default)]
    raison: String,
}

async fn prendre(State(e): State<Partage>, Json(c): Json<CorpsPoste>) -> Response {
    let p = e.poste.clone();
    let r = tokio::task::spawn_blocking(move || p.prendre(&c.lecteur)).await;
    Json(Reponse::de(r.unwrap_or_else(|x| Err((Code::Usage, format!("prendre : {x}")))))).into_response()
}

async fn rendre(State(e): State<Partage>, Json(c): Json<CorpsPoste>) -> Response {
    // Peut attendre le retrait du cadre (1 s) : hors des fils de tokio.
    let p = e.poste.clone();
    let r = tokio::task::spawn_blocking(move || p.rendre(&c.lecteur)).await;
    Json(Reponse::de(r.unwrap_or_else(|x| Err((Code::Usage, format!("rendre : {x}")))))).into_response()
}

async fn stop(State(e): State<Partage>, Json(c): Json<CorpsPoste>) -> Response {
    let p = e.poste.clone();
    let r = tokio::task::spawn_blocking(move || p.stop(&c.lecteur, c.forcer)).await;
    Json(Reponse::de(r.unwrap_or_else(|x| Err((Code::Usage, format!("stop : {x}")))))).into_response()
}

async fn reprendre(State(e): State<Partage>, Json(c): Json<CorpsPoste>) -> Response {
    let p = e.poste.clone();
    let r = tokio::task::spawn_blocking(move || p.reprendre(&c.lecteur, &c.raison)).await;
    Json(Reponse::de(r.unwrap_or_else(|x| Err((Code::Usage, format!("reprendre : {x}")))))).into_response()
}

async fn etat_texte(State(e): State<Partage>) -> Response {
    let mut s = format!("ecran (Windows) {VERSION} : service pid {} sur 127.0.0.1:{}\n", std::process::id(), e.port);
    s.push_str(&e.poste.etat_texte());
    let (x, y) = entrees::position_souris();
    let active = entrees::fenetre_active();
    let titre = e
        .fenetres()
        .await
        .ok()
        .and_then(|f| f.into_iter().find(|w| w.hwnd == active).map(|w| w.titre))
        .unwrap_or_default();
    s.push_str(&format!("fenêtre active : « {titre} » — souris {x},{y}\n"));
    texte_brut(s)
}

async fn journal(State(e): State<Partage>, Query(p): Query<ParamsRegard>) -> Response {
    texte_brut(e.poste.journal(p.n.unwrap_or(20).clamp(1, 1000)))
}

// ---------------------------------------------------------------------------------------------------------------
// Image (repli)

#[derive(Deserialize, Default)]
struct CorpsImage {
    #[serde(default)]
    zone: Option<Boite>,
    #[serde(default)]
    fenetre_active: bool,
    #[serde(default)]
    ocr: bool,
    #[serde(default)]
    motifs: Vec<String>,
}

/// La zone à capturer : `zone`, sinon la fenêtre active (`fenetre_active`), sinon tout l'écran virtuel.
async fn zone_de(e: &Etat, c: &CorpsImage) -> Boite {
    if let Some(z) = c.zone {
        return z;
    }
    if c.fenetre_active {
        let a = entrees::fenetre_active();
        if let Ok(f) = e.fenetres().await {
            if let Some(w) = f.iter().find(|w| w.hwnd == a) {
                return w.boite;
            }
        }
    }
    image::ecran_virtuel()
}

async fn image_voir(State(e): State<Partage>, Json(c): Json<CorpsImage>) -> Response {
    let zone = zone_de(&e, &c).await;
    let chemin = e.dossier.join("ecran.png");
    let ocr = c.ocr;
    let r = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let cap = image::capturer(zone)?;
        image::ecrire_png(&cap, &chemin)?;
        // Un OCR en échec (aucune langue installée…) ne fait pas perdre la capture : lignes vides, raison dite.
        let (lignes, avertissement) = if ocr {
            match image::ocr(&cap) {
                Ok(l) => (l, None),
                Err(m) => (vec![], Some(m)),
            }
        } else {
            (vec![], None)
        };
        Ok(serde_json::json!({"png": chemin.display().to_string(), "origine": cap.boite, "lignes": lignes,
            "avertissement": avertissement}))
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(m)) => erreur(StatusCode::INTERNAL_SERVER_ERROR, m),
        Err(x) => erreur(StatusCode::INTERNAL_SERVER_ERROR, x.to_string()),
    }
}

async fn image_texte(State(e): State<Partage>, Json(c): Json<CorpsImage>) -> Response {
    let zone = zone_de(&e, &c).await;
    let r = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let cap = image::capturer(zone)?;
        Ok(serde_json::json!({"origine": cap.boite, "lignes": image::ocr(&cap)?}))
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(m)) => erreur(StatusCode::INTERNAL_SERVER_ERROR, m),
        Err(x) => erreur(StatusCode::INTERNAL_SERVER_ERROR, x.to_string()),
    }
}

async fn image_chercher(State(e): State<Partage>, Json(c): Json<CorpsImage>) -> Response {
    let zone = zone_de(&e, &c).await;
    let motifs = c.motifs.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let cap = image::capturer(zone)?;
        let mut res = serde_json::Map::new();
        for m in &motifs {
            res.insert(m.clone(), serde_json::to_value(image::chercher(&cap, m)?).unwrap_or_default());
        }
        Ok(serde_json::json!({"origine": cap.boite, "resultats": res}))
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(m)) => erreur(StatusCode::INTERNAL_SERVER_ERROR, m),
        Err(x) => erreur(StatusCode::INTERNAL_SERVER_ERROR, x.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Presse-papiers

async fn presse_lire() -> Response {
    texte_brut(entrees::presse_papiers_lire().unwrap_or_default())
}

#[derive(Deserialize, Default)]
struct CorpsPresse {
    #[serde(default)]
    lecteur: String,
    #[serde(default)]
    texte: Option<String>,
    #[serde(default)]
    vider: bool,
}

async fn presse_ecrire(State(e): State<Partage>, Json(c): Json<CorpsPresse>) -> Response {
    // Charger un texte remplace le presse-papiers de l'utilisateur : c'est une action (STOP, réservation). Vider
    // reste permis sous STOP (purger un secret).
    if !c.vider {
        let p = e.poste.clone();
        let l = c.lecteur.clone();
        match tokio::task::spawn_blocking(move || p.controler(&l)).await {
            Ok(Ok(())) => {}
            Ok(Err(r)) => return Json(Reponse::de(Err(r))).into_response(),
            Err(x) => return Json(Reponse::de(Err((Code::Usage, x.to_string())))).into_response(),
        }
    }
    let t = if c.vider { String::new() } else { c.texte.unwrap_or_default() };
    let r = entrees::presse_papiers_ecrire(&t).map(|_| {
        if c.vider {
            "presse-papiers vidé".to_string()
        } else {
            format!("presse-papiers chargé ({} caractères), relu", t.chars().count())
        }
    });
    e.poste.journaliser(
        &c.lecteur,
        "presse-papiers",
        serde_json::json!({"vider": c.vider}),
        if r.is_ok() { "ok" } else { "echec" },
        "",
    );
    Json(Reponse::de(r.map_err(|m| (Code::Introuvable, m)))).into_response()
}
