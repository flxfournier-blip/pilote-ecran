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
//! | `POST /navigateur` | `{lecteur, quoi: ouvrir\|liste\|fermer, url, profil, navigateur, rendre}` | JSON `Enveloppe` + `donnees` |
//! | `POST /api` | `{lecteur, quoi: capturer\|arreter\|liste\|voir\|appeler\|garder\|relancer\|oublier\|politesse, nom, capture, numero, parametres, ecrire, valeurs, remplacer, navigateur, delai_s, reprendre, motif}` | JSON `Enveloppe` + `donnees` |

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
use ecran_commun::enveloppe::{Code, Preuve};
use ecran_commun::requete::Requete;
use serde::{Deserialize, Serialize};

use crate::modele::{normaliser, Boite, Carte, Fenetre, Hwnd, Memoire, Registre};
use crate::poste::Poste;
use crate::uia::Uia;
use crate::trafic::{self, Sortie};
use crate::{actions, devtools, entrees, etat, image, navigateur, regard};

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
        .route("/navigateur", post(navigateur_route))
        .route("/api", post(api_route))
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
    // Une écoute du réseau en cours se dit (l'utilisateur doit le savoir) : `ecran api arreter` l'arrête.
    if let Some(c) = trafic::en_cours().await {
        s.push_str(&format!("{c} — `ecran api arreter` pour l'arrêter\n"));
    }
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

// ---------------------------------------------------------------------------------------------------------------
// Le navigateur de l'agent et `ecran api` (03/12/2026) : un site sans API devient une API.

