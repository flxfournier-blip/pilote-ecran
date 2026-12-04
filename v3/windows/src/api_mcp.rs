//! `ecran.exe api mcp` (lot L7, 04/12/2026) — le pendant de `cli/src/api/mcp.rs` : le serveur MCP des appels gardés,
//! sur l'entrée et la sortie standard, lancé par le client de l'agent (Claude Desktop, par exemple ; jamais un port).
//!
//! Le protocole, les deux outils (`api_liste`, `api_relancer`) et leurs garde-fous sont dans `ecran_commun::mcp` ;
//! ici, la [`Banque`] : chaque relance est un `api_local::appel_interne` (`relancer NOM --json --rendre` : le service
//! tient la réservation, le STOP et la politesse, et rend la réservation que CET appel a prise), précédé d'`api liste`
//! (une capture en cours enregistrerait la relance : la question est reportée).
//!
//! Ce qui diffère de Linux :
//! - les sites à une seule tentative (`ECRAN_API_SITES_MANUELS`) et les sites de données personnelles
//!   (`ECRAN_API_SITES_PERSONNELS`) n'ont pas de liste par défaut ; sur ces derniers, aucun lecteur n'est tenu pour
//!   local (un client de bureau parle à un modèle en ligne) : leurs valeurs ne sortent jamais par MCP ;
//! - « l'utilisateur est à l'écran » se mesure à sa dernière entrée clavier ou souris (pas de veille sous Windows ;
//!   `api_surveillance::utilisateur_actif`) : moins de 2 minutes, la relance est reportée. La question que
//!   l'utilisateur vient de taper dans son client compte : la première relance qui la suit attend (dit dans le
//!   README) ; la réservation, le cadre et le garde-fou souris du service s'appliquent comme à toute action ;
//! - l'onglet qu'une relance ouvre sur le site reste ouvert (pas de fermeture d'onglet côté commande).
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux (`cargo test`, et `bout_en_bout_mcp` au banc).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ecran_commun::api::{self as commun, plage};
use ecran_commun::mcp::{self, Banque, Regles, Relance, Releveur, Vue};
use ecran_commun::{Code, Enveloppe};
use serde_json::Value;

use crate::api_local;
use crate::client::Api;

/// `ecran api mcp` : `None` = pas ce sous-verbe.
pub(crate) fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    (quoi == "mcp").then(|| lire(reste, a))
}

fn lire(reste: &[String], a: &mut Api) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    let autre = !reste.is_empty()
        || *a != Api { quoi: a.quoi.clone(), ..Default::default() };
    if autre {
        return Err("api mcp : ni argument ni option — le serveur MCP lit ses requêtes sur l'entrée standard (lancé par le client de l'agent)".into());
    }
    Ok(())
}

/// `ecran api mcp`, entièrement ici : la session MCP, jusqu'à la fin de l'entrée standard.
pub fn executer_local(a: &Api) -> Option<i32> {
    if a.quoi != "mcp" {
        return None;
    }
    Some(servir())
}

/// Les règles du poste : les listes des variables (vides par défaut), aucun lecteur local.
fn regles() -> Regles {
    let liste = |v: &str| commun::sites::liste(std::env::var(v).ok().as_deref());
    Regles {
        manuels: liste("ECRAN_API_SITES_MANUELS"),
        personnels: liste("ECRAN_API_SITES_PERSONNELS"),
        valeurs_personnelles: false,
    }
}

fn maintenant() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn servir() -> i32 {
    eprintln!(
        "ecran api mcp : serveur MCP sur l'entrée standard (lecteur « {} ») — deux outils en lecture : api_liste, api_relancer",
        crate::client::agent_courant()
    );
    let banque = BanqueWindows::nouvelle(api_local::appel_interne, api_local::racine());
    let serveur = mcp::Serveur::nouveau(banque, regles());
    match mcp::servir(serveur, std::io::stdin().lock(), std::io::stdout().lock(), maintenant) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("✗ ecran api mcp : {e}");
            1
        }
    }
}

