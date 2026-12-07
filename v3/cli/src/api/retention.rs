//! `ecran api effacer`, `ecran api compacter`, et la rétention des captures (lot L9 ; critique du plan, point 9 ;
//! décision du 03/12/2026 : 90 jours, puis compactées) — côté commande, Linux. La ligne, le geste et ses mots sont
//! dans `ecran_commun::api::retention`, partagés avec Windows.
//!
//! - `effacer ID [--avec-appels]`, `effacer --avant Nj [--avec-appels]` : le dossier d'une capture (ou de chacune de
//!   celles écrites il y a plus de N jours) ; refusé pour une capture dont un appel gardé dépend, sauf `--avec-appels` :
//!   chacun de ces appels est d'abord oublié par `api oublier` (sa surveillance et son relevé avec) ;
//! - `compacter ID`, `compacter --avant Nj` : seuls les échanges des appels gardés restent, leurs réponses retirées
//!   (une réponse JSON devient sa forme) — `relancer` marche encore ;
//! - après chaque `arreter` réussi ([`apres`]) : les captures de plus de `ECRAN_API_RETENTION_JOURS` jours (90 par
//!   défaut, 0 : jamais) sont compactées, et c'est dit.
//!
//! `effacer` et `compacter` sont le geste de l'utilisateur, à son terminal : refusés quand la commande vient d'un agent
//! (comme `politesse --reprendre` ; AGENTS.md, règle 5 : pas de suppression sans lui). La compaction de l'âge, après
//! `arreter`, est SA règle, posée d'avance : elle passe quel que soit l'appelant. Aucune valeur au journal.

use std::path::Path;

use ecran_commun::api::dossier as commun_dossier;
use ecran_commun::api::retention as r;
use ecran_commun::{Effet, Enveloppe, Preuve};
use serde_json::{json, Value};

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

pub const USAGE: &str = r::USAGE;
/// Les sous-verbes de ce lot.
const SOUS_VERBES: &[&str] = &["effacer", "compacter"];

/// `api effacer|compacter …` : `None` si ce n'est pas l'un d'eux.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    SOUS_VERBES.contains(&quoi).then(|| lire(quoi, reste, d))
}

/// Une option commune d'`ecran api` donnée sur la ligne, que ces sous-verbes ne prennent pas.
fn autre(d: &Demande) -> Option<&'static str> {
    [
        ("--param", !d.parametres.is_empty()),
        ("--ecrire", d.ecrire),
        ("--brut", d.brut),
        ("--valeurs", d.valeurs),
        ("--remplacer", d.remplacer),
        ("--navigateur", d.navigateur.is_some()),
        ("--delai", d.delai_s.is_some()),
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
    .find_map(|(o, donnee)| donnee.then_some(o))
}

fn lire(quoi: &str, reste: &[String], d: &mut Demande) -> Result<(), String> {
    let l = r::lire_ligne(quoi, reste)?;
    if let Some(o) = autre(d) {
        return Err(format!("{o} ne va pas avec `api {quoi}`"));
    }
    d.capture = l.capture;
    d.avant_jours = l.avant_jours;
    d.avec_appels = l.avec_appels;
    Ok(())
}

fn ligne(d: &Demande) -> r::Ligne {
    r::Ligne { capture: d.capture.clone(), avant_jours: d.avant_jours, avec_appels: d.avec_appels }
}

fn maintenant() -> f64 {
    pilote::secondes(std::time::SystemTime::now())
}

