//! La prise DevTools (Chrome DevTools Protocol) : Chrome, Chromium et Electron lancés avec
//! `--remote-debugging-port=PORT` exposent chaque page entière, devant ou derrière, là où leur
//! arbre AT-SPI se vide en arrière-plan. Lecture seule : arbre d'accessibilité de la page +
//! boîtes de mise en page, projetées en pixels écran ; hit-test DOM avant un clic.
//!
//! Le pilote ne branche que les ports qu'on lui donne (`REGARD_CDP_PORTS`, 9222-9229 par défaut sur le poste) et
//! ceux des navigateurs du registre (`ecran navigateur ouvrir`, relu à chaque balayage) : un port DevTools ouvert
//! expose la session du navigateur à tout programme local.
//!
//! Cadres (module « navigateur », 12/11/2026) : un cadre d'un autre SITE vit dans un autre processus (cible
//! `iframe` de `/json/list`, sa propre session, `Page::parent` = la cible qui l'embarque) ; un cadre d'une autre
//! origine du MÊME site reste dans le processus de la page (arbre d'accessibilité demandé par `frameId`). Les deux
//! sont lus avec la page, en pixels écran, avec des clés `devtools|…` qui disent leur session et leur document.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, Notify};
use tokio_tungstenite::tungstenite::Message;

use crate::agir::Jeton;
use crate::modele::{maintenant, Element, Lu, Wid};
use crate::Partage;

pub const MAX_ELEMENTS: usize = 900;

/// `/json/list` rend les titres échappés en HTML (« Banc d&#39;essai ») alors que la fenêtre X11 porte le titre
/// réel : sans ce déséchappement, une page dont le titre contient ' & < > " n'est jamais associée à sa fenêtre.
fn desechapper(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn libelle_ax(role: &str) -> Option<&'static str> {
    Some(match role {
        "link" => "lien",
        "button" => "bouton",
        "textbox" | "searchbox" => "champ",
        "combobox" | "listbox" => "liste",
        "checkbox" => "case",
        "radio" => "radio",
        "switch" => "interrupteur",
        "tab" => "onglet",
        "menuitem" | "menuitemcheckbox" | "menuitemradio" => "menu",
        "menu" => "menu",
        "menubar" => "barre-menu",
        "toolbar" => "barre-outils",
        "option" | "listitem" | "treeitem" => "élément",
        "heading" => "titre",
        "StaticText" | "paragraph" | "LabelText" | "code" | "time" => "texte",
        "image" | "img" => "image",
        "dialog" | "alertdialog" => "dialogue",
        "alert" => "alerte",
        "slider" => "curseur",
        "spinbutton" => "compteur",
        "cell" | "gridcell" | "columnheader" | "rowheader" => "cellule",
        "progressbar" => "progression",
        "status" => "barre-état",
        "tooltip" => "infobulle",
        "RootWebArea" => "document",
        "navigation" | "main" | "banner" | "contentinfo" | "complementary" | "region" | "form"
        | "search" | "article" => "zone",
        _ => return None,
    })
}

/// Pourquoi un appel DevTools n'a pas de réponse utile. C'est ce qui décide si un geste est parti (règle de descente
/// de l'échelle) : seul `NonEnvoye` prouve que Chrome n'a rien reçu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EchecCdp {
    /// La commande n'a jamais quitté le service (session fermée avant l'envoi, demande abandonnée en file).
    NonEnvoye(String),
    /// Chrome a répondu par une erreur : la commande a été reçue et refusée (pour `Input.*` : rien n'est distribué).
    Refuse(String),
    /// Envoyée sans réponse (délai, session fermée après l'envoi, envoi interrompu) : effet inconnu.
    Inconnu(String),
}

impl EchecCdp {
    pub fn message(&self) -> &str {
        match self {
            EchecCdp::NonEnvoye(m) | EchecCdp::Refuse(m) | EchecCdp::Inconnu(m) => m,
        }
    }
}

impl std::fmt::Display for EchecCdp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

struct Commande {
    methode: String,
    params: Value,
    /// La session ne l'envoie que si `jeton.demarrer()` réussit : une demande abandonnée en file ne part jamais (S8).
    jeton: Jeton,
    repondre: oneshot::Sender<Result<Value, EchecCdp>>,
}

/// Annule le jeton si l'appel est abandonné (futur lâché) : la demande encore en file ne partira pas.
struct AnnulerJeton(Jeton);

impl Drop for AnnulerJeton {
    fn drop(&mut self) {
        let _ = self.0.annuler();
    }
}

pub struct Page {
    pub id: String,
    pub port: u16,
    pub connexion: String,
    pub titre: Mutex<String>,
    pub url: Mutex<String>,
    /// Rang dans `/json/list` au dernier balayage : Chrome y met l'onglet actif le plus récent en premier.
    pub ordre: Mutex<usize>,
    /// Boîte de dialogue JavaScript ouverte (`alert`, `confirm`, `prompt`, `beforeunload`) : « type « message » ».
    /// Tant qu'elle est ouverte, le JavaScript de la page est bloqué. Jamais acceptée ni refusée par le service.
    pub dialogue: Mutex<Option<String>>,
    /// Cadre hors processus (cible `iframe`) : l'identifiant de la cible qui l'embarque. `None` : un onglet.
    pub parent: Option<String>,
    /// Numéro d'onglet, attribué à la première vue et jamais réattribué (`ecran onglets`, `ecran onglet N`).
    pub numero: u64,
    /// Les événements de la page (`{method, params}`), pour qui écoute pendant un geste (navigation, dialogue,
    /// nouvel onglet). Personne n'écoute : rien n'est copié.
    evenements: broadcast::Sender<Value>,
    cmd: mpsc::Sender<Commande>,
    /// L'arrêt de la session, donné quand la page est retirée du suivi ([`Devtools::retirer`]). Sans lui, la session
    /// ne finissait jamais : sa tâche tient cette page, donc l'émetteur de sa propre file de commandes.
    fin: Notify,
}

impl Page {
    /// Ferme la session de cette page (sa prise DevTools avec elle). Le signal est gardé si la session n'attend pas
    /// encore.
    fn fermer(&self) {
        self.fin.notify_one();
    }

    /// Le titre. Comme [`Self::lire_url`], [`Self::lire_ordre`] et [`Self::lire_dialogue`] : UN verrou, rendu avant
    /// de finir — deux de ces lectures dans une même instruction ne tiennent jamais deux verrous à la fois (la forme
    /// de l'interblocage du lot L9 : relecture finale du 04/12, C43).
    pub async fn lire_titre(&self) -> String {
        self.titre.lock().await.clone()
    }

    pub async fn lire_url(&self) -> String {
        self.url.lock().await.clone()
    }

    pub async fn lire_ordre(&self) -> usize {
        *self.ordre.lock().await
    }

    pub async fn lire_dialogue(&self) -> Option<String> {
        self.dialogue.lock().await.clone()
    }

    /// Une page d'essai, sans navigateur : sa session est fermée (une commande échoue aussitôt, « session DevTools
    /// fermée »).
    #[cfg(test)]
    pub(crate) fn d_essai(port: u16, id: &str) -> Page {
        let (tx, _) = mpsc::channel::<Commande>(8);
        Page {
            id: id.into(),
            port,
            connexion: "essai".into(),
            titre: Mutex::new("Titre".into()),
            url: Mutex::new("http://127.0.0.1:1/".into()),
            ordre: Mutex::new(0),
            dialogue: Mutex::new(None),
            parent: None,
            numero: 1,
            evenements: broadcast::channel(8).0,
            cmd: tx,
            fin: Notify::new(),
        }
    }

    pub async fn appeler(
        &self,
        methode: &str,
        params: Value,
        delai: Duration,
    ) -> Result<Value, String> {
        let echeance = tokio::time::Instant::now() + delai;
        self.appeler_suivi(methode, params, echeance)
            .await
            .map_err(|e| match e {
                EchecCdp::Inconnu(_) | EchecCdp::NonEnvoye(_)
                    if tokio::time::Instant::now() >= echeance =>
                {
                    format!("{methode} : pas de réponse en {:.1} s", delai.as_secs_f64())
                }
                autre => autre.message().to_string(),
            })
    }

