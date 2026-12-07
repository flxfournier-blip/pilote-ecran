//! La sortie d'un appel rejoué, côté commande Linux (lot L3, 04/12/2026) : `ecran api appeler|relancer … --champ
//! CHEMIN | --csv SPEC | --vers DOSSIER|FICHIER`, et `garder NOM … --champ CHEMIN`. Tout se fait dans la commande, sur
//! la réponse que rend déjà le service (`donnees.corps`) ; la logique est commune à Linux et Windows
//! (`ecran_commun::api::{chemin, fichier}`). Ici : le dossier personnel et les dossiers permis du poste, la date
//! locale, le journal, et l'impression « valeurs seules sur la sortie, compte rendu sur l'erreur ».

use std::io::Write;
use std::path::{Path, PathBuf};

use ecran_commun::api::fichier::{self, Ligne, Lieu};
use ecran_commun::api::plage;
use ecran_commun::{forme, Enveloppe};
use serde_json::Value;

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

/// Les dossiers où `--vers` peut écrire hors du dossier personnel : par défaut, un partage réseau monté (EXEMPLE ; sur
/// un montage CIFS, les droits sont imposés par le montage, 0600 n'y tient pas). `ECRAN_API_DOSSIERS` (liste à `:`)
/// remplace ce défaut.
pub const DOSSIERS_DEFAUT: &str = "/mnt/partage";

/// `ECRAN_API_DOSSIERS`, sinon [`DOSSIERS_DEFAUT`] — la règle de `--vers` pour un appel ET pour une série.
pub(super) fn dossiers_permis() -> Vec<PathBuf> {
    let v = std::env::var_os("ECRAN_API_DOSSIERS").filter(|v| !v.is_empty()).unwrap_or_else(|| DOSSIERS_DEFAUT.into());
    std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect()
}

/// Où l'on peut écrire ; la date seulement si elle sert (un `date` lancé).
fn lieu(avec_date: bool) -> Lieu {
    let date = if avec_date {
        let h = pilote::horodatage_local();
        if h.len() >= 10 && !h.starts_with('@') {
            h[..10].replace('-', "")
        } else {
            ecran_commun::api::iso_utc(pilote::secondes(std::time::SystemTime::now()))[..10].replace('-', "")
        }
    } else {
        String::new()
    };
    Lieu {
        maison: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default(),
        permis: dossiers_permis(),
        date,
    }
}

fn ligne(d: &Demande) -> Ligne<'_> {
    Ligne {
        quoi: d.quoi.as_deref().unwrap_or(""),
        champs: &d.champs,
        csv: d.csv.as_deref(),
        vers: d.vers.as_deref(),
        brut: d.brut,
        json: d.json,
    }
}

/// Ce qui va avec quoi (le sous-verbe : `SERVIES` de `mod.rs`) : `--brut` seul, `--champ` ou `--csv`, des chemins bien
/// formés, une destination qui existe sous le dossier personnel ou un dossier permis — rien ne part sinon.
pub fn valider(d: &Demande) -> Result<(), String> {
    if d.verbe != "api" {
        return Ok(());
    }
    fichier::valider(&ligne(d), &lieu(false))
}

/// Après la réponse du service à `appeler` ou `relancer` : extraire, faire le CSV, écrire le fichier (commun) ; puis
/// le journal (le chemin demandé, ou « api fichier écrit (pdf, 184 Ko) » : jamais une valeur ni un nom de fichier) et
/// l'enveloppe reportée dans le corps du service (`--json`).
pub fn apres(d: &Demande, e: &mut Enveloppe, brut: &mut Option<Value>) -> Option<i32> {
    // Relecture finale du 04/12 (C2) : avec `--vers`, les sites dont les valeurs ne vont pas à ce lecteur (les sites
    // personnels, pour un agent en ligne) — leur fichier ne prend pas le nom que le site annonce.
    let retenus = if d.vers.is_some() { crate::api::personnels_retenus() } else { vec![] };
    apres_avec(d, e, brut, &crate::api::racine(), &retenus, |commande, args, code| {
        pilote::journaliser(&Etat::depuis_env(), &identite::agent_courant(), commande, args, code, "")
    })
}

