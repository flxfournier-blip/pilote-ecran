//! `ecran api mcp` côté commande Linux (lot L7, 04/12/2026) : le serveur MCP des appels gardés, sur l'entrée et la
//! sortie standard, lancé par le client de l'agent (Charli : Hermès ; jamais un port).
//!
//! Le protocole, les deux outils (`api_liste`, `api_relancer`) et leurs garde-fous sont dans `ecran_commun::mcp` ;
//! ici, la [`Banque`] du poste et ses règles :
//! - une relance passe par `crate::api::appel_interne` (`relancer NOM --json`) : réservation et cadre au nom de
//!   l'agent le temps de l'appel, STOP, politesse, verdict, journal, crochets (`--champ`) ; l'onglet qu'elle a ouvert
//!   sur le site est refermé (critique du plan, point 8 : un onglet laissé ouvert garde la session vivante toute la
//!   nuit) ; puis la réservation prise par la question est rendue, une fois (comme `--rendre`) ;
//! - AVANT de réserver (rien ne part) : STOP posé ; l'utilisateur à l'écran (l'état que tient la veille dans `etat.json`
//!   n'est pas « calme » — décision du 03/12/2026 : la question est reportée, jamais imposée pendant qu'il travaille ;
//!   sans veille, l'état est inconnu et la question part) ; une capture en cours (elle enregistrerait la relance) ;
//! - les sites à une seule tentative (`super::sites_manuels`, banques comprises) : jamais ; les sites de données
//!   personnelles (`super::sites_personnels` : santé, allocations, impôts, banques) : leurs valeurs ne vont qu'à Charli,
//!   l'agent local — pas à un lecteur en ligne (claude, codex), ni à un `PILOTE_AGENT=charli` posé sous l'un d'eux :
//!   un client en ligne N'IMPORTE OÙ dans la chaîne des ancêtres (Claude Code qui fait parler Charli a Hermès entre
//!   lui et ce serveur, et Hermès ne lui passe pas l'environnement de Claude), ou son environnement ; une chaîne
//!   qu'on ne remonte pas jusqu'à l'init du système (bac à sable à pid isolé, ancêtre disparu) n'est pas locale.
//!
//! La sortie standard ne porte que le protocole : rien d'autre n'y est jamais écrit (`appel_interne` n'imprime rien) ;
//! le reste va sur l'erreur. Au journal : début et fin de session, chaque relance et chaque refus — les noms des
//! paramètres, jamais leurs valeurs.

use std::path::Path;
use std::time::{Duration, SystemTime};

use ecran_commun::api::{self as commun, plage};
use ecran_commun::mcp::{self, Banque, Regles, Relance, Releveur, Vue};
use ecran_commun::{Code, Preuve};
use serde_json::Value;

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

/// `ecran api mcp` : `None` = pas ce sous-verbe.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    (quoi == "mcp").then(|| lire(reste, d))
}

fn lire(reste: &[String], d: &mut Demande) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    let autre = !reste.is_empty()
        || !d.parametres.is_empty()
        || d.ecrire
        || d.valeurs
        || d.brut
        || d.json
        || d.remplacer
        || d.navigateur.is_some()
        || d.delai_s.is_some();
    if autre {
        return Err("api mcp : ni argument ni option — le serveur MCP lit ses requêtes sur l'entrée standard (lancé par le client de l'agent)".into());
    }
    Ok(())
}

/// `ecran api mcp`, entièrement ici : la session MCP, jusqu'à la fin de l'entrée standard.
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || d.quoi.as_deref() != Some("mcp") {
        return None;
    }
    Some(servir())
}

