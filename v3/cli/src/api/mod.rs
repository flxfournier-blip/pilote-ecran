//! `ecran api` côté commande (Linux) : les points d'accroche des lots du chantier du 03/12/2026 (surveillances,
//! sorties, dossier lisible, MCP, écritures sur feu vert…), `--rendre`, et les listes de sites propres au poste.
//!
//! Échafaudage (lot L0a) : tant qu'aucun lot n'y a mis sa ligne, rien ne change pour `ecran api`, sauf `--rendre`.
//! - [`analyser`] : un sous-verbe qu'`analyser_api` (navigateur.rs) ne connaît pas (`surveiller`, `mcp`, `proposer`…),
//!   avec le reste de la ligne, options inconnues comprises ; [`valider`] : chaque option avec son sous-verbe ;
//! - [`executer_local`] : les sous-verbes traités ici entièrement, sans `POST /navigateur` (surveillances, surveiller,
//!   connexion, dossier, mcp, proposer, bons, bon, executer) ;
//! - [`apres`] : après la réponse du service, avant l'impression, dans un ORDRE FIXE : sortie (L3), surveillance (L5),
//!   dossier (L6) ;
//! - [`appel_interne`] : un appel complet (réservation, `POST /navigateur`, crochets `apres`, `--rendre`) SANS rien
//!   imprimer — pour les surveillances, les séries, le MCP et `proposer` ;
//! - [`racine`] : le dossier des captures ; [`sites_manuels`], [`sites_personnels`] : les listes du poste.
//!
//! Chaque table ci-dessous prend UNE ligne par lot. En cas de conflit à la fusion : garder les deux lignes, dans
//! l'ordre de fusion (pour `CROCHETS_APRES` : sortie, surveillance, dossier).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use ecran_commun::{Enveloppe, Preuve};
use serde_json::Value;

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

mod politesse; // lot L1
mod capture; // lot L2
pub mod sortie; // lot L3 : --champ, --csv, --vers
mod serie; // lot L4 : --pour, --toutes-pages
mod surveillance; // lot L5
mod dossier; // lot L6
mod mcp; // lot L7 : `api mcp`, les appels gardés servis à un agent (lecture)
mod proposer; // lot L8 : une écriture sur le feu vert de l'utilisateur, au poste
mod retention; // lot L9 : effacer, compacter, la rétention (après `arreter`, `liste` et le tour des surveillances)

/// Lit un sous-verbe d'un lot : `None` = pas le sien ; `Some(Err)` = le sien, mal formé (message d'usage).
type Analyseur = fn(&str, &[String], &mut Demande) -> Option<Result<(), String>>;
/// Juge une ligne analysée (une option avec son sous-verbe, deux options ensemble).
type Valideur = fn(&Demande) -> Result<(), String>;
/// Traite un sous-verbe local : `None` = pas le sien ; `Some(code)` = traité ici (imprimé), et son code de sortie.
type Local = fn(&Demande) -> Option<i32>;
/// Complète l'enveloppe et le corps du service (`--json`) après l'appel ; peut imposer un code de sortie.
type Apres = fn(&Demande, &mut Enveloppe, &mut Option<Value>) -> Option<i32>;

/// L'usage des sous-verbes servis ici, ajouté au message d'usage d'`ecran api` (« api surveiller NOM … »).
const USAGES: &[&str] = &[
    politesse::USAGE, // lot L1
    surveillance::USAGE, // lot L5
    proposer::USAGE,     // lot L8
    retention::USAGE,    // lot L9
];
const ANALYSEURS: &[Analyseur] = &[
    politesse::analyser, // lot L1
    surveillance::analyser, // lot L5
    dossier::analyser,   // lot L6
    mcp::analyser,       // lot L7
    proposer::analyser,  // lot L8
    retention::analyser, // lot L9
];
const VALIDEURS: &[Valideur] = &[
    capture::valider, // lot L2
    sortie::valider,  // lot L3
    serie::valider,   // lot L4
    surveillance::valider, // lot L5 : relancer --comparer
];
const LOCAUX: &[Local] = &[
    politesse::executer_local, // lot L1
    serie::executer_local,     // lot L4 : une série se joue ici, un appel_interne par valeur
    surveillance::executer_local, // lot L5 : surveiller, surveillances, connexion
    dossier::executer_local,   // lot L6
    mcp::executer_local,       // lot L7 : la session MCP, une relance par appel_interne
    proposer::executer_local,  // lot L8 : proposer, bons, bon voir, executer (la relance par appel_interne)
    retention::executer_local, // lot L9 : effacer, compacter
];
/// Dans cet ordre : `sortie::apres` (L3), `surveillance::apres` (L5), `dossier::apres` (L6), `retention::apres` (L9).
const CROCHETS_APRES: &[Apres] = &[
    sortie::apres,  // lot L3
    surveillance::apres, // lot L5 : relancer --comparer, oublier, garder --remplacer
    dossier::apres, // lot L6
    retention::apres, // lot L9 : après `arreter` et `liste`, les captures passées l'âge compactées
];

/// Les options posées par L0a (`navigateur::analyser` en lit la forme) et les sous-verbes qui les SERVENT. Une option
/// qu'aucune ligne ne sert pour ce sous-verbe est refusée comme aujourd'hui une option inconnue : rien n'est accepté
/// pour être ignoré. Un lot qui sert une option ajoute sa ligne (`("--champ", &["appeler", "relancer", "garder"])`).
const SERVIES: &[(&str, &[&str])] = &[
    ("--rendre", &["appeler", "relancer"]),
    ("--reprendre", &["politesse"]), // lot L1
    ("--site", &["capturer"]),       // lot L2
    ("--champ", &["appeler", "relancer", "garder"]), // lot L3
    ("--csv", &["appeler", "relancer"]),             // lot L3
    ("--vers", &["appeler", "relancer"]),            // lot L3
    // lot L4 : les séries
    ("--pour", &["appeler", "relancer"]), ("--toutes-pages", &["appeler", "relancer"]), ("--max-pages", &["appeler", "relancer"]),
    ("--pause", &["appeler", "relancer"]), ("--liste", &["appeler", "relancer"]),
    ("--champ", &["surveiller"]), ("--comparer", &["relancer"]), ("--reprendre", &["surveiller"]), // lot L5
];

/// La suite du message d'usage d'`ecran api` : les sous-verbes servis ici.
pub fn usage_en_plus() -> String {
    USAGES.iter().map(|u| format!(" | {u}")).collect()
}

/// Un sous-verbe qu'`analyser_api` ne connaît pas : `None` = inconnu de tous les lots.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    ANALYSEURS.iter().find_map(|a| a(quoi, reste, d))
}

