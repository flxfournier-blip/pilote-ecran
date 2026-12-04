//! Les points d'accroche de `ecran api` côté commande, sous Windows — le pendant de `cli/src/api/mod.rs` (Linux).
//! Posés une fois, avant les lots qui étendent `ecran api`, pour que chacun y branche SA ligne sans gêner les autres :
//!
//! - [`racine`] : le dossier des captures (`%LOCALAPPDATA%\pilote-ecran\api`, ou `<PILOTE_ETAT>\api`) ;
//! - [`analyser`] : un sous-verbe que `analyser_api` (client.rs) ne connaît pas, avec le reste de la ligne, options
//!   inconnues comprises ; `None` = inconnu ;
//! - [`valider`] : ce qui va avec quoi (une option commune sur un sous-verbe) ;
//! - [`executer_local`] : un sous-verbe entièrement local, qui ne parle pas au service ;
//! - [`apres`] : après la réponse du service, avant l'impression, dans un ORDRE FIXE — sortie, surveillance, dossier ;
//! - [`appel_interne`] : `POST /api` puis [`apres`], SANS rien imprimer (surveillances, séries, MCP, propositions).
//!
//! La réservation, le STOP et `--rendre` sont tenus par le service (`service.rs`, `poste.rs`) : sous Windows, la
//! réservation vit dans le service, qui seul sait si CET appel l'a prise.
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux (`cargo test`).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;

use ecran_commun::{Code, Effet, Enveloppe};
use serde_json::Value;

use crate::client::{self, Api};
use crate::trafic::{self, Sortie};
use crate::{api_dossier, api_serie, api_sortie, api_surveillance, etat};

/// L'analyse d'un sous-verbe d'un lot : (sous-verbe, ce qui le suit, la ligne à compléter). « Ce qui le suit » : les
/// mots ET les options que `lire_api` ne connaît pas (`--toutes 15m`), dans l'ordre de la ligne ; les options connues
/// (`--json`, `--param`, `--site`…) sont déjà lues dans `Api`, et `quoi` y est déjà posé. Une option inconnue que le
/// lot ne lit pas, il la refuse (« option non reconnue pour api : --x »), jamais en silence.
pub(crate) type Analyse = fn(&str, &[String], &mut Api) -> Option<Result<(), String>>;
/// Ce qui va avec quoi pour les options d'un lot : le refus, sans jamais citer une valeur.
type Validation = fn(&Api) -> Result<(), String>;
/// Un sous-verbe entièrement local : le code de sortie, ou `None` si ce n'est pas le sien.
type Local = fn(&Api) -> Option<i32>;
/// Un crochet d'après la réponse : il peut changer la sortie et rendre un code de sortie.
type Crochet = fn(&Api, &mut Sortie) -> Option<i32>;

/// Les sous-verbes des lots, après ceux d'`analyser_api` : une ligne par sous-verbe, `("nom", lot::analyser)`.
const SOUS_VERBES: &[(&str, Analyse)] = &[
    ("politesse", crate::politesse::analyser), // lot L1
    ("surveiller", api_surveillance::analyser), ("surveillances", api_surveillance::analyser), ("connexion", api_surveillance::analyser), // lot L5
    ("dossier", api_dossier::analyser),        // lot L6
    ("mcp", crate::api_mcp::analyser),         // lot L7
    ("effacer", crate::api_retention::analyser), ("compacter", crate::api_retention::analyser), // lot L9
];

/// Ce qui va avec quoi, pour les options d'un lot : une ligne par lot, `lot::valider`.
const VALIDATIONS: &[Validation] = &[
    valider_site,        // lot L2
    api_sortie::valider, // lot L3
    api_serie::valider,  // lot L4
    api_surveillance::valider, // lot L5 : relancer --comparer, --reprendre
];

/// Lot L2 : `--site` va avec `capturer` seulement, et chaque motif désigne un site (pas tout un domaine : `fr`). La
/// forme est lue par `analyser_api` (`commun::api::sites`) ; le service garde le site de l'onglet actif quand `--site`
/// manque, et refuse un site de santé (`ECRAN_API_SITES_SANTE`).
fn valider_site(a: &Api) -> Result<(), String> {
    if a.sites.is_empty() {
        return Ok(());
    }
    if a.quoi != "capturer" {
        return Err("--site va avec `api capturer`".into());
    }
    ecran_commun::api::caviardage::valider_sites(&a.sites)
}

