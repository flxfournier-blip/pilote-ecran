//! `ecran api` sous Windows (03/12/2026) : un site sans API devient une API. La partie commune à Linux et Windows
//! (relevé des échanges, HAR, carte des points d'entrée, masquage, rejeu) est dans `ecran_commun::api` ; ici, la glue
//! DevTools du portage : écouter `Network.*` sur les onglets du navigateur DE L'AGENT (`navigateur.rs` : jamais celui
//! de l'utilisateur), demander les corps, écrire la capture dans `%LOCALAPPDATA%\pilote-ecran\api\ID\`, rejouer un
//! appel par le `fetch` d'un onglet du même site.
//!
//! Portable (aucun appel Win32) : éprouvé aussi sous Linux, contre un vrai Chrome (test `bout_en_bout_avec_chrome`).
//! Les garde-fous du poste (réservation, STOP) et le journal sont posés autour, dans `service.rs` ; le rejeu relit
//! les garde-fous à l'instant du geste (`Contexte::controle`).
#![cfg_attr(not(windows), allow(dead_code))]
// Un refus est rendu sous la forme de sa réponse complète (`Err(Sortie)`), aussitôt rendue (comme sous Linux).
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ecran_commun::api::{self as commun, historique, politesse, verdict, ALire, Echange, Garde, Meta, Perdu, Releve};
use ecran_commun::{Barreau, Code, Effet, Enveloppe, EtapeChemin, Livraison, Preuve, ResultatEtape};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::devtools::{self, Session};
use crate::navigateur;

/// Ce qu'un verbe rend : l'enveloppe, et des données pour `--json` / `--brut`.
pub struct Sortie {
    pub env: Enveloppe,
    pub donnees: Option<Value>,
}

impl From<Enveloppe> for Sortie {
    fn from(env: Enveloppe) -> Self {
        Sortie { env, donnees: None }
    }
}

impl Sortie {
    /// L'enveloppe en JSON, avec `donnees` à côté (la forme de la v3 Linux).
    pub fn en_json(&self) -> Value {
        let mut v = serde_json::to_value(&self.env).unwrap_or_else(|_| json!({"ok": false, "code_sortie": 1}));
        if let (Some(o), Some(d)) = (v.as_object_mut(), &self.donnees) {
            o.insert("donnees".into(), d.clone());
        }
        v
    }
}

/// Les garde-fous du poste (STOP, réservation) pour l'agent du verbe : `service.rs` les contrôle à l'entrée, et le
/// rejeu les RELIT à l'instant du geste (ouvrir un onglet, puis envoyer) — `relancer` peut passer des secondes à
/// ouvrir un onglet sur le site, pendant lesquelles l'utilisateur bouge la souris. Bloquant (le cadre peut se faire
/// attendre) : appelé hors du fil asynchrone.
pub type Controle = Arc<dyn Fn() -> Result<(), (Code, String)> + Send + Sync>;

/// Le contexte d'un verbe : le dossier d'état, l'agent, l'heure locale de la plateforme, les garde-fous du poste.
pub struct Contexte {
    pub dossier: PathBuf,
    pub lecteur: String,
    pub local: fn() -> String,
    pub controle: Controle,
    /// Les sites dont les VALEURS ne vont pas au lecteur de cette ligne (motifs de `commun::sites`), posés par la
    /// commande (`api_local::sans_valeurs` : un agent en ligne, une ligne qui écrirait des valeurs sur sa sortie) :
    /// `appeler`, `relancer` et `voir --valeurs` d'un de ces sites sont refusés, rien ne part. Vide : rien.
    pub sans_valeurs: Vec<String>,
}

/// L'origine d'un site de [`Contexte::sans_valeurs`] parmi ces adresses (page, appel, origine gardée).
fn site_sans_valeurs(ctx: &Contexte, adresses: &[&str]) -> Option<String> {
    if ctx.sans_valeurs.is_empty() {
        return None;
    }
    adresses.iter().filter(|a| !a.is_empty()).find(|a| commun::sites::correspond(a, &ctx.sans_valeurs)).map(|a| commun::origine(a))
}

/// Le refus d'une ligne dont les valeurs ne vont pas à ce lecteur ; `vers` : la même commande avec `--vers DOSSIER`.
fn refus_sans_valeurs(qui: &str, site: &str, vers: &str) -> Sortie {
    pas_fait(
        "api",
        Code::Usage,
        format!(
            "{qui} est sur un site de ECRAN_API_SITES_PERSONNELS ({site}) : ses valeurs ne vont pas à un agent en ligne \
             — rien n'est parti"
        ),
        Some(&format!("`{vers}` range la réponse dans un fichier du poste (sans --json ni --comparer) : dis-le à l'utilisateur")),
    )
    .into()
}

/// Les garde-fous du poste relus à l'instant du geste.
pub async fn relire_gardes(ctx: &Contexte) -> Result<(), (Code, String)> {
    let f = ctx.controle.clone();
    tokio::task::spawn_blocking(move || f())
        .await
        .unwrap_or_else(|x| Err((Code::Usage, format!("contrôle du poste impossible : {x}"))))
}

// ---------------------------------------------------------------------------------------------------------------
// Enveloppes (mêmes formes que les verbes du navigateur de la v3 Linux).

fn etape(resultat: ResultatEtape, raison: &str, livraison: Livraison, effet: Effet) -> EtapeChemin {
    EtapeChemin {
        barreau: Barreau::A2Devtools,
        resultat,
        raison: raison.to_string(),
        livraison: Some(livraison),
        effet: Some(effet),
    }
}

/// Fait, et relu.
pub fn fait(verbe: &str, resume: impl Into<String>, par: &str, preuves: Vec<Preuve>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::Envoye;
    e.effet = if preuves.is_empty() { Effet::EnvoyeNonVerifie } else { Effet::Verifie };
    e.chemin = vec![etape(ResultatEtape::Reussi, par, e.livraison, e.effet)];
    e.preuves = preuves;
    e.code_sortie = Code::Succes;
    e
}

/// Lu (rien n'est parti, aucun chemin : c'est une lecture du disque ou du registre).
pub fn lu(verbe: &str, resume: impl Into<String>, texte: Option<String>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::NonEnvoye;
    e.effet = Effet::Verifie;
    e.code_sortie = Code::Succes;
    e.lu = texte;
    e
}

/// Pas fait, RIEN n'est parti.
pub fn pas_fait(verbe: &str, code: Code, resume: impl Into<String>, suite: Option<&str>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.code_sortie = code;
    e.effet = if code == Code::Usage { Effet::Refuse } else { Effet::SansEffetProbable };
    e.suite = suite.map(String::from);
    e
}

/// Envoyé, mais l'effet attendu n'est pas là (code 2).
fn non_conforme(verbe: &str, resume: impl Into<String>, par: &str, effet: Effet, suite: &str) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::Envoye;
    e.effet = effet;
    e.chemin = vec![etape(ResultatEtape::SansEffet, par, e.livraison, e.effet)];
    e.code_sortie = Code::Introuvable;
    e.suite = Some(suite.to_string());
    e
}

pub fn refus(verbe: &str, r: navigateur::Refus) -> Enveloppe {
    pas_fait(verbe, r.0, r.1, r.2.as_deref())
}

// ---------------------------------------------------------------------------------------------------------------
// La capture.

struct Capture {
    releve: Releve,
    dossier: PathBuf,
    en_attente: usize,
}

struct Active {
    cap: Arc<Mutex<Capture>>,
    arret: watch::Sender<bool>,
    tache: JoinHandle<()>,
}

fn active() -> &'static Mutex<Option<Active>> {
    static A: OnceLock<Mutex<Option<Active>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(None))
}

fn epoch() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Le dossier des captures.
pub fn racine(dossier: &Path) -> PathBuf {
    dossier.join("api")
}

/// L'heure du rejeu pour les dates vivantes (lot L4) : l'heure locale de la plateforme ; `ECRAN_AUJOURDHUI_ESSAI`
/// seulement hors du poste réel (un dossier d'état d'essai : `PILOTE_ETAT`).
pub(crate) fn horloge_des_dates(ctx: &Contexte) -> commun::plage::Horloge {
    let poste_reel = std::env::var("PILOTE_ETAT").map_or(true, |v| v.trim().is_empty());
    commun::plage::Horloge::du_poste(&(ctx.local)(), poste_reel)
}

/// Ouvre une session sur une cible et y active l'écoute du réseau ; rend la tâche qui en reçoit les événements.
async fn ecouter_cible(c: devtools::Cible, cap: Arc<Mutex<Capture>>, arret: watch::Receiver<bool>) -> Option<JoinHandle<()>> {
    let (s, evts) = Session::ouvrir(&c.ws).await.ok()?;
    s.appeler("Network.enable", commun::parametres_ecoute(), Duration::from_secs(5)).await.ok()?;
    Some(tokio::spawn(ecouter(s, c.id, evts, cap, arret)))
}

async fn ecouter(
    s: Session,
    page: String,
    mut evts: mpsc::UnboundedReceiver<Value>,
    cap: Arc<Mutex<Capture>>,
    mut arret: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            m = evts.recv() => match m {
                Some(v) => recevoir(&s, &page, &cap, &v).await,
                None => return, // onglet fermé
            },
            r = arret.changed() => {
                if r.is_err() || *arret.borrow() {
                    break;
                }
            }
        }
    }
    // Les corps déjà demandés se lisent encore (3 s au plus) : couper l'écoute avant les perdrait.
    let fin = Instant::now() + Duration::from_secs(3);
    while cap.lock().await.en_attente > 0 && Instant::now() < fin {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = s.appeler("Network.disable", json!({}), Duration::from_secs(2)).await;
}

async fn recevoir(s: &Session, page: &str, cap: &Arc<Mutex<Capture>>, v: &Value) {
    let a = {
        let mut c = cap.lock().await;
        let a = c.releve.evenement(page, v, epoch());
        if a.is_some() {
            c.en_attente += 1;
        }
        a
    };
    if let Some(a) = a {
        tokio::spawn(lire_corps(s.clone(), cap.clone(), a));
    }
}

async fn lire_corps(s: Session, cap: Arc<Mutex<Capture>>, a: ALire) {
    let (methode, requete, i, reponse) = match a {
        ALire::Reponse { requete, i, .. } => ("Network.getResponseBody", requete, i, true),
        ALire::Envoi { requete, i, .. } => ("Network.getRequestPostData", requete, i, false),
    };
    let r = s.appeler(methode, json!({"requestId": requete}), Duration::from_secs(8)).await;
    let mut c = cap.lock().await;
    c.en_attente = c.en_attente.saturating_sub(1);
    if let Ok(v) = r {
        if reponse {
            c.releve.reponse_lue(i, &v);
        } else {
            c.releve.envoi_lu(i, &v);
        }
    }
}

/// Lot L2 : le juge des sites de santé (`ECRAN_API_SITES_SANTE`, défaut vide), sur l'adresse ou l'adresse jointe :
/// leurs échanges ne sont jamais capturés ni rejoués.
fn juge_sante() -> commun::caviardage::Juge {
    let liste = commun::sites::liste(std::env::var("ECRAN_API_SITES_SANTE").ok().as_deref());
    Arc::new(move |url: &str, distante: Option<std::net::SocketAddr>| {
        commun::caviardage::sante_selon(&liste, url, distante)
    })
}

/// Lot L2 : un échange qui ne se garde ni ne se rejoue jamais, même avec `--ecrire` — d'un site de santé, une
/// connexion, un secret retiré à la capture, un envoi multipart non gardé. La raison, sans valeur.
fn jamais_rejoue(x: &Echange) -> Option<String> {
    if commun::caviardage::de_sante(&juge_sante(), x) {
        return Some(format!("la n° {} vient d'un site de santé : jamais gardée ni rejouée", x.numero));
    }
    commun::caviardage::refus(x)
}

/// La suite d'un échange qui ne se rejoue jamais.
const SUITE_JAMAIS_REJOUE: &str = "une connexion se fait dans le navigateur, jamais par un rejeu ; garde plutôt \
    l'appel qu'elle ouvre (`ecran api voir ID` pour la carte)";