fn servir() -> i32 {
    let agent = identite::agent_courant();
    let regles = Regles {
        manuels: super::sites_manuels(),
        personnels: super::sites_personnels(),
        valeurs_personnelles: lecteur_local(&agent, super::ancetres().as_deref(), super::environnement_en_ligne()),
    };
    let etat = Etat::depuis_env();
    eprintln!(
        "ecran api mcp : serveur MCP sur l'entrée standard (lecteur « {agent} ») — deux outils en lecture : api_liste, api_relancer ; ctrl+d pour finir"
    );
    pilote::journaliser(&etat, &agent, "api mcp", &["début".into()], 0, "");
    let banque = BanqueLinux { agent: agent.clone(), releveur: Releveur::default() };
    let serveur = mcp::Serveur::nouveau(banque, regles);
    let horloge = || pilote::secondes(SystemTime::now());
    let r = mcp::servir(serveur, std::io::stdin().lock(), std::io::stdout().lock(), horloge);
    let (code, fin) = match r {
        Ok(n) => (0, format!("fin, {n} relance(s)")),
        Err(e) => {
            eprintln!("✗ ecran api mcp : {e}");
            (1, "fin sur une erreur d'entrée-sortie".to_string())
        }
    };
    pilote::journaliser(&etat, &agent, "api mcp", &[fin], code, "");
    code
}

// ---------------------------------------------------------------------------------------------------------------
// Qui lit.

/// Le lecteur est-il un agent LOCAL, à qui vont les valeurs des sites personnels ? Charli seulement : son nom
/// (`PILOTE_AGENT` posé par la configuration de son client), et ni un ancêtre — n'importe lequel, jusqu'à l'init —
/// ni l'environnement d'un client en ligne (Claude Code, Codex) : un `PILOTE_AGENT=charli` posé sous l'un d'eux ne
/// suffit pas, Hermès entre les deux non plus. `ancetres` à `None` (chaîne inconnue) : pas local. La règle du lecteur
/// en ligne est celle du terminal (`super::en_ligne_selon`).
fn lecteur_local(agent: &str, ancetres: Option<&[String]>, environnement_en_ligne: bool) -> bool {
    agent.trim().eq_ignore_ascii_case("charli") && !super::en_ligne_selon(agent, ancetres, environnement_en_ligne)
}

// ---------------------------------------------------------------------------------------------------------------
// La banque du poste.

struct BanqueLinux {
    agent: String,
    releveur: Releveur,
}

/// Pourquoi la question attend : l'état de l'écran que tient la veille n'est pas « calme » (« activité », « vidéo »),
/// ou il est INCONNU (pas d'`etat.json`, illisible, pas d'état d'écran) — la règle des surveillances
/// (`surveillance::actif_selon` ; décision du 03/12/2026 : reporté si l'état n'est pas « calme » ; finition du 04/12,
/// critique point 6 : le MCP laissait partir la question sur un état inconnu). `None` : calme, elle part.
fn ecran_actif(dossier: &Path) -> Option<String> {
    let v: Option<Value> = std::fs::read(dossier.join("etat.json")).ok().and_then(|o| serde_json::from_slice(&o).ok());
    super::surveillance::actif_selon(v.as_ref())
}

/// La ligne de la relance : `relancer NOM --json`, jamais `--ecrire`, la réservation rendue par la banque elle-même
/// (une fois, après l'onglet refermé).
fn demande_de_relance(nom: &str, params: &[(String, String)], champs: &[String]) -> Demande {
    Demande {
        verbe: "api".into(),
        quoi: Some("relancer".into()),
        nom: Some(nom.into()),
        parametres: params.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        champs: champs.to_vec(),
        json: true,
        ..Default::default()
    }
}

/// Les captures EN COURS, d'après le service (`api liste`).
fn captures_en_cours() -> Result<Vec<commun::Meta>, plage::Refus> {
    let d = crate::navigateur::analyser("api", &["liste".to_string()]).map_err(|m| (Code::Usage, m, None))?;
    let (env, corps, _) = crate::api::appel_interne(d);
    plage::en_cours_selon(&env, corps.as_ref())
}

/// Le port du navigateur de la capture d'un appel gardé (celui où la relance a le plus de chances d'être partie).
fn port_de(racine: &Path, nom: &str) -> Option<u16> {
    let g = commun::lire_garde(racine, nom).ok()?;
    commun::metas(racine).into_iter().find(|m| m.id == g.capture).map(|m| m.port).filter(|p| *p > 0)
}

