//! `ecran api politesse [SITE] [--reprendre]` côté commande, sous Windows (lot L1) : l'analyse de la ligne, et le
//! refus de `--reprendre` à un agent — le pendant de `cli/src/api/politesse.rs` (Linux).
//!
//! La politesse elle-même (un appel à la fois, 1 s d'écart, 300 par jour, les pauses) est dans
//! `ecran_commun::api::politesse` ; le service la tient (`trafic::politesse_des_sites`). Lever une pause anti-robot
//! (24 h) est un geste de l'utilisateur, à son terminal : une commande lancée depuis l'environnement d'un client
//! d'agent (Claude Code, Codex, Hermès) est refusée avant d'appeler le service. Sous Windows, seul l'environnement
//! est lu (pas les processus parents) : c'est un garde-fou contre l'erreur d'un agent, pas une serrure.
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux (`cargo test`).
#![cfg_attr(not(windows), allow(dead_code))]

use ecran_commun::{Code, Effet, Enveloppe};

use crate::client::{self, Api};

/// `api politesse [SITE] [--reprendre]` : `None` si ce n'est pas ce sous-verbe.
pub fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    (quoi == "politesse").then(|| lire(reste, a))
}

fn lire(reste: &[String], a: &mut Api) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    match reste {
        [] => {}
        [m] => {
            let m = m.trim().trim_end_matches('/').to_lowercase();
            if !ecran_commun::api::sites::motif_valide(&m) {
                return Err(format!(
                    "api politesse SITE : « {} » n'est pas un site (hôte, hôte:port ou https://origine)",
                    ecran_commun::api::court(&m, 60)
                ));
            }
            a.motif = Some(m);
        }
        _ => return Err("api politesse [SITE] [--reprendre] : un seul site".into()),
    }
    if a.ecrire || a.brut || a.valeurs || a.remplacer || !a.parametres.is_empty() || a.navigateur.is_some() {
        return Err("api politesse [SITE] [--reprendre] : ni --param, --ecrire, --brut, --valeurs, --remplacer ni --navigateur".into());
    }
    if a.reprendre && a.motif.is_none() {
        return Err("api politesse [SITE] [--reprendre] : --reprendre lève la pause d'UN site, à nommer (`ecran api politesse` pour l'état des sites)".into());
    }
    Ok(())
}

/// L'environnement d'un client d'agent (Claude Code, Codex, Hermès).
pub(crate) fn environnement_d_agent(var: impl Fn(&str) -> Option<String>, noms: &[String]) -> bool {
    var("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || var("CLAUDE_CODE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
        || noms.iter().any(|k| k.starts_with("CODEX_") || k.starts_with("HERMES_"))
}

/// En tête de l'exécution : `politesse --reprendre` depuis l'environnement d'un agent est refusée ici (code 1), sans
/// appeler le service. Le reste va au service (`None`).
pub fn executer_local(a: &Api) -> Option<i32> {
    let noms: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    if a.quoi != "politesse" || !a.reprendre || !environnement_d_agent(|k| std::env::var(k).ok(), &noms) {
        return None;
    }
    Some(client::rendre_enveloppe(&refus_a_un_agent(a), a.json))
}

fn refus_a_un_agent(a: &Api) -> Enveloppe {
    let site = a.motif.as_deref().unwrap_or("SITE");
    let mut e = Enveloppe::usage(
        "api",
        format!("politesse --reprendre : réservé à l'utilisateur, à son terminal — un agent ne lève pas une pause ({site}) ; rien n'est changé"),
    );
    e.code_sortie = Code::Usage;
    e.effet = Effet::Refuse;
    e.suite = Some(format!(
        "dis-le à l'utilisateur : qu'il règle le site lui-même dans le navigateur de l'agent, puis lance `ecran api politesse {site} --reprendre` à son terminal"
    ));
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> Api {
        Api { quoi: "politesse".into(), ..Default::default() }
    }

    #[test]
    fn ligne_politesse() {
        let mut a = api();
        assert_eq!(analyser("politesse", &["https://WWW.Exemple.fr/".into()], &mut a), Some(Ok(())));
        assert_eq!(a.motif.as_deref(), Some("https://www.exemple.fr"));
        assert_eq!(analyser("surveiller", &[], &mut api()), None);
        for reste in [&["a.fr", "b.fr"][..], &["exemple.fr/chemin"], &["--inconnue"]] {
            let r: Vec<String> = reste.iter().map(|s| s.to_string()).collect();
            assert!(matches!(analyser("politesse", &r, &mut api()), Some(Err(_))), "{reste:?}");
        }
        let mut a = Api { reprendre: true, ..api() };
        assert!(analyser("politesse", &[], &mut a).is_some_and(|r| r.unwrap_err().contains("UN site")));
        let mut a = Api { ecrire: true, ..api() };
        assert!(matches!(analyser("politesse", &["exemple.fr".into()], &mut a), Some(Err(_))));
    }

    #[test]
    fn un_agent_ne_reprend_pas() {
        assert!(environnement_d_agent(|k| (k == "CLAUDECODE").then(|| "1".into()), &[]));
        assert!(environnement_d_agent(|_| None, &["CODEX_HOME".into()]));
        assert!(!environnement_d_agent(|_| None, &["USERPROFILE".into(), "PILOTE_AGENT".into()]));
        let e = refus_a_un_agent(&Api { reprendre: true, motif: Some("exemple.fr".into()), ..api() });
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("réservé à l'utilisateur") && e.suite.as_deref().unwrap_or("").contains("exemple.fr --reprendre"));
        assert_eq!(executer_local(&api()), None, "sans --reprendre : une lecture, jamais refusée ici");
    }
}