/// `ecran api capturer [NOM] [--navigateur PORT|PROFIL] [--site MOTIF]…` : sans `--site`, le site de l'onglet actif.
pub async fn capturer(ctx: &Contexte, nom: Option<&str>, demande: Option<&str>, sites: &[String]) -> Sortie {
    let v = "api";
    let mut a = active().lock().await;
    if let Some(x) = a.as_ref() {
        let m = x.cap.lock().await.releve.meta.clone();
        return pas_fait(
            v,
            Code::Usage,
            format!("une capture tourne déjà : « {} » ({}), navigateur {}", commun::nom_ou_id(&m), m.id, m.port),
            Some("`ecran api arreter` d'abord (une capture à la fois)"),
        )
        .into();
    }
    let nav = match navigateur::choisir(&ctx.dossier, demande, &ctx.lecteur).await {
        Ok(n) => n,
        Err(r) => return refus(v, r).into(),
    };
    let cibles = devtools::cibles(nav.port).await.unwrap_or_default();
    if cibles.is_empty() {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("le {} n'a aucun onglet", nav.nom()),
            Some("`ecran navigateur ouvrir URL` pour ouvrir une page du site, puis relance la capture"),
        )
        .into();
    }
    // Lot L2 : les sites gardés (`--site`, sinon celui de l'onglet actif : le premier de `/json/list`) ; un site de
    // santé n'est jamais capturé.
    let juge = juge_sante();
    let actif = cibles.iter().find(|c| c.genre == "page").map(|c| c.url.as_str());
    let (sites, par_defaut) = commun::caviardage::sites_de_capture(sites, actif);
    if let Some(m) = sites.iter().find(|m| commun::caviardage::motif_de_sante(&juge, m)) {
        let resume = if par_defaut {
            format!("l'onglet actif est sur un site de santé ({m}) : jamais capturé — rien n'est démarré")
        } else {
            format!("« {m} » est un site de santé : jamais capturé — rien n'est démarré")
        };
        return pas_fait(v, Code::Usage, resume, Some("`--site SITE` pour capturer un autre site")).into();
    }
    let racine = racine(&ctx.dossier);
    let nom = commun::nettoyer_nom(nom);
    let debut_local = (ctx.local)();
    let debut = epoch();
    let id = commun::identifiant(&racine, &nom, &debut_local, debut);
    let meta = Meta {
        id: id.clone(),
        nom,
        par: ctx.lecteur.clone(),
        port: nav.port,
        profil: nav.profil.clone(),
        debut,
        debut_local,
        sites: sites.clone(),
        site_par_defaut: par_defaut,
        ..Default::default()
    };
    let releve = Releve::nouveau(meta.clone()).avec_sante(juge);
    let cap = Arc::new(Mutex::new(Capture { releve, dossier: racine.join(&id), en_attente: 0 }));
    let (tx, rx) = watch::channel(false);
    // L'écoute est active sur chaque onglet AVANT la réponse : la première requête après ce verbe est vue.
    let mut suivies: HashMap<String, Option<JoinHandle<()>>> = HashMap::new();
    for c in cibles {
        let id_c = c.id.clone();
        let h = ecouter_cible(c, cap.clone(), rx.clone()).await;
        suivies.insert(id_c, h);
    }
    let ecoutees = suivies.values().filter(|h| h.is_some()).count();
    if ecoutees == 0 {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("le {} refuse l'écoute du réseau (Network.enable)", nav.nom()),
            Some("`ecran navigateur liste` pour voir ses onglets"),
        )
        .into();
    }
    let tache = tokio::spawn(tenir(nav.port, cap.clone(), rx, suivies, ctx.local));
    *a = Some(Active { cap, arret: tx, tache });
    let mut env = fait(
        v,
        format!("capture « {} » démarrée sur le {}", commun::nom_ou_id(&meta), nav.nom()),
        "Network.enable",
        vec![
            Preuve::new("relu", format!("écoute du réseau active sur {ecoutees} onglet(s) ou cadre(s)")),
            Preuve::new("sites", commun::caviardage::ligne_sites(&sites, par_defaut)),
            Preuve::new("caviardage", commun::caviardage::PROMESSE),
        ],
    );
    env.suite = Some(format!(
        "sers-toi du site (ou laisse l'utilisateur le faire), puis `ecran api arreter` ; 30 minutes au plus ({id})"
    ));
    let donnees = json!({"id": id, "port": nav.port, "pages": ecoutees, "sites": sites, "site_par_defaut": par_defaut});
    Sortie { env, donnees: Some(donnees) }
}

async fn tenir(
    port: u16,
    cap: Arc<Mutex<Capture>>,
    mut arret: watch::Receiver<bool>,
    mut suivies: HashMap<String, Option<JoinHandle<()>>>,
    local: fn() -> String,
) {
    let fin = Instant::now() + Duration::from_secs(commun::DUREE_MAX_S);
    let mut auto: Option<&str> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(700)) => {}
            r = arret.changed() => {
                if r.is_err() || *arret.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep_until(fin) => {
                auto = Some("30 minutes écoulées");
                break;
            }
        }
        if cap.lock().await.releve.meta.pleine {
            auto = Some("plafond de 3 000 échanges atteint");
            break;
        }
        // Un onglet ou un cadre ouvert pendant la capture est écouté dès qu'il est vu.
        for c in devtools::cibles(port).await.unwrap_or_default() {
            if !suivies.contains_key(&c.id) {
                let id = c.id.clone();
                let h = ecouter_cible(c, cap.clone(), arret.clone()).await;
                suivies.insert(id, h);
            }
        }
    }
    if let Some(raison) = auto {
        let prise = {
            let mut a = active().lock().await;
            match a.as_ref() {
                Some(x) if Arc::ptr_eq(&x.cap, &cap) => a.take(),
                _ => None,
            }
        };
        if let Some(x) = prise {
            let _ = x.arret.send(true);
            attendre_pages(suivies).await;
            if let Err(m) = finir(&cap, raison, local).await {
                eprintln!("ecran api : capture arrêtée ({raison}) mais pas écrite : {m}");
            }
        }
        return;
    }
    attendre_pages(suivies).await;
}

async fn attendre_pages(suivies: HashMap<String, Option<JoinHandle<()>>>) {
    for h in suivies.into_values().flatten() {
        let _ = tokio::time::timeout(Duration::from_secs(4), h).await;
    }
}

async fn finir(cap: &Arc<Mutex<Capture>>, raison: &str, local: fn() -> String) -> Result<(Meta, PathBuf, String, String), String> {
    let t = Instant::now() + Duration::from_secs(5);
    while cap.lock().await.en_attente > 0 && Instant::now() < t {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut c = cap.lock().await;
    c.releve.clore(epoch(), &local(), raison);
    let chemin = commun::ecrire(&c.dossier, &c.releve.meta, &c.releve.echanges)?;
    let resume = commun::resume_texte(&c.releve.meta, &c.releve.echanges, Some(&chemin), false, false);
    let suite = commun::suite_de(&c.releve.meta, &c.releve.echanges);
    Ok((c.releve.meta.clone(), chemin, resume, suite))
}

/// `ecran api arreter`.
pub async fn arreter(ctx: &Contexte) -> Sortie {
    let v = "api";
    let prise = active().lock().await.take();
    let Some(x) = prise else {
        return pas_fait(v, Code::Introuvable, "aucune capture en cours", Some("`ecran api liste` pour les captures déjà écrites"))
            .into();
    };
    let _ = x.arret.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(10), x.tache).await;
    match finir(&x.cap, "demandé", ctx.local).await {
        Ok((m, chemin, resume, suite)) => {
            let mut env = fait(
                v,
                format!(
                    "capture « {} » arrêtée : {} échange(s) gardé(s), {} point(s) d'entrée",
                    commun::nom_ou_id(&m),
                    m.echanges,
                    m.points
                ),
                "Network.disable",
                vec![
                    Preuve::new("relu", format!("écrite : {}", chemin.display())),
                    // Lot L2 : la preuve du caviardage, en nombres seulement.
                    Preuve::new("caviardage", commun::caviardage::compte_rendu(&m)),
                ],
            );
            env.lu = Some(resume);
            env.suite = Some(suite);
            let donnees = json!({"id": m.id, "har": chemin, "echanges": m.echanges, "points": m.points,
                "caviardes": m.caviardes, "caviardage": m.caviardage, "hors_sites": m.hors_sites,
                "ecartes_sante": m.ecartes_sante, "sites": m.sites});
            Sortie { env, donnees: Some(donnees) }
        }
        Err(m) => pas_fait(v, Code::Introuvable, format!("capture arrêtée mais pas écrite : {m}"), None).into(),
    }
}

/// Applique `f` à la capture visée : en cours (lue sous son verrou) ou écrite.
async fn avec_capture<R>(
    ctx: &Contexte,
    motif: Option<&str>,
    f: impl FnOnce(&Meta, &[Echange], Option<&Path>, bool) -> R,
) -> Result<R, Sortie> {
    let motif = commun::motif_utile(motif);
    let encours = {
        let a = active().lock().await;
        match a.as_ref() {
            Some(x) if commun::designe(&x.cap.lock().await.releve.meta, motif) => Some(x.cap.clone()),
            _ => None,
        }
    };
    if let Some(cap) = encours {
        let c = cap.lock().await;
        let mut m = c.releve.meta.clone();
        m.echanges = c.releve.echanges.len();
        return Ok(f(&m, &c.releve.echanges, None, true));
    }
    match commun::lire(&racine(&ctx.dossier), motif) {
        Ok((m, ech, chemin)) => Ok(f(&m, &ech, Some(&chemin), false)),
        Err(raison) => Err(pas_fait(
            "api",
            Code::Introuvable,
            raison,
            Some("`ecran api liste` ; `ecran api capturer [NOM]` pour en faire une"),
        )
        .into()),
    }
}

/// `ecran api liste` : les captures, puis les appels gardés (NOMS des paramètres, jamais leurs valeurs).
pub async fn liste(ctx: &Contexte) -> Sortie {
    let racine = racine(&ctx.dossier);
    let mut lignes = vec![];
    let mut captures = vec![];
    if let Some(x) = active().lock().await.as_ref() {
        let c = x.cap.lock().await;
        lignes.push(commun::ligne_liste(&c.releve.meta, true, c.releve.echanges.len()));
        captures.push(commun::ligne_liste_json(&c.releve.meta, true, c.releve.echanges.len()));
    }
    let metas = commun::metas(&racine);
    for m in &metas {
        lignes.push(commun::ligne_liste(m, false, m.echanges));
        captures.push(commun::ligne_liste_json(m, false, m.echanges));
    }
    let gardes = commun::gardes(&racine);
    if !gardes.is_empty() {
        lignes.push(format!("appels gardés ({}) — `ecran api relancer NOM [--param NOM=VALEUR]…` :", gardes.len()));
    }
    let mut appels = vec![];
    // Lot L1 : la dernière relance de chaque appel (heure et verdict, sans valeur).
    let dernieres = historique::derniere_par_appel(&racine);
    for g in &gardes {
        let presente = commun::capture_presente(&metas, g);
        let derniere = dernieres.get(&g.nom.to_lowercase());
        lignes.push(format!("{}{}", commun::ligne_garde(g, presente), historique::mention(derniere)));
        let mut j = commun::ligne_garde_json(g, presente);
        if let Some(o) = j.as_object_mut() {
            o.insert("derniere_relance".into(), historique::mention_json(derniere));
        }
        appels.push(j);
    }
    let (n, k) = (captures.len(), appels.len());
    let resume = match (n, k) {
        (0, 0) => "aucune capture, aucun appel gardé".to_string(),
        (n, 0) => format!("{n} capture(s)"),
        (n, k) => format!("{n} capture(s), {k} appel(s) gardé(s)"),
    };
    let mut env = lu("api", resume, (!lignes.is_empty()).then(|| lignes.join("\n")));
    if n == 0 && k == 0 {
        env.suite = Some("`ecran api capturer [NOM]` dans ton navigateur, sers-toi du site, puis `ecran api arreter`".into());
    }
    Sortie { env, donnees: Some(json!({"captures": captures, "appels": appels})) }
}