/// Les sous-verbes entièrement locaux : une ligne par lot, `lot::executer_local`.
const LOCAUX: &[Local] = &[
    ecriture_d_un_agent,              // `appeler|relancer --ecrire` refusé à un agent (relecture finale, C29)
    crate::politesse::executer_local, // lot L1 : `politesse --reprendre` refusé à un agent
    api_serie::executer_local,        // lot L4 : une série (--pour, --toutes-pages), un appel_interne par valeur
    api_surveillance::executer_local, // lot L5 : surveiller, surveillances, connexion
    api_dossier::executer_local,      // lot L6
    crate::api_mcp::executer_local,   // lot L7 : la session MCP, une relance par appel_interne
    crate::api_retention::executer_local, // lot L9 : effacer, compacter
];

/// Après la réponse du service, dans cet ORDRE FIXE (chaque lot remplace SA ligne par sa fonction).
const CROCHETS: &[Crochet] = &[
    api_sortie::apres, // lot L3 : la sortie (--champ, --csv, --vers)
    api_surveillance::apres, // lot L5 : relancer --comparer, oublier, garder --remplacer
    api_dossier::apres, // lot L6 : le dossier lisible de la capture
    crate::api_retention::apres, // lot L9 : après `arreter` et `liste`, les captures passées l'âge compactées
];

/// Le dossier des captures et des appels gardés, pour les lots qui écrivent à côté d'eux côté commande (surveillances,
/// dossier lisible, propositions) ; la même règle que le service (`trafic::racine` du dossier d'état).
#[allow(dead_code)]
pub fn racine() -> PathBuf {
    trafic::racine(&etat::dossier())
}

/// Un sous-verbe inconnu d'`analyser_api` : celui d'un lot, analysé par lui avec le reste de la ligne (options
/// inconnues comprises) ; `None` = inconnu.
pub fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    if let Some(m) = sans_file_d_approbation(quoi) {
        return Some(Err(m)); // lot L8
    }
    let (_, f) = SOUS_VERBES.iter().find(|(nom, _)| *nom == quoi)?;
    f(quoi, reste, a)
}

/// Lot L8 : `proposer`, `bons`, `bon voir`, `executer` (une écriture préparée par un agent, exécutée sur le feu vert
/// de l'utilisateur, au poste) passent par une file d'approbation qui n'existe pas sous Windows : refus explicite,
/// code 1, rien n'est envoyé — l'utilisateur tape lui-même l'écriture, à son terminal ([`ecriture_d_un_agent`]).
fn sans_file_d_approbation(quoi: &str) -> Option<String> {
    matches!(quoi, "proposer" | "bons" | "bon" | "executer")
        .then(|| {
            "pas de file d'approbation sous Windows : une écriture, l'utilisateur la tape lui-même à son terminal \
             (`ecran.exe api relancer NOM --ecrire`) — jamais un agent"
                .to_string()
        })
}

/// `appeler` ou `relancer` avec `--ecrire`, tapé depuis l'environnement d'un agent (Claude Code, Codex, Hermès — le
/// juge de `politesse --reprendre`, d'`effacer` et de `compacter`) : refusé ICI, code 1, sans appeler le service.
/// Sous Windows il n'y a pas de file d'approbation : une écriture, l'utilisateur la tape lui-même, à son terminal —
/// et jusqu'ici seul le README le disait (relecture finale du 04/12, C29 : le refus d'un POST sans `--ecrire`
/// soufflait la commande, l'agent pressé la retapait avec `--ecrire` et le POST partait). `--ecrire` ne vient que
/// de la ligne tapée : la série le refuse, le MCP et les surveillances ne le posent jamais. `None` : la ligne passe.
fn ecriture_d_un_agent(a: &Api) -> Option<i32> {
    let noms: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    let agent = crate::politesse::environnement_d_agent(|k| std::env::var(k).ok(), &noms);
    refus_d_ecriture(a, agent).map(|e| client::rendre_enveloppe(&e, a.json))
}

fn refus_d_ecriture(a: &Api, agent: bool) -> Option<Enveloppe> {
    if !agent || !a.ecrire || !matches!(a.quoi.as_str(), "appeler" | "relancer") {
        return None;
    }
    let mut e = Enveloppe::usage(
        "api",
        "--ecrire est réservé à l'utilisateur, à son terminal : un agent n'envoie pas une écriture (elle peut commander, \
         envoyer, supprimer) — rien n'est parti",
    );
    e.code_sortie = Code::Usage;
    e.effet = Effet::Refuse;
    e.suite = Some(
        "dis-le à l'utilisateur : qu'il tape lui-même la commande, avec --ecrire, dans son terminal (pas de file \
         d'approbation sous Windows)"
            .into(),
    );
    Some(e)
}