/// Le site de cette ligne est-il retenu pour son lecteur (`retenus` : les sites personnels, quand le lecteur est en
/// ligne) ? Jugé comme le service juge un refus : l'échange relu sur le disque (son adresse, la page d'où il part,
/// l'origine gardée) et l'adresse de la réponse. Un échange qui ne se relit plus : retenu, dans le doute.
fn site_retenu(d: &Demande, donnees: &Value, racine: &Path, retenus: &[String]) -> bool {
    if retenus.is_empty() {
        return false;
    }
    let relancer = d.quoi.as_deref() == Some("relancer");
    let numero = donnees["numero"].as_u64().map(|n| n as usize);
    match plage::echange_de_la_serie(racine, relancer, d.nom.as_deref(), donnees["capture"].as_str(), numero, &[]) {
        Ok(s) => {
            let origine = format!("{}/", s.origine);
            let reponse = donnees["url"].as_str().unwrap_or("");
            crate::api::retenue(&[&s.echange.url, &s.echange.document, &origine, reponse], retenus)
        }
        Err(_) => true,
    }
}

/// [`apres`], la racine des captures, les sites retenus et le journal en paramètres (un essai garde le journal en
/// mémoire, jamais dans le dossier d'état du poste).
fn apres_avec(
    d: &Demande,
    e: &mut Enveloppe,
    brut: &mut Option<Value>,
    racine: &Path,
    retenus: &[String],
    journal: impl FnOnce(&str, &[String], i32),
) -> Option<i32> {
    if d.verbe != "api" {
        return None;
    }
    let corps = brut.as_mut()?;
    let donnees = corps.get_mut("donnees")?;
    let retenu = d.vers.is_some() && site_retenu(d, donnees, racine, retenus);
    let r = fichier::apres_selon(&ligne(d), e, donnees, || lieu(d.vers.is_some()), retenu)?;
    // `--json` imprime le corps du service : l'enveloppe changée y est reportée (le reste du corps est gardé).
    if let (Some(o), Ok(Value::Object(v))) = (corps.as_object_mut(), serde_json::to_value(&*e)) {
        o.extend(v);
    }
    let code = i32::from(e.code_sortie.valeur());
    if let Some((commande, args)) = &r.journal {
        journal(commande, args, code);
    }
    Some(code)
}

/// En texte, ce qui va SEUL sur la sortie standard (valeurs de `--champ`, CSV sans `--vers`), posé par [`apres`].
pub fn seule(brut: Option<&Value>) -> Option<&str> {
    brut?.get("donnees")?.get("sortie")?.as_str()
}