/// `effacer` et `compacter`, entièrement ici (rien n'est envoyé au site ni à l'écran ; aucune réservation).
pub fn executer_local(d: &Demande) -> Option<i32> {
    let quoi = d.quoi.as_deref()?;
    if d.verbe != "api" || !SOUS_VERBES.contains(&quoi) {
        return None;
    }
    if super::politesse::lancee_par_un_agent() {
        return Some(crate::agir::rendre(&refus_a_un_agent(quoi, d), d.json));
    }
    let racine = super::racine();
    let rapport = faire(&racine, quoi, &ligne(d), maintenant(), |nom| {
        // Par la commande, comme l'utilisateur le taperait : le service efface l'appel, les crochets sa surveillance, son
        // relevé et le dossier lisible.
        let o = Demande { verbe: "api".into(), quoi: Some("oublier".into()), nom: Some(nom.to_string()), ..Default::default() };
        super::appel_interne(o).2 == 0
    });
    if let Ok(rap) = &rapport {
        let (etat, agent) = (Etat::depuis_env(), identite::agent_courant());
        for (args, code) in r::journal(quoi, rap) {
            pilote::journaliser(&etat, &agent, "api", &args, code, "");
        }
    }
    let e = r::enveloppe(quoi, &ligne(d), &rapport);
    Some(imprimer(&e, rapport.ok().map(|x| json!({"captures": x.captures})), d.json))
}

/// Le geste sur le dossier des captures `racine`, puis le dossier lisible : la capture compactée (sa carte a changé),
/// ou, après un effacement, l'index et `client.py`.
fn faire(racine: &Path, quoi: &str, l: &r::Ligne, t: f64, oublier: impl FnMut(&str) -> bool) -> Result<r::Rapport, String> {
    let rapport = r::faire(racine, quoi, l, t, &pilote::horodatage_local(), oublier)?;
    let manuels = super::sites_manuels();
    for x in rapport.captures.iter().filter(|x| x["fait"] == json!(true)) {
        let id = x["capture"].as_str().unwrap_or("");
        let motif = (quoi == "compacter").then_some(id);
        let _ = commun_dossier::refaire(racine, commun_dossier::LINUX, &manuels, motif);
    }
    Ok(rapport)
}

fn refus_a_un_agent(quoi: &str, d: &Demande) -> Enveloppe {
    let cible = d.capture.clone().unwrap_or_else(|| format!("--avant {}j", d.avant_jours.unwrap_or(0)));
    let mut e = Enveloppe::usage(
        "api",
        format!("api {quoi} : réservé à l'utilisateur, à son terminal — un agent n'efface ni ne compacte une capture ({cible}) ; rien n'est changé"),
    );
    e.effet = Effet::Refuse;
    e.suite = Some(format!(
        "dis-le à l'utilisateur : `ecran api {quoi} {cible}` à son terminal ; `ecran api liste` montre les captures et leur poids"
    ));
    e
}

/// Le texte de l'enveloppe ; `--json` : l'enveloppe et ses données.
fn imprimer(e: &Enveloppe, donnees: Option<Value>, json: bool) -> i32 {
    if !json {
        return crate::agir::rendre(e, false);
    }
    let mut v = serde_json::to_value(e).unwrap_or_else(|_| json!({"ok": false, "code_sortie": 1}));
    if let (Some(o), Some(d)) = (v.as_object_mut(), donnees) {
        o.insert("donnees".into(), d);
    }
    println!("{v}");
    i32::from(e.code_sortie.valeur())
}

/// Après un `arreter` ou une `liste` réussis : la rétention ([`selon_l_age`]), dite dans l'enveloppe et le corps.
/// `liste` aussi (finition du 04/12, critique point 9 : après `arreter` seulement, sans nouvelle capture un HAR restait
/// entier indéfiniment) ; le tour des surveillances l'applique de même.
pub fn apres(d: &Demande, e: &mut Enveloppe, brut: &mut Option<Value>) -> Option<i32> {
    if d.verbe != "api" || !matches!(d.quoi.as_deref(), Some("arreter" | "liste")) || !e.ok() {
        return None;
    }
    for p in selon_l_age() {
        if let (Some(a), Ok(v)) = (brut.as_mut().and_then(|b| b.get_mut("preuves")).and_then(Value::as_array_mut), serde_json::to_value(&p)) {
            a.push(v);
        }
        e.preuves.push(p);
    }
    None
}

