//! La source `devtools` de la veille (`pilote-ecran/cdp.py:Devtools`) : les pages des navigateurs lancés avec un
//! port de débogage — page suivie, page fermée, navigation, page chargée, erreurs et avertissements de console,
//! exceptions JavaScript. La veille n'ouvre AUCUNE session : elle écoute celles du service (`devtools.rs`), une
//! seule par page (l'ancien outil en ouvrait deux, une par service).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::devtools::{Devtools, Page};

use super::{couper, Veille};

/// Un événement DevTools d'une page → un événement de la veille : (type, message, champs).
pub fn traduire(v: &Value, titre: &str, url: &str) -> Option<(&'static str, String, Value)> {
    let par = &v["params"];
    match v["method"].as_str()? {
        "Page.frameNavigated" if par["frame"]["parentId"].as_str().unwrap_or("").is_empty() => {
            let vers = par["frame"]["url"].as_str().unwrap_or("");
            Some((
                "navigation",
                format!("page : navigation vers {}", couper(vers, 120)),
                json!({"url": vers, "titre": titre}),
            ))
        }
        "Page.loadEventFired" => Some((
            "chargee",
            format!("page : « {} » chargée", couper(titre, 80)),
            json!({"titre": titre, "url": url}),
        )),
        "Runtime.consoleAPICalled" => {
            let niveau = par["type"].as_str().filter(|t| matches!(*t, "error" | "warning"))?;
            let morceaux: Vec<String> = par["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| match (&x["value"], &x["description"]) {
                            (Value::Null, d) => d.as_str().unwrap_or("").to_string(),
                            (Value::String(s), _) => s.clone(),
                            (autre, _) => autre.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let texte = couper(&morceaux.join(" "), 160);
            Some((
                "console",
                format!("console {niveau} dans « {} » : {texte}", couper(titre, 50)),
                json!({"titre": titre, "niveau": niveau, "texte": texte}),
            ))
        }
        "Runtime.exceptionThrown" => {
            let d = &par["exceptionDetails"];
            let texte = couper(
                d["exception"]["description"].as_str().filter(|s| !s.is_empty()).or(d["text"].as_str()).unwrap_or(""),
                160,
            );
            Some((
                "exception",
                format!("exception JS dans « {} » : {texte}", couper(titre, 50)),
                json!({"titre": titre, "texte": texte}),
            ))
        }
        _ => None,
    }
}

/// Écoute une page jusqu'à ce qu'elle disparaisse (la session du service se ferme : le canal aussi).
async fn ecouter(v: Arc<Veille>, page: Arc<Page>) {
    let mut rx = page.ecouter();
    loop {
        match rx.recv().await {
            Ok(ev) => {
                let (titre, url) = (page.lire_titre().await, page.lire_url().await);
                if let Some((nom, msg, champs)) = traduire(&ev, &titre, &url) {
                    v.emettre("devtools", nom, &msg, champs);
                }
            }
            // Un flot d'événements plus rapide que la veille : on reprend au plus récent.
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// La tâche de la source : toutes les 2 s, les pages apparues (suivies) et disparues (fin).
pub async fn boucle(v: Arc<Veille>, dev: Arc<Devtools>) {
    if dev.ports.is_empty() {
        return;
    }
    let mut suivies: HashMap<String, (Arc<Page>, tokio::task::JoinHandle<()>)> = HashMap::new();
    let mut ports_vus: Vec<u16> = vec![];
    let mut tic = tokio::time::interval(Duration::from_secs(2));
    loop {
        tic.tick().await;
        let pages = dev.pages_vivantes().await;
        for port in &dev.ports {
            let n = pages.iter().filter(|p| p.port == *port).count();
            if n > 0 && !ports_vus.contains(port) {
                ports_vus.push(*port);
                v.emettre("devtools", "port", &format!("DevTools : port {port} ouvert, {n} page(s)"), json!({"port": port}));
            } else if n == 0 {
                ports_vus.retain(|p| p != port);
            }
        }
        for p in &pages {
            // Une page rattachée (nouvelle session, même identifiant) est une autre page pour l'écoute.
            let connue = suivies.get(&p.id).map(|(q, _)| Arc::ptr_eq(q, p)).unwrap_or(false);
            if connue {
                continue;
            }
            if let Some((_, ancienne)) = suivies.remove(&p.id) {
                ancienne.abort();
            } else {
                let (titre, url) = (p.lire_titre().await, p.lire_url().await);
                v.emettre(
                    "devtools",
                    "page",
                    &format!("DevTools : page suivie « {} » ({})", couper(&titre, 80), couper(&url, 80)),
                    json!({"titre": titre, "url": url, "port": p.port}),
                );
            }
            suivies.insert(p.id.clone(), (p.clone(), tokio::spawn(ecouter(v.clone(), p.clone()))));
        }
        let parties: Vec<String> =
            suivies.keys().filter(|id| !pages.iter().any(|p| p.id == **id)).cloned().collect();
        for id in parties {
            if let Some((p, tache)) = suivies.remove(&id) {
                tache.abort();
                let titre = p.titre.lock().await.clone();
                let raison = if ports_vus.contains(&p.port) { "page fermée" } else { "port fermé" };
                v.emettre(
                    "devtools",
                    "fin",
                    &format!("DevTools : {raison} « {} »", couper(&titre, 80)),
                    json!({"titre": titre}),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evenements_d_une_page() {
        let t = |v: Value| traduire(&v, "Formulaire d'essai", "http://127.0.0.1:9000/f.html");
        let (ev, msg, champs) =
            t(json!({"method": "Page.frameNavigated", "params": {"frame": {"url": "http://exemple.invalid/a"}}}))
                .expect("navigation du cadre principal");
        assert_eq!((ev, msg.as_str()), ("navigation", "page : navigation vers http://exemple.invalid/a"));
        assert_eq!(champs["titre"], "Formulaire d'essai");
        assert!(
            t(json!({"method": "Page.frameNavigated", "params": {"frame": {"url": "x", "parentId": "A1"}}})).is_none(),
            "un cadre intérieur n'est pas une navigation de la page"
        );
        let (ev, msg, _) = t(json!({"method": "Page.loadEventFired", "params": {}})).expect("chargée");
        assert_eq!((ev, msg.as_str()), ("chargee", "page : « Formulaire d'essai » chargée"));
        let (ev, msg, champs) = t(json!({"method": "Runtime.consoleAPICalled", "params": {"type": "error",
            "args": [{"type": "string", "value": "échec"}, {"type": "number", "value": 42},
                     {"type": "object", "description": "TypeError: x"}]}}))
        .expect("erreur de console");
        assert_eq!((ev, msg.as_str()), ("console", "console error dans « Formulaire d'essai » : échec 42 TypeError: x"));
        assert_eq!(champs["niveau"], "error");
        assert!(
            t(json!({"method": "Runtime.consoleAPICalled", "params": {"type": "log", "args": []}})).is_none(),
            "un simple console.log n'est pas publié"
        );
        let (ev, msg, _) = t(json!({"method": "Runtime.exceptionThrown", "params": {"exceptionDetails":
            {"text": "Uncaught", "exception": {"description": "ReferenceError: y is not defined"}}}}))
        .expect("exception");
        assert_eq!(
            (ev, msg.as_str()),
            ("exception", "exception JS dans « Formulaire d'essai » : ReferenceError: y is not defined")
        );
        assert!(t(json!({"method": "Page.domContentEventFired"})).is_none());
        assert!(t(json!({"id": 3, "result": {}})).is_none());
    }
}