/// Referme l'onglet n° `onglet` qu'une relance a ouvert : dans le navigateur de la capture, sinon le navigateur
/// habituel (un numéro d'onglet n'est jamais réattribué : rien d'autre ne peut être fermé).
fn refermer(onglet: u64, port: Option<u16>) -> Preuve {
    let mut dernier = String::new();
    for nav in [port.map(|p| p.to_string()), None] {
        let d = Demande {
            verbe: "onglet".into(),
            quoi: Some("fermer".into()),
            onglet: Some(onglet.to_string()),
            navigateur: nav,
            ..Default::default()
        };
        let (e, _, code) = crate::api::appel_interne(d);
        if code == 0 {
            return Preuve::new("onglet", format!("l'onglet n° {onglet} ouvert pour l'appel est refermé"));
        }
        dernier = commun::court(&e.resume, 160);
        if port.is_none() {
            break;
        }
    }
    Preuve::new("onglet", format!("⚠ l'onglet n° {onglet} ouvert pour l'appel reste ouvert : {dernier}"))
}

impl Banque for BanqueLinux {
    fn gardes(&mut self) -> Vec<Vue> {
        // lot L5 : l'état de la surveillance de chaque appel (`Vue::surveillance`).
        self.releveur.vues(&crate::api::racine())
    }

    fn relancer(&mut self, nom: &str, params: &[(String, String)], champs: &[String]) -> Relance {
        let etat = Etat::depuis_env();
        if let Some((raison, reel)) = etat.stop() {
            let r = pilote::refus_stop(&raison, reel);
            return Relance::refus(r.code, r.message, r.suite.as_deref());
        }
        if let Some(e) = ecran_actif(&etat.dossier) {
            return Relance::refus(
                Code::Introuvable,
                if e.starts_with("écran :") {
                    format!("reporté : l'utilisateur est actif à l'écran ({e}) — la question attend qu'il ait fini, rien n'est parti")
                } else {
                    format!("reporté : {e} — la question attend un écran calme, rien n'est parti")
                },
                Some("réessaie dans quelques minutes ; jamais pendant qu'il travaille"),
            );
        }
        match captures_en_cours() {
            Err((code, m, suite)) => return Relance::refus(code, m, suite.as_deref()),
            Ok(c) if !c.is_empty() => {
                let quelles: Vec<String> = c.iter().map(commun::nom_ou_id).collect();
                return Relance::refus(
                    Code::Introuvable,
                    format!(
                        "reporté : une capture est en cours (« {} ») — elle enregistrerait la relance, rien n'est parti",
                        quelles.join(", ")
                    ),
                    Some("réessaie quand l'utilisateur l'aura arrêtée (`ecran api arreter`)"),
                );
            }
            Ok(_) => {}
        }
        let d = demande_de_relance(nom, params, champs);
        let libre_avant = pilote::pilote_en_cours(&etat).is_none();
        let depuis = pilote::secondes(SystemTime::now());
        let (mut env, mut brut, code) = crate::api::appel_interne(d.clone());
        let donnees = brut.as_ref().and_then(|b| b.get("donnees"));
        if donnees.and_then(|x| x["onglet_ouvert"].as_bool()) == Some(true) {
            if let Some(n) = donnees.and_then(|x| x["onglet"].as_u64()) {
                env.preuves.push(refermer(n, port_de(&crate::api::racine(), nom)));
            }
        }
        // La réservation prise par la question (implicite, à ce processus, depuis `depuis`) est rendue, une fois. Une
        // réservation d'avant (celle d'un autre : code 4 ; ou de l'agent lui-même) n'est ni rendue ni commentée.
        if libre_avant {
            let verrou = pilote::verrouiller(&etat, Duration::from_secs(2)).ok();
            let rendu = verrou.as_ref().map(|_| crate::api::rendre(&etat, &self.agent, true, depuis, &d));
            drop(verrou);
            if let Some(r) = rendu {
                crate::api::dire_rendu(&etat, r, &mut env, &mut brut);
            }
        }
        let donnees = brut.and_then(|mut b| b.get_mut("donnees").map(Value::take));
        Relance { env, donnees, code }
    }