/// `ecran api voir [ID] [N] [--valeurs]`.
pub async fn voir(ctx: &Contexte, motif: Option<&str>, numero: Option<usize>, valeurs: bool) -> Sortie {
    let r = avec_capture(ctx, motif, |m, ech, chemin, en_cours| {
        // `--valeurs` d'un site personnel : pas à un agent en ligne (l'échange demandé, ou la carte entière).
        if valeurs {
            let vues = ech.iter().filter(|x| numero.is_none_or(|n| x.numero == n));
            if let Some(site) = vues.into_iter().find_map(|x| site_sans_valeurs(ctx, &[&x.document, &x.url])) {
                let quoi = numero.map(|n| format!(" {n}")).unwrap_or_default();
                return pas_fait(
                    "api",
                    Code::Usage,
                    format!(
                        "capture « {} » : un site de ECRAN_API_SITES_PERSONNELS ({site}) — ses valeurs ne vont pas à un \
                         agent en ligne ; rien n'est montré",
                        commun::nom_ou_id(m)
                    ),
                    Some(&format!("`ecran api voir {}{quoi}` (sans --valeurs) : la forme, sans valeur", m.id)),
                )
                .into();
            }
        }
        if let Some(n) = numero {
            let Some(x) = ech.iter().find(|x| x.numero == n) else {
                return pas_fait(
                    "api",
                    Code::Introuvable,
                    format!("la capture {} n'a pas d'échange n° {n} ({} en tout)", m.id, ech.len()),
                    Some(&format!("`ecran api voir {}` pour la liste", m.id)),
                )
                .into();
            };
            let mut env = lu(
                "api",
                format!("capture « {} », échange n° {n}", commun::nom_ou_id(m)),
                Some(commun::detail_texte(m, x, valeurs)),
            );
            if !valeurs {
                env.suite = Some("`--valeurs` pour des exemples de valeurs (les secrets restent masqués)".into());
            }
            return Sortie { env, donnees: Some(commun::detail_json(m, x)) };
        }
        let mut env = lu(
            "api",
            format!(
                "capture « {} » : {} échange(s), {} point(s) d'entrée{}",
                commun::nom_ou_id(m),
                ech.len(),
                commun::points(ech).len(),
                if en_cours { " (en cours)" } else { "" }
            ),
            Some(commun::resume_texte(m, ech, chemin, en_cours, valeurs)),
        );
        env.suite = Some(commun::suite_de(m, ech));
        Sortie {
            env,
            donnees: Some(json!({"capture": m, "en_cours": en_cours, "fichier": chemin, "points": commun::points_json(ech)})),
        }
    })
    .await;
    match r {
        Ok(s) | Err(s) => s,
    }
}

/// La demande d'un appel rejoué.
pub struct DemandeAppel<'a> {
    pub capture: Option<&'a str>,
    pub numero: usize,
    pub parametres: &'a [String],
    pub ecrire: bool,
    pub navigateur: Option<&'a str>,
    pub delai: Duration,
}

/// `relancer` : échéance de l'ouverture d'un onglet sur le site (le reste du délai va à l'appel).
const OUVERTURE_MAX: Duration = Duration::from_secs(15);
/// Ce qu'il faut encore à l'appel après l'ouverture d'un onglet ; en deçà, rien ne part.
const RESTE_MIN: Duration = Duration::from_millis(1500);

/// `ecran api appeler [ID] N [--param NOM=VALEUR]… [--ecrire]` : rejoue l'échange DANS un onglet du même site.
/// Les garde-fous du poste (réservation, STOP) sont contrôlés avant, par `service.rs`, et relus avant l'envoi.
pub async fn appeler(ctx: &Contexte, d: &DemandeAppel<'_>) -> Sortie {
    let v = "api";
    let n = d.numero;
    let trouve = avec_capture(ctx, d.capture, |m, ech, _, _| (m.clone(), ech.iter().find(|x| x.numero == n).cloned())).await;
    let (m, x) = match trouve {
        Ok((m, Some(x))) => (m, x),
        Ok((m, None)) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("la capture {} n'a pas d'échange n° {n}", m.id),
                Some(&format!("`ecran api voir {}` pour la liste", m.id)),
            )
            .into()
        }
        Err(s) => return s,
    };
    // Lot L2 : une connexion, un secret retiré à la capture, un site de santé ne se rejouent jamais (même --ecrire).
    if let Some(r) = jamais_rejoue(&x) {
        return pas_fait(v, Code::Usage, format!("{r} — rien n'est parti"), Some(SUITE_JAMAIS_REJOUE)).into();
    }
    if let Some((resume, suite)) = commun::refus_methode(&m, &x, d.ecrire) {
        return pas_fait(v, Code::Usage, resume, Some(&suite)).into();
    }
    if let Some(site) = site_sans_valeurs(ctx, &[&x.document, &x.url]) {
        return refus_sans_valeurs(&format!("la n° {n}"), &site, &format!("ecran api appeler {} {n} --vers DOSSIER", m.id));
    }
    rejouer(ctx, &m, &x, d.parametres, d.navigateur, d.delai, None).await
}

/// Pourquoi l'onglet ouvert pour un appel gardé ne sert pas : un refus ordinaire, ou l'onglet est arrivé sur une
/// autre origine (une page de connexion : la session est perdue, lot L1). Rendu aussitôt : sa taille ne pèse pas.
#[allow(clippy::large_enum_variant)]
enum Ouverture {
    Refus(Sortie),
    Ailleurs(String),
}

/// `relancer` quand aucun onglet du site n'est ouvert : un onglet est ouvert sur la RACINE de l'origine (jamais la
/// page d'où partait l'échange : son adresse peut porter des valeurs, et la recharger peut refaire une action ; le
/// `fetch` n'a besoin que d'une page de la même origine), son chargement attendu (15 s au plus : `readyState`
/// complet deux fois de suite sur la même adresse), puis relu : il doit être resté sur le site. `Err` : le refus —
/// l'appel n'est pas parti.
async fn ouvrir_sur_le_site(port: u16, adresse: &str, origine: &str, echeance: Instant) -> Result<(Session, String), Ouverture> {
    let v = "api";
    let pas_pret = |m: String| -> Ouverture {
        Ouverture::Refus(
            pas_fait(
                v,
                Code::Introuvable,
                format!("aucun onglet de {origine} n'était ouvert ; celui ouvert sur {adresse} n'est pas prêt ({m}) — l'appel n'est pas parti"),
                Some("`ecran navigateur liste` pour voir ses onglets, puis relance ; `--delai S` plus long si le site est lent"),
            )
            .into(),
        )
    };
    let c = devtools::nouvel_onglet(port, adresse).await.map_err(pas_pret)?;
    let (s, _evts) = Session::ouvrir(&c.ws).await.map_err(pas_pret)?;
    let limite = echeance.min(Instant::now() + OUVERTURE_MAX);
    let mut precedent: Option<String> = None;
    let mut lue: Option<(String, String)> = None;
    loop {
        let r = s
            .appeler(
                "Runtime.evaluate",
                json!({"expression": "JSON.stringify([location.origin, document.readyState, location.href, document.title])",
                    "returnByValue": true, "silent": true}),
                Duration::from_millis(800),
            )
            .await;
        let a = r
            .ok()
            .and_then(|v| v["result"]["value"].as_str().and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()))
            .filter(|a| a.len() == 4);
        // Le document vide du tout début (« about:blank ») n'est pas la page demandée.
        if let Some(a) = a.filter(|a| a[2] != "about:blank") {
            if a[1] == "complete" && precedent.as_deref() == Some(a[2].as_str()) {
                lue = Some((a[0].to_lowercase(), a[3].clone()));
                break;
            }
            precedent = (a[1] == "complete").then(|| a[2].clone());
        }
        if Instant::now() + Duration::from_millis(150) >= limite {
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let Some((o, titre)) = lue else {
        return Err(pas_pret("chargement non terminé à l'échéance".into()));
    };
    if o != origine {
        // Arrivé ailleurs (une page de connexion) : la session est perdue (lot L1).
        return Err(Ouverture::Ailleurs(o));
    }
    if echeance.saturating_duration_since(Instant::now()) < RESTE_MIN {
        return Err(Ouverture::Refus(
            pas_fait(
                v,
                Code::Introuvable,
                format!("onglet ouvert sur {adresse} et chargé, mais le délai est écoulé — l'appel n'est pas parti"),
                Some("relance : l'onglet est ouvert maintenant ; `--delai S` plus long si le site est lent"),
            )
            .into(),
        ));
    }
    Ok((s, titre))
}

// ---------------------------------------------------------------------------------------------------------------
// La politesse et l'historique des relances (lot L1) : la logique est dans `ecran_commun::api`.

/// Un seul `fetch` rejoué à la fois sur le poste : tenu de la décision de la politesse jusqu'à ce que la réponse soit
/// notée ; relâché pendant une attente.
fn verrou_rejeu() -> &'static Mutex<()> {
    static V: OnceLock<Mutex<()>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(()))
}

fn horloge(ctx: &Contexte) -> politesse::Horloge {
    politesse::Horloge { epoch: epoch(), local: (ctx.local)() }
}

/// L'aléa de l'écart (0 à 300 ms), tiré une fois par relance.
fn alea_ms() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish() % (politesse::ALEA_MAX_MS + 1)
}

/// Attend son tour : le verrou du rejeu pris, et la politesse d'accord pour `origine`. `Err` : le refus, rien n'est
/// parti (pause, plafond du jour, ou une attente qui dépasserait l'échéance).
async fn tour_de_politesse(
    ctx: &Contexte,
    origine: &str,
    alea: u64,
    echeance: Instant,
) -> Result<tokio::sync::MutexGuard<'static, ()>, Sortie> {
    let v = "api";
    let racine = racine(&ctx.dossier);
    loop {
        let Ok(tour) = tokio::time::timeout_at(echeance, verrou_rejeu().lock()).await else {
            return Err(pas_fait(
                v,
                Code::Introuvable,
                "un autre appel rejoué est en cours (un seul à la fois) — rien n'est parti",
                Some("relance dans un instant ; `--delai S` plus long"),
            )
            .into());
        };
        let h = horloge(ctx);
        let d = politesse::decider(&politesse::lire_recale(&racine, h.epoch), origine, h.epoch, &h.jour(), alea);
        let attente = match &d {
            politesse::Decision::Partir => return Ok(tour),
            politesse::Decision::Attendre(ms) => Duration::from_millis(*ms),
            politesse::Decision::Refuser { .. } => Duration::MAX,
        };
        drop(tour);
        if attente == Duration::MAX || Instant::now() + attente + RESTE_MIN > echeance {
            let env = pas_fait(v, Code::Introuvable, politesse::refus_texte(origine, &d, &h), Some(&politesse::refus_suite(origine, &d)));
            let jusqu = match &d {
                politesse::Decision::Refuser { jusqu, .. } => *jusqu,
                _ => Some(h.epoch + attente.as_secs_f64()),
            };
            return Err(Sortie { env, donnees: Some(json!({"politesse": origine, "jusqu": jusqu, "verdict": null})) });
        }
        tokio::time::sleep(attente).await;
    }
}

/// Note l'appel parti dans le registre de politesse ; une preuve si le registre ne s'écrit pas.
fn noter_politesse(ctx: &Contexte, origine: &str, vd: &verdict::Verdict) -> Option<Preuve> {
    let h = horloge(ctx);
    politesse::avec(&racine(&ctx.dossier), |r| politesse::noter(r, origine, vd, h.epoch, &h.jour()))
        .err()
        .map(|m| Preuve::new("politesse", format!("registre non écrit : {}", commun::court(&m, 160))))
}

/// Ce que l'historique garde d'une relance : la capture, l'appel, ses paramètres (NOMS) et l'onglet ouvert.
struct Relance<'a> {
    m: &'a Meta,
    x: &'a Echange,
    garde: Option<&'a Garde>,
    parametres: &'a [String],
    ouvert: bool,
}

/// La ligne de l'historique de la capture (aucune valeur) ; une preuve si elle ne s'écrit pas.
fn noter_historique(ctx: &Contexte, q: &Relance<'_>, vd: &verdict::Verdict, r: Option<&commun::Resultat>) -> Option<Preuve> {
    let l = historique::Ligne {
        ts: (ctx.local)(),
        par: ctx.lecteur.clone(),
        appel: q.garde.map(|g| g.nom.clone()),
        numero: q.x.numero,
        methode: q.x.methode.clone(),
        params: historique::noms(q.parametres),
        verdict: vd.etat.nom().to_string(),
        statut: r.map(|r| r.statut).unwrap_or(0),
        octets: r.map(|r| r.taille).unwrap_or(0),
        ms: r.map(|r| r.ms).unwrap_or(0),
        onglet_ouvert: q.ouvert,
    };
    historique::ajouter(&racine(&ctx.dossier), &q.m.id, &l)
        .err()
        .map(|m| Preuve::new("historique", format!("relance non notée : {}", commun::court(&m, 160))))
}

/// Les données d'un verdict sans réponse du site (échec du `fetch`, onglet arrivé ailleurs).
fn donnees_sans_reponse(m: &Meta, x: &Echange, vd: &verdict::Verdict, onglet: Value) -> Value {
    let mut d = json!({"capture": m.id, "numero": x.numero, "methode": x.methode, "onglet": onglet});
    if let (Some(o), Value::Object(w)) = (d.as_object_mut(), vd.donnees()) {
        o.extend(w);
    }
    d
}

