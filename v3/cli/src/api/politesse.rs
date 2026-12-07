//! `ecran api politesse [SITE] [--reprendre]` côté commande (lot L1) : l'analyse de la ligne, et le refus de
//! `--reprendre` à un agent.
//!
//! La politesse elle-même (un appel à la fois, 1 s d'écart, 300 par jour, les pauses) est dans
//! `ecran_commun::api::politesse` ; le service la tient et rend l'état des sites. Lever une pause anti-robot
//! (24 h) est un geste de l'utilisateur, à son terminal : une commande lancée par un agent (un ancêtre `claude`, `codex` ou
//! Hermès, `identite::session_courante`, ou l'environnement d'un de leurs clients) est refusée avant d'appeler le
//! service. C'est un garde-fou contre l'erreur d'un agent, pas une serrure : le registre est un fichier de l'utilisateur.

use ecran_commun::{Code, Effet, Enveloppe};

use crate::navigateur::Demande;

/// L'usage du sous-verbe (ajouté au message d'usage d'`ecran api`).
pub const USAGE: &str = "politesse [SITE] [--reprendre]";

/// `api politesse [SITE] [--reprendre]` : `None` si ce n'est pas ce sous-verbe.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    (quoi == "politesse").then(|| lire(reste, d))
}

fn lire(reste: &[String], d: &mut Demande) -> Result<(), String> {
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
            d.motif = Some(m);
        }
        _ => return Err(format!("api {USAGE} : un seul site")),
    }
    let autres = d.ecrire || d.brut || d.valeurs || d.remplacer || !d.parametres.is_empty() || d.navigateur.is_some();
    if autres {
        return Err(format!("api {USAGE} : ni --param, --ecrire, --brut, --valeurs, --remplacer ni --navigateur"));
    }
    if d.reprendre && d.motif.is_none() {
        return Err(format!(
            "api {USAGE} : --reprendre lève la pause d'UN site, à nommer (`ecran api politesse` pour l'état des sites)"
        ));
    }
    Ok(())
}

/// Cette commande vient-elle d'un agent ? UN seul juge de « L'utilisateur à son terminal », celui d'`executer` et de
/// `--ecrire` ([`super::proposer::lanceur`]) : l'environnement d'un client d'agent, un client d'agent n'importe où
/// au-dessus jusqu'à l'init, une session déclarée — et une chaîne qui ne se remonte pas (bac à sable à pid isolé)
/// tenue pour un agent. Relecture finale du 04/12 (C39) : `politesse --reprendre`, `effacer` et `compacter` ne
/// regardaient que l'environnement et le client le plus proche parmi 40 ancêtres.
pub fn lancee_par_un_agent() -> bool {
    super::proposer::lanceur().is_err()
}

/// En tête de l'exécution : `politesse --reprendre` lancée par un agent est refusée ici (code 1), sans appeler le
/// service. Le reste va au service (`None`).
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || d.quoi.as_deref() != Some("politesse") || !d.reprendre || !lancee_par_un_agent() {
        return None;
    }
    Some(crate::agir::rendre(&refus_a_un_agent(d), d.json))
}