    fn noter(&mut self, quoi: &str, args: &[String]) {
        pilote::journaliser(&Etat::depuis_env(), &self.agent, quoi, args, 0, "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigateur::analyser as analyser_ligne;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    #[test]
    fn ligne_mcp() {
        let d = a(&["api", "mcp"]).expect("api mcp");
        assert_eq!(d.quoi.as_deref(), Some("mcp"));
        assert!(!crate::navigateur::agit(&d), "la session ne réserve rien : chaque relance réserve le temps de l'appel");
        for faux in [
            &["api", "mcp", "x"][..],
            &["api", "mcp", "--json"],
            &["api", "mcp", "--ecrire"],
            &["api", "mcp", "--param", "q=1"],
            &["api", "mcp", "--navigateur", "9540"],
            &["api", "mcp", "--toutes", "1h"],
            &["api", "mcp", "--champ", "a"],
            &["api", "mcp", "--rendre"],
        ] {
            assert!(a(faux).is_err(), "{faux:?}");
        }
        assert!(a(&["api", "mcp", "x"]).unwrap_err().contains("entrée standard"));
    }

    /// La relance part sans `--ecrire` (le corps envoyé au service le dit), en `--json`, la réservation rendue par la
    /// banque ; les paramètres en `NOM=VALEUR`.
    #[test]
    fn relance_jamais_en_ecriture() {
        let d = demande_de_relance("produits", &[("q".into(), "ibuprofene".into()), ("page".into(), "2".into())], &["total".into()]);
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref(), d.ecrire, d.json, d.rendre), (Some("relancer"), Some("produits"), false, true, false));
        assert_eq!(d.parametres, vec!["q=ibuprofene", "page=2"]);
        assert!(crate::navigateur::agit(&d));
        assert_eq!(crate::api::valider(&d), Ok(()), "une ligne que la commande accepte");
        let c = crate::navigateur::corps(&d, "charli", Path::new("/e"));
        assert_eq!((c["ecrire"].as_bool(), c["quoi"].as_str(), c["champs"][0].as_str()), (Some(false), Some("relancer"), Some("total")));
    }

    #[test]
    fn valeurs_personnelles_a_charli_seulement() {
        let rien: &[String] = &[];
        assert!(lecteur_local("charli", Some(rien), false));
        assert!(lecteur_local(" Charli ", Some(&["hermes:812:99".into()]), false), "sous Hermès");
        assert!(!lecteur_local("claude", Some(rien), false));
        assert!(!lecteur_local("codex", Some(rien), false));
        assert!(!lecteur_local("inconnu", Some(rien), false));
        assert!(!lecteur_local("charli", Some(&["claude:4242:17".into()]), false), "PILOTE_AGENT=charli sous Claude Code");
        assert!(!lecteur_local("charli", Some(rien), true), "environnement d'un client en ligne");
        assert!(!lecteur_local("charli", None, false), "chaîne des ancêtres inconnue");
        let var = |nom: &'static str| move |k: &str| (k == nom).then(|| "1".to_string());
        assert!(super::super::environnement_selon(var("CLAUDECODE"), &[]));
        assert!(super::super::environnement_selon(var("CLAUDE_CODE_ENTRYPOINT"), &[]));
        assert!(super::super::environnement_selon(|_| None, &["CODEX_HOME".into()]));
        assert!(!super::super::environnement_selon(|_| None, &["HERMES_HOME".into(), "PILOTE_AGENT".into()]), "Hermès : local");
    }