/// Les options de L0a données sur cette ligne.
fn options_donnees(d: &Demande) -> Vec<&'static str> {
    [
        ("--site", !d.sites.is_empty()),
        ("--champ", !d.champs.is_empty()),
        ("--csv", d.csv.is_some()),
        ("--vers", d.vers.is_some()),
        ("--pour", d.pour.is_some()),
        ("--toutes-pages", d.toutes_pages),
        ("--max-pages", d.max_pages.is_some()),
        ("--pause", d.pause_s.is_some()),
        ("--liste", d.liste.is_some()),
        ("--comparer", d.comparer),
        ("--rendre", d.rendre),
        ("--reprendre", d.reprendre),
    ]
    .into_iter()
    .filter(|(_, donnee)| *donnee)
    .map(|(o, _)| o)
    .collect()
}

/// « `api a` », « `api a` et `api b` », « `api a`, `api b` et `api c` ».
fn en_liste(sous_verbes: &[&str]) -> String {
    let v: Vec<String> = sous_verbes.iter().map(|s| format!("`api {s}`")).collect();
    match v.split_last() {
        Some((dernier, debut)) if !debut.is_empty() => format!("{} et {dernier}", debut.join(", ")),
        _ => v.join(""),
    }
}

/// Une ligne `ecran api …` analysée : chaque option de L0a servie pour ce sous-verbe, puis les juges des lots.
pub fn valider(d: &Demande) -> Result<(), String> {
    let quoi = d.quoi.as_deref().unwrap_or("");
    for opt in options_donnees(d) {
        let avec: Vec<&str> = SERVIES.iter().filter(|(o, _)| *o == opt).flat_map(|(_, s)| s.iter().copied()).collect();
        if avec.is_empty() {
            return Err(format!("option non reconnue pour api : {opt}"));
        }
        if !avec.contains(&quoi) {
            return Err(format!("{opt} va avec {}", en_liste(&avec)));
        }
    }
    VALIDEURS.iter().try_for_each(|v| v(d))
}

/// En tête de `navigateur::executer` : un sous-verbe traité ici entièrement. `None` : à faire par le service.
pub fn executer_local(d: &Demande) -> Option<i32> {
    LOCAUX.iter().find_map(|l| l(d))
}

/// Après la réponse du service à une ligne `ecran api` (qu'elle agisse ou non : `appeler`, `arreter`, `garder`…),
/// avant l'impression : chaque crochet tourne, dans l'ordre (à lui de regarder `d.quoi` et l'enveloppe) ; le premier
/// code rendu fait foi (sinon : celui de l'enveloppe). Pas après un refus d'avant l'appel (STOP, réservé) : le service
/// n'a rien répondu.
pub fn apres(d: &Demande, e: &mut Enveloppe, brut: &mut Option<Value>) -> Option<i32> {
    let mut code = None;
    for c in CROCHETS_APRES {
        let r = c(d, e, brut);
        code = code.or(r);
    }
    code
}

/// Un appel complet (`appeler`, `relancer`) SANS rien imprimer : réservation (STOP, cadre), `POST /navigateur`,
/// crochets [`apres`], puis `--rendre`. Rend l'enveloppe, le corps du service (`--json`) et le code de sortie.
#[allow(dead_code)] // appelé par les surveillances (L5), les séries (L4), le MCP (L7) et `proposer` (L8)
pub fn appel_interne(d: Demande) -> (Enveloppe, Option<Value>, i32) {
    crate::navigateur::executer_sans_imprimer(d)
}

/// Le dossier des captures et des appels gardés (la règle de `Dossiers::api` du service) :
/// `~/.local/state/pilote-ecran/api` sur le dossier d'état réel, sinon `<PILOTE_ETAT>/api`.
#[allow(dead_code)] // lu par les lots L5, L6, L7 et L8
pub fn racine() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    racine_pour(identite::etat_est_reel(), &identite::dossier_etat(), &home)
}

