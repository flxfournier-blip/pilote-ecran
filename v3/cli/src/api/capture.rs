//! `ecran api capturer --site` côté commande (lot L2) : ce que la commande juge avant d'envoyer la ligne au service.
//!
//! La forme des motifs (hôte et sous-domaines, `hôte:port`, `https://origine` ; 5 au plus) est lue par
//! `navigateur::analyser` (`commun::api::sites`) ; `--site` ne va qu'avec `capturer` (`SERVIES`, mod.rs). Ici : un nom
//! seul sans point ni port (`fr`) désignerait tout un domaine — refusé. Le service applique le filtre, garde le site de
//! l'onglet actif quand `--site` manque, et refuse un site de santé (sa liste est la sienne).

use crate::navigateur::Demande;

/// `--site` : chaque motif désigne un site, pas tout un domaine de premier niveau.
pub fn valider(d: &Demande) -> Result<(), String> {
    if d.sites.is_empty() {
        return Ok(());
    }
    ecran_commun::api::caviardage::valider_sites(&d.sites)
}

#[cfg(test)]
mod tests {
    use crate::navigateur::analyser;

    fn a(s: &[&str]) -> Result<crate::navigateur::Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser(&v[0], &v[1..])
    }

    #[test]
    fn site_avec_capturer_seulement() {
        // (le compte d'un tiers du foyer est refusé par le service : jamais un exemple de capture)
        let d = a(&["api", "capturer", "colis", "--site", "Suivi.Exemple.fr", "--site", "http://127.0.0.1:8123"]).expect("--site");
        assert_eq!(d.sites, vec!["suivi.exemple.fr".to_string(), "http://127.0.0.1:8123".into()]);
        assert!(a(&["api", "capturer", "--site", "localhost:8080"]).is_ok());
        let e = a(&["api", "relancer", "x", "--site", "exemple.fr"]).expect_err("relancer");
        assert_eq!(e, "--site va avec `api capturer`");
        assert_eq!(a(&["api", "voir", "--site", "exemple.fr"]).expect_err("voir"), "--site va avec `api capturer`");
        let e = a(&["api", "capturer", "--site", "fr"]).expect_err("tout un domaine");
        assert!(e.contains("tout un domaine"), "{e}");
        assert!(a(&["api", "capturer", "--site", "localhost"]).is_ok());
    }
}