    /// Un appel borné par `echeance`, qui dit si la commande est partie : `NonEnvoye` seulement avec la preuve que
    /// Chrome ne l'a pas reçue (jeton jamais démarré), `Refuse` si Chrome a répondu par une erreur, `Inconnu` sinon.
    pub async fn appeler_suivi(
        &self,
        methode: &str,
        params: Value,
        echeance: tokio::time::Instant,
    ) -> Result<Value, EchecCdp> {
        let jeton = Jeton::nouveau();
        let _garde = AnnulerJeton(jeton.clone());
        let (tx, rx) = oneshot::channel();
        let c = Commande {
            methode: methode.to_string(),
            params,
            jeton: jeton.clone(),
            repondre: tx,
        };
        match tokio::time::timeout_at(echeance, self.cmd.send(c)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(EchecCdp::NonEnvoye("session DevTools fermée".into())),
            Err(_) => {
                return Err(EchecCdp::NonEnvoye(format!(
                    "{methode} : file DevTools pleine jusqu'à l'échéance"
                )))
            }
        }
        match tokio::time::timeout_at(echeance, rx).await {
            Ok(Ok(r)) => r,
            // Réponse jamais écrite : la session a lâché la demande sans la prendre (fermée avant l'envoi).
            Ok(Err(_)) if !jeton.a_demarre() => Err(EchecCdp::NonEnvoye(
                "session DevTools fermée avant l'envoi".into(),
            )),
            Ok(Err(_)) => Err(EchecCdp::Inconnu(
                "session DevTools fermée après l'envoi".into(),
            )),
            Err(_) => {
                if jeton.annuler() {
                    Err(EchecCdp::NonEnvoye(format!(
                        "{methode} : pas parti avant l'échéance"
                    )))
                } else {
                    Err(EchecCdp::Inconnu(format!(
                        "{methode} : pas de réponse avant l'échéance"
                    )))
                }
            }
        }
    }

    /// S'abonner aux événements de la page (à faire AVANT le geste, pour ne rien manquer).
    pub fn ecouter(&self) -> broadcast::Receiver<Value> {
        self.evenements.subscribe()
    }
}

/// Intervalle minimal entre deux relectures des titres vivants (`Devtools::page_pour`).
const RAFRAICHIR: Duration = Duration::from_millis(300);

pub struct Devtools {
    /// Ports déclarés au démarrage (`milieu.ports_cdp`).
    pub ports: Vec<u16>,
    /// Ports des navigateurs vivants du registre, relus à chaque balayage.
    ports_registre: std::sync::RwLock<Vec<u16>>,
    /// Le juge de provenance (registre, unités `pilote-app-*`) ; `None` sans milieu (tests unitaires).
    pub juge: Option<crate::navigateur::registre::Juge>,
    /// Réveille le balayage (un navigateur vient d'être ouvert ou fermé par la commande).
    balayage: Notify,
    pages: Mutex<HashMap<String, Arc<Page>>>,
    /// Le numéro d'onglet de chaque cible encore ouverte (identifiant → port, numéro) : une cible rattachée après un
    /// long silence du navigateur garde son numéro.
    numeros: Mutex<HashMap<String, (u16, u64)>>,
    rafraichi: Mutex<Option<Instant>>,
    partage: Partage,
    reveil: Arc<Notify>,
    compteur: AtomicU64,
}

impl Devtools {
    pub fn nouveau(partage: Partage, reveil: Arc<Notify>) -> Arc<Self> {
        // Ports choisis au démarrage (milieu.rs) : REGARD_CDP_PORTS, défaut 9222-9224 sur le poste, aucun en essai, et
        // jamais les ports de l'utilisateur en essai. Sans milieu (tests unitaires) : aucun port.
        let ports: Vec<u16> = crate::milieu::get()
            .map(|m| m.ports_cdp.clone())
            .unwrap_or_default();
        let juge = crate::milieu::get().map(crate::navigateur::registre::Juge::du_milieu);
        let ports_registre = juge.as_ref().map(|j| j.ports_du_registre()).unwrap_or_default();
        Arc::new(Devtools {
            ports,
            ports_registre: std::sync::RwLock::new(ports_registre),
            juge,
            balayage: Notify::new(),
            pages: Mutex::new(HashMap::new()),
            numeros: Mutex::new(HashMap::new()),
            rafraichi: Mutex::new(None),
            partage,
            reveil,
            compteur: AtomicU64::new(0),
        })
    }

    /// Les ports scrutés : ceux déclarés au démarrage et ceux des navigateurs vivants du registre.
    pub fn ports_actifs(&self) -> Vec<u16> {
        let mut v = self.ports.clone();
        for p in self.ports_registre.read().unwrap_or_else(|e| e.into_inner()).iter() {
            if !v.contains(p) {
                v.push(*p);
            }
        }
        v
    }

    /// Relit le registre des navigateurs (ports à scruter en plus) ; rend vrai s'il a changé.
    fn relire_registre(&self) -> bool {
        let Some(j) = &self.juge else { return false };
        let nouveaux = j.ports_du_registre();
        let mut p = self.ports_registre.write().unwrap_or_else(|e| e.into_inner());
        if *p != nouveaux {
            *p = nouveaux;
            true
        } else {
            false
        }
    }

    /// Demande un balayage immédiat (au lieu d'attendre le prochain tour, 2 s au plus).
    pub fn balayer(&self) {
        self.relire_registre();
        self.balayage.notify_one();
    }

    /// Les onglets suivis d'un port (jamais les cadres), dans l'ordre de leur numéro.
    pub async fn onglets(&self, port: Option<u16>) -> Vec<Arc<Page>> {
        let mut v: Vec<Arc<Page>> = self
            .pages
            .lock()
            .await
            .values()
            .filter(|p| p.parent.is_none() && port.is_none_or(|x| x == p.port))
            .cloned()
            .collect();
        v.sort_by_key(|p| p.numero);
        v
    }

    /// Les cadres hors processus directement embarqués par cette cible.
    pub async fn cadres_de(&self, id: &str) -> Vec<Arc<Page>> {
        let mut v: Vec<Arc<Page>> = self
            .pages
            .lock()
            .await
            .values()
            .filter(|p| p.parent.as_deref() == Some(id))
            .cloned()
            .collect();
        v.sort_by_key(|p| p.numero);
        v
    }

    /// La cible qui embarque ce cadre hors processus (rien pour un onglet).
    pub async fn parent_de(&self, page: &Page) -> Option<Arc<Page>> {
        let id = page.parent.as_deref()?;
        self.pages.lock().await.get(id).filter(|p| p.port == page.port).cloned()
    }

    /// L'onglet qui porte cette cible (elle-même si c'en est un) : c'est à lui que partent les entrées souris.
    pub async fn sommet_de(&self, page: &Arc<Page>) -> Option<Arc<Page>> {
        let mut courant = page.clone();
        for _ in 0..8 {
            if courant.parent.is_none() {
                return Some(courant);
            }
            courant = self.parent_de(&courant).await?;
        }
        None
    }

    /// La page dont le titre correspond au titre de fenêtre X11 (« Titre - Google Chrome »).
    /// Plusieurs onglets peuvent porter le même titre : on garde ceux dont la fenêtre a la géométrie
    /// X11 attendue, puis l'onglet visible, puis le plus récemment actif (ordre de `/json/list`).
    pub async fn page_pour(&self, titre: &str, geo: Option<crate::x11::Geo>) -> Option<Arc<Page>> {
        if let Some(p) = self.page_pour_titres(titre, geo).await {
            return Some(p);
        }
        // Les titres de `/json/list` ne sont relus que toutes les 2 s : une page qui vient de changer de titre (la fenêtre
        // X11 a déjà le nouveau) serait perdue jusque-là. Pour une fenêtre de navigateur seulement (le lecteur du regard
        // passe ici pour CHAQUE fenêtre relue), au plus une fois par `RAFRAICHIR`, toutes les pages en parallèle, 300 ms
        // au plus : on relit le titre vivant (`document.title`), puis on recommence.
        let t = titre.trim_end();
        if !(t.ends_with("Google Chrome") || t.ends_with("Chromium")) {
            return None;
        }
        {
            let mut d = self.rafraichi.lock().await;
            if d.map(|i| i.elapsed() < RAFRAICHIR).unwrap_or(false) {
                return None;
            }
            *d = Some(Instant::now());
        }
        let pages: Vec<Arc<Page>> = self.onglets(None).await;
        let lectures = pages.iter().map(|p| {
            p.appeler(
                "Runtime.evaluate",
                json!({"expression": "document.title", "returnByValue": true}),
                Duration::from_millis(300),
            )
        });
        let vivants = futures_util::future::join_all(lectures).await;
        let mut change = false;
        for (p, r) in pages.iter().zip(vivants) {
            if let Some(vivant) = r
                .ok()
                .and_then(|v| v["result"]["value"].as_str().map(|s| s.to_string()))
            {
                let mut t = p.titre.lock().await;
                if !vivant.is_empty() && *t != vivant {
                    *t = vivant;
                    change = true;
                }
            }
        }
        if change {
            self.page_pour_titres(titre, geo).await
        } else {
            None
        }
    }

