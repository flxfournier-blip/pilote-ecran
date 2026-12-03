//! Le poste : réservation, STOP, cadre, vigie, journal (MODULE « garde-fou » — agent C). Signatures FIXÉES.
//!
//! Règles (mêmes que la v3 Linux, `docs/PORTAGE.md` « Réservation, cadre, vigie ») :
//! - un seul pilote : `prendre` réserve pour un agent ; une action d'un autre → code 4 ; réservation implicite à la
//!   première action ; inactive plus de 30 min → expirée (journalisé) ;
//! - le CADRE orange autour de l'écran (étiquette en haut au centre : « CLAUDE PILOTE L'ÉCRAN », nom de l'agent en
//!   majuscules) est affiché tant qu'une réservation existe : quatre bandes de 6 px + une étiquette, fenêtres
//!   `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOACTIVATE` de classe
//!   `PiloteEcranCadre` (cliquer à travers, jamais de focus, absentes de la barre des tâches), exclues des captures
//!   (`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`), remises au premier plan chaque seconde ; ROUGE sous STOP ;
//! - la VIGIE : crochets `WH_MOUSE_LL` et `WH_KEYBOARD_LL` sur le fil du cadre (boucle de messages). Pendant une
//!   réservation, tout événement NON injecté (`LLMHF_INJECTED`/`LLKHF_INJECTED` absent) de l'utilisateur — souris
//!   déplacée de plus de 40 px depuis le début de la réservation ou le dernier geste de l'agent, clic, molette,
//!   touche — pose le STOP : cadre rouge, fichier `stop` (`{ts, agent, raison}`), ligne `arret` au journal, et
//!   toute action est refusée (code 3) jusqu'à `reprendre`. Le crochet ne fait que poser un atomique et poster un
//!   message (il doit rendre en quelques ms : `LowLevelHooksTimeout`). L'événement de l'utilisateur n'est PAS
//!   bloqué (il garde la main) ;
//! - `stop` (commande) libère la réservation et retire le cadre, mais ne lève JAMAIS un STOP posé par l'utilisateur ;
//!   `reprendre` le lève (refusé si la souris bouge pendant 0,5 s), journalisé avec la raison ;
//! - `pret()` = cadre affiché ET vigie armée : sans eux, aucune action (le service le contrôle avant chaque geste).
//!
//! Fichiers dans le dossier d'état : `pilote` (`{agent, ts, implicite}`), `stop`, `journal.jsonl` (une ligne
//! `{ts, agent, commande, args, sortie, fenetre}` par action ; JAMAIS une valeur tapée ni un secret).

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use ecran_commun::enveloppe::Code;

/// Le poste (partagé par tout le service).
pub struct Poste {
    dossier: PathBuf,
}

/// Refus d'un garde-fou : code (1 usage, 3 STOP, 4 réservé par un autre) et message pour l'agent.
pub type Refus = (Code, String);

impl Poste {
    /// Lit l'état laissé sur le disque (réservation, STOP), lance le fil du cadre et de la vigie.
    pub fn demarrer(dossier: PathBuf) -> Result<Arc<Poste>, String> {
        let _ = dossier;
        Err("poste : pas encore écrit".into())
    }

    /// Réserve l'écran pour `agent` (affiche le cadre, attend qu'il soit affiché, 3 s au plus).
    pub fn prendre(&self, agent: &str) -> Result<String, Refus> {
        let _ = agent;
        Err((Code::Usage, "poste : pas encore écrit".into()))
    }

    /// Libère la réservation de `agent` (code 4 si elle est à un autre).
    pub fn rendre(&self, agent: &str) -> Result<String, Refus> {
        let _ = agent;
        Err((Code::Usage, "poste : pas encore écrit".into()))
    }

    /// Fin du pilotage : libère, retire le cadre ; `forcer` libère la réservation d'un autre (journalisé).
    /// Ne lève jamais un STOP (le message le rappelle).
    pub fn stop(&self, agent: &str, forcer: bool) -> Result<String, Refus> {
        let _ = (agent, forcer);
        Err((Code::Usage, "poste : pas encore écrit".into()))
    }

    /// Lève un STOP de l'utilisateur, à SA demande (raison journalisée). Refusé si la souris bouge encore.
    pub fn reprendre(&self, agent: &str, raison: &str) -> Result<String, Refus> {
        let _ = (agent, raison);
        Err((Code::Usage, "poste : pas encore écrit".into()))
    }

    /// Avant tout geste : STOP → code 3 ; réservé par un autre → code 4 ; pas de réservation → réservation implicite
    /// (et cadre affiché) ; cadre ou vigie indisponibles → code 1 ; sinon note l'activité (expiration repoussée).
    pub fn controler(&self, agent: &str) -> Result<(), Refus> {
        let _ = agent;
        Err((Code::Usage, "poste : pas encore écrit".into()))
    }

    /// STOP posé ? (lu entre chaque événement d'un geste : doit être instantané)
    pub fn arret(&self) -> bool {
        true
    }

    /// Un geste de l'agent commence / finit : la vigie recale son point de référence de la souris à la fin
    /// (le pointeur a été déplacé par l'agent, pas par l'utilisateur).
    pub fn debut_geste(&self) {}
    pub fn fin_geste(&self) {}

    /// Cadre affiché et vigie armée.
    pub fn pret(&self) -> bool {
        false
    }

    /// `ecran etat` : réservation (agent, depuis, inactif depuis), STOP (raison), cadre, vigie.
    pub fn etat_texte(&self) -> String {
        String::from("poste : pas encore écrit\n")
    }

    /// Ajoute une ligne au journal.
    pub fn journaliser(&self, agent: &str, commande: &str, args: serde_json::Value, sortie: &str, fenetre: &str) {
        let _ = (agent, commande, args, sortie, fenetre);
    }

    /// Les `n` dernières lignes du journal, lisibles (`ts  agent  commande  {reste}`).
    pub fn journal(&self, n: usize) -> String {
        let _ = n;
        String::new()
    }

    /// L'agent qui tient l'écran, s'il y en a un.
    pub fn detenteur(&self) -> Option<String> {
        None
    }
}
