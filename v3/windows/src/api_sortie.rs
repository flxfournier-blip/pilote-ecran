//! La sortie d'un appel rejoué, côté commande Windows (lot L3) — le pendant de `cli/src/api/sortie.rs` :
//! `ecran api appeler|relancer … --champ CHEMIN | --csv SPEC | --vers DOSSIER|FICHIER`, et `garder NOM … --champ`.
//! Tout se fait dans la commande, sur la réponse que rend déjà le service (`donnees.corps`) ; la logique est commune
//! (`ecran_commun::api::{chemin, fichier}`). Ici : le dossier personnel (`%USERPROFILE%`) et les dossiers permis
//! (`ECRAN_API_DOSSIERS`, liste à `;`, vide par défaut), la date locale, le journal, l'impression.
//!
//! Portable : compilé et éprouvé aussi sous Linux (`cargo test`), où le dossier personnel est `$HOME`.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io::Write;
use std::path::PathBuf;

use ecran_commun::api::fichier::{self, Ligne, Lieu};
use ecran_commun::{forme, Enveloppe};
use serde_json::{json, Value};

use crate::client::Api;
use crate::etat;
use crate::trafic::Sortie;

/// Le dossier personnel : `%USERPROFILE%` sous Windows (`$HOME` ailleurs, pour les essais).
fn maison() -> PathBuf {
    let v = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(v).map(PathBuf::from).unwrap_or_default()
}

/// `ECRAN_API_DOSSIERS` : d'autres dossiers où `--vers` peut écrire (aucun par défaut), liste à `;` — pour un appel
/// ET pour une série.
pub(crate) fn dossiers_permis() -> Vec<PathBuf> {
    std::env::var_os("ECRAN_API_DOSSIERS")
        .map(|v| std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect())
        .unwrap_or_default()
}

/// `AAAA-MM-JJTHH:MM:SS`, heure locale (UTC hors Windows : les essais seulement).
pub(crate) fn horodatage() -> String {
    #[cfg(windows)]
    {
        // SAFETY : `GetLocalTime` n'a aucun argument et rend une structure par valeur.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        let s =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        ecran_commun::api::iso_utc(s).chars().take(19).collect()
    }
}

fn lieu(avec_date: bool) -> Lieu {
    Lieu {
        maison: maison(),
        permis: dossiers_permis(),
        date: if avec_date { horodatage()[..10].replace('-', "") } else { String::new() },
    }
}

fn ligne(a: &Api) -> Ligne<'_> {
    Ligne {
        quoi: &a.quoi,
        champs: &a.champs,
        csv: a.csv.as_deref(),
        vers: a.vers.as_deref(),
        brut: a.brut,
        json: a.json,
    }
}

/// Ce qui va avec quoi : `--champ` avec appeler, relancer et garder ; `--csv` et `--vers` avec appeler et relancer ;
/// puis la règle commune (`--brut` seul, `--champ` ou `--csv`, chemins bien formés, destination permise) — rien ne
/// part sinon. Aucun message ne répète une valeur ni un chemin de fichier.
pub fn valider(a: &Api) -> Result<(), String> {
    let q = a.quoi.as_str();
    if !a.champs.is_empty() && !matches!(q, "appeler" | "relancer" | "garder" | "surveiller") {
        return Err("--champ va avec `api appeler`, `api relancer`, `api garder` et `api surveiller`".into());
    }
    for (o, donnee) in [("--csv", a.csv.is_some()), ("--vers", a.vers.is_some())] {
        if donnee && !matches!(q, "appeler" | "relancer") {
            return Err(format!("{o} va avec `api appeler` et `api relancer`"));
        }
    }
    fichier::valider(&ligne(a), &lieu(false))
}

/// Le crochet `apres` (`api_local::CROCHETS`) : extraire, faire le CSV, écrire le fichier (commun), puis le journal.
pub fn apres(a: &Api, s: &mut Sortie) -> Option<i32> {
    apres_dans(a, s, lieu, journaliser)
}

/// [`apres`], le lieu et le journal en paramètres (les essais visent un dossier jetable).
fn apres_dans(a: &Api, s: &mut Sortie, lieu: fn(bool) -> Lieu, journal: fn(&str, &[String], i32)) -> Option<i32> {
    let donnees = s.donnees.as_mut()?;
    let avec_date = a.vers.is_some();
    let r = fichier::apres(&ligne(a), &mut s.env, donnees, || lieu(avec_date))?;
    let code = i32::from(s.env.code_sortie.valeur());
    if let Some((commande, args)) = &r.journal {
        journal(commande, args, code);
    }
    Some(code)
}

