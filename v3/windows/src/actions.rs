//! Les actions : l'échelle des barreaux et la vérification (MODULE « gestes » — agent B). Signatures FIXÉES.
//!
//! Même contrat que la v3 Linux (`docs/INTERFACES.md` §§ 3-5) : une échéance unique (`--delai`, défaut 15 s, plafond
//! 120 s) ; trouver la cible (P2 UIA, puis P3 texte lu) puis agir (A1 UIA, puis A3 souris/clavier) ; `Livraison`
//! et `Effet` honnêtes (« peut-être parti » n'est JAMAIS rejoué) ; l'effet RELU après stabilité (800 ms, 3 lectures
//! égales) ; `--verifier "texte"` attendu après le geste ; enveloppe `ecran_commun::enveloppe::Enveloppe` remplie
//! (`resume`, `cible`, `chemin`, `preuves`, `apparus`, `suite`, `code_sortie`, `duree_ms`).
//!
//! Gardes, à CHAQUE action, avant tout envoi : `poste.controler(lecteur)` (STOP 3, autre agent 4, cadre absent 1) ;
//! la fenêtre visée doit être à l'agent (`Fenetre::a_agent`) ou nommée par `--dans "Titre"` (sous-chaîne du titre,
//! normalisée), sinon refus code 1 « fenêtre de l'utilisateur : lecture seule » ; fenêtre réduite → refus code 2
//! (`ecran fenetre "Titre"` d'abord) ; clic à la souris : hit-test `uia.au_point` → la cible (ou un descendant),
//! sinon refus « recouvert par … » ; un secret n'est jamais renvoyé ni journalisé (longueur seulement).

#![allow(dead_code)]

use ecran_commun::enveloppe::{Code, Enveloppe};
use ecran_commun::requete::Requete;

use crate::service::Etat;

/// `POST /agir` : exécute la requête et rend l'enveloppe (toujours ; le code dit le résultat).
pub async fn agir(etat: &Etat, req: Requete) -> Enveloppe {
    let _ = (etat, &req);
    Enveloppe::usage("agir", "actions : pas encore écrit")
}

/// `POST /attendre` : attend qu'un texte apparaisse (ou disparaisse si `disparu`) dans la fenêtre (motif) ou
/// l'active, relue toutes les 300 ms, au plus `max_s` secondes. Lecture : ni réservation ni garde.
pub async fn attendre(etat: &Etat, lecteur: &str, texte: &str, disparu: bool, fenetre: Option<&str>, max_s: f64) -> Enveloppe {
    let _ = (etat, lecteur, texte, disparu, fenetre, max_s);
    Enveloppe::usage("attendre", "actions : pas encore écrit")
}

/// `POST /fenetre` : met au premier plan la fenêtre (`0xHWND` > titre exact > contient > la plus en avant),
/// CONFIRMÉ. Une fenêtre de l'utilisateur seulement avec `dans` (son titre). Rend le message ou (code, message).
pub async fn fenetre(etat: &Etat, lecteur: &str, motif: &str, dans: Option<&str>) -> Result<String, (Code, String)> {
    let _ = (etat, lecteur, motif, dans);
    Err((Code::Usage, "actions : pas encore écrit".into()))
}

/// `POST /lancer` : lance un programme (CreateProcess / ShellExecute pour un nom comme `notepad`, `calc`,
/// `msedge`, `outlook`), retient son pid comme « à l'agent », attend sa fenêtre (15 s), l'active et la dit.
pub async fn lancer(etat: &Etat, lecteur: &str, programme: &str, args: &[String]) -> Result<String, (Code, String)> {
    let _ = (etat, lecteur, programme, args);
    Err((Code::Usage, "actions : pas encore écrit".into()))
}
