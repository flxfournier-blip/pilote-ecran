//! `POST /navigateur` : les verbes du navigateur de l'agent (`ecran navigateur …`, `aller`, `onglets`, `onglet`,
//! `retour`, `avancer`, `recharger`, `envoyer`, `telecharger`, `dialogue`, `page`, `attendre --url|--chargement|
//! --onglet`). Plus besoin de Playwright ni d'un script DevTools à part : le navigateur de l'agent est une fenêtre
//! VISIBLE, tenue par DevTools.
//!
//! Chaque verbe rend l'enveloppe habituelle : ce qui a été fait, par quel chemin (toujours « devtools » ici), et si
//! l'effet a été RELU (adresse et titre après une navigation, fichiers du champ après un envoi, fichier sur le
//! disque après un téléchargement, boîte fermée après un dialogue). Un `true` de Chrome n'est jamais une preuve.
//!
//! Garde-fous des verbes qui agissent, les mêmes que `/agir` et `/fenetre` : appel local, même dossier d'état, STOP,
//! réservation du détenteur, cadre, souris de l'utilisateur, tour du moteur (une seule chose à la fois), garde-fous RELUS
//! après l'attente du tour, journal. Et la règle du 12/11 : on n'agit que dans un navigateur D'AGENT (lancé par
//! `ecran lancer` / `ecran navigateur ouvrir`) ; un navigateur que l'utilisateur a ouvert lui-même se lit, c'est tout.
//! Les lectures (`page`, `onglets`, `navigateurs`, `attendre`) ne réservent rien et restent permises sous STOP.
//!
//! Aucun camouflage : pas d'agent utilisateur maquillé, pas d'option qui cache l'automatisation ; un CAPTCHA se rend
//! à l'utilisateur (`ecran captcha`). Un texte de `dialogue accepter "…"` n'est jamais journalisé (sa longueur seulement).

// Un refus est rendu sous la forme de son enveloppe complète (`Err(Enveloppe)`), aussitôt convertie en réponse :
// la taille de cette variante n'a pas d'importance ici.
#![allow(clippy::result_large_err)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ecran_commun::{
    Barreau, Cible, CibleVue, Code, Effet, Enveloppe, EtapeChemin, Geste, Livraison, Options, Preuve, Requete,
    ResultatEtape,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::registre::{Entree, Juge, Provenance};
use crate::agir::devtools::Cle;
use crate::agir::{gardes, Percevoir, Refus};
use crate::devtools::Page;
use crate::pont::Etat;

/// Échéance par défaut d'un verbe du navigateur (un chargement de page peut être long), et plafond.
const DELAI_DEFAUT: f64 = 20.0;
const DELAI_MAX: f64 = 600.0;
/// Fichiers par envoi, au plus.
const FICHIERS_MAX: usize = 20;

/// Le corps de `POST /navigateur`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Demande {
    pub verbe: String,
    #[serde(default)]
    pub lecteur: String,
    #[serde(default)]
    pub etat: Option<String>,
    #[serde(default)]
    pub delai_s: Option<f64>,
    /// Le navigateur visé : son port de débogage ou le nom de son profil (sinon : celui de la fenêtre active, sinon
    /// le seul navigateur d'agent).
    #[serde(default)]
    pub navigateur: Option<String>,
    /// L'onglet visé : son numéro ou un motif (titre ou adresse) ; sinon l'onglet affiché.
    #[serde(default)]
    pub onglet: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// `aller --onglet nouveau`, `onglet nouveau`.
    #[serde(default)]
    pub nouveau: bool,
    #[serde(default)]
    pub cible: Option<Cible>,
    #[serde(default)]
    pub fichiers: Vec<String>,
    #[serde(default)]
    pub accepter: Option<bool>,
    #[serde(default)]
    pub texte: Option<String>,
    #[serde(default)]
    pub vers: Option<String>,
    /// `attendre` : `url`, `chargement` ou `onglet` ; `onglet` : `lister`, `activer`, `fermer`.
    #[serde(default)]
    pub quoi: Option<String>,
    #[serde(default)]
    pub motif: Option<String>,
    /// `api capturer [NOM]` : le nom donné à la capture ; `api garder|relancer|oublier NOM` : celui de l'appel gardé.
    #[serde(default)]
    pub nom: Option<String>,
    /// `api voir|appeler|garder` : la capture visée (identifiant, son début, son nom ; rien = la dernière).
    #[serde(default)]
    pub capture: Option<String>,
    /// `api voir|appeler|garder` : le numéro d'un échange de la capture.
    #[serde(default)]
    pub numero: Option<usize>,
    /// `api appeler|garder|relancer --param NOM=VALEUR` (au journal : les noms seulement, jamais les valeurs).
    #[serde(default)]
    pub parametres: Vec<String>,
    /// `api appeler|relancer --ecrire` : un appel qui n'est pas une lecture (POST, PUT, DELETE…) est voulu.
    #[serde(default)]
    pub ecrire: bool,
    /// `api garder --remplacer` : écrase un appel déjà gardé sous ce nom.
    #[serde(default)]
    pub remplacer: bool,
    /// `api voir --valeurs` : des exemples de valeurs (les secrets restent masqués).
    #[serde(default)]
    pub valeurs: bool,
    // Les options d'`ecran api` posées d'avance (échafaudage du 03/12/2026, lot L0a) pour que les lots suivants n'aient
    // pas à toucher cette struct : chacune est lue par le lot qui la sert (`--vers` existe déjà, plus haut). Un champ
    // qui manque à un lot s'ajoute en FIN de struct.
    /// `api capturer --site MOTIF` (répétable) : les sites gardés à la capture (lot L2).
    #[serde(default)]
    pub sites: Vec<String>,
    /// `api appeler|relancer|garder --champ CHEMIN` (répétable) : les valeurs extraites de la réponse (lot L3) ; le
    /// service ne lit que celles de `garder` (gardées avec l'appel), la commande extrait.
    #[serde(default)]
    pub champs: Vec<String>,
    /// `--csv 'LISTE:{a,b}'` : la réponse en tableau (lot L3).
    #[serde(default)]
    #[allow(dead_code)]
    pub csv: Option<String>,
    /// `--pour PARAM=PLAGE` : un appel par valeur (lot L4).
    #[serde(default)]
    #[allow(dead_code)]
    pub pour: Option<String>,
    /// `--toutes-pages` : page après page, jusqu'à la dernière (lot L4).
    #[serde(default)]
    #[allow(dead_code)]
    pub toutes_pages: bool,
    /// `--max-pages N` (1 à 100) (lot L4).
    #[serde(default)]
    #[allow(dead_code)]
    pub max_pages: Option<u32>,
    /// `--pause S` (1 à 60) : l'écart entre deux appels d'une série (lot L4).
    #[serde(default)]
    #[allow(dead_code)]
    pub pause_s: Option<f64>,
    /// `--liste CHEMIN` : la liste suivie de page en page, dans la réponse (lot L4).
    #[serde(default)]
    #[allow(dead_code)]
    pub liste: Option<String>,
    /// `relancer --comparer` : ce qui a changé depuis le relevé précédent (lot L5).
    #[serde(default)]
    #[allow(dead_code)]
    pub comparer: bool,
    /// `appeler|relancer --rendre` : la réservation implicite rendue après l'appel (fait par la commande, seule).
    #[serde(default)]
    #[allow(dead_code)]
    pub rendre: bool,
    /// `politesse --reprendre`, `surveiller --reprendre` (lots L1, L5).
    #[serde(default)]
    #[allow(dead_code)]
    pub reprendre: bool,
    /// Les sites dont les valeurs ne vont pas au lecteur de cette ligne (relecture du lot L9) : la commande y met les
    /// sites personnels du poste quand le lecteur est un agent en ligne (Claude Code, Codex) et que la ligne montrerait
    /// des valeurs. `api appeler`, `relancer` et `voir --valeurs` y sont alors refusés, rien ne part ; l'astuce d'`aller`
    /// et d'`onglet nouveau` y propose `--vers DOSSIER`. Vide : aucune restriction.
    #[serde(default)]
    pub sans_valeurs: Vec<String>,
}

/// Ce qu'un verbe rend : l'enveloppe, et des données structurées (liste d'onglets…) pour `--json`.
pub(super) struct Rendu {
    pub(super) env: Enveloppe,
    pub(super) donnees: Option<Value>,
}

impl From<Enveloppe> for Rendu {
    fn from(env: Enveloppe) -> Self {
        Rendu { env, donnees: None }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Enveloppes.

fn etape(resultat: ResultatEtape, raison: impl Into<String>, livraison: Livraison, effet: Effet) -> EtapeChemin {
    EtapeChemin {
        barreau: Barreau::A2Devtools,
        resultat,
        raison: raison.into(),
        livraison: Some(livraison),
        effet: Some(effet),
    }
}

/// Fait, et relu (`preuves[0]` est le « vérifié : … » de la première ligne).
pub(super) fn fait(verbe: &str, resume: impl Into<String>, par: &str, preuves: Vec<Preuve>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::Envoye;
    e.effet = if preuves.is_empty() {
        Effet::EnvoyeNonVerifie
    } else {
        Effet::Verifie
    };
    e.chemin = vec![etape(ResultatEtape::Reussi, par, e.livraison, e.effet)];
    e.preuves = preuves;
    e.code_sortie = Code::Succes;
    e
}

/// Lu (rien n'est parti).
pub(super) fn lu(verbe: &str, resume: impl Into<String>, par: &str, texte: Option<String>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::NonEnvoye;
    e.effet = Effet::Verifie;
    e.chemin = vec![etape(ResultatEtape::Reussi, par, e.livraison, e.effet)];
    e.code_sortie = Code::Succes;
    e.lu = texte;
    e
}

/// Pas fait, RIEN n'est parti (code 2 : introuvable, délai ; code 1 : usage).
pub(super) fn pas_fait(verbe: &str, code: Code, resume: impl Into<String>, suite: Option<&str>) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.code_sortie = code;
    e.effet = if code == Code::Usage {
        Effet::Refuse
    } else {
        Effet::SansEffetProbable
    };
    e.suite = suite.map(String::from);
    e
}

/// Envoyé, mais l'effet attendu n'a pas été relu (code 2).
pub(super) fn non_conforme(verbe: &str, resume: impl Into<String>, par: &str, effet: Effet, suite: &str) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::Envoye;
    e.effet = effet;
    e.chemin = vec![etape(
        if effet == Effet::Partiel {
            ResultatEtape::Partiel
        } else {
            ResultatEtape::SansEffet
        },
        par,
        e.livraison,
        e.effet,
    )];
    e.code_sortie = Code::Introuvable;
    e.suite = Some(suite.to_string());
    e
}

/// On ne sait pas si la commande est arrivée (code 2, jamais rejoué).
pub(super) fn peut_etre(verbe: &str, resume: impl Into<String>, par: &str) -> Enveloppe {
    let mut e = Enveloppe::pour(verbe);
    e.resume = resume.into();
    e.livraison = Livraison::PeutEtreEnvoye;
    e.effet = Effet::EnvoyeNonVerifie;
    e.chemin = vec![etape(ResultatEtape::PeutEtreEnvoye, par, e.livraison, e.effet)];
    e.code_sortie = Code::Introuvable;
    e.suite = Some("`ecran page` pour relire où en est l'onglet avant tout nouveau geste".into());
    e
}

pub(super) fn refus(verbe: &str, r: Refus) -> Enveloppe {
    let mut e = Enveloppe::usage(verbe, r.message);
    e.code_sortie = r.code;
    e.effet = Effet::Refuse;
    e.suite = r.suite;
    e
}

/// L'échec d'un appel DevTools qui EST le geste : pas parti → rien n'est parti (code 2) ; sinon peut-être parti.
pub(super) fn echec_cdp(verbe: &str, methode: &str, e: &crate::devtools::EchecCdp) -> Enveloppe {
    use crate::devtools::EchecCdp::*;
    match e {
        NonEnvoye(m) => pas_fait(
            verbe,
            Code::Introuvable,
            format!("{verbe} : {m} — rien n'est parti"),
            Some("`ecran page` pour voir l'état de l'onglet"),
        ),
        Refuse(m) => pas_fait(
            verbe,
            Code::Introuvable,
            format!("{verbe} refusé par le navigateur ({methode} : {m}) — rien n'est fait"),
            Some("`ecran page` pour voir l'état de l'onglet"),
        ),
        Inconnu(m) => peut_etre(verbe, format!("{verbe} : {m}"), methode),
    }
}

pub(super) fn court(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        format!("{t}…")
    } else {
        t
    }
}

// ---------------------------------------------------------------------------------------------------------------
// HTTP et WebSocket vers le port de débogage (boucle locale seulement, chaque étape bornée).

/// Une requête HTTP/1.1 au port DevTools : (code, corps). `chemin` commence par « / ».
async fn http_devtools(port: u16, methode: &str, chemin: &str, delai: Duration) -> Result<(u16, String), String> {
    let travail = async {
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("port {port} injoignable ({e})"))?;
        s.write_all(
            format!("{methode} {chemin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                .as_bytes(),
        )
        .await
        .map_err(|e| format!("envoi au port {port} impossible ({e})"))?;
        let mut buf = Vec::new();
        let mut morceau = [0u8; 16384];
        loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let entete = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                let longueur = entete
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().ok()))
                    .flatten();
                if longueur.is_some_and(|n| buf.len() >= i + 4 + n) {
                    break;
                }
            }
            let n = s.read(&mut morceau).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&morceau[..n]);
            if buf.len() > 4 << 20 {
                return Err("réponse DevTools trop longue".to_string());
            }
        }
        let texte = String::from_utf8_lossy(&buf).to_string();
        let code = texte
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse::<u16>().ok())
            .ok_or("réponse DevTools illisible")?;
        let corps = texte.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default();
        Ok((code, corps))
    };
    tokio::time::timeout(delai, travail)
        .await
        .map_err(|_| format!("pas de réponse du port {port} en {:.1} s", delai.as_secs_f64()))?
}