/// Ce qui complète l'usage de `ecran api` : les sous-verbes des lots (rien tant qu'aucun n'est branché).
pub fn usage_des_lots() -> String {
    if SOUS_VERBES.is_empty() {
        return String::new();
    }
    let noms: Vec<&str> = SOUS_VERBES.iter().map(|(n, _)| *n).collect();
    format!(" — et : {}", noms.join(", "))
}

/// Ce qui va avec quoi, une fois la forme lue par `analyser_api` : `--rendre` (ce lot), puis la validation de chaque
/// lot. Toutes les options communes sont désormais servies (`--comparer` et `--reprendre` par le lot L5) : aucune
/// n'est acceptée pour être ignorée.
pub fn valider(a: &Api) -> Result<(), String> {
    if a.rendre && !matches!(a.quoi.as_str(), "appeler" | "relancer") {
        return Err("--rendre va avec `api appeler` et `api relancer`".into());
    }
    VALIDATIONS.iter().try_for_each(|v| v(a))
}

/// Un sous-verbe entièrement local (sans le service) : son code de sortie ; `None` = à envoyer au service.
pub fn executer_local(a: &Api) -> Option<i32> {
    LOCAUX.iter().find_map(|f| f(a))
}

/// Après la réponse du service, avant l'impression : chaque crochet, dans l'ordre fixe. Le premier code rendu par un
/// crochet remplace celui de l'enveloppe ; les crochets suivants passent quand même.
pub fn apres(a: &Api, s: &mut Sortie) -> Option<i32> {
    let mut code = None;
    for f in CROCHETS {
        let c = f(a, s);
        code = code.or(c);
    }
    code
}

/// La réponse du service, crochets passés : (l'enveloppe, le corps pour `--json` — enveloppe + `donnees` —, le code
/// de sortie). Sans corps du service (arrêté, refus, peut-être parti), aucun crochet ne passe : rien n'est à ranger.
fn terminer(a: &Api, (mut s, corps): (Sortie, bool)) -> (Enveloppe, Option<Value>, i32) {
    let code = if corps { apres(a, &mut s) } else { None };
    let code = code.unwrap_or_else(|| i32::from(s.env.code_sortie.valeur()));
    let v = corps.then(|| s.en_json());
    (s.env, v, code)
}

/// Les sites dont les valeurs ne vont pas au lecteur de cette ligne : ceux de `ECRAN_API_SITES_PERSONNELS` (aucun par
/// défaut : à l'utilisateur de les nommer — administration, santé, banque) quand le lecteur est un agent EN LIGNE
/// (Claude Code, Codex : son environnement, ou son nom) et que la ligne écrirait des valeurs sur sa sortie
/// (`appeler` et `relancer` hors `--vers` seul, `voir --valeurs`). Le service refuse alors, rien ne part ; `--vers
/// DOSSIER` (un fichier du poste) reste permis. Sous Windows, le lecteur se reconnaît à son environnement seulement
/// (pas aux processus parents, comme sous Linux) : une garde contre l'élan d'un agent, pas une serrure.
pub(crate) fn sans_valeurs(a: &Api) -> Vec<String> {
    sans_valeurs_selon(a, personnels, lecteur_en_ligne)
}

/// `ECRAN_API_SITES_PERSONNELS` (vide par défaut).
fn personnels() -> Vec<String> {
    ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_PERSONNELS").ok().as_deref())
}

/// Le lecteur est-il un agent en ligne (Claude Code, Codex) ? Son environnement, ou son nom.
fn lecteur_en_ligne() -> bool {
    let agent = client::agent_courant().trim().to_lowercase();
    std::env::var("CLAUDECODE").is_ok_and(|v| !v.is_empty())
        || std::env::var("CLAUDE_CODE_ENTRYPOINT").is_ok_and(|v| !v.is_empty())
        || std::env::vars().any(|(k, _)| k.starts_with("CODEX_"))
        || agent == "claude"
        || agent == "codex"
}

/// Les sites personnels si le lecteur est en ligne, QUELLE QUE SOIT la ligne : pour ce qui écrit lui-même sur la sortie
/// après l'appel (une série avec `--vers` : `plage::retenir`).
pub(crate) fn personnels_retenus() -> Vec<String> {
    if lecteur_en_ligne() {
        personnels()
    } else {
        vec![]
    }
}

fn sans_valeurs_selon(a: &Api, personnels: impl FnOnce() -> Vec<String>, en_ligne: impl FnOnce() -> bool) -> Vec<String> {
    let concernee = match a.quoi.as_str() {
        "appeler" | "relancer" => !(a.vers.is_some() && !a.json && !a.comparer),
        "voir" => a.valeurs,
        _ => false,
    };
    if !concernee {
        return vec![];
    }
    let liste = personnels();
    if liste.is_empty() || !en_ligne() {
        return vec![];
    }
    liste
}

