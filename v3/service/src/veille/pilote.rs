//! La source `pilote` de la veille (`veille.py:Pilote`) : la chronologie du pilotage — STOP posé, STOP levé, écran
//! réservé, écran libéré — lue chaque seconde dans les fichiers `stop` et `pilote` du dossier d'état. Lecture
//! seule : la veille ne pose ni ne lève jamais rien.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::{nettoyer, Veille};

/// La raison du STOP en vigueur (100 caractères au plus ; « sans motif » pour un fichier vide), ou rien.
pub fn lire_stop(dossier: &Path) -> Option<String> {
    let brut = std::fs::read(dossier.join("stop")).ok()?;
    let raison = nettoyer(&String::from_utf8_lossy(&brut), 100);
    Some(if raison.is_empty() { "sans motif".into() } else { raison })
}

/// L'agent qui détient la réservation (`pilote` = `{"agent": …, …}`), ou personne.
pub fn lire_agent(dossier: &Path) -> Option<String> {
    let brut = std::fs::read_to_string(dossier.join("pilote")).ok()?;
    serde_json::from_str::<Value>(&brut)
        .ok()?
        .get("agent")?
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(String::from)
}

/// Un événement : (type, message, champs).
pub type Publication = (&'static str, String, Value);

#[derive(Default)]
pub struct Suivi {
    stop: Option<String>,
    agent: Option<String>,
}

impl Suivi {
    /// Au démarrage : ce qui est déjà en vigueur.
    pub fn initial(stop: Option<String>, agent: Option<String>) -> (Self, Vec<Publication>) {
        let mut p = vec![];
        if let Some(s) = &stop {
            p.push(("stop", format!("pilote : STOP en vigueur ({s})"), json!({"stop": s})));
        }
        if let Some(a) = &agent {
            p.push(("reserve", format!("pilote : écran réservé par {a}"), json!({"agent": a})));
        }
        (Suivi { stop, agent }, p)
    }

    pub fn observer(&mut self, stop: Option<String>, agent: Option<String>) -> Vec<Publication> {
        let mut p = vec![];
        if stop != self.stop {
            match &stop {
                Some(s) => p.push(("stop", format!("pilote : STOP posé ({s})"), json!({"stop": s}))),
                None => p.push(("reprise", "pilote : STOP levé".to_string(), json!({}))),
            }
            self.stop = stop;
        }
        if agent != self.agent {
            match &agent {
                Some(a) => p.push(("reserve", format!("pilote : écran réservé par {a}"), json!({"agent": a}))),
                None => p.push((
                    "libre",
                    format!("pilote : écran libéré (était {})", self.agent.as_deref().unwrap_or("?")),
                    json!({}),
                )),
            }
            self.agent = agent;
        }
        p
    }
}

/// La tâche de la source : un relevé par seconde.
pub async fn boucle(v: Arc<Veille>) {
    let dossier = v.lieu.dossiers.etat.clone();
    let (mut suivi, initial) = Suivi::initial(lire_stop(&dossier), lire_agent(&dossier));
    for (ev, msg, champs) in initial {
        v.emettre("pilote", ev, &msg, champs);
    }
    let mut tic = tokio::time::interval(Duration::from_secs(1));
    loop {
        tic.tick().await;
        for (ev, msg, champs) in suivi.observer(lire_stop(&dossier), lire_agent(&dossier)) {
            v.emettre("pilote", ev, &msg, champs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_et_reservation_lus_dans_le_dossier_d_etat() {
        let d = tempfile::tempdir().expect("dossier temporaire");
        assert_eq!((lire_stop(d.path()), lire_agent(d.path())), (None, None));
        std::fs::write(d.path().join("stop"), "[cadre]  souris bougée\npar l'utilisateur ").expect("stop");
        std::fs::write(d.path().join("pilote"), r#"{"agent": "codex", "pid": 1, "ts": 0}"#).expect("pilote");
        assert_eq!(lire_stop(d.path()).as_deref(), Some("[cadre] souris bougée par l'utilisateur"));
        assert_eq!(lire_agent(d.path()).as_deref(), Some("codex"));
        std::fs::write(d.path().join("stop"), "").expect("stop vide");
        std::fs::write(d.path().join("pilote"), "pas du json").expect("pilote illisible");
        assert_eq!(lire_stop(d.path()).as_deref(), Some("sans motif"));
        assert_eq!(lire_agent(d.path()), None);
    }

    #[test]
    fn chronologie_du_pilotage() {
        let (mut s, p) = Suivi::initial(Some("[vigie] clic".into()), None);
        assert_eq!(p.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["pilote : STOP en vigueur ([vigie] clic)"]);
        assert!(s.observer(Some("[vigie] clic".into()), None).is_empty(), "rien n'a changé : rien n'est dit");
        let p = s.observer(None, Some("claude".into()));
        assert_eq!(
            p.iter().map(|x| (x.0, x.1.as_str())).collect::<Vec<_>>(),
            [("reprise", "pilote : STOP levé"), ("reserve", "pilote : écran réservé par claude")]
        );
        assert_eq!(p[1].2, json!({"agent": "claude"}));
        let p = s.observer(Some("[cadre] souris".into()), None);
        assert_eq!(
            p.iter().map(|x| (x.0, x.1.as_str())).collect::<Vec<_>>(),
            [("stop", "pilote : STOP posé ([cadre] souris)"), ("libre", "pilote : écran libéré (était claude)")]
        );
    }
}