/// `a b` → `a%20b` : ce qu'il faut pour passer une adresse dans la requête de `/json/new`.
fn encoder_requete(u: &str) -> String {
    let mut s = String::with_capacity(u.len());
    for b in u.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~:/?#[]@!$&'()*+,;=%".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

type Flux = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// Une session au niveau du NAVIGATEUR (pas d'une page) : téléchargements, fermeture. Ouverte le temps d'un verbe.
struct SessionNavigateur {
    ws: Flux,
    suivant: u64,
    /// Événements reçus en attendant une réponse.
    evenements: Vec<Value>,
}

impl SessionNavigateur {
    async fn ouvrir(port: u16, echeance: Instant) -> Result<Self, String> {
        let reste = echeance.saturating_duration_since(Instant::now()).min(Duration::from_secs(4));
        let (code, corps) = http_devtools(port, "GET", "/json/version", reste).await?;
        let url = serde_json::from_str::<Value>(&corps)
            .ok()
            .filter(|_| code == 200)
            .and_then(|v| v["webSocketDebuggerUrl"].as_str().map(String::from))
            .ok_or("le navigateur ne donne pas son adresse de débogage")?;
        // Jamais ailleurs que sur la boucle locale et ce port (Chrome rend ce qu'il veut dans ce champ).
        if !url.starts_with(&format!("ws://127.0.0.1:{port}/")) && !url.starts_with(&format!("ws://localhost:{port}/")) {
            return Err("adresse de débogage inattendue (pas la boucle locale)".into());
        }
        let (ws, _) = tokio::time::timeout_at(echeance, tokio_tungstenite::connect_async(url.as_str()))
            .await
            .map_err(|_| "session du navigateur : délai".to_string())?
            .map_err(|e| format!("session du navigateur impossible ({e})"))?;
        Ok(SessionNavigateur {
            ws,
            suivant: 0,
            evenements: vec![],
        })
    }

    /// Un message (réponse ou événement), ou `None` à l'échéance / à la fermeture.
    async fn recevoir(&mut self, echeance: Instant) -> Option<Value> {
        loop {
            match tokio::time::timeout_at(echeance, self.ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        return Some(v);
                    }
                }
                Ok(Some(Ok(Message::Ping(p)))) => {
                    let _ = self.ws.send(Message::Pong(p)).await;
                }
                Ok(Some(Ok(_))) => {}
                _ => return None,
            }
        }
    }

    async fn appeler(&mut self, methode: &str, params: Value, echeance: Instant) -> Result<Value, String> {
        self.suivant += 1;
        let id = self.suivant;
        self.ws
            .send(Message::Text(json!({"id": id, "method": methode, "params": params}).to_string().into()))
            .await
            .map_err(|e| format!("{methode} : envoi impossible ({e})"))?;
        loop {
            let Some(v) = self.recevoir(echeance).await else {
                return Err(format!("{methode} : pas de réponse"));
            };
            if v["id"].as_u64() == Some(id) {
                return match v.get("error") {
                    Some(e) => Err(format!("{methode} : {}", e["message"].as_str().unwrap_or("erreur DevTools"))),
                    None => Ok(v.get("result").cloned().unwrap_or(json!({}))),
                };
            }
            if v.get("method").is_some() {
                self.evenements.push(v);
            }
        }
    }

    /// Le prochain événement (déjà reçu, ou à venir avant l'échéance).
    async fn evenement(&mut self, echeance: Instant) -> Option<Value> {
        if !self.evenements.is_empty() {
            return Some(self.evenements.remove(0));
        }
        loop {
            let v = self.recevoir(echeance).await?;
            if v.get("method").is_some() {
                return Some(v);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Quel navigateur, quel onglet.

/// Un navigateur scruté par le service.
#[derive(Clone, Debug)]
pub(super) struct Nav {
    pub(super) port: u16,
    pub(super) provenance: Provenance,
    pub(super) entree: Option<Entree>,
}

impl Nav {
    pub(super) fn nom(&self) -> String {
        match &self.entree {
            Some(e) if !e.profil.is_empty() => format!("navigateur {} (profil {})", self.port, e.profil),
            _ => format!("navigateur {}", self.port),
        }
    }
}

fn juge(e: &Etat) -> Juge {
    Juge::du_milieu(e.milieu)
}

/// Les navigateurs qui ont au moins un onglet suivi, dans l'ordre des ports.
pub(super) async fn navigateurs(e: &Etat) -> Vec<Nav> {
    let j = juge(e);
    let mut ports: Vec<u16> = e.devtools.onglets(None).await.iter().map(|p| p.port).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
        .into_iter()
        .map(|port| Nav {
            port,
            provenance: j.juger_port(port),
            entree: j.entree_du_port(port),
        })
        .collect()
}

/// Le port du navigateur dont une page est lue dans la fenêtre active.
async fn port_de_la_fenetre_active(e: &Etat) -> Option<u16> {
    let b = e.partage.read().await;
    b.fenetre_active()?
        .elements
        .iter()
        .find_map(|x| Cle::lire(&x.cle_source).map(|c| c.port))
}

/// Le navigateur visé par la demande. `ecriture` : il doit être d'agent.
pub(super) async fn choisir_navigateur(e: &Etat, d: &Demande, ecriture: bool) -> Result<Nav, Enveloppe> {
    let v = &d.verbe;
    let mut tous = navigateurs(e).await;
    // Un navigateur nommé que le service scrute déjà (registre, ports déclarés) mais dont aucun onglet n'est encore
    // suivi — il vient d'être lancé : on lui laisse le temps de s'attacher (5 s au plus), balayage relancé.
    if let Some(n) = d.navigateur.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let attendu = |tous: &[Nav]| {
            tous.iter()
                .any(|x| n.parse::<u16>().ok() == Some(x.port) || x.entree.as_ref().is_some_and(|en| en.profil == n))
        };
        let j = juge(e);
        let scrute = n.parse::<u16>().is_ok_and(|p| e.devtools.ports_actifs().contains(&p))
            || super::registre::lire(&j.etat).navigateurs.iter().any(|en| en.profil == n);
        let fin = Instant::now() + Duration::from_secs(5);
        while scrute && !attendu(&tous) && Instant::now() < fin {
            e.devtools.balayer();
            tokio::time::sleep(Duration::from_millis(150)).await;
            tous = navigateurs(e).await;
        }
    }
    if tous.is_empty() {
        return Err(pas_fait(
            v,
            Code::Introuvable,
            "aucun navigateur à port de débogage n'est ouvert",
            Some("`ecran navigateur ouvrir [URL]` lance le navigateur de l'agent (fenêtre visible)"),
        ));
    }
    let choisi = if let Some(n) = d.navigateur.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let trouve = tous.iter().find(|x| {
            n.parse::<u16>().ok() == Some(x.port) || x.entree.as_ref().is_some_and(|en| en.profil == n)
        });
        match trouve {
            Some(x) => x.clone(),
            None => {
                return Err(pas_fait(
                    v,
                    Code::Introuvable,
                    format!("navigateur « {n} » introuvable (port ou profil)"),
                    Some("`ecran navigateur liste` pour voir les navigateurs ouverts"),
                ))
            }
        }
    } else {
        let actif = port_de_la_fenetre_active(e).await;
        let agents: Vec<&Nav> = tous.iter().filter(|x| x.provenance.est_agent()).collect();
        if let Some(x) = actif.and_then(|p| tous.iter().find(|x| x.port == p)).filter(|x| !ecriture || x.provenance.est_agent()) {
            x.clone()
        } else if agents.len() == 1 {
            agents[0].clone()
        } else if agents.len() > 1 {
            // Le dernier que CET agent a ouvert ; sinon on ne devine pas.
            let mut miens: Vec<&&Nav> = agents
                .iter()
                .filter(|x| x.entree.as_ref().is_some_and(|en| en.par == d.lecteur))
                .collect();
            miens.sort_by(|a, b| {
                let ts = |n: &Nav| n.entree.as_ref().map(|en| en.ts).unwrap_or(0.0);
                ts(b).partial_cmp(&ts(a)).unwrap_or(std::cmp::Ordering::Equal)
            });
            match miens.first() {
                Some(x) => (**x).clone(),
                None => {
                    return Err(pas_fait(
                        v,
                        Code::Introuvable,
                        format!(
                            "{} navigateurs d'agent ouverts ({}) : lequel ?",
                            agents.len(),
                            agents.iter().map(|x| x.nom()).collect::<Vec<_>>().join(", ")
                        ),
                        Some("ajoute `--navigateur PORT` (ou le nom du profil)"),
                    ))
                }
            }
        } else if !ecriture && tous.len() == 1 {
            tous[0].clone()
        } else if !ecriture {
            return Err(pas_fait(
                v,
                Code::Introuvable,
                format!("{} navigateurs ouverts, aucun d'agent : lequel lire ?", tous.len()),
                Some("ajoute `--navigateur PORT`"),
            ));
        } else {
            tous[0].clone()
        }
    };
    if ecriture {
        if let Provenance::Utilisateur(r) = &choisi.provenance {
            let mut env = pas_fait(
                v,
                Code::Usage,
                format!(
                    "le {} est une fenêtre de l'utilisateur (un navigateur qu'il a ouvert lui-même : {r}) : lecture seule, \
                     rien n'y est envoyé (règle 4)",
                    choisi.nom()
                ),
                Some("`ecran navigateur ouvrir [URL]` pour piloter TON navigateur ; `ecran page` et `ecran regard` pour lire celui-ci"),
            );
            env.effet = Effet::Refuse;
            return Err(env);
        }
    }
    Ok(choisi)
}

/// L'état d'un onglet, lu à l'instant : adresse, titre, chargement, visibilité. Une boîte de dialogue JavaScript
/// ouverte bloque la page : on rend alors ce que le service savait (adresse et titre du dernier balayage).
#[derive(Clone, Debug, Default)]
struct EtatOnglet {
    url: String,
    titre: String,
    chargement: String,
    visible: bool,
    dialogue: Option<String>,
    lu: bool,
}

async fn etat_onglet(page: &Page, delai: Duration) -> EtatOnglet {
    // Un verrou à la fois, chacun dans SON instruction (lot L9) : dans un même littéral, l'adresse restait tenue
    // pendant l'attente du titre, et le balayage des pages fait l'inverse — un interblocage qui figeait tout le service.
    let dialogue = page.dialogue.lock().await.clone();
    let url = page.url.lock().await.clone();
    let titre = page.titre.lock().await.clone();
    let mut o = EtatOnglet {
        url,
        titre,
        dialogue: dialogue.clone(),
        ..Default::default()
    };
    if dialogue.is_some() {
        o.chargement = "bloqué par une boîte de dialogue".into();
        o.visible = true;
        return o;
    }
    let r = page
        .appeler(
            "Runtime.evaluate",
            json!({"expression": "JSON.stringify([location.href, document.title, document.readyState, document.visibilityState])",
                   "returnByValue": true, "silent": true}),
            delai,
        )
        .await;
    if let Some(a) = r
        .ok()
        .and_then(|v| v["result"]["value"].as_str().and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()))
        .filter(|a| a.len() == 4)
    {
        o.url = a[0].clone();
        o.titre = a[1].clone();
        o.chargement = a[2].clone();
        o.visible = a[3] == "visible";
        o.lu = true;
    }
    // Une boîte ouverte PENDANT la lecture (la réponse ne vient pas) : le dire plutôt que « illisible ».
    if !o.lu {
        o.dialogue = page.dialogue.lock().await.clone();
        if o.dialogue.is_some() {
            o.chargement = "bloqué par une boîte de dialogue".into();
            o.visible = true;
        }
    }
    o
}

fn chargement_fr(c: &str) -> &str {
    match c {
        "complete" => "chargement complet",
        "interactive" => "page utilisable, ressources en cours",
        "loading" => "en cours de chargement",
        autre => autre,
    }
}

/// L'onglet visé : `--onglet N|MOTIF`, sinon celui qui est affiché (à défaut, le plus récemment actif).
async fn choisir_onglet(e: &Etat, d: &Demande, nav: &Nav) -> Result<(Arc<Page>, EtatOnglet), Enveloppe> {
    let v = &d.verbe;
    let onglets = e.devtools.onglets(Some(nav.port)).await;
    if onglets.is_empty() {
        return Err(pas_fait(
            v,
            Code::Introuvable,
            format!("le {} n'a aucun onglet lisible", nav.nom()),
            Some("`ecran onglet nouveau [URL]`"),
        ));
    }
    let mut etats = vec![];
    for p in &onglets {
        etats.push(etat_onglet(p, Duration::from_millis(500)).await);
    }
    if let Some(m) = d.onglet.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        return match trouver_onglet(&onglets, &etats, m) {
            Ok(i) => Ok((onglets[i].clone(), etats[i].clone())),
            Err(raison) => Err(pas_fait(
                v,
                Code::Introuvable,
                raison,
                Some("`ecran onglets` pour la liste numérotée"),
            )),
        };
    }
    // L'onglet affiché ; plusieurs fenêtres du même navigateur : celui de la fenêtre active, sinon le plus récent.
    let titre_actif = e.partage.read().await.fenetre_active().map(|f| f.titre.clone());
    let mut rangs = vec![];
    for (i, p) in onglets.iter().enumerate() {
        let dans_active = titre_actif
            .as_deref()
            .is_some_and(|t| !etats[i].titre.is_empty() && t.starts_with(&etats[i].titre));
        rangs.push((!etats[i].visible, !dans_active, *p.ordre.lock().await, i));
    }
    rangs.sort();
    let i = rangs[0].3;
    Ok((onglets[i].clone(), etats[i].clone()))
}

