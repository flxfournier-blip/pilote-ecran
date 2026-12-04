//! `ecran api appeler|relancer … --pour PARAM=PLAGE | --toutes-pages` sous Windows : une série d'appels, jouée par la
//! COMMANDE comme sous Linux. Un `api_local::appel_interne` par valeur (le service tient réservation, STOP, politesse
//! et verdict à chaque appel), une pause entre deux (2 s par défaut, 1 s au moins, en plus de la politesse), arrêt au
//! premier appel non conforme : rien n'est rejoué tout seul. Les options, l'échange, le parcours et les sorties sont
//! dans `ecran_commun::api::plage` ; ici, la boucle et l'impression. Ce qui part est ce qui a été jugé
//! (`plage::Jugement`) : `appeler`, la capture écrite jugée, nommée par son identifiant à chaque pas (une capture en
//! cours que la ligne désigne est refusée : le service la prendrait d'abord) ; `relancer`, l'appel gardé relu avant et
//! après chaque appel.
//!
//! Ce qui diffère de Linux, parce que la réservation et le STOP vivent dans le service : ils sont relus à chaque
//! appel (pas pendant la pause) ; `--rendre` part avec chaque appel (le service ne rend que la réservation que CET
//! appel a prise) ; le journal est celui du service (une ligne par appel, les noms des paramètres seulement).
//! `ECRAN_API_SITES_MANUELS` (les sites à une seule tentative : jamais en série) n'a pas de liste par défaut.
//!
//! Portable (aucun appel Win32) : éprouvé aussi sous Linux (`cargo test`, et `bout_en_bout_plages` au banc).
#![cfg_attr(not(windows), allow(dead_code))]

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use ecran_commun::api::plage;
use ecran_commun::{forme, Enveloppe};
use serde_json::Value;

use crate::api_local;
use crate::client::Api;

/// Un appel au service : la ligne d'un pas (et, avant la série d'`appeler`, `api liste` : les captures en cours) →
/// (l'enveloppe, le corps du service, le code de sortie).
pub(crate) type Appel<'a> = &'a mut dyn FnMut(Api) -> (Enveloppe, Option<Value>, i32);

fn en_serie(a: &Api) -> bool {
    a.pour.is_some() || a.toutes_pages
}

/// Ce qui va avec quoi, à l'analyse (rien n'est parti) — les mêmes règles que sous Linux.
pub fn valider(a: &Api) -> Result<(), String> {
    if en_serie(a) && !matches!(a.quoi.as_str(), "appeler" | "relancer") {
        let o = if a.pour.is_some() { "--pour" } else { "--toutes-pages" };
        return Err(format!("{o} va avec `api appeler` et `api relancer`"));
    }
    plage::juger_options(&plage::OptionsSerie {
        pour: a.pour.as_deref(),
        toutes_pages: a.toutes_pages,
        max_pages: a.max_pages.is_some(),
        liste: a.liste.is_some(),
        pause: a.pause_s.is_some(),
        ecrire: a.ecrire,
        brut: a.brut,
        csv: a.csv.is_some(),
        json: a.json,
        vers: a.vers.is_some(),
        parametres: &a.parametres,
    })
}

/// Une série se joue ici entièrement (`None` : pas une série).
pub fn executer_local(a: &Api) -> Option<i32> {
    if !en_serie(a) || !matches!(a.quoi.as_str(), "appeler" | "relancer") {
        return None;
    }
    let mut appel = |p: Api| api_local::appel_interne(p);
    let racine = api_local::racine();
    let (bilan, env) = match derouler(a, &racine, &mut appel, &|d| std::thread::sleep(d)) {
        Ok(x) => x,
        Err(e) => return imprimer_enveloppe(&e, a.json),
    };
    Some(imprimer(a, &bilan, env, retenue(a, &racine, &api_local::personnels_retenus())))
}