/// Rejoue l'échange `x` de la capture `m` DANS un onglet du même site, paramètres appliqués : `appeler`, et
/// `relancer` (`garde` : l'appel gardé ; s'il n'y a aucun onglet du site dans le navigateur, un onglet y est ouvert).
/// Le refus de la méthode (`--ecrire`) est jugé avant, par l'appelant ; STOP et réservation, à l'entrée par
/// `service.rs`, puis relus (`ctx.controle`) avant d'ouvrir un onglet et avant l'envoi.
async fn rejouer(
    ctx: &Contexte,
    m: &Meta,
    x: &Echange,
    parametres: &[String],
    navigateur: Option<&str>,
    delai: Duration,
    garde: Option<&Garde>,
) -> Sortie {
    let v = "api";
    let n = x.numero;
    let echeance = Instant::now() + delai;
    // lot L4 : les dates vivantes (`--param du=@aujourdhui-30j`), au jour de la plateforme, dans le format capturé.
    let parametres = &match commun::plage::resoudre(parametres, x, &horloge_des_dates(ctx)) {
        Ok(p) => p,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est parti"), None).into(),
    };
    let appel = match commun::preparer_appel(x, parametres) {
        Ok(a) => a,
        Err(raison) => return pas_fait(v, Code::Usage, raison, None).into(),
    };
    // Relancer « quand tu veux » : sans navigateur d'agent, rien à rouvrir — le dire, avec la suite.
    if let Some(g) = garde {
        if navigateur.is_none() && navigateur::vivants(&ctx.dossier).await.is_empty() {
            return pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "aucun navigateur d'agent n'est ouvert : l'appel gardé « {} » part d'un onglet de {} dans TON navigateur — rien n'est parti",
                    g.nom, appel.origine
                ),
                Some(&format!(
                    "`ecran navigateur ouvrir {}/` (le profil « pilote » garde la session du site d'un jour à l'autre), puis relance",
                    appel.origine
                )),
            )
            .into();
        }
    }
    // Ce qui est rejoué : la n° N d'une capture, ou l'appel gardé (et l'onglet ouvert pour lui).
    let qui = match garde {
        Some(g) => format!("appel gardé « {} »", g.nom),
        None => format!("n° {n}"),
    };
    // Le navigateur : un navigateur d'agent DU PROFIL de la capture (la session du site vit dans le profil ; deux
    // navigateurs connectés au même site, et la relance partirait du mauvais compte) — celui de la capture s'il est
    // encore là, sinon celui de ce profil, sinon refusé.
    let attendu = commun::profil_attendu(garde, m);
    let vivants = navigateur::vivants(&ctx.dossier).await;
    let port_capture = vivants
        .iter()
        .find(|e| e.port == m.port && attendu.is_none_or(|p| e.profil == p))
        .map(|e| e.port.to_string())
        .or_else(|| attendu.filter(|p| vivants.iter().any(|e| e.profil == *p)).map(str::to_string));
    if navigateur.is_none() && port_capture.is_none() && !vivants.is_empty() {
        if let Some(p) = attendu {
            let (resume, suite) = commun::refus_profil(&qui, p, &appel.origine, None);
            return pas_fait(v, Code::Introuvable, resume, Some(&suite)).into();
        }
    }
    let demande = navigateur.or(port_capture.as_deref());
    let nav = match navigateur::choisir(&ctx.dossier, demande, &ctx.lecteur).await {
        Ok(n) => n,
        Err(r) => return refus(v, r).into(),
    };
    if let Some(p) = attendu.filter(|p| nav.profil != *p) {
        let (resume, suite) = commun::refus_profil(&qui, p, &appel.origine, Some(&nav.nom()));
        return pas_fait(v, Code::Introuvable, resume, Some(&suite)).into();
    }
    // Lot L1 : un jeton d'accès capturé déjà périmé ne part pas (le site n'est pas touché, la politesse ne compte rien).
    let h = horloge(ctx);
    if let Some(exp) = verdict::jeton_expire(x, &h) {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("{qui} : le jeton d'accès capturé a expiré à {} — rien n'est parti", h.quand(exp)),
            Some("refais une capture courte juste avant de relancer (`ecran api capturer`), puis `ecran api garder NOM N --remplacer`"),
        )
        .into();
    }
    // La politesse : son tour (un seul rejeu à la fois sur le poste), l'écart d'1 s, les pauses ; AVANT tout geste
    // vers le site (ouvrir un onglet en est un).
    let cle = commun::origine(&appel.url);
    let alea = alea_ms();
    let mut tour = match tour_de_politesse(ctx, &cle, alea, echeance).await {
        Ok(t) => Some(t),
        Err(s) => return s,
    };
    // L'onglet : de la même origine que la page d'où partait l'échange (ses cookies, sa politique).
    let cibles = devtools::cibles(nav.port).await.unwrap_or_default();
    let mut candidats: Vec<&devtools::Cible> = cibles.iter().filter(|c| commun::origine(&c.url) == appel.origine).collect();
    candidats.sort_by_key(|c| c.genre != "page");
    let mut ouvert: Option<String> = None;
    let (session, titre) = match (candidats.first(), garde) {
        (Some(cible), _) => match Session::ouvrir(&cible.ws).await {
            Ok((s, _evts)) => (s, cible.titre.clone()),
            Err(m) => return pas_fait(v, Code::Introuvable, format!("onglet injoignable : {m} — rien n'est parti"), None).into(),
        },
        (None, Some(g)) => {
            // `echange_garde` a vérifié que l'origine gardée est celle de l'échange (donc de l'appel).
            let adresse = g.adresse_d_ouverture();
            // Ouvrir un onglet est déjà un geste : STOP relu.
            if let Err((code, m)) = relire_gardes(ctx).await {
                return pas_fait(v, code, m, None).into();
            }
            match ouvrir_sur_le_site(nav.port, &adresse, &appel.origine, echeance).await {
                Ok(x) => {
                    ouvert = Some(adresse);
                    x
                }
                Err(Ouverture::Refus(s)) => return s,
                Err(Ouverture::Ailleurs(arrivee)) => {
                    // Le site a été touché (la page de l'onglet) : la politesse le compte ; l'appel n'est pas parti.
                    let vd = verdict::onglet_ailleurs(x, &arrivee);
                    let mut env = pas_fait(v, Code::Introuvable, format!("{qui} : {}", vd.resume()), Some(&vd.suite));
                    env.preuves.extend(noter_politesse(ctx, &cle, &vd));
                    drop(tour);
                    let mut donnees = donnees_sans_reponse(m, x, &vd, Value::Null);
                    if let Some(o) = donnees.as_object_mut() {
                        o.insert("appel".into(), json!(g.nom));
                        o.insert("onglet_ouvert".into(), json!(true));
                        o.insert("navigateur".into(), json!(nav.port)); // lot L5 : une relance automatique referme son onglet
                    }
                    return Sortie { env, donnees: Some(donnees) };
                }
            }
        }
        (None, None) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "aucun onglet de {} n'est ouvert dans le {} : l'appel doit partir d'une page du site — rien n'est parti",
                    appel.origine,
                    nav.nom()
                ),
                Some(&format!("`ecran navigateur ouvrir {}/`, puis relance", appel.origine)),
            )
            .into()
        }
    };
    // STOP relu à l'instant de l'envoi : l'ouverture de l'onglet a pu durer jusqu'à 15 s.
    if let Err((code, m)) = relire_gardes(ctx).await {
        let quoi = match &ouvert {
            Some(a) => format!("l'onglet ouvert sur {a} reste ouvert, l'appel n'est pas parti"),
            None => "l'appel n'est pas parti".to_string(),
        };
        let m = if m.contains("rien n'est exécuté") {
            m.replace("rien n'est exécuté", &quoi)
        } else {
            format!("{m} — {quoi}")
        };
        return pas_fait(v, code, m, None).into();
    }
    // Le `fetch`, jugé (lot L1) ; une lecture limitée par un `Retry-After` court est réessayée UNE fois, verrou du
    // rejeu relâché pendant l'attente.
    let q = Relance { m, x, garde, parametres, ouvert: ouvert.is_some() };
    let mut notes: Vec<Preuve> = vec![];
    let mut premier: Option<(u64, u64)> = None;
    let (r, vd) = loop {
        let reste = echeance.saturating_duration_since(Instant::now()).max(Duration::from_millis(500));
        let res = session
            .appeler(
                "Runtime.evaluate",
                json!({"expression": commun::expression_appel(&appel), "awaitPromise": true, "returnByValue": true}),
                reste,
            )
            .await;
        let res = match res {
            Ok(res) => res,
            Err(m) => {
                let mut env = non_conforme(
                    v,
                    format!("{qui} : l'appel n'a pas rendu de réponse : {m}"),
                    "Runtime.evaluate (fetch du navigateur)",
                    Effet::EnvoyeNonVerifie,
                    "la requête est peut-être partie : relis le site avant de relancer",
                );
                env.livraison = Livraison::PeutEtreEnvoye;
                env.preuves.extend(notes);
                return env.into();
            }
        };
        if let Some(ex) = res.get("exceptionDetails") {
            let m = ex["exception"]["description"].as_str().or(ex["text"].as_str()).unwrap_or("exception");
            let mut env = pas_fait(v, Code::Introuvable, format!("la page a refusé le script de l'appel : {}", commun::court(m, 160)), None);
            // lot L8 : hors lecture sûre, l'appel a pu partir avant l'exception (corps de la réponse coupé) : peut-être parti, jamais rejoué
            if commun::plage::lecture_sure(x).is_err() { (env.livraison, env.effet) = (Livraison::PeutEtreEnvoye, Effet::EnvoyeNonVerifie); }
            return env.into();
        }
        let r = match commun::lire_resultat(&res["result"]["value"]) {
            Ok(r) => r,
            Err(raison) => break (None, verdict::juger_echec(x, &raison)),
        };
        let vd = verdict::juger(x, &r, &horloge(ctx));
        let Some(s) = politesse::reessai(&vd, &x.methode, premier.is_some()) else {
            break (Some(r), vd);
        };
        // Assez de temps pour attendre puis rejouer ? Sinon, la limite est rendue telle quelle.
        let attente = Duration::from_secs(s) + Duration::from_millis(politesse::ALEA_MAX_MS);
        if Instant::now() + attente + RESTE_MIN > echeance {
            break (Some(r), vd);
        }
        notes.extend(noter_politesse(ctx, &cle, &vd));
        drop(tour.take());
        match tour_de_politesse(ctx, &cle, alea, echeance).await {
            Ok(t) => tour = Some(t),
            // L'échéance a manqué entre-temps : la limite du premier essai, telle quelle (déjà notée).
            Err(_) => break (Some(r), vd),
        }
        if let Err((code, msg)) = relire_gardes(ctx).await {
            notes.extend(noter_historique(ctx, &q, &vd, Some(&r)));
            let mut env = pas_fait(v, code, format!("{msg} — le premier essai a reçu {} ; le second n'est pas parti", r.statut), None);
            env.preuves.extend(notes);
            return env.into();
        }
        premier = Some((r.statut, s));
    };
    // La politesse note chaque appel parti (sauf la limite d'un premier essai, déjà notée si le second n'a pas pu
    // partir) ; l'historique, une ligne par relance.
    if tour.is_some() {
        notes.extend(noter_politesse(ctx, &cle, &vd));
    }
    notes.extend(noter_historique(ctx, &q, &vd, r.as_ref()));
    drop(tour);
    let titre: String = titre.chars().take(50).collect();
    let par = "Runtime.evaluate (fetch du navigateur)";
    let dans = match &ouvert {
        Some(a) => format!("dans l'onglet « {titre} », ouvert sur {a} (aucun onglet du site n'était ouvert)"),
        None => format!("dans l'onglet « {titre} »"),
    };
    let verbe_fait = if garde.is_some() { "relancé" } else { "rejouée" };
    let Some(r) = r else {
        // Le `fetch` a échoué dans la page : une lecture n'a rien pu modifier ; une écriture est peut-être partie.
        let mut env = non_conforme(
            v,
            format!("{qui} : {}", vd.resume()),
            par,
            if vd.lecture { Effet::SansEffetProbable } else { Effet::EnvoyeNonVerifie },
            &vd.suite,
        );
        if !vd.lecture {
            env.livraison = Livraison::PeutEtreEnvoye;
        }
        env.preuves.extend(notes);
        return Sortie { env, donnees: Some(donnees_sans_reponse(m, x, &vd, json!(titre))) };
    };
    let mut env = if vd.conforme() {
        let mut env = fait(v, format!("{qui} {verbe_fait} {dans} : {}", commun::quoi(x)), par, vec![Preuve::new("relu", r.detail())]);
        if !vd.raison.is_empty() {
            env.preuves.push(Preuve::new("note", vd.raison.clone()));
        }
        // La réponse s'affiche quand elle est conforme (sinon : `--json`, qui la garde).
        env.lu = Some(r.lu());
        env
    } else {
        let mut env = non_conforme(v, format!("{qui} {verbe_fait} {dans} : {}", vd.resume()), par, Effet::SansEffetProbable, &vd.suite);
        env.preuves = vec![Preuve::new("relu", r.detail())];
        env
    };
    if let Some((statut, s)) = premier {
        env.preuves.push(Preuve::new("politesse", format!("premier essai : {statut}, Retry-After {s} s attendu, puis un seul nouvel essai")));
    }
    if let Some(a) = &ouvert {
        env.preuves.push(Preuve::new("onglet", format!("onglet ouvert sur {a}, chargé, resté sur le site")));
    }
    env.preuves.extend(notes);
    let mut donnees = r.donnees(m, x, json!(titre), &vd);
    if let (Some(g), Some(o)) = (garde, donnees.as_object_mut()) {
        o.insert("appel".into(), json!(g.nom));
        o.insert("onglet_ouvert".into(), json!(ouvert.is_some()));
        o.insert("champs".into(), json!(g.champs)); // lot L3 : extraits par la commande si `relancer` n'a pas de --champ
        o.insert("navigateur".into(), json!(nav.port)); // lot L5 : une relance automatique referme son onglet
    }
    Sortie { env, donnees: Some(donnees) }
}

