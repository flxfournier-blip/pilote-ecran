//! `ecran api appeler|relancer … --pour PARAM=PLAGE | --toutes-pages` : une série d'appels (lot L4), jouée par la
//! COMMANDE. Un appel complet par valeur ([`crate::api::appel_interne`] : réservation, STOP, politesse et verdict à
//! chaque pas), une pause entre deux (2 s par défaut, 1 s au moins, en plus de la politesse du service), arrêt au
//! premier appel non conforme : rien n'est rejoué tout seul. Les options, l'échange, le parcours et les sorties sont
//! dans `ecran_commun::api::plage`, partagés avec Windows (`windows/src/api_serie.rs`) ; ici, la boucle, la pause
//! (un STOP posé pendant elle l'arrête), `--rendre` une fois à la fin (l'onglet qu'un pas a ouvert refermé d'abord), le
//! journal et l'impression.
//!
//! Garde-fous : une LECTURE sûre seulement (`plage::lecture_sure` : GET ou HEAD sans allure d'action), jamais avec
//! `--ecrire`, jamais sur un site à une seule tentative (`ECRAN_API_SITES_MANUELS`) ; 100 appels au plus ; `@FICHIER`
//! lu ici, jamais par le service. Ce qui part est ce qui a été jugé (`plage::Jugement`) : `appeler`, la capture
//! écrite jugée, nommée par son identifiant à chaque pas (jamais une capture en cours : refusée) ; `relancer`, l'appel
//! gardé relu avant et après chaque appel. Au journal, le nom du paramètre et le nombre d'appels, jamais une valeur.
//!
//! Sorties : les données sur la sortie standard (réponses, lignes « VALEUR : … » de `--champ`, tableau de `--csv`,
//! éléments de `--toutes-pages`), le compte rendu sur l'erreur (comme `--brut`) ; `--json` : l'enveloppe et `donnees`.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use ecran_commun::api::{self as commun, plage};
use ecran_commun::{forme, Code, Enveloppe};
use serde_json::{json, Value};

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

/// Une série est-elle demandée ?
fn en_serie(d: &Demande) -> bool {
    d.pour.is_some() || d.toutes_pages
}

/// Ce qui va avec quoi, à l'analyse (rien n'est parti). La lecture sûre et le site se jugent sur l'échange, au
/// moment de jouer.
pub fn valider(d: &Demande) -> Result<(), String> {
    plage::juger_options(&plage::OptionsSerie {
        pour: d.pour.as_deref(),
        toutes_pages: d.toutes_pages,
        max_pages: d.max_pages.is_some(),
        liste: d.liste.is_some(),
        pause: d.pause_s.is_some(),
        ecrire: d.ecrire,
        brut: d.brut,
        csv: d.csv.is_some(),
        json: d.json,
        vers: d.vers.is_some(),
        parametres: &d.parametres,
    })
}

/// En tête d'`ecran api` : une série se joue ici entièrement (`None` : pas une série).
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || !en_serie(d) || !matches!(d.quoi.as_deref(), Some("appeler" | "relancer")) {
        return None;
    }
    Some(derouler(d))
}

/// Les captures EN COURS, d'après le service (`api liste`) : il prendrait l'une d'elles avant la capture écrite.
fn captures_en_cours() -> Result<Vec<commun::Meta>, plage::Refus> {
    let d = crate::navigateur::analyser("api", &["liste".to_string()]).map_err(|m| (Code::Usage, m, None))?;
    let (env, corps, _) = crate::api::appel_interne(d);
    plage::en_cours_selon(&env, corps.as_ref())
}