/// Les valeurs de la série sont-elles retenues ? Son site est l'un des `retenus` (un site personnel, lecteur en
/// ligne) : avec `--vers`, le service les a rendues à la commande, qui ne les imprime pas (`plage::retenir`).
fn retenue(a: &Api, racine: &std::path::Path, retenus: &[String]) -> bool {
    if retenus.is_empty() {
        return false;
    }
    let s = plage::echange_de_la_serie(racine, a.quoi == "relancer", a.nom.as_deref(), a.capture.as_deref(), a.numero, &[]);
    s.is_ok_and(|s| {
        let origine = format!("{}/", s.origine);
        [s.echange.url.as_str(), origine.as_str()].iter().any(|u| ecran_commun::api::sites::correspond(u, retenus))
    })
}

/// La ligne d'un appel de la série : la capture jugée par son identifiant exact (`appeler`), la valeur du pas en
/// dernier `--param` (elle prime), sans les options de la série ; la réponse entière revient (`--champ ''`), `--vers`
/// sans `--csv` (un fichier par valeur) reste à l'appel.
fn api_du_pas(a: &Api, capture: Option<&str>, param: &str, valeur: &str) -> Api {
    let mut p = a.clone();
    if let Some(c) = capture {
        p.capture = Some(c.to_string());
    }
    p.pour = None;
    p.toutes_pages = false;
    p.max_pages = None;
    p.pause_s = None;
    p.liste = None;
    p.brut = false;
    p.json = false;
    p.csv = None;
    if a.csv.is_some() {
        p.vers = None;
    }
    // `--vers` gardé (sans `--csv`) : aucun `--champ`, l'appel range sa réponse en fichier (`fichier::apres` n'écrit un
    // fichier que sans champ — relecture finale du 04/12, C17 : avec `--champ ''`, rien n'était écrit).
    p.champs = if p.vers.is_some() { vec![] } else { vec![String::new()] };
    p.parametres.push(format!("{param}={valeur}"));
    p
}

/// La série : les captures en cours (`appeler`), l'échange relu dans `racine`, les garde-fous, puis un `appel` par
/// valeur et une `pause` entre deux. `Err` : le refus d'avant le premier appel (rien n'est parti).
#[allow(clippy::result_large_err)]
pub(crate) fn derouler(
    a: &Api,
    racine: &std::path::Path,
    appel: Appel<'_>,
    pause: &dyn Fn(Duration),
) -> Result<(plage::Bilan, Enveloppe), Enveloppe> {
    let refus = |(code, resume, suite): plage::Refus| {
        let mut e = Enveloppe::usage("api", resume);
        e.code_sortie = code;
        e.suite = suite;
        e
    };
    let relancer = a.quoi == "relancer";
    let en_cours = if relancer {
        vec![]
    } else {
        let (env, corps, _) = appel(Api { quoi: "liste".into(), ..Default::default() });
        plage::en_cours_selon(&env, corps.as_ref()).map_err(refus)?
    };
    let s = plage::echange_de_la_serie(racine, relancer, a.nom.as_deref(), a.capture.as_deref(), a.numero, &en_cours)
        .map_err(refus)?;
    let manuels = ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_MANUELS").ok().as_deref());
    let mut parcours = plage::parcours_de_la_serie(
        &s.echange,
        &s.origine,
        &s.gardes,
        &a.parametres,
        a.pour.as_deref(),
        a.max_pages,
        a.liste.as_deref(),
        &manuels,
    )
    .map_err(refus)?;
    let attente = Duration::from_secs_f64(a.pause_s.unwrap_or(plage::PAUSE_DEFAUT_S).max(plage::PAUSE_MIN_S));
    let param = parcours.param().to_string();
    let mut valeur = parcours.premiere();
    let mut premier = true;
    let fin = loop {
        if !premier {
            pause(attente);
        }
        premier = false;
        if let Some(f) = s.jugement.avant(racine, &param, &valeur) {
            break f;
        }
        let (env, corps, code) = appel(api_du_pas(a, s.jugement.capture(), &param, &valeur));
        let pas = s.jugement.apres(racine, plage::Pas::depuis(&valeur, &env, corps.as_ref(), code));
        match parcours.apres(pas) {
            plage::Prochaine::Valeur(v) => valeur = v,
            plage::Prochaine::Fin(f) => break f,
        }
    };
    let bilan = parcours.finir(fin);
    let env = bilan.enveloppe();
    Ok((bilan, env))
}