// ---------------------------------------------------------------------------------------------------------------
// Garder un appel, le relancer quand on veut, l'oublier (03/12/2026). La logique est dans `ecran_commun::api`.

/// `ecran api garder NOM [ID] N [--param NOM=VALEUR]… [--remplacer]`.
pub struct DemandeGarde<'a> {
    pub nom: Option<&'a str>,
    pub capture: Option<&'a str>,
    pub numero: Option<usize>,
    pub parametres: &'a [String],
    pub remplacer: bool,
    /// `--champ CHEMIN` : extraits à chaque relance par la commande (lot L3).
    pub champs: &'a [String],
}

/// `ecran api garder …` : rien n'est envoyé au site ; le fichier de l'appel est écrit (privé), puis relu.
pub async fn garder(ctx: &Contexte, d: &DemandeGarde<'_>) -> Sortie {
    let v = "api";
    let (Some(nom), Some(n)) = (d.nom, d.numero) else {
        return pas_fait(
            v,
            Code::Usage,
            "api garder NOM [ID] N : le nom de l'appel et le numéro de l'échange",
            Some("`ecran api voir` pour les numéros"),
        )
        .into();
    };
    let racine = racine(&ctx.dossier);
    let motif = commun::motif_utile(d.capture);
    // Une capture en cours n'est pas encore écrite : un appel gardé se relit dans une capture ÉCRITE.
    if let Some(x) = active().lock().await.as_ref() {
        let m = x.cap.lock().await.releve.meta.clone();
        if commun::designe(&m, motif) {
            return pas_fait(
                v,
                Code::Usage,
                format!(
                    "la capture « {} » ({}) est en cours : un appel se garde depuis une capture ÉCRITE — rien n'est gardé",
                    commun::nom_ou_id(&m),
                    m.id
                ),
                Some(&format!("`ecran api arreter`, puis `ecran api garder {nom} {} {n}`", m.id)),
            )
            .into();
        }
    }
    let (m, ech, _) = match commun::lire(&racine, motif) {
        Ok(x) => x,
        Err(raison) => return pas_fait(v, Code::Introuvable, raison, Some("`ecran api liste` pour les captures écrites")).into(),
    };
    let Some(x) = ech.iter().find(|x| x.numero == n) else {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("la capture {} n'a pas d'échange n° {n} ({} en tout) — rien n'est gardé", m.id, ech.len()),
            Some(&format!("`ecran api voir {}` pour la liste", m.id)),
        )
        .into();
    };
    // Lot L2 : ce qui ne se rejoue jamais ne se garde pas ; un secret ne se garde pas en paramètre.
    let secret = commun::lire_parametres(d.parametres).and_then(|p| commun::caviardage::refus_parametres(x, &p)).err();
    if let Some(r) = jamais_rejoue(x).or(secret) {
        return pas_fait(v, Code::Usage, format!("{r} — rien n'est gardé"), None).into();
    }
    let mut g = match commun::nouvelle_garde(nom, &m, x, d.parametres, &ctx.lecteur, &(ctx.local)()) {
        Ok(g) => g,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into(),
    };
    // lot L3 : les champs à extraire à chaque relance (`--champ`), relus.
    if let Err(raison) = commun::chemin::garder_champs(&mut g, d.champs) {
        return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into();
    }
    // lot L4 : dates vivantes gardées vérifiées ; avis (une date qui vaut le jour de la capture, un GET à l'allure
    // d'une action).
    let avis = match commun::plage::juger_garde(x, &g.parametres, &m.debut_local, &horloge_des_dates(ctx)) {
        Ok(a) => a,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into(),
    };
    let (chemin, remplace) = match commun::ecrire_garde(&racine, &g, d.remplacer) {
        Ok(x) => x,
        Err(r) => return pas_fait(v, if r.usage { Code::Usage } else { Code::Introuvable }, r.raison, None).into(),
    };
    if commun::lire_garde(&racine, &g.nom).as_ref() != Ok(&g) {
        return pas_fait(v, Code::Introuvable, format!("appel « {} » écrit mais pas relu tel quel ({})", g.nom, chemin.display()), None)
            .into();
    }
    let noms = g.noms();
    let mut env = lu(
        v,
        format!(
            "appel « {} » gardé{} : {} {} (n° {} de la capture {}) · paramètres gardés : {}",
            g.nom,
            if remplace { " (l'ancien est remplacé)" } else { "" },
            g.methode,
            g.modele,
            g.numero,
            g.capture,
            if noms.is_empty() { "aucun".to_string() } else { noms.join(", ") }
        ),
        None,
    );
    env.preuves = vec![Preuve::new("relu", format!("écrit et relu : {}", chemin.display()))];
    if !g.champs.is_empty() {
        env.preuves.push(Preuve::new("champs", format!("extraits à chaque relance : {}", g.champs.join(", ")))); // lot L3
    }
    env.suite = Some(format!(
        "`ecran api relancer {} [--param NOM=VALEUR]…` quand tu veux{}{}",
        g.nom,
        if commun::est_lecture(&g.methode) { String::new() } else { format!(" — c'est un {} : --ecrire à CHAQUE relance", g.methode) },
        avis.map(|a| format!(" — ⚠ {a}")).unwrap_or_default() // lot L4
    ));
    Sortie { env, donnees: Some(json!({"appel": commun::ligne_garde_json(&g, true), "fichier": chemin, "remplace": remplace})) }
}

/// `ecran api relancer NOM [--param NOM=VALEUR]… [--ecrire] [--navigateur P] [--delai S]`.
pub struct DemandeRelance<'a> {
    pub nom: Option<&'a str>,
    pub parametres: &'a [String],
    pub ecrire: bool,
    pub navigateur: Option<&'a str>,
    pub delai: Duration,
}

/// `ecran api relancer …` : l'appel gardé, relu dans sa capture, rejoué comme `appeler` (paramètres gardés, puis
/// donnés, qui priment). Les garde-fous du poste (réservation, STOP) sont contrôlés avant, par `service.rs`, et relus
/// avant d'ouvrir un onglet et avant l'envoi.
pub async fn relancer(ctx: &Contexte, d: &DemandeRelance<'_>) -> Sortie {
    let v = "api";
    let Some(nom) = d.nom else {
        return pas_fait(v, Code::Usage, "api relancer NOM : le nom de l'appel gardé manque", Some("`ecran api liste`")).into();
    };
    let racine = racine(&ctx.dossier);
    let g = match commun::lire_garde(&racine, nom) {
        Ok(g) => g,
        Err(raison) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("{raison} — rien n'est parti"),
                Some("`ecran api liste` pour les appels gardés ; `ecran api garder NOM [ID] N` pour en garder un"),
            )
            .into()
        }
    };
    // Hors lecture : --ecrire, à chaque relance (jamais gardé).
    if let Some((resume, suite)) = commun::refus_relance(&g, d.ecrire) {
        return pas_fait(v, Code::Usage, resume, Some(&suite)).into();
    }
    let (m, x) = match commun::echange_garde(&racine, &g) {
        Ok(x) => x,
        Err(Perdu::Efface) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("l'appel gardé « {} » se relit dans la capture {}, qui a été effacée — rien n'est parti", g.nom, g.capture),
                Some(&format!(
                    "refais une capture (`ecran api capturer`), puis `ecran api garder {} N --remplacer` ; ou `ecran api oublier {}`",
                    g.nom, g.nom
                )),
            )
            .into()
        }
        Err(Perdu::Change(raison)) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("l'appel gardé « {} » ne se retrouve plus dans sa capture : {raison} — rien n'est parti", g.nom),
                Some(&format!("`ecran api voir {}`, puis `ecran api garder {} N --remplacer`", g.capture, g.nom)),
            )
            .into()
        }
    };
    // Lot L2 : un appel gardé avant ce lot peut viser une connexion ou un site de santé : il ne part pas.
    if let Some(r) = jamais_rejoue(&x) {
        return pas_fait(v, Code::Usage, format!("appel gardé « {} » : {r} — rien n'est parti", g.nom), None).into();
    }
    if let Some(site) = site_sans_valeurs(ctx, &[&format!("{}/", g.origine), &x.document, &x.url]) {
        let vers = format!("ecran api relancer {} --vers DOSSIER", g.nom);
        return refus_sans_valeurs(&format!("l'appel gardé « {} »", g.nom), &site, &vers);
    }
    let parametres = match commun::fusionner(&g.parametres, d.parametres) {
        Ok(p) => p,
        Err(raison) => return pas_fait(v, Code::Usage, raison, None).into(),
    };
    rejouer(ctx, &m, &x, &parametres, d.navigateur, d.delai, Some(&g)).await
}

/// `ecran api oublier NOM` : rien n'est envoyé au site ; le fichier de l'appel est effacé, relu absent.
pub async fn oublier(ctx: &Contexte, nom: Option<&str>) -> Sortie {
    let v = "api";
    let Some(nom) = nom else {
        return pas_fait(v, Code::Usage, "api oublier NOM : le nom de l'appel gardé manque", Some("`ecran api liste`")).into();
    };
    let racine = racine(&ctx.dossier);
    let g = match commun::oublier(&racine, nom) {
        Ok(g) => g,
        Err(raison) => return pas_fait(v, Code::Introuvable, raison, Some("`ecran api liste` pour les appels gardés")).into(),
    };
    if commun::lire_garde(&racine, nom).is_ok() {
        return pas_fait(v, Code::Introuvable, format!("appel « {} » : effacé, mais encore relu sur le disque", g.nom), None).into();
    }
    let mut env = lu(v, format!("appel « {} » oublié ({} {})", g.nom, g.methode, g.modele), None);
    env.preuves = vec![Preuve::new("relu", "son fichier est effacé (relu absent)")];
    env.suite = Some(format!("la capture {} reste (`ecran api liste`)", g.capture));
    Sortie { env, donnees: Some(json!({"oublie": g.nom, "capture": g.capture})) }
}

/// `ecran api politesse [SITE] [--reprendre]` (lot L1) : l'état de politesse des sites appelés (lecture : rien n'est
/// envoyé) ; `--reprendre` lève la pause des origines du SITE (exigé). La commande refuse `--reprendre` à un agent
/// (`politesse.rs`) : seul l'utilisateur, à son terminal, lève une pause anti-robot. Rend aussi ce qu'il faut
/// journaliser (les origines levées).
pub fn politesse_des_sites(ctx: &Contexte, motif: Option<&str>, reprendre: bool) -> (Sortie, Vec<String>) {
    let v = "api";
    let racine = racine(&ctx.dossier);
    let h = horloge(ctx);
    let motif = motif.map(str::trim).filter(|m| !m.is_empty());
    if reprendre {
        let Some(m) = motif else {
            let s = pas_fait(v, Code::Usage, "api politesse SITE --reprendre : le site à reprendre manque", Some("`ecran api politesse`"));
            return (s.into(), vec![]);
        };
        if politesse::choisies(&politesse::lire(&racine), Some(m)).is_empty() {
            let s = pas_fait(
                v,
                Code::Introuvable,
                format!("aucun site appelé ne correspond à « {m} » : rien à reprendre"),
                Some("`ecran api politesse` pour l'état des sites"),
            );
            return (s.into(), vec![]);
        }
        let levees = match politesse::avec(&racine, |r| politesse::reprendre(r, m, h.epoch)) {
            Ok(l) => l,
            Err(x) => return (pas_fait(v, Code::Introuvable, format!("registre de politesse non écrit : {x}"), None).into(), vec![]),
        };
        // Relu sur le disque : la preuve.
        let relu = politesse::lire(&racine);
        if politesse::choisies(&relu, Some(m)).iter().any(|(_, o)| o.pause_jusqu.is_some_and(|p| p > h.epoch)) {
            return (pas_fait(v, Code::Introuvable, format!("pause levée sur {m}, mais encore relue"), None).into(), levees);
        }
        let resume = if levees.is_empty() {
            format!("aucune pause en cours sur {m} : rien à lever (compteur d'échecs remis à zéro)")
        } else {
            format!("pause levée : {}", levees.join(", "))
        };
        let mut env = lu(v, resume, None);
        env.preuves = vec![Preuve::new("relu", format!("{} relu : aucune pause sur {m}", politesse::FICHIER))];
        env.suite = Some("les règles restent : 1 s entre deux appels, 300 par jour ; un nouveau refus anti-robot remet 24 h de pause".into());
        return (Sortie { env, donnees: Some(json!({"levees": levees})) }, levees);
    }
    let r = politesse::lire(&racine);
    let choisies = politesse::choisies(&r, motif);
    let lignes: Vec<String> = choisies.iter().map(|(o, x)| politesse::ligne(o, x, &h)).collect();
    let pauses = choisies.iter().filter(|(_, x)| x.pause_jusqu.is_some_and(|p| p > h.epoch)).count();
    let resume = match (choisies.len(), motif) {
        (0, Some(m)) => format!("aucun site appelé ne correspond à « {m} »"),
        (0, None) => "aucun site appelé par un rejeu".to_string(),
        (n, _) => format!("{n} site(s), {pauses} en pause"),
    };
    let mut env = lu(v, resume, (!lignes.is_empty()).then(|| lignes.join("\n")));
    if pauses > 0 {
        env.suite = Some("une pause anti-robot ne se lève qu'au terminal de l'utilisateur : `ecran api politesse SITE --reprendre`".into());
    }
    let origines: Vec<Value> = choisies.iter().map(|(o, x)| politesse::ligne_json(o, x, &h)).collect();
    (Sortie { env, donnees: Some(json!({"origines": origines})) }, vec![])
}

