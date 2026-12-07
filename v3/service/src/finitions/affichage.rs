//! L'affichage X11 vivant, retrouvé au démarrage du service quand c'est l'unité systemd qui le lance.
//!
//! Le numéro de l'affichage change quand la session graphique redémarre (08/11/2026 : `:0` → `:1` après une coupure ;
//! `regard` et `veille` ont tourné 3 h 30 sur « Connection refused » avec un DISPLAY hérité). L'unité
//! `pilote-ecran.service` pose donc `ECRAN_AFFICHAGE=vivant` : le service reprend alors la logique de
//! `commun.affichage()` de l'ancien outil — DISPLAY s'il a encore sa prise `/tmp/.X11-unix/X<n>`, sinon la prise la
//! plus récente de l'utilisateur — et celle de son `XAUTHORITY` (variable, sinon GDM, sinon `~/.Xauthority`).
//!
//! Sans `ECRAN_AFFICHAGE=vivant` (lancement à la main, banc d'essai), la règle S1 reste entière : DISPLAY fait foi,
//! jamais remplacé. Et jamais en essai : un banc n'a pas de prise dans `/tmp/.X11-unix` (prise abstraite seulement),
//! la « plus récente » serait l'écran réel.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

/// Le dossier des prises X11 locales.
pub const PRISES: &str = "/tmp/.X11-unix";

/// L'affichage vivant (`commun.affichage`) : `display` s'il est distant ou s'il a encore sa prise ; sinon la prise la
/// plus récente appartenant à `uid` ; sinon `display` tel quel ; `None` si rien n'est connu (jamais « :0 » inventé).
pub fn affichage_vivant(display: Option<&str>, prises: &Path, uid: u32) -> Option<String> {
    let d = display.map(str::trim).filter(|d| !d.is_empty());
    if let Some(d) = d {
        if !d.starts_with(':') {
            return Some(d.to_string());
        }
        let n = d[1..].split('.').next().unwrap_or("");
        if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && prises.join(format!("X{n}")).exists() {
            return Some(d.to_string());
        }
    }
    let mut vivantes: Vec<(SystemTime, u32)> = vec![];
    if let Ok(liste) = std::fs::read_dir(prises) {
        for e in liste.flatten() {
            let nom = e.file_name().to_string_lossy().to_string();
            let Some(n) = nom.strip_prefix('X').and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if let Ok(m) = e.metadata() {
                if m.uid() == uid {
                    vivantes.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), n));
                }
            }
        }
    }
    vivantes
        .into_iter()
        .max()
        .map(|(_, n)| format!(":{n}"))
        .or_else(|| d.map(str::to_string))
}

/// `XAUTHORITY` (`ecran.py:XAUTH`) : la variable si elle est posée, sinon le fichier de GDM, sinon `~/.Xauthority`.
pub fn xauthority(variable: Option<&str>, gdm: &Path, maison: &str) -> String {
    if let Some(x) = variable.map(str::trim).filter(|x| !x.is_empty()) {
        return x.to_string();
    }
    if gdm.exists() {
        return gdm.to_string_lossy().to_string();
    }
    format!("{maison}/.Xauthority")
}

/// Ce que [`preparer`] a décidé (pour le journal de démarrage).
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// `ECRAN_AFFICHAGE` absent : DISPLAY tel quel.
    Inchange,
    /// Affichage vivant retenu (et l'ancien DISPLAY s'il a été remplacé).
    Vivant { display: String, remplace: Option<String> },
    /// Demandé mais refusé (essai) ou impossible (aucune prise).
    Refuse(String),
}

/// À appeler AVANT tout fil d'exécution (les variables d'environnement se changent alors sans risque) : applique
/// `ECRAN_AFFICHAGE=vivant` sur le poste réel seulement.
pub fn preparer() -> Decision {
    let demande = std::env::var("ECRAN_AFFICHAGE").unwrap_or_default();
    if demande.trim() != "vivant" {
        return Decision::Inchange;
    }
    if !crate::agir::gardes::Dossiers::depuis_env().est_reel() {
        return Decision::Refuse(
            "ECRAN_AFFICHAGE=vivant ignoré en essai (PILOTE_ETAT détourné) : DISPLAY fait foi".into(),
        );
    }
    let uid = crate::agir::gardes::uid();
    let avant = std::env::var("DISPLAY").ok().filter(|d| !d.trim().is_empty());
    let Some(display) = affichage_vivant(avant.as_deref(), Path::new(PRISES), uid) else {
        return Decision::Refuse(format!("aucune prise X11 de l'utilisateur dans {PRISES} : pas d'affichage"));
    };
    let xauth = xauthority(
        std::env::var("XAUTHORITY").ok().as_deref(),
        Path::new(&format!("/run/user/{uid}/gdm/Xauthority")),
        &std::env::var("HOME").unwrap_or_default(),
    );
    // Un seul fil à cet instant (appelé en tête de `main`, avant le moteur tokio).
    std::env::set_var("DISPLAY", &display);
    std::env::set_var("XAUTHORITY", xauth);
    let remplace = avant.filter(|a| *a != display);
    Decision::Vivant { display, remplace }
}