/// Le parcours de la série, ce qui a été jugé, et si ses valeurs sont retenues ([`crate::api::personnels_retenus`] :
/// un site personnel, un lecteur en ligne) : l'échange relu sur le disque (`appeler` : jamais une capture en cours),
/// puis les garde-fous (lecture sûre, site à une seule tentative, pagination). `Err` : l'enveloppe du refus, rien
/// n'est parti.
#[allow(clippy::result_large_err)]
fn preparer(d: &Demande) -> Result<(plage::Parcours, plage::Jugement, bool), Enveloppe> {
    let refus = |(code, resume, suite): plage::Refus| {
        let mut e = Enveloppe::usage("api", resume);
        e.code_sortie = code;
        e.suite = suite;
        e
    };
    let racine = crate::api::racine();
    let relancer = d.quoi.as_deref() == Some("relancer");
    let en_cours = if relancer { vec![] } else { captures_en_cours().map_err(refus)? };
    let s = plage::echange_de_la_serie(&racine, relancer, d.nom.as_deref(), d.capture.as_deref(), d.numero, &en_cours)
        .map_err(refus)?;
    let p = plage::parcours_de_la_serie(
        &s.echange,
        &s.origine,
        &s.gardes,
        &d.parametres,
        d.pour.as_deref(),
        d.max_pages,
        d.liste.as_deref(),
        &crate::api::sites_manuels(),
    )
    .map_err(refus)?;
    // Finition du 04/12 (critique, point 1) : le service ne juge que la ligne d'un pas ; avec `--vers`, il rend les
    // valeurs à la commande, qui les écrirait sur la sortie si la série reste incomplète, si le dossier est refusé, ou
    // pour les éléments de `--toutes-pages`. Retenues ici pour un agent en ligne sur un site personnel.
    let origine = format!("{}/", s.origine);
    let retenu = crate::api::retenue(&[&s.echange.url, &origine], &crate::api::personnels_retenus());
    Ok((p, s.jugement, retenu))
}

/// La ligne d'un appel de la série : la capture jugée par son identifiant exact (`appeler`), la valeur du pas en
/// dernier `--param` (elle prime), sans les options de la série. La réponse entière revient (`--champ ''`) : la série
/// en fait ses propres sorties ; `--vers` sans `--csv` (un fichier par valeur) reste à l'appel.
fn demande_du_pas(d: &Demande, capture: Option<&str>, param: &str, valeur: &str) -> Demande {
    let mut p = d.clone();
    if let Some(c) = capture {
        p.capture = Some(c.to_string());
    }
    p.pour = None;
    p.toutes_pages = false;
    p.max_pages = None;
    p.pause_s = None;
    p.liste = None;
    p.rendre = false;
    p.brut = false;
    p.json = false;
    p.csv = None;
    if d.csv.is_some() {
        p.vers = None;
    }
    // `--vers` gardé (sans `--csv`) : aucun `--champ`, l'appel range sa réponse en fichier (`fichier::apres` n'écrit un
    // fichier que sans champ — relecture finale du 04/12, C17 : avec `--champ ''`, rien n'était écrit).
    p.champs = if p.vers.is_some() { vec![] } else { vec![String::new()] };
    p.parametres.push(format!("{param}={valeur}"));
    p
}

/// La pause entre deux appels ; un STOP posé pendant elle l'arrête (faux : la série finit, code 3).
fn attendre_pause(etat: &Etat, pause: Duration) -> bool {
    let fin = Instant::now() + pause;
    while Instant::now() < fin {
        if etat.stop().is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(fin.saturating_duration_since(Instant::now())));
    }
    etat.stop().is_none()
}

/// L'onglet qu'un pas a OUVERT sur le site (aucun n'y était : `donnees.onglet_ouvert`), réduit à ce que
/// [`crate::api::refermer_onglet_ouvert`] lit (jamais la réponse). `None` : le pas n'a rien ouvert.
fn onglet_ouvert_par(corps: Option<&Value>) -> Option<Value> {
    let d = corps?.get("donnees")?;
    (d["onglet_ouvert"].as_bool() == Some(true))
        .then(|| json!({"donnees": {"onglet_ouvert": true, "onglet": d["onglet"], "navigateur": d["navigateur"]}}))
}

/// `--rendre` à la fin d'une série : les onglets que ses pas ont ouverts sont refermés AVANT de rendre l'écran, comme
/// après un appel seul (relecture finale du 04/12, C55 : chaque pas part sans `--rendre`, et la fin de la série
/// rendait la réservation en laissant l'onglet du premier pas). `appeler` : une commande du navigateur, sans rien
/// imprimer. Rend les preuves.
fn refermer_les_onglets(
    d: &Demande,
    ouverts: &[Value],
    mut appeler: impl FnMut(&str, &[String]) -> (Enveloppe, Option<Value>),
) -> Vec<ecran_commun::Preuve> {
    ouverts.iter().filter_map(|o| crate::api::refermer_onglet_ouvert(d, Some(o), &mut appeler)).collect()
}

