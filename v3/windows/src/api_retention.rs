//! `ecran api effacer`, `ecran api compacter` et la rétention des captures (lot L9), sous Windows — le pendant de
//! `cli/src/api/retention.rs`. La ligne, le geste et ses mots sont dans `ecran_commun::api::retention`.
//!
//! - `effacer ID|--avant Nj [--avec-appels]` : le dossier d'une capture ; refusé si un appel gardé en dépend, sauf
//!   `--avec-appels` (chaque appel est d'abord oublié par `api oublier`, au service) ;
//! - `compacter ID|--avant Nj` : seuls les échanges des appels gardés restent, réponses retirées ;
//! - après chaque `arreter` ou `liste` réussi, et à chaque tour des surveillances : les captures de plus de
//!   `ECRAN_API_RETENTION_JOURS` jours (90 par défaut, 0 : jamais) sont compactées, et c'est dit.
//!
//! `effacer` et `compacter` sont le geste de l'utilisateur : refusés depuis l'environnement d'un client d'agent (comme
//! `politesse --reprendre` sous Windows : l'environnement seul, pas les processus parents — un garde-fou contre
//! l'erreur d'un agent, pas une serrure).
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux (`cargo test`).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

use ecran_commun::api::dossier as commun_dossier;
use ecran_commun::api::retention as r;
use ecran_commun::{Effet, Enveloppe, Preuve};
use serde_json::json;

use crate::api_local;
use crate::client::{self, Api};
use crate::trafic::Sortie;

/// `effacer`, `compacter` : `None` = pas l'un d'eux.
pub(crate) fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    matches!(quoi, "effacer" | "compacter").then(|| lire(quoi, reste, a))
}

fn lire(quoi: &str, reste: &[String], a: &mut Api) -> Result<(), String> {
    let l = r::lire_ligne(quoi, reste)?;
    let autre = !a.parametres.is_empty()
        || a.ecrire
        || a.valeurs
        || a.brut
        || a.remplacer
        || a.navigateur.is_some()
        || a.delai_s.is_some()
        || !a.sites.is_empty()
        || a.rendre
        || a.reprendre;
    if autre {
        return Err(format!("api {quoi} : {} — aucune autre option (rien n'est envoyé au site)", r::USAGE));
    }
    a.capture = l.capture;
    a.avant_jours = l.avant_jours;
    a.avec_appels = l.avec_appels;
    Ok(())
}

fn ligne(a: &Api) -> r::Ligne {
    r::Ligne { capture: a.capture.clone(), avant_jours: a.avant_jours, avec_appels: a.avec_appels }
}