/// Au-delà de ce temps sans X11, un service lancé avec `ECRAN_AFFICHAGE=vivant` s'arrête pour être relancé.
pub const PERTE_MAX_S: f64 = 30.0;
/// Code de sortie « réessaie plus tard » (EX_TEMPFAIL) : systemd relance, l'affichage vivant est retrouvé.
pub const CODE_AFFICHAGE_PERDU: i32 = 75;

/// Depuis quand X11 est injoignable (0 : il répond).
static PERDU_DEPUIS: std::sync::Mutex<f64> = std::sync::Mutex::new(0.0);

/// Faut-il s'arrêter pour retrouver l'affichage ? Seulement en mode vivant, après [`PERTE_MAX_S`] d'erreurs X11
/// sans aucun événement entre-temps.
pub fn doit_relancer(vivant: bool, perdu_depuis: f64, maintenant: f64) -> bool {
    vivant && perdu_depuis > 0.0 && maintenant - perdu_depuis >= PERTE_MAX_S
}

/// Un événement X11 est arrivé : l'affichage répond.
pub fn x11_repond() {
    *PERDU_DEPUIS.lock().unwrap_or_else(|e| e.into_inner()) = 0.0;
}

/// Une erreur du fil X11 (connexion refusée, coupée) : rend vrai s'il faut arrêter le service pour que systemd le
/// relance avec l'affichage vivant (la session graphique a pu redémarrer sur un autre numéro).
pub fn x11_en_erreur(vivant: bool, maintenant: f64) -> bool {
    let mut d = PERDU_DEPUIS.lock().unwrap_or_else(|e| e.into_inner());
    if *d == 0.0 {
        *d = maintenant;
    }
    doit_relancer(vivant, *d, maintenant)
}

/// Le service a-t-il été lancé en mode « affichage vivant » (unité systemd), sur le poste réel ?
pub fn mode_vivant(essai: bool) -> bool {
    !essai && std::env::var("ECRAN_AFFICHAGE").map(|v| v.trim() == "vivant").unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid() -> u32 {
        crate::agir::gardes::uid()
    }

    /// La logique de `commun.affichage()`, cas par cas (dont la coupure du 08/11 : DISPLAY=:0 hérité, session sur :1).
    #[test]
    fn affichage_vivant_comme_l_ancien_outil() {
        let t = tempfile::tempdir().expect("tmp");
        let p = t.path();
        // Aucune prise : DISPLAY tel quel, et rien d'inventé sans DISPLAY.
        assert_eq!(affichage_vivant(Some(":0"), p, uid()), Some(":0".into()));
        assert_eq!(affichage_vivant(None, p, uid()), None);
        std::fs::write(p.join("X1"), "").expect("X1");
        // DISPLAY mort (:0 sans prise) : la prise vivante de l'utilisateur.
        assert_eq!(affichage_vivant(Some(":0"), p, uid()), Some(":1".into()));
        assert_eq!(affichage_vivant(None, p, uid()), Some(":1".into()));
        assert_eq!(affichage_vivant(Some("  "), p, uid()), Some(":1".into()));
        // DISPLAY vivant : gardé tel quel, numéro d'écran compris.
        assert_eq!(affichage_vivant(Some(":1.0"), p, uid()), Some(":1.0".into()));
        // Un affichage distant n'est pas jugé.
        assert_eq!(affichage_vivant(Some("hote:10.0"), p, uid()), Some("hote:10.0".into()));
        // Deux prises : la plus récente.
        std::fs::write(p.join("X0"), "").expect("X0");
        let vieux = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(p.join("X0"))
            .and_then(|f| f.set_modified(vieux))
            .expect("date");
        assert_eq!(affichage_vivant(Some(":7"), p, uid()), Some(":1".into()));
        // Les prises d'un autre utilisateur ne comptent pas ; les fichiers qui ne sont pas des prises non plus.
        std::fs::write(p.join("Xabc"), "").expect("Xabc");
        assert_eq!(affichage_vivant(Some(":7"), p, uid() + 1), Some(":7".into()));
    }

    /// Affichage perdu : le service ne s'arrête que lancé par l'unité (mode vivant), après 30 s sans X11.
    #[test]
    fn arret_pour_retrouver_l_affichage_seulement_en_mode_vivant() {
        assert!(!doit_relancer(true, 0.0, 1000.0), "X11 répond");
        assert!(!doit_relancer(true, 1000.0, 1010.0), "10 s : on attend encore");
        assert!(doit_relancer(true, 1000.0, 1030.0));
        assert!(!doit_relancer(false, 1000.0, 5000.0), "lancé à la main ou dans un banc : jamais");
        assert!(!mode_vivant(true), "jamais en essai");
    }

    #[test]
    fn xauthority_variable_puis_gdm_puis_maison() {
        let t = tempfile::tempdir().expect("tmp");
        let gdm = t.path().join("Xauthority");
        assert_eq!(xauthority(Some("/x/auth"), &gdm, "/maison/f"), "/x/auth");
        assert_eq!(xauthority(Some(" "), &gdm, "/maison/f"), "/maison/f/.Xauthority");
        std::fs::write(&gdm, "").expect("gdm");
        assert_eq!(xauthority(None, &gdm, "/maison/f"), gdm.to_string_lossy());
    }
}