/// Une capture tourne-t-elle ? (`ecran etat`, `/sante`).
pub async fn en_cours() -> Option<String> {
    let a = active().lock().await;
    let x = a.as_ref()?;
    let m = x.cap.lock().await.releve.meta.clone();
    Some(format!("capture « {} » en cours sur le navigateur {}", commun::nom_ou_id(&m), m.port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_essai() -> String {
        commun::iso_utc(epoch()).chars().take(19).collect()
    }

    /// De bout en bout contre un VRAI Chrome (hors Windows aussi) : lancé par le banc Linux de la v3, qui fournit la
    /// boutique locale, deux Chrome sur un écran virtuel (l'un inscrit au registre, l'autre non) et le dossier d'état.
    /// Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_avec_chrome() {
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = |route: &str| -> Vec<Value> {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| v["route"] == route)
                .collect()
        };
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: local_essai, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };

        // Un navigateur qui répond mais n'est pas au registre (« celui de l'utilisateur ») : refusé.
        if let Ok(p) = std::env::var("ECRAN_ESSAI_PORT_AUTRE") {
            let s = capturer(&ctx, Some("x"), Some(&p), &[]).await;
            assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        }

        let s = capturer(&ctx, Some("boutique"), None, &[]).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {} {:?}", s.env.resume, s.env.suite);
        let s2 = capturer(&ctx, Some("autre"), None, &[]).await;
        assert_eq!(s2.env.code_sortie, Code::Usage, "une seule capture à la fois");

        // L'onglet recharge la boutique : la page cherche « doliprane » (fetch avec jeton anti-CSRF).
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let page = devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.starts_with(&boutique)).expect("onglet");
        let (sess, _e) = Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu("/api/produits").len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = Instant::now() + Duration::from_secs(10);
        while recu("/api/produits").len() == avant && Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Puis le bouton « Ajouter au panier » (un POST JSON).
        sess.appeler("Runtime.evaluate", json!({"expression": "ajouter()", "awaitPromise": true}), Duration::from_secs(5))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;

        let v = voir(&ctx, None, None, false).await;
        assert!(v.env.lu.as_deref().unwrap_or("").contains("/api/produits"), "voir en cours : {:?}", v.env.lu);

        let s = arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let har = s.donnees.as_ref().unwrap()["har"].as_str().unwrap().to_string();
        let texte = std::fs::read_to_string(&har).unwrap();
        assert!(!texte.contains("sess-banc-7f3a9c"), "aucun cookie dans le HAR");
        let h: Value = serde_json::from_str(&texte).unwrap();
        let urls: Vec<&str> = h["log"]["entries"].as_array().unwrap().iter().filter_map(|x| x["request"]["url"].as_str()).collect();
        assert!(!urls.iter().any(|u| u.ends_with("/logo.png")), "image écartée : {urls:?}");
        assert!(urls.iter().any(|u| u.contains("/api/produits")) && urls.iter().any(|u| u.contains("/api/panier")), "{urls:?}");

        let v = voir(&ctx, Some("boutique"), None, false).await;
        let carte = v.env.lu.clone().unwrap_or_default();
        assert!(carte.contains("paramètres : q, page"), "{carte}");
        assert!(carte.contains("JSON {cip: texte, quantite: nombre}"), "{carte}");
        assert!(!carte.to_lowercase().contains("doliprane"), "aucune valeur sans --valeurs : {carte}");
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let num = |meth: &str, modele: &str| {
            points
                .iter()
                .find(|p| p["methode"] == meth && p["modele"] == modele)
                .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
                .expect("point d'entrée") as usize
        };
        let (n_get, n_post) = (num("GET", "/api/produits"), num("POST", "/api/panier"));

        let params = vec!["q=ibuprofene".to_string()];
        let d = DemandeAppel { capture: Some("boutique"), numero: n_get, parametres: &params, ecrire: false, navigateur: None, delai: Duration::from_secs(15) };
        let s = appeler(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "appeler : {} {:?}", s.env.resume, s.env.lu);
        assert!(s.env.lu.as_deref().unwrap_or("").contains("Ibuprofène 400 mg"));
        let der = recu("/api/produits");
        let der = der.last().unwrap();
        assert_eq!(der["q"], "ibuprofene");
        assert_eq!(der["cookie"], true, "le rejeu porte la session du navigateur");
        assert_eq!(der["csrf"], true);

        let paniers = recu("/api/panier").len();
        let params = vec!["quantite=3".to_string()];
        let d = DemandeAppel { capture: Some("boutique"), numero: n_post, parametres: &params, ecrire: false, navigateur: None, delai: Duration::from_secs(15) };
        let s = appeler(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "un POST sans --ecrire ne part pas");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/api/panier").len(), paniers);
        let d = DemandeAppel { ecrire: true, ..d };
        let s = appeler(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "POST --ecrire : {}", s.env.resume);
        assert_eq!(recu("/api/panier").last().unwrap()["quantite"], 3);

        let l = liste(&ctx).await;
        assert!(l.env.lu.unwrap_or_default().contains("boutique"));

        garder_relancer_oublier(&ctx, &boutique, &recu, n_get, n_post).await;
    }

    /// Lot L1, de bout en bout contre un VRAI Chrome (hors Windows aussi), lancé par le banc Linux de la v3 comme
    /// `bout_en_bout_avec_chrome` : la boutique y a les routes de `tests/banc/outils/boutique_rejeu.py` (/compte,
    /// /api/compte, /connexion, /test/defi…). Jamais de ✓ sur une page de connexion, aucun GET /connexion, anti-robot
    /// en pause, historique et liste. Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_verdict() {
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = |route: &str| -> Vec<Value> {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| v["route"] == route)
                .collect()
        };
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        let regler = |chemin: &'static str| async move {
            devtools::http(port_boutique, "GET", chemin, Duration::from_secs(3)).await.expect(chemin);
        };
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: local_essai, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        regler("/test/remettre").await;

        // La capture : un onglet sur la page du compte (rechargé : ses premières requêtes sont vues).
        let s = capturer(&ctx, Some("verdict"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {} {:?}", s.env.resume, s.env.suite);
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let c = devtools::nouvel_onglet(nav.port, &format!("{boutique}/compte")).await.expect("onglet du compte");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (sess, _e) = Session::ouvrir(&c.ws).await.unwrap();
        let avant = recu("/api/jeton").len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = Instant::now() + Duration::from_secs(15);
        let fichiers = recu("/fichiers/attestation.pdf").len();
        while (recu("/api/jeton").len() < avant + 2 || recu("/fichiers/attestation.pdf").len() <= fichiers) && Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let s = arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let v = voir(&ctx, Some("verdict"), None, false).await;
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let numero = |modele: &str| {
            points
                .iter()
                .find(|p| p["methode"] == "GET" && p["modele"] == modele)
                .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
                .unwrap_or_else(|| panic!("GET {modele} capturé")) as usize
        };
        for (nom, modele) in [("compte", "/api/compte"), ("attestation", "/api/attestation")] {
            let d = DemandeGarde { nom: Some(nom), capture: Some("verdict"), numero: Some(numero(modele)), parametres: &[], remplacer: true, champs: &[] };
            assert_eq!(garder(&ctx, &d).await.env.code_sortie, Code::Succes, "garder {nom}");
        }
        let c_ref = &ctx;
        let relancer_nom = move |nom: &'static str| async move {
            let d = DemandeRelance { nom: Some(nom), parametres: &[], ecrire: false, navigateur: None, delai: Duration::from_secs(20) };
            relancer(c_ref, &d).await
        };
        let relancer_ = move || relancer_nom("compte");

        // Conforme.
        let s = relancer_().await;
        assert_eq!(s.env.code_sortie, Code::Succes, "{} {:?}", s.env.resume, s.env.lu);
        assert_eq!(s.donnees.as_ref().unwrap()["verdict"], "conforme");

        // Session tombée : 302 vers /connexion, non suivi : « session perdue », aucun GET /connexion.
        regler("/test/deconnecter").await;
        let connexions = recu("/connexion").len();
        let s = relancer_().await;
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        assert!(s.env.resume.contains(&format!("session perdue sur {boutique}")), "{}", s.env.resume);
        let d = s.donnees.as_ref().unwrap();
        assert_eq!((d["verdict"].as_str(), d["opaque"].as_bool()), (Some("session_perdue"), Some(true)), "{d}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/connexion").len(), connexions, "aucun GET /connexion");
        regler("/test/remettre").await;
        assert_eq!(relancer_().await.env.code_sortie, Code::Succes, "session revenue");

        // Un lien capturé en 302 (attestation) : suivi jusqu'au PDF, ✓ ; la session tombée, suivi jusqu'à /connexion
        // (une page avec un champ de mot de passe, en 200) : jamais un ✓.
        let s = relancer_nom("attestation").await;
        assert_eq!(s.env.code_sortie, Code::Succes, "attestation : {} {:?}", s.env.resume, s.env.lu);
        regler("/test/deconnecter").await;
        let s = relancer_nom("attestation").await;
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        assert!(s.env.resume.contains(&format!("session perdue sur {boutique}")), "{}", s.env.resume);
        assert!(s.env.resume.contains("champ mot de passe) en réponse, après redirection vers"), "{}", s.env.resume);
        assert_eq!(s.donnees.as_ref().unwrap()["verdict"], "session_perdue");
        regler("/test/remettre").await;
        assert_eq!(relancer_().await.env.code_sortie, Code::Succes, "session revenue (les sessions perdues repartent de zéro)");

        // Anti-robot : un passage, puis la pause (refus SANS passage), levée par `politesse --reprendre`.
        regler("/test/defi?on=1").await;
        let avant = recu("/api/compte").len();
        let s = relancer_().await;
        assert_eq!(s.donnees.as_ref().unwrap()["verdict"], "bloque", "{}", s.env.resume);
        let s = relancer_().await;
        assert_eq!(s.env.code_sortie, Code::Introuvable);
        assert!(s.env.resume.contains("en pause jusqu'à") && s.env.resume.contains("rien n'est parti"), "{}", s.env.resume);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/api/compte").len() - avant, 1, "un seul passage");
        let site = boutique.split("://").nth(1).unwrap().to_string();
        let (l, _) = politesse_des_sites(&ctx, None, false);
        assert!(l.env.lu.as_deref().unwrap_or("").contains("EN PAUSE"), "{:?}", l.env.lu);
        regler("/test/defi?on=0").await;
        let (r, levees) = politesse_des_sites(&ctx, Some(&site), true);
        assert_eq!(r.env.code_sortie, Code::Succes, "{}", r.env.resume);
        assert_eq!(levees, vec![boutique.clone()]);
        assert_eq!(relancer_().await.env.code_sortie, Code::Succes, "après la reprise");

        // L'historique : une ligne par relance partie (8), sans valeur ; la liste dit la dernière.
        let m = commun::lire(&racine(&dossier), Some("verdict")).unwrap().0;
        let lignes = historique::lire(&racine(&dossier), &m.id, 100);
        let verdicts: Vec<&str> = lignes.iter().map(|l| l.verdict.as_str()).collect();
        assert_eq!(verdicts, ["conforme", "session_perdue", "conforme", "conforme", "session_perdue", "conforme", "bloque", "conforme"]);
        let texte = std::fs::read_to_string(racine(&dossier).join(&m.id).join(historique::FICHIER)).unwrap();
        assert!(!texte.contains("12.5") && !texte.contains("DUPONT"), "{texte}");
        let l = liste(&ctx).await;
        assert!(l.env.lu.unwrap_or_default().contains("dernière relance"), "liste");
        assert_eq!(oublier(&ctx, Some("compte")).await.env.code_sortie, Code::Succes);
        assert_eq!(oublier(&ctx, Some("attestation")).await.env.code_sortie, Code::Succes);
        let _ = devtools::http(nav.port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await;
    }

    /// Les entrées du journal de la boutique (ce qu'elle a REÇU), d'une route ou toutes.
    fn journal_boutique(journal: &Path, route: Option<&str>) -> Vec<Value> {
        std::fs::read_to_string(journal)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| route.is_none_or(|r| v["route"] == r))
            .collect()
    }

    /// Attend (15 s au plus) que la boutique ait reçu `route` plus de `avant` fois.
    async fn attendre_route(journal: &Path, route: &str, avant: usize) -> bool {
        let fin = Instant::now() + Duration::from_secs(15);
        while journal_boutique(journal, Some(route)).len() <= avant {
            if Instant::now() >= fin {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        true
    }

    /// Lot L2, de bout en bout contre un VRAI Chrome (hors Windows aussi ; lancé par le banc Linux, dont la boutique
    /// charge `boutique_capture.py`). Une page se connecte d'elle-même (`/connexion/formulaire?auto=1` : mot de passe
    /// d'essai lu sur une autre origine, API JSON, PDF, formulaire, retour à code), puis le site de santé de l'essai
    /// (`sante.localhost`) : ni mot de passe ni jeton émis dans le HAR, aucun échange d'une autre origine ni de santé,
    /// le PDF réduit à son type et sa taille ; la connexion ne se rejoue ni ne se garde. Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_caviardage() {
        const MDP: &str = "mdp-banc-ne-doit-jamais-fuiter-91";
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = |route: &str| journal_boutique(&journal, Some(route)).len();
        std::env::set_var("ECRAN_API_SITES_SANTE", "sante.localhost");
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: local_essai, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");

        // Un onglet à lui, ouvert AVANT la capture (écouté dès le départ), sur la page de connexion.
        let n = recu("/connexion/formulaire");
        let onglet = devtools::nouvel_onglet(nav.port, &format!("{boutique}/connexion/formulaire")).await.expect("onglet");
        assert!(attendre_route(&journal, "/connexion/formulaire", n).await, "page de connexion chargée");
        let (sess, _e) = Session::ouvrir(&onglet.ws).await.expect("session");

        // Un site de santé ne se capture jamais ; la boutique seule, si.
        let s = capturer(&ctx, Some("x"), None, &["sante.localhost".into()]).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        assert!(s.env.resume.contains("site de santé"), "{}", s.env.resume);
        let s = capturer(&ctx, Some("caviardage"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {} {:?}", s.env.resume, s.env.suite);
        let id = s.donnees.as_ref().unwrap()["id"].as_str().unwrap().to_string();

        // La page se connecte d'elle-même, puis l'onglet va sur le site de santé de l'essai.
        let (n, p) = (recu("/connexion/retour"), recu("/api/produits"));
        let aller = |url: String| sess.appeler("Page.navigate", json!({"url": url}), Duration::from_secs(5));
        aller(format!("{boutique}/connexion/formulaire?auto=1")).await.expect("navigation");
        assert!(attendre_route(&journal, "/connexion/retour", n).await, "connectée par le formulaire");
        assert!(attendre_route(&journal, "/api/produits", p).await, "page d'accueil chargée");
        let n = recu("/");
        aller(format!("{}/", boutique.replace("127.0.0.1", "sante.localhost"))).await.expect("navigation");
        assert!(attendre_route(&journal, "/", n).await, "site de santé chargé");
        tokio::time::sleep(Duration::from_millis(1500)).await;

        let s = arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let cr: Vec<&str> = s.env.preuves.iter().map(|p| p.detail.as_str()).collect();
        assert!(cr.iter().any(|p| p.starts_with("caviardé à l'écriture : 2 mots de passe")), "{cr:?}");
        let d = s.donnees.clone().unwrap();
        assert!(d["hors_sites"].as_u64() >= Some(1) && d["ecartes_sante"].as_u64() >= Some(1), "{d}");
        let texte = std::fs::read_to_string(d["har"].as_str().unwrap()).unwrap();
        let emis: Vec<String> = journal_boutique(&journal, None)
            .iter()
            .flat_map(|v| v["emis"].as_array().cloned().unwrap_or_default())
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
        assert!(emis.len() >= 4, "{emis:?}");
        for secret in std::iter::once(MDP.to_string()).chain(emis) {
            assert!(!texte.contains(&secret), "{} dans le HAR", commun::court(&secret, 10));
        }
        // La page de connexion porte des pièges devant son formulaire (une apostrophe dans un commentaire, une
        // comparaison et une apostrophe échappée dans un script) : ses jetons de PAGE sont retirés quand même.
        assert!(texte.contains("Formulaire d'identification"), "la page de connexion gardée");
        assert!(
            !texte.contains("meta-csrf-banc-66") && !texte.contains(r#"value=\"csrf-formulaire-banc-55\""#),
            "un jeton de la page de connexion dans le HAR"
        );
        let h: Value = serde_json::from_str(&texte).unwrap();
        let entrees = h["log"]["entries"].as_array().unwrap().clone();
        let urls: Vec<&str> = entrees.iter().filter_map(|x| x["request"]["url"].as_str()).collect();
        assert!(!urls.iter().any(|u| u.contains("localhost")), "ni autre origine ni site de santé : {urls:?}");
        let pdf = entrees.iter().find(|x| x["request"]["url"].as_str().is_some_and(|u| u.ends_with("/api/releve.pdf"))).expect("PDF");
        assert!(pdf["response"]["content"].get("text").is_none(), "{pdf}");
        assert!(pdf["_corpsOmis"].as_str().is_some_and(|o| o.starts_with("application/pdf")), "{pdf}");

        // La connexion ne se rejoue ni ne se garde ; voir le dit, sans valeur.
        let v = voir(&ctx, Some(&id), None, false).await;
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let num = |meth: &str, modele: &str| {
            points
                .iter()
                .find(|p| p["methode"] == meth && p["modele"] == modele)
                .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
                .unwrap_or_else(|| panic!("{meth} {modele} : {points:?}")) as usize
        };
        let (n_api, n_cx) = (num("POST", "/api/connexion"), num("POST", "/connexion"));
        let avant = recu("/api/connexion");
        let d = DemandeAppel { capture: Some(&id), numero: n_api, parametres: &[], ecrire: true, navigateur: None, delai: Duration::from_secs(15) };
        let s = appeler(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        assert!(s.env.resume.contains("est une connexion") && s.env.resume.contains("rien n'est parti"), "{}", s.env.resume);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/api/connexion"), avant, "aucun nouveau POST");
        let g = DemandeGarde { nom: Some("x"), capture: Some(&id), numero: Some(n_cx), parametres: &[], remplacer: false, champs: &[] };
        let s = garder(&ctx, &g).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        assert!(!racine(&dossier).join(commun::APPELS).join("x.json").exists());
        let v = voir(&ctx, Some(&id), Some(n_api), true).await;
        let t = v.env.lu.unwrap_or_default();
        assert!(t.contains("CONNEXION : jamais rejouée") && !t.contains(MDP), "{t}");

        let _ = devtools::http(nav.port, "GET", &format!("/json/close/{}", onglet.id), Duration::from_secs(3)).await;
        std::env::remove_var("ECRAN_API_SITES_SANTE");
    }

    /// Ferme les onglets du site (un autre onglet doit rester : le navigateur ne se ferme pas), relu fermé.
    async fn fermer_le_site(port: u16, boutique: &str) {
        for c in devtools::cibles(port).await.unwrap().into_iter().filter(|c| c.genre == "page" && c.url.starts_with(boutique)) {
            devtools::http(port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await.unwrap();
        }
        let fin = Instant::now() + Duration::from_secs(5);
        while devtools::cibles(port).await.unwrap().iter().any(|c| c.url.starts_with(boutique)) && Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// La suite de `bout_en_bout_avec_chrome` : garder un appel, le relancer quand on veut, l'oublier.
    async fn garder_relancer_oublier(ctx: &Contexte, boutique: &str, recu: &dyn Fn(&str) -> Vec<Value>, n_get: usize, n_post: usize) {
        let racine = racine(&ctx.dossier);
        let g = |nom: &'static str, numero: usize, parametres: &'static [&'static str], remplacer: bool| {
            (nom, numero, parametres.iter().map(|s| s.to_string()).collect::<Vec<_>>(), remplacer)
        };
        let garder_ = |(nom, numero, params, remplacer): (&'static str, usize, Vec<String>, bool)| async move {
            let d = DemandeGarde { nom: Some(nom), capture: Some("boutique"), numero: Some(numero), parametres: &params, remplacer, champs: &[] };
            garder(ctx, &d).await
        };
        let relancer_ = |nom: &'static str, params: &'static [&'static str], ecrire: bool| async move {
            let p: Vec<String> = params.iter().map(|s| s.to_string()).collect();
            let d = DemandeRelance { nom: Some(nom), parametres: &p, ecrire, navigateur: None, delai: Duration::from_secs(30) };
            relancer(ctx, &d).await
        };

        // Garder : paramètre inconnu refusé, rien d'écrit ; gardé ; nom déjà pris refusé sans --remplacer.
        let s = garder_(g("stock", n_get, &["inconnu=1"], false)).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        assert!(s.env.resume.contains("q, page"), "{}", s.env.resume);
        assert!(!racine.join(commun::APPELS).join("stock.json").exists());
        let s = garder_(g("stock", n_get, &["q=ibuprofene"], false)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "garder : {} {:?}", s.env.resume, s.env.suite);
        assert!(!s.env.resume.contains("ibuprofene"), "aucune valeur affichée : {}", s.env.resume);
        let fichier = racine.join(commun::APPELS).join("stock.json");
        let texte = std::fs::read_to_string(&fichier).expect("fichier de l'appel");
        assert!(!texte.contains("sess-banc-7f3a9c") && !texte.contains("jeton-csrf-banc-42"), "rien de l'échange recopié");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&fichier).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let s = garder_(g("Stock", n_get, &[], false)).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "nom déjà pris : {}", s.env.resume);
        let s = garder_(g("panier", n_post, &["quantite=2"], false)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        let l = liste(ctx).await;
        let t = l.env.lu.clone().unwrap_or_default();
        assert!(t.contains("stock — GET") && t.contains("paramètres gardés : q") && !t.contains("ibuprofene"), "{t}");
        assert_eq!(l.donnees.as_ref().unwrap()["appels"].as_array().map(|a| a.len()), Some(2));

        // Relancer : la valeur gardée, puis une valeur donnée qui prime — avec la session du navigateur.
        let s = relancer_("stock", &[], false).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer : {} {:?}", s.env.resume, s.env.lu);
        let der = recu("/api/produits");
        let der = der.last().unwrap();
        assert_eq!((der["q"].as_str(), der["cookie"].as_bool(), der["csrf"].as_bool()), (Some("ibuprofene"), Some(true), Some(true)));
        let s = relancer_("stock", &["q=doliprane"], false).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        assert_eq!(recu("/api/produits").last().unwrap()["q"], "doliprane");

        // Le POST gardé : --ecrire à chaque relance, rien ne part sans lui.
        let paniers = recu("/api/panier").len();
        let s = relancer_("panier", &["quantite=5"], false).await;
        assert_eq!(s.env.code_sortie, Code::Usage, "un POST gardé sans --ecrire ne part pas");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/api/panier").len(), paniers);
        let s = relancer_("panier", &["quantite=5"], true).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        assert_eq!(recu("/api/panier").last().unwrap()["quantite"], 5);

        // L'onglet de la boutique FERMÉ (un onglet vide reste) : relancer en rouvre un sur la racine du site.
        let nav = navigateur::choisir(&ctx.dossier, None, "claude").await.expect("navigateur d'agent");
        devtools::nouvel_onglet(nav.port, "about:blank").await.expect("onglet vide");
        fermer_le_site(nav.port, boutique).await;
        let avant = recu("/api/produits").len();
        let s = relancer_("stock", &[], false).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer sans onglet du site : {} {:?}", s.env.resume, s.env.suite);
        assert_eq!(s.donnees.as_ref().unwrap()["onglet_ouvert"], true);
        assert!(s.env.resume.contains(&format!("ouvert sur {boutique}/")), "{}", s.env.resume);
        let apres = recu("/api/produits");
        assert!(
            apres[avant..].iter().any(|x| x["q"] == "ibuprofene" && x["cookie"] == true && x["csrf"] == true),
            "rejeu reçu avec la session : {:?}",
            &apres[avant..]
        );
        let s = relancer_("stock", &[], false).await;
        assert_eq!(s.donnees.as_ref().unwrap()["onglet_ouvert"], false, "l'onglet rouvert sert");

        // Le site est lent ; l'utilisateur voit l'onglet apparaître et bouge la souris : STOP posé PENDANT le
        // chargement (le contrôle d'avant l'ouverture passe, celui d'avant l'envoi refuse). Le POST ne part pas ;
        // l'onglet, lui, reste ouvert.
        fermer_le_site(nav.port, boutique).await;
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        devtools::http(port_boutique, "GET", "/_banc/lent?s=4", Duration::from_secs(3)).await.expect("boutique lente");
        let controles = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = controles.clone();
        let stop_pendant: Controle = Arc::new(move || {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                Err((Code::Stop, "ARRÊTÉ : [essai] souris bougée pendant le chargement — rien n'est exécuté".into()))
            }
        });
        let ctx_stop =
            Contexte { dossier: ctx.dossier.clone(), lecteur: ctx.lecteur.clone(), local: ctx.local, controle: stop_pendant, sans_valeurs: vec![] };
        let (paniers, racines) = (recu("/api/panier").len(), recu("/").len());
        let p = vec!["quantite=7".to_string()];
        let d = DemandeRelance { nom: Some("panier"), parametres: &p, ecrire: true, navigateur: None, delai: Duration::from_secs(30) };
        let s = relancer(&ctx_stop, &d).await;
        assert_eq!(s.env.code_sortie, Code::Stop, "STOP pendant le chargement : {}", s.env.resume);
        assert!(s.env.resume.contains(&format!("ouvert sur {boutique}/ reste ouvert, l'appel n'est pas parti")), "{}", s.env.resume);
        let relus = controles.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(relus, 2, "garde-fous relus avant l'ouverture ET avant l'envoi");
        assert!(recu("/")[racines..].iter().any(|x| x["lent"].as_f64().unwrap_or(0.0) > 0.0), "le site lent a été chargé");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recu("/api/panier").len(), paniers, "le POST n'est pas parti");
        assert!(devtools::cibles(nav.port).await.unwrap().iter().any(|c| c.url.starts_with(boutique)), "l'onglet reste ouvert");
        // STOP levé : l'onglet resté ouvert sert, le POST part.
        let s = relancer(ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "STOP levé : {}", s.env.resume);
        assert_eq!(s.donnees.as_ref().unwrap()["onglet_ouvert"], false, "l'onglet resté ouvert sert");
        let der = recu("/api/panier");
        let der = der.last().unwrap();
        assert_eq!((der["quantite"].as_u64(), der["cookie"].as_bool()), (Some(7), Some(true)));

        // Sans navigateur d'agent (registre vidé le temps du test) : refus clair, rien ne part.
        let registre = navigateur::chemin_registre(&ctx.dossier);
        let sauve = std::fs::read(&registre).unwrap();
        std::fs::write(&registre, b"[]").unwrap();
        let avant = recu("/api/produits").len();
        let s = relancer_("stock", &[], false).await;
        std::fs::write(&registre, &sauve).unwrap();
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        assert!(s.env.resume.contains("aucun navigateur d'agent"), "{}", s.env.resume);
        assert!(s.env.suite.as_deref().unwrap_or("").contains(&format!("navigateur ouvrir {boutique}/")), "{:?}", s.env.suite);
        assert_eq!(recu("/api/produits").len(), avant);

        // Oublier ; un appel oublié ne se relance plus ; la capture effacée : refus clair.
        let s = oublier(ctx, Some("stock")).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        assert!(!fichier.exists());
        let s = relancer_("stock", &[], false).await;
        assert_eq!(s.env.code_sortie, Code::Introuvable);
        let m = commun::lire(&racine, Some("boutique")).unwrap().0;
        std::fs::remove_dir_all(racine.join(&m.id)).unwrap();
        let s = relancer_("panier", &[], true).await;
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        assert!(s.env.resume.contains("effacée"), "{}", s.env.resume);
        assert!(liste(ctx).await.env.lu.unwrap_or_default().contains("EFFACÉE"));
        assert_eq!(oublier(ctx, Some("panier")).await.env.code_sortie, Code::Succes);
    }

    /// Lot L8, de bout en bout contre un VRAI Chrome (lancé par le banc Linux, dont la boutique charge
    /// `boutique_proposer.py`) : une écriture dont la réponse est COUPÉE (en-têtes reçus, corps tronqué, connexion
    /// fermée : le script du rejeu lève une exception) est « peut-être partie » — jamais « rien n'est parti », qui
    /// laisserait la refaire ; la boutique l'a reçue une fois. Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_reponse_coupee() {
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        let regler = |chemin: &'static str| async move {
            devtools::http(port_boutique, "GET", chemin, Duration::from_secs(3)).await.expect(chemin);
        };
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: local_essai, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        regler("/test/remettre").await;
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        const ROUTE: &str = "/api/proposer/commande";

        // La capture : la page des commandes, rechargée (ses requêtes du chargement sont vues).
        let s = capturer(&ctx, Some("coupee"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {} {:?}", s.env.resume, s.env.suite);
        let n = journal_boutique(&journal, Some(ROUTE)).len();
        let c = devtools::nouvel_onglet(nav.port, &format!("{boutique}/proposer")).await.expect("onglet des commandes");
        assert!(attendre_route(&journal, ROUTE, n).await, "page des commandes chargée");
        // La capture découvre un onglet neuf en 700 ms au plus : le rechargement vient après.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (sess, _e) = Session::ouvrir(&c.ws).await.unwrap();
        let n = journal_boutique(&journal, Some(ROUTE)).len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        assert!(attendre_route(&journal, ROUTE, n).await, "rechargée");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(arreter(&ctx).await.env.code_sortie, Code::Succes);
        let v = voir(&ctx, Some("coupee"), None, false).await;
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let numero = points
            .iter()
            .find(|p| p["methode"] == "POST" && p["modele"] == ROUTE)
            .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
            .unwrap_or_else(|| panic!("assert : POST {ROUTE} non capturé ; points : {points:?}")) as usize;
        let d = DemandeGarde { nom: Some("commande-coupee"), capture: Some("coupee"), numero: Some(numero), parametres: &[], remplacer: true, champs: &[] };
        assert_eq!(garder(&ctx, &d).await.env.code_sortie, Code::Succes);

        // La réponse coupée : peut-être partie, reçue une fois.
        regler("/test/proposer/couper").await;
        let n = journal_boutique(&journal, Some(ROUTE)).len();
        let d = DemandeRelance { nom: Some("commande-coupee"), parametres: &[], ecrire: true, navigateur: None, delai: Duration::from_secs(20) };
        let s = relancer(&ctx, &d).await;
        assert_eq!(s.env.livraison, Livraison::PeutEtreEnvoye, "{} {:?}", s.env.resume, s.env.suite);
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let recus = journal_boutique(&journal, Some(ROUTE));
        assert_eq!(recus.len(), n + 1, "reçue une fois");
        assert_eq!(recus[n]["coupee"], true);
        assert_eq!(oublier(&ctx, Some("commande-coupee")).await.env.code_sortie, Code::Succes);
        let _ = devtools::http(nav.port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await;
    }

    /// De bout en bout contre un VRAI Chrome, à DEUX profils (relecture finale du 04/12, C57 et sa reprise : l'exigence
    /// de profil du rejeu n'avait que les essais unitaires de `profil_attendu` et de `refus_profil` — retirer son
    /// branchement ici ne faisait tomber aucun essai). Une recherche capturée et gardée depuis le navigateur du profil
    /// « essai » ; puis le seul navigateur d'agent vivant est celui d'un AUTRE profil (le même Chrome, inscrit au
    /// registre sous un autre nom de profil : une autre session du site, un autre compte) : `relancer` est refusé sans
    /// `--navigateur` (aucun navigateur de ce profil) et avec (le navigateur nommé n'est pas de ce profil), `appeler`
    /// la n° N aussi — la boutique ne reçoit rien ; le profil revenu, la relance part et elle est conforme (témoin).
    /// Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_deux_profils() {
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        const ROUTE: &str = "/api/produits";
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: local_essai, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let profil = nav.profil.clone();
        assert!(!profil.is_empty(), "le navigateur d'agent du banc a un profil");

        // La capture, depuis le profil du banc : la page d'accueil rechargée cherche « doliprane ».
        let s = capturer(&ctx, Some("profils"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {} {:?}", s.env.resume, s.env.suite);
        let page = devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.starts_with(&boutique)).expect("onglet");
        let (sess, _e) = Session::ouvrir(&page.ws).await.unwrap();
        let n = journal_boutique(&journal, Some(ROUTE)).len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        assert!(attendre_route(&journal, ROUTE, n).await, "rechargée");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(arreter(&ctx).await.env.code_sortie, Code::Succes);
        let v = voir(&ctx, Some("profils"), None, false).await;
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let numero = points
            .iter()
            .find(|p| p["methode"] == "GET" && p["modele"] == ROUTE)
            .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
            .unwrap_or_else(|| panic!("assert : GET {ROUTE} non capturé ; points : {points:?}")) as usize;
        let d = DemandeGarde { nom: Some("deux-profils"), capture: Some("profils"), numero: Some(numero), parametres: &[], remplacer: true, champs: &[] };
        assert_eq!(garder(&ctx, &d).await.env.code_sortie, Code::Succes);

        // Le seul navigateur d'agent vivant devient celui d'un autre profil. Le registre est remis AVANT tout
        // jugement : les autres essais du banc partagent ce navigateur.
        let registre = navigateur::lire(&dossier);
        let autre: Vec<navigateur::Entree> =
            registre.iter().cloned().map(|mut e| { e.profil = "autre-compte".into(); e }).collect();
        navigateur::ecrire(&dossier, &autre).expect("registre");
        let n = journal_boutique(&journal, Some(ROUTE)).len();
        let port = nav.port.to_string();
        let relance = |navigateur: Option<&'static str>| DemandeRelance { nom: Some("deux-profils"), parametres: &[], ecrire: false, navigateur, delai: Duration::from_secs(20) };
        let sans = relancer(&ctx, &relance(None)).await;
        let nomme = relancer(&ctx, &DemandeRelance { navigateur: Some(&port), ..relance(None) }).await;
        let par_nom = relancer(&ctx, &relance(Some("autre-compte"))).await;
        let numerote = appeler(&ctx, &DemandeAppel { capture: Some("profils"), numero, parametres: &[], ecrire: false, navigateur: None, delai: Duration::from_secs(20) }).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let recus = journal_boutique(&journal, Some(ROUTE)).len();
        navigateur::ecrire(&dossier, &registre).expect("registre remis");

        for (quoi, s) in [("relancer", &sans), ("appeler la n° N", &numerote)] {
            assert_eq!(s.env.code_sortie, Code::Introuvable, "{quoi} : {}", s.env.resume);
            assert!(s.env.resume.contains(commun::PROFIL_FERME) && s.env.resume.contains(&format!("« {profil} »")), "{quoi} : {}", s.env.resume);
            assert!(s.env.suite.as_deref().is_some_and(|x| x.contains(&format!("--profil {profil}"))), "{quoi} : {:?}", s.env.suite);
        }
        for (quoi, s) in [("--navigateur PORT", &nomme), ("--navigateur PROFIL", &par_nom)] {
            assert_eq!(s.env.code_sortie, Code::Introuvable, "{quoi} : {}", s.env.resume);
            assert!(s.env.resume.contains("n'est pas de ce profil") && s.env.resume.contains("rien n'est parti"), "{quoi} : {}", s.env.resume);
        }
        assert_eq!(recus, n, "d'un autre profil, rien n'est parti vers la boutique");

        // Témoin : le profil de la capture revenu, la relance part et elle est conforme.
        let s = relancer(&ctx, &relance(None)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer : {} {:?}", s.env.resume, s.env.suite);
        assert_eq!(s.donnees.as_ref().unwrap()["verdict"], "conforme");
        assert_eq!(journal_boutique(&journal, Some(ROUTE)).len(), n + 1, "reçue une fois");
        assert_eq!(oublier(&ctx, Some("deux-profils")).await.env.code_sortie, Code::Succes);
    }
}