/// Une commande du navigateur (`onglets`, `onglet fermer`) sous la réservation de la série, sans rien imprimer.
fn appel_du_navigateur(verbe: &str, args: &[String]) -> (Enveloppe, Option<Value>) {
    match crate::navigateur::analyser(verbe, args) {
        Ok(x) => {
            let (e, corps, _) = crate::api::appel_interne(x);
            (e, corps)
        }
        Err(m) => (Enveloppe::usage(verbe, m), None),
    }
}

fn derouler(d: &Demande) -> i32 {
    let (mut parcours, jugement, retenu) = match preparer(d) {
        Ok(p) => p,
        Err(e) => return crate::agir::rendre(&e, d.json),
    };
    let racine = crate::api::racine();
    let etat = Etat::depuis_env();
    let agent = identite::agent_courant();
    // `--rendre` : la réservation était-elle libre AVANT la série ? Elle est rendue à la fin, une fois (pas entre
    // deux appels : le cadre ne clignote pas, et l'utilisateur n'est pas ramené sur son bureau à chaque pas).
    let libre_avant = d.rendre && pilote::pilote_en_cours(&etat).is_none();
    let depuis = pilote::secondes(SystemTime::now());
    let pause = Duration::from_secs_f64(d.pause_s.unwrap_or(plage::PAUSE_DEFAUT_S).max(plage::PAUSE_MIN_S));
    let param = parcours.param().to_string();
    let mut valeur = parcours.premiere();
    let mut premier = true;
    let mut ouverts: Vec<Value> = vec![];
    let fin = loop {
        if !premier && !attendre_pause(&etat, pause) {
            break plage::Fin {
                code: 3,
                raison: format!("STOP pendant la pause, avant {param}={valeur}"),
                partiel: true,
                avertir: false,
            };
        }
        premier = false;
        if let Some(f) = jugement.avant(&racine, &param, &valeur) {
            break f;
        }
        let (env, corps, code) = crate::api::appel_interne(demande_du_pas(d, jugement.capture(), &param, &valeur));
        ouverts.extend(onglet_ouvert_par(corps.as_ref()));
        let pas = jugement.apres(&racine, plage::Pas::depuis(&valeur, &env, corps.as_ref(), code));
        match parcours.apres(pas) {
            plage::Prochaine::Valeur(v) => valeur = v,
            plage::Prochaine::Fin(f) => break f,
        }
    };
    let bilan = parcours.finir(fin);
    let mut env = bilan.enveloppe();
    if d.rendre {
        // La réservation de la série tient encore : les onglets ouverts par ses pas sont refermés sous elle.
        env.preuves.extend(refermer_les_onglets(d, &ouverts, appel_du_navigateur));
        let verrou = pilote::verrouiller(&etat, Duration::from_secs(2)).ok();
        let r = verrou.as_ref().map(|_| crate::api::rendre(&etat, &agent, libre_avant, depuis, d));
        drop(verrou);
        if let Some(r) = r {
            crate::api::dire_rendu(&etat, r, &mut env, &mut None);
        }
    }
    let code = imprimer(d, &bilan, env, retenu);
    // Au journal : le sous-verbe, l'appel, le nom du paramètre et le nombre d'appels — jamais une valeur.
    let mut args = vec![d.quoi.clone().unwrap_or_default()];
    args.extend(d.nom.as_ref().map(|n| format!("nom={n}")));
    args.extend(d.capture.as_ref().map(|c| format!("capture={c}")));
    args.extend(d.numero.map(|n| format!("n°{n}")));
    args.push(if bilan.pages { "--toutes-pages".into() } else { "--pour".into() });
    args.push(format!("param {}", commun::court(&param, 40)));
    args.push(format!("{} appel(s), {} conforme(s)", bilan.pas.len(), bilan.faits()));
    pilote::journaliser(&etat, &agent, "api série", &args, code, "");
    code
}

/// Les dossiers où `--vers` écrit : sous le dossier personnel, ou sous ceux d'un appel seul (`sortie::dossiers_permis` :
/// `ECRAN_API_DOSSIERS` à `:`, sinon le partage réseau par défaut) — la même règle que L3 (finition du 04/12, critique point 9 : la
/// série coupait la variable aux virgules et n'avait pas le partage réseau, refusé à l'écriture après la validation).
fn dossiers_permis() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::env::var("HOME").ok().filter(|h| !h.is_empty()).map(PathBuf::from).into_iter().collect();
    v.extend(super::sortie::dossiers_permis());
    v
}