/// Une ligne au journal du poste (`journal.jsonl` du dossier d'état, celui que tient le service) : la commande et ses
/// arguments — le chemin demandé, ou « api fichier écrit (pdf, 184 Ko) » : jamais une valeur ni un nom de fichier.
fn journaliser(commande: &str, args: &[String], code: i32) {
    let ligne = json!({"ts": horodatage(), "agent": crate::client::agent_courant(), "commande": commande, "args": args,
        "sortie": code.to_string(), "fenetre": "", "par": "commande"});
    let chemin = etat::dossier().join("journal.jsonl");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(chemin) {
        let _ = writeln!(f, "{ligne}");
    }
}

/// En texte, ce qui va SEUL sur la sortie standard (valeurs de `--champ`, CSV sans `--vers`), posé par [`apres`].
pub fn sortie_seule(corps: &Value) -> Option<&str> {
    corps.get("donnees")?.get("sortie")?.as_str()
}

/// Les valeurs (ou le CSV) seules sur la sortie, le compte rendu sur l'erreur (comme `--brut`).
pub fn imprimer(e: &Enveloppe, sortie: &str, code: i32) -> i32 {
    eprintln!("{}", forme::texte(&Enveloppe { lu: None, ..e.clone() }));
    let mut o = std::io::stdout().lock();
    if o.write_all(sortie.as_bytes()).and_then(|_| o.flush()).is_err() {
        return 1;
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::Code;

    fn api(quoi: &str) -> Api {
        Api { quoi: quoi.into(), ..Default::default() }
    }

    /// Un dossier qui existe, sûrement hors du dossier personnel : `%SystemRoot%` sous Windows (pas `%TEMP%`, propre à
    /// l'utilisateur et SOUS `%USERPROFILE%` : permis, à bon droit), `/usr` ailleurs (`$TMPDIR` peut être sous `$HOME`).
    fn hors_maison() -> String {
        if cfg!(windows) {
            std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
        } else {
            "/usr".into()
        }
    }

    #[test]
    fn ce_qui_va_avec_quoi() {
        let champ = vec!["commandes.0.{date,montant}".to_string()];
        for q in ["appeler", "relancer", "garder"] {
            assert_eq!(valider(&Api { champs: champ.clone(), ..api(q) }), Ok(()), "{q}");
        }
        assert!(valider(&Api { champs: champ.clone(), ..api("voir") }).unwrap_err().contains("--champ va avec"));
        let e = valider(&Api { csv: Some("l.*".into()), ..api("garder") }).unwrap_err();
        assert_eq!(e, "--csv va avec `api appeler` et `api relancer`");
        let e = valider(&Api { vers: Some("versements-secret.csv".into()), ..api("liste") }).unwrap_err();
        assert!(e.starts_with("--vers va avec") && !e.contains("secret"), "{e}");
        assert!(valider(&Api { champs: champ.clone(), brut: true, ..api("relancer") }).unwrap_err().contains("--brut va seul"));
        assert!(valider(&Api { champs: champ.clone(), csv: Some("l.*".into()), ..api("relancer") }).is_err());
        assert!(valider(&Api { champs: vec!["a..b".into()], ..api("relancer") }).is_err());
        assert!(valider(&Api { champs: vec![String::new()], ..api("garder") }).is_err());
        assert_eq!(valider(&Api { champs: vec![String::new()], ..api("relancer") }), Ok(()));
        let e = valider(&Api { vers: Some(hors_maison()), ..api("relancer") }).unwrap_err();
        assert!(e.contains("dossier personnel") && !e.contains(&hors_maison()), "{e}");
        assert_eq!(e.contains("dossier temporaire"), cfg!(not(windows)), "{e}");
    }

    fn sans_journal(_: &str, _: &[String], _: i32) {}

    /// Le crochet sur une réponse rendue par le service : l'extrait seul sur la sortie, les valeurs brutes en JSON.
    #[test]
    fn crochet_champs_et_sortie_seule() {
        let mut env = crate::trafic::lu("api", "n° 3 rejouée", None);
        env.code_sortie = Code::Succes;
        let donnees = json!({"capture": "20261204-x", "numero": 3, "type": "application/json", "base64": false,
            "corps": "{\"paiements\":[{\"date\":\"2026-11-05\",\"montant\":512.3}]}", "champs": ["paiements.0.{date,montant}"]});
        let mut s = Sortie { env: env.clone(), donnees: Some(donnees.clone()) };
        // `relancer` sans --champ : les champs gardés.
        assert_eq!(apres_dans(&api("relancer"), &mut s, lieu, sans_journal), Some(0));
        assert_eq!(sortie_seule(&s.en_json()), Some("2026-11-05 · 512,3\n"));
        // `--json` : les valeurs brutes, rien de seul sur la sortie.
        let mut s = Sortie { env: env.clone(), donnees: Some(donnees.clone()) };
        assert_eq!(apres_dans(&Api { json: true, ..api("relancer") }, &mut s, lieu, sans_journal), Some(0));
        let v = s.en_json();
        assert_eq!(v["donnees"]["extraits"][0]["valeurs"], json!([{"date": "2026-11-05", "montant": 512.3}]));
        assert_eq!(sortie_seule(&v), None);
        // Un chemin absent : code 2, les possibles.
        let mut s = Sortie { env, donnees: Some(donnees) };
        assert_eq!(apres_dans(&Api { champs: vec!["paiements.0.prix".into()], ..api("appeler") }, &mut s, lieu, sans_journal), Some(2));
        assert!(s.env.resume.contains("possibles : paiements.0.date, paiements.0.montant"), "{}", s.env.resume);
        // Rien à faire : la réponse passe telle quelle ; sans corps du service, rien non plus.
        let mut s = Sortie { env: crate::trafic::lu("api", "x", None), donnees: Some(json!({})) };
        assert_eq!(apres_dans(&api("appeler"), &mut s, lieu, sans_journal), None);
        let mut s = Sortie { env: crate::trafic::lu("api", "x", None), donnees: None };
        assert_eq!(apres_dans(&Api { champs: vec!["a".into()], ..api("appeler") }, &mut s, lieu, sans_journal), None);
    }

    /// De bout en bout contre un VRAI Chrome (hors Windows aussi), avec le banc Linux de la v3
    /// (`tests/banc/scenarios-api-windows.sh`, boutique à modules : `boutique_extraire.py`) : capture de la page
    /// `/extraire`, `garder facture`, `relancer facture` + `--vers` (PDF, signature vérifiée), la 2e fois « identique »,
    /// contenu changé « (2) », la page HTML annoncée PDF refusée, un XLSX au type officiel écrit tel quel ;
    /// `garder commandes --champ`, puis l'extrait. Le
    /// dossier personnel est celui du dossier d'essai. Ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_sortie_l3() {
        use crate::trafic::{self, Contexte, DemandeGarde, DemandeRelance};
        use std::sync::Arc;
        use std::time::Duration;

        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let ctx = Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local: horodatage, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let maison = dossier.join("maison");
        let docs = maison.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        let lieu_essai = Lieu { maison: maison.clone(), permis: vec![], date: "20261204".into() };

        // La capture : l'onglet de l'agent va sur /extraire, qui demande commandes, facture, relevé et facture expirée.
        let s = trafic::capturer(&ctx, Some("extraire"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let nav = crate::navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        let page = crate::devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.starts_with(&boutique)).expect("onglet");
        let (sess, _e) = crate::devtools::Session::ouvrir(&page.ws).await.unwrap();
        sess.appeler("Page.navigate", json!({"url": format!("{boutique}/extraire")}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let r = sess
                .appeler("Runtime.evaluate", json!({"expression": "document.getElementById('etat') && document.getElementById('etat').textContent", "returnByValue": true}), Duration::from_secs(2))
                .await;
            if r.ok().and_then(|v| v["result"]["value"].as_str().map(String::from)).as_deref() == Some("prêt") || std::time::Instant::now() > fin {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        // L'onglet revient sur la boutique (l'essai `bout_en_bout_avec_chrome`, joué ensuite, la recharge).
        sess.appeler("Page.navigate", json!({"url": format!("{boutique}/")}), Duration::from_secs(5)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let v = trafic::voir(&ctx, Some("extraire"), None, false).await;
        let points = v.donnees.as_ref().unwrap()["points"].as_array().unwrap().clone();
        let num = |modele: &str| {
            points
                .iter()
                .find(|p| p["methode"] == "GET" && p["modele"] == modele)
                .and_then(|p| p["numeros"].as_array().and_then(|a| a.last()).and_then(|n| n.as_u64()))
                .unwrap_or_else(|| panic!("{modele} absent de la capture : {points:?}")) as usize
        };
        let (n_c, n_f, n_e) = (num("/api/commandes"), num("/api/facture/7.pdf"), num("/api/facture/expiree.pdf"));
        let n_x = num("/api/releve.xlsx");
        const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

        let garder = |nom: &'static str, n: usize, champs: Vec<String>| {
            let ctx = &ctx;
            async move {
                let d = DemandeGarde { nom: Some(nom), capture: Some("extraire"), numero: Some(n), parametres: &[], remplacer: true, champs: &champs };
                trafic::garder(ctx, &d).await
            }
        };
        let relancer = |nom: &'static str| {
            let ctx = &ctx;
            async move {
                let d = DemandeRelance { nom: Some(nom), parametres: &[], ecrire: false, navigateur: None, delai: Duration::from_secs(20) };
                trafic::relancer(ctx, &d).await
            }
        };
        let crochet = |a: &Api, s: &mut Sortie| fichier::apres(&ligne(a), &mut s.env, s.donnees.as_mut().unwrap(), || lieu_essai.clone());
        let vers = Api { vers: Some(docs.to_string_lossy().into_owned()), ..api("relancer") };
        assert_eq!(fichier::valider(&ligne(&vers), &lieu_essai), Ok(()));

        // La facture : PDF, signature vérifiée, nom accentué ; la 2e fois identique ; contenu changé : « (2) ».
        assert_eq!(garder("facture", n_f, vec![]).await.env.code_sortie, Code::Succes);
        let mut s = relancer("facture").await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer facture : {}", s.env.resume);
        crochet(&vers, &mut s).unwrap();
        let f7 = docs.join("facture n°7.pdf");
        assert_eq!(s.env.code_sortie, Code::Succes, "{} {:?}", s.env.resume, s.env.suite);
        assert!(s.env.resume.starts_with("PDF de ") && s.env.resume.ends_with("écrit (signature %PDF vérifiée)"), "{}", s.env.resume);
        assert!(std::fs::read(&f7).unwrap().starts_with(b"%PDF-1.4"));
        assert_eq!(s.env.lu.as_deref(), Some(f7.to_str().unwrap()));
        let mut s = relancer("facture").await;
        crochet(&vers, &mut s).unwrap();
        assert!(s.env.resume.contains("identique au fichier déjà là : rien écrit"), "{}", s.env.resume);
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        crate::devtools::http(port_boutique, "GET", "/test/extraire/changer", Duration::from_secs(3)).await.expect("changer");
        let mut s = relancer("facture").await;
        crochet(&vers, &mut s).unwrap();
        assert!(docs.join("facture n°7 (2).pdf").is_file(), "{}", s.env.resume);
        // La page HTML annoncée PDF : code 2, rien n'est écrit.
        assert_eq!(garder("expiree", n_e, vec![]).await.env.code_sortie, Code::Succes);
        let avant = std::fs::read_dir(&docs).unwrap().count();
        let mut s = relancer("expiree").await;
        crochet(&vers, &mut s).unwrap();
        assert_eq!(s.env.code_sortie, Code::Introuvable, "{}", s.env.resume);
        assert!(s.env.resume.starts_with("page HTML au lieu du fichier attendu"), "{}", s.env.resume);
        assert_eq!(std::fs::read_dir(&docs).unwrap().count(), avant);

        // Un classeur XLSX au type officiel (`…openxmlformats…` : « xml » n'y dit pas du texte) : rejoué en base64,
        // écrit tel quel — un zip entier (fin de répertoire central en place), signature PK vérifiée, nom du site.
        assert_eq!(garder("releve", n_x, vec![]).await.env.code_sortie, Code::Succes);
        let mut s = relancer("releve").await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer releve : {}", s.env.resume);
        let d = s.donnees.as_ref().unwrap();
        assert_eq!((d["base64"].as_bool(), d["type"].as_str()), (Some(true), Some(XLSX)), "{d}");
        crochet(&vers, &mut s).unwrap();
        assert!(s.env.resume.starts_with("XLSX de ") && s.env.resume.ends_with("écrit (signature PK vérifiée)"), "{}", s.env.resume);
        let x = std::fs::read(docs.join("relevé novembre.xlsx")).unwrap();
        assert!(x.starts_with(b"PK\x03\x04") && x.len() > 22 && x[x.len() - 22..].starts_with(b"PK\x05\x06"), "zip abîmé");
        assert!(std::str::from_utf8(&x).is_err() && x.windows(15).any(|w| w == b"xl/workbook.xml"));

        // garder … --champ, puis relancer sans option : l'extrait.
        let g = garder("commandes", n_c, vec!["commandes.0.{date,montant}".into()]).await;
        assert_eq!(g.env.code_sortie, Code::Succes, "{}", g.env.resume);
        let mut s = relancer("commandes").await;
        assert_eq!(s.donnees.as_ref().unwrap()["champs"], json!(["commandes.0.{date,montant}"]));
        crochet(&api("relancer"), &mut s).unwrap();
        assert_eq!(sortie_seule(&s.en_json()), Some("2026-11-05 · 12,5\n"));
        for nom in ["facture", "expiree", "releve", "commandes"] {
            trafic::oublier(&ctx, Some(nom)).await;
        }
        std::fs::remove_dir_all(&maison).unwrap();
    }
}