/// L'environnement d'un client d'agent (Claude Code, Codex, Hermès).
fn environnement_d_agent(var: impl Fn(&str) -> Option<String>, noms: &[String]) -> bool {
    var("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || var("CLAUDE_CODE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
        || noms.iter().any(|k| k.starts_with("CODEX_") || k.starts_with("HERMES_"))
}

/// `effacer` et `compacter`, entièrement ici (rien n'est envoyé au site ni à l'écran).
pub fn executer_local(a: &Api) -> Option<i32> {
    let quoi = a.quoi.as_str();
    if !matches!(quoi, "effacer" | "compacter") {
        return None;
    }
    let noms: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    if environnement_d_agent(|k| std::env::var(k).ok(), &noms) {
        return Some(client::rendre_enveloppe(&refus_a_un_agent(quoi, a), a.json));
    }
    let rapport = faire(&api_local::racine(), quoi, &ligne(a), crate::etat::maintenant(), |nom| {
        let o = Api { quoi: "oublier".into(), nom: Some(nom.to_string()), ..Default::default() };
        api_local::appel_interne(o).2 == 0
    });
    let s = Sortie {
        env: r::enveloppe(quoi, &ligne(a), &rapport),
        donnees: rapport.ok().map(|x| json!({"captures": x.captures})),
    };
    if a.json {
        println!("{}", s.en_json());
        return Some(i32::from(s.env.code_sortie.valeur()));
    }
    Some(client::rendre_enveloppe(&s.env, false))
}

/// Le geste, puis le dossier lisible : la capture compactée, ou l'index et `client.py` après un effacement.
fn faire(racine: &Path, quoi: &str, l: &r::Ligne, t: f64, oublier: impl FnMut(&str) -> bool) -> Result<r::Rapport, String> {
    let rapport = r::faire(racine, quoi, l, t, &crate::api_sortie::horodatage(), oublier)?;
    let manuels = ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_MANUELS").ok().as_deref());
    for x in rapport.captures.iter().filter(|x| x["fait"] == json!(true)) {
        let motif = (quoi == "compacter").then(|| x["capture"].as_str().unwrap_or(""));
        let _ = commun_dossier::refaire(racine, commun_dossier::WINDOWS, &manuels, motif);
    }
    Ok(rapport)
}

fn refus_a_un_agent(quoi: &str, a: &Api) -> Enveloppe {
    let cible = a.capture.clone().unwrap_or_else(|| format!("--avant {}j", a.avant_jours.unwrap_or(0)));
    let mut e = Enveloppe::usage(
        "api",
        format!("api {quoi} : réservé à l'utilisateur, à son terminal — un agent n'efface ni ne compacte une capture ({cible}) ; rien n'est changé"),
    );
    e.effet = Effet::Refuse;
    e.suite = Some(format!("dis-le à l'utilisateur : `ecran api {quoi} {cible}` à son terminal"));
    e
}

/// Le crochet d'après réponse : après un `arreter` ou une `liste` réussis, les captures passées l'âge sont compactées,
/// et c'est dit (`liste` aussi : sans nouvelle capture, un HAR resterait entier indéfiniment ; le tour des
/// surveillances l'applique de même, [`selon_l_age`]).
pub fn apres(a: &Api, s: &mut Sortie) -> Option<i32> {
    if !matches!(a.quoi.as_str(), "arreter" | "liste") || !s.env.ok() {
        return None;
    }
    selon_l_age(&api_local::racine(), s);
    None
}

/// La rétention, règle de l'utilisateur posée d'avance : les captures de plus de `ECRAN_API_RETENTION_JOURS` jours
/// (90 par défaut ; 0 : jamais) sont compactées, et c'est dit.
///
/// L'âge est celui du POSTE (relecture finale du 04/12, C35 et sa reprise : `compacter` est refusé à un agent, mais
/// `ECRAN_API_RETENTION_JOURS=1 ecran api liste`, tapé par lui, compactait tout ce qui avait plus d'un jour — corrigé
/// sous Linux, pas ici). La variable posée sur sa ligne par un agent ne raccourcit pas l'âge
/// ([`r::jours_appliques`] : jamais moins de 90 jours pour un agent) ; seuls l'utilisateur à son terminal et la tâche
/// planifiée règlent un âge plus court. Sous STOP, la commande d'un agent ne change rien sur le disque.
pub(crate) fn selon_l_age(racine: &Path, s: &mut Sortie) {
    let noms: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    let agent = environnement_d_agent(|k| std::env::var(k).ok(), &noms);
    // Le STOP est le fichier `stop` du dossier d'état (posé par le service ou à la main : sa présence suffit).
    let sous_stop = crate::etat::dossier().join("stop").exists();
    if let Some(jours) = age_applique(std::env::var(r::VARIABLE).ok().as_deref(), agent, sous_stop) {
        apres_dans(racine, jours, crate::etat::maintenant(), s);
    }
}

/// L'âge que la rétention d'office applique : `None` = rien n'est compacté.
fn age_applique(variable: Option<&str>, par_un_agent: bool, sous_stop: bool) -> Option<u32> {
    if par_un_agent && sous_stop {
        return None;
    }
    r::jours_appliques(variable, par_un_agent)
}

fn apres_dans(racine: &Path, jours: u32, t: f64, s: &mut Sortie) -> Option<i32> {
    let ids: Vec<String> = r::agees(racine, t, jours).into_iter().filter(|m| m.compactee.is_empty()).map(|m| m.id).collect();
    if ids.is_empty() {
        return None;
    }
    let rapport = r::compacter_tout(racine, &ids, &crate::api_sortie::horodatage());
    let manuels = ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_MANUELS").ok().as_deref());
    for id in &ids {
        let _ = commun_dossier::refaire(racine, commun_dossier::WINDOWS, &manuels, Some(id));
    }
    s.env.preuves.push(Preuve::new(
        "rétention",
        format!(
            "{} capture(s) de plus de {jours} jours compactée(s) : seuls les échanges des appels gardés restent, réponses retirées ({})",
            rapport.faits,
            r::VARIABLE
        ),
    ));
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::Code;

    #[test]
    fn lignes_et_retention_apres_arreter() {
        let mut a = Api { quoi: "effacer".into(), ..Default::default() };
        let mots = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(analyser("effacer", &mots(&["--avant", "30j", "--avec-appels"]), &mut a), Some(Ok(())));
        assert_eq!((a.avant_jours, a.avec_appels, a.capture.as_deref()), (Some(30), true, None));
        let mut b = Api { quoi: "compacter".into(), brut: true, ..Default::default() };
        assert!(matches!(analyser("compacter", &mots(&["x"]), &mut b), Some(Err(_))));
        assert!(analyser("liste", &[], &mut b).is_none());
        assert!(environnement_d_agent(|k| (k == "CLAUDECODE").then(|| "1".into()), &[]));
        assert!(!environnement_d_agent(|_| None, &["PILOTE_AGENT".into()]));

        // Après `arreter` : la capture de plus de 90 jours est compactée (sa réponse retirée), la récente non.
        let racine = std::env::temp_dir().join(format!("ecran-win-retention-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&racine);
        for (id, fin) in [("20260801-090000-vieille", 1_000.0), ("20261204-090000-recente", 9_000_000.0)] {
            let m = ecran_commun::api::Meta { id: id.into(), debut: fin - 1.0, fin: Some(fin), ..Default::default() };
            let e = ecran_commun::api::Echange { numero: 1, url: "https://exemple.fr/a".into(), methode: "GET".into(),
                reponse: Some(r#"{"solde": 512.3}"#.into()), ..Default::default() };
            ecran_commun::api::ecrire(&racine.join(id), &m, &[e]).unwrap();
        }
        let mut s: Sortie = trafic_fait();
        assert_eq!(apres_dans(&racine, 90, 9_000_000.0 + 60.0, &mut s), None);
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("1 capture(s) de plus de 90 jours compactée(s)")), "{:?}", s.env.preuves);
        let vieille = std::fs::read_to_string(racine.join("20260801-090000-vieille/capture.har")).unwrap();
        let recente = std::fs::read_to_string(racine.join("20261204-090000-recente/capture.har")).unwrap();
        assert!(!vieille.contains("512.3") && recente.contains("512.3"));
        let _ = std::fs::remove_dir_all(&racine);
    }

    /// Reprise de C35 : la rétention d'office ne se hâte pas sur la variable d'un agent. Une capture de 2 jours et
    /// `ECRAN_API_RETENTION_JOURS=1` : rien pour un agent (jamais moins de 90 jours), compactée pour l'utilisateur ;
    /// sous STOP, la commande d'un agent ne compacte rien, même une capture de plus de 90 jours.
    #[test]
    fn la_retention_d_office_d_un_agent_ne_hate_rien() {
        for (variable, agent, stop, attendu) in [
            (Some("1"), true, false, Some(90)),
            (Some("89"), true, false, Some(90)),
            (Some("365"), true, false, Some(365)),
            (Some("0"), true, false, None),
            (None, true, false, Some(90)),
            (None, true, true, None),
            (Some("1"), true, true, None),
            (Some("1"), false, false, Some(1)),
            (Some("1"), false, true, Some(1)),
            (None, false, false, Some(90)),
        ] {
            assert_eq!(age_applique(variable, agent, stop), attendu, "{variable:?}, agent : {agent}, STOP : {stop}");
        }
        let racine = std::env::temp_dir().join(format!("ecran-win-retention-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&racine);
        let jour = 86_400.0;
        let m = ecran_commun::api::Meta { id: "20261202-090000-deuxjours".into(), debut: 1_000.0, fin: Some(1_001.0), ..Default::default() };
        let e = ecran_commun::api::Echange { numero: 1, url: "https://exemple.fr/a".into(), methode: "GET".into(),
            reponse: Some(r#"{"solde": 512.3}"#.into()), ..Default::default() };
        ecran_commun::api::ecrire(&racine.join(&m.id), &m, &[e]).unwrap();
        let har = || std::fs::read_to_string(racine.join("20261202-090000-deuxjours/capture.har")).unwrap();
        let avant = har();
        let t = 1_001.0 + 2.0 * jour;
        // L'agent, la variable à 1 sur sa ligne : rien ne bouge, rien n'est dit.
        let mut s: Sortie = trafic_fait();
        if let Some(jours) = age_applique(Some("1"), true, false) {
            apres_dans(&racine, jours, t, &mut s);
        }
        assert_eq!(har(), avant, "la capture de 2 jours reste entière pour un agent");
        assert!(s.env.preuves.iter().all(|p| p.quoi != "rétention"), "{:?}", s.env.preuves);
        // L'utilisateur à son terminal, même réglage : compactée.
        let mut s: Sortie = trafic_fait();
        if let Some(jours) = age_applique(Some("1"), false, false) {
            apres_dans(&racine, jours, t, &mut s);
        }
        assert!(!har().contains("512.3"), "le réglage de l'utilisateur vaut toujours");
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("de plus de 1 jours compactée(s)")), "{:?}", s.env.preuves);
        let _ = std::fs::remove_dir_all(&racine);
    }

    fn trafic_fait() -> Sortie {
        let mut env = Enveloppe::pour("api");
        env.code_sortie = Code::Succes;
        env.into()
    }

    /// De bout en bout contre un VRAI Chrome (`tests/banc/scenarios-api-windows.sh`) : une capture écrite par le
    /// portage, la recherche gardée, la capture compactée (la page et la réponse retirées, aucune valeur de la boutique
    /// ne reste), puis une relance du portage sur la capture compactée — conforme, la boutique reçoit la recherche ;
    /// effacer refusé tant que l'appel existe. Tout ce qui est créé ici est retiré à la fin. Ignoré sinon.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_retention() {
        use crate::trafic::{self, Contexte, DemandeGarde, DemandeRelance};
        use crate::{devtools, navigateur};
        use std::sync::Arc;
        use std::time::Duration;

        fn local() -> String {
            crate::api_sortie::horodatage()
        }
        let dossier = std::path::PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = std::path::PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = || -> usize {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter(|v| v["route"] == "/api/produits")
                .count()
        };
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let racine = trafic::racine(&dossier);

        // Une capture de la page d'accueil (elle cherche « doliprane » et lit la réponse).
        let s = trafic::capturer(&ctx, Some("retention-win"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let page = devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.starts_with(&boutique)).expect("onglet");
        let (sess, _e) = devtools::Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu() == avant && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let id = s.donnees.as_ref().unwrap()["id"].as_str().unwrap().to_string();
        let har = || std::fs::read_to_string(racine.join(&id).join("capture.har")).unwrap_or_default();
        assert!(har().contains("Doliprane 1000 mg") && har().contains("Boutique du banc"), "les réponses sont capturées");

        let v = trafic::voir(&ctx, Some(&id), None, false).await;
        let n = v.donnees.as_ref().unwrap()["points"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["methode"] == "GET" && p["modele"] == "/api/produits")
            .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
            .expect("GET /api/produits") as usize;
        let d = DemandeGarde { nom: Some("ret-win"), capture: Some(&id), numero: Some(n), parametres: &[], remplacer: true, champs: &[] };
        assert_eq!(trafic::garder(&ctx, &d).await.env.code_sortie, Code::Succes, "garder");

        // Compacter : la page et la réponse retirées ; l'échange gardé seul, sa requête entière.
        let l = r::Ligne { capture: Some(id.clone()), ..Default::default() };
        let rap = faire(&racine, "compacter", &l, crate::etat::maintenant(), |_| panic!("rien à oublier")).expect("compacter");
        assert_eq!(rap.faits, 1, "{:?}", rap.lignes);
        let h = har();
        for x in ["Doliprane 1000 mg", "3400935955838", "Boutique du banc"] {
            assert!(!h.contains(x), "{x} resté");
        }
        assert!(h.contains("/api/produits?q=doliprane") && h.contains("\"compactee\""), "{h}");

        // La relance sur la capture compactée : conforme (le verdict juge la forme gardée), reçue par la boutique.
        let avant = recu();
        let rel = DemandeRelance { nom: Some("ret-win"), parametres: &[], ecrire: false, navigateur: None, delai: Duration::from_secs(30) };
        let s = trafic::relancer(&ctx, &rel).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer : {}", s.env.resume);
        assert_eq!(s.donnees.as_ref().unwrap()["verdict"], "conforme");
        assert_eq!(recu(), avant + 1);

        // Effacer : refusé tant que l'appel gardé existe.
        let l = r::Ligne { capture: Some(id.clone()), ..Default::default() };
        let rap = faire(&racine, "effacer", &l, crate::etat::maintenant(), |_| false).expect("effacer");
        assert_eq!((rap.faits, rap.refus), (0, 1), "{:?}", rap.lignes);
        assert!(racine.join(&id).exists());

        assert_eq!(trafic::oublier(&ctx, Some("ret-win")).await.env.code_sortie, Code::Succes);
        let rap = faire(&racine, "effacer", &l, crate::etat::maintenant(), |_| false).expect("effacer");
        assert_eq!(rap.faits, 1, "{:?}", rap.lignes);
        assert!(!racine.join(&id).exists());
        for f in [commun_dossier::LISEZMOI, commun_dossier::CLIENT] {
            let _ = std::fs::remove_file(racine.join(f));
        }
    }
}