    /// Relecture du lot L7 (04/12) : Claude Code (ou Codex) lance `charli -q "le virement est arrivé ?"`, qui fait
    /// `exec hermes chat` ; Hermès lance le serveur avec `PILOTE_AGENT=charli` et un environnement filtré (ni
    /// `CLAUDECODE` ni `CODEX_*`). Le client le plus proche est Hermès, mais Claude est au-dessus : pas local. La
    /// chaîne vient ici d'un faux `/proc`, construite par `identite::clients_depuis` comme en production.
    #[test]
    fn charli_lance_par_un_client_en_ligne_n_est_pas_local() {
        let t = tempfile::tempdir().expect("temporaire");
        let proc = t.path();
        let p = |pid, comm, args: &[&str], ppid, debut| identite::faux_processus(proc, pid, comm, args, ppid, debut);
        p(1, "systemd", &["/sbin/init"], 0, 1);
        p(10, "systemd", &["/usr/lib/systemd/systemd", "--user"], 1, 5);
        let hermes = ["/maison/x/hermes-023/.venv/bin/python3", "/maison/x/hermes-023/.venv/bin/hermes", "chat", "-q", "le virement est arrivé ?"];
        let serveur = |pid, parent, debut| {
            p(pid, "ecran-api.sh", &["/bin/bash", "/maison/x/.hermes/mcp-wrappers/ecran-api.sh"], parent, debut);
            p(pid + 1, "ecran", &["ecran", "api", "mcp"], pid, debut + 1);
        };
        let lecteur = |depart| lecteur_local("charli", identite::clients_depuis(proc, depart).as_deref(), false);
        // claude → bash → hermes chat → enveloppe → ecran api mcp
        p(50, "claude", &["/maison/x/.vscode/extensions/claude-code/claude", "--output-format", "stream-json"], 10, 700);
        p(51, "bash", &["/bin/bash", "-c", "charli texte -q 'le virement est arrivé ?'"], 50, 701);
        p(52, "python3", &hermes, 51, 702);
        serveur(53, 52, 703);
        assert_eq!(identite::session_depuis(proc, 54).as_deref(), Some("hermes:52:702"), "le plus proche : Hermès");
        assert!(!lecteur(54), "Claude Code au-dessus d'Hermès : pas local");
        // codex → hermes → ecran
        p(60, "codex", &["codex", "exec", "demande à Charli"], 10, 800);
        p(61, "python3", &hermes, 60, 801);
        serveur(62, 61, 802);
        assert!(!lecteur(63), "Codex au-dessus d'Hermès : pas local");
        // Charli seule (le service Hermès sous systemd) : locale.
        p(70, "python3", &["/maison/x/hermes-023/.venv/bin/python3", "/maison/x/hermes-023/.venv/bin/hermes", "gateway", "run"], 10, 900);
        serveur(71, 70, 901);
        assert!(lecteur(72), "Hermès seul : Charli, locale");
        // Le bac à sable de Claude Code isole les pid : vu du dedans, le pid 1 est bwrap — inconnu, pas local.
        p(1, "bwrap", &["bwrap", "--unshare-pid"], 0, 1);
        assert!(!lecteur(72), "espace de pid isolé : pas local");
    }

    #[test]
    fn ecran_actif_selon_la_veille() {
        let t = tempfile::tempdir().expect("temporaire");
        // Inconnu : reporté, comme les surveillances (finition du 04/12, critique point 6).
        assert!(ecran_actif(t.path()).is_some_and(|r| r.contains("etat.json absent")), "sans veille : reportée");
        let ecrire = |v: &str| std::fs::write(t.path().join("etat.json"), v).expect("etat.json");
        ecrire(r#"{"ecran": {"etat": "calme", "pct": 0.0, "fige_depuis_s": 31}}"#);
        assert_eq!(ecran_actif(t.path()), None);
        ecrire(r#"{"ecran": {"etat": "activité", "pct": 3.2}}"#);
        assert!(ecran_actif(t.path()).is_some_and(|r| r.contains("activité")));
        ecrire(r#"{"ecran": {"etat": "vidéo", "pct": 66.0}}"#);
        assert!(ecran_actif(t.path()).is_some_and(|r| r.contains("vidéo")));
        ecrire(r#"{"ecran": null}"#);
        assert!(ecran_actif(t.path()).is_some_and(|r| r.contains("inconnu")));
        ecrire("{illisible");
        assert!(ecran_actif(t.path()).is_some_and(|r| r.contains("inconnu")));
    }

    #[test]
    fn port_de_la_capture() {
        let t = tempfile::tempdir().expect("temporaire");
        let m = commun::Meta { id: "20261204-090000-essai".into(), port: 9541, ..Default::default() };
        let x = commun::Echange {
            numero: 2,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: "http://127.0.0.1:8123/api/produits?q=a".into(),
            document: "http://127.0.0.1:8123/".into(),
            ..Default::default()
        };
        commun::ecrire(&t.path().join(&m.id), &m, std::slice::from_ref(&x)).expect("capture");
        let g = commun::nouvelle_garde("produits", &m, &x, &[], "claude", "2026-12-04T09:00:00").expect("garde");
        commun::ecrire_garde(t.path(), &g, false).expect("gardé");
        assert_eq!(port_de(t.path(), "produits"), Some(9541));
        assert_eq!(port_de(t.path(), "absent"), None);
    }
}
