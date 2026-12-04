//! Le dossier lisible des captures (lot L6 du 03/12/2026), sous Windows — le pendant de `cli/src/api/dossier.rs` :
//! `ecran api dossier [ID]`, et le crochet qui le tient à jour après chaque réponse du service (arreter, garder,
//! oublier, appeler, relancer, voir).
//!
//! Le texte et l'écriture sont dans `ecran_commun::api::dossier` (le même `client.py`, la commande par défaut étant
//! `ecran.exe`) ; ici, la racine des captures (`%LOCALAPPDATA%\pilote-ecran\api`) et les sites à relancer à la main
//! (`ECRAN_API_SITES_MANUELS`, vide par défaut sous Windows).
//!
//! Portable (aucun appel Win32) : compilé et éprouvé aussi sous Linux (`cargo test`).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

use ecran_commun::api::dossier::{self as commun, Ecrits};
use ecran_commun::{forme, Code, Effet, Enveloppe, Livraison, Preuve};
use serde_json::json;

use crate::api_local;
use crate::client::Api;
use crate::trafic::Sortie;

/// Les sites où une seule tentative est permise (jamais de fonction Python pour eux) : `ECRAN_API_SITES_MANUELS`.
fn manuels() -> Vec<String> {
    ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_MANUELS").ok().as_deref())
}

/// `ecran api dossier [ID] [--json]` : `None` = pas ce sous-verbe.
pub(crate) fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    (quoi == "dossier").then(|| lire(reste, a))
}

fn lire(reste: &[String], a: &mut Api) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    if reste.len() > 1 {
        return Err("api dossier [ID] : une seule capture (rien : la plus récente)".into());
    }
    if !a.parametres.is_empty() || a.ecrire || a.valeurs || a.brut || a.remplacer || a.navigateur.is_some() || a.delai_s.is_some()
    {
        return Err("api dossier [ID] [--json] : aucune autre option (rien n'est envoyé au site)".into());
    }
    a.capture = reste.first().cloned();
    Ok(())
}

/// `ecran api dossier [ID]`, entièrement ici (le service n'y est pour rien : rien n'est envoyé au site ni à l'écran).
pub fn executer_local(a: &Api) -> Option<i32> {
    if a.quoi != "dossier" {
        return None;
    }
    let s = refaire(&api_local::racine(), a.capture.as_deref());
    let code = i32::from(s.env.code_sortie.valeur());
    if a.json {
        println!("{}", s.en_json());
    } else if forme::vers_stderr(&s.env) {
        eprintln!("{}", forme::texte(&s.env));
    } else {
        println!("{}", forme::texte(&s.env));
    }
    Some(code)
}