fn refus_a_un_agent(d: &Demande) -> Enveloppe {
    let site = d.motif.as_deref().unwrap_or("SITE");
    let mut e = Enveloppe::usage(
        "api",
        format!("politesse --reprendre : réservé à l'utilisateur, à son terminal — un agent ne lève pas une pause ({site}) ; rien n'est changé"),
    );
    e.code_sortie = Code::Usage;
    e.effet = Effet::Refuse;
    e.suite = Some(format!(
        "dis-le à l'utilisateur : qu'il règle le site lui-même dans le navigateur de l'agent, puis lance `ecran api politesse {site} --reprendre` à son terminal ; `ecran api politesse` montre l'état"
    ));
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identite;
    use crate::navigateur::analyser as analyser_ligne;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    #[test]
    fn ligne_politesse() {
        let d = a(&["api", "politesse"]).expect("sans site");
        assert_eq!((d.quoi.as_deref(), d.motif.as_deref(), d.reprendre), (Some("politesse"), None, false));
        let d = a(&["api", "politesse", "https://WWW.Exemple.fr/", "--reprendre", "--json"]).expect("reprendre");
        assert_eq!((d.motif.as_deref(), d.reprendre, d.json), (Some("https://www.exemple.fr"), true, true));
        assert_eq!(a(&["api", "politesse", "exemple.fr:8443"]).expect("hôte:port").motif.as_deref(), Some("exemple.fr:8443"));
        let c = crate::navigateur::corps(&d, "claude", std::path::Path::new("/e"));
        assert_eq!((c["quoi"].as_str(), c["motif"].as_str(), c["reprendre"].as_bool()), (Some("politesse"), Some("https://www.exemple.fr"), Some(true)));
        assert!(!crate::navigateur::agit(&d), "une lecture du registre : aucune réservation");
        for faux in [
            &["api", "politesse", "--reprendre"][..],
            &["api", "politesse", "a.fr", "b.fr"],
            &["api", "politesse", "exemple.fr/chemin"],
            &["api", "politesse", "exemple.fr", "--ecrire"],
            &["api", "politesse", "exemple.fr", "--param", "q=1"],
            &["api", "politesse", "--inconnue"],
            &["api", "politesse", "exemple.fr", "--brut"],
            &["api", "relancer", "stock", "--reprendre"],
        ] {
            assert!(a(faux).is_err(), "{faux:?}");
        }
        assert!(a(&["api", "politesse", "--reprendre"]).unwrap_err().contains("UN site"));
    }

    #[test]
    fn un_agent_ne_reprend_pas() {
        let mut d = a(&["api", "politesse", "exemple.fr", "--reprendre"]).expect("ligne");
        let e = refus_a_un_agent(&d);
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("réservé à l'utilisateur") && e.suite.as_deref().unwrap_or("").contains("--reprendre"), "{e:?}");
        // Sans --reprendre : jamais refusé ici (une lecture).
        d.reprendre = false;
        assert_eq!(executer_local(&d), None);
    }

    /// Relecture finale du 04/12 (C39) : `politesse --reprendre`, `effacer` et `compacter` ont le juge d'`executer` —
    /// toute la chaîne des ancêtres jusqu'à l'init, et une chaîne qui ne se remonte pas tenue pour un agent. Avant :
    /// le client le plus proche parmi 40 ancêtres seulement ; dans un bac à sable à pid isolé (`bwrap --unshare-pid`),
    /// l'environnement nettoyé, les trois gestes passaient alors qu'`executer` et `--ecrire` étaient refusés.
    #[test]
    fn le_juge_de_l_utilisateur_est_celui_d_executer() {
        let tmp = tempfile::tempdir().expect("tmp");
        let proc = tmp.path();
        let p = |pid, comm, args: &[&str], ppid, debut| identite::faux_processus(proc, pid, comm, args, ppid, debut);
        // L'utilisateur à son terminal, et la minuterie : pas un agent.
        p(1, "systemd", &["/sbin/init"], 0, 1);
        p(10, "systemd", &["/usr/lib/systemd/systemd", "--user"], 1, 5);
        p(20, "bash", &["/bin/bash"], 10, 100);
        p(21, "ecran", &["ecran", "api", "effacer", "--avant", "1j"], 20, 101);
        let agent_depuis = |proc: &std::path::Path, pid: u32, environnement: bool| {
            crate::api::proposer::lanceur_depuis(proc, pid, environnement, None).is_err()
        };
        assert!(!agent_depuis(proc, 21, false));
        assert!(agent_depuis(proc, 21, true), "l'environnement d'un client d'agent");
        assert!(crate::api::proposer::lanceur_depuis(proc, 21, false, Some("ma-session".into())).is_err(), "une session déclarée");
        // Claude Code au-dessus, derrière plus de 40 intermédiaires.
        p(50, "claude", &["/maison/x/.vscode/extensions/claude-code/claude"], 10, 700);
        for i in 0..45u32 {
            p(100 + i, "sh", &["/bin/sh"], if i == 0 { 50 } else { 99 + i }, 800 + u64::from(i));
        }
        p(200, "ecran", &["ecran", "api", "compacter", "--avant", "1j"], 144, 900);
        assert!(agent_depuis(proc, 200, false), "un client d'agent n'importe où au-dessus");
        // Un bac à sable à pid isolé : le pid 1 n'est pas l'init, rien ne se voit au-dessus.
        let tmp = tempfile::tempdir().expect("tmp");
        let proc = tmp.path();
        let p = |pid, comm, args: &[&str], ppid, debut| identite::faux_processus(proc, pid, comm, args, ppid, debut);
        p(1, "bwrap", &["bwrap", "--unshare-pid", "--", "bash"], 0, 1);
        p(2, "bash", &["bash", "-c", "ecran api effacer --avant 1j --avec-appels"], 1, 2);
        p(3, "ecran", &["ecran", "api", "effacer", "--avant", "1j", "--avec-appels"], 2, 3);
        assert!(agent_depuis(proc, 3, false), "la chaîne ne se remonte pas jusqu'à l'init : tenu pour un agent");
    }
}