/// La ligne d'une relance : `relancer NOM --json --rendre`, jamais `--ecrire`.
fn api_de_relance(nom: &str, params: &[(String, String)], champs: &[String]) -> Api {
    Api {
        quoi: "relancer".into(),
        nom: Some(nom.into()),
        parametres: params.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        champs: champs.to_vec(),
        json: true,
        rendre: true,
        ..Default::default()
    }
}

/// La banque de Windows : un appel au service (`api_local::appel_interne`, ou celui d'un essai) et la racine des
/// captures.
pub(crate) struct BanqueWindows<F> {
    appel: F,
    racine: PathBuf,
    releveur: Releveur,
}

impl<F> BanqueWindows<F> {
    pub(crate) fn nouvelle(appel: F, racine: PathBuf) -> Self {
        BanqueWindows { appel, racine, releveur: Releveur::default() }
    }
}

impl<F: FnMut(Api) -> (Enveloppe, Option<Value>, i32)> Banque for BanqueWindows<F> {
    fn gardes(&mut self) -> Vec<Vue> {
        self.releveur.vues(&self.racine)
    }

    fn relancer(&mut self, nom: &str, params: &[(String, String)], champs: &[String]) -> Relance {
        // L'utilisateur à son poste (sa dernière entrée) : la question attend, comme une surveillance.
        if let Some(r) = crate::api_surveillance::utilisateur_actif() {
            return Relance::refus(
                Code::Introuvable,
                format!("reporté ({r}) : la question attend que l'utilisateur ait fini, rien n'est parti"),
                Some("réessaie dans quelques minutes"),
            );
        }
        let (env, corps, _) = (self.appel)(Api { quoi: "liste".into(), ..Default::default() });
        match plage::en_cours_selon(&env, corps.as_ref()) {
            Err((code, m, suite)) => return Relance::refus(code, m, suite.as_deref()),
            Ok(c) if !c.is_empty() => {
                let quelles: Vec<String> = c.iter().map(commun::nom_ou_id).collect();
                return Relance::refus(
                    Code::Introuvable,
                    format!(
                        "reporté : une capture est en cours (« {} ») — elle enregistrerait la relance, rien n'est parti",
                        quelles.join(", ")
                    ),
                    Some("réessaie quand elle sera arrêtée (`ecran api arreter`)"),
                );
            }
            Ok(_) => {}
        }
        // `--rendre` : le service referme l'onglet ouvert par la relance, puis rend la réservation.
        let (env, corps, code) = (self.appel)(api_de_relance(nom, params, champs));
        let donnees = corps.and_then(|mut c| c.get_mut("donnees").map(Value::take));
        Relance { env, donnees, code }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::{Effet, Livraison};
    use serde_json::json;

    fn api() -> Api {
        Api { quoi: "mcp".into(), ..Default::default() }
    }

    #[test]
    fn ligne_mcp() {
        let mut a = api();
        assert_eq!(analyser("mcp", &[], &mut a), Some(Ok(())));
        assert_eq!(api_local::analyser("mcp", &[], &mut a), Some(Ok(())), "branché dans api_local");
        assert_eq!(api_local::valider(&a), Ok(()), "la ligne passe la validation des lots");
        assert_eq!(analyser("dossier", &[], &mut a), None);
        for (reste, a) in [
            (vec!["x".to_string()], api()),
            (vec!["--toutes".to_string()], api()),
            (vec![], Api { json: true, ..api() }),
            (vec![], Api { ecrire: true, ..api() }),
            (vec![], Api { parametres: vec!["q=1".into()], ..api() }),
            (vec![], Api { champs: vec!["a".into()], ..api() }),
            (vec![], Api { rendre: true, ..api() }),
        ] {
            let mut a = a;
            assert!(matches!(analyser("mcp", &reste, &mut a), Some(Err(_))), "{reste:?} {a:?}");
        }
    }

    fn reponse_liste(en_cours: bool) -> (Enveloppe, Option<Value>, i32) {
        let mut e = Enveloppe::pour("api");
        e.code_sortie = Code::Succes;
        (e, Some(json!({"donnees": {"captures": [{"id": "20261204-090000-autre", "nom": "autre", "en_cours": en_cours}]}})), 0)
    }

    /// La relance : `api liste` d'abord, puis `relancer NOM --json --rendre`, jamais `--ecrire` ; une capture en cours :
    /// reportée, la relance ne part pas.
    #[test]
    fn la_banque_relance_par_le_service() {
        let mut vus: Vec<Api> = vec![];
        {
            let mut b = BanqueWindows::nouvelle(
                |a: Api| {
                    vus.push(a.clone());
                    if a.quoi == "liste" {
                        return reponse_liste(false);
                    }
                    let mut e = Enveloppe::pour("api");
                    e.code_sortie = Code::Succes;
                    e.effet = Effet::Verifie;
                    e.livraison = Livraison::Envoye;
                    (e, Some(json!({"donnees": {"verdict": "conforme", "corps": "{}", "statut": 200}})), 0)
                },
                PathBuf::from("racine-jamais-lue"),
            );
            let r = b.relancer("produits", &[("q".into(), "ibuprofene".into())], &["total".into()]);
            assert_eq!((r.code, r.donnees.as_ref().map(|d| d["verdict"].clone())), (0, Some(json!("conforme"))));
        }
        assert_eq!(vus.len(), 2);
        assert_eq!(vus[0].quoi, "liste");
        let a = &vus[1];
        assert_eq!((a.quoi.as_str(), a.nom.as_deref(), a.ecrire, a.json, a.rendre), ("relancer", Some("produits"), false, true, true));
        assert_eq!((a.parametres.clone(), a.champs.clone()), (vec!["q=ibuprofene".to_string()], vec!["total".to_string()]));
        assert_eq!(api_local::valider(a), Ok(()), "une ligne que la commande accepte");

        let mut relances = 0;
        let mut b = BanqueWindows::nouvelle(
            |a: Api| {
                if a.quoi == "liste" {
                    return reponse_liste(true);
                }
                relances += 1;
                (Enveloppe::pour("api"), None, 1)
            },
            PathBuf::from("racine-jamais-lue"),
        );
        let r = b.relancer("produits", &[], &[]);
        assert!(r.env.resume.contains("une capture est en cours (« autre »)") && r.code == 2, "{}", r.env.resume);
        drop(b);
        assert_eq!(relances, 0, "rien n'est parti");
    }

    #[test]
    fn regles_sans_liste_par_defaut_et_aucun_lecteur_local() {
        let r = regles();
        assert!(!r.valeurs_personnelles);
    }

    /// De bout en bout contre un VRAI Chrome et la boutique du banc (routes de `boutique_mcp.py`) : capture de `/mcp`,
    /// deux appels gardés, puis une session MCP jouée par `mcp::servir` sur des lignes en mémoire, chaque relance par
    /// `trafic::relancer` (les garde-fous du poste sont ceux de l'essai). Lancé par `tests/banc/scenarios-api-windows.sh`
    /// ; ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_mcp() {
        use crate::trafic;
        use ecran_commun::api as commun;
        use std::sync::Arc;
        use std::time::Duration;
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = |route: &str| -> Vec<Value> {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| v["route"] == route)
                .collect()
        };
        fn local() -> String {
            commun::iso_utc(maintenant()).chars().take(19).collect()
        }
        let ctx = trafic::Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let racine = trafic::racine(&dossier);