/// L'heure locale : `AAAA-MM-JJTHH:MM:SS`.
fn horodatage_local() -> String {
    // SAFETY : `GetLocalTime` n'a aucun argument et rend une structure par valeur.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// STOP et réservation (la première action réserve l'écran), comme pour tout geste.
async fn controler_poste(e: &Partage, lecteur: &str) -> Result<(), (Code, String)> {
    controler_poste_suivi(e, lecteur).await.map(|_| ())
}

/// [`controler_poste`], et la date de la réservation implicite que ce contrôle vient de créer (s'il en a créé une) :
/// c'est elle, et elle seule, que `rendre` rend ensuite ([`rendre_apres_api`]).
async fn controler_poste_suivi(e: &Partage, lecteur: &str) -> Result<Option<f64>, (Code, String)> {
    let p = e.poste.clone();
    let l = lecteur.to_string();
    match tokio::task::spawn_blocking(move || p.controler_suivi(&l)).await {
        Ok(r) => r,
        Err(x) => Err((Code::Usage, format!("contrôle du poste impossible : {x}"))),
    }
}

#[derive(Deserialize, Default)]
struct CorpsNavigateur {
    #[serde(default)]
    lecteur: String,
    #[serde(default)]
    quoi: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    profil: Option<String>,
    /// `fermer` : le navigateur à fermer ; `ouvrir` (lot L5, `api connexion`) : CE navigateur d'agent, déjà ouvert —
    /// un onglet de plus, jamais un lancement.
    #[serde(default)]
    navigateur: Option<String>,
    /// `ouvrir` avec `navigateur` (lot L5, `api connexion`) : la réservation que l'ouverture a prise est rendue aussitôt
    /// (Félix se connecte ensuite à la souris : une réservation tenue le mettrait en STOP).
    #[serde(default)]
    rendre: bool,
}

async fn navigateur_route(State(e): State<Partage>, Json(c): Json<CorpsNavigateur>) -> Response {
    let s = match c.quoi.as_str() {
        "liste" => {
            let (t, d) = navigateur::liste(&e.dossier).await;
            let n = d.as_array().map(|a| a.len()).unwrap_or(0);
            let mut env = trafic::lu(
                "navigateur",
                if n == 0 { "aucun navigateur d'agent ouvert".to_string() } else { format!("{n} navigateur(s) d'agent") },
                (n > 0).then_some(t),
            );
            if n == 0 {
                env.suite = Some("`ecran navigateur ouvrir URL` lance le tien (fenêtre visible)".into());
            }
            Sortie { env, donnees: Some(d) }
        }
        "ouvrir" => navigateur_ouvrir(&e, &c).await,
        "fermer" => navigateur_fermer(&e, &c).await,
        autre => trafic::pas_fait(
            "navigateur",
            Code::Usage,
            format!("navigateur : « {autre} » inconnu (ouvrir, liste, fermer)"),
            None,
        )
        .into(),
    };
    Json(s.en_json()).into_response()
}

async fn navigateur_ouvrir(e: &Partage, c: &CorpsNavigateur) -> Sortie {
    let v = "navigateur";
    let profil = match navigateur::profil_valide(c.profil.as_deref()) {
        Ok(p) => p,
        Err(m) => return trafic::pas_fait(v, Code::Usage, m, None).into(),
    };
    let url = match c.url.as_deref().map(navigateur::adresse_valide).transpose() {
        Ok(u) => u,
        Err(m) => return trafic::pas_fait(v, Code::Usage, m, None).into(),
    };
    let journal = |sortie: u8, port: u16| {
        e.poste.journaliser(&c.lecteur, "navigateur", serde_json::json!({"quoi": "ouvrir", "profil": profil, "port": port}), &sortie.to_string(), "");
    };
    // Un navigateur d'agent désigné (lot L5, `api connexion` : celui où la relance partira) : lui, déjà ouvert, ou
    // rien — jamais un lancement. Sinon, le navigateur de ce profil s'il tourne déjà.
    let vivants = navigateur::vivants(&e.dossier).await;
    let vise = c.navigateur.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let existant = match vise {
        Some(n) => match vivants.into_iter().find(|x| n.parse::<u16>().ok() == Some(x.port) || x.profil == n) {
            Some(x) => Some(x),
            None => {
                return trafic::pas_fait(
                    v,
                    Code::Introuvable,
                    format!("navigateur d'agent « {n} » introuvable (port ou profil) : rien n'est ouvert, rien n'est lancé"),
                    Some("`ecran navigateur liste`"),
                )
                .into()
            }
        },
        None => vivants.into_iter().find(|n| n.profil == profil),
    };
    // Réutilisé : un onglet de plus si une adresse est donnée ; `rendre` : la réservation prise ici est rendue après.
    if let Some(n) = existant {
        let prise = match controler_poste_suivi(e, &c.lecteur).await {
            Ok(t) => t,
            Err((code, m)) => return trafic::pas_fait(v, code, m, None).into(),
        };
        let resume = format!("navigateur déjà ouvert, réutilisé ({}, {})", n.nom(), navigateur::nom_programme(&n.programme));
        let ouvert = match &url {
            Some(u) => devtools::nouvel_onglet(n.port, u).await.map(|o| (format!("{resume} — onglet ouvert : {}", o.url), Some(o.url))),
            None => Ok((resume, None)),
        };
        let mut s: Sortie = match ouvert {
            Ok((resume, lue)) => {
                journal(0, n.port);
                let mut env = trafic::fait(
                    v,
                    resume,
                    "devtools",
                    vec![Preuve::new("relu", format!("le port {} répond ; processus {} lancé par ecran", n.port, n.pid))],
                );
                if let Some(u) = lue {
                    navigateur::astuce_api(&e.dossier, &mut env, &u);
                }
                Sortie { env, donnees: Some(serde_json::json!({"port": n.port, "profil": n.profil, "pid": n.pid, "reutilise": true})) }
            }
            Err(m) => trafic::pas_fait(v, Code::Introuvable, format!("{} : {m}", n.nom()), None).into(),
        };
        if c.rendre {
            rendre_apres_api(e, &c.lecteur, prise, &mut s).await;
        }
        return s;
    }
    let Some(port) = navigateur::port_libre(&e.dossier).await else {
        return trafic::pas_fait(
            v,
            Code::Introuvable,
            "les ports 9225 à 9229 sont tous pris",
            Some("ferme un navigateur d'agent (`ecran navigateur liste`, puis `ecran navigateur fermer PORT`)"),
        )
        .into();
    };
    let exe = match navigateur::executable() {
        Ok(x) => x,
        Err(m) => return trafic::pas_fait(v, Code::Introuvable, m, None).into(),
    };
    let nom_profil = if profil == "jetable" { format!("jetable-{}", etat::maintenant() as u64) } else { profil.clone() };
    let dossier_profil = navigateur::dossier_profil(&e.dossier, &nom_profil);
    let _ = std::fs::create_dir_all(&dossier_profil);
    let args = navigateur::arguments(port, &dossier_profil, url.as_deref());
    let (texte, pid) = match actions::lancer_suivi(e, &c.lecteur, &exe, &args).await {
        Ok(x) => x,
        Err((code, m)) => return trafic::pas_fait(v, code, m, None).into(),
    };
    if !navigateur::attendre_port(port, std::time::Duration::from_secs(15)).await {
        journal(2, port);
        return trafic::pas_fait(
            v,
            Code::Introuvable,
            format!("navigateur lancé, mais son port de débogage {port} ne répond pas en 15 s"),
            Some("un navigateur de ce profil tournait-il déjà ? `ecran navigateur liste` ; sinon `--profil jetable`"),
        )
        .into();
    }
    let pid_nav = match devtools::pid_du_navigateur(port).await {
        Ok(p) => p,
        Err(m) => return trafic::pas_fait(v, Code::Introuvable, format!("port {port} : {m}"), None).into(),
    };
    if pid.is_some_and(|p| p != pid_nav) {
        journal(1, port);
        return trafic::pas_fait(
            v,
            Code::Usage,
            format!(
                "le port {port} répond, mais pas le navigateur lancé (processus {} ≠ {pid_nav}) : il n'est pas inscrit \
                 comme le tien",
                pid.unwrap_or(0)
            ),
            Some("`ecran navigateur ouvrir … --profil jetable` pour un navigateur neuf"),
        )
        .into();
    }
    e.retenir_lance(pid_nav);
    let mut entrees = navigateur::lire(&e.dossier);
    entrees.retain(|x| x.port != port);
    entrees.push(navigateur::Entree {
        port,
        pid: pid_nav,
        profil: nom_profil.clone(),
        dossier: dossier_profil.to_string_lossy().to_string(),
        par: c.lecteur.clone(),
        ts: etat::maintenant(),
        programme: exe.clone(),
    });
    if let Err(m) = navigateur::ecrire(&e.dossier, &entrees) {
        return trafic::pas_fait(v, Code::Introuvable, format!("registre des navigateurs : {m}"), None).into();
    }
    journal(0, port);
    let onglet = devtools::cibles(port).await.ok().and_then(|l| l.into_iter().find(|c| c.genre == "page"));
    let mut env = trafic::fait(
        v,
        format!(
            "navigateur ouvert ({}, profil {nom_profil}, port {port}){}",
            navigateur::nom_programme(&exe),
            onglet.as_ref().map(|o| format!(" « {} » — {}", o.titre, o.url)).unwrap_or_default()
        ),
        "lancer + devtools",
        vec![Preuve::new("relu", format!("le port {port} répond ; processus {pid_nav} lancé par ecran"))],
    );
    env.lu = Some(texte);
    env.suite = Some("pilote ses pages par `ecran regard` / `cliquer` ; `ecran api capturer` pour en faire une API".into());
    if let (Some(_), Some(o)) = (&url, &onglet) {
        navigateur::astuce_api(&e.dossier, &mut env, &o.url);
    }
    Sortie { env, donnees: Some(serde_json::json!({"port": port, "profil": nom_profil, "pid": pid_nav, "reutilise": false})) }
}

async fn navigateur_fermer(e: &Partage, c: &CorpsNavigateur) -> Sortie {
    let v = "navigateur";
    if let Err((code, m)) = controler_poste(e, &c.lecteur).await {
        return trafic::pas_fait(v, code, m, None).into();
    }
    match navigateur::fermer(&e.dossier, c.navigateur.as_deref(), &c.lecteur).await {
        Ok((n, true)) => {
            e.poste.journaliser(&c.lecteur, "navigateur", serde_json::json!({"quoi": "fermer", "port": n.port}), "0", "");
            trafic::fait(v, format!("{} fermé", n.nom()), "Browser.close", vec![Preuve::new("relu", format!("le port {} ne répond plus", n.port))])
                .into()
        }
        Ok((n, false)) => trafic::pas_fait(
            v,
            Code::Introuvable,
            format!("{} : fermeture demandée, le port répond encore (une page retient peut-être la fermeture)", n.nom()),
            Some("`ecran regard` : une boîte « Quitter la page ? » est-elle ouverte ?"),
        )
        .into(),
        Err(r) => trafic::refus(v, r).into(),
    }
}

#[derive(Deserialize, Default)]
struct CorpsApi {
    #[serde(default)]
    lecteur: String,
    #[serde(default)]
    quoi: String,
    #[serde(default)]
    nom: Option<String>,
    #[serde(default)]
    capture: Option<String>,
    #[serde(default)]
    numero: Option<usize>,
    #[serde(default)]
    parametres: Vec<String>,
    #[serde(default)]
    ecrire: bool,
    #[serde(default)]
    valeurs: bool,
    #[serde(default)]
    remplacer: bool,
    #[serde(default)]
    navigateur: Option<String>,
    #[serde(default)]
    delai_s: Option<f64>,
    // Les options communes des lots (`api_local.rs` côté commande) : un lot à qui il en manque une l'ajoute en FIN.
    // Celles qu'aucun lot ne lit encore sont refusées par la commande avant d'arriver ici.
    /// `api capturer --site MOTIF` (lot L2) : les sites gardés ; vide : celui de l'onglet actif.
    #[serde(default)]
    sites: Vec<String>,
    #[serde(default)]
    champs: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    csv: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    vers: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pour: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    toutes_pages: bool,
    #[serde(default)]
    #[allow(dead_code)]
    max_pages: Option<u32>,
    #[serde(default)]
    #[allow(dead_code)]
    pause_s: Option<f64>,
    #[serde(default)]
    #[allow(dead_code)]
    liste: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    comparer: bool,
    /// `--rendre` (appeler, relancer) : la réservation prise par CET appel est rendue après lui.
    #[serde(default)]
    rendre: bool,
    /// `politesse --reprendre` (lot L1) ; `surveiller --reprendre` (lot L5).
    #[serde(default)]
    reprendre: bool,
    /// `api politesse [SITE]` : le site (lot L1).
    #[serde(default)]
    motif: Option<String>,
    /// Les sites dont les valeurs ne vont pas au lecteur de cette ligne (`api_local::sans_valeurs`, côté commande).
    #[serde(default)]
    sans_valeurs: Vec<String>,
}

/// `--rendre` : après l'appel, la réservation que la commande a prise elle-même (implicite, `prise`) est rendue, avec
/// l'effet de `ecran rendre` ; une réservation d'avant (`ecran prendre`), celle d'un autre agent, ou une réservation
/// sous STOP, ne l'est jamais. Une preuve dit ce qui a été fait.
async fn rendre_apres_api(e: &Partage, lecteur: &str, prise: Option<f64>, s: &mut Sortie) {
    let Some(ts) = prise else {
        let detail = "aucune prise par cette commande : rien à rendre (--rendre ne rend que la sienne)";
        s.env.preuves.push(Preuve::new("réservation", detail));
        return;
    };
    let (p, l) = (e.poste.clone(), lecteur.to_string());
    let rendue = tokio::task::spawn_blocking(move || p.rendre_apres_api(&l, ts)).await.unwrap_or(false);
    s.env.preuves.push(if rendue {
        Preuve::new("réservation", "rendue après l'appel (--rendre) : c'est cette commande qui l'avait prise")
    } else {
        Preuve::new("réservation", "gardée : STOP en vigueur, ou reprise entre-temps (`ecran prendre`, autre agent)")
    });
}

async fn api_route(State(e): State<Partage>, Json(c): Json<CorpsApi>) -> Response {
    // Les garde-fous du poste pour cet agent, RELUS par le rejeu à l'instant du geste (ouvrir un onglet, envoyer).
    // La réservation implicite qu'un de ces contrôles crée est notée : c'est elle que `--rendre` rend après l'appel.
    let poste = e.poste.clone();
    let agent = c.lecteur.clone();
    let prise: Arc<Mutex<Option<f64>>> = Arc::default();
    let notee = prise.clone();
    let controle: trafic::Controle = Arc::new(move || {
        if let Some(ts) = poste.controler_suivi(&agent)? {
            *notee.lock().unwrap_or_else(|x| x.into_inner()) = Some(ts);
        }
        Ok(())
    });
    let ctx = trafic::Contexte {
        dossier: e.dossier.clone(),
        lecteur: c.lecteur.clone(),
        local: horodatage_local,
        controle,
        sans_valeurs: c.sans_valeurs.clone(),
    };
    // Au journal : le nom (de la capture ou de l'appel gardé), la capture, le numéro, les NOMS des paramètres —
    // jamais une valeur (donnée personnelle possible).
    let journal = |s: &Sortie| {
        let noms: Vec<&str> = c.parametres.iter().map(|p| p.split('=').next().unwrap_or("")).collect();
        e.poste.journaliser(
            &c.lecteur,
            "api",
            serde_json::json!({"quoi": c.quoi, "nom": c.nom, "capture": c.capture, "numero": c.numero, "parametres": noms,
                "ecrire": c.ecrire, "remplacer": c.remplacer, "rendre": c.rendre}),
            &s.env.code_sortie.valeur().to_string(),
            "",
        );
    };
    let delai = std::time::Duration::from_secs_f64(c.delai_s.filter(|x| x.is_finite() && *x > 0.0).unwrap_or(20.0).min(120.0));
    let mut s = match c.quoi.as_str() {
        "capturer" => {
            let s = trafic::capturer(&ctx, c.nom.as_deref(), c.navigateur.as_deref(), &c.sites).await;
            journal(&s);
            s
        }
        "arreter" => {
            let s = trafic::arreter(&ctx).await;
            journal(&s);
            s
        }
        "liste" => trafic::liste(&ctx).await,
        "voir" => trafic::voir(&ctx, c.capture.as_deref(), c.numero, c.valeurs).await,
        "appeler" => match (trafic::relire_gardes(&ctx).await, c.numero) {
            (Err((code, m)), _) => trafic::pas_fait("api", code, m, None).into(),
            (Ok(()), None) => trafic::pas_fait("api", Code::Usage, "api appeler : le numéro de l'échange manque", None).into(),
            (Ok(()), Some(n)) => {
                let d = trafic::DemandeAppel {
                    capture: c.capture.as_deref(),
                    numero: n,
                    parametres: &c.parametres,
                    ecrire: c.ecrire,
                    navigateur: c.navigateur.as_deref(),
                    delai,
                };
                let s = trafic::appeler(&ctx, &d).await;
                journal(&s);
                s
            }
        },
        // Garder et oublier n'envoient rien au site (ni réservation ni STOP) ; ils écrivent sur le disque : journal.
        "garder" => {
            let d = trafic::DemandeGarde {
                nom: c.nom.as_deref(),
                capture: c.capture.as_deref(),
                numero: c.numero,
                parametres: &c.parametres,
                remplacer: c.remplacer,
                champs: &c.champs,
            };
            let s = trafic::garder(&ctx, &d).await;
            journal(&s);
            s
        }
        "oublier" => {
            let s = trafic::oublier(&ctx, c.nom.as_deref()).await;
            journal(&s);
            s
        }
        // Relancer est une action, comme appeler : STOP et réservation d'abord.
        "relancer" => match trafic::relire_gardes(&ctx).await {
            Err((code, m)) => trafic::pas_fait("api", code, m, None).into(),
            Ok(()) => {
                let d = trafic::DemandeRelance {
                    nom: c.nom.as_deref(),
                    parametres: &c.parametres,
                    ecrire: c.ecrire,
                    navigateur: c.navigateur.as_deref(),
                    delai,
                };
                let s = trafic::relancer(&ctx, &d).await;
                journal(&s);
                s
            }
        },
        // Lot L1 : l'état de politesse des sites (lecture) ; `--reprendre` écrit le registre : journal (les origines
        // levées, jamais une valeur).
        "politesse" => {
            let (s, levees) = trafic::politesse_des_sites(&ctx, c.motif.as_deref(), c.reprendre);
            if c.reprendre {
                e.poste.journaliser(
                    &c.lecteur,
                    "api",
                    serde_json::json!({"quoi": "politesse", "reprendre": true, "site": c.motif, "levees": levees}),
                    &s.env.code_sortie.valeur().to_string(),
                    "",
                );
            }
            s
        }
        autre => trafic::pas_fait(
            "api",
            Code::Usage,
            format!("api : « {autre} » inconnu (capturer, arreter, liste, voir, appeler, garder, relancer, oublier, politesse)"),
            None,
        )
        .into(),
    };
    if c.rendre && matches!(c.quoi.as_str(), "appeler" | "relancer") {
        // L'onglet qu'une relance a ouvert sur le site est refermé AVANT de rendre l'écran (client.py, MCP), jamais
        // le dernier du navigateur.
        let ouvert = s.donnees.as_ref().filter(|d| d["onglet_ouvert"].as_bool() == Some(true));
        if let (Some(nom), Some(d)) = (c.nom.as_deref(), ouvert) {
            let dit = crate::api_surveillance::fermer_onglet_de(&trafic::racine(&e.dossier), nom, d).await;
            s.env.preuves.push(Preuve::new("onglet", dit));
        }
        let ts = *prise.lock().unwrap_or_else(|x| x.into_inner());
        rendre_apres_api(&e, &c.lecteur, ts, &mut s).await;
    }
    Json(s.en_json()).into_response()
}
