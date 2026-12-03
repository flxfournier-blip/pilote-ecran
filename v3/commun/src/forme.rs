//! La mise en forme TEXTE d'une enveloppe (01-conception § 2) :
//!
//! ```text
//! ✓ cliqué « Valider » (e12) — chemin : atspi (action « click ») — vérifié : boîte « Confirmation » apparue
//! ✗ « Envoyer » introuvable — chemin : devtools : pas de page · atspi : 0 correspondance · texte lu : 0
//!   → capture : /run/user/1000/pilote-ecran/ecran.png
//! ```
//!
//! Contrat (`cartes/05` § 5.1, n° 15-16) : un succès commence par `✓` et ne contient AUCUN `⛔` ; `⛔` est réservé
//! aux arrêts et refus de garde-fou (codes 3 et 4) ; tout autre échec commence par `✗`. La commande imprime un succès
//! sur stdout, un échec sur stderr ([`vers_stderr`]).

use crate::enveloppe::{Effet, Enveloppe, EtapeChemin, Livraison};

/// `✓`, `⛔` (STOP, réservé) ou `✗`.
pub fn symbole(e: &Enveloppe) -> &'static str {
    if e.ok() {
        "✓"
    } else if e.code_sortie.est_arret() {
        "⛔"
    } else {
        "✗"
    }
}

/// Une étape : « atspi (action « click ») » si elle a réussi, « atspi : pas encore écrit » sinon.
pub fn etape_texte(etape: &EtapeChemin) -> String {
    let nom = etape.barreau.nom();
    let raison = etape.raison.trim();
    if raison.is_empty() {
        nom.to_string()
    } else if etape.resultat.reussie() {
        format!("{nom} ({raison})")
    } else {
        format!("{nom} : {raison}")
    }
}

