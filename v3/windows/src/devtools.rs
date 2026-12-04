//! La prise DevTools du portage Windows (03/12/2026) : ce qu'il faut à `ecran navigateur` et à `ecran api` pour
//! parler au navigateur DE L'AGENT (Edge ou Chrome lancé par `ecran navigateur ouvrir`, port de débogage sur
//! 127.0.0.1). Sous Windows, le reste du pilotage d'une page passe par UI Automation ; DevTools ne sert qu'à écouter
//! le réseau et à rejouer un appel.
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux.
//!
//! - [`cibles`] (`/json/list`), [`version`] (`/json/version`), [`nouvel_onglet`] (`PUT /json/new`) ;
//! - [`Session`] : une connexion WebSocket à une cible ; commandes → réponses par identifiant, événements → un canal ;
//! - [`pid_du_navigateur`] : le pid du processus « browser » qui tient le port (`SystemInfo.getProcessInfo`) — la
//!   preuve de provenance du navigateur de l'agent.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

/// Une cible du port de débogage (un onglet, ou un cadre d'un autre site).
#[derive(Clone, Debug, Default)]
pub struct Cible {
    pub id: String,
    /// `page`, `iframe`, `service_worker`…
    pub genre: String,
    pub url: String,
    pub titre: String,
    pub ws: String,
}

/// Une requête HTTP/1.1 au port DevTools (127.0.0.1) : (code, corps).
pub async fn http(port: u16, methode: &str, chemin: &str, delai: Duration) -> Result<(u16, String), String> {
    let travail = async {
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("port {port} injoignable ({e})"))?;
        let req = format!(
            "{methode} {chemin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        // Le serveur DevTools ne ferme pas toujours la connexion : on lit jusqu'à `Content-Length` (ou la fin d'un
        // corps en morceaux, ou la fermeture).
        let mut brut = Vec::new();
        let mut morceau = [0u8; 16384];
        loop {
            if let Some(i) = brut.windows(4).position(|w| w == b"\r\n\r\n") {
                let tete = String::from_utf8_lossy(&brut[..i]).to_lowercase();
                let longueur = tete
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().ok()))
                    .flatten();
                if longueur.is_some_and(|n| brut.len() >= i + 4 + n) || (tete.contains("chunked") && brut.ends_with(b"0\r\n\r\n")) {
                    break;
                }
            }
            let n = s.read(&mut morceau).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            brut.extend_from_slice(&morceau[..n]);
            if brut.len() > 8 << 20 {
                return Err(format!("port {port} : réponse trop longue"));
            }
        }
        let texte = String::from_utf8_lossy(&brut).to_string();
        let (tete, corps) = texte.split_once("\r\n\r\n").unwrap_or((texte.as_str(), ""));
        let code = tete
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse::<u16>().ok())
            .ok_or_else(|| format!("réponse illisible du port {port}"))?;
        let corps = if tete.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            dechunker(corps)
        } else {
            corps.to_string()
        };
        Ok((code, corps))
    };
    tokio::time::timeout(delai, travail)
        .await
        .map_err(|_| format!("port {port} : pas de réponse en {:.1} s", delai.as_secs_f64()))?
}

fn dechunker(c: &str) -> String {
    let mut o = String::new();
    let mut reste = c;
    while let Some((taille, apres)) = reste.split_once("\r\n") {
        let n = usize::from_str_radix(taille.trim(), 16).unwrap_or(0);
        if n == 0 || apres.len() < n {
            break;
        }
        o.push_str(&apres[..n]);
        reste = apres[n..].trim_start_matches("\r\n");
    }
    o
}

/// Le port répond-il comme un navigateur à port de débogage ?
pub async fn repond(port: u16) -> bool {
    matches!(http(port, "GET", "/json/version", Duration::from_millis(800)).await, Ok((200, _)))
}

/// `/json/version` : le navigateur, et l'adresse WebSocket du navigateur entier.
pub async fn version(port: u16) -> Result<Value, String> {
    let (code, corps) = http(port, "GET", "/json/version", Duration::from_secs(3)).await?;
    if code != 200 {
        return Err(format!("port {port} : /json/version a répondu {code}"));
    }
    serde_json::from_str(&corps).map_err(|_| format!("port {port} : /json/version illisible"))
}

fn cible_de(c: &Value) -> Cible {
    let s = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    Cible {
        id: s("id"),
        genre: s("type"),
        url: s("url"),
        titre: s("title"),
        ws: s("webSocketDebuggerUrl"),
    }
}

/// Les onglets et cadres hors processus d'un navigateur (pages internes `chrome://`, `edge://`, `devtools://` et
/// extensions écartées).
pub async fn cibles(port: u16) -> Result<Vec<Cible>, String> {
    let (code, corps) = http(port, "GET", "/json/list", Duration::from_secs(3)).await?;
    if code != 200 {
        return Err(format!("port {port} : /json/list a répondu {code}"));
    }
    let v: Value = serde_json::from_str(&corps).map_err(|_| format!("port {port} : /json/list illisible"))?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .map(cible_de)
                .filter(|c| {
                    !c.id.is_empty()
                        && !c.ws.is_empty()
                        && (c.genre == "page" || c.genre == "iframe")
                        && !["chrome://", "edge://", "devtools://", "chrome-extension://", "extension://"]
                            .iter()
                            .any(|p| c.url.starts_with(p))
                })
                .collect()
        })
        .unwrap_or_default())
}