/// Un onglet par son numéro (jamais réattribué) ou par un motif de son titre ou de son adresse (sans casse) ;
/// l'égalité de titre l'emporte, puis une correspondance unique. Sinon la raison, avec les candidats.
fn trouver_onglet(onglets: &[Arc<Page>], etats: &[EtatOnglet], motif: &str) -> Result<usize, String> {
    if let Ok(n) = motif.parse::<u64>() {
        return onglets
            .iter()
            .position(|p| p.numero == n)
            .ok_or_else(|| format!("onglet {n} introuvable (fermé ?)"));
    }
    let m = motif.to_lowercase();
    let exacts: Vec<usize> = (0..onglets.len())
        .filter(|i| etats[*i].titre.to_lowercase() == m)
        .collect();
    if exacts.len() == 1 {
        return Ok(exacts[0]);
    }
    let contient: Vec<usize> = (0..onglets.len())
        .filter(|i| etats[*i].titre.to_lowercase().contains(&m) || etats[*i].url.to_lowercase().contains(&m))
        .collect();
    match contient.len() {
        1 => Ok(contient[0]),
        0 => Err(format!("aucun onglet ne correspond à « {motif} »")),
        n => Err(format!(
            "{n} onglets correspondent à « {motif} » : {}",
            contient
                .iter()
                .map(|i| format!("{} « {} »", onglets[*i].numero, court(&etats[*i].titre, 40)))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Garde-fous d'un verbe qui agit.

pub(super) fn controler(e: &Etat, d: &Demande) -> Result<(), Refus> {
    let dossiers = &e.milieu.dossiers;
    let etat = gardes::lire(dossiers);
    gardes::controler(&etat, &d.lecteur, dossiers.est_reel())
        .and_then(|_| gardes::exiger_detenteur(&etat, &d.lecteur))
}

pub(super) fn journaliser(e: &Etat, d: &Demande, args: Vec<String>, sortie: u8, fenetre: &str) {
    gardes::journaliser(
        &e.milieu.dossiers,
        &json!({
            "ts": gardes::horodatage_local(std::time::SystemTime::now()), "agent": d.lecteur, "commande": d.verbe,
            "args": args, "sortie": sortie, "fenetre": fenetre, "par": "ecran-service",
        }),
    );
}

/// Ce qu'on écrit au journal d'une demande : jamais le texte d'un dialogue (sa longueur), jamais un contenu.
fn args_du_journal(d: &Demande) -> Vec<String> {
    let mut a = vec![];
    if let Some(q) = &d.quoi {
        a.push(q.clone());
    }
    if let Some(u) = &d.url {
        a.push(court(u, 200));
    }
    if let Some(o) = &d.onglet {
        a.push(format!("onglet={}", court(o, 60)));
    }
    match &d.cible {
        Some(Cible::Ref { id }) => a.push(id.clone()),
        Some(Cible::Texte { motif, .. }) => a.push(format!("@{}", court(motif, 60))),
        _ => {}
    }
    for f in &d.fichiers {
        a.push(court(f, 200));
    }
    if let Some(x) = d.accepter {
        a.push(if x { "accepter" } else { "refuser" }.into());
    }
    if let Some(t) = &d.texte {
        a.push(format!("texte de {} caractère(s)", t.chars().count()));
    }
    // `api appeler|relancer` : l'appel gardé, la capture, le numéro, les NOMS des paramètres (une valeur peut être
    // une donnée personnelle).
    if d.verbe == "api" {
        if let Some(n) = &d.nom {
            a.push(format!("nom={}", court(n, 40)));
        }
    }
    if let Some(c) = &d.capture {
        a.push(format!("capture={}", court(c, 60)));
    }
    if let Some(n) = d.numero {
        a.push(format!("n°{n}"));
    }
    for p in &d.parametres {
        a.push(format!("param {}", court(p.split('=').next().unwrap_or(""), 40)));
    }
    if d.ecrire {
        a.push("--ecrire".into());
    }
    if d.remplacer {
        a.push("--remplacer".into());
    }
    a
}

// ---------------------------------------------------------------------------------------------------------------
// Attendre la fin d'un chargement.

/// Attend que l'onglet soit chargé (`readyState` complet, deux lectures de suite sur la même adresse) ; `Err` si
/// une boîte de dialogue le bloque, ou à l'échéance (avec le dernier état lu).
async fn attendre_charge(page: &Page, echeance: Instant) -> Result<EtatOnglet, EtatOnglet> {
    let mut dernier = EtatOnglet::default();
    let mut precedent: Option<String> = None;
    loop {
        let o = etat_onglet(page, Duration::from_millis(800)).await;
        if o.dialogue.is_some() {
            return Err(o);
        }
        if o.lu {
            if o.chargement == "complete" && precedent.as_deref() == Some(o.url.as_str()) {
                return Ok(o);
            }
            precedent = (o.chargement == "complete").then(|| o.url.clone());
            dernier = o;
        }
        if Instant::now() + Duration::from_millis(150) >= echeance {
            return Err(dernier);
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

/// Ce qu'a donné un appel de navigation : sa réponse, ou la boîte de dialogue qui le retient.
enum Appel {
    Rendu(Result<Value, crate::devtools::EchecCdp>),
    Dialogue(String),
}

/// Un appel DevTools qui fait quitter la page (`Page.navigate`, `Page.reload`, historique), en guettant une boîte de
/// dialogue : une page qui demande confirmation avant d'être quittée (« beforeunload ») RETIENT la réponse de
/// Chrome jusqu'à ce qu'on réponde à la boîte (relevé au banc le 12/11). On rend alors la main aussitôt, en le
/// disant, au lieu d'attendre l'échéance et d'annoncer un geste « peut-être parti ».
async fn appeler_en_guettant(page: &Arc<Page>, methode: &str, params: Value, echeance: Instant) -> Appel {
    let mut rx = page.ecouter();
    let appel = page.appeler_suivi(methode, params, echeance);
    tokio::pin!(appel);
    loop {
        tokio::select! {
            r = &mut appel => return Appel::Rendu(r),
            m = rx.recv() => match m {
                Ok(v) if v["method"].as_str() == Some("Page.javascriptDialogOpening") => {
                    let genre = v["params"]["type"].as_str().unwrap_or("dialogue");
                    let message: String = v["params"]["message"].as_str().unwrap_or("").chars().take(120).collect();
                    return Appel::Dialogue(format!("{genre} « {message} »"));
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return Appel::Rendu((&mut appel).await),
            },
        }
    }
}

/// La page retient la navigation derrière une boîte de dialogue : dit, avec les deux suites possibles (code 2).
fn retenu_par_dialogue(verbe: &str, par: &str, dl: &str) -> Enveloppe {
    let quitter = dl.starts_with("beforeunload");
    let mut env = non_conforme(
        verbe,
        if quitter {
            format!("{verbe} : la page demande confirmation avant d'être quittée (boîte « Quitter la page ? ») — navigation en attente")
        } else {
            format!("{verbe} : la page est bloquée par une boîte de dialogue ({dl})")
        },
        par,
        Effet::Partiel,
        &if quitter {
            "`ecran dialogue accepter` pour quitter la page (la navigation se poursuit), `ecran dialogue refuser` pour y rester".to_string()
        } else {
            suite_dialogue(dl)
        },
    );
    env.apparus.push(ecran_commun::Apparu {
        genre: "dialogue".into(),
        titre: dl.to_string(),
        id: None,
    });
    env
}

fn suite_dialogue(d: &str) -> String {
    format!("une boîte de dialogue JavaScript est ouverte ({d}) : `ecran dialogue accepter` ou `ecran dialogue refuser`")
}

/// L'adresse à ouvrir : un schéma explicite, sinon `https://`. Jamais `javascript:` (ce serait exécuter du code dans
/// la page au lieu d'y aller) ni les pages internes du navigateur.
pub fn normaliser_url(u: &str) -> Result<String, String> {
    let u = u.trim();
    if u.is_empty() {
        return Err("adresse vide".into());
    }
    if u.chars().any(|c| c.is_control() || c == ' ') {
        return Err("adresse avec un espace ou un caractère de contrôle".into());
    }
    let bas = u.to_lowercase();
    for interdit in ["javascript:", "data:", "vbscript:", "chrome:", "chrome-extension:", "devtools:", "view-source:"] {
        if bas.starts_with(interdit) {
            return Err(format!("adresse « {interdit}… » refusée (pas une page à ouvrir)"));
        }
    }
    if bas.starts_with("http://") || bas.starts_with("https://") || bas.starts_with("file:///") || bas == "about:blank" {
        return Ok(u.to_string());
    }
    if bas.contains("://") || bas.starts_with("file:") || bas.starts_with("about:") {
        return Err(format!("schéma d'adresse non pris en charge : « {} »", court(u, 40)));
    }
    Ok(format!("https://{u}"))
}

/// Deux adresses désignent-elles la même page (sans le fragment, sans la barre finale) ?
fn meme_adresse(a: &str, b: &str) -> bool {
    let n = |s: &str| s.split('#').next().unwrap_or("").trim_end_matches('/').to_string();
    n(a) == n(b)
}

// ---------------------------------------------------------------------------------------------------------------
// Les verbes.

/// `ecran page` : où en est l'onglet de travail. Lecture.
async fn verbe_page(e: &Etat, d: &Demande) -> Rendu {
    let nav = match choisir_navigateur(e, d, false).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let (page, o) = match choisir_onglet(e, d, &nav).await {
        Ok(x) => x,
        Err(env) => return env.into(),
    };
    let a_qui = if nav.provenance.est_agent() {
        "d'agent"
    } else {
        "de l'utilisateur : lecture seule"
    };
    let mut lignes = vec![
        format!("adresse : {}", o.url),
        format!("titre : {}", o.titre),
        format!("chargement : {}", chargement_fr(&o.chargement)),
        format!("onglet {} du {} — {a_qui} ({})", page.numero, nav.nom(), nav.provenance.raison()),
    ];
    if let Some(dl) = &o.dialogue {
        lignes.push(format!("boîte de dialogue ouverte : {dl}"));
    }
    let mut env = lu(
        "page",
        format!("page « {} » — {}", court(&o.titre, 80), court(&o.url, 160)),
        if o.lu { "lue dans l'onglet" } else { "dernier état connu" },
        Some(lignes.join("\n")),
    );
    if let Some(dl) = &o.dialogue {
        env.suite = Some(suite_dialogue(dl));
    }
    Rendu {
        env,
        donnees: Some(json!({"url": o.url, "titre": o.titre, "chargement": o.chargement, "visible": o.visible,
            "dialogue": o.dialogue, "onglet": page.numero, "port": nav.port, "d_agent": nav.provenance.est_agent(),
            "provenance": nav.provenance.raison(), "profil": nav.entree.as_ref().map(|x| x.profil.clone())})),
    }
}

/// `ecran onglets` : tous les onglets de tous les navigateurs scrutés. Lecture.
async fn verbe_onglets(e: &Etat, _d: &Demande) -> Rendu {
    let navs = navigateurs(e).await;
    let mut lignes = vec![];
    let mut donnees = vec![];
    let mut total = 0;
    for nav in &navs {
        let agent = nav.provenance.est_agent();
        lignes.push(format!(
            "{} — {}",
            nav.nom(),
            if agent {
                format!("d'agent ({})", nav.provenance.raison())
            } else {
                format!("de l'utilisateur : lecture seule ({})", nav.provenance.raison())
            }
        ));
        for p in e.devtools.onglets(Some(nav.port)).await {
            let o = etat_onglet(&p, Duration::from_millis(500)).await;
            total += 1;
            lignes.push(format!(
                "{} {:>3}  {} — {}{}",
                if o.visible { "▶" } else { " " },
                p.numero,
                if o.titre.is_empty() { "(sans titre)".to_string() } else { court(&o.titre, 70) },
                court(&o.url, 110),
                o.dialogue.as_ref().map(|x| format!(" — boîte de dialogue : {x}")).unwrap_or_default()
            ));
            donnees.push(json!({"numero": p.numero, "titre": o.titre, "url": o.url, "affiche": o.visible,
                "dialogue": o.dialogue, "port": nav.port, "d_agent": agent}));
        }
    }
    let mut env = lu(
        "onglets",
        format!("{total} onglet(s) dans {} navigateur(s)", navs.len()),
        "liste des cibles",
        Some(lignes.join("\n")),
    );
    if navs.is_empty() {
        env.suite = Some("`ecran navigateur ouvrir [URL]` lance le navigateur de l'agent".into());
    }
    Rendu {
        env,
        donnees: Some(json!({"onglets": donnees})),
    }
}

/// `ecran navigateur liste` : les navigateurs scrutés, à qui ils sont, et pourquoi. Lecture.
async fn verbe_navigateurs(e: &Etat, _d: &Demande) -> Rendu {
    let navs = navigateurs(e).await;
    let mut lignes = vec![];
    let mut donnees = vec![];
    for nav in &navs {
        let n = e.devtools.onglets(Some(nav.port)).await.len();
        lignes.push(format!(
            "{} — {n} onglet(s) — {}",
            nav.nom(),
            if nav.provenance.est_agent() {
                format!("d'agent : {}", nav.provenance.raison())
            } else {
                format!("de l'utilisateur, lecture seule : {}", nav.provenance.raison())
            }
        ));
        donnees.push(json!({"port": nav.port, "onglets": n, "d_agent": nav.provenance.est_agent(),
            "provenance": nav.provenance.raison(), "profil": nav.entree.as_ref().map(|x| x.profil.clone()),
            "dossier": nav.entree.as_ref().map(|x| x.dossier.clone()),
            "telechargements": nav.entree.as_ref().map(|x| x.telechargements.clone()),
            "pid": nav.entree.as_ref().map(|x| x.pid)}));
    }
    let mut env = lu(
        "navigateur",
        format!("{} navigateur(s) à port de débogage", navs.len()),
        "registre et ports scrutés",
        Some(lignes.join("\n")),
    );
    if navs.is_empty() {
        env.suite = Some("`ecran navigateur ouvrir [URL]` lance le navigateur de l'agent".into());
    }
    Rendu {
        env,
        donnees: Some(json!({"navigateurs": donnees, "ports_scrutes": e.devtools.ports_actifs()})),
    }
}

/// Après une navigation : l'état relu, mis dans une enveloppe (réussie si la page est chargée).
fn conclure_navigation(verbe: &str, par: &str, quoi: &str, r: Result<EtatOnglet, EtatOnglet>) -> Enveloppe {
    match r {
        Ok(o) => fait(
            verbe,
            format!("{quoi} « {} » — {}", court(&o.titre, 80), court(&o.url, 160)),
            par,
            vec![Preuve::new("relu", format!("adresse et titre relus dans l'onglet, {}", chargement_fr(&o.chargement)))],
        ),
        Err(o) if o.dialogue.is_some() => {
            let dl = o.dialogue.clone().unwrap_or_default();
            let mut env = non_conforme(
                verbe,
                format!("{verbe} : la page est bloquée par une boîte de dialogue ({dl})"),
                par,
                Effet::Partiel,
                &suite_dialogue(&dl),
            );
            env.apparus.push(ecran_commun::Apparu {
                genre: "dialogue".into(),
                titre: dl,
                id: None,
            });
            env
        }
        Err(o) => non_conforme(
            verbe,
            format!(
                "{verbe} : chargement non terminé à l'échéance ({} — {})",
                if o.chargement.is_empty() { "état illisible" } else { chargement_fr(&o.chargement) },
                court(&o.url, 120)
            ),
            par,
            Effet::Partiel,
            "`ecran attendre --chargement` puis `ecran page` ; ou `--delai S` plus long",
        ),
    }
}

/// `ecran aller URL [--onglet nouveau]`.
async fn verbe_aller(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let url = match normaliser_url(d.url.as_deref().unwrap_or("")) {
        Ok(u) => u,
        Err(m) => return pas_fait("aller", Code::Usage, format!("aller : {m}"), None).into(),
    };
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    if d.nouveau {
        return ouvrir_onglet(e, d, &nav, Some(url), "aller", echeance).await.into();
    }
    let (page, avant) = match choisir_onglet(e, d, &nav).await {
        Ok(x) => x,
        Err(env) => return env.into(),
    };
    if let Some(dl) = &avant.dialogue {
        return pas_fait(
            "aller",
            Code::Introuvable,
            format!("une boîte de dialogue JavaScript est ouverte ({dl}) : la page est bloquée, rien n'est envoyé"),
            Some(&suite_dialogue(dl)),
        )
        .into();
    }
    // Relecture du 12/11 : une adresse qui sert une PIÈCE JOINTE est téléchargée par le navigateur (et la navigation
    // annulée). Le téléchargement est donc guetté dès avant la navigation, vers le dossier de l'agent : s'il part, il
    // est suivi jusqu'au bout et dit avec son chemin — jamais « sans effet probable » avec un fichier tombé en silence
    // dans le dossier du profil, et une suite qui le faisait refaire.
    let dossier = dossier_de_telechargement(e, d, &nav).ok();
    let mut guet = None;
    if let Some(dossier) = &dossier {
        if let Ok(mut s) = SessionNavigateur::ouvrir(nav.port, echeance).await {
            let pose = s
                .appeler(
                    "Browser.setDownloadBehavior",
                    json!({"behavior": "allowAndName", "downloadPath": dossier.to_string_lossy(), "eventsEnabled": true}),
                    echeance,
                )
                .await;
            if pose.is_ok() {
                guet = Some(s);
            }
        }
    }
    let v = match appeler_en_guettant(&page, "Page.navigate", json!({"url": url}), echeance).await {
        Appel::Rendu(Ok(v)) => v,
        Appel::Rendu(Err(err)) => {
            if let Some(s) = guet {
                remettre_telechargements(s).await;
            }
            return echec_cdp("aller", "Page.navigate", &err).into();
        }
        Appel::Dialogue(dl) => {
            if let Some(s) = guet {
                remettre_telechargements(s).await;
            }
            return retenu_par_dialogue("aller", "Page.navigate", &dl).into();
        }
    };
    if let (Some(s), Some(dossier)) = (guet, &dossier) {
        if v["errorText"].as_str().is_some_and(|t| t.contains("ERR_ABORTED")) {
            let mut r = suivre_telechargement(s, dossier, echeance, "aller", "Page.navigate (pièce jointe)", false, None).await;
            if r.env.ok() {
                r.env.resume = format!("l'adresse est un fichier : {}", r.env.resume);
                r.env.suite = Some("rien de plus à faire pour ce fichier ; l'onglet est resté sur sa page".into());
            }
            return r;
        }
        remettre_telechargements(s).await;
    }
    if let Some(erreur) = v["errorText"].as_str().filter(|t| !t.is_empty()) {
        // Un téléchargement (pièce jointe) annule la navigation sans erreur de réseau : pas une page.
        let telechargement = erreur.contains("ERR_ABORTED");
        return non_conforme(
            "aller",
            format!(
                "aller : {} n'a pas été ouverte ({erreur}{})",
                court(&url, 120),
                if telechargement {
                    " : pas une page, peut-être un fichier"
                } else {
                    " : l'onglet affiche maintenant la page d'erreur du navigateur"
                }
            ),
            "Page.navigate",
            Effet::Partiel,
            if telechargement {
                "un fichier a peut-être été téléchargé dans le dossier du profil : regarde-le AVANT de refaire (`ecran telecharger URL` le suivrait)"
            } else {
                "vérifie l'adresse ; `ecran retour` ramène l'onglet à la page précédente"
            },
        )
        .into();
    }
    let etat = attendre_charge(&page, echeance).await;
    let lue = etat.as_ref().ok().map(|o| o.url.clone());
    let mut env = conclure_navigation("aller", "Page.navigate", "allé à", etat);
    if let Some(u) = lue {
        astuce_api(e, d, &mut env, &u);
    }
    env.into()
}

/// Lot L9 : après une navigation réussie (`aller URL`, `onglet nouveau URL`, `navigateur ouvrir URL` d'un navigateur
/// déjà ouvert), la suite dit qu'un appel gardé part de ce site (l'adresse RELUE) : l'agent prend le raccourci au lieu
/// de cliquer. Rien n'est rejoué ; les noms des appels seulement. Sur un site de `d.sans_valeurs` (données
/// personnelles, lecteur en ligne) : `--vers DOSSIER`, jamais la commande nue.
fn astuce_api(e: &Etat, d: &Demande, env: &mut Enveloppe, url: &str) {
    use ecran_commun::api::dossier;
    if !env.ok() {
        return;
    }
    if let Some(a) = dossier::astuce(dossier::LINUX, &e.milieu.dossiers.api(), url, &d.sans_valeurs) {
        env.suite = Some(dossier::suite_avec_astuce(env.suite.take(), a));
    }
}

/// Ouvre un onglet (vide, ou sur une adresse) et attend qu'il soit suivi puis chargé ; sur une adresse, l'astuce des
/// appels gardés (lot L9).
async fn ouvrir_onglet(e: &Etat, d: &Demande, nav: &Nav, url: Option<String>, verbe: &str, echeance: Instant) -> Enveloppe {
    let sur_une_adresse = url.is_some();
    let (mut env, page) = ouvrir_onglet_suivi(e, nav, url, verbe, echeance, false).await;
    if let (true, Some(page)) = (sur_une_adresse && env.ok(), page) {
        let o = etat_onglet(&page, Duration::from_millis(800)).await;
        astuce_api(e, d, &mut env, &o.url);
    }
    env
}

/// [`ouvrir_onglet`], qui rend aussi l'onglet ouvert (s'il est suivi par le service). `arriere_plan` : l'onglet est
/// créé SANS être activé (`Target.createTarget` avec `background: true`, sur la session du navigateur) — `PUT
/// /json/new` ouvre l'onglet au premier plan, Chrome active alors sa fenêtre et le gestionnaire obéit : la fenêtre du
/// navigateur d'agent prenait le focus de l'utilisateur, et la vue changeait de bureau quand elle vivait sur un autre
/// (relecture finale du 04/12, C9 : à chaque tour d'une surveillance, à chaque question du MCP). Un onglet demandé
/// par l'agent (`onglet nouveau`) reste au premier plan : il va s'en servir, sous sa réservation.
pub(super) async fn ouvrir_onglet_suivi(
    e: &Etat,
    nav: &Nav,
    url: Option<String>,
    verbe: &str,
    echeance: Instant,
    arriere_plan: bool,
) -> (Enveloppe, Option<Arc<Page>>) {
    let avant: Vec<String> = e.devtools.onglets(Some(nav.port)).await.iter().map(|p| p.id.clone()).collect();
    let reste = echeance.saturating_duration_since(Instant::now()).min(Duration::from_secs(8));
    let par = if arriere_plan { "Target.createTarget (arrière-plan)" } else { "PUT /json/new" };
    let (code, id) = if arriere_plan {
        let mut session = match SessionNavigateur::ouvrir(nav.port, Instant::now() + reste).await {
            Ok(s) => s,
            Err(m) => {
                let env = pas_fait(
                    verbe,
                    Code::Introuvable,
                    format!("{verbe} : nouvel onglet en arrière-plan impossible ({m}) — rien n'est parti"),
                    Some("`ecran onglets` pour voir les onglets"),
                );
                return (env, None);
            }
        };
        let params = json!({"url": url.clone().unwrap_or_else(|| "about:blank".into()), "background": true});
        match session.appeler("Target.createTarget", params, Instant::now() + reste).await {
            Ok(r) => (200, r["targetId"].as_str().map(String::from)),
            Err(m) => return (peut_etre(verbe, format!("{verbe} : nouvel onglet — {m}"), par), None),
        }
    } else {
        let chemin = match &url {
            Some(u) => format!("/json/new?{}", encoder_requete(u)),
            None => "/json/new".to_string(),
        };
        match http_devtools(nav.port, "PUT", &chemin, reste).await {
            Ok((code, corps)) => (code, serde_json::from_str::<Value>(&corps).ok().and_then(|v| v["id"].as_str().map(String::from))),
            Err(m) => return (peut_etre(verbe, format!("{verbe} : nouvel onglet — {m}"), par), None),
        }
    };
    let Some(id) = id.filter(|_| code == 200) else {
        let env = pas_fait(
            verbe,
            Code::Introuvable,
            format!("{verbe} : le navigateur a refusé le nouvel onglet (HTTP {code})"),
            Some("`ecran onglets` pour voir les onglets"),
        );
        return (env, None);
    };
    // Le service doit le suivre (balayage immédiat), puis la page doit être chargée.
    let mut page = None;
    while Instant::now() < echeance {
        e.devtools.balayer();
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(p) = e.devtools.page_par_id(nav.port, &id).await {
            page = Some(p);
            break;
        }
    }
    let Some(page) = page else {
        let env = non_conforme(
            verbe,
            format!("{verbe} : onglet ouvert, mais pas encore lu par le service à l'échéance"),
            par,
            Effet::Partiel,
            "`ecran onglets` dans un instant",
        );
        return (env, None);
    };
    debug_assert!(!avant.contains(&page.id));
    let etat = if url.is_some() {
        attendre_charge(&page, echeance).await
    } else {
        Ok(etat_onglet(&page, Duration::from_millis(800)).await)
    };
    let mut env = conclure_navigation(verbe, par, &format!("onglet {} ouvert :", page.numero), etat);
    if env.ok() {
        env.preuves.push(Preuve::new("onglet", format!("nouvel onglet n° {} du {}", page.numero, nav.nom())));
    }
    (env, Some(page))
}

/// `ecran retour`, `ecran avancer` : l'historique de l'onglet.
async fn verbe_historique(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let verbe = d.verbe.as_str();
    let pas: i64 = if verbe == "retour" { -1 } else { 1 };
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let (page, avant) = match choisir_onglet(e, d, &nav).await {
        Ok(x) => x,
        Err(env) => return env.into(),
    };
    if let Some(dl) = &avant.dialogue {
        return pas_fait(verbe, Code::Introuvable, format!("page bloquée par une boîte de dialogue ({dl}) : rien n'est envoyé"), Some(&suite_dialogue(dl))).into();
    }
    let h = match page.appeler_suivi("Page.getNavigationHistory", json!({}), echeance).await {
        Ok(h) => h,
        Err(err) => {
            return pas_fait(verbe, Code::Introuvable, format!("{verbe} : historique illisible ({err}) — rien n'est parti"), None).into()
        }
    };
    let courant = h["currentIndex"].as_i64().unwrap_or(-1);
    let cible = h["entries"].get((courant + pas).max(-1) as usize).filter(|_| courant + pas >= 0);
    let Some(entree) = cible else {
        return pas_fait(
            verbe,
            Code::Introuvable,
            if pas < 0 {
                "retour : pas de page précédente dans cet onglet — rien n'est parti"
            } else {
                "avancer : pas de page suivante dans cet onglet — rien n'est parti"
            },
            Some("`ecran page` pour voir où est l'onglet"),
        )
        .into();
    };
    let (Some(id), voulue) = (entree["id"].as_i64(), entree["url"].as_str().unwrap_or("").to_string()) else {
        return pas_fait(verbe, Code::Introuvable, format!("{verbe} : entrée d'historique illisible — rien n'est parti"), None).into();
    };
    match appeler_en_guettant(&page, "Page.navigateToHistoryEntry", json!({"entryId": id}), echeance).await {
        Appel::Rendu(Ok(_)) => {}
        Appel::Rendu(Err(err)) => return echec_cdp(verbe, "Page.navigateToHistoryEntry", &err).into(),
        Appel::Dialogue(dl) => return retenu_par_dialogue(verbe, "Page.navigateToHistoryEntry", &dl).into(),
    }
    // L'adresse doit devenir celle de l'entrée visée, puis la page être chargée.
    let mut etat = Err(EtatOnglet::default());
    while Instant::now() + Duration::from_millis(150) < echeance {
        let o = etat_onglet(&page, Duration::from_millis(800)).await;
        if o.dialogue.is_some() {
            etat = Err(o);
            break;
        }
        if o.lu && meme_adresse(&o.url, &voulue) {
            etat = attendre_charge(&page, echeance).await;
            break;
        }
        // Relecture du 12/11 : la page de Chrome « Confirmer le nouvel envoi du formulaire » (une entrée née d'un
        // envoi) — on n'attend pas l'échéance pour rien, et on ne conseille pas de recharger.
        if o.lu && page_d_erreur_du_navigateur(&o.url) && o.chargement == "complete" {
            return non_conforme(
                verbe,
                format!(
                    "{verbe} : l'onglet affiche la page de renvoi de formulaire du navigateur pour {} — rien n'a été renvoyé ; recharger RENVERRAIT le formulaire",
                    court(&voulue, 100)
                ),
                "Page.navigateToHistoryEntry",
                Effet::Partiel,
                "ne recharge pas : `ecran aller URL` (GET) pour redemander une page, ou `ecran retour` pour revenir",
            )
            .into();
        }
        etat = Err(o);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let par = "Page.navigateToHistoryEntry";
    match etat {
        Ok(o) if !meme_adresse(&o.url, &voulue) => non_conforme(
            verbe,
            format!("{verbe} : l'onglet est sur {} au lieu de {}", court(&o.url, 100), court(&voulue, 100)),
            par,
            Effet::SansEffetProbable,
            "`ecran page` pour relire",
        )
        .into(),
        autre => conclure_navigation(verbe, par, if pas < 0 { "revenu à" } else { "avancé à" }, autre).into(),
    }
}

/// La page de Chrome qui demande de renvoyer un formulaire (ERR_CACHE_MISS), ou toute page d'erreur du navigateur.
fn page_d_erreur_du_navigateur(url: &str) -> bool {
    url.starts_with("chrome-error://")
}

/// Recharger cet onglet renverrait-il un formulaire ? (`Page.getNavigationHistory` → l'entrée courante.) Rend
/// pourquoi. L'entrée née d'un envoi de formulaire (`transitionType` « form_submit ») — même après une redirection :
/// dans le doute, on ne renvoie pas — ou la page de renvoi de Chrome affichée sur une telle entrée.
pub fn renverrait_un_formulaire(historique: &Value, url_affichee: &str) -> Option<String> {
    let i = historique["currentIndex"].as_i64()?;
    let entree = historique["entries"].get(usize::try_from(i).ok()?)?;
    let transition = entree["transitionType"].as_str().unwrap_or("");
    let adresse = entree["url"].as_str().unwrap_or("");
    if transition == "form_submit" {
        return Some(format!("la page affichée est née d'un envoi de formulaire vers {}", court(adresse, 100)));
    }
    if page_d_erreur_du_navigateur(url_affichee) || page_d_erreur_du_navigateur(adresse) {
        return Some("l'onglet affiche une page d'erreur du navigateur (« Confirmer le nouvel envoi du formulaire » ?)".into());
    }
    None
}

/// `ecran recharger`.
async fn verbe_recharger(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let (page, avant) = match choisir_onglet(e, d, &nav).await {
        Ok(x) => x,
        Err(env) => return env.into(),
    };
    if let Some(dl) = &avant.dialogue {
        return pas_fait("recharger", Code::Introuvable, format!("page bloquée par une boîte de dialogue ({dl}) : rien n'est envoyé"), Some(&suite_dialogue(dl))).into();
    }
    // Relecture du 12/11 : `Page.reload` passe outre la confirmation « renvoyer le formulaire ? » que Chrome demande
    // à un humain — un rechargement après un dépôt (déclaration, paiement, envoi) le RENVOYAIT, avec ✓ et code 0.
    // L'entrée courante de l'historique née d'un envoi de formulaire, ou la page de renvoi de Chrome : refusé.
    match page.appeler_suivi("Page.getNavigationHistory", json!({}), echeance).await {
        Ok(h) => {
            if let Some(m) = renverrait_un_formulaire(&h, &avant.url) {
                return pas_fait(
                    "recharger",
                    Code::Introuvable,
                    format!("recharger renverrait le formulaire envoyé ({m}) : rien n'est parti"),
                    Some("pour relire la page sans rien renvoyer : `ecran page` ; pour la redemander (GET) : `ecran aller URL`"),
                )
                .into();
            }
        }
        Err(err) => {
            return pas_fait(
                "recharger",
                Code::Introuvable,
                format!("recharger : historique de l'onglet illisible ({err}) — on ne sait pas s'il renverrait un formulaire, rien n'est parti"),
                Some("`ecran page` pour relire ; `ecran aller URL` pour redemander la page"),
            )
            .into()
        }
    }
    let loader = |v: &Value| v["frameTree"]["frame"]["loaderId"].as_str().unwrap_or("").to_string();
    let l0 = page
        .appeler_suivi("Page.getFrameTree", json!({}), echeance)
        .await
        .map(|v| loader(&v))
        .unwrap_or_default();
    match appeler_en_guettant(&page, "Page.reload", json!({}), echeance).await {
        Appel::Rendu(Ok(_)) => {}
        Appel::Rendu(Err(err)) => return echec_cdp("recharger", "Page.reload", &err).into(),
        Appel::Dialogue(dl) => return retenu_par_dialogue("recharger", "Page.reload", &dl).into(),
    }
    // Un NOUVEAU chargement doit apparaître (identifiant de chargement différent), puis se terminer.
    let mut nouveau = false;
    while Instant::now() + Duration::from_millis(150) < echeance {
        if page.dialogue.lock().await.is_some() {
            break;
        }
        if let Ok(v) = page
            .appeler("Page.getFrameTree", json!({}), Duration::from_millis(800))
            .await
        {
            let l = loader(&v);
            if !l.is_empty() && l != l0 {
                nouveau = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let etat = attendre_charge(&page, echeance).await;
    match etat {
        Ok(_) if !nouveau => non_conforme(
            "recharger",
            "recharger : aucun nouveau chargement relu dans l'onglet",
            "Page.reload",
            Effet::SansEffetProbable,
            "`ecran page` pour relire",
        )
        .into(),
        autre => conclure_navigation("recharger", "Page.reload", "rechargé", autre).into(),
    }
}

/// `ecran onglet N|MOTIF` (activer), `ecran onglet nouveau [URL]`, `ecran onglet fermer [N|MOTIF]`.
async fn verbe_onglet(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    match d.quoi.as_deref().unwrap_or("activer") {
        "nouveau" => {
            let url = match d.url.as_deref().map(normaliser_url).transpose() {
                Ok(u) => u,
                Err(m) => return pas_fait("onglet", Code::Usage, format!("onglet nouveau : {m}"), None).into(),
            };
            ouvrir_onglet(e, d, &nav, url, "onglet", echeance).await.into()
        }
        "fermer" => {
            let (page, o) = match choisir_onglet(e, d, &nav).await {
                Ok(x) => x,
                Err(env) => return env.into(),
            };
            let restants = e.devtools.onglets(Some(nav.port)).await.len().saturating_sub(1);
            let reste = echeance.saturating_duration_since(Instant::now()).min(Duration::from_secs(5));
            if let Err(m) = http_devtools(nav.port, "GET", &format!("/json/close/{}", page.id), reste).await {
                return peut_etre("onglet", format!("onglet fermer : {m}"), "/json/close").into();
            }
            // Relu : la cible a disparu de la liste du navigateur.
            let mut ferme = false;
            while Instant::now() + Duration::from_millis(100) < echeance {
                match http_devtools(nav.port, "GET", "/json/list", Duration::from_millis(1500)).await {
                    Ok((200, corps)) => {
                        let encore = serde_json::from_str::<Value>(&corps)
                            .ok()
                            .and_then(|v| v.as_array().map(|a| a.iter().any(|c| c["id"].as_str() == Some(page.id.as_str()))))
                            .unwrap_or(true);
                        if !encore {
                            ferme = true;
                            break;
                        }
                    }
                    // Le dernier onglet fermé ferme le navigateur : le port ne répond plus.
                    Err(_) if restants == 0 => {
                        ferme = true;
                        break;
                    }
                    _ => {}
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            e.devtools.balayer();
            if !ferme {
                return non_conforme(
                    "onglet",
                    format!("onglet {} « {} » : toujours ouvert (une boîte « Quitter la page ? » le retient peut-être)", page.numero, court(&o.titre, 60)),
                    "/json/close",
                    Effet::SansEffetProbable,
                    "`ecran onglets` ; `ecran dialogue accepter` si une boîte de dialogue est ouverte",
                )
                .into();
            }
            let mut env = fait(
                "onglet",
                format!("onglet {} fermé « {} »", page.numero, court(&o.titre, 60)),
                "/json/close",
                vec![Preuve::new("relu", format!("l'onglet n'est plus dans la liste du navigateur ; {restants} onglet(s) restant(s)"))],
            );
            if restants == 0 {
                env.preuves.push(Preuve::new("navigateur", "c'était le dernier onglet : le navigateur s'est fermé"));
            }
            env.into()
        }
        _ => {
            if d.onglet.as_deref().map(str::trim).unwrap_or("").is_empty() {
                return pas_fait("onglet", Code::Usage, "onglet : un numéro ou un motif (titre, adresse)", Some("`ecran onglets` pour la liste")).into();
            }
            let (page, o) = match choisir_onglet(e, d, &nav).await {
                Ok(x) => x,
                Err(env) => return env.into(),
            };
            if o.visible && o.dialogue.is_none() && o.lu {
                let mut env = Enveloppe::pour("onglet");
                env.resume = format!("onglet {} « {} » déjà affiché", page.numero, court(&o.titre, 60));
                env.effet = Effet::DejaFait;
                env.code_sortie = Code::Succes;
                env.chemin = vec![etape(ResultatEtape::Reussi, "relu affiché", Livraison::NonEnvoye, Effet::DejaFait)];
                return env.into();
            }
            let reste = echeance.saturating_duration_since(Instant::now()).min(Duration::from_secs(5));
            match http_devtools(nav.port, "GET", &format!("/json/activate/{}", page.id), reste).await {
                Ok((200, _)) => {}
                Ok((code, _)) => {
                    return pas_fait("onglet", Code::Introuvable, format!("onglet {} : activation refusée par le navigateur (HTTP {code})", page.numero), Some("`ecran onglets`")).into()
                }
                Err(m) => return peut_etre("onglet", format!("onglet {} : {m}", page.numero), "/json/activate").into(),
            }
            let mut dernier = o;
            while Instant::now() + Duration::from_millis(100) < echeance {
                dernier = etat_onglet(&page, Duration::from_millis(600)).await;
                if dernier.visible {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !dernier.visible {
                return non_conforme(
                    "onglet",
                    format!("onglet {} « {} » : activation envoyée, onglet non relu affiché", page.numero, court(&dernier.titre, 60)),
                    "/json/activate",
                    Effet::SansEffetProbable,
                    "`ecran onglets` pour relire lequel est affiché",
                )
                .into();
            }
            fait(
                "onglet",
                format!("onglet {} affiché « {} » — {}", page.numero, court(&dernier.titre, 60), court(&dernier.url, 120)),
                "/json/activate",
                vec![Preuve::new("relu", "l'onglet se dit affiché (visibilityState)")],
            )
            .into()
        }
    }
}

/// `ecran dialogue accepter|refuser [texte]` : répond à la boîte JavaScript ouverte (alert, confirm, prompt,
/// beforeunload) d'un onglet d'un navigateur d'agent.
async fn verbe_dialogue(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let Some(accepter) = d.accepter else {
        return pas_fait("dialogue", Code::Usage, "dialogue : `accepter` ou `refuser`", None).into();
    };
    // Relecture du 12/11 : sans `--navigateur` ni `--onglet`, seulement la boîte du navigateur où l'agent travaille
    // (choisi comme pour les autres verbes) et de l'onglet affiché — une boîte restée ouverte dans un AUTRE
    // navigateur d'agent (une session morte, derrière) était acceptée par un agent qui croyait répondre à la sienne.
    let explicite = d.navigateur.as_deref().is_some_and(|n| !n.trim().is_empty())
        || d.onglet.as_deref().is_some_and(|o| !o.trim().is_empty());
    let vise: Option<(u16, String)> = if explicite {
        None
    } else {
        let nav = match choisir_navigateur(e, d, true).await {
            Ok(n) => n,
            Err(env) => return env.into(),
        };
        match choisir_onglet(e, d, &nav).await {
            Ok((p, _)) => Some((nav.port, p.id.clone())),
            Err(env) => return env.into(),
        }
    };
    // Les onglets qui ont une boîte ouverte, dans les navigateurs d'agent (ou celui qui est nommé).
    let mut ouverts = vec![];
    let mut chez_l_utilisateur = None;
    for nav in navigateurs(e).await {
        if let Some(n) = d.navigateur.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            if n.parse::<u16>().ok() != Some(nav.port) && !nav.entree.as_ref().is_some_and(|x| x.profil == n) {
                continue;
            }
        }
        // Les cadres hors processus ouvrent leurs boîtes sur leur propre session : on les compte avec leur onglet.
        let mut pages = e.devtools.onglets(Some(nav.port)).await;
        let mut cadres = vec![];
        for p in &pages {
            cadres.extend(e.devtools.cadres_de(&p.id).await);
        }
        pages.extend(cadres);
        for p in pages {
            if let Some(dl) = p.dialogue.lock().await.clone() {
                if nav.provenance.est_agent() {
                    ouverts.push((nav.clone(), p.clone(), dl));
                } else {
                    chez_l_utilisateur = Some((nav.clone(), dl));
                }
            }
        }
    }
    if let Some(m) = d.onglet.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        let m = m.to_lowercase();
        let mut gardes_ = vec![];
        for (nav, p, dl) in ouverts {
            let t = p.titre.lock().await.to_lowercase();
            if m.parse::<u64>().ok() == Some(p.numero) || t.contains(&m) {
                gardes_.push((nav, p, dl));
            }
        }
        ouverts = gardes_;
    }
    if let Some((port, id)) = &vise {
        let (ici, ailleurs): (Vec<_>, Vec<_>) = ouverts
            .into_iter()
            .partition(|(nav, p, _)| nav.port == *port && (p.id == *id || p.parent.as_deref() == Some(id.as_str())));
        if ici.is_empty() && !ailleurs.is_empty() {
            return pas_fait(
                "dialogue",
                Code::Introuvable,
                format!(
                    "aucune boîte de dialogue dans l'onglet où tu travailles ; il y en a ailleurs : {} — rien n'est envoyé",
                    ailleurs
                        .iter()
                        .map(|(nav, p, dl)| format!("{}, onglet {} ({dl})", nav.nom(), p.numero))
                        .collect::<Vec<_>>()
                        .join(" ; ")
                ),
                Some("si c'est bien celle-là : `ecran dialogue accepter|refuser --navigateur PORT --onglet N`"),
            )
            .into();
        }
        ouverts = ici;
    }
    if ouverts.is_empty() {
        return match chez_l_utilisateur {
            Some((nav, dl)) => {
                let mut env = pas_fait(
                    "dialogue",
                    Code::Usage,
                    format!("la boîte de dialogue ({dl}) est dans le {}, une fenêtre de l'utilisateur : lecture seule, rien n'est envoyé (règle 4)", nav.nom()),
                    None,
                );
                env.effet = Effet::Refuse;
                env.into()
            }
            None => pas_fait(
                "dialogue",
                Code::Introuvable,
                "aucune boîte de dialogue JavaScript ouverte dans un navigateur d'agent — rien n'est envoyé",
                Some("`ecran page` pour voir l'état de l'onglet"),
            )
            .into(),
        };
    }
    if ouverts.len() > 1 {
        return pas_fait(
            "dialogue",
            Code::Introuvable,
            format!(
                "{} boîtes de dialogue ouvertes : {}",
                ouverts.len(),
                ouverts.iter().map(|(_, p, dl)| format!("onglet {} ({dl})", p.numero)).collect::<Vec<_>>().join(", ")
            ),
            Some("précise `--onglet N`"),
        )
        .into();
    }
    let (_, page, dl) = ouverts.remove(0);
    let genre = dl.split_whitespace().next().unwrap_or("dialogue").to_string();
    if d.texte.is_some() && genre != "prompt" {
        return pas_fait(
            "dialogue",
            Code::Usage,
            format!("un texte ne se donne qu'à une boîte de saisie (prompt) ; celle-ci est : {dl} — rien n'est envoyé"),
            None,
        )
        .into();
    }
    let mut rx = page.ecouter();
    let mut params = json!({"accept": accepter});
    if let Some(t) = d.texte.as_deref().filter(|_| accepter) {
        params["promptText"] = json!(t);
    }
    if let Err(err) = page.appeler_suivi("Page.handleJavaScriptDialog", params, echeance).await {
        return echec_cdp("dialogue", "Page.handleJavaScriptDialog", &err).into();
    }
    // Relu : la boîte est fermée (événement de la page, ou état de la session).
    let limite = echeance.min(Instant::now() + Duration::from_secs(3));
    let mut fermee = false;
    while Instant::now() < limite {
        if page.dialogue.lock().await.is_none() {
            fermee = true;
            break;
        }
        match tokio::time::timeout_at(limite, rx.recv()).await {
            Ok(Ok(v)) if v["method"].as_str() == Some("Page.javascriptDialogClosed") => {
                fermee = true;
                break;
            }
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            _ => tokio::time::sleep(Duration::from_millis(60)).await,
        }
    }
    let fait_ = if accepter { "accepté" } else { "refusé" };
    if !fermee {
        return non_conforme(
            "dialogue",
            format!("dialogue {fait_} ({dl}) : réponse envoyée, boîte non relue fermée"),
            "Page.handleJavaScriptDialog",
            Effet::SansEffetProbable,
            "`ecran page` pour relire",
        )
        .into();
    }
    let mut preuves = vec![Preuve::new("relu", "la boîte de dialogue est fermée")];
    if let Some(t) = d.texte.as_deref().filter(|_| accepter) {
        preuves.push(Preuve::new("saisie", format!("texte de {} caractère(s) donné à la boîte", t.chars().count())));
    }
    // Une autre boîte a pu s'ouvrir aussitôt (une page qui enchaîne) : le dire.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut env = fait("dialogue", format!("dialogue {fait_} ({dl})"), "Page.handleJavaScriptDialog", preuves);
    if let Some(suivante) = page.dialogue.lock().await.clone() {
        env.apparus.push(ecran_commun::Apparu {
            genre: "dialogue".into(),
            titre: suivante.clone(),
            id: None,
        });
        env.suite = Some(suite_dialogue(&suivante));
    }
    env.into()
}

/// Les barreaux DevTools du service, pour trouver une cible de page (`eN` ou `@"texte"`).
fn barreau(e: &Etat) -> crate::agir::devtools::BarreauDevtools {
    crate::agir::devtools::BarreauDevtools::nouveau(&crate::agir::Ressources {
        partage: e.partage.clone(),
        lecteur: e.cibles.clone(),
        devtools: e.devtools.clone(),
        diffusion: e.diffusion.clone(),
        milieu: e.milieu,
    })
}

/// Une cible de PAGE (clé DevTools) : `eN` du modèle, ou `@"texte"` cherché dans la page de la fenêtre active.
async fn cible_de_page(e: &Etat, verbe: &str, cible: &Cible, echeance: Instant) -> Result<crate::agir::Candidat, Enveloppe> {
    let relire = Some("`ecran regard` (ou `ecran champs`) pour relire la page et ses références");
    match cible {
        Cible::Ref { id } => {
            let b = e.partage.read().await;
            let Some((f, el)) = b.trouver(id) else {
                return Err(pas_fait(verbe, Code::Usage, format!("{id} : référence inconnue"), relire));
            };
            if Cle::lire(&el.cle_source).is_none() {
                return Err(pas_fait(
                    verbe,
                    Code::Introuvable,
                    format!("{id} ({} « {} ») n'est pas un élément lu dans la page par DevTools — rien n'est envoyé", el.role, court(&el.nom, 40)),
                    relire,
                ));
            }
            Ok(crate::agir::Candidat::depuis_element(el, f.wid, &f.titre, &f.app))
        }
        Cible::Texte { .. } => {
            let t = barreau(e).trouver(cible, echeance).await;
            match t.candidats.len() {
                1 => Ok(t.candidats.into_iter().next().unwrap_or_else(crate::agir::Candidat::vide)),
                0 => Err(pas_fait(verbe, Code::Introuvable, format!("cible introuvable dans la page ({})", t.raison), relire)),
                n => Err(pas_fait(
                    verbe,
                    Code::Introuvable,
                    format!(
                        "{n} éléments de la page correspondent : {}",
                        t.candidats.iter().take(6).map(|c| c.ligne()).collect::<Vec<_>>().join(" ; ")
                    ),
                    Some("désigne-le par sa référence eN (`ecran regard`)"),
                )),
            }
        }
        _ => Err(pas_fait(verbe, Code::Usage, format!("{verbe} : la cible est une référence eN ou un @\"texte\" de la page"), relire)),
    }
}

/// La règle des fenêtres de l'utilisateur (provenance du navigateur) sur une cible de page.
async fn refus_utilisateur(e: &Etat, c: &crate::agir::Candidat) -> Result<(), Refus> {
    let mut g = gardes::GardesFichiers::nouveau(e.milieu.dossiers.clone());
    g.partage = Some(e.partage.clone());
    g.juge = juge(e);
    g.refus_utilisateur(c, None).await
}

/// Ce que le champ de fichier dit de lui : `function() → {genre, multiple, inactif}`.
const CHAMP_FICHIER: &str = "function() { let e = this.nodeType === 1 ? this : this.parentElement; \
    if (e && e.tagName === 'LABEL' && e.control) e = e.control; \
    if (!e || !e.isConnected) return {genre: 'absent'}; \
    if (e.tagName !== 'INPUT' || String(e.type).toLowerCase() !== 'file') return {genre: 'autre', quoi: e.tagName.toLowerCase() + (e.type ? '[' + e.type + ']' : '')}; \
    return {genre: 'fichier', multiple: !!e.multiple, inactif: e.matches(':disabled')}; }";
/// Le champ de fichier lui-même (celui d'un libellé) : `function() → élément`.
const CONTROLE_FICHIER: &str = "function() { let e = this.nodeType === 1 ? this : this.parentElement; \
    return (e && e.tagName === 'LABEL' && e.control) ? e.control : e; }";
/// Ce que le champ porte après l'envoi : `function() → [[nom, octets], …]` (jamais le contenu).
const FICHIERS_DU_CHAMP: &str = "function() { let e = this.nodeType === 1 ? this : this.parentElement; \
    if (e && e.tagName === 'LABEL' && e.control) e = e.control; \
    return Array.from((e && e.files) || []).map(f => [f.name, f.size]); }";

/// Avant l'envoi : un écouteur unique de `change`, posé en CAPTURE sur le champ (il passe avant le gestionnaire de la
/// page), note les noms et tailles que la page reçoit — une zone de dépôt téléverse puis vide le champ (`value = ''`).
const ECOUTER_LE_CHANGEMENT: &str = "function() { let e = this.nodeType === 1 ? this : this.parentElement; \
    if (e && e.tagName === 'LABEL' && e.control) e = e.control; \
    if (!e) return false; e.__ecranRecu = null; \
    e.addEventListener('change', function() { e.__ecranRecu = Array.from(e.files || []).map(f => [f.name, f.size]); }, {once: true, capture: true}); \
    return true; }";
/// Ce que l'écouteur a vu passer : `function() → [[nom, octets], …] | null`.
const RECU_PAR_LA_PAGE: &str = "function() { let e = this.nodeType === 1 ? this : this.parentElement; \
    if (e && e.tagName === 'LABEL' && e.control) e = e.control; \
    return (e && e.__ecranRecu) || null; }";

/// Un fichier à envoyer : chemin absolu, fichier ordinaire, lisible. Rend (chemin canonique, nom, taille).
pub fn fichier_lisible(chemin: &str) -> Result<(PathBuf, String, u64), String> {
    let p = Path::new(chemin);
    if !p.is_absolute() {
        return Err(format!("« {} » : chemin absolu attendu", court(chemin, 120)));
    }
    let m = std::fs::metadata(p).map_err(|e| format!("« {} » : introuvable ou illisible ({e})", court(chemin, 120)))?;
    if !m.is_file() {
        return Err(format!("« {} » n'est pas un fichier", court(chemin, 120)));
    }
    std::fs::File::open(p).map_err(|e| format!("« {} » : lecture refusée ({e})", court(chemin, 120)))?;
    let canon = std::fs::canonicalize(p).map_err(|e| format!("« {} » : {e}", court(chemin, 120)))?;
    let nom = canon
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok((canon, nom, m.len()))
}

/// `ecran envoyer eN FICHIER…` : pose des fichiers dans un `<input type=file>`, sans boîte de sélection, et RELIT
/// ce que le champ porte. Le formulaire n'est pas validé.
async fn verbe_envoyer(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "envoyer";
    let Some(cible) = &d.cible else {
        return pas_fait(v, Code::Usage, "envoyer eN FICHIER… : la référence du champ de fichier manque", None).into();
    };
    if d.fichiers.is_empty() || d.fichiers.len() > FICHIERS_MAX {
        return pas_fait(v, Code::Usage, format!("envoyer : de 1 à {FICHIERS_MAX} fichier(s)"), None).into();
    }
    let mut fichiers = vec![];
    for f in &d.fichiers {
        match fichier_lisible(f) {
            Ok(x) => fichiers.push(x),
            Err(m) => return pas_fait(v, Code::Usage, format!("envoyer : {m} — rien n'est envoyé"), None).into(),
        }
    }
    let c = match cible_de_page(e, v, cible, echeance).await {
        Ok(c) => c,
        Err(env) => return env.into(),
    };
    if let Err(r) = refus_utilisateur(e, &c).await {
        return refus(v, r).into();
    }
    let Some(cle) = c.cle.as_deref().and_then(Cle::lire) else {
        return pas_fait(v, Code::Introuvable, "cible sans clé DevTools", None).into();
    };
    let Some(page) = e.devtools.page_par_id(cle.port, &cle.page).await.filter(|p| p.connexion == cle.connexion) else {
        return pas_fait(v, Code::Introuvable, "page fermée ou session renouvelée depuis la lecture — rien n'est envoyé", Some("`ecran regard` pour relire")).into();
    };
    if let Some(dl) = page.dialogue.lock().await.clone() {
        return pas_fait(v, Code::Introuvable, format!("page bloquée par une boîte de dialogue ({dl}) : rien n'est envoyé"), Some(&suite_dialogue(&dl))).into();
    }
    let groupe = format!("ecran-envoyer-{}", page.numero);
    let liberer = |page: Arc<Page>, groupe: String| async move {
        let _ = page
            .appeler("Runtime.releaseObjectGroup", json!({"objectGroup": groupe}), Duration::from_millis(400))
            .await;
    };
    let objet = match page
        .appeler_suivi("DOM.resolveNode", json!({"backendNodeId": cle.noeud, "objectGroup": groupe}), echeance)
        .await
    {
        Ok(o) => match o["object"]["objectId"].as_str() {
            Some(s) => s.to_string(),
            None => return pas_fait(v, Code::Introuvable, "nœud introuvable dans la page — rien n'est envoyé", Some("`ecran regard` pour relire")).into(),
        },
        Err(err) => return pas_fait(v, Code::Introuvable, format!("nœud disparu de la page ({err}) — rien n'est envoyé"), Some("`ecran regard` pour relire")).into(),
    };
    let sur = |corps: &'static str, par_valeur: bool| {
        let (page, objet, groupe) = (page.clone(), objet.clone(), groupe.clone());
        async move {
            page.appeler_suivi(
                "Runtime.callFunctionOn",
                json!({"objectId": objet, "functionDeclaration": corps, "returnByValue": par_valeur, "silent": true,
                       "objectGroup": groupe}),
                echeance,
            )
            .await
        }
    };
    let nom_cible = format!("{} « {} »{}", c.role, court(&c.nom, 50), c.id.as_ref().map(|i| format!(" ({i})")).unwrap_or_default());
    let genre = match sur(CHAMP_FICHIER, true).await {
        Ok(g) => g["result"]["value"].clone(),
        Err(err) => {
            liberer(page.clone(), groupe.clone()).await;
            return pas_fait(v, Code::Introuvable, format!("champ illisible ({err}) — rien n'est envoyé"), None).into();
        }
    };
    let refuser = |m: String| pas_fait(v, Code::Introuvable, m, Some("`ecran champs` liste les champs de la page (le champ de fichier a le rôle « fichier » ou « bouton »)"));
    if genre["genre"] != json!("fichier") {
        liberer(page.clone(), groupe.clone()).await;
        return refuser(format!(
            "{nom_cible} n'est pas un champ de fichier ({}) — rien n'est envoyé",
            genre["quoi"].as_str().unwrap_or("élément absent")
        ))
        .into();
    }
    if genre["inactif"] == json!(true) {
        liberer(page.clone(), groupe.clone()).await;
        return refuser(format!("{nom_cible} est désactivé — rien n'est envoyé")).into();
    }
    if fichiers.len() > 1 && genre["multiple"] != json!(true) {
        liberer(page.clone(), groupe.clone()).await;
        return refuser(format!("{nom_cible} n'accepte qu'un seul fichier ({} donnés) — rien n'est envoyé", fichiers.len())).into();
    }
    // Le nœud du champ lui-même (celui d'un libellé).
    let noeud = match sur(CONTROLE_FICHIER, false).await {
        Ok(r) => match r["result"]["objectId"].as_str() {
            Some(o) => page
                .appeler_suivi("DOM.describeNode", json!({"objectId": o}), echeance)
                .await
                .ok()
                .and_then(|x| x["node"]["backendNodeId"].as_i64())
                .unwrap_or(cle.noeud),
            None => cle.noeud,
        },
        Err(_) => cle.noeud,
    };
    // STOP relu à l'instant du geste.
    if let Err(r) = controler(e, d) {
        liberer(page.clone(), groupe.clone()).await;
        return refus(v, r).into();
    }
    let chemins: Vec<String> = fichiers.iter().map(|f| f.0.to_string_lossy().to_string()).collect();
    let ecoute = sur(ECOUTER_LE_CHANGEMENT, true).await.ok().and_then(|r| r["result"]["value"].as_bool()) == Some(true);
    if let Err(err) = page
        .appeler_suivi("DOM.setFileInputFiles", json!({"files": chemins, "backendNodeId": noeud}), echeance)
        .await
    {
        liberer(page.clone(), groupe.clone()).await;
        return echec_cdp(v, "DOM.setFileInputFiles", &err).into();
    }
    // Relu : les noms et les tailles que porte le champ, et ce que la page a reçu (événement change).
    let paires = |r: Result<Value, String>| -> Vec<(String, u64)> {
        r.ok()
            .and_then(|r| r["result"]["value"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|x| Some((x.get(0)?.as_str()?.to_string(), x.get(1)?.as_u64()?)))
            .collect()
    };
    let portes = paires(sur(FICHIERS_DU_CHAMP, true).await.map_err(|e| e.to_string()));
    let recus = if ecoute { paires(sur(RECU_PAR_LA_PAGE, true).await.map_err(|e| e.to_string())) } else { vec![] };
    liberer(page.clone(), groupe.clone()).await;
    let attendus: Vec<(String, u64)> = fichiers.iter().map(|f| (f.1.clone(), f.2)).collect();
    let liste = |l: &[(String, u64)]| {
        l.iter().map(|(n, t)| format!("{n} ({t} octets)")).collect::<Vec<_>>().join(", ")
    };
    if portes != attendus && recus == attendus {
        // Relecture du 12/11 : la page a reçu les fichiers puis vidé son champ (téléversement aussitôt, comme une
        // zone de dépôt). Ce n'est PAS « sans effet » : relancer téléverserait une seconde fois.
        let mut env = fait(
            v,
            format!(
                "fichiers remis à la page ({}) dans {nom_cible} — elle a vidé son champ ensuite : elle a pu les téléverser déjà, NE RENVOIE PAS",
                liste(&recus)
            ),
            "DOM.setFileInputFiles",
            vec![],
        );
        env.preuves.push(Preuve::new(
            "reçu",
            format!("événement change reçu par la page avec : {} ; le champ ne porte plus rien", liste(&recus)),
        ));
        env.suite = Some("`ecran regard` pour lire ce que la page affiche (dépôt reçu ?) avant toute autre chose".into());
        return env.into();
    }
    if portes != attendus {
        return non_conforme(
            v,
            format!(
                "envoyer : {nom_cible} porte {} au lieu de {} — NON relu conforme (les fichiers ont été donnés au navigateur)",
                if portes.is_empty() { "aucun fichier".to_string() } else { liste(&portes) },
                liste(&attendus)
            ),
            "DOM.setFileInputFiles",
            Effet::Partiel,
            "`ecran regard` pour lire ce que la page affiche AVANT de renvoyer : elle a peut-être déjà reçu le fichier",
        )
        .into();
    }
    let mut env = fait(
        v,
        format!("envoyé {} dans {nom_cible}", attendus.iter().map(|(n, _)| format!("« {n} »")).collect::<Vec<_>>().join(", ")),
        "DOM.setFileInputFiles",
        vec![Preuve::new("relu", format!("le champ porte : {}", liste(&portes)))],
    );
    env.cible = Some(CibleVue {
        reference: c.id.clone(),
        nom: c.nom.clone(),
        role: c.role.clone(),
        source: "devtools".into(),
    });
    env.suite = Some("le fichier est choisi, pas encore déposé : valide le formulaire (`ecran cliquer …`), puis `ecran regard`".into());
    env.into()
}

/// Le dossier où ce navigateur télécharge pour l'agent : `--vers`, sinon celui du registre, sinon un dossier de
/// l'état (essai) ou `~/Téléchargements/pilote-ecran` (poste).
fn dossier_de_telechargement(e: &Etat, d: &Demande, nav: &Nav) -> Result<PathBuf, String> {
    let p = match d.vers.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => match nav.entree.as_ref().map(|x| x.telechargements.clone()).filter(|t| !t.is_empty()) {
            Some(t) => PathBuf::from(t),
            None if e.milieu.essai => e.milieu.dossiers.chemin("telechargements"),
            None => PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join("Téléchargements/pilote-ecran"),
        },
    };
    if !p.is_absolute() {
        return Err(format!("dossier de téléchargement « {} » : chemin absolu attendu", p.display()));
    }
    std::fs::create_dir_all(&p).map_err(|err| format!("dossier de téléchargement {} impossible ({err})", p.display()))?;
    std::fs::canonicalize(&p).map_err(|err| format!("dossier de téléchargement {} : {err}", p.display()))
}

/// Un nom de fichier sûr (pas de séparateur, pas de nom caché, pas de vide) et libre dans le dossier.
pub fn nom_libre(dossier: &Path, propose: &str) -> PathBuf {
    let mut nom: String = propose
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    nom = nom.trim().trim_start_matches('.').to_string();
    if nom.is_empty() {
        nom = "telechargement".into();
    }
    let (base, ext) = match nom.rfind('.') {
        Some(i) if i > 0 => (nom[..i].to_string(), nom[i..].to_string()),
        _ => (nom.clone(), String::new()),
    };
    let mut p = dossier.join(&nom);
    let mut k = 1;
    while p.exists() && k < 1000 {
        p = dossier.join(format!("{base} ({k}){ext}"));
        k += 1;
    }
    p
}

/// `ecran telecharger eN|@"texte"|URL [--vers DOSSIER]` : impose le dossier, déclenche (clic par l'échelle, ou
/// adresse dans l'onglet), attend la FIN, et rend le chemin du fichier relu sur le disque.
async fn verbe_telecharger(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "telecharger";
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let dossier = match dossier_de_telechargement(e, d, &nav) {
        Ok(p) => p,
        Err(m) => return pas_fait(v, Code::Usage, format!("telecharger : {m}"), None).into(),
    };
    let url = match d.url.as_deref().map(normaliser_url).transpose() {
        Ok(u) => u,
        Err(m) => return pas_fait(v, Code::Usage, format!("telecharger : {m}"), None).into(),
    };
    if url.is_none() && d.cible.is_none() {
        return pas_fait(v, Code::Usage, "telecharger : une référence eN, un @\"texte\" ou une adresse", None).into();
    }
    let mut session = match SessionNavigateur::ouvrir(nav.port, echeance).await {
        Ok(s) => s,
        Err(m) => return pas_fait(v, Code::Introuvable, format!("telecharger : {m} — rien n'est parti"), None).into(),
    };
    // Dossier imposé, fichier nommé par son identifiant (renommé ensuite : jamais d'écrasement), événements demandés.
    if let Err(m) = session
        .appeler(
            "Browser.setDownloadBehavior",
            json!({"behavior": "allowAndName", "downloadPath": dossier.to_string_lossy(), "eventsEnabled": true}),
            echeance,
        )
        .await
    {
        return pas_fait(v, Code::Introuvable, format!("telecharger : {m} — rien n'est parti"), None).into();
    }
    // Déclencher.
    let mut par = String::from("Browser.setDownloadBehavior, ");
    let declenche: Result<(), Enveloppe> = if let Some(u) = &url {
        par.push_str("Page.navigate");
        match choisir_onglet(e, d, &nav).await {
            Err(env) => Err(env),
            Ok((page, _)) => match page.appeler_suivi("Page.navigate", json!({"url": u}), echeance).await {
                Ok(_) => Ok(()),
                Err(err) => Err(echec_cdp(v, "Page.navigate", &err)),
            },
        }
    } else {
        par.push_str("clic");
        let req = Requete {
            lecteur: d.lecteur.clone(),
            geste: Geste::Cliquer {
                bouton: ecran_commun::Bouton::Gauche,
                nombre: 1,
            },
            cible: d.cible.clone(),
            options: Options {
                delai_max_s: Some(echeance.saturating_duration_since(Instant::now()).as_secs_f64().clamp(1.0, 30.0)),
                ..Default::default()
            },
            etat: d.etat.clone(),
        };
        let clic = e.moteur.echelle.executer(&req).await;
        if clic.livraison == Livraison::NonEnvoye {
            let mut env = clic;
            env.geste = v.into();
            env.resume = format!("telecharger : le clic n'est pas parti — {}", env.resume);
            Err(env)
        } else {
            Ok(())
        }
    };
    if let Err(env) = declenche {
        remettre_telechargements(session).await;
        return env.into();
    }
    suivre_telechargement(session, &dossier, echeance, v, &par, url.is_none(), None).await
}

/// Le comportement de téléchargement remis à celui du navigateur (fin du suivi).
async fn remettre_telechargements(mut s: SessionNavigateur) {
    let fin = Instant::now() + Duration::from_millis(800);
    let _ = s.appeler("Browser.setDownloadBehavior", json!({"behavior": "default"}), fin).await;
}

/// Suit un téléchargement déclenché sur `session` (comportement `allowAndName` vers `dossier`, déjà posé) : son début,
/// sa fin, le fichier relu sur le disque puis nommé. `par_un_clic` : déclenché par un clic (le serveur l'a reçu).
/// `debut` : un `Browser.downloadWillBegin` déjà vu par l'appelant.
///
/// Relecture du 12/11 : à l'échéance, le téléchargement continuait en arrière-plan sous un nom d'identifiant, jamais
/// renommé, et la suite conseillait de relancer (un 2e export côté serveur). Il est maintenant ANNULÉ
/// (`Browser.cancelDownload`) et le fichier partiel EFFACÉ : l'état est connu ; s'il finit pendant l'annulation, il
/// est gardé et nommé comme un téléchargement terminé.
async fn suivre_telechargement(
    mut session: SessionNavigateur,
    dossier: &Path,
    echeance: Instant,
    v: &str,
    par: &str,
    par_un_clic: bool,
    debut: Option<(String, String)>,
) -> Rendu {
    let (mut guid, mut propose, mut total) = match debut {
        Some((g, p)) => (Some(g), p, 0u64),
        None => (None::<String>, String::new(), 0u64),
    };
    let mut issue = "délai";
    let lire = |ev: &Value, guid: &mut Option<String>, propose: &mut String, total: &mut u64| -> Option<&'static str> {
        let p = &ev["params"];
        match ev["method"].as_str().unwrap_or("") {
            "Browser.downloadWillBegin" if guid.is_none() => {
                *guid = p["guid"].as_str().map(String::from);
                *propose = p["suggestedFilename"].as_str().unwrap_or("").to_string();
                None
            }
            "Browser.downloadProgress" if guid.is_some() && p["guid"].as_str() == guid.as_deref() => {
                *total = p["totalBytes"].as_u64().unwrap_or(*total).max(p["receivedBytes"].as_u64().unwrap_or(0));
                match p["state"].as_str().unwrap_or("") {
                    "completed" => Some("terminé"),
                    "canceled" => Some("annulé"),
                    _ => None,
                }
            }
            _ => None,
        }
    };
    while let Some(ev) = session.evenement(echeance).await {
        if let Some(i) = lire(&ev, &mut guid, &mut propose, &mut total) {
            issue = i;
            break;
        }
    }
    let Some(guid) = guid else {
        remettre_telechargements(session).await;
        return non_conforme(
            v,
            format!("{v} : déclenché, mais aucun téléchargement n'a commencé avant l'échéance"),
            par,
            Effet::SansEffetProbable,
            "`ecran page` : la cible ouvre peut-être une page au lieu d'un fichier ; `--delai S` plus long sinon",
        )
        .into();
    };
    let brut = dossier.join(&guid);
    let mut annule_par_nous = false;
    let mut refus_annulation = None;
    if issue == "délai" {
        if let Err(m) = session
            .appeler("Browser.cancelDownload", json!({"guid": guid}), Instant::now() + Duration::from_millis(1200))
            .await
        {
            refus_annulation = Some(m);
        }
        annule_par_nous = true;
        // L'annulation se CONFIRME (état « canceled ») ; un téléchargement qui finit pendant ce temps est gardé et nommé
        // comme terminé. Sans confirmation dans les 3 s, le fichier partiel est effacé (et le dit).
        let fin = Instant::now() + Duration::from_secs(3);
        let mut g = Some(guid.clone());
        while let Some(ev) = session.evenement(fin).await {
            if let Some(i) = lire(&ev, &mut g, &mut propose, &mut total) {
                issue = i;
                break;
            }
        }
    }
    remettre_telechargements(session).await;
    if issue != "terminé" {
        // Le fichier partiel : `<guid>`, ou `<guid>.crdownload` selon le moment ; Chrome peut encore le fermer après
        // l'annulation — effacé, puis revérifié un instant plus tard.
        let effacer_partiels = || {
            let mut restants = 0;
            for e in std::fs::read_dir(dossier).into_iter().flatten().flatten() {
                if e.file_name().to_string_lossy().starts_with(guid.as_str()) && std::fs::remove_file(e.path()).is_err() {
                    restants += 1;
                }
            }
            restants == 0
        };
        let _ = effacer_partiels();
        tokio::time::sleep(Duration::from_millis(600)).await;
        let efface = effacer_partiels() && !brut.exists();
        let quoi = if annule_par_nous {
            format!(
                "{v} : « {} » pas fini à l'échéance ({total} octets reçus) — téléchargement ANNULÉ{}{}",
                court(&propose, 80),
                if efface { ", fichier partiel effacé : rien n'est resté" } else { " (fichier partiel NON effacé)" },
                refus_annulation.as_deref().map(|m| format!(" [annulation : {m}]")).unwrap_or_default()
            )
        } else {
            format!("{v} : « {} » {issue} par le navigateur avant la fin ({total} octets reçus)", court(&propose, 80))
        };
        let suite = if par_un_clic {
            format!(
                "le serveur a reçu le clic : relis la page (`ecran regard`) avant de recliquer ; sinon `--delai S` plus long (dossier : {})",
                dossier.display()
            )
        } else {
            format!("rien n'est resté dans {} : relance avec `--delai S` plus long", dossier.display())
        };
        return non_conforme(v, quoi, par, Effet::Partiel, &suite).into();
    }
    // Relu sur le disque, puis nommé.
    let taille = std::fs::metadata(&brut).map(|m| m.len()).ok();
    let Some(taille) = taille.filter(|t| total == 0 || *t == total) else {
        return non_conforme(
            v,
            format!("{v} : « {} » annoncé terminé, mais le fichier n'est pas complet sur le disque", court(&propose, 80)),
            par,
            Effet::Partiel,
            &format!("regarde {}", dossier.display()),
        )
        .into();
    };
    let fin = nom_libre(dossier, &propose);
    if let Err(err) = std::fs::rename(&brut, &fin) {
        return non_conforme(
            v,
            format!("{v} : fichier reçu ({taille} octets) mais pas renommé ({err})"),
            par,
            Effet::Partiel,
            &format!("il est dans {}", brut.display()),
        )
        .into();
    }
    let chemin = fin.to_string_lossy().to_string();
    let mut env = fait(
        v,
        format!("téléchargé « {} » ({taille} octets)", fin.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        par,
        vec![Preuve::new("relu", format!("fichier complet sur le disque : {chemin}"))],
    );
    env.lu = Some(chemin.clone());
    Rendu {
        env,
        donnees: Some(json!({"chemin": chemin, "octets": taille, "dossier": dossier.to_string_lossy()})),
    }
}

/// `ecran attendre --url MOTIF | --chargement | --onglet MOTIF [--max S]` : attend un ÉTAT du navigateur. Lecture.
async fn verbe_attendre(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "attendre";
    let quoi = d.quoi.as_deref().unwrap_or("");
    let motif = d.motif.clone().unwrap_or_default();
    if matches!(quoi, "url" | "onglet") && motif.trim().is_empty() {
        return pas_fait(v, Code::Usage, format!("attendre --{quoi} : un motif est attendu"), None).into();
    }
    let m = motif.to_lowercase();
    let debut = Instant::now();
    let mut dernier = String::new();
    loop {
        match quoi {
            "onglet" => {
                for nav in navigateurs(e).await {
                    for p in e.devtools.onglets(Some(nav.port)).await {
                        let (t, u) = (p.lire_titre().await, p.lire_url().await);
                        if t.to_lowercase().contains(&m) || u.to_lowercase().contains(&m) {
                            return Rendu {
                                env: lu(
                                    v,
                                    format!("onglet {} « {} » — {} (après {:.1} s)", p.numero, court(&t, 60), court(&u, 120), debut.elapsed().as_secs_f64()),
                                    "liste des cibles",
                                    None,
                                ),
                                donnees: Some(json!({"onglet": p.numero, "titre": t, "url": u, "port": nav.port})),
                            };
                        }
                    }
                }
                e.devtools.balayer();
                dernier = "aucun onglet ne correspond".into();
            }
            "url" | "chargement" => {
                let nav = match choisir_navigateur(e, d, false).await {
                    Ok(n) => n,
                    Err(env) => return env.into(),
                };
                if let Ok((page, o)) = choisir_onglet(e, d, &nav).await {
                    if let Some(dl) = &o.dialogue {
                        let mut env = pas_fait(v, Code::Introuvable, format!("attendre : la page est bloquée par une boîte de dialogue ({dl})"), Some(&suite_dialogue(dl)));
                        env.effet = Effet::SansEffetProbable;
                        return env.into();
                    }
                    let bon = if quoi == "url" {
                        o.lu && o.url.to_lowercase().contains(&m)
                    } else {
                        o.lu && o.chargement == "complete"
                    };
                    if bon {
                        // Une adresse atteinte : la page doit aussi être chargée (sinon l'agent lirait une page vide).
                        let o = attendre_charge(&page, echeance).await.unwrap_or(o);
                        return Rendu {
                            env: lu(
                                v,
                                format!("page « {} » — {} — {} (après {:.1} s)", court(&o.titre, 60), court(&o.url, 140), chargement_fr(&o.chargement), debut.elapsed().as_secs_f64()),
                                "lue dans l'onglet",
                                None,
                            ),
                            donnees: Some(json!({"url": o.url, "titre": o.titre, "chargement": o.chargement, "onglet": page.numero})),
                        };
                    }
                    dernier = format!("{} — {}", court(&o.url, 140), chargement_fr(&o.chargement));
                }
            }
            autre => return pas_fait(v, Code::Usage, format!("attendre : condition inconnue « {autre} »"), None).into(),
        }
        if Instant::now() + Duration::from_millis(200) >= echeance {
            let mut env = pas_fait(
                v,
                Code::Introuvable,
                match quoi {
                    "url" => format!("attendre --url « {} » : pas atteint en {:.0} s (l'onglet est sur {dernier})", court(&motif, 60), debut.elapsed().as_secs_f64()),
                    "onglet" => format!("attendre --onglet « {} » : {dernier} en {:.0} s", court(&motif, 60), debut.elapsed().as_secs_f64()),
                    _ => format!("attendre --chargement : pas terminé en {:.0} s ({dernier})", debut.elapsed().as_secs_f64()),
                },
                Some("`ecran page` ou `ecran onglets` pour voir où en est le navigateur"),
            );
            env.effet = Effet::SansEffetProbable;
            return env.into();
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// `ecran navigateur fermer [PORT|PROFIL]` : ferme un navigateur D'AGENT (jamais celui de l'utilisateur).
async fn verbe_fermer(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "navigateur";
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let mut session = match SessionNavigateur::ouvrir(nav.port, echeance).await {
        Ok(s) => s,
        Err(m) => return pas_fait(v, Code::Introuvable, format!("navigateur fermer : {m} — rien n'est parti"), None).into(),
    };
    // La réponse peut ne jamais venir (le navigateur s'arrête) : on juge sur le port.
    let _ = session
        .appeler("Browser.close", json!({}), echeance.min(Instant::now() + Duration::from_secs(3)))
        .await;
    let mut ferme = false;
    while Instant::now() + Duration::from_millis(100) < echeance {
        if http_devtools(nav.port, "GET", "/json/version", Duration::from_millis(500)).await.is_err() {
            ferme = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    e.devtools.balayer();
    if !ferme {
        return non_conforme(
            v,
            format!("{} : fermeture demandée, le port répond encore (une page retient peut-être la fermeture)", nav.nom()),
            "Browser.close",
            Effet::SansEffetProbable,
            "`ecran onglets` ; `ecran dialogue accepter` si une boîte « Quitter la page ? » est ouverte",
        )
        .into();
    }
    let mut env = fait(
        v,
        format!("{} fermé", nav.nom()),
        "Browser.close",
        vec![Preuve::new("relu", format!("le port {} ne répond plus", nav.port))],
    );
    // Lot L9 (critique, point 7) : les surveillances et les questions par MCP relancent dans un navigateur d'agent ;
    // le dernier fermé, elles ne partent plus. Dit, sans rien empêcher.
    let reste_un = navigateurs(e).await.iter().any(|n| n.port != nav.port && n.provenance.est_agent());
    if let Some(avis) = avis_sans_navigateur(&e.milieu.dossiers.api(), reste_un) {
        env.suite = Some(avis);
    }
    Rendu {
        env,
        donnees: Some(json!({"port": nav.port, "profil": nav.entree.as_ref().map(|x| x.profil.clone()),
            "dossier": nav.entree.as_ref().map(|x| x.dossier.clone())})),
    }
}

/// Après `navigateur fermer` du dernier navigateur d'agent : ce qui en dépendait (surveillances actives, appels gardés
/// relancés par MCP). `None` : un autre navigateur d'agent reste ouvert, ou rien n'en dépend.
fn avis_sans_navigateur(racine: &Path, reste_un: bool) -> Option<String> {
    if reste_un {
        return None;
    }
    let actives = ecran_commun::api::surveillance::lire(racine)
        .map(|f| f.surveillances.iter().filter(|s| !s.etat.pause && !s.etat.suspendue).count())
        .unwrap_or(0);
    let gardes = ecran_commun::api::gardes(racine).len();
    match (actives, gardes) {
        (0, 0) => None,
        (0, k) => Some(format!(
            "plus aucun navigateur d'agent : {k} appel(s) gardé(s) attendront `ecran navigateur ouvrir` pour se relancer \
             (commande ou MCP)"
        )),
        (n, _) => Some(format!(
            "⚠ plus aucun navigateur d'agent : {n} surveillance(s) active(s) diront « navigateur fermé » à leur prochain \
             tour (une notification par jour), et les relances par MCP ne partent plus — `ecran navigateur ouvrir` (profil \
             pilote, connecté) pour qu'elles reprennent"
        )),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// La route.

fn est_lecture(d: &Demande) -> bool {
    matches!(d.verbe.as_str(), "page" | "onglets" | "navigateurs" | "attendre")
        // `ecran api` : capturer, arrêter, lister, voir, garder et oublier n'envoient rien au site ; `appeler` et
        // `relancer` agissent.
        || (d.verbe == "api" && !matches!(d.quoi.as_deref(), Some("appeler" | "relancer")))
}

async fn executer(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    match d.verbe.as_str() {
        "page" => verbe_page(e, d).await,
        "onglets" => verbe_onglets(e, d).await,
        "navigateurs" => verbe_navigateurs(e, d).await,
        "attendre" => verbe_attendre(e, d, echeance).await,
        "aller" => verbe_aller(e, d, echeance).await,
        "retour" | "avancer" => verbe_historique(e, d, echeance).await,
        "recharger" => verbe_recharger(e, d, echeance).await,
        "onglet" => verbe_onglet(e, d, echeance).await,
        "dialogue" => verbe_dialogue(e, d, echeance).await,
        "envoyer" => verbe_envoyer(e, d, echeance).await,
        "telecharger" => verbe_telecharger(e, d, echeance).await,
        "fermer" => verbe_fermer(e, d, echeance).await,
        "api" => super::api::verbe(e, d, echeance).await,
        autre => pas_fait(autre, Code::Usage, format!("verbe de navigateur inconnu : « {autre} »"), None).into(),
    }
}

/// Le déroulé complet d'une demande : garde-fous, tour du moteur, verbe, journal.
async fn traiter(e: Etat, d: Demande) -> Value {
    let t0 = std::time::Instant::now();
    let delai = d
        .delai_s
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(DELAI_DEFAUT)
        .min(DELAI_MAX);
    let echeance = Instant::now() + Duration::from_secs_f64(delai);
    // Un balayage frais avant tout : un navigateur ouvert à l'instant par la commande doit être vu.
    e.devtools.balayer();
    let verbe = d.verbe.clone();
    let rendu: Rendu = if est_lecture(&d) {
        executer(&e, &d, echeance).await
    } else if !crate::pont::meme_dossier_que_le_service(&e, d.etat.as_deref()) {
        pas_fait(
            &verbe,
            Code::Usage,
            format!(
                "dossier d'état de la commande ≠ celui du service ({}) : rien n'est envoyé",
                e.milieu.dossiers.etat.display()
            ),
            Some("vérifie PILOTE_ETAT et PILOTE_REGARD_PORT"),
        )
        .into()
    } else if let Err(r) = controler(&e, &d) {
        refus(&verbe, r).into()
    } else if let Err(r) = crate::pont::souris_immobile(&e).await {
        refus(&verbe, r).into()
    } else {
        // Une seule chose à la fois sur l'écran ; le clic de `telecharger` passe par l'échelle sans reprendre le tour.
        match e.moteur.tour_pour(false, Duration::from_secs(10).min(Duration::from_secs_f64(delai))).await {
            Err(crate::agir::TourRefuse::GesteEnCours(a)) => pas_fait(
                &verbe,
                Code::Introuvable,
                a.refus_second_geste(&verbe),
                Some("ne rejoue pas : `ecran journal` dit son résultat dès qu'elle finit, puis relis la page"),
            )
            .into(),
            Err(crate::agir::TourRefuse::Echeance) => pas_fait(&verbe, Code::Introuvable, "une autre action est en cours : rien n'est envoyé", Some("réessaie dans un instant")).into(),
            Ok(_tour) => {
                // L'attente du tour a pu durer : STOP et réservation RELUS.
                match controler(&e, &d) {
                    Err(r) => refus(&verbe, r).into(),
                    Ok(()) => {
                        let cible = d.url.clone().or_else(|| d.cible.as_ref().map(|c| c.decrire())).unwrap_or_default();
                        let _en_cours = crate::agir::ActionEnCours::decrite(crate::agir::ActionDecrite::nouvelle(
                            &d.lecteur,
                            &format!("navigateur {verbe}"),
                            &cible,
                            false,
                            &e.milieu.dossiers.etat,
                        ));
                        executer(&e, &d, echeance).await
                    }
                }
            }
        }
    };
    let mut env = rendu.env;
    env.geste = if env.geste.is_empty() { verbe } else { env.geste };
    env.duree_ms = t0.elapsed().as_millis() as u64;
    if !est_lecture(&d) {
        journaliser(&e, &d, args_du_journal(&d), env.code_sortie.valeur(), "");
    }
    let mut v = serde_json::to_value(&env).unwrap_or_else(|_| json!({"ok": false, "code_sortie": 1}));
    if let (Some(o), Some(x)) = (v.as_object_mut(), rendu.donnees) {
        o.insert("donnees".into(), x);
    }
    v
}

/// `POST /navigateur` : dans une tâche détachée (un client parti ne coupe pas une navigation au milieu).
pub async fn route(State(e): State<Etat>, h: HeaderMap, corps: Bytes) -> Response {
    if let Err(m) = crate::pont::appelant_local(&h, e.milieu.port) {
        return (StatusCode::FORBIDDEN, Json(Enveloppe::usage("navigateur", m))).into_response();
    }
    let d: Demande = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(Enveloppe::usage(
                    "navigateur",
                    format!("requête illisible ({:?}, ligne {}, colonne {})", err.classify(), err.line(), err.column()),
                )),
            )
                .into_response()
        }
    };
    let verbe = d.verbe.clone();
    match tokio::spawn(traiter(e, d)).await {
        Ok(v) => Json(v).into_response(),
        Err(_) => Json(Enveloppe::usage(
            &verbe,
            "le verbe s'est arrêté sans réponse (tâche du service interrompue) : effet inconnu, `ecran page` pour relire",
        ))
        .into_response(),
    }
}

/// Pour les tests : les verbes connus et s'ils agissent.
#[cfg(test)]
fn verbes_connus() -> std::collections::HashMap<&'static str, bool> {
    [
        ("page", false),
        ("onglets", false),
        ("navigateurs", false),
        ("attendre", false),
        ("aller", true),
        ("retour", true),
        ("avancer", true),
        ("recharger", true),
        ("onglet", true),
        ("dialogue", true),
        ("envoyer", true),
        ("telecharger", true),
        ("fermer", true),
    ]
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relecture du 12/11 : `recharger` renvoyait un formulaire envoyé (Page.reload passe outre la confirmation de
    /// Chrome). L'entrée née d'un envoi, ou la page de renvoi de Chrome, se reconnaît dans l'historique de l'onglet.
    #[test]
    fn recharger_reconnait_un_formulaire_envoye() {
        let h = |i: i64, entrees: Value| json!({"currentIndex": i, "entries": entrees});
        let page = json!({"id": 1, "url": "http://127.0.0.1:9/formulaire.html", "transitionType": "typed"});
        let depot = json!({"id": 2, "url": "http://127.0.0.1:9/depot", "transitionType": "form_submit"});
        assert_eq!(renverrait_un_formulaire(&h(0, json!([page])), "http://127.0.0.1:9/formulaire.html"), None);
        let m = renverrait_un_formulaire(&h(1, json!([page, depot])), "http://127.0.0.1:9/depot").expect("dépôt");
        assert!(m.contains("envoi de formulaire"), "{m}");
        // Revenu puis avancé : Chrome affiche sa page « Confirmer le nouvel envoi du formulaire ».
        let lien = json!({"id": 3, "url": "http://127.0.0.1:9/suite", "transitionType": "link"});
        assert!(renverrait_un_formulaire(&h(0, json!([lien])), "chrome-error://chromewebdata/").is_some());
        assert_eq!(renverrait_un_formulaire(&h(0, json!([lien])), "http://127.0.0.1:9/suite"), None);
        assert_eq!(renverrait_un_formulaire(&json!({}), "x"), None, "historique illisible : rien à dire ici");
    }

    #[test]
    fn adresses_normalisees_et_refusees() {
        assert_eq!(normaliser_url("exemple.fr/page").as_deref(), Ok("https://exemple.fr/page"));
        assert_eq!(normaliser_url(" http://127.0.0.1:8034/ ").as_deref(), Ok("http://127.0.0.1:8034/"));
        assert_eq!(normaliser_url("file:///tmp/x.html").as_deref(), Ok("file:///tmp/x.html"));
        assert_eq!(normaliser_url("about:blank").as_deref(), Ok("about:blank"));
        for u in ["", "javascript:alert(1)", "JavaScript:void(0)", "data:text/html,x", "chrome://settings", "ftp://x/y", "a b.fr", "file:x"] {
            assert!(normaliser_url(u).is_err(), "{u} devrait être refusée");
        }
        assert!(meme_adresse("http://x/a#b", "http://x/a"));
        assert!(meme_adresse("http://x/", "http://x"));
        assert!(!meme_adresse("http://x/a?b=1", "http://x/a"));
    }

    #[test]
    fn lectures_et_actions() {
        for (verbe, agit) in verbes_connus() {
            let d = Demande {
                verbe: verbe.into(),
                ..Default::default()
            };
            assert_eq!(est_lecture(&d), !agit, "{verbe}");
        }
    }

    #[test]
    fn enveloppes_coherentes() {
        let p = vec![Preuve::new("relu", "adresse relue")];
        for env in [
            fait("aller", "allé à « X »", "Page.navigate", p.clone()),
            fait("aller", "x", "y", vec![]),
            lu("page", "page « X »", "lue", Some("adresse : x".into())),
            pas_fait("retour", Code::Introuvable, "pas de page précédente", Some("`ecran page`")),
            pas_fait("aller", Code::Usage, "adresse vide", None),
            non_conforme("envoyer", "NON relu conforme", "DOM.setFileInputFiles", Effet::SansEffetProbable, "relis"),
            peut_etre("aller", "pas de réponse", "Page.navigate"),
            echec_cdp("aller", "Page.navigate", &crate::devtools::EchecCdp::NonEnvoye("session fermée".into())),
            echec_cdp("aller", "Page.navigate", &crate::devtools::EchecCdp::Inconnu("délai".into())),
        ] {
            env.coherente().unwrap_or_else(|m| panic!("{} : {m}", env.resume));
            let t = ecran_commun::forme::texte(&env);
            assert_eq!(t.starts_with('✓'), env.ok(), "{t}");
            assert!(!t.contains('⛔'), "{t}");
        }
        let ok = fait("aller", "allé à « Accueil » — http://x/", "Page.navigate", p);
        assert_eq!(
            ecran_commun::forme::texte(&ok),
            "✓ allé à « Accueil » — http://x/ — chemin : devtools (Page.navigate) — vérifié : adresse relue"
        );
        // Un geste peut-être parti n'est jamais dit « rien n'est parti ».
        let pe = peut_etre("aller", "x", "Page.navigate");
        assert_eq!((pe.livraison, pe.code_sortie), (Livraison::PeutEtreEnvoye, Code::Introuvable));
    }

    #[test]
    fn fichier_a_envoyer_verifie_avant_tout() {
        let t = tempfile::tempdir().expect("tmp");
        let f = t.path().join("pièce jointe.pdf");
        std::fs::write(&f, b"%PDF-fictif").expect("fichier");
        let (canon, nom, taille) = fichier_lisible(&f.to_string_lossy()).expect("lisible");
        assert_eq!((nom.as_str(), taille), ("pièce jointe.pdf", 11));
        assert!(canon.is_absolute());
        assert!(fichier_lisible("relatif.pdf").is_err());
        assert!(fichier_lisible(&t.path().join("absent.pdf").to_string_lossy()).is_err());
        assert!(fichier_lisible(&t.path().to_string_lossy()).is_err(), "un dossier n'est pas un fichier");
    }

    #[test]
    fn nom_de_telechargement_sur_et_jamais_ecrase() {
        let t = tempfile::tempdir().expect("tmp");
        assert_eq!(nom_libre(t.path(), "rapport.txt"), t.path().join("rapport.txt"));
        std::fs::write(t.path().join("rapport.txt"), b"x").expect("premier");
        assert_eq!(nom_libre(t.path(), "rapport.txt"), t.path().join("rapport (1).txt"));
        // Un nom hostile ne sort jamais du dossier, et n'est jamais caché.
        let p = nom_libre(t.path(), "../../.bashrc");
        assert_eq!(p.parent(), Some(t.path()));
        assert!(!p.file_name().expect("nom").to_string_lossy().starts_with('.'));
        assert_eq!(nom_libre(t.path(), ""), t.path().join("telechargement"));
    }

    /// `ecran api` : seuls `appeler` et `relancer` envoient quelque chose au site (réservation, garde-fous) ; le
    /// journal garde le nom de l'appel et les NOMS des paramètres, jamais leurs valeurs.
    #[test]
    fn api_lectures_actions_et_journal() {
        for (quoi, agit) in [
            ("capturer", false),
            ("arreter", false),
            ("liste", false),
            ("voir", false),
            ("garder", false),
            ("oublier", false),
            ("appeler", true),
            ("relancer", true),
        ] {
            let d = Demande {
                verbe: "api".into(),
                quoi: Some(quoi.into()),
                ..Default::default()
            };
            assert_eq!(est_lecture(&d), !agit, "{quoi}");
        }
        let d = Demande {
            verbe: "api".into(),
            quoi: Some("relancer".into()),
            nom: Some("stock".into()),
            parametres: vec!["q=valeur-de-test".into()],
            ecrire: true,
            ..Default::default()
        };
        let a = args_du_journal(&d).join(" ");
        assert!(a.starts_with("relancer nom=stock") && a.contains("param q") && a.contains("--ecrire"), "{a}");
        assert!(!a.contains("valeur-de-test"), "{a}");
    }

    #[test]
    fn journal_sans_texte_de_dialogue() {
        let d = Demande {
            verbe: "dialogue".into(),
            accepter: Some(true),
            texte: Some("CODE-FICTIF-1234".into()),
            ..Default::default()
        };
        let a = args_du_journal(&d).join(" ");
        assert!(!a.contains("CODE-FICTIF"), "{a}");
        assert!(a.contains("16 caractère"), "{a}");
    }

    #[test]
    fn requete_de_json_new_encodee() {
        assert_eq!(
            encoder_requete("http://127.0.0.1:1/a b?x=é&y=1#z"),
            "http://127.0.0.1:1/a%20b?x=%C3%A9&y=1#z"
        );
    }

    /// Lot L9 : `etat_onglet` ne tient jamais deux verrous d'une page à la fois. Le balayage des pages met à jour le
    /// titre puis l'adresse : tenir l'adresse en attendant le titre (l'ancien littéral) croisait ses verrous, et le
    /// service entier se figeait (/sante compris). Ici le titre est tenu (comme par le balayage) : pendant que
    /// `etat_onglet` l'attend, l'adresse doit rester libre.
    #[tokio::test]
    async fn etat_onglet_un_verrou_a_la_fois() {
        let page = Arc::new(Page::d_essai(9, "essai"));
        let titre = page.titre.lock().await;
        let p = page.clone();
        let lecture = tokio::spawn(async move { etat_onglet(&p, Duration::from_millis(50)).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(page.url.try_lock().is_ok(), "l'adresse tenue pendant l'attente du titre : interblocage avec le balayage");
        assert!(page.dialogue.try_lock().is_ok());
        drop(titre);
        let o = tokio::time::timeout(Duration::from_secs(2), lecture).await.expect("lecture finie").expect("tâche");
        assert_eq!((o.url.as_str(), o.titre.as_str(), o.lu), ("http://127.0.0.1:1/", "Titre", false));
    }

    /// Lot L9 : fermer le dernier navigateur d'agent dit ce qui en dépendait (surveillances actives, appels gardés) ;
    /// un autre navigateur d'agent ouvert, ou rien qui en dépende : rien.
    #[test]
    fn fermer_le_dernier_navigateur_le_dit() {
        use ecran_commun::api::surveillance as sv;
        let r = std::env::temp_dir().join(format!("ecran-avis-fermer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(r.join(ecran_commun::api::APPELS)).expect("dossier");
        assert_eq!(avis_sans_navigateur(&r, false), None, "rien n'en dépend");
        let g = ecran_commun::api::Garde {
            nom: "colis".into(),
            methode: "GET".into(),
            origine: "https://exemple.fr".into(),
            modele: "https://exemple.fr/api/suivi".into(),
            capture: "20261204-090000".into(),
            ..Default::default()
        };
        std::fs::write(r.join("appels/colis.json"), serde_json::to_vec(&g).expect("json")).expect("garde");
        let a = avis_sans_navigateur(&r, false).expect("un appel gardé");
        assert!(a.contains("1 appel(s) gardé(s)") && a.contains("`ecran navigateur ouvrir`") && !a.contains('⚠'), "{a}");
        let mut f = sv::Fichier::default();
        f.surveillances.push(sv::Surveillance { nom: "colis".into(), ..Default::default() });
        let mut en_pause = sv::Surveillance { nom: "autre".into(), ..Default::default() };
        en_pause.etat.pause = true;
        f.surveillances.push(en_pause);
        sv::ecrire(&r, &f).expect("surveillances");
        let a = avis_sans_navigateur(&r, false).expect("une surveillance active");
        assert!(a.starts_with("⚠ plus aucun navigateur d'agent : 1 surveillance(s) active(s)") && a.contains("navigateur fermé"), "{a}");
        assert_eq!(avis_sans_navigateur(&r, true), None, "un autre navigateur d'agent reste ouvert");
        let _ = std::fs::remove_dir_all(&r);
    }
}