fn imprimer_enveloppe(e: &Enveloppe, json: bool) -> Option<i32> {
    if json {
        println!("{}", serde_json::to_string(e).unwrap_or_default());
    } else {
        eprintln!("{}", forme::texte(e));
    }
    Some(i32::from(e.code_sortie.valeur()))
}

/// Les dossiers où `--vers` écrit : sous le profil de l'utilisateur, ou sous ceux d'un appel seul
/// (`api_sortie::dossiers_permis` : `ECRAN_API_DOSSIERS`, liste à `;`) — la même règle pour les deux.
fn dossiers_permis() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().filter(|h| !h.is_empty()))
        .map(PathBuf::from)
        .collect();
    v.extend(crate::api_sortie::dossiers_permis());
    v
}

/// Imprime : les données sur la sortie standard, le compte rendu sur l'erreur, le fichier écrit en dernière ligne ;
/// `--json` : l'enveloppe et `donnees`. Rend le code de sortie.
fn imprimer(a: &Api, b: &plage::Bilan, mut env: Enveloppe, retenu: bool) -> i32 {
    let vers = a.vers.as_ref().map(|v| {
        let p = PathBuf::from(v);
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
        }
    });
    let nom = plage::nom_du_csv(a.nom.as_deref(), a.capture.as_deref(), a.numero, &b.param);
    let (mut s, code) =
        plage::sorties(b, &mut env, &a.champs, a.csv.as_deref(), vers.as_deref().map(|v| (v, nom.as_str())), &dossiers_permis());
    if retenu {
        plage::retenir(&mut s, &mut env, b);
    }
    if a.json {
        let mut v = serde_json::to_value(&env).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert("donnees".into(), s.donnees);
        }
        println!("{v}");
        return code;
    }
    let mut sortie = std::io::stdout().lock();
    let _ = sortie.write_all(s.texte.as_bytes()).and_then(|_| sortie.flush());
    eprintln!("{}", forme::texte(&env));
    if let Some(c) = s.fichier {
        let _ = writeln!(sortie, "{}", c.display());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trafic;
    use ecran_commun::api as commun;
    use ecran_commun::Code;
    use serde_json::json;

    fn api(quoi: &str) -> Api {
        Api { quoi: quoi.into(), ..Default::default() }
    }

    #[test]
    fn options_de_la_serie() {
        let r = api("relancer");
        assert_eq!(valider(&Api { pour: Some("mois=2024-12..2026-11".into()), ..r.clone() }), Ok(()));
        assert_eq!(valider(&Api { toutes_pages: true, max_pages: Some(3), pause_s: Some(1.0), ..api("appeler") }), Ok(()));
        let cas = [
            (Api { pour: Some("p=1..2".into()), ..api("garder") }, "--pour va avec"),
            (Api { toutes_pages: true, ..api("voir") }, "--toutes-pages va avec"),
            (Api { pour: Some("p=1..2".into()), ecrire: true, ..r.clone() }, "jamais avec --ecrire"),
            (Api { pour: Some("mois=2026-11..2026-09".into()), ..r.clone() }, "bornes inversées"),
            (Api { max_pages: Some(2), ..r.clone() }, "vont avec --toutes-pages"),
            (Api { pause_s: Some(2.0), ..r.clone() }, "--pause va avec"),
        ];
        for (a, attendu) in cas {
            let e = valider(&a).unwrap_err();
            assert!(e.contains(attendu) && !e.contains("2026-11"), "{e}");
        }
        let p = api_du_pas(&Api { pour: Some("mois=a,b".into()), parametres: vec!["q=x".into()], rendre: true, ..r }, None, "mois", "b");
        assert_eq!((p.parametres, p.capture), (vec!["q=x".to_string(), "mois=b".to_string()], None));
        assert!(p.pour.is_none() && p.rendre, "--rendre part avec chaque appel (le service rend la sienne)");
        let p = api_du_pas(&Api { toutes_pages: true, numero: Some(4), ..api("appeler") }, Some("20261204-090000-b"), "page", "2");
        assert_eq!((p.capture.as_deref(), p.numero), (Some("20261204-090000-b"), Some(4)), "la capture jugée, exacte");
        // `--vers DOSSIER` sans `--csv` : chaque pas range son fichier (aucun `--champ`) ; avec `--csv`, la série écrit.
        let p = api_du_pas(&Api { pour: Some("mois=a,b".into()), vers: Some("C:\\x".into()), ..api("relancer") }, None, "mois", "a");
        assert!(p.vers.is_some() && p.champs.is_empty(), "un fichier par valeur");
        let p = api_du_pas(&Api { pour: Some("mois=a,b".into()), vers: Some("C:\\x".into()), csv: Some("v.*:{a}".into()), ..api("relancer") }, None, "mois", "a");
        assert!(p.vers.is_none() && p.champs == vec![String::new()]);
    }

    /// La boucle, avec de faux appels : un par valeur, une pause entre deux, arrêt au premier non conforme.
    #[test]
    fn serie_avec_de_faux_appels() {
        let racine = std::env::temp_dir().join(format!("ecran-serie-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&racine);
        let m = commun::Meta { id: "2026-12-04-0900-v".into(), nom: "v".into(), ..Default::default() };
        let x = commun::Echange {
            numero: 1,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: "https://site.test/api/versements?mois=2026-11".into(),
            ..Default::default()
        };
        commun::ecrire(&racine.join(&m.id), &m, &[x]).expect("capture");
        let a = Api { pour: Some("mois=2026-09..2026-11".into()), capture: Some("v".into()), numero: Some(1), ..api("appeler") };
        let mut vus: Vec<Vec<String>> = vec![];
        let pauses = std::cell::Cell::new(0);
        let mut appel = |p: Api| {
            if p.quoi == "liste" {
                return liste(&[]);
            }
            assert_eq!(p.capture.as_deref(), Some(m.id.as_str()), "la capture jugée, par son identifiant exact");
            vus.push(p.parametres.clone());
            let mois = p.parametres.last().cloned().unwrap_or_default();
            let code = if mois.ends_with("2026-10") { 2 } else { 0 };
            let corps = json!({"donnees": {"statut": if code == 0 { 200 } else { 401 }, "corps": "{}"}});
            (Enveloppe::pour("api"), Some(corps), code)
        };
        let (b, env) = derouler(&a, &racine, &mut appel, &|_| pauses.set(pauses.get() + 1)).expect("série");
        assert_eq!(vus, vec![vec!["mois=2026-09"], vec!["mois=2026-10"]], "le 3e ne part pas");
        assert_eq!(pauses.get(), 1);
        assert_eq!(env.code_sortie, Code::Introuvable);
        assert!(b.resume().starts_with("1 sur 3 faits : le site a répondu 401 au mois 2026-10"), "{}", b.resume());
        // Un site à une seule tentative : refus, aucun appel.
        std::env::set_var("ECRAN_API_SITES_MANUELS", "site.test");
        let mut rien = |p: Api| -> (Enveloppe, Option<Value>, i32) {
            assert_eq!(p.quoi, "liste", "aucun appel");
            liste(&[])
        };
        let e = derouler(&a, &racine, &mut rien, &|_| {}).expect_err("manuel");
        std::env::remove_var("ECRAN_API_SITES_MANUELS");
        assert!(e.resume.contains("une seule tentative") && e.code_sortie == Code::Usage, "{}", e.resume);
        // Une capture EN COURS que la ligne désigne (sans motif, ou son nom) : le service la rejouerait à la place de
        // la capture écrite jugée — refus, aucun appel.
        for capture in [None, Some("banque".to_string())] {
            let a = Api { toutes_pages: true, capture, numero: Some(1), ..api("appeler") };
            let mut rien = |p: Api| {
                assert_eq!(p.quoi, "liste", "aucun appel");
                liste(&[("20261204-100000-banque", "banque")])
            };
            let e = derouler(&a, &racine, &mut rien, &|_| {}).expect_err("en cours");
            assert!(e.resume.contains("capture en cours « banque »") && e.code_sortie == Code::Usage, "{}", e.resume);
        }
        // Le service muet : rien ne part.
        let mut muet = |p: Api| {
            assert_eq!(p.quoi, "liste", "aucun appel");
            (Enveloppe::usage("api", "service injoignable"), None, 1)
        };
        let e = derouler(&a, &racine, &mut muet, &|_| {}).expect_err("muet");
        assert!(e.resume.contains("ne dit pas s'il a une capture en cours"), "{}", e.resume);
        let _ = std::fs::remove_dir_all(&racine);
    }

    /// La réponse du service à `api liste` : ces captures en cours (identifiant, nom).
    fn liste(en_cours: &[(&str, &str)]) -> (Enveloppe, Option<Value>, i32) {
        let captures: Vec<Value> = en_cours.iter().map(|(id, nom)| json!({"id": id, "nom": nom, "en_cours": true})).collect();
        (Enveloppe { code_sortie: Code::Succes, ..Enveloppe::pour("api") }, Some(json!({"donnees": {"captures": captures}})), 0)
    }

    /// `relancer` en série : l'appel gardé est relu avant chaque appel ; remplacé pendant la série, elle s'arrête.
    #[test]
    fn serie_sur_un_appel_garde_remplace() {
        let racine = std::env::temp_dir().join(format!("ecran-serie-win-garde-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&racine);
        let m = commun::Meta { id: "20261204-090000-v".into(), nom: "v".into(), ..Default::default() };
        let x = commun::Echange {
            numero: 1,
            genre: "fetch".into(),
            methode: "GET".into(),
            url: "https://site.test/api/versements?mois=2026-11".into(),
            ..Default::default()
        };
        commun::ecrire(&racine.join(&m.id), &m, std::slice::from_ref(&x)).expect("capture");
        let g = commun::Garde {
            nom: "versements".into(),
            capture: m.id.clone(),
            numero: 1,
            methode: "GET".into(),
            modele: commun::adresse_montrable(&x.url, false),
            origine: "https://site.test".into(),
            garde_le: "2026-12-04T09:00:00".into(),
            ..Default::default()
        };
        commun::ecrire_garde(&racine, &g, false).expect("gardé");
        let a = Api { pour: Some("mois=2026-09..2026-11".into()), nom: Some("versements".into()), ..api("relancer") };
        let mut vus = 0;
        let mut appel = |p: Api| {
            assert_ne!(p.quoi, "liste", "relancer : pas de capture en cours à chercher");
            vus += 1;
            // Pendant le 1er appel, l'appel gardé est remplacé (`garder versements N --remplacer`).
            let g2 = commun::Garde { garde_le: "2026-12-04T09:05:00".into(), ..g.clone() };
            commun::ecrire_garde(&racine, &g2, true).expect("remplacé");
            (Enveloppe::pour("api"), Some(json!({"donnees": {"statut": 200, "corps": "{}"}})), 0)
        };
        let (b, env) = derouler(&a, &racine, &mut appel, &|_| {}).expect("série");
        assert_eq!(vus, 1, "aucun appel après le remplacement");
        assert_eq!(env.code_sortie, Code::Introuvable);
        assert!(b.resume().starts_with("0 sur 3 faits : l'appel gardé « versements » a été remplacé"), "{}", b.resume());
        let _ = std::fs::remove_dir_all(&racine);
    }

    /// De bout en bout contre un VRAI Chrome et la boutique du banc (routes de `boutique_plages.py`) : capture de
    /// `/plages`, dates vivantes au format capturé, série `--pour` et `--toutes-pages` rejouées par `trafic` (les
    /// garde-fous du poste sont ceux de l'essai). Lancé par `tests/banc/scenarios-api-windows.sh` ; ignoré sinon.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    #[allow(clippy::result_large_err)]
    async fn bout_en_bout_plages() {
        use std::sync::Arc;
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
            commun::iso_utc(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64())
                .chars()
                .take(19)
                .collect()
        }
        let ctx = trafic::Contexte { dossier: dossier.clone(), lecteur: "claude".into(), local, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] };
        let racine = trafic::racine(&dossier);

        // La page /plages dans le navigateur d'agent, puis une capture de son chargement.
        let nav = crate::navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        crate::devtools::nouvel_onglet(nav.port, &format!("{boutique}/plages")).await.expect("onglet /plages");
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/profil/deconnexion").is_empty() && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let s = trafic::capturer(&ctx, Some("plages"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let page = crate::devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.ends_with("/plages")).expect("onglet");
        let (sess, _e) = crate::devtools::Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu("/api/profil/deconnexion").len();
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/profil/deconnexion").len() == avant && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let (m, ech, _) = commun::lire(&racine, Some("plages")).expect("capture écrite");
        let num = |chemin: &str| ech.iter().rev().find(|x| x.url.contains(chemin)).map(|x| x.numero).expect(chemin);

        // Garder les paiements : la date du jour est dite ; relancer avec des dates vivantes : format capturé.
        let p: Vec<String> = vec![];
        let d = trafic::DemandeGarde { nom: Some("paiements-l4"), capture: Some(&m.id), numero: Some(num("/api/paiements")), parametres: &p, remplacer: true, champs: &[] };
        let s = trafic::garder(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "garder : {}", s.env.resume);
        assert!(s.env.suite.as_deref().unwrap_or("").contains("au vaut la date de la capture"), "{:?}", s.env.suite);
        let p = vec!["du=@aujourdhui-30j".to_string(), "au=@aujourdhui".to_string()];
        let d = trafic::DemandeRelance { nom: Some("paiements-l4"), parametres: &p, ecrire: false, navigateur: None, delai: Duration::from_secs(20) };
        let s = trafic::relancer(&ctx, &d).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "relancer : {}", s.env.resume);
        let h = trafic::horloge_des_dates(&ctx);
        let jma = |d: plage::Date| format!("{:02}/{:02}/{:04}", d.jour, d.mois, d.annee);
        let der = recu("/api/paiements");
        let der = der.last().unwrap();
        assert_eq!(
            (der["du"].as_str().unwrap_or(""), der["au"].as_str().unwrap_or("")),
            (jma(h.aujourdhui.plus_jours(-30)).as_str(), jma(h.aujourdhui).as_str()),
            "format capturé, jour du poste (ECRAN_AUJOURDHUI_ESSAI hors du poste réel)"
        );
        let p = vec!["du=@hier".to_string()];
        let d = trafic::DemandeRelance { parametres: &p, ..d };
        let n = recu("/api/paiements").len();
        assert_eq!(trafic::relancer(&ctx, &d).await.env.code_sortie, Code::Usage, "date vivante illisible");
        assert_eq!(recu("/api/paiements").len(), n, "rien n'est parti");
        assert_eq!(trafic::oublier(&ctx, Some("paiements-l4")).await.env.code_sortie, Code::Succes);

        // Une série --pour, puis --toutes-pages, chaque appel par `trafic::appeler` (pause courte).
        let rt = tokio::runtime::Handle::current();
        let ctx = Arc::new(ctx);
        let mut appel = |p: Api| {
            let ctx = ctx.clone();
            if p.quoi == "liste" {
                let s = rt.block_on(async move { trafic::liste(&ctx).await });
                let corps = s.en_json();
                return (s.env, Some(corps), 0);
            }
            let params = p.parametres.clone();
            let (capture, numero) = (p.capture.clone(), p.numero.unwrap_or(0));
            // Dans `block_in_place` (plus bas) : le fil peut attendre la tâche du rejeu.
            let s = rt.block_on(async move {
                let d = trafic::DemandeAppel {
                    capture: capture.as_deref(),
                    numero,
                    parametres: &params,
                    ecrire: false,
                    navigateur: None,
                    delai: Duration::from_secs(20),
                };
                trafic::appeler(&ctx, &d).await
            });
            let code = i32::from(s.env.code_sortie.valeur());
            let corps = s.en_json();
            (s.env, Some(corps), code)
        };
        let a = Api { pour: Some("mois=2026-09..2026-11".into()), capture: Some(m.id.clone()), numero: Some(num("/api/versements")), ..api("appeler") };
        let avant = recu("/api/versements").len();
        let (b, env) = tokio::task::block_in_place(|| derouler(&a, &racine, &mut appel, &|d| std::thread::sleep(d.min(Duration::from_millis(1100)))))
            .expect("série --pour");
        let mois: Vec<String> = recu("/api/versements")[avant..].iter().map(|x| x["mois"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(mois, vec!["2026-09", "2026-10", "2026-11"], "{}", env.resume);
        assert_eq!((b.faits(), env.code_sortie), (3, Code::Succes));
        let a = Api { toutes_pages: true, capture: Some(m.id.clone()), numero: Some(num("/api/pages")), ..api("appeler") };
        let avant = recu("/api/pages").len();
        let (b, env) = tokio::task::block_in_place(|| derouler(&a, &racine, &mut appel, &|d| std::thread::sleep(d.min(Duration::from_millis(1100)))))
            .expect("série --toutes-pages");
        assert_eq!(recu("/api/pages").len() - avant, 3, "{}", env.resume);
        assert_eq!((b.elements.len(), env.code_sortie), (47, Code::Succes));

        // Le site rend la dernière page hors limite : arrêt à la 3e, la page redite écartée des sorties.
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        let regler = |chemin: &'static str| crate::devtools::http(port_boutique, "GET", chemin, Duration::from_secs(3));
        assert_eq!(regler("/test/pages?tailles=20,20&redire=1").await.expect("redire").0, 200);
        let avant = recu("/api/pages").len();
        let (b, env) = tokio::task::block_in_place(|| derouler(&a, &racine, &mut appel, &|d| std::thread::sleep(d.min(Duration::from_millis(1100)))))
            .expect("pages redites");
        assert_eq!((recu("/api/pages").len() - avant, b.elements.len(), env.code_sortie), (3, 40, Code::Succes), "{}", env.resume);
        assert!(b.pas[2].ecartee && b.csv("resultats.*:{id}").expect("csv").1 == 40, "la page redite n'est pas deux fois");
        assert_eq!(regler("/test/remettre").await.expect("remettre").0, 200);

        // Une action en camelCase (`addToCart`) ou dans le NOM d'un paramètre (`?logout=1`) : jamais en série.
        let avant = recu("/api/panier/addToCart").len() + recu("/api/profil").len();
        for (chemin, pour) in [("/api/panier/addToCart", "qte=1..3"), ("/api/profil?logout", "logout=1,2")] {
            let a = Api { pour: Some(pour.into()), capture: Some(m.id.clone()), numero: Some(num(chemin)), ..api("appeler") };
            let e = tokio::task::block_in_place(|| derouler(&a, &racine, &mut appel, &|_| {})).expect_err(chemin);
            assert!(e.resume.contains("allure d'une action") && e.code_sortie == Code::Usage, "{chemin} : {}", e.resume);
        }
        assert_eq!(recu("/api/panier/addToCart").len() + recu("/api/profil").len(), avant, "rien n'est parti");

        // Une capture EN COURS que la ligne vise (sans motif) : le service la prendrait d'abord — refusé, rien ne part.
        let s = trafic::capturer(&ctx, Some("autre"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer autre : {}", s.env.resume);
        let a = Api { toutes_pages: true, numero: Some(num("/api/pages")), ..api("appeler") };
        let avant = recu("/api/pages").len();
        let e = tokio::task::block_in_place(|| derouler(&a, &racine, &mut appel, &|_| {})).expect_err("capture en cours");
        assert!(e.resume.contains("capture en cours « autre »") && e.code_sortie == Code::Usage, "{}", e.resume);
        assert_eq!(recu("/api/pages").len(), avant, "rien n'est parti");
        assert_eq!(trafic::arreter(&ctx).await.env.code_sortie, Code::Succes);
        if let Ok((autre, _, _)) = commun::lire(&racine, Some("autre")) {
            let _ = std::fs::remove_dir_all(racine.join(&autre.id));
        }

        // Rangé : l'onglet /plages fermé (les autres essais cherchent l'onglet de la boutique), la capture effacée.
        for c in crate::devtools::cibles(nav.port).await.unwrap().into_iter().filter(|c| c.url.ends_with("/plages")) {
            let _ = crate::devtools::http(nav.port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await;
        }
        let _ = std::fs::remove_dir_all(racine.join(&m.id));
    }
}