#[allow(dead_code)] // appelé par `racine`
fn racine_pour(reel: bool, etat: &Path, home: &str) -> PathBuf {
    if reel {
        PathBuf::from(home).join(".local/state/pilote-ecran/api")
    } else {
        etat.join("api")
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les listes de sites du poste (motifs de `ecran_commun::api::sites` : hôte et sous-domaines, `hôte:port`,
// `https://origine`). Celle des sites de santé de tiers, jamais capturés ni rejoués, est dans le service
// (`service/src/navigateur/api.rs`, `SITES_SANTE_DEFAUT`).

/// Les sites où une seule tentative est permise, jamais d'automatique (surveillance, série, MCP) : les portails
/// professionnels (un compte s'y bloque vite), et les banques (relance à la main seulement : l'antifraude bloque un
/// compte qui s'interroge seul). Et les comptes d'un tiers du foyer, jamais (le service refuse aussi de les capturer,
/// `SITES_DE_TIERS_DEFAUT`) ; la liste tient l'automatique à l'écart de surcroît. Les sites par défaut sont des
/// EXEMPLES (domaines fictifs en `.example`) : `ECRAN_API_SITES_MANUELS` AJOUTE les tiens à la liste, n'en retire
/// aucun ([`sites_manuels`]).
pub const SITES_MANUELS_DEFAUT: &str = "portail-pro.example,industriels.portail-editeurs.example,support.portail-editeurs.example,\
    banque.example,neobanque.example,banque-en-ligne.example,bourse-en-ligne.example,appli-banque.example,banque-epargne.example,allocations.example";

/// Les sites des données personnelles de l'utilisateur et des siens : santé (espace assuré ameli, mutuelle, Mon espace
/// santé), allocations, impôts, banques (mutuelle, allocations et banques : domaines fictifs en `.example`, à régler
/// par la variable). Leurs VALEURS ne vont qu'à un agent local (Charli), jamais à un lecteur en ligne (claude, codex), ni par
/// le MCP ni au terminal ([`sans_valeurs`] ; décision du 03/12/2026 ; critique, point 5 : la santé des ayants droit
/// relève de l'article 9 du RGPD) ; `--vers` (un fichier sur le poste) reste permis. `ECRAN_API_SITES_PERSONNELS`
/// AJOUTE des sites à la liste, n'en retire aucun ([`sites_personnels`]).
pub const SITES_PERSONNELS_DEFAUT: &str = "assure.ameli.fr,ameliconnect.ameli.fr,mutuelle.example,monespacesante.fr,allocations.example,\
    impots.gouv.fr,banque.example,neobanque.example,banque-en-ligne.example,bourse-en-ligne.example,appli-banque.example,banque-epargne.example";

/// Une liste : le défaut TOUJOURS, plus les sites de la variable (finition du 04/12, critique points 1 et 7 : la
/// variable REMPLAÇAIT la liste dans le MCP, les séries et le refus des valeurs ; posée dans l'environnement d'Hermès,
/// ou par un agent, elle retirait les banques, les allocations, les portails, les sites de santé personnelle).
fn sites_selon(variable: Option<String>, defaut: &str) -> Vec<String> {
    let mut v = ecran_commun::api::sites::liste(Some(defaut));
    for m in ecran_commun::api::sites::liste(variable.as_deref()) {
        if !v.contains(&m) {
            v.push(m);
        }
    }
    v
}

/// [`SITES_MANUELS_DEFAUT`], plus `ECRAN_API_SITES_MANUELS` : jamais d'automatique (série, surveillance, MCP).
pub fn sites_manuels() -> Vec<String> {
    sites_selon(std::env::var("ECRAN_API_SITES_MANUELS").ok(), SITES_MANUELS_DEFAUT)
}

/// [`SITES_PERSONNELS_DEFAUT`], plus `ECRAN_API_SITES_PERSONNELS` : leurs valeurs ne vont pas à un agent en ligne.
pub fn sites_personnels() -> Vec<String> {
    sites_selon(std::env::var("ECRAN_API_SITES_PERSONNELS").ok(), SITES_PERSONNELS_DEFAUT)
}

// ---------------------------------------------------------------------------------------------------------------
// Qui lit : les valeurs des sites personnels ne vont pas à un agent en ligne (relecture du lot L9 ; décision du
// 03/12/2026, critique du plan point 5 : `api_relancer` ET `--champ`). Au terminal comme par MCP : `relancer`,
// `appeler` et `voir --valeurs` d'un site personnel sont refusés (par le service, rien ne part) quand la ligne écrirait
// des valeurs sur la sortie d'un tel lecteur ; `--vers DOSSIER` seul (un fichier sur le poste) reste permis.

/// TOUS les clients d'agent au-dessus de ce processus (`identite::clients_depuis`, pas seulement le plus proche),
/// et la session déclarée (`PILOTE_SESSION`). `None` : la chaîne n'a pas pu être remontée jusqu'à l'init du système.
fn ancetres() -> Option<Vec<String>> {
    let mut v = identite::clients_depuis(Path::new("/proc"), std::process::id())?;
    v.extend(identite::session_courante());
    Some(v)
}

/// L'environnement d'un client en ligne (Claude Code, Codex).
fn environnement_en_ligne() -> bool {
    environnement_selon(|k| std::env::var(k).ok(), &std::env::vars().map(|(k, _)| k).collect::<Vec<_>>())
}

fn environnement_selon(var: impl Fn(&str) -> Option<String>, noms: &[String]) -> bool {
    var("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || var("CLAUDE_CODE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
        || noms.iter().any(|k| k.starts_with("CODEX_"))
}

/// Le lecteur est-il un agent EN LIGNE (Claude Code, Codex) ? Son nom (`claude`, `codex`), son environnement, un client
/// en ligne N'IMPORTE OÙ dans la chaîne des ancêtres ou la session déclarée, ou une chaîne qu'on ne remonte pas
/// jusqu'à l'init (le bac à sable d'un agent, à pid isolé). L'utilisateur à son terminal, Charli sous Hermès, une surveillance
/// sous systemd : non.
fn en_ligne_selon(agent: &str, ancetres: Option<&[String]>, environnement_en_ligne: bool) -> bool {
    let client = |s: &String| s.starts_with("claude:") || s.starts_with("codex:");
    let nom = agent.trim().to_lowercase();
    environnement_en_ligne || nom == "claude" || nom == "codex" || ancetres.is_none_or(|a| a.iter().any(client))
}

/// Le lecteur de cette commande est-il un agent en ligne ([`en_ligne_selon`]) ?
fn lecteur_en_ligne() -> bool {
    en_ligne_selon(&identite::agent_courant(), ancetres().as_deref(), environnement_en_ligne())
}

/// Les sites dont les valeurs ne vont pas au lecteur de cette commande, QUELLE QUE SOIT la ligne : les sites
/// personnels si le lecteur est un agent en ligne, sinon rien. Pour ce qui écrit lui-même sur la sortie après
/// l'appel (une série avec `--vers`, `bon voir`) : le service ne juge que la ligne qu'on lui envoie.
pub fn personnels_retenus() -> Vec<String> {
    if lecteur_en_ligne() {
        sites_personnels()
    } else {
        vec![]
    }
}

/// Une adresse (ou une origine) d'un site retenu par [`personnels_retenus`] ?
pub fn retenue(adresses: &[&str], retenus: &[String]) -> bool {
    !retenus.is_empty() && adresses.iter().filter(|a| !a.is_empty()).any(|a| ecran_commun::api::sites::correspond(a, retenus))
}

/// Les sites dont les valeurs ne vont pas au lecteur de cette ligne, envoyés au service (`sans_valeurs`) : les sites
/// personnels quand le lecteur est en ligne et que la ligne écrirait des valeurs sur sa sortie (ou peut dire
/// l'astuce) ; sinon rien. Les autres lignes, l'utilisateur et Charli : rien.
pub fn sans_valeurs(d: &Demande) -> Vec<String> {
    sans_valeurs_selon(d, sites_personnels, lecteur_en_ligne)
}

fn sans_valeurs_selon(d: &Demande, personnels: impl FnOnce() -> Vec<String>, en_ligne: impl FnOnce() -> bool) -> Vec<String> {
    let concernee = match (d.verbe.as_str(), d.quoi.as_deref()) {
        // Une réponse rejouée : seul un fichier (`--vers`, sans `--json` qui porte la réponse entière ni `--comparer`
        // qui montre les écarts) ne passe pas par la sortie.
        ("api", Some("appeler" | "relancer")) => !(d.vers.is_some() && !d.json && !d.comparer),
        ("api", Some("voir")) => d.valeurs,
        // L'astuce après une navigation.
        ("aller" | "onglet", _) | ("navigateur", Some("ouvrir")) => d.url.is_some(),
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

// ---------------------------------------------------------------------------------------------------------------
// Écrire : seulement par `ecran api proposer` (décision du 03/12/2026 ; finition du 04/12, critique point 5).

/// `appeler` ou `relancer` avec `--ecrire`, TAPÉ par un agent (le juge d'`executer` : l'environnement d'un client
/// d'agent, un client au-dessus jusqu'à l'init, une session déclarée — Charli sous Hermès compris) : refusé, rien ne
/// part ; une écriture se PROPOSE et l'utilisateur l'approuve à son terminal. Refusé de même SANS TERMINAL (relecture finale
/// du 04/12, C15 : la file d'approbation, après le bouton du téléphone, lance sa commande sans terminal ni agent
/// au-dessus — le « oui » à l'aveugle faisait partir une écriture déposée telle quelle). L'utilisateur à son terminal :
/// inchangé. La relance d'un bon (`executer`, lancé par l'utilisateur) passe par `appel_interne`, pas par ici. `None` : la
/// ligne passe.
pub fn refus_d_ecriture(d: &Demande) -> Option<Enveloppe> {
    refus_d_ecriture_selon(d, proposer::lanceur, std::io::stdin().is_terminal())
}

fn refus_d_ecriture_selon(d: &Demande, lanceur: impl FnOnce() -> Result<(), String>, terminal: bool) -> Option<Enveloppe> {
    if d.verbe != "api" || !d.ecrire || !matches!(d.quoi.as_deref(), Some("appeler" | "relancer")) {
        return None;
    }
    let pourquoi = match lanceur() {
        Err(m) => Some(m),
        Ok(()) if !terminal => None,
        Ok(()) => return None,
    };
    let etat = Etat::depuis_env();
    let mut args = vec![d.quoi.clone().unwrap_or_default()];
    args.extend(d.nom.as_ref().map(|n| format!("nom={n}")));
    args.push("--ecrire".into());
    args.extend(pourquoi.is_none().then(|| "pas au poste".to_string()));
    pilote::journaliser(&etat, &identite::agent_courant(), "api écriture refusée", &args, 1, "");
    let mut e = Enveloppe::usage(
        "api",
        match pourquoi {
            Some(pourquoi) => format!(
                "--ecrire est refusé à un agent ({pourquoi}) : une écriture part sur le feu vert de l'utilisateur, à son terminal \
                 (décision du 03/12/2026) — rien n'est parti"
            ),
            None => "--ecrire se tape AU POSTE, à un terminal du poste : sans terminal (le bouton Approuver du \
                     téléphone, une minuterie, un script), une écriture ne part pas — rien n'est parti"
                .to_string(),
        },
    );
    e.suite = Some(match (d.quoi.as_deref(), d.nom.as_deref()) {
        (Some("relancer"), Some(n)) => format!("`ecran api proposer {n} --param NOM=VALEUR…` : un bon, que l'utilisateur approuve au poste"),
        _ => "garde l'appel (`ecran api garder NOM ID N`), puis `ecran api proposer NOM --param NOM=VALEUR…` : un bon, que \
              l'utilisateur approuve au poste"
            .into(),
    });
    Some(e)
}

// ---------------------------------------------------------------------------------------------------------------
// `--rendre` (appeler, relancer) : la réservation IMPLICITE prise par cette commande est rendue après l'appel, avec
// l'effet d'`ecran rendre` (le service retire le cadre et ramène l'utilisateur sur son bureau) et une ligne « rendre après
// api » au journal. Une réservation prise avant (`ecran prendre`, une action précédente) n'est jamais rendue, ni
// celle d'un autre agent.

/// Ce que `--rendre` a fait.
#[derive(Debug, PartialEq)]
pub enum Rendu {
    /// La réservation de cette commande est effacée ; le bureau à rendre à l'utilisateur, s'il y en avait un.
    Rendue(Option<u64>),
    /// Gardée, et pourquoi.
    Gardee(&'static str),
    /// Aucune réservation posée par cette commande (refus avant de réserver) : rien à rendre ni à dire.
    Rien,
}

/// La réservation en place est-elle celle que CETTE commande a prise ? Implicite, à cet agent, au pid de ce
/// processus, posée depuis `depuis` (secondes, relevées avant de réserver).
pub fn prise_par_cette_commande(etat: &Etat, agent: &str, depuis: f64) -> bool {
    let Some(v) = etat.lire("pilote").and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return false;
    };
    v["agent"].as_str() == Some(agent)
        && v["implicite"].as_bool() == Some(true)
        && v["pid"].as_u64() == Some(u64::from(std::process::id()))
        && v["ts"].as_f64().is_some_and(|t| t + 0.001 >= depuis)
}

/// `--rendre`, appelé SOUS LE VERROU de la commande après l'appel. `libre_avant` : aucune réservation avant la
/// commande (relevé avant de réserver).
pub fn rendre(etat: &Etat, agent: &str, libre_avant: bool, depuis: f64, d: &Demande) -> Rendu {
    if !libre_avant {
        return Rendu::Gardee("elle existait avant cette commande : `ecran stop` en fin de tâche");
    }
    if !prise_par_cette_commande(etat, agent, depuis) {
        return Rendu::Rien;
    }
    let origine = crate::poste::origine_notee(etat);
    if std::fs::remove_file(etat.chemin("pilote")).is_err() && etat.chemin("pilote").exists() {
        return Rendu::Gardee("`pilote` impossible à effacer : `ecran stop`");
    }
    let mut args = vec![d.quoi.clone().unwrap_or_default()];
    args.extend(d.nom.as_ref().map(|n| format!("nom={n}")));
    pilote::journaliser(etat, agent, "rendre après api", &args, 0, "");
    Rendu::Rendue(origine)
}

/// `--rendre` d'une relance qui a OUVERT un onglet sur le site (aucun n'y était) : l'onglet est refermé avant de rendre
/// l'écran, jamais le dernier de son navigateur (finition du 04/12, critique point 8 : `client.py` relance par `--json
/// --rendre` et l'onglet restait ; le MCP et les surveillances le referment déjà, sans `--rendre`). `appeler` : le
/// service ne passe rien en arguments `verbe, args` et rend son enveloppe et son corps. La preuve, ou `None` : rien à
/// fermer.
pub fn refermer_onglet_ouvert(
    d: &Demande,
    brut: Option<&Value>,
    mut appeler: impl FnMut(&str, &[String]) -> (Enveloppe, Option<Value>),
) -> Option<Preuve> {
    if !d.rendre || d.verbe != "api" || d.quoi.as_deref() != Some("relancer") {
        return None;
    }
    let donnees = brut?.get("donnees")?;
    if donnees["onglet_ouvert"].as_bool() != Some(true) {
        return None;
    }
    let (Some(port), Some(n)) = (donnees["navigateur"].as_u64(), donnees["onglet"].as_u64()) else {
        return Some(Preuve::new("onglet", "ouvert par la relance, laissé (son navigateur n'est pas dit)"));
    };
    let (_, corps) = appeler("onglets", &[]);
    let siens = corps
        .as_ref()
        .and_then(|c| c["donnees"]["onglets"].as_array())
        .map(|a| a.iter().filter(|o| o["port"].as_u64() == Some(port)).count())
        .unwrap_or(0);
    if siens < 2 {
        return Some(Preuve::new("onglet", format!("n° {n} laissé ouvert : c'est le dernier du navigateur {port}")));
    }
    let (e, _) = appeler("onglet", &["fermer".into(), n.to_string(), "--navigateur".into(), port.to_string()]);
    Some(Preuve::new(
        "onglet",
        if e.ok() {
            format!("n° {n}, ouvert par la relance, refermé avant de rendre l'écran")
        } else {
            format!("⚠ n° {n}, ouvert par la relance, non refermé : {}", ecran_commun::api::court(&e.resume, 120))
        },
    ))
}

/// Le dire dans l'enveloppe et dans le corps du service (`--json`), verrou lâché. Le retour de l'utilisateur sur son bureau
/// est attendu comme le fait `ecran rendre` ([`crate::poste::ATTENTE_RETOUR`] : relecture finale du 04/12, C56 — 2,5 s
/// ne suffisaient plus depuis que le service rend aussi le focus, et la preuve disait à tort « L'utilisateur n'a pas été
/// ramené sur son bureau ») ; le bureau et le focus font deux preuves, comme les deux lignes d'`ecran rendre`.
pub fn dire_rendu(etat: &Etat, r: Rendu, e: &mut Enveloppe, brut: &mut Option<Value>) {
    let preuves = match r {
        Rendu::Rien => vec![],
        Rendu::Gardee(pourquoi) => vec![Preuve::new("réservation", format!("gardée ({pourquoi})"))],
        Rendu::Rendue(origine) => {
            let mut p = vec![Preuve::new("réservation", "rendue après l'appel (--rendre), comme `ecran rendre`")];
            if let Some(l) = crate::poste::ligne_retour(etat, origine, crate::poste::ATTENTE_RETOUR) {
                for (quoi, ligne) in ["bureau", "focus"].into_iter().zip(l.lines()) {
                    p.push(Preuve::new(quoi, ligne.trim().trim_start_matches(['↩', '⚠']).trim()));
                }
            }
            p
        }
    };
    for p in preuves {
        let dans_le_corps = brut.as_mut().and_then(|b| b.get_mut("preuves")).and_then(Value::as_array_mut);
        if let (Some(a), Ok(v)) = (dans_le_corps, serde_json::to_value(&p)) {
            a.push(v);
        }
        e.preuves.push(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigateur::analyser as analyser_ligne;
    use serde_json::json;
    use std::time::{Duration, SystemTime};

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    fn bac() -> (tempfile::TempDir, Etat) {
        let t = tempfile::tempdir().expect("temporaire");
        let e = Etat {
            dossier: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&e.dossier).expect("etat");
        std::fs::create_dir_all(&e.reel).expect("reel");
        (t, e)
    }

    fn maintenant() -> f64 {
        pilote::secondes(SystemTime::now())
    }

    /// Les nouvelles options : leur forme (bornes, répétitions, valeur manquante), lue par `navigateur::analyser`.
    #[test]
    fn options_lues_bornes_repetitions_valeur_manquante() {
        let d = Demande {
            verbe: "api".into(),
            quoi: Some("relancer".into()),
            ..Default::default()
        };
        assert_eq!(options_donnees(&d), Vec::<&str>::new());
        // Bornes.
        for (opt, bon, mauvais) in [("--max-pages", "100", "101"), ("--max-pages", "1", "0"), ("--pause", "60", "61"), ("--pause", "1", "0.5")] {
            let e = a(&["api", "relancer", "x", opt, mauvais]).expect_err(mauvais);
            assert!(e.starts_with(opt), "{e}");
            // Bien formée, servie par le lot L4 avec sa série seulement : seule, refusée (rien n'est ignoré).
            let e = a(&["api", "relancer", "x", opt, bon]).expect_err(bon);
            assert!(e.starts_with(opt) && e.contains("avec --"), "{e}");
        }
        assert!(a(&["api", "relancer", "x", "--max-pages", "deux"]).is_err());
        assert!(a(&["api", "relancer", "x", "--pause", "1,5"]).expect_err("sans série").contains("--pause va avec"), "virgule décimale lue");
        assert_eq!(a(&["api", "relancer", "x", "--pour", "p=1..2", "--pause", "1,5"]).expect("lue").pause_s, Some(1.5));
        // Valeur manquante.
        for opt in ["--site", "--champ", "--csv", "--vers", "--pour", "--max-pages", "--pause", "--liste"] {
            let e = a(&["api", "relancer", "x", opt]).expect_err(opt);
            assert!(e.contains(opt) && e.contains("attend"), "{opt} : {e}");
            let e = a(&["api", "relancer", "x", opt, "--json"]).expect_err(opt);
            assert!(e.contains("attend"), "{opt} suivi d'une option : {e}");
        }
        // Répétitions : --site 5 au plus, --champ 10 au plus (`''` permis), les autres une seule fois.
        let mut l = vec!["api", "capturer"];
        for _ in 0..5 {
            l.extend(["--site", "exemple.fr"]);
        }
        assert!(a(&l).is_ok(), "5 sites : bien formés (servis avec `capturer` par le lot L2)");
        l.extend(["--site", "exemple.fr"]);
        assert!(a(&l).expect_err("6").contains("5 au plus"));
        assert!(a(&["api", "capturer", "--site", "a.fr,b.fr,c.fr,d.fr,e.fr,f.fr"]).expect_err("6 en un").contains("5 au plus"));
        assert!(a(&["api", "capturer", "--site", "exemple.fr/chemin"]).expect_err("chemin").contains("n'est pas un site"));
        assert!(a(&["api", "capturer", "--site", " , "]).expect_err("vide").contains("attend"));
        let mut l = vec!["api", "relancer", "x"];
        for _ in 0..10 {
            l.extend(["--champ", "a"]);
        }
        assert_eq!(a(&l).expect("10 champs").champs.len(), 10, "servie par le lot L3");
        assert_eq!(a(&["api", "relancer", "x", "--champ", ""]).expect("vide permis").champs, vec![String::new()]);
        l.extend(["--champ", "a"]);
        assert!(a(&l).expect_err("11").contains("10 au plus"));
        for opt in ["--csv", "--vers", "--pour", "--liste", "--max-pages", "--pause"] {
            let e = a(&["api", "relancer", "x", opt, "5", opt, "5"]).expect_err(opt);
            assert!(e.contains("une seule fois"), "{opt} : {e}");
        }
        // Les drapeaux répétés ne gênent pas ; une option d'api ailleurs reste inconnue.
        assert!(a(&["api", "relancer", "x", "--rendre", "--rendre"]).expect("deux fois").rendre);
        assert!(a(&["aller", "x", "--rendre"]).is_err());
        assert!(a(&["telecharger", "e1", "--vers", "/tmp/a", "--vers", "/tmp/b"]).is_ok(), "telecharger : inchangé");
    }

    /// Une option servie va avec ses sous-verbes seulement ; le corps envoyé au service porte tous les champs.
    #[test]
    fn options_servies_et_corps() {
        let d = a(&["api", "relancer", "stock", "--rendre"]).expect("relancer --rendre");
        assert!(d.rendre);
        assert!(a(&["api", "appeler", "3", "--rendre"]).expect("appeler --rendre").rendre);
        let e = a(&["api", "voir", "--rendre"]).expect_err("voir");
        assert_eq!(e, "--rendre va avec `api appeler` et `api relancer`");
        assert!(a(&["api", "garder", "stock", "3", "--rendre"]).is_err());
        let c = crate::navigateur::corps(&d, "claude", Path::new("/e"));
        for k in ["sites", "champs", "csv", "pour", "toutes_pages", "max_pages", "pause_s", "liste", "comparer", "rendre", "reprendre", "vers"] {
            assert!(c.get(k).is_some(), "{k} manquant : {c}");
        }
        assert_eq!(c["rendre"], json!(true));
        assert_eq!(en_liste(&["a"]), "`api a`");
        assert_eq!(en_liste(&["a", "b", "c"]), "`api a`, `api b` et `api c`");
    }

    /// Un sous-verbe qu'aucun lot ne sert : le message d'usage d'aujourd'hui ; une option inconnue : refusée.
    #[test]
    fn sous_verbe_inconnu_et_option_inconnue() {
        let e = a(&["api", "inexistant", "colis", "--toutes", "1h"]).expect_err("aucun lot ne le sert");
        assert!(e.starts_with("usage : ecran api capturer"), "{e}");
        assert!(a(&["api"]).expect_err("vide").starts_with("usage"));
        assert_eq!(a(&["api", "--inconnue"]).expect_err("en tête"), "option non reconnue pour api : --inconnue");
        assert_eq!(a(&["api", "voir", "--inconnue", "x"]).expect_err("voir"), "option non reconnue pour api : --inconnue");
        assert_eq!(a(&["api", "relancer", "stock", "--inconnue"]).expect_err("relancer"), "option non reconnue pour api : --inconnue");
        assert!(usage_en_plus().starts_with(" | politesse [SITE] [--reprendre] | surveiller NOM"), "lots L1 et L5");
        let mut d = Demande::default();
        assert_eq!(analyser("inexistant", &[], &mut d), None);
        assert_eq!(executer_local(&d), None);
        let mut e = Enveloppe::pour("api");
        assert_eq!(apres(&d, &mut e, &mut None), None);
    }

    #[test]
    fn racine_des_captures() {
        assert_eq!(racine_pour(true, Path::new("/run/user/1/pilote-ecran"), "/m"), PathBuf::from("/m/.local/state/pilote-ecran/api"));
        assert_eq!(racine_pour(false, Path::new("/b/etat"), "/m"), PathBuf::from("/b/etat/api"));
    }

    #[test]
    fn listes_du_poste() {
        let manuels = sites_selon(None, SITES_MANUELS_DEFAUT);
        assert!(ecran_commun::api::sites::correspond("https://portail-pro.example/x", &manuels));
        assert!(ecran_commun::api::sites::correspond("https://www.banque.example/fr/banque/", &manuels), "les banques : à la main");
        assert!(ecran_commun::api::sites::correspond("https://www.allocations.example/", &manuels), "les comptes d'un tiers : à la main");
        let perso = sites_selon(Some("  ".into()), SITES_PERSONNELS_DEFAUT);
        for u in ["https://assure.ameli.fr/", "https://www.allocations.example/wps/", "https://cfspart.impots.gouv.fr/", "https://app.neobanque.example/"] {
            assert!(ecran_commun::api::sites::correspond(u, &perso), "{u}");
        }
        assert!(!ecran_commun::api::sites::correspond("https://espacepro.ameli.fr/", &perso), "l'espace pro : sites de santé (service)");
        // La variable AJOUTE (finition du 04/12) : posée par un agent, ou dans l'environnement d'Hermès, elle ne retire
        // ni une banque à l'automatique, ni les allocations, ni un site personnel au refus des valeurs.
        let plus = sites_selon(Some("Exemple.fr".into()), SITES_MANUELS_DEFAUT);
        assert!(plus.contains(&"exemple.fr".to_string()) && plus.contains(&"banque.example".to_string()) && plus.contains(&"allocations.example".to_string()), "{plus:?}");
        let perso = sites_selon(Some("127.0.0.1:8940".into()), SITES_PERSONNELS_DEFAUT);
        assert!(ecran_commun::api::sites::correspond("https://cfspart.impots.gouv.fr/", &perso), "{perso:?}");
        assert!(ecran_commun::api::sites::correspond("http://127.0.0.1:8940/x", &perso));
        assert_eq!(sites_selon(Some("allocations.example, banque.example".into()), SITES_MANUELS_DEFAUT).len(), sites_selon(None, SITES_MANUELS_DEFAUT).len(), "pas de doublon");
        assert!(retenue(&["", "https://www.allocations.example/x"], &perso));
        assert!(!retenue(&["https://www.allocations.example/x"], &[]), "lecteur local : rien de retenu");
        assert!(!retenue(&["https://exemple.fr/"], &perso));
        for l in [SITES_MANUELS_DEFAUT, SITES_PERSONNELS_DEFAUT] {
            for m in ecran_commun::api::sites::liste(Some(l)) {
                assert!(ecran_commun::api::sites::motif_valide(&m), "{m}");
            }
        }
    }

    /// Relecture du lot L9 : qui est un lecteur en ligne — son nom, son environnement, un client en ligne n'importe où
    /// au-dessus, une chaîne inconnue ; l'utilisateur, Charli sous Hermès, une surveillance sous systemd : non.
    #[test]
    fn lecteur_en_ligne_selon_qui_lance() {
        let rien: &[String] = &[];
        assert!(!en_ligne_selon("inconnu", Some(rien), false), "L'utilisateur à son terminal");
        assert!(!en_ligne_selon("charli", Some(&["hermes:812:99".into()]), false), "Charli sous Hermès");
        assert!(!en_ligne_selon("surveillances", Some(rien), false), "la minuterie");
        assert!(en_ligne_selon("claude", Some(rien), false));
        assert!(en_ligne_selon(" Codex ", Some(rien), false));
        assert!(en_ligne_selon("banc-api", Some(&["claude:4242:17".into()]), false), "PILOTE_AGENT posé sous Claude Code");
        assert!(en_ligne_selon("charli", Some(&["hermes:5:1".into(), "codex:4:1".into()]), false), "Codex au-dessus d'Hermès");
        assert!(en_ligne_selon("inconnu", Some(rien), true), "l'environnement d'un client en ligne");
        assert!(en_ligne_selon("inconnu", None, false), "chaîne inconnue (bac à sable à pid isolé)");
    }

    /// Relecture du lot L9 : la ligne qui écrirait des valeurs sur la sortie d'un lecteur en ligne emporte les sites
    /// personnels ; `--vers` seul, un autre verbe, l'utilisateur ou Charli : rien.
    #[test]
    fn sites_sans_valeurs_selon_la_ligne() {
        let perso = || vec!["allocations.example".to_string()];
        let s = |mots: &[&str], en_ligne: bool| sans_valeurs_selon(&a(mots).expect("ligne"), perso, || en_ligne);
        let maison = std::env::var("HOME").expect("HOME");
        for mots in [
            &["api", "relancer", "x"][..],
            &["api", "relancer", "x", "--champ", "a.b"],
            &["api", "relancer", "x", "--csv", "l.*"],
            &["api", "relancer", "x", "--brut"],
            &["api", "relancer", "x", "--json"],
            &["api", "relancer", "x", "--comparer"],
            &["api", "relancer", "x", "--vers", &maison, "--json"],
            &["api", "appeler", "3"],
            &["api", "relancer", "x", "--pour", "mois=2026-01..2026-03"],
            &["api", "voir", "20261203-214500", "3", "--valeurs"],
            &["aller", "https://www.allocations.example/"],
            &["onglet", "nouveau", "https://www.allocations.example/"],
            &["navigateur", "ouvrir", "https://www.allocations.example/"],
        ] {
            assert_eq!(s(mots, true), vec!["allocations.example"], "{mots:?}");
            assert!(s(mots, false).is_empty(), "L'utilisateur ou Charli : {mots:?}");
        }
        for mots in [
            &["api", "relancer", "x", "--vers", &maison][..],
            &["api", "relancer", "x", "--csv", "l.*", "--vers", &maison],
            &["api", "voir", "20261203-214500", "3"],
            &["api", "garder", "x", "3", "--champ", "a"],
            &["api", "liste"],
            &["navigateur", "ouvrir"],
            &["page"],
        ] {
            assert!(s(mots, true).is_empty(), "{mots:?}");
        }
        let d = a(&["api", "relancer", "x"]).expect("ligne");
        assert!(sans_valeurs_selon(&d, Vec::new, || true).is_empty(), "liste vide : rien");
        assert!(sans_valeurs_selon(&d, perso, || false).is_empty());
    }

    /// Finition du 04/12 (critique, point 5) : `--ecrire` tapé par un agent est refusé, rien ne part ; l'utilisateur à son
    /// terminal, une ligne sans `--ecrire`, un autre sous-verbe : rien à dire.
    #[test]
    fn ecriture_refusee_a_un_agent() {
        let agent = || Err::<(), String>("un client d'agent (claude) est au-dessus de la commande".into());
        let utilisateur = || Ok::<(), String>(());
        let e = refus_d_ecriture_selon(&a(&["api", "relancer", "panier", "--param", "quantite=2", "--ecrire"]).expect("ligne"), agent, true)
            .expect("refusée");
        assert_eq!(e.code_sortie, ecran_commun::Code::Usage);
        assert!(e.resume.contains("rien n'est parti") && e.resume.contains("claude"), "{}", e.resume);
        assert!(e.suite.as_deref().is_some_and(|s| s.contains("ecran api proposer panier")), "{:?}", e.suite);
        assert!(!format!("{e:?}").contains("quantite=2"), "aucune valeur");
        let e = refus_d_ecriture_selon(&a(&["api", "appeler", "3", "--ecrire"]).expect("ligne"), agent, true).expect("refusée");
        assert!(e.suite.as_deref().is_some_and(|s| s.contains("garder")));
        assert!(refus_d_ecriture_selon(&a(&["api", "relancer", "panier", "--ecrire"]).expect("ligne"), utilisateur, true).is_none(), "L'utilisateur");
        assert!(refus_d_ecriture_selon(&a(&["api", "relancer", "stock"]).expect("ligne"), agent, true).is_none(), "sans --ecrire");
        assert!(refus_d_ecriture_selon(&a(&["api", "voir"]).expect("ligne"), agent, true).is_none());
        // Relecture finale du 04/12 (C15) : aucun agent au-dessus, mais PAS de terminal — le service de la file
        // d'approbation après le bouton du téléphone, une minuterie : refusé comme `executer`, sans valeur.
        let e = refus_d_ecriture_selon(&a(&["api", "relancer", "panier", "--ecrire", "--param", "quantite=5"]).expect("ligne"), utilisateur, false)
            .expect("sans terminal : refusée");
        assert_eq!(e.code_sortie, ecran_commun::Code::Usage);
        assert!(e.resume.contains("AU POSTE") && e.resume.contains("rien n'est parti"), "{}", e.resume);
        assert!(e.suite.as_deref().is_some_and(|s| s.contains("ecran api proposer panier")), "{:?}", e.suite);
        assert!(!format!("{e:?}").contains("quantite=5"), "aucune valeur");
        let e = refus_d_ecriture_selon(&a(&["api", "appeler", "3", "--ecrire"]).expect("ligne"), utilisateur, false).expect("refusée");
        assert!(e.resume.contains("AU POSTE"), "{}", e.resume);
        assert!(refus_d_ecriture_selon(&a(&["api", "relancer", "stock"]).expect("ligne"), utilisateur, false).is_none(), "une lecture : sans terminal");
    }

    /// `--rendre` referme l'onglet que la relance a ouvert, jamais le dernier de son navigateur ; sans `--rendre`, ou
    /// sans onglet ouvert : rien.
    #[test]
    fn rendre_referme_l_onglet_ouvert() {
        let d = a(&["api", "relancer", "stock", "--json", "--rendre"]).expect("ligne");
        let brut = json!({"donnees": {"onglet_ouvert": true, "onglet": 7, "navigateur": 9540}});
        let onglets = |n: usize| json!({"donnees": {"onglets": (0..n).map(|i| json!({"port": 9540, "numero": i})).collect::<Vec<_>>()}});
        let mut vus: Vec<String> = vec![];
        let p = refermer_onglet_ouvert(&d, Some(&brut), |v, a| {
            vus.push(format!("{v} {}", a.join(" ")));
            let mut e = Enveloppe::pour(v);
            e.code_sortie = ecran_commun::Code::Succes;
            (e, Some(onglets(2)))
        })
        .expect("preuve");
        assert!(p.detail.contains("refermé"), "{}", p.detail);
        assert_eq!(vus, vec!["onglets ".to_string(), "onglet fermer 7 --navigateur 9540".into()]);
        let p = refermer_onglet_ouvert(&d, Some(&brut), |v, _| (Enveloppe::pour(v), Some(onglets(1)))).expect("preuve");
        assert!(p.detail.contains("dernier du navigateur"), "{}", p.detail);
        let sans = a(&["api", "relancer", "stock", "--json"]).expect("ligne");
        assert!(refermer_onglet_ouvert(&sans, Some(&brut), |_, _| panic!("rien à fermer")).is_none());
        let deja = json!({"donnees": {"onglet_ouvert": false, "onglet": 7, "navigateur": 9540}});
        assert!(refermer_onglet_ouvert(&d, Some(&deja), |_, _| panic!("rien à fermer")).is_none());
    }

    fn reserver_implicite(e: &Etat, agent: &str, pid: u32) {
        e.ecrire("pilote", &json!({"agent": agent, "pid": pid, "ts": maintenant(), "implicite": true}).to_string()).expect("pilote");
        e.ecrire("actif", &maintenant().to_string()).expect("actif");
    }

    /// `--rendre`, dans un dossier d'état jetable : la réservation implicite de cette commande est rendue ; une
    /// réservation explicite (ou d'avant) est gardée ; celle d'un autre n'est jamais touchée.
    #[test]
    fn rendre_seulement_la_reservation_de_cette_commande() {
        let d = a(&["api", "relancer", "stock", "--rendre"]).expect("ligne");
        let moi = std::process::id();

        // Implicite, prise par cette commande : rendue, journalisée.
        let (_t, e) = bac();
        let depuis = maintenant();
        let verrou = pilote::preparer_action(&e, "claude", None).expect("réservation implicite");
        assert!(prise_par_cette_commande(&e, "claude", depuis));
        assert_eq!(rendre(&e, "claude", true, depuis, &d), Rendu::Rendue(None));
        drop(verrou);
        assert!(!e.chemin("pilote").exists(), "rendue");
        let j = std::fs::read_to_string(e.chemin("journal.ndjson")).expect("journal");
        assert!(j.contains("\"rendre après api\"") && j.contains("nom=stock"), "{j}");

        // Explicite (`ecran prendre`) : gardée, même au pid de cette commande.
        let (_t, e) = bac();
        e.ecrire("pilote", &json!({"agent": "claude", "pid": moi, "ts": maintenant()}).to_string()).expect("pilote");
        e.ecrire("actif", &maintenant().to_string()).expect("actif");
        let libre_avant = pilote::pilote_en_cours(&e).is_none();
        assert!(!libre_avant);
        assert!(matches!(rendre(&e, "claude", libre_avant, maintenant(), &d), Rendu::Gardee(_)));
        assert!(!prise_par_cette_commande(&e, "claude", 0.0), "explicite : pas implicite");
        assert!(e.chemin("pilote").exists(), "gardée");

        // Implicite mais d'une action PRÉCÉDENTE (autre pid, ou d'avant la commande) : gardée.
        let (_t, e) = bac();
        reserver_implicite(&e, "claude", moi.wrapping_add(1));
        assert_eq!(rendre(&e, "claude", true, maintenant() - 5.0, &d), Rendu::Rien);
        assert!(e.chemin("pilote").exists());
        let (_t, e) = bac();
        reserver_implicite(&e, "claude", moi);
        assert_eq!(rendre(&e, "claude", true, maintenant() + 5.0, &d), Rendu::Rien, "posée avant le début de la commande");
        assert!(e.chemin("pilote").exists());

        // Celle d'un autre agent : jamais touchée (même implicite, même au pid de ce processus).
        let (_t, e) = bac();
        reserver_implicite(&e, "codex", moi);
        assert_eq!(rendre(&e, "claude", true, maintenant() - 5.0, &d), Rendu::Rien);
        let p: Value = serde_json::from_str(&e.lire("pilote").expect("pilote")).expect("json");
        assert_eq!(p["agent"], "codex");

        // Le dire : dans l'enveloppe et dans le corps du service.
        let (_t, e) = bac();
        let mut env = Enveloppe::pour("api");
        let mut brut = Some(json!({"preuves": []}));
        dire_rendu(&e, Rendu::Rendue(None), &mut env, &mut brut);
        assert!(env.preuves.iter().any(|p| p.detail.contains("rendue")));
        assert_eq!(brut.as_ref().and_then(|b| b["preuves"].as_array()).map(Vec::len), Some(1));
        let mut env = Enveloppe::pour("api");
        dire_rendu(&e, Rendu::Rien, &mut env, &mut None);
        assert!(env.preuves.is_empty());
    }

    /// Relecture finale du 04/12 (C56) : depuis le focus rendu, le service n'efface l'origine de `bureau.json` qu'après
    /// la bascule, 350 ms de pose et le focus relu (1,2 s au plus) : `ecran rendre` attend 4 s, `--rendre` n'en
    /// attendait que 2,5 et disait à tort « L'utilisateur n'a pas été ramené sur son bureau ». Le même délai
    /// (`poste::ATTENTE_RETOUR`) ; le bureau et le focus : deux preuves, comme les deux lignes d'`ecran rendre`.
    #[test]
    fn rendre_attend_le_retour_comme_ecran_rendre() {
        let (_t, e) = bac();
        e.ecrire("bureau.json", &json!({"origine": 0, "pilote": 1}).to_string()).expect("bureau");
        let apres = Etat { dossier: e.dossier.clone(), reel: e.reel.clone() };
        // Le service rend le focus 3 s après la fin de la réservation (bascule, pose, focus relu, poste chargé).
        let service = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(3000));
            let retour = json!({"vers": 0, "focus": {"issue": "rendu", "fenetre": 0x2200003}});
            apres.ecrire("bureau.json", &json!({"origine": null, "retour": retour}).to_string()).expect("retour");
        });
        let mut env = Enveloppe::pour("api");
        dire_rendu(&e, Rendu::Rendue(Some(0)), &mut env, &mut None);
        service.join().expect("fil");
        let dit: Vec<(&str, &str)> = env.preuves.iter().map(|p| (p.quoi.as_str(), p.detail.as_str())).collect();
        assert_eq!(
            dit[1..],
            [("bureau", "L'utilisateur retrouve son bureau (1)"), ("focus", "sa fenêtre d'avant (0x02200003) a le focus")],
            "attendu jusqu'à 4 s, deux preuves"
        );
    }
}