        // La page /mcp dans le navigateur d'agent, puis une capture de son chargement.
        let nav = crate::navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        crate::devtools::nouvel_onglet(nav.port, &format!("{boutique}/mcp")).await.expect("onglet /mcp");
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/mcp/catalogue").is_empty() && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let s = trafic::capturer(&ctx, Some("mcp"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let page = crate::devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.ends_with("/mcp")).expect("onglet");
        let (sess, _e) = crate::devtools::Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu("/api/mcp/catalogue").len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/mcp/catalogue").len() == avant && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let (m, ech, _) = commun::lire(&racine, Some("mcp")).expect("capture écrite");
        let num = |methode: &str, chemin: &str| {
            ech.iter().rev().find(|x| x.methode == methode && x.url.contains(chemin)).map(|x| x.numero).expect(chemin)
        };
        let p: Vec<String> = vec![];
        for (nom, n) in [("produits-l7", num("GET", "/api/produits")), ("panier-l7", num("POST", "/api/panier"))] {
            let d = trafic::DemandeGarde { nom: Some(nom), capture: Some(&m.id), numero: Some(n), parametres: &p, remplacer: true, champs: &[] };
            let s = trafic::garder(&ctx, &d).await;
            assert_eq!(s.env.code_sortie, Code::Succes, "garder {nom} : {}", s.env.resume);
        }