/// Refait le dossier de la capture visée (la plus récente sans motif), l'index et `client.py`.
fn refaire(racine: &Path, motif: Option<&str>) -> Sortie {
    let mut e = Enveloppe::pour("api");
    match commun::refaire(racine, commun::WINDOWS, &manuels(), motif) {
        Ok((m, ecrits)) => {
            let n = ecrits.fichiers.iter().filter(|(_, ecrit)| *ecrit).count();
            e.resume = format!(
                "dossier lisible de la capture « {} » ({}) refait : {n} fichier(s) écrit(s), {} déjà à jour",
                ecran_commun::api::nom_ou_id(&m),
                m.id,
                ecrits.fichiers.len() - n
            );
            e.livraison = Livraison::NonEnvoye;
            e.effet = Effet::Verifie;
            e.code_sortie = Code::Succes;
            e.preuves = vec![Preuve::new("relu", "privés, aucune valeur ni secret dedans")];
            e.lu = Some(
                ecrits
                    .fichiers
                    .iter()
                    .map(|(c, ecrit)| format!("  {} ({})", c.display(), if *ecrit { "écrit" } else { "déjà à jour" }))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            e.suite = Some(format!(
                "lis {} ; les appels gardés en Python : {}",
                ecrits.chemin(commun::LISEZMOI).map(|c| c.display().to_string()).unwrap_or_default(),
                racine.join(commun::CLIENT).display()
            ));
            let donnees = json!({
                "capture": m.id,
                "lisezmoi": ecrits.chemin(commun::LISEZMOI),
                "index": racine.join(commun::LISEZMOI),
                "client": racine.join(commun::CLIENT),
                "ecrits": ecrits.fichiers.iter().filter(|(_, ecrit)| *ecrit).map(|(c, _)| c).collect::<Vec<_>>(),
            });
            Sortie { env: e, donnees: Some(donnees) }
        }
        Err(raison) => {
            e.resume = format!("dossier lisible : {raison}");
            e.code_sortie = Code::Introuvable;
            e.effet = Effet::SansEffetProbable;
            e.suite = Some("`ecran api liste` pour les captures écrites".into());
            Sortie { env: e, donnees: None }
        }
    }
}

/// Le crochet d'après réponse (`api_local::CROCHETS`, à la place du lot L6) : le dossier lisible tenu à jour. Après
/// `arreter`, `garder` et `oublier`, ses chemins sont dits ; un échec d'écriture est dit, sans changer le code.
pub fn apres(a: &Api, s: &mut Sortie) -> Option<i32> {
    apres_dans(&api_local::racine(), a, s)
}

fn apres_dans(racine: &Path, a: &Api, s: &mut Sortie) -> Option<i32> {
    let donnees = s.donnees.as_ref()?;
    let r = commun::apres(racine, commun::WINDOWS, &manuels(), &a.quoi, s.env.ok(), donnees)?;
    let p = match r {
        Ok(ecrits) if matches!(a.quoi.as_str(), "arreter" | "garder" | "oublier") => {
            Preuve::new("dossier", chemins(racine, &ecrits))
        }
        Ok(_) => return None,
        Err(raison) => Preuve::new("dossier", format!("⚠ LISEZMOI.md et client.py non refaits : {raison}")),
    };
    s.env.preuves.push(p);
    None
}

/// « …\ID\LISEZMOI.md · …\client.py ».
fn chemins(racine: &Path, e: &Ecrits) -> String {
    let l = e.chemin(commun::LISEZMOI).map(|c| c.display().to_string()).unwrap_or_default();
    format!("{l} · {}", racine.join(commun::CLIENT).display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::api::{self as api, Echange, Garde, Meta};

    fn api(quoi: &str) -> Api {
        Api { quoi: quoi.into(), ..Default::default() }
    }

    #[test]
    fn la_ligne_dossier() {
        let mut a = api("dossier");
        assert_eq!(analyser("dossier", &["20261203-214500".into()], &mut a), Some(Ok(())));
        assert_eq!(a.capture.as_deref(), Some("20261203-214500"));
        assert_eq!(analyser("surveiller", &[], &mut api("surveiller")), None);
        assert!(analyser("dossier", &["a".into(), "b".into()], &mut api("dossier")).unwrap().is_err());
        assert!(analyser("dossier", &["--toutes".into()], &mut api("dossier")).unwrap().is_err());
        let mut avec = Api { parametres: vec!["q=1".into()], ..api("dossier") };
        assert!(analyser("dossier", &[], &mut avec).unwrap().is_err());
        assert_eq!(executer_local(&api("liste")), None);
    }

    /// Le crochet, dans un dossier d'essai : après `arreter`, le dossier lisible (`ecran.exe` dans client.py) et ses
    /// chemins dits ; sans données du service, rien.
    #[test]
    fn crochet_apres_arreter() {
        let d = std::env::temp_dir().join(format!("ecran-win-dossier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let m = Meta { id: "20261203-214500-boutique".into(), nom: "boutique".into(), ..Default::default() };
        let e = Echange {
            numero: 1,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: "https://www.exemple.fr/api/produits?q=doliprane".into(),
            statut: Some(200),
            mime: "application/json".into(),
            reponse: Some("{\"total\": 1}".into()),
            ..Default::default()
        };
        api::ecrire(&d.join(&m.id), &m, std::slice::from_ref(&e)).unwrap();
        let g = Garde {
            nom: "produits".into(),
            capture: m.id.clone(),
            numero: 1,
            methode: "GET".into(),
            modele: api::adresse_montrable(&e.url, false),
            origine: "https://www.exemple.fr".into(),
            ..Default::default()
        };
        api::ecrire_garde(&d, &g, false).unwrap();
        let mut s = Sortie { env: crate::trafic::lu("api", "arrêtée", None), donnees: Some(json!({"id": m.id})) };
        assert_eq!(apres_dans(&d, &api("arreter"), &mut s), None);
        let p = s.env.preuves.last().expect("preuve");
        assert!(p.quoi == "dossier" && p.detail.contains("LISEZMOI.md") && p.detail.contains("client.py"), "{p:?}");
        let c = std::fs::read_to_string(d.join(commun::CLIENT)).unwrap();
        assert!(c.contains("ECRAN = os.environ.get(\"ECRAN\", \"ecran.exe\")") && c.contains("def produits(q=None, champs=None):"), "{c}");
        assert!(!c.contains("doliprane"));
        assert!(d.join(&m.id).join(commun::LISEZMOI).is_file());
        let mut vide = Sortie { env: crate::trafic::lu("api", "x", None), donnees: None };
        assert_eq!(apres_dans(&d, &api("arreter"), &mut vide), None);
        assert!(vide.env.preuves.is_empty());
        let s = refaire(&d, None);
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        assert!(s.env.lu.as_deref().unwrap_or("").contains("déjà à jour"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// De bout en bout contre un VRAI Chrome (lancé par le banc Linux de la v3 : `tests/banc/scenarios-api-windows.sh`,
    /// avec `bout_en_bout_avec_chrome`) : une capture écrite par le portage, le dossier lisible après `arreter` et
    /// `garder`, puis `client.py` joué par Python sur la réponse RÉELLE d'une relance du portage — rendue par une fausse
    /// `ecran.exe` (le portage ne se lance pas hors Windows), qui vérifie la liste d'arguments reçue. Tout ce qui est
    /// créé ici est retiré à la fin (les autres essais partagent le dossier d'état). Ignoré sinon.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_dossier() {
        use crate::trafic::{self, Contexte, DemandeGarde, DemandeRelance};
        use crate::{devtools, navigateur};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use std::time::Duration;

        fn local() -> String {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            api::iso_utc(t).chars().take(19).collect()
        }
        let dossier = std::path::PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = std::path::PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = || -> Vec<serde_json::Value> {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter(|v| v["route"] == "/api/produits")
                .collect()
        };
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let racine = trafic::racine(&dossier);

        // Une capture : la page recharge la boutique, qui cherche « doliprane ».
        let s = trafic::capturer(&ctx, Some("dossier"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let page = devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.starts_with(&boutique)).expect("onglet");
        let (sess, _e) = devtools::Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu().len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu().len() == avant && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let mut s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let id = s.donnees.as_ref().unwrap()["id"].as_str().unwrap().to_string();

        // Après arreter : le dossier de la capture, l'index, client.py — privés, chemins dits.
        apres_dans(&racine, &api("arreter"), &mut s);
        assert!(s.env.preuves.iter().any(|p| p.quoi == "dossier"), "{:?}", s.env.preuves);
        for f in [racine.join(&id).join(commun::LISEZMOI), racine.join(commun::LISEZMOI), racine.join(commun::CLIENT)] {
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{}", f.display());
        }
        let l = std::fs::read_to_string(racine.join(&id).join(commun::LISEZMOI)).unwrap();
        assert!(l.contains(&format!("# Capture « dossier » ({id})")) && l.contains("/api/produits"), "{l}");

        // Garder la recherche : sa fonction dans client.py, aucune valeur.
        let v = trafic::voir(&ctx, Some(&id), None, false).await;
        let n = v.donnees.as_ref().unwrap()["points"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["methode"] == "GET" && p["modele"] == "/api/produits")
            .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
            .expect("GET /api/produits") as usize;
        let params = vec!["q=doliprane".to_string()];
        let d = DemandeGarde { nom: Some("produits"), capture: Some(&id), numero: Some(n), parametres: &params, remplacer: false, champs: &[] };
        let mut s = trafic::garder(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "garder : {}", s.env.resume);
        apres_dans(&racine, &api("garder"), &mut s);
        let client = std::fs::read_to_string(racine.join(commun::CLIENT)).unwrap();
        assert!(client.contains("def produits(q=None, page=None, champs=None):") && client.contains("\"ecran.exe\""), "{client}");
        for x in ["doliprane", "sess-banc-7f3a9c", "jeton-csrf-banc-42", "urllib", "socket", "requests"] {
            assert!(!client.to_lowercase().contains(x) && !std::fs::read_to_string(racine.join(&id).join(commun::LISEZMOI)).unwrap().to_lowercase().contains(x), "{x}");
        }

        // Une relance réelle du portage, puis client.py sur sa réponse : une fausse `ecran.exe` la rend.
        let p = vec!["q=ibuprofene".to_string()];
        let r = DemandeRelance { nom: Some("produits"), parametres: &p, ecrire: false, navigateur: None, delai: Duration::from_secs(30) };
        let mut s = trafic::relancer(&ctx, &r).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer : {}", s.env.resume);
        assert_eq!(recu().last().unwrap()["q"], "ibuprofene");
        apres_dans(&racine, &api("relancer"), &mut s);
        let essai = dossier.join("essai-dossier");
        std::fs::create_dir_all(&essai).unwrap();
        std::fs::write(essai.join("reponse.json"), s.en_json().to_string()).unwrap();
        let faux = essai.join("ecran.exe");
        std::fs::write(
            &faux,
            "#!/usr/bin/env python3\nimport json, os, sys\n\
             attendu = [\"api\", \"relancer\", \"produits\", \"--json\", \"--rendre\", \"--param\", \"q=ibuprofene\"]\n\
             if sys.argv[1:] != attendu:\n    print(json.dumps({\"resume\": \"arguments : %r\" % sys.argv[1:]}))\n    sys.exit(1)\n\
             print(open(os.path.join(os.path.dirname(__file__), \"reponse.json\"), encoding=\"utf-8\").read())\n",
        )
        .unwrap();
        std::fs::set_permissions(&faux, std::fs::Permissions::from_mode(0o700)).unwrap();
        let o = std::process::Command::new("python3")
            .args(["-I", "-B"])
            .arg(racine.join(commun::CLIENT))
            .args(["produits", "--q", "ibuprofene"])
            .env("ECRAN", &faux)
            .output()
            .expect("python3");
        let sortie = String::from_utf8_lossy(&o.stdout);
        assert_eq!(o.status.code(), Some(0), "{sortie} {}", String::from_utf8_lossy(&o.stderr));
        let v: serde_json::Value = serde_json::from_str(&sortie).expect("JSON");
        assert_eq!(v["total"], 2, "{v}");
        assert!(sortie.contains("Ibuprofène 400 mg"));

        // Ranger : l'appel gardé, la capture, les fichiers du dossier lisible.
        assert_eq!(trafic::oublier(&ctx, Some("produits")).await.env.code_sortie, Code::Succes);
        let _ = std::fs::remove_dir_all(&essai);
        let _ = std::fs::remove_dir_all(racine.join(&id));
        let _ = std::fs::remove_file(racine.join(commun::LISEZMOI));
        let _ = std::fs::remove_file(racine.join(commun::CLIENT));
    }
}