fn encoder_requete(u: &str) -> String {
    let mut o = String::new();
    for b in u.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~:/?=&%#+".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Un nouvel onglet sur cette adresse (`PUT /json/new?URL`, la méthode que les navigateurs récents exigent).
pub async fn nouvel_onglet(port: u16, url: &str) -> Result<Cible, String> {
    let chemin = format!("/json/new?{}", encoder_requete(url));
    let (code, corps) = http(port, "PUT", &chemin, Duration::from_secs(5)).await?;
    if code != 200 {
        return Err(format!("nouvel onglet refusé ({code}) : {}", corps.trim().chars().take(120).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&corps).map_err(|_| "nouvel onglet : réponse illisible".to_string())?;
    Ok(cible_de(&v))
}

struct Commande {
    methode: String,
    params: Value,
    repondre: oneshot::Sender<Result<Value, String>>,
}

/// Une connexion à une cible : `appeler` envoie une commande et attend sa réponse ; les événements arrivent sur le
/// canal rendu par [`Session::ouvrir`] (non borné : le relevé les consomme au fil de l'eau, rien n'est perdu).
#[derive(Clone)]
pub struct Session {
    cmd: mpsc::Sender<Commande>,
}

impl Session {
    pub async fn ouvrir(ws: &str) -> Result<(Session, mpsc::UnboundedReceiver<Value>), String> {
        let (flux, _) = tokio::time::timeout(Duration::from_secs(5), tokio_tungstenite::connect_async(ws))
            .await
            .map_err(|_| "DevTools : connexion trop longue (5 s)".to_string())?
            .map_err(|e| format!("DevTools : connexion refusée ({e})"))?;
        let (tx_cmd, rx_cmd) = mpsc::channel::<Commande>(64);
        let (tx_evt, rx_evt) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(boucle(flux, rx_cmd, tx_evt));
        Ok((Session { cmd: tx_cmd }, rx_evt))
    }

    pub async fn appeler(&self, methode: &str, params: Value, delai: Duration) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        let c = Commande {
            methode: methode.to_string(),
            params,
            repondre: tx,
        };
        self.cmd.send(c).await.map_err(|_| "session DevTools fermée".to_string())?;
        match tokio::time::timeout(delai, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("session DevTools fermée avant la réponse".into()),
            Err(_) => Err(format!("{methode} : pas de réponse en {:.1} s", delai.as_secs_f64())),
        }
    }
}

type Flux = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

async fn boucle(flux: Flux, mut cmd: mpsc::Receiver<Commande>, evt: mpsc::UnboundedSender<Value>) {
    let (mut tx, mut rx) = flux.split();
    let mut attentes: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
    let mut suivant: u64 = 0;
    loop {
        tokio::select! {
            c = cmd.recv() => {
                let Some(c) = c else { break };
                suivant += 1;
                let msg = json!({"id": suivant, "method": c.methode, "params": c.params}).to_string();
                if tx.send(Message::Text(msg.into())).await.is_err() {
                    let _ = c.repondre.send(Err("envoi DevTools interrompu".into()));
                    break;
                }
                attentes.insert(suivant, c.repondre);
            }
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    match v["id"].as_u64() {
                        Some(id) => {
                            if let Some(r) = attentes.remove(&id) {
                                let _ = r.send(match v.get("error") {
                                    Some(e) => Err(e["message"].as_str().unwrap_or("erreur DevTools").to_string()),
                                    None => Ok(v.get("result").cloned().unwrap_or(json!({}))),
                                });
                            }
                        }
                        None => {
                            let _ = evt.send(v);
                        }
                    }
                }
                Some(Ok(Message::Ping(p))) => {
                    let _ = tx.send(Message::Pong(p)).await;
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
    for (_, r) in attentes.drain() {
        let _ = r.send(Err("session DevTools fermée".into()));
    }
}

/// Le pid du processus « browser » qui tient ce port (`SystemInfo.getProcessInfo` sur la cible du navigateur).
pub async fn pid_du_navigateur(port: u16) -> Result<u32, String> {
    let v = version(port).await?;
    let ws = v["webSocketDebuggerUrl"].as_str().ok_or("pas d'adresse WebSocket du navigateur")?.to_string();
    let (s, _evts) = Session::ouvrir(&ws).await?;
    let r = s.appeler("SystemInfo.getProcessInfo", json!({}), Duration::from_secs(5)).await?;
    r["processInfo"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["type"].as_str() == Some("browser")))
        .and_then(|p| p["id"].as_u64())
        .map(|p| p as u32)
        .ok_or_else(|| "le navigateur ne dit pas son pid".to_string())
}

/// Ferme le navigateur entier (`Browser.close`).
pub async fn fermer_navigateur(port: u16) -> Result<(), String> {
    let v = version(port).await?;
    let ws = v["webSocketDebuggerUrl"].as_str().ok_or("pas d'adresse WebSocket du navigateur")?.to_string();
    let (s, _evts) = Session::ouvrir(&ws).await?;
    // La connexion se ferme avec le navigateur : une réponse manquante n'est pas un échec.
    let _ = s.appeler("Browser.close", json!({}), Duration::from_secs(3)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoupe_le_corps_en_morceaux() {
        assert_eq!(dechunker("4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"), "Wikipedia");
        assert_eq!(dechunker(""), "");
    }

    #[test]
    fn adresse_d_un_nouvel_onglet() {
        assert_eq!(encoder_requete("http://127.0.0.1:8080/a b?q=é"), "http://127.0.0.1:8080/a%20b?q=%C3%A9");
    }

    #[test]
    fn cible_lue() {
        let c = cible_de(&json!({"id": "A", "type": "page", "url": "https://s.fr/", "title": "S",
            "webSocketDebuggerUrl": "ws://127.0.0.1:9225/devtools/page/A"}));
        assert_eq!((c.id.as_str(), c.genre.as_str(), c.titre.as_str()), ("A", "page", "S"));
    }
}