        // La session : chaque relance par `trafic::relancer`, puis les crochets de la commande (`api_local::apres`).
        let rt = tokio::runtime::Handle::current();
        let ctx = Arc::new(ctx);
        let appel = |a: Api| {
            let ctx = ctx.clone();
            if a.quoi == "liste" {
                let s = rt.block_on(async move { trafic::liste(&ctx).await });
                let corps = s.en_json();
                return (s.env, Some(corps), 0);
            }
            assert!(!a.ecrire && a.quoi == "relancer", "jamais une écriture : {a:?}");
            let (nom, params) = (a.nom.clone(), a.parametres.clone());
            let mut s = rt.block_on(async move {
                let d = trafic::DemandeRelance { nom: nom.as_deref(), parametres: &params, ecrire: false, navigateur: None, delai: Duration::from_secs(20) };
                trafic::relancer(&ctx, &d).await
            });
            let code = api_local::apres(&a, &mut s).unwrap_or_else(|| i32::from(s.env.code_sortie.valeur()));
            let corps = s.en_json();
            (s.env, Some(corps), code)
        };
        let lignes = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "api_liste", "arguments": {}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "api_relancer",
                "arguments": {"nom": "produits-l7", "params": {"q": "ibuprofene-l7"}, "champs": ["total"]}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "api_relancer", "arguments": {"nom": "panier-l7"}}}),
        ];
        let entree: String = lignes.iter().map(|l| format!("{l}\n")).collect();
        let avant_panier = recu("/api/panier").len();
        let mut sortie: Vec<u8> = vec![];
        let banque = BanqueWindows::nouvelle(appel, racine.clone());
        let n = tokio::task::block_in_place(|| {
            mcp::servir(mcp::Serveur::nouveau(banque, regles()), entree.as_bytes(), &mut sortie, maintenant)
        })
        .expect("session");
        let r: Vec<Value> = String::from_utf8(sortie).unwrap().lines().map(|l| serde_json::from_str(l).expect("JSON-RPC")).collect();
        assert_eq!((n, r.len()), (1, 5), "{r:?}");
        assert_eq!(r[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r[1]["result"]["tools"].as_array().map(Vec::len), Some(2));
        let liste = r[2]["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(liste.contains("- produits-l7 : GET") && !liste.contains("panier-l7") && !liste.contains("doliprane"), "{liste}");
        let t = r[3]["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert_eq!(r[3]["result"]["isError"], false, "{t}");
        assert!(t.contains(mcp::BALISE) && t.contains("total : 0"), "{t}");
        let der = recu("/api/produits");
        let der = der.last().expect("reçu");
        assert!(der["q"] == "ibuprofene-l7" && der["cookie"] == true && der["csrf"] == true, "{der}");
        let t = r[4]["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(r[4]["result"]["isError"] == true && t.contains("écriture : pas par MCP"), "{t}");
        assert_eq!(recu("/api/panier").len(), avant_panier, "aucun POST");

        // Rangé : les appels gardés oubliés, l'onglet /mcp fermé, la capture effacée.
        for nom in ["produits-l7", "panier-l7"] {
            let _ = commun::oublier(&racine, nom);
        }
        for c in crate::devtools::cibles(nav.port).await.unwrap().into_iter().filter(|c| c.url.ends_with("/mcp")) {
            let _ = crate::devtools::http(nav.port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await;
        }
        let _ = std::fs::remove_dir_all(racine.join(&m.id));
    }
}