    async fn page_pour_titres(&self, titre: &str, geo: Option<crate::x11::Geo>) -> Option<Arc<Page>> {
        let t = titre.trim();
        let pages: Vec<Arc<Page>> = self.onglets(None).await;
        let mut candidats = vec![];
        for p in &pages {
            let pt = p.titre.lock().await.clone();
            if !pt.is_empty()
                && (t == pt
                    || t.starts_with(&format!("{pt} - "))
                    || t.starts_with(&format!("{pt} · ")))
            {
                candidats.push(p.clone());
            }
        }
        if candidats.is_empty() {
            for p in &pages {
                let pt = p.titre.lock().await.clone();
                if !pt.is_empty() && t.contains(&pt) {
                    candidats.push(p.clone());
                }
            }
        }
        if candidats.len() <= 1 {
            return candidats.pop();
        }
        let mut notes: Vec<(bool, bool, usize, Arc<Page>)> = vec![];
        for p in candidats {
            let r = p
                .appeler(
                    "Runtime.evaluate",
                    json!({"expression": "JSON.stringify([window.screenX, window.screenY, window.outerWidth, window.outerHeight, document.visibilityState])", "returnByValue": true}),
                    Duration::from_millis(500),
                )
                .await;
            let (mut meme_fenetre, mut visible) = (false, false);
            if let Ok(v) = r {
                if let Some(a) = v["result"]["value"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
                {
                    let f = |i: usize| a.get(i).and_then(|x| x.as_f64()).unwrap_or(-1e9);
                    visible = a.get(4).and_then(|x| x.as_str()) == Some("visible");
                    if let Some(g) = geo {
                        meme_fenetre = (f(0) - g.x as f64).abs() <= 4.0
                            && (f(1) - g.y as f64).abs() <= 4.0
                            && (f(2) - g.l as f64).abs() <= 8.0
                            && (f(3) - g.h as f64).abs() <= 8.0;
                    }
                }
            }
            let ordre = *p.ordre.lock().await;
            notes.push((meme_fenetre, visible, ordre, p));
        }
        if geo.is_some() && notes.iter().any(|n| n.0) {
            notes.retain(|n| n.0);
        }
        notes.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
        notes.into_iter().next().map(|n| n.3)
    }

    /// La page suivie de ce port et de cet identifiant (ceux d'une clé `devtools|port|id|…`), si elle vit encore.
    /// Seuls les ports déclarés au service sont scrutés : une clé d'un autre port ne trouve rien.
    pub async fn page_par_id(&self, port: u16, id: &str) -> Option<Arc<Page>> {
        if !self.ports_actifs().contains(&port) {
            return None;
        }
        self.pages
            .lock()
            .await
            .get(id)
            .filter(|p| p.port == port)
            .cloned()
    }

    pub async fn pages_resume(&self) -> Vec<Value> {
        let pages: Vec<Arc<Page>> = self.onglets(None).await;
        let mut v = vec![];
        for p in pages {
            let vis = p
                .appeler(
                    "Runtime.evaluate",
                    json!({"expression": "document.visibilityState", "returnByValue": true}),
                    Duration::from_millis(400),
                )
                .await
                .ok()
                .and_then(|r| r["result"]["value"].as_str().map(|s| s.to_string()));
            let (titre, url) = (p.lire_titre().await, p.lire_url().await);
            v.push(json!({"port": p.port, "titre": titre, "url": url.chars().take(80).collect::<String>(), "visibilite": vis}));
        }
        v
    }

    /// Les pages suivies (pour la veille, qui écoute leurs événements : navigation, console, exceptions).
    pub async fn pages_vivantes(&self) -> Vec<Arc<Page>> {
        self.pages.lock().await.values().cloned().collect()
    }

    /// Retire du suivi les pages que `garder` ne retient pas et FERME leur session ; rend leur nombre.
    async fn retirer(&self, garder: impl Fn(&Page) -> bool) -> usize {
        let mut pages = self.pages.lock().await;
        let avant = pages.len();
        pages.retain(|_, p| {
            let garde = garder(p);
            if !garde {
                p.fermer();
            }
            garde
        });
        avant - pages.len()
    }

    /// Scrute les ports : une session par page, retirée quand la page disparaît.
    ///
    /// Relecture finale du 04/12 (C38) : un `/json/list` qui tarde UNE fois (navigateur gelé quelques secondes) ne
    /// retire plus rien — au premier délai dépassé, toutes les pages du port étaient jetées (alerte « port fermé »),
    /// puis rattachées avec de nouveaux numéros d'onglet, et les anciennes sessions ne se refermaient jamais. Les
    /// pages restent (même session, même numéro, même `connexion`) ; elles ne sont retirées que si la connexion est
    /// REFUSÉE (le port est fermé) ou après [`MUETS_MAX`] silences de suite, et leurs sessions sont alors fermées.
    pub async fn scruter(self: Arc<Self>) {
        // Les ports qui ont répondu, et leurs silences de suite depuis.
        let mut vus: HashMap<u16, u32> = HashMap::new();
        loop {
            self.relire_registre();
            let actifs = self.ports_actifs();
            // Un navigateur du registre fermé : ses pages partent avec lui.
            self.retirer(|p| actifs.contains(&p.port)).await;
            self.numeros.lock().await.retain(|_, (p, _)| actifs.contains(p));
            vus.retain(|p, _| actifs.contains(p));
            for &port in &actifs {
                let cibles = liste_pages(port).await;
                match cibles {
                    Liste::Ferme | Liste::Muet => {
                        let ferme = matches!(cibles, Liste::Ferme);
                        if ferme {
                            // Le navigateur n'est plus là : ses cibles non plus.
                            self.numeros.lock().await.retain(|_, (p, _)| *p != port);
                        }
                        let Some(muets) = vus.get_mut(&port) else { continue };
                        *muets += 1;
                        if pages_perdues(ferme, *muets) {
                            vus.remove(&port);
                            let n = self.retirer(|p| p.port != port).await;
                            let quoi = if ferme { "fermé" } else { "ne répond plus" };
                            crate::alerte::alerter(&mut *self.partage.write().await, "DevTools", false, format!("port {port} {quoi} ({n} page(s) perdues) : ce navigateur ne se lit plus qu'au premier plan"));
                        }
                    }
                    Liste::Pages(cibles) => {
                        vus.insert(port, 0);
                        let mut presents = std::collections::HashSet::new();
                        for (rang, c) in cibles.iter().enumerate() {
                            let id = c
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let ws = c
                                .get("webSocketDebuggerUrl")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let url = c
                                .get("url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let titre = desechapper(c.get("title").and_then(|v| v.as_str()).unwrap_or(""));
                            let genre = c.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            // Un cadre d'un autre site (hors processus) : une cible à part, rattachée à son parent.
                            let parent = (genre == "iframe")
                                .then(|| c.get("parentId").and_then(|v| v.as_str()).map(String::from))
                                .flatten();
                            if id.is_empty()
                                || ws.is_empty()
                                || !(genre == "page" || parent.is_some())
                                || url.starts_with("devtools://")
                                || url.starts_with("chrome://")
                                || url.starts_with("chrome-extension://")
                            {
                                continue;
                            }
                            presents.insert(id.clone());
                            let existante = self.pages.lock().await.get(&id).cloned();
                            match existante {
                                Some(p) => {
                                    // Un verrou à la fois (lot L9) : le titre tenu pendant l'attente de l'adresse
                                    // croisait `etat_onglet` (l'adresse, puis le titre) — un interblocage qui figeait
                                    // le service entier (/sante compris) au banc api, une passe complète sur deux.
                                    {
                                        let mut t = p.titre.lock().await;
                                        if *t != titre {
                                            *t = titre.clone();
                                        }
                                    }
                                    *p.url.lock().await = url;
                                    *p.ordre.lock().await = rang;
                                }
                                None => self.clone().attacher(port, id, ws, titre, url, rang, parent).await,
                            }
                        }
                        self.retirer(|p| p.port != port || presents.contains(&p.id)).await;
                        // Un numéro d'onglet vit tant que sa cible est dans la liste du navigateur.
                        let tous: std::collections::HashSet<&str> = cibles.iter().filter_map(|c| c["id"].as_str()).collect();
                        self.numeros.lock().await.retain(|id, (p, _)| *p != port || tous.contains(id.as_str()));
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                _ = self.balayage.notified() => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn attacher(
        self: Arc<Self>,
        port: u16,
        id: String,
        ws: String,
        titre: String,
        url: String,
        rang: usize,
        parent: Option<String>,
    ) {
        let (tx, rx) = mpsc::channel::<Commande>(32);
        let n = self.compteur.fetch_add(1, Ordering::Relaxed);
        // Le numéro d'onglet : celui que cette cible portait déjà, sinon un neuf.
        let numero = {
            let mut numeros = self.numeros.lock().await;
            match numeros.get(&id) {
                Some((p, numero)) if *p == port => *numero,
                _ => {
                    numeros.insert(id.clone(), (port, n + 1));
                    n + 1
                }
            }
        };
        let page = Arc::new(Page {
            id: id.clone(),
            port,
            connexion: format!("{:x}{:x}", std::process::id(), n + (maintenant() as u64)),
            titre: Mutex::new(titre),
            url: Mutex::new(url),
            ordre: Mutex::new(rang),
            dialogue: Mutex::new(None),
            parent,
            numero,
            // 2 048 : une capture de trafic (`ecran api`) reçoit 4 à 6 événements `Network.*` par requête, par
            // rafales au chargement d'une page ; personne n'écoute → rien n'est copié.
            evenements: broadcast::channel(2048).0,
            cmd: tx,
            fin: Notify::new(),
        });
        self.pages.lock().await.insert(id.clone(), page.clone());
        let moi = self.clone();
        tokio::spawn(async move {
            session(
                ws,
                rx,
                page.clone(),
                moi.partage.clone(),
                moi.reveil.clone(),
            )
            .await;
            let mut pages = moi.pages.lock().await;
            if pages
                .get(&id)
                .map(|p| Arc::ptr_eq(p, &page))
                .unwrap_or(false)
            {
                pages.remove(&id);
            }
        });
    }

    /// Les éléments d'une page en pixels écran, ou None si aucune page ne correspond au titre.
    pub async fn lire(
        &self,
        titre: &str,
        geo: Option<crate::x11::Geo>,
        delai: Duration,
    ) -> Option<Result<LectureCdp, String>> {
        let page = self.page_pour(titre, geo).await?;
        let fin = Instant::now() + delai;
        let origine = Origine::Fenetre(geo.map(|g| (g.x, g.y, g.marges.0, g.marges.1, g.marges.2, g.marges.3)));
        let mut lecture = match lire_page(&page, origine, delai).await {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        // Les cadres d'un autre site (cibles à part) : lus par leur propre session, posés à l'endroit où la page
        // les embarque. Un cadre illisible ne fait pas échouer la lecture de la page.
        self.lire_cadres_hors_processus(&page, &mut lecture, fin, 0).await;
        Some(Ok(lecture))
    }

    /// Ajoute à `lecture` les éléments des cadres hors processus embarqués par `page` (et par eux, 3 niveaux).
    fn lire_cadres_hors_processus<'a>(
        &'a self,
        page: &'a Arc<Page>,
        lecture: &'a mut LectureCdp,
        fin: Instant,
        niveau: u8,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if niveau >= 3 {
                return;
            }
            let (ox, oy, dpr) = lecture.origine;
            for cadre in self.cadres_de(&page.id).await {
                let reste = fin.saturating_duration_since(Instant::now());
                if reste < Duration::from_millis(150) || lecture.elements.len() >= MAX_ELEMENTS {
                    lecture.tronquee = true;
                    return;
                }
                let echeance = tokio::time::Instant::now() + reste;
                let Ok(b) = crate::navigateur::cadres::boite_du_cadre(page, &cadre.id, echeance).await else {
                    continue; // cadre sans boîte (caché, détaché) : rien à l'écran
                };
                let origine = Origine::Absolue {
                    ox: ox + b.x * dpr,
                    oy: oy + b.y * dpr,
                    dpr,
                    vue: Some((b.l, b.h)),
                };
                let Ok(mut l) = lire_page(&cadre, origine, reste).await else {
                    continue;
                };
                let place = MAX_ELEMENTS.saturating_sub(lecture.elements.len());
                if l.elements.len() > place {
                    l.elements.truncate(place);
                    lecture.tronquee = true;
                }
                lecture.elements.append(&mut l.elements);
                lecture.tronquee |= l.tronquee;
                let mut sous = LectureCdp { elements: vec![], origine: l.origine, ..LectureCdp::vide() };
                self.lire_cadres_hors_processus(&cadre, &mut sous, fin, niveau + 1).await;
                lecture.elements.append(&mut sous.elements);
                lecture.tronquee |= sous.tronquee;
            }
        })
    }

    /// Le texte complet d'un nœud de page (valeur d'un champ, sinon `innerText`), lecture seule.
    pub async fn texte(
        &self,
        titre: &str,
        geo: Option<crate::x11::Geo>,
        e: &Element,
        max: usize,
    ) -> Option<Result<(String, usize), String>> {
        let morceaux: Vec<&str> = e.cle_source.split('|').collect();
        if morceaux.len() != 8 || morceaux[0] != "devtools" {
            return None;
        }
        let mut page = self.page_pour(titre, geo).await?;
        if page.port.to_string() != morceaux[1] {
            return Some(Err("la page a changé depuis le regard".into()));
        }
        if page.id != morceaux[2] {
            // Un nœud d'un cadre hors processus : sa clé nomme la cible du cadre, qui doit être embarquée par la
            // page de cette fenêtre.
            let cadre = self.page_par_id(page.port, morceaux[2]).await;
            let Some(cadre) = cadre.filter(|c| c.parent.is_some()) else {
                return Some(Err("la page a changé depuis le regard".into()));
            };
            match self.sommet_de(&cadre).await {
                Some(s) if Arc::ptr_eq(&s, &page) => page = cadre,
                _ => return Some(Err("la page a changé depuis le regard".into())),
            }
        }
        if page.connexion != morceaux[3] {
            return Some(Err("la page a changé depuis le regard".into()));
        }
        let bid: i64 = morceaux[7].parse().ok()?;
        let d = Duration::from_millis(2500);
        let obj = match page
            .appeler("DOM.resolveNode", json!({"backendNodeId": bid}), d)
            .await
        {
            Ok(o) => o,
            Err(r) => return Some(Err(r)),
        };
        let Some(object_id) = obj["object"]["objectId"].as_str().map(|s| s.to_string()) else {
            return Some(Err("nœud introuvable".into()));
        };
        let fonction = format!(
            "function() {{ const n = this.nodeType === 1 ? this : this.parentElement; \
             if (this.nodeType === 1 && this.tagName === 'INPUT' && this.type === 'password') {{ \
               const k = String(this.value == null ? '' : this.value).length; return [k, '•'.repeat(Math.min(k, {max}))]; }} \
             const v =(this.nodeType === 1 && typeof this.value === 'string') ? this.value : (n ? n.innerText : this.textContent); \
             const t = String(v == null ? '' : v); return [t.length, t.slice(0, {max})]; }}"
        );
        let rep = page
            .appeler("Runtime.callFunctionOn", json!({"objectId": object_id, "functionDeclaration": fonction, "returnByValue": true, "silent": true}), d)
            .await;
        let _ = page
            .appeler(
                "Runtime.releaseObject",
                json!({"objectId": object_id}),
                Duration::from_millis(500),
            )
            .await;
        Some(match rep {
            Ok(v) => {
                let n = v["result"]["value"][0].as_u64().unwrap_or(0) as usize;
                let t = v["result"]["value"][1].as_str().unwrap_or("").to_string();
                Ok((t, n))
            }
            Err(r) => Err(r),
        })
    }

    /// Élément AT-SPI d'une page lue par DevTools (segments d'un champ date ou heure, absents de l'arbre CDP) : le DOM
    /// confirme qu'au point de clic l'élément du dessus est un contrôle de saisie actif dont la boîte contient la cible.
    /// Some(true) confirmé, Some(false) réfuté, None non vérifiable (point hors de la page : interface du navigateur).
    pub async fn verifier_dans_controle(
        &self,
        titre: &str,
        geo: Option<crate::x11::Geo>,
        e: &Element,
    ) -> Option<bool> {
        const FONCTION: &str = r#"function(b, geometrie) {
            const dpr = window.devicePixelRatio || 1;
            const dl = window.outerWidth - window.innerWidth, dh = window.outerHeight - window.innerHeight;
            const ox = geometrie ? geometrie[0] + geometrie[2] + Math.floor((dl - geometrie[2] - geometrie[3]) / 2) : window.screenX + Math.floor(dl / 2);
            const oy = geometrie ? geometrie[1] + geometrie[4] + (dh - geometrie[4] - geometrie[5]) : window.screenY + dh;
            const g = (b[0] - ox) / dpr, h = (b[1] - oy) / dpr, d = (b[0] + b[2] - ox) / dpr, bas = (b[1] + b[3] - oy) / dpr;
            const x = (g + d) / 2, y = (h + bas) / 2;
            if (![x, y].every(Number.isFinite) || x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return null;
            let hit = document.elementFromPoint(x, y);
            while (hit && hit.shadowRoot) { const p = hit.shadowRoot.elementFromPoint(x, y); if (!p || p === hit) break; hit = p; }
            if (!hit || !hit.matches('input, select, textarea')) return false;
            if (hit.matches(':disabled') || hit.closest('[inert], [aria-disabled="true"]')) return false;
            const r = hit.getBoundingClientRect();
            return r.left <= g + 2 && d - 2 <= r.right && r.top <= h + 2 && bas - 2 <= r.bottom;
        }"#;
        let page = self.page_pour(titre, geo).await?;
        let g = geo
            .map(|g| json!([g.x, g.y, g.marges.0, g.marges.1, g.marges.2, g.marges.3]))
            .unwrap_or(Value::Null);
        let expression = format!("({})({}, {})", FONCTION, json!([e.x, e.y, e.w, e.h]), g);
        let rep = page
            .appeler(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "silent": true}),
                Duration::from_millis(1200),
            )
            .await
            .ok()?;
        if rep.get("exceptionDetails").is_some() {
            return None;
        }
        rep["result"]["value"].as_bool()
    }

    /// Hit-test DOM en lecture seule : Some(true) confirmé, Some(false) réfuté, None non vérifiable.
    pub async fn verifier_cible(
        &self,
        titre: &str,
        geo: Option<crate::x11::Geo>,
        e: &Element,
    ) -> Option<bool> {
        let origine = geo.map(|g| (g.x, g.y, g.marges.0, g.marges.1, g.marges.2, g.marges.3));
        let morceaux: Vec<&str> = e.cle_source.split('|').collect();
        if morceaux.len() != 8 || morceaux[0] != "devtools" {
            return None;
        }
        let (port, id, connexion, frame, loader, racine, bid) = (
            morceaux[1],
            morceaux[2],
            morceaux[3],
            morceaux[4],
            morceaux[5],
            morceaux[6],
            morceaux[7],
        );
        let page = self.page_pour(titre, geo).await?;
        if page.port.to_string() != port || page.id != id || page.connexion != connexion {
            return Some(false);
        }
        if e.etats.iter().any(|s| s == "inactif") {
            return Some(false);
        }
        let fin = Instant::now() + Duration::from_millis(1200);
        let restant = |fin: Instant| fin.saturating_duration_since(Instant::now());
        let meme_document = |page: Arc<Page>| async move {
            let f = page
                .appeler("Page.getFrameTree", json!({}), restant(fin))
                .await
                .ok()?;
            let fr = &f["frameTree"]["frame"];
            if fr["id"].as_str() != Some(frame) || fr["loaderId"].as_str() != Some(loader) {
                return Some(false);
            }
            let d = page
                .appeler("DOM.getDocument", json!({"depth": 0}), restant(fin))
                .await
                .ok()?;
            Some(
                d["root"]["backendNodeId"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .as_deref()
                    == Some(racine),
            )
        };
        if meme_document(page.clone()).await != Some(true) {
            return Some(false);
        }
        let bid: i64 = bid.parse().ok()?;
        let obj = page
            .appeler(
                "DOM.resolveNode",
                json!({"backendNodeId": bid}),
                restant(fin),
            )
            .await
            .ok()?;
        let object_id = obj["object"]["objectId"].as_str().map(|s| s.to_string())?;
        let fonction = r#"function(point, geometrie) {
            const n = this.nodeType === 1 ? this : this.parentElement;
            if (!n || !this.isConnected || n.ownerDocument !== document) return false;
            if (n.matches(':disabled') || n.closest('[inert], [aria-disabled="true"]')) return false;
            const dpr = window.devicePixelRatio || 1;
            const dl = window.outerWidth - window.innerWidth, dh = window.outerHeight - window.innerHeight;
            // geometrie = [x, y, marge gauche, marge droite, marge haut, marge bas] de la fenêtre X11 (ombres CSD comprises dans outer*).
            const ox = geometrie ? geometrie[0] + geometrie[2] + Math.floor((dl - geometrie[2] - geometrie[3]) / 2) : window.screenX + Math.floor(dl / 2);
            const oy = geometrie ? geometrie[1] + geometrie[4] + (dh - geometrie[4] - geometrie[5]) : window.screenY + dh;
            const x = (point[0] - ox) / dpr, y = (point[1] - oy) / dpr;
            if (![x, y].every(Number.isFinite) || x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return false;
            for (let a = n; a; a = a.parentElement) {
                const s = getComputedStyle(a);
                if (s.display === 'none' || s.visibility === 'hidden' || s.visibility === 'collapse' || Number(s.opacity) === 0) return false;
            }
            let rects;
            if (this.nodeType === 1) rects = this.getClientRects();
            else { const r = document.createRange(); r.selectNodeContents(this); rects = r.getClientRects(); }
            if (!Array.from(rects).some(r => r.left <= x && x < r.right && r.top <= y && y < r.bottom)) return false;
            let hit = document.elementFromPoint(x, y);
            while (hit && hit.shadowRoot) { const deeper = hit.shadowRoot.elementFromPoint(x, y); if (!deeper || deeper === hit) break; hit = deeper; }
            return !!hit && (hit === n || n.contains(hit));
        }"#;
        let point = json!([e.x as f64 + e.w as f64 / 2.0, e.y as f64 + e.h as f64 / 2.0]);
        let geo = origine.map(|(x, y, mg, md, mh, mb)| json!([x, y, mg, md, mh, mb])).unwrap_or(Value::Null);
        let rep = page
            .appeler(
                "Runtime.callFunctionOn",
                json!({"objectId": object_id, "functionDeclaration": fonction, "arguments": [{"value": point}, {"value": geo}],
                       "returnByValue": true, "silent": true, "userGesture": false}),
                restant(fin),
            )
            .await;
        let _ = page
            .appeler(
                "Runtime.releaseObject",
                json!({"objectId": object_id}),
                Duration::from_millis(500),
            )
            .await;
        let rep = rep.ok()?;
        if rep.get("exceptionDetails").is_some() {
            return None;
        }
        match rep["result"]["value"].as_bool() {
            Some(false) => Some(false),
            Some(true) => meme_document(page).await,
            None => None,
        }
    }
}

#[allow(dead_code)] // titre, url, durée : rendus par la lecture, pas encore affichés
pub struct LectureCdp {
    pub elements: Vec<Lu>,
    pub titre: String,
    pub url: String,
    pub tronquee: bool,
    pub lecture_ms: u32,
    /// Coin haut-gauche de la zone d'affichage du document en pixels ÉCRAN, et pixels écran par pixel CSS.
    pub origine: (f64, f64, f64),
}

impl LectureCdp {
    fn vide() -> Self {
        LectureCdp {
            elements: vec![],
            titre: String::new(),
            url: String::new(),
            tronquee: false,
            lecture_ms: 0,
            origine: (0.0, 0.0, 1.0),
        }
    }
}

/// Où se trouve la zone d'affichage d'un document à l'écran.
#[derive(Clone, Copy, Debug)]
pub enum Origine {
    /// Un onglet : déduite de la géométrie X11 de la fenêtre (x, y, marges gauche, droite, haut, bas) et des
    /// mesures de la page.
    Fenetre(Option<(i32, i32, i32, i32, i32, i32)>),
    /// Un cadre hors processus : donnée par la boîte du cadre dans la page qui l'embarque. `vue` : largeur et
    /// hauteur (pixels CSS) de ce qui en est affiché — un élément hors de cette vue n'est pas à l'écran.
    Absolue {
        ox: f64,
        oy: f64,
        dpr: f64,
        vue: Option<(f64, f64)>,
    },
}

/// Les éléments d'un document (nœuds d'accessibilité + boîtes de l'instantané), projetés en pixels écran.
/// `decal` : coin haut-gauche de la zone d'affichage du document (pixels écran) ; `vue` : ce qui en est affiché.
#[allow(clippy::too_many_arguments)]
fn elements_du_document(
    noeuds: &[Value],
    doc: &Value,
    backend_ids: &[i64],
    prefixe: &str,
    decal: (f64, f64),
    dpr: f64,
    vue: Option<(f64, f64)>,
    out: &mut Vec<Lu>,
) -> bool {
    let (ox, oy) = decal;
    let (scroll_x, scroll_y) = (
        doc["scrollOffsetX"].as_f64().unwrap_or(0.0),
        doc["scrollOffsetY"].as_f64().unwrap_or(0.0),
    );
    // Boîtes de mise en page par nœud DOM (backendNodeId).
    let mut boites: HashMap<i64, (f64, f64, f64, f64)> = HashMap::new();
    if let (Some(idx), Some(bounds)) = (
        doc["layout"]["nodeIndex"].as_array(),
        doc["layout"]["bounds"].as_array(),
    ) {
        for (i, ni) in idx.iter().enumerate() {
            let Some(ni) = ni.as_i64() else { continue };
            let Some(b) = bounds.get(i).and_then(|b| b.as_array()) else {
                continue;
            };
            if b.len() == 4 {
                let (x, y, w, h) = (
                    b[0].as_f64().unwrap_or(0.0),
                    b[1].as_f64().unwrap_or(0.0),
                    b[2].as_f64().unwrap_or(0.0),
                    b[3].as_f64().unwrap_or(0.0),
                );
                if w > 0.0 && h > 0.0 {
                    if let Some(bid) = backend_ids.get(ni as usize) {
                        boites.insert(*bid, (x, y, w, h));
                    }
                }
            }
        }
    }
    // Profondeur et parent : le plus proche ancêtre RETENU dans l'arbre d'accessibilité de la page.
    let mut retenu: HashMap<String, (String, u8)> = HashMap::new(); // nodeId AX -> (cle, profondeur)
    let mut parent_ax: HashMap<String, String> = HashMap::new();
    for n in noeuds {
        if let (Some(id), Some(p)) = (n["nodeId"].as_str(), n["parentId"].as_str()) {
            parent_ax.insert(id.to_string(), p.to_string());
        }
    }
    let mut tronquee = false;
    for n in noeuds {
        if n["ignored"].as_bool().unwrap_or(false) {
            continue;
        }
        let role_ax = n["role"]["value"].as_str().unwrap_or("");
        let Some(libelle) = libelle_ax(role_ax) else {
            continue;
        };
        let nom = n["name"]["value"].as_str().unwrap_or("").trim().to_string();
        let valeur = match &n["value"]["value"] {
            Value::String(s) => s.trim().to_string(),
            Value::Number(x) => x.to_string(),
            _ => String::new(),
        };
        if matches!(libelle, "texte" | "zone" | "image" | "élément" | "cellule")
            && nom.is_empty()
            && valeur.is_empty()
        {
            continue;
        }
        let Some(bid) = n["backendDOMNodeId"].as_i64() else {
            continue;
        };
        let Some((bx, by, bw, bh)) = boites.get(&bid).copied() else {
            continue;
        };
        // Dans un cadre : ce qui a défilé hors de la vue du cadre n'est pas à l'écran.
        if let Some((vl, vh)) = vue {
            let (gx, gy) = (bx - scroll_x, by - scroll_y);
            if gx >= vl || gy >= vh || gx + bw <= 0.0 || gy + bh <= 0.0 {
                continue;
            }
        }
        let x = (bx - scroll_x) * dpr + ox;
        let y = (by - scroll_y) * dpr + oy;
        let mut etats = vec![];
        if let Some(props) = n["properties"].as_array() {
            for p in props {
                let nomp = p["name"].as_str().unwrap_or("");
                let v = &p["value"]["value"];
                let vrai = v.as_bool() == Some(true) || v.as_str() == Some("true");
                match nomp {
                    "focused" if vrai => etats.push("focus".to_string()),
                    "checked" if vrai => etats.push("coché".to_string()),
                    "selected" if vrai => etats.push("sélectionné".to_string()),
                    "disabled" if vrai => etats.push("inactif".to_string()),
                    "expanded" if vrai => etats.push("déplié".to_string()),
                    "expanded" if v.as_bool() == Some(false) => etats.push("replié".to_string()),
                    "required" if vrai => etats.push("requis".to_string()),
                    "invalid" if vrai => etats.push("invalide".to_string()),
                    "readonly" if vrai => etats.push("lecture seule".to_string()),
                    // `contenteditable` et champs : `editable` vaut « plaintext » ou « richtext ».
                    "editable"
                        if v.as_str()
                            .map(|s| !s.is_empty() && s != "false")
                            .unwrap_or(false) =>
                    {
                        etats.push("éditable".to_string())
                    }
                    "modal" if vrai => etats.push("modal".to_string()),
                    "hasPopup"
                        if v.as_str()
                            .map(|s| !s.is_empty() && s != "false")
                            .unwrap_or(false) =>
                    {
                        etats.push("menu".to_string())
                    }
                    _ => {}
                }
            }
        }
        let node_id = n["nodeId"].as_str().unwrap_or("").to_string();
        let mut parent_cle = None;
        let mut profondeur = 0u8;
        let mut p = parent_ax.get(&node_id).cloned();
        let mut garde = 0;
        while let Some(pid) = p {
            if let Some((c, d)) = retenu.get(&pid) {
                parent_cle = Some(c.clone());
                profondeur = d.saturating_add(1);
                break;
            }
            p = parent_ax.get(&pid).cloned();
            garde += 1;
            if garde > 200 {
                break;
            }
        }
        let cle = format!("{prefixe}|{bid}");
        retenu.insert(node_id, (cle.clone(), profondeur));
        if out.len() >= MAX_ELEMENTS {
            tronquee = true;
            break;
        }
        let enfants = n["childIds"]
            .as_array()
            .map(|a| a.len() as u32)
            .unwrap_or(0);
        out.push(Lu {
            cle_source: cle,
            role: libelle.to_string(),
            role_atspi: role_ax.to_string(),
            nom: nom.chars().take(120).collect(),
            texte: if valeur.is_empty() {
                None
            } else {
                Some(valeur.chars().take(240).collect())
            },
            valeur: None,
            etats,
            x: x.round() as i32,
            y: y.round() as i32,
            w: (bw * dpr).round() as i32,
            h: (bh * dpr).round() as i32,
            parent_cle,
            profondeur,
            enfants,
            source: None,
        });
    }
    tronquee
}

/// Le document de l'instantané qui appartient au cadre `frame`, et ses `backendNodeId`.
fn document_du_cadre<'a>(inst: &'a Value, strings: &[Value], frame: &str) -> Option<(&'a Value, Vec<i64>)> {
    inst["documents"].as_array()?.iter().find_map(|doc| {
        let f = doc["frameId"]
            .as_i64()
            .and_then(|i| strings.get(i as usize))
            .and_then(|v| v.as_str())?;
        (f == frame).then(|| {
            let ids = doc["nodes"]["backendNodeId"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default();
            (doc, ids)
        })
    })
}

async fn lire_page(
    page: &Arc<Page>,
    origine: Origine,
    delai: Duration,
) -> Result<LectureCdp, String> {
    let t0 = Instant::now();
    let fin = t0 + delai;
    let restant = |fin: Instant| fin.saturating_duration_since(Instant::now());
    let avant = page
        .appeler("Page.getFrameTree", json!({}), restant(fin))
        .await?;
    let (frame, loader) = (
        avant["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        avant["frameTree"]["frame"]["loaderId"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    );
    if frame.is_empty() || loader.is_empty() {
        return Err("document DevTools sans identifiant de chargement".into());
    }
    let rep = page
        .appeler(
            "Runtime.evaluate",
            json!({"expression": "JSON.stringify([window.screenX, window.screenY, window.outerWidth - window.innerWidth, window.outerHeight - window.innerHeight, window.devicePixelRatio, document.title])", "returnByValue": true}),
            restant(fin),
        )
        .await?;
    let metriques: Vec<Value> = rep["result"]["value"]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let m = |i: usize| metriques.get(i).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let (sx, sy, dl, dh, dpr_page) = (m(0), m(1), m(2), m(3), if m(4) > 0.0 { m(4) } else { 1.0 });
    let titre_doc = metriques
        .get(5)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let ax = page
        .appeler("Accessibility.getFullAXTree", json!({}), restant(fin))
        .await?;
    let inst = page
        .appeler(
            "DOMSnapshot.captureSnapshot",
            json!({"computedStyles": [], "includeDOMRects": true}),
            restant(fin),
        )
        .await?;
    let strings = inst["strings"].as_array().cloned().unwrap_or_default();
    let Some((doc, backend_ids)) = document_du_cadre(&inst, &strings, &frame) else {
        return Err("instantané DevTools d'un autre document ; réessayer".into());
    };
    let racine_dom = backend_ids.first().copied().unwrap_or(0);
    // Chrome en CSD compte ses ombres dans outerWidth/outerHeight : on les retire (marges X11) pour trouver
    // l'origine réelle de la page. Vu le 08/11 : 26 px d'écart en y sans ça (ombre du bas).
    let (ox, oy, dpr, vue) = match origine {
        Origine::Fenetre(Some((x, y, mg, md, mh, mb))) => (
            x as f64 + mg as f64 + ((dl - (mg + md) as f64) / 2.0).floor(),
            y as f64 + mh as f64 + (dh - (mh + mb) as f64),
            dpr_page,
            None,
        ),
        Origine::Fenetre(None) => (sx + (dl / 2.0).floor(), sy + dh, dpr_page, None),
        Origine::Absolue { ox, oy, dpr, vue } => (ox, oy, dpr, vue),
    };
    let prefixe = format!(
        "devtools|{}|{}|{}|{}|{}|{}",
        page.port, page.id, page.connexion, frame, loader, racine_dom
    );
    let noeuds = ax["nodes"].as_array().cloned().unwrap_or_default();
    let mut out = vec![];
    let mut tronquee = elements_du_document(&noeuds, doc, &backend_ids, &prefixe, (ox, oy), dpr, vue, &mut out);
    // Les cadres du MÊME processus (même site) : leur arbre d'accessibilité se demande par `frameId` (celui de la
    // page ne les contient pas, relevé le 12/11), leurs boîtes sont dans le même instantané, et la boîte de contenu
    // de leur élément `<iframe>` (zone d'affichage de la session) dit où ils sont.
    let locaux = crate::navigateur::cadres::cadres_locaux(&avant["frameTree"]);
    for c in locaux.iter().cloned() {
        if tronquee || Instant::now() + Duration::from_millis(120) >= fin {
            tronquee = true;
            break;
        }
        let Some((doc_c, ids_c)) = document_du_cadre(&inst, &strings, &c.id) else {
            continue;
        };
        let echeance = tokio::time::Instant::now() + restant(fin);
        let Ok(b) = crate::navigateur::cadres::boite_du_cadre(page, &c.id, echeance).await else {
            continue;
        };
        let Ok(ax_c) = page
            .appeler("Accessibility.getFullAXTree", json!({"frameId": c.id}), restant(fin))
            .await
        else {
            continue;
        };
        // La clé d'un nœud porte l'identité du document depuis lequel le JavaScript l'atteint (le cadre « de tête ») :
        // la page pour un cadre de même origine, le cadre d'une autre origine pour lui-même et ses cadres de même
        // origine. C'est la clé que P1 donne au même nœud (une seule clé par nœud : `eN`, secret noté, relecture).
        let prefixe_c = if c.tete.is_empty() {
            prefixe.clone()
        } else {
            let tete = locaux.iter().find(|t| t.id == c.tete).unwrap_or(&c);
            let racine_tete = document_du_cadre(&inst, &strings, &tete.id)
                .and_then(|(_, ids)| ids.first().copied())
                .unwrap_or(0);
            format!(
                "devtools|{}|{}|{}|{}|{}|{}",
                page.port, page.id, page.connexion, tete.id, tete.loader, racine_tete
            )
        };
        let noeuds_c = ax_c["nodes"].as_array().cloned().unwrap_or_default();
        tronquee |= elements_du_document(
            &noeuds_c,
            doc_c,
            &ids_c,
            &prefixe_c,
            (ox + b.x * dpr, oy + b.y * dpr),
            dpr,
            Some((b.l, b.h)),
            &mut out,
        );
    }
    let apres = page
        .appeler("Page.getFrameTree", json!({}), restant(fin))
        .await?;
    if apres["frameTree"]["frame"]["id"].as_str() != Some(&frame)
        || apres["frameTree"]["frame"]["loaderId"].as_str() != Some(&loader)
    {
        return Err("document changé pendant la lecture DevTools ; réessayer".into());
    }
    Ok(LectureCdp {
        elements: out,
        titre: titre_doc,
        url: page.url.lock().await.clone(),
        tronquee,
        lecture_ms: t0.elapsed().as_millis() as u32,
        origine: (ox, oy, dpr),
    })
}

/// Ce que rend `/json/list` d'un port DevTools.
#[derive(Debug, PartialEq)]
enum Liste {
    Pages(Vec<Value>),
    /// La connexion est refusée : plus personne n'écoute ce port.
    Ferme,
    /// Le port est ouvert mais la liste n'est pas venue à temps (navigateur gelé, poste chargé), ou est illisible.
    Muet,
}

/// Silences de suite de `/json/list` après lesquels les pages d'un port sont retirées (un balayage toutes les 2 s,
/// 1,5 s d'attente chacun : une dizaine de secondes).
const MUETS_MAX: u32 = 3;

/// Les pages d'un port sont-elles perdues ? Oui si le port est fermé, ou muet [`MUETS_MAX`] fois de suite — un
/// délai dépassé seul n'est pas un port fermé.
fn pages_perdues(ferme: bool, muets_de_suite: u32) -> bool {
    ferme || muets_de_suite >= MUETS_MAX
}

/// GET http://127.0.0.1:port/json/list — la liste des pages d'un port DevTools, en 1,5 s au plus.
async fn liste_pages(port: u16) -> Liste {
    let travail = async {
        let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await else {
            return Liste::Ferme;
        };
        lire_liste(&mut s, port).await.map_or(Liste::Muet, Liste::Pages)
    };
    tokio::time::timeout(Duration::from_millis(1500), travail).await.unwrap_or(Liste::Muet)
}

/// Chrome garde la connexion ouverte : on lit l'en-tête, puis exactement `Content-Length` octets.
async fn lire_liste(s: &mut TcpStream, port: u16) -> Option<Vec<Value>> {
    s.write_all(
        format!(
            "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .ok()?;
    let mut buf = Vec::new();
    let mut morceau = [0u8; 65536];
    loop {
        let fin_entete = buf.windows(4).position(|w| w == b"\r\n\r\n");
        if let Some(i) = fin_entete {
            let entete = String::from_utf8_lossy(&buf[..i]).to_lowercase();
            let longueur = entete
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().ok())
                })
                .flatten();
            match longueur {
                Some(n) if buf.len() >= i + 4 + n => break,
                Some(_) => {}
                None => {
                    // Sans longueur annoncée : la fermeture de la connexion termine le corps.
                }
            }
        }
        let n = s.read(&mut morceau).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&morceau[..n]);
        if buf.len() > 8 << 20 {
            return None;
        }
    }
    let texte = String::from_utf8_lossy(&buf);
    let corps = texte.split("\r\n\r\n").nth(1)?;
    serde_json::from_str::<Value>(corps)
        .ok()?
        .as_array()
        .cloned()
}

/// Une session WebSocket par page : commandes → réponses par id ; événements → fenêtres à relire.
async fn session(
    ws_url: String,
    mut cmd: mpsc::Receiver<Commande>,
    page: Arc<Page>,
    partage: Partage,
    reveil: Arc<Notify>,
) {
    let ws = match tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(ws_url.as_str()),
    )
    .await
    {
        Ok(Ok((ws, _))) => ws,
        _ => {
            partage.write().await.erreur(format!(
                "DevTools : page « {} » injoignable",
                page.titre.lock().await.chars().take(60).collect::<String>()
            ));
            return;
        }
    };
    let (mut tx, mut rx) = ws.split();
    let mut attentes: HashMap<u64, oneshot::Sender<Result<Value, EchecCdp>>> = HashMap::new();
    let mut suivant: u64 = 0;
    for m in ["Page.enable", "Runtime.enable"] {
        suivant += 1;
        let _ = tx
            .send(Message::Text(
                json!({"id": suivant, "method": m, "params": {}})
                    .to_string()
                    .into(),
            ))
            .await;
    }
    loop {
        tokio::select! {
            // La page est retirée du suivi : la session s'arrête et rend sa prise.
            _ = page.fin.notified() => break,
            c = cmd.recv() => {
                let Some(c) = c else { break };
                // L'appelant a renoncé pendant que la demande attendait : elle ne part pas (S8).
                if !c.jeton.demarrer() {
                    let _ = c.repondre.send(Err(EchecCdp::NonEnvoye("abandonnée avant l'envoi".into())));
                    continue;
                }
                suivant += 1;
                let msg = json!({"id": suivant, "method": c.methode, "params": c.params}).to_string();
                if tx.send(Message::Text(msg.into())).await.is_err() {
                    // Une trame peut être partie en partie : on ne prétend pas que rien n'est parti.
                    let _ = c.repondre.send(Err(EchecCdp::Inconnu("envoi DevTools interrompu".into())));
                    break;
                }
                attentes.insert(suivant, c.repondre);
            }
            m = rx.next() => {
                match m {
                    Some(Ok(Message::Text(t))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                        if let Some(id) = v["id"].as_u64() {
                            if let Some(r) = attentes.remove(&id) {
                                let res = match v.get("error") {
                                    Some(e) => Err(EchecCdp::Refuse(e["message"].as_str().unwrap_or("erreur DevTools").to_string())),
                                    None => Ok(v.get("result").cloned().unwrap_or(json!({}))),
                                };
                                let _ = r.send(res);
                            }
                        } else {
                            let meth = v["method"].as_str().unwrap_or("");
                            let principal = v["params"]["frame"]["parentId"].is_null();
                            if meth == "Page.frameNavigated" && principal {
                                if let Some(u) = v["params"]["frame"]["url"].as_str() {
                                    *page.url.lock().await = u.to_string();
                                }
                                // Une navigation ferme la boîte de dialogue éventuelle.
                                *page.dialogue.lock().await = None;
                            }
                            if meth == "Page.javascriptDialogOpening" {
                                let genre = v["params"]["type"].as_str().unwrap_or("dialogue");
                                let message: String = v["params"]["message"].as_str().unwrap_or("").chars().take(120).collect();
                                *page.dialogue.lock().await = Some(format!("{genre} « {message} »"));
                            }
                            if meth == "Page.javascriptDialogClosed" {
                                *page.dialogue.lock().await = None;
                            }
                            if page.evenements.receiver_count() > 0 {
                                let _ = page.evenements.send(v.clone());
                            }
                            if meth == "Page.frameNavigated" || meth == "Page.loadEventFired" {
                                // La fenêtre X11 qui porte ce titre est à relire.
                                let titre = page.titre.lock().await.clone();
                                let cadre = page.parent.is_some();
                                let mut b = partage.write().await;
                                // Un cadre hors processus ne porte pas le titre de la fenêtre : on relit les
                                // fenêtres dont la page est lue sur ce port.
                                let cle_port = format!("devtools|{}|", page.port);
                                let wids: Vec<Wid> = b.fenetres.values().filter(|f| if cadre {
                                    f.elements.iter().any(|e| e.cle_source.starts_with(&cle_port))
                                } else {
                                    !titre.is_empty() && f.titre.contains(&titre)
                                }).map(|f| f.wid).collect();
                                for w in wids { b.programmer(w); }
                                drop(b);
                                reveil.notify_one();
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => { let _ = tx.send(Message::Pong(p)).await; }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    // Parties sans réponse : effet inconnu. Celles encore en file (jamais prises) tombent avec `cmd` : non parties.
    for (_, r) in attentes.drain() {
        let _ = r.send(Err(EchecCdp::Inconnu("session DevTools fermée après l'envoi".into())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn ecoute() -> (TcpListener, u16) {
        let e = TcpListener::bind("127.0.0.1:0").await.expect("un port libre");
        let port = e.local_addr().expect("adresse").port();
        (e, port)
    }

    /// Relecture finale du 04/12 (C38) : un délai dépassé seul ne retire pas les pages d'un port ; une connexion
    /// refusée, ou plusieurs silences de suite, les retirent.
    #[test]
    fn un_delai_depasse_n_est_pas_un_port_ferme() {
        assert!(!pages_perdues(false, 1), "au premier silence, toutes les pages étaient jetées");
        assert!(!pages_perdues(false, MUETS_MAX - 1));
        assert!(pages_perdues(false, MUETS_MAX));
        assert!(pages_perdues(true, 1), "connexion refusée : le port est fermé");
    }

    /// `/json/list` : un port où personne n'écoute est FERMÉ ; un port qui accepte et ne répond pas à temps est MUET ;
    /// une liste rendue est lue.
    #[tokio::test]
    async fn la_liste_distingue_ferme_muet_et_pages() {
        let (e, port) = ecoute().await;
        drop(e);
        assert_eq!(liste_pages(port).await, Liste::Ferme);
        let (e, port) = ecoute().await;
        let muet = tokio::spawn(async move {
            let _prise = e.accept().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        assert_eq!(liste_pages(port).await, Liste::Muet);
        muet.abort();
        let (e, port) = ecoute().await;
        tokio::spawn(async move {
            let (mut s, _) = e.accept().await.expect("accepté");
            let mut demande = [0u8; 512];
            let _ = s.read(&mut demande).await;
            let corps = r#"[{"id":"A1","type":"page"}]"#;
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{corps}", corps.len()).as_bytes()).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        assert_eq!(liste_pages(port).await, Liste::Pages(vec![json!({"id": "A1", "type": "page"})]));
    }

    /// Relecture finale du 04/12 (C43) : aucune instruction du service ne prend deux verrous d'une page (titre,
    /// adresse, rang, dialogue). La forme de l'interblocage du lot L9 — le titre tenu en attendant l'adresse, croisé
    /// avec l'adresse tenue en attendant le titre : le service entier figé, /sante compris — restait à cinq endroits,
    /// sans cycle aujourd'hui ; une sixième ligne dans l'autre ordre suffisait à le refaire. Les lectures passent par
    /// [`Page::lire_titre`], [`Page::lire_url`], [`Page::lire_ordre`], [`Page::lire_dialogue`] : un verrou, rendu
    /// avant la suite. L'essai lit les sources (une instruction tient ici sur une ligne).
    #[test]
    fn jamais_deux_verrous_d_une_page_dans_une_instruction() {
        fn sources(d: &std::path::Path, v: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(d).expect("dossier des sources").flatten() {
                let c = e.path();
                if c.is_dir() {
                    sources(&c, v);
                } else if c.extension().is_some_and(|x| x == "rs") {
                    v.push(c);
                }
            }
        }
        let mut fichiers = vec![];
        sources(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")), &mut fichiers);
        assert!(fichiers.len() > 20, "les sources du service sont-elles lues ?");
        let verrous: Vec<String> = ["titre", "url", "ordre", "dialogue"].iter().map(|c| format!(".{c}.lock()")).collect();
        let mut doubles = vec![];
        for f in fichiers {
            let texte = std::fs::read_to_string(&f).expect("source");
            for (n, l) in texte.lines().enumerate() {
                let code = l.split("//").next().unwrap_or("");
                let prises: usize = verrous.iter().map(|v| code.matches(v.as_str()).count()).sum();
                if prises >= 2 {
                    doubles.push(format!("{}:{}", f.display(), n + 1));
                }
            }
        }
        assert!(doubles.is_empty(), "deux verrous d'une page dans une même instruction :\n{}", doubles.join("\n"));
    }

    /// La session d'une page retirée du suivi se termine et rend sa prise (C38 : elle ne finissait jamais, sa tâche
    /// tenant elle-même l'émetteur de sa file de commandes ; chaque rattachement en laissait une de plus).
    #[tokio::test]
    async fn la_session_d_une_page_retiree_se_ferme() {
        let (e, port) = ecoute().await;
        let (ferme_tx, ferme_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let (s, _) = e.accept().await.expect("accepté");
            let mut ws = tokio_tungstenite::accept_async(s).await.expect("WebSocket");
            // Jusqu'à ce que le service ferme sa prise.
            while let Some(Ok(_)) = ws.next().await {}
            let _ = ferme_tx.send(());
        });
        let partage: Partage = Arc::new(tokio::sync::RwLock::new(crate::modele::Bureau::nouveau()));
        let dt = Devtools::nouveau(partage, Arc::new(Notify::new()));
        dt.clone().attacher(port, "A1".into(), format!("ws://127.0.0.1:{port}/devtools/page/A1"), "Titre".into(), "http://127.0.0.1:1/".into(), 0, None).await;
        let page = dt.pages.lock().await.get("A1").cloned().expect("page suivie");
        // La session vit : elle tient la page (et donc l'émetteur de sa propre file).
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(Arc::strong_count(&page) >= 3, "la session tient la page");
        assert_eq!(dt.retirer(|p| p.id != "A1").await, 1);
        tokio::time::timeout(Duration::from_secs(3), ferme_rx).await.expect("la prise est rendue en moins de 3 s").expect("fermée");
        // Rattachée (le navigateur répond de nouveau) : la cible garde son numéro d'onglet.
        let numero = page.numero;
        dt.clone().attacher(port, "A1".into(), format!("ws://127.0.0.1:{port}/devtools/page/A1"), "Titre".into(), "http://127.0.0.1:1/".into(), 0, None).await;
        dt.clone().attacher(port, "B2".into(), format!("ws://127.0.0.1:{port}/devtools/page/B2"), "Autre".into(), "http://127.0.0.1:1/".into(), 1, None).await;
        let pages = dt.pages.lock().await;
        assert_eq!(pages["A1"].numero, numero, "même cible, même numéro");
        assert_ne!(pages["B2"].numero, numero);
        assert_ne!(pages["A1"].connexion, page.connexion, "une autre session : les clés d'avant ne valent plus");
    }
}