/// `POST /api` (le service tient la réservation, le STOP et `--rendre`), puis la chaîne [`apres`], SANS rien imprimer.
pub fn appel_interne(a: Api) -> (Enveloppe, Option<Value>, i32) {
    let r = client::poster_api(&a);
    terminer(&a, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn api(quoi: &str) -> Api {
        Api { quoi: quoi.into(), ..Default::default() }
    }

    /// La ligne qui écrirait des valeurs sur la sortie d'un agent en ligne emporte les sites personnels ; `--vers` seul,
    /// une autre ligne, l'utilisateur : rien.
    #[test]
    fn sans_valeurs_selon_la_ligne() {
        let perso = || vec!["impots.exemple".to_string()];
        let s = |a: Api, en_ligne: bool| sans_valeurs_selon(&a, perso, || en_ligne);
        for a in [
            api("relancer"),
            Api { champs: vec!["a".into()], ..api("relancer") },
            Api { vers: Some("C:/d".into()), json: true, ..api("relancer") },
            Api { vers: Some("C:/d".into()), comparer: true, ..api("relancer") },
            api("appeler"),
            Api { valeurs: true, ..api("voir") },
        ] {
            assert_eq!(s(a.clone(), true), vec!["impots.exemple"], "{a:?}");
            assert!(s(a, false).is_empty());
        }
        for a in [Api { vers: Some("C:/d".into()), ..api("relancer") }, api("voir"), api("liste"), api("garder")] {
            assert!(s(a, true).is_empty());
        }
        assert!(sans_valeurs_selon(&api("relancer"), Vec::new, || true).is_empty(), "aucune liste : rien");
    }

    #[test]
    fn rendre_seulement_sur_un_appel() {
        for q in ["appeler", "relancer"] {
            assert_eq!(valider(&Api { rendre: true, ..api(q) }), Ok(()), "{q}");
        }
        for q in ["capturer", "arreter", "liste", "voir", "garder", "oublier"] {
            let e = valider(&Api { rendre: true, ..api(q) }).unwrap_err();
            assert!(e.contains("--rendre va avec"), "{q} : {e}");
        }
    }

    /// Les options communes sont toutes servies : `--comparer` et `--reprendre` (lot L5) jugées, jamais ignorées.
    #[test]
    fn options_des_lots_jugees() {
        let r = api("relancer");
        assert_eq!(valider(&Api { comparer: true, ..r.clone() }), Ok(()), "lot L5 : relancer --comparer");
        let e = valider(&Api { reprendre: true, ..r.clone() }).unwrap_err();
        assert!(e.contains("--reprendre va avec"), "{e}");
        let e = valider(&Api { comparer: true, ..api("voir") }).unwrap_err();
        assert!(e.contains("--comparer va avec `api relancer`"), "{e}");
        assert_eq!(valider(&r), Ok(()));
        // Branchées (lot L4) : jugées par `api_serie::valider`.
        assert_eq!(valider(&Api { pour: Some("mois=2024-12..2026-11".into()), ..r.clone() }), Ok(()));
        let e = valider(&Api { max_pages: Some(3), ..r.clone() }).unwrap_err();
        assert!(e.contains("vont avec --toutes-pages"), "{e}");
    }

    /// Lot L2 : `--site` est branché, avec `capturer` seulement ; un domaine entier est refusé.
    #[test]
    fn site_avec_capturer_seulement() {
        let sites = |q: &str, s: &[&str]| Api { sites: s.iter().map(|x| x.to_string()).collect(), ..api(q) };
        assert_eq!(valider(&sites("capturer", &["exemple.fr", "http://127.0.0.1:8123"])), Ok(()));
        for q in ["relancer", "appeler", "voir", "garder"] {
            assert_eq!(valider(&sites(q, &["exemple.fr"])), Err("--site va avec `api capturer`".to_string()), "{q}");
        }
        assert!(valider(&sites("capturer", &["fr"])).unwrap_err().contains("tout un domaine"));
    }

    #[test]
    fn sous_verbe_inconnu_et_rien_de_local() {
        let mut a = Api::default();
        assert_eq!(analyser("inexistant", &[], &mut a), None, "aucun lot ne le sert : inconnu");
        assert_eq!(
            usage_des_lots(),
            " — et : politesse, surveiller, surveillances, connexion, dossier, mcp, effacer, compacter",
            "lots L1, L5, L6, L7 et L9"
        );
        assert_eq!(valider(&Api { reprendre: true, ..api("politesse") }), Ok(()), "lot L1 : politesse --reprendre");
        assert_eq!(executer_local(&api("liste")), None);
    }

    /// Lot L8 : pas de file d'approbation sous Windows — `proposer` (et `bons`, `bon`, `executer`) refusés, code 1,
    /// avec la commande que l'UTILISATEUR tape à son terminal (jamais « toi » : pour un agent, « toi », c'est lui) ;
    /// absents de l'usage.
    #[test]
    fn proposer_refuse_sans_file_d_approbation() {
        for q in ["proposer", "bons", "bon", "executer"] {
            let mut a = Api::default();
            let e = analyser(q, &["panier".to_string()], &mut a).expect("connu").unwrap_err();
            assert_eq!(
                e,
                "pas de file d'approbation sous Windows : une écriture, l'utilisateur la tape lui-même à son terminal \
                 (`ecran.exe api relancer NOM --ecrire`) — jamais un agent",
                "{q}"
            );
        }
        assert!(!usage_des_lots().contains("proposer"));
    }

    /// Relecture finale du 04/12, C29 : `--ecrire` tapé depuis l'environnement d'un agent (Claude Code, Codex,
    /// Hermès) est refusé ici, code 1, sans appeler le service — la règle « une écriture, l'utilisateur la tape
    /// lui-même » n'était tenue que par la documentation, et le refus sans `--ecrire` soufflait la commande à
    /// l'agent. L'utilisateur à son terminal garde `--ecrire` ; une lecture passe.
    #[test]
    fn ecrire_refuse_a_un_agent() {
        let relancer = Api { ecrire: true, nom: Some("panier".into()), parametres: vec!["quantite=7".into()], ..api("relancer") };
        let appeler = Api { ecrire: true, capture: Some("20261204-0900".into()), parametres: vec!["quantite=3".into()], ..api("appeler") };
        for a in [&relancer, &appeler] {
            let e = refus_d_ecriture(a, true).expect("refusé à un agent");
            assert_eq!((e.code_sortie, e.effet), (Code::Usage, Effet::Refuse), "{}", a.quoi);
            assert!(e.resume.contains("réservé à l'utilisateur, à son terminal") && e.resume.contains("rien n'est parti"), "{}", e.resume);
            let suite = e.suite.clone().unwrap_or_default();
            assert!(suite.contains("dis-le à l'utilisateur"), "{suite}");
            assert!(!format!("{} {suite}", e.resume).contains("quantite"), "aucune valeur dans le refus");
            assert_eq!(refus_d_ecriture(a, false), None, "l'utilisateur à son terminal garde --ecrire ({})", a.quoi);
        }
        let lecture = Api { ecrire: false, ..relancer.clone() };
        assert_eq!(refus_d_ecriture(&lecture, true), None, "sans --ecrire : la ligne part au service, qui juge la méthode");
        assert_eq!(refus_d_ecriture(&Api { ecrire: true, ..api("liste") }, true), None, "appeler et relancer seulement");
        // L'environnement d'un agent, lu comme pour `politesse --reprendre`, `effacer` et `compacter`.
        use crate::politesse::environnement_d_agent as agent;
        assert!(agent(|k| (k == "CLAUDECODE").then(|| "1".into()), &[]));
        assert!(agent(|k| (k == "CLAUDE_CODE_ENTRYPOINT").then(|| "cli".into()), &[]));
        assert!(agent(|_| None, &["CODEX_HOME".into()]) && agent(|_| None, &["HERMES_HOME".into()]));
        assert!(!agent(|_| None, &["USERPROFILE".into(), "PILOTE_AGENT".into()]));
    }

    /// Sans crochet branché, la réponse passe telle quelle ; sans corps du service, l'enveloppe seule.
    #[test]
    fn terminer_sans_crochet() {
        let mut env = trafic::lu("api", "2 capture(s)", None);
        env.code_sortie = Code::Succes;
        let donnees = json!({"captures": [], "appels": []});
        let (e, corps, code) = terminer(&api("liste"), (Sortie { env: env.clone(), donnees: Some(donnees.clone()) }, true));
        assert_eq!((e.clone(), code), (env.clone(), 0));
        let corps = corps.expect("corps");
        assert_eq!(corps["donnees"], donnees);
        assert_eq!(corps["resume"], "2 capture(s)");
        let refus = trafic::pas_fait("api", Code::Usage, "service arrêté", None);
        let (e, corps, code) = terminer(&api("relancer"), (Sortie { env: refus.clone(), donnees: None }, false));
        assert_eq!((e, corps, code), (refus, None, 1));
    }
}