/// Le chemin complet, étapes séparées par « · ».
pub fn chemin_texte(chemin: &[EtapeChemin]) -> String {
    chemin
        .iter()
        .map(etape_texte)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Un échec part sur stderr (convention de l'outil actuel), un succès sur stdout.
pub fn vers_stderr(e: &Enveloppe) -> bool {
    !e.ok()
}

/// Une ligne sans retour à la ligne (un message multi-ligne casserait l'analyse « première ligne »).
fn une_ligne(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Le texte complet, sans retour à la ligne final.
pub fn texte(e: &Enveloppe) -> String {
    let mut premiere = format!("{} {}", symbole(e), une_ligne(&e.resume));
    if !e.chemin.is_empty() {
        premiere.push_str(" — chemin : ");
        premiere.push_str(&une_ligne(&chemin_texte(&e.chemin)));
    }
    let mut preuve_en_tete = false;
    if e.ok() {
        match e.effet {
            Effet::Verifie => match e.preuves.first() {
                Some(p) => {
                    premiere.push_str(" — vérifié : ");
                    premiere.push_str(&une_ligne(&p.detail));
                    preuve_en_tete = true;
                }
                None => premiere.push_str(" — vérifié"),
            },
            Effet::EnvoyeNonVerifie => premiere.push_str(" — non vérifié"),
            _ => {}
        }
    }
    let mut lignes = vec![premiere];
    for (i, p) in e.preuves.iter().enumerate() {
        if i == 0 && preuve_en_tete {
            continue;
        }
        lignes.push(format!(
            "  · {} : {}",
            une_ligne(&p.quoi),
            une_ligne(&p.detail)
        ));
    }
    for a in &e.apparus {
        let id = a.id.as_ref().map(|i| format!(" ({i})")).unwrap_or_default();
        lignes.push(format!(
            "  · apparu : {} « {} »{id}",
            une_ligne(&a.genre),
            une_ligne(&a.titre)
        ));
    }
    if !e.ok() && e.livraison == Livraison::PeutEtreEnvoye {
        lignes.push(
            "  ⚠ peut-être parti : ne refais pas ce geste sans avoir relu l'écran".to_string(),
        );
    }
    if let Some(s) = &e.suite {
        lignes.push(format!("  → {}", une_ligne(s)));
    }
    if let Some(c) = &e.capture {
        match &e.capture_repere {
            Some(r) => lignes.push(format!("  → capture : {c} ({r})")),
            None => lignes.push(format!("  → capture : {c}")),
        }
    }
    // `lire eN` : le texte brut après la première ligne (contrat F12 : `head -c 6000` sur stdout).
    if let Some(t) = &e.lu {
        lignes.push(t.clone());
    }
    lignes.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enveloppe::{Barreau, CibleVue, Code, Preuve, ResultatEtape};

    fn etape(b: Barreau, r: ResultatEtape, raison: &str) -> EtapeChemin {
        EtapeChemin {
            barreau: b,
            resultat: r,
            raison: raison.into(),
            livraison: None,
            effet: None,
        }
    }

    #[test]
    fn succes_verifie_comme_la_conception() {
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "cliqué « Valider » (e12)".into();
        e.cible = Some(CibleVue {
            reference: Some("e12".into()),
            nom: "Valider".into(),
            role: "bouton".into(),
            source: "atspi".into(),
        });
        e.livraison = Livraison::Envoye;
        e.effet = Effet::Verifie;
        e.code_sortie = Code::Succes;
        e.chemin = vec![etape(
            Barreau::A1Atspi,
            ResultatEtape::Reussi,
            "action « click »",
        )];
        e.preuves = vec![Preuve::new("apparu", "boîte « Confirmation » apparue")];
        assert_eq!(
            texte(&e),
            "✓ cliqué « Valider » (e12) — chemin : atspi (action « click ») — vérifié : boîte « Confirmation » apparue"
        );
        assert!(!vers_stderr(&e));
    }

    #[test]
    fn echec_avec_barreaux_vides() {
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "cliquer e12 : non fait, rien n'est parti".into();
        e.effet = Effet::SansEffetProbable;
        e.code_sortie = Code::Introuvable;
        e.chemin = vec![
            etape(
                Barreau::A1Atspi,
                ResultatEtape::NonEnvoye,
                "pas encore écrit",
            ),
            etape(
                Barreau::A3Physique,
                ResultatEtape::NonEnvoye,
                "pas encore écrit",
            ),
        ];
        e.suite = Some("rien n'est parti : tu peux réessayer".into());
        e.capture = Some("/tmp/x.png".into());
        let t = texte(&e);
        assert!(t.starts_with("✗ cliquer e12"), "{t}");
        assert!(
            t.contains("chemin : atspi : pas encore écrit · souris : pas encore écrit"),
            "{t}"
        );
        assert!(t.contains("\n  → rien n'est parti"), "{t}");
        assert!(t.ends_with("\n  → capture : /tmp/x.png"), "{t}");
        assert!(!t.contains('⛔'));
        assert!(vers_stderr(&e));
    }

    #[test]
    fn arret_porte_le_signe_d_arret_et_seulement_lui() {
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "ARRÊTÉ : [cadre] souris bougée par Félix".into();
        e.code_sortie = Code::Stop;
        assert!(texte(&e).starts_with("⛔ ARRÊTÉ"));
        e.code_sortie = Code::Reserve;
        assert!(texte(&e).starts_with("⛔ "));
        e.code_sortie = Code::Usage;
        assert!(texte(&e).starts_with("✗ "));
    }

    #[test]
    fn une_seule_premiere_ligne_meme_avec_un_message_multiligne() {
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "ligne un\n   ligne deux".into();
        let t = texte(&e);
        assert_eq!(t.lines().next(), Some("✗ ligne un ligne deux"));
    }

    #[test]
    fn peut_etre_parti_est_signale() {
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "cliquer e3 : peut-être parti".into();
        e.livraison = Livraison::PeutEtreEnvoye;
        e.effet = Effet::EnvoyeNonVerifie;
        e.code_sortie = Code::Introuvable;
        assert!(texte(&e).contains("⚠ peut-être parti"));
    }
}