/// La rétention, règle de l'utilisateur posée d'avance (elle s'applique après la commande de n'importe quel appelant, à l'âge
/// du poste — voir plus bas) : les captures plus vieilles que
/// `ECRAN_API_RETENTION_JOURS` jours (90 par défaut ; 0 : jamais) et pas encore compactées le sont ; les bons exécutés
/// du même âge perdent la réponse du site. Jamais la capture qui vient d'être écrite (elle a moins d'un jour). Les
/// preuves de ce qui a été fait (rien : aucune).
///
/// L'âge est celui du POSTE (relecture finale du 04/12, C35) : la variable posée sur sa ligne par un agent ne le
/// raccourcit pas ([`r::jours_appliques`] : jamais moins de 90 jours pour un agent) — seuls l'utilisateur à son terminal et
/// la minuterie (l'environnement de son unité) règlent un âge plus court.
pub fn selon_l_age() -> Vec<Preuve> {
    let variable = std::env::var(r::VARIABLE).ok();
    let par_un_agent = super::politesse::lancee_par_un_agent();
    let Some(jours) = r::jours_appliques(variable.as_deref(), par_un_agent) else {
        return vec![];
    };
    // Sous STOP, la commande d'un agent ne change rien sur le disque : la compaction attendra.
    if par_un_agent && Etat::depuis_env().stop().is_some() {
        return vec![];
    }
    let racine = super::racine();
    let le = pilote::horodatage_local();
    let mut preuves = vec![];
    let ids: Vec<String> =
        r::agees(&racine, maintenant(), jours).into_iter().filter(|m| m.compactee.is_empty()).map(|m| m.id).collect();
    let (etat, agent) = (Etat::depuis_env(), identite::agent_courant());
    if !ids.is_empty() {
        let rapport = r::compacter_tout(&racine, &ids, &le);
        let manuels = super::sites_manuels();
        for (mut args, code) in r::journal("compacter", &rapport) {
            let _ = commun_dossier::refaire(&racine, commun_dossier::LINUX, &manuels, args.get(1).map(String::as_str));
            args.push(format!("rétention {jours} j"));
            pilote::journaliser(&etat, &agent, "api", &args, code, "");
        }
        preuves.push(Preuve::new(
            "rétention",
            format!(
                "{} capture(s) de plus de {jours} jours compactée(s) : seuls les échanges des appels gardés restent, réponses retirées ({})",
                rapport.faits,
                r::VARIABLE
            ),
        ));
    }
    let bons = super::proposer::compacter_bons(&racine, maintenant(), jours, &le);
    if bons > 0 {
        pilote::journaliser(&etat, &agent, "api", &["bons".into(), format!("{bons} allégé(s)"), format!("rétention {jours} j")], 0, "");
        preuves.push(Preuve::new(
            "rétention",
            format!("{bons} bon(s) exécuté(s) de plus de {jours} jours : la réponse du site retirée, le bon gardé"),
        ));
    }
    preuves
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigateur::analyser as analyser_ligne;
    use ecran_commun::Code;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    #[test]
    fn les_lignes() {
        let d = a(&["api", "effacer", "20261203-214500-releve"]).expect("effacer ID");
        assert_eq!((d.quoi.as_deref(), d.capture.as_deref(), d.avant_jours, d.avec_appels), (Some("effacer"), Some("20261203-214500-releve"), None, false));
        let d = a(&["api", "effacer", "--avant", "30j", "--avec-appels", "--json"]).expect("effacer --avant");
        assert_eq!((d.capture.as_deref(), d.avant_jours, d.avec_appels, d.json), (None, Some(30), true, true));
        let d = a(&["api", "compacter", "--avant", "90j"]).expect("compacter --avant");
        assert_eq!(d.avant_jours, Some(90));
        assert!(!crate::navigateur::agit(&d), "rien n'est envoyé : aucune réservation");
        for faux in [
            &["api", "effacer"][..],
            &["api", "compacter"],
            &["api", "effacer", "a", "b"],
            &["api", "effacer", "a", "--avant", "30j"],
            &["api", "effacer", "--avant", "30"],
            &["api", "effacer", "--avant"],
            &["api", "compacter", "a", "--avec-appels"],
            &["api", "effacer", "../x"],
            &["api", "effacer", "a", "--param", "q=1"],
            &["api", "compacter", "a", "--brut"],
            &["api", "effacer", "a", "--inconnue"],
        ] {
            assert!(a(faux).is_err(), "{faux:?}");
        }
    }

    /// Le geste sur un dossier d'essai : compacter, puis effacer refusé (un appel gardé), puis effacé ; « oublier »
    /// n'est appelé qu'avec `--avec-appels`.
    #[test]
    fn compacter_puis_effacer_sur_le_disque() {
        let racine = std::env::temp_dir().join(format!("ecran-cli-retention-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&racine);
        let m = ecran_commun::api::Meta { id: "20261204-090000-colis".into(), nom: "colis".into(), debut: 10.0, fin: Some(20.0), ..Default::default() };
        let ech = vec![ecran_commun::api::Echange {
            numero: 1,
            methode: "GET".into(),
            url: "https://exemple.fr/api/suivi".into(),
            reponse: Some(r#"{"etat": "livré"}"#.into()),
            ..Default::default()
        }];
        ecran_commun::api::ecrire(&racine.join(&m.id), &m, &ech).expect("capture");
        let g = ecran_commun::api::Garde { nom: "colis".into(), capture: m.id.clone(), numero: 1, methode: "GET".into(), ..Default::default() };
        std::fs::create_dir_all(racine.join("appels")).unwrap();
        std::fs::write(racine.join("appels/colis.json"), serde_json::to_vec(&g).unwrap()).unwrap();
        let jamais = |_: &str| -> bool { panic!("oublier sans --avec-appels") };
        let d = a(&["api", "compacter", "colis"]).unwrap();
        let rap = faire(&racine, "compacter", &ligne(&d), 1_000.0, jamais).expect("compacter");
        assert_eq!(r::enveloppe("compacter", &ligne(&d), &Ok(rap.clone())).code_sortie, Code::Succes);
        assert_eq!(rap.captures[0]["retires"], json!(0));
        assert!(!std::fs::read_to_string(racine.join(&m.id).join("capture.har")).unwrap().contains("livré"));
        assert!(racine.join(&m.id).join("LISEZMOI.md").exists(), "le dossier lisible refait");
        let d = a(&["api", "effacer", "colis"]).unwrap();
        let rap = faire(&racine, "effacer", &ligne(&d), 1_000.0, jamais);
        assert_eq!(r::enveloppe("effacer", &ligne(&d), &rap).code_sortie, Code::Usage, "un appel gardé en dépend");
        assert!(racine.join(&m.id).exists());
        let d = a(&["api", "effacer", "colis", "--avec-appels"]).unwrap();
        let mut oublies = vec![];
        let rap = faire(&racine, "effacer", &ligne(&d), 1_000.0, |nom| {
            oublies.push(nom.to_string());
            std::fs::remove_file(racine.join("appels").join(format!("{nom}.json"))).is_ok()
        });
        assert_eq!(oublies, vec!["colis".to_string()]);
        assert_eq!(r::enveloppe("effacer", &ligne(&d), &rap).code_sortie, Code::Succes);
        assert!(!racine.join(&m.id).exists());
        let d = a(&["api", "effacer", "--avant", "30j"]).unwrap();
        let rap = faire(&racine, "effacer", &ligne(&d), 1_000.0, jamais);
        let e = r::enveloppe("effacer", &ligne(&d), &rap);
        assert!(e.ok() && e.resume.contains("aucune capture"), "{e:?}");
        let _ = std::fs::remove_dir_all(&racine);
    }
}