/// Imprime : les données sur la sortie standard, le compte rendu sur l'erreur, le fichier écrit en dernière ligne ;
/// `--json` : l'enveloppe et `donnees`. `retenu` : rien du site sur la sortie, seuls les fichiers écrits
/// (`plage::retenir`). Rend le code de sortie.
fn imprimer(d: &Demande, b: &plage::Bilan, mut env: Enveloppe, retenu: bool) -> i32 {
    let vers = d.vers.as_ref().map(|v| {
        let p = PathBuf::from(v);
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
        }
    });
    let nom = plage::nom_du_csv(d.nom.as_deref(), d.capture.as_deref(), d.numero, &b.param);
    let (mut s, code) = plage::sorties(
        b,
        &mut env,
        &d.champs,
        d.csv.as_deref(),
        vers.as_deref().map(|v| (v, nom.as_str())),
        &dossiers_permis(),
    );
    if retenu {
        plage::retenir(&mut s, &mut env, b);
    }
    if d.json {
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
    use crate::navigateur::analyser as analyser_ligne;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    /// Les options de la série : servies avec appeler et relancer, jugées ensemble, refusées sans jamais citer une
    /// valeur parcourue.
    #[test]
    fn options_de_la_serie() {
        let d = a(&["api", "relancer", "versements", "--pour", "mois=2024-12..2026-11", "--pause", "3"]).expect("pour");
        assert_eq!((d.pour.as_deref(), d.pause_s), (Some("mois=2024-12..2026-11"), Some(3.0)));
        let d = a(&["api", "appeler", "4", "--toutes-pages", "--max-pages", "5", "--liste", "data.items"]).expect("pages");
        assert!(d.toutes_pages && d.max_pages == Some(5));
        for (ligne, attendu) in [
            (&["api", "relancer", "x", "--pour", "page=1..2", "--toutes-pages"][..], "pas les deux"),
            (&["api", "relancer", "x", "--max-pages", "3"][..], "vont avec --toutes-pages"),
            (&["api", "relancer", "x", "--liste", "a"][..], "vont avec --toutes-pages"),
            (&["api", "relancer", "x", "--pause", "2"][..], "--pause va avec"),
            (&["api", "relancer", "x", "--pour", "page=1..2", "--ecrire"][..], "jamais avec --ecrire"),
            (&["api", "relancer", "x", "--toutes-pages", "--ecrire"][..], "jamais avec --ecrire"),
            (&["api", "relancer", "x", "--pour", "page=1..2", "--brut"][..], "--brut va avec un appel seul"),
            (&["api", "relancer", "x", "--pour", "mois=2026-11..2026-09"][..], "bornes inversées"),
            (&["api", "relancer", "x", "--pour", "page=1..101"][..], "101 valeurs, 100 au plus"),
            (&["api", "relancer", "x", "--pour", "page=1..2", "--param", "page=3"][..], "l'un ou l'autre"),
            (&["api", "garder", "x", "4", "--pour", "page=1..2"][..], "--pour va avec"),
            (&["api", "voir", "--toutes-pages"][..], "--toutes-pages va avec"),
        ] {
            let e = a(ligne).expect_err(attendu);
            assert!(e.contains(attendu), "{ligne:?} : {e}");
            assert!(!e.contains("2026-11"), "aucune valeur parcourue : {e}");
        }
        let e = a(&["api", "relancer", "x", "--pour", "cip=@/chemin/qui/n/existe/pas"]).expect_err("fichier");
        assert!(e.contains("fichier illisible"), "{e}");
    }

    /// La ligne d'un pas : la valeur en DERNIER `--param` (elle prime), aucune option de série, la réponse entière.
    #[test]
    fn demande_d_un_pas() {
        let d = a(&["api", "relancer", "versements", "--pour", "mois=2024-12..2025-02", "--param", "q=x", "--rendre", "--json"])
            .expect("ligne");
        let p = demande_du_pas(&d, None, "mois", "2025-01");
        assert_eq!(p.parametres, vec!["q=x", "mois=2025-01"]);
        assert_eq!(p.capture, None, "relancer : l'appel gardé, relu à chaque pas");
        assert!(p.pour.is_none() && !p.rendre && !p.json && !p.toutes_pages && p.champs == vec![String::new()]);
        assert_eq!((p.quoi.as_deref(), p.nom.as_deref()), (Some("relancer"), Some("versements")));
        // appeler : la capture jugée, par son identifiant exact (jamais la capture en cours que le service prendrait).
        let d = a(&["api", "appeler", "4", "--toutes-pages"]).expect("appeler");
        let p = demande_du_pas(&d, Some("20261204-090000-boutique"), "page", "2");
        assert_eq!((p.capture.as_deref(), p.numero), (Some("20261204-090000-boutique"), Some(4)));
        // Relecture finale du 04/12 (C17) : `--vers DOSSIER` sans `--csv` — chaque pas range SON fichier (`--vers`
        // gardé, aucun `--champ` : `fichier::apres` n'écrit un fichier que sans champ) ; avec `--csv`, la série écrit
        // le tableau elle-même.
        let mut d = a(&["api", "relancer", "versements", "--pour", "mois=2026-09..2026-10"]).expect("--pour");
        d.vers = Some("/dossier".into());
        let p = demande_du_pas(&d, None, "mois", "2026-09");
        assert_eq!((p.vers.as_deref(), p.champs.is_empty()), (Some("/dossier"), true), "un fichier par valeur");
        d.csv = Some("v.*:{a}".into());
        let p = demande_du_pas(&d, None, "mois", "2026-09");
        assert_eq!((p.vers.as_deref(), p.champs.clone(), p.csv.is_none()), (None, vec![String::new()], true));
        assert_eq!(executer_local(&a(&["api", "relancer", "versements"]).expect("seul")), None, "un appel seul : au service");
        assert_eq!(executer_local(&a(&["api", "garder", "x", "4"]).expect("garder")), None);
    }

    /// Relecture finale du 04/12 (C55) : l'onglet que le premier pas d'une série a ouvert est retenu (sans la réponse)
    /// et refermé à la fin avec `--rendre` — jamais le dernier de son navigateur, rien sans `--rendre`, rien si aucun
    /// pas n'a ouvert d'onglet.
    #[test]
    fn la_serie_referme_l_onglet_que_son_premier_pas_a_ouvert() {
        let pas_1 = json!({"donnees": {"onglet_ouvert": true, "onglet": 7, "navigateur": 9540, "corps": "{\"versements\": []}"}});
        let pas_2 = json!({"donnees": {"onglet_ouvert": false, "onglet": 7, "navigateur": 9540, "corps": "{}"}});
        let ouverts: Vec<Value> = [Some(&pas_1), Some(&pas_2), None].into_iter().filter_map(onglet_ouvert_par).collect();
        assert_eq!(ouverts, vec![json!({"donnees": {"onglet_ouvert": true, "onglet": 7, "navigateur": 9540}})], "sans la réponse");
        let d = a(&["api", "relancer", "versements", "--pour", "mois=2026-09..2026-10", "--rendre"]).expect("ligne");
        let onglets = |n: usize| json!({"donnees": {"onglets": (0..n).map(|i| json!({"port": 9540, "numero": i})).collect::<Vec<_>>()}});
        let mut vus: Vec<String> = vec![];
        let preuves = refermer_les_onglets(&d, &ouverts, |v, args| {
            vus.push(format!("{v} {}", args.join(" ")).trim().to_string());
            let mut e = Enveloppe::pour(v);
            e.code_sortie = Code::Succes;
            (e, Some(onglets(2)))
        });
        assert_eq!(vus, vec!["onglets".to_string(), "onglet fermer 7 --navigateur 9540".into()]);
        assert!(preuves.len() == 1 && preuves[0].detail.contains("refermé avant de rendre l'écran"), "{preuves:?}");
        let preuves = refermer_les_onglets(&d, &ouverts, |v, _| (Enveloppe::pour(v), Some(onglets(1))));
        assert!(preuves[0].detail.contains("dernier du navigateur"), "{preuves:?}");
        let sans = a(&["api", "relancer", "versements", "--pour", "mois=2026-09..2026-10"]).expect("sans --rendre");
        assert!(refermer_les_onglets(&sans, &ouverts, |_, _| panic!("rien à fermer")).is_empty());
        assert!(refermer_les_onglets(&d, &[], |_, _| panic!("rien à fermer")).is_empty());
    }
}