/// Les valeurs (ou le CSV) seules sur la sortie, le compte rendu sur l'erreur (comme `--brut`) : `x=$(ecran api
/// relancer releve --champ 'paiements.0.montant')` ne prend que la valeur.
pub fn imprimer(e: &Enveloppe, sortie: &str) -> i32 {
    eprintln!("{}", forme::texte(&Enveloppe { lu: None, ..e.clone() }));
    let mut o = std::io::stdout().lock();
    if o.write_all(sortie.as_bytes()).and_then(|_| o.flush()).is_err() {
        return 1;
    }
    i32::from(e.code_sortie.valeur())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigateur::analyser as analyser_ligne;
    use serde_json::json;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    /// Les options servies et leurs refus, à l'analyse (rien ne part).
    #[test]
    fn options_servies_et_refus() {
        assert_eq!(a(&["api", "relancer", "releve", "--champ", "paiements.0.{date,montant}"]).unwrap().champs.len(), 1);
        assert!(a(&["api", "appeler", "3", "--csv", "commandes.*:{date,montant}"]).unwrap().csv.is_some());
        assert_eq!(a(&["api", "garder", "releve", "3", "--champ", "paiements.0.montant"]).unwrap().champs.len(), 1);
        assert_eq!(a(&["api", "relancer", "releve", "--champ", ""]).unwrap().champs, vec![String::new()]);
        let refus = |l: &[&str], attendu: &str| {
            let e = a(l).expect_err(&l.join(" "));
            assert!(e.contains(attendu), "{l:?} : {e}");
        };
        refus(&["api", "garder", "releve", "3", "--csv", "l.*"], "--csv va avec `api appeler` et `api relancer`");
        refus(&["api", "garder", "releve", "3", "--vers", "/tmp"], "--vers va avec");
        refus(&["api", "voir", "--champ", "a"], "--champ va avec `api appeler`, `api relancer`, `api garder` et `api surveiller`");
        refus(&["api", "relancer", "releve", "--champ", "a", "--brut"], "--brut va seul");
        refus(&["api", "relancer", "releve", "--champ", "a", "--csv", "l.*"], "pas les deux");
        refus(&["api", "relancer", "releve", "--champ", "a..b"], "segment vide");
        refus(&["api", "relancer", "releve", "--csv", "commandes"], "LISTE.*");
        refus(&["api", "garder", "releve", "3", "--champ", ""], "ne se garde pas");
        refus(&["api", "relancer", "releve", "--champ", "", "--champ", "a"], "se donne seul");
        refus(&["api", "relancer", "releve", "--vers", "/"], "dossier personnel");
        refus(&["api", "relancer", "releve", "--vers", "/tmp"], "dossier personnel");
    }

    #[test]
    fn dossiers_et_sortie_seule() {
        assert!(dossiers_permis().iter().all(|p| p.is_absolute()));
        let b = json!({"donnees": {"sortie": "2026-11-05 · 512,3\n"}});
        assert_eq!(seule(Some(&b)), Some("2026-11-05 · 512,3\n"));
        assert_eq!(seule(Some(&json!({"donnees": {}}))), None);
        assert_eq!(seule(None), None);
        let l = lieu(true);
        assert_eq!(l.date.len(), 8, "{}", l.date);
        assert!(l.date.chars().all(|c| c.is_ascii_digit()));
    }

    /// Le crochet sur une réponse rendue par le service : l'enveloppe changée est reportée dans le corps (`--json`).
    #[test]
    fn apres_reporte_dans_le_corps() {
        let d = a(&["api", "appeler", "3", "--champ", "x.y", "--json"]).unwrap();
        let mut e = Enveloppe::pour("api");
        e.code_sortie = ecran_commun::Code::Succes;
        e.resume = "n° 3 rejouée".into();
        let mut brut = Some(json!({"resume": "n° 3 rejouée", "ok": true, "code_sortie": 0,
            "donnees": {"corps": "{\"x\":{\"z\":1}}", "type": "application/json", "base64": false}}));
        // Absent : code 2 dans l'enveloppe ET dans le corps imprimé par --json ; rien au journal (rien d'extrait).
        let mut lignes: Vec<(String, Vec<String>, i32)> = vec![];
        let racine = Path::new("/nulle-part");
        let code = apres_avec(&d, &mut e, &mut brut, racine, &[], |c, a, k| lignes.push((c.to_string(), a.to_vec(), k)));
        assert_eq!(code, Some(2));
        assert!(lignes.is_empty());
        let b = brut.unwrap();
        assert_eq!((b["code_sortie"].as_u64(), b["ok"].as_bool()), (Some(2), Some(false)));
        assert!(b["resume"].as_str().unwrap().starts_with("chemin absent de la réponse : x.y — possibles : x.z"), "{b}");
        assert!(b["donnees"].get("corps").is_some(), "le reste du corps est gardé");
        // Trouvé : le journal garde le chemin demandé, jamais la valeur.
        let d = a(&["api", "appeler", "3", "--champ", "x.z"]).unwrap();
        let mut e = Enveloppe::pour("api");
        e.code_sortie = ecran_commun::Code::Succes;
        let mut brut = Some(json!({"donnees": {"corps": "{\"x\":{\"z\":4242}}", "type": "application/json"}}));
        let code = apres_avec(&d, &mut e, &mut brut, racine, &[], |c, a, k| lignes.push((c.to_string(), a.to_vec(), k)));
        assert_eq!(code, Some(0));
        assert_eq!(seule(brut.as_ref()), Some("4242\n"));
        assert_eq!(lignes, vec![("api extrait".to_string(), vec!["x.z".to_string()], 0)]);
        // Sans option : rien.
        let d = a(&["api", "appeler", "3"]).unwrap();
        assert_eq!(apres_avec(&d, &mut Enveloppe::pour("api"), &mut Some(json!({"donnees": {}})), racine, &[], |_, _, _| {}), None);
    }

    /// Relecture finale du 04/12 (C2) : `--vers DOSSIER` sur un site retenu (site personnel, lecteur en ligne) — le
    /// fichier porte le nom de repli, jamais celui que le site annonce ; jugé sur l'appel gardé relu sur le disque (son
    /// origine), pas seulement sur l'adresse de la réponse. Lecteur local ou site ordinaire : le nom annoncé.
    #[test]
    fn vers_dossier_site_retenu_nom_de_repli() {
        use ecran_commun::api as commun;
        let t = tempfile::tempdir().expect("temporaire");
        let racine = t.path().join("api");
        let maison = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        let docs = tempfile::tempdir_in(&maison).expect("un dossier sous le dossier personnel");
        // Une capture écrite et son appel gardé « releve » : un PDF servi par une API d'un autre nom, depuis une page
        // du site personnel.
        let m = commun::Meta { id: "20261204-101500-x".into(), ..Default::default() };
        let x = commun::Echange {
            numero: 4,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: "https://fichiers.exemple.net/telecharger/avis.pdf".into(),
            document: "https://cfspart.impots.gouv.fr/documents".into(),
            statut: Some(200),
            mime: "application/pdf".into(),
            ..Default::default()
        };
        commun::ecrire(&racine.join(&m.id), &m, std::slice::from_ref(&x)).expect("capture");
        let g = commun::nouvelle_garde("releve", &m, &x, &[], "claude", "2026-12-04T10:15:00").expect("garde");
        commun::ecrire_garde(&racine, &g, false).expect("gardé");
        let pdf = "JVBERi0xLjQKJSVFT0YK"; // « %PDF-1.4\n%%EOF\n »
        let reponse = || {
            Some(json!({"donnees": {"capture": m.id, "numero": 4, "appel": "releve", "statut": 200, "type": "application/pdf",
                "base64": true, "tronque": false, "url": "https://fichiers.exemple.net/telecharger/avis.pdf", "corps": pdf,
                "entetes": {"content-disposition": "attachment; filename=\"Releve_DUPONT_FR7600000000000000000000000.pdf\""}}}))
        };
        let ok = || {
            let mut e = Enveloppe::pour("api");
            e.code_sortie = ecran_commun::Code::Succes;
            e
        };
        let d = a(&["api", "relancer", "releve", "--vers", docs.path().to_str().expect("chemin")]).unwrap();
        let noms = || {
            let mut v: Vec<String> =
                std::fs::read_dir(docs.path()).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        // Un agent en ligne : le site personnel est reconnu à la page d'où part l'appel ; le nom de repli.
        let retenus = vec!["impots.gouv.fr".to_string()];
        let (mut e, mut brut) = (ok(), reponse());
        assert_eq!(apres_avec(&d, &mut e, &mut brut, &racine, &retenus, |_, _, _| {}), Some(0));
        assert_eq!(noms().len(), 1, "{:?}", noms());
        assert!(noms()[0].starts_with("releve-") && noms()[0].ends_with(".pdf"), "{:?}", noms());
        // Ce qui s'imprime : l'enveloppe, et le fichier dit dans `donnees` (le corps entier ne sort qu'avec `--json`,
        // que le service refuse sur un site retenu).
        let dit = format!("{e:?} {}", brut.unwrap()["donnees"]["fichier"]);
        assert!(!dit.contains("DUPONT") && !dit.contains("FR76"), "{dit}");
        // L'appel gardé ne se relit plus : retenu, dans le doute.
        assert!(site_retenu(&d, &json!({}), Path::new("/nulle-part"), &retenus));
        // Un site ordinaire pour ce lecteur, ou un lecteur local (aucun site retenu) : le nom annoncé, comme avant.
        for retenus in [vec!["allocations.example".to_string()], vec![]] {
            let (mut e, mut brut) = (ok(), reponse());
            assert_eq!(apres_avec(&d, &mut e, &mut brut, &racine, &retenus, |_, _, _| {}), Some(0));
            assert!(noms().contains(&"Releve_DUPONT_FR7600000000000000000000000.pdf".to_string()), "{:?}", noms());
        }
    }
}
