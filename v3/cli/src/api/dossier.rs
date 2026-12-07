//! Le dossier lisible des captures (lot L6 du 03/12/2026), côté commande Linux : `ecran api dossier [ID]`, et le
//! crochet qui le tient à jour après chaque réponse du service (arreter, garder, oublier, appeler, relancer, voir).
//!
//! Le texte (`LISEZMOI.md` de la capture, index et `client.py` à la racine des captures) et l'écriture (privée, d'un
//! coup, seulement si le contenu change) sont dans `ecran_commun::api::dossier` ; ici : la plateforme (`ecran`,
//! `python3`), la racine des captures (`super::racine`) et les sites à relancer à la main (`super::sites_manuels` :
//! jamais de fonction Python pour eux).

use std::path::Path;

use ecran_commun::api::dossier::{self as commun, Ecrits};
use ecran_commun::{Code, Effet, Enveloppe, Livraison, Preuve};
use serde_json::{json, Value};

use crate::navigateur::Demande;

/// `ecran api dossier [ID] [--json]` : `None` = pas ce sous-verbe.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    (quoi == "dossier").then(|| lire(reste, d))
}

fn lire(reste: &[String], d: &mut Demande) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    if reste.len() > 1 {
        return Err("api dossier [ID] : une seule capture (rien : la plus récente)".into());
    }
    let autre = !d.parametres.is_empty()
        || d.ecrire
        || d.valeurs
        || d.brut
        || d.remplacer
        || d.navigateur.is_some()
        || d.delai_s.is_some();
    if autre {
        return Err("api dossier [ID] [--json] : aucune autre option (rien n'est envoyé au site)".into());
    }
    d.capture = reste.first().cloned();
    Ok(())
}

/// `ecran api dossier [ID]`, entièrement ici (ni service, ni réservation : rien n'est envoyé au site ni à l'écran).
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || d.quoi.as_deref() != Some("dossier") {
        return None;
    }
    let racine = super::racine();
    let (e, donnees) = refaire(&racine, d.capture.as_deref());
    Some(imprimer(&e, donnees, d.json))
}

/// Refait le dossier de la capture visée (la plus récente sans motif), l'index et `client.py` ; l'enveloppe, et les
/// données de `--json`.
fn refaire(racine: &Path, motif: Option<&str>) -> (Enveloppe, Option<Value>) {
    let mut e = Enveloppe::pour("api");
    match commun::refaire(racine, commun::LINUX, &super::sites_manuels(), motif) {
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
            e.preuves = vec![Preuve::new("relu", "privés (0600), aucune valeur ni secret dedans")];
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
            (e, Some(donnees))
        }
        Err(raison) => {
            e.resume = format!("dossier lisible : {raison}");
            e.code_sortie = Code::Introuvable;
            e.effet = Effet::SansEffetProbable;
            e.suite = Some("`ecran api liste` pour les captures écrites".into());
            (e, None)
        }
    }
}

/// Le texte de l'enveloppe ; `--json` : l'enveloppe et ses données, comme le service les rend.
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

/// Le crochet d'après réponse : le dossier lisible tenu à jour (`commun::apres` dit quoi refaire). Après `arreter`,
/// `garder` et `oublier`, ses chemins sont dits (une preuve) ; un échec d'écriture est dit, sans changer le code de
/// sortie (l'action, elle, est faite).
pub fn apres(d: &Demande, e: &mut Enveloppe, brut: &mut Option<Value>) -> Option<i32> {
    let quoi = d.quoi.as_deref()?;
    let donnees = brut.as_ref()?.get("donnees")?.clone();
    let racine = super::racine();
    let r = commun::apres(&racine, commun::LINUX, &super::sites_manuels(), quoi, e.ok(), &donnees)?;
    let p = match r {
        Ok(ecrits) if matches!(quoi, "arreter" | "garder" | "oublier") => Preuve::new("dossier", chemins(&racine, &ecrits)),
        Ok(_) => return None,
        Err(raison) => Preuve::new("dossier", format!("⚠ LISEZMOI.md et client.py non refaits : {raison}")),
    };
    let dans_le_corps = brut.as_mut().and_then(|b| b.get_mut("preuves")).and_then(Value::as_array_mut);
    if let (Some(a), Ok(v)) = (dans_le_corps, serde_json::to_value(&p)) {
        a.push(v);
    }
    e.preuves.push(p);
    None
}

/// « …/ID/LISEZMOI.md · …/client.py ».
fn chemins(racine: &Path, e: &Ecrits) -> String {
    let l = e.chemin(commun::LISEZMOI).map(|c| c.display().to_string()).unwrap_or_default();
    format!("{l} · {}", racine.join(commun::CLIENT).display())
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
    fn la_ligne_dossier() {
        let d = a(&["api", "dossier"]).expect("dossier");
        assert_eq!((d.quoi.as_deref(), d.capture.as_deref()), (Some("dossier"), None));
        let d = a(&["api", "dossier", "20261203-214500", "--json"]).expect("dossier ID --json");
        assert_eq!(d.capture.as_deref(), Some("20261203-214500"));
        assert!(d.json);
        for l in [
            vec!["api", "dossier", "a", "b"],
            vec!["api", "dossier", "--toutes"],
            vec!["api", "dossier", "--param", "q=1"],
            vec!["api", "dossier", "--brut"],
            vec!["api", "dossier", "--navigateur", "9226"],
            vec!["api", "dossier", "--rendre"],
            vec!["api", "dossier", "--champ", "a"],
        ] {
            assert!(a(&l).is_err(), "{l:?}");
        }
        assert!(!crate::navigateur::agit(&a(&["api", "dossier"]).unwrap()), "rien n'est envoyé : aucune réservation");
    }

    /// Le crochet ne fait rien sans corps du service, ni pour un sous-verbe qui ne le concerne pas.
    #[test]
    fn crochet_sans_reponse() {
        let d = a(&["api", "liste"]).expect("liste");
        let mut e = Enveloppe::pour("api");
        assert_eq!(apres(&d, &mut e, &mut None), None);
        assert_eq!(apres(&d, &mut e, &mut Some(json!({"donnees": {"captures": []}}))), None);
        assert!(e.preuves.is_empty());
        assert_eq!(executer_local(&d), None);
    }
}
