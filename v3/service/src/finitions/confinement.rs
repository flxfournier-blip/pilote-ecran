//! Le confinement du service (défaut 1 de l'essai réel du 11/11/2026).
//!
//! Lancé depuis le terminal d'un agent (VS Code installé en snap), le service hérite du profil AppArmor
//! `snap.code.code` : le bus d'accessibilité du poste lui refuse alors ses appels (« An AppArmor policy prevents this
//! sender from sending this message… ») et l'écran paraît vide. Invisible au banc (bus privé). Le service lit donc
//! son profil au démarrage (`/proc/self/attr/current`), le dit dans `/sante` et au journal, et quand AT-SPI rend un
//! refus d'accès, le message nomme la cause et le remède : le lancer par systemd (`pilote-ecran.service`).

use std::sync::OnceLock;

use serde::Serialize;

/// Le profil AppArmor du processus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Confinement {
    /// `unconfined`, `snap.code.code`… ; `inconnu` si le noyau ne le dit pas (AppArmor absent).
    pub profil: String,
    /// `enforce`, `complain`… quand le noyau le précise.
    pub mode: Option<String>,
    /// Vrai pour tout profil autre que `unconfined` (même en mode `complain` : le bus D-Bus refuse quand même).
    pub confine: bool,
    /// Ce qu'il faut faire, quand le service est confiné.
    pub conseil: Option<String>,
}

/// Le remède, dit partout de la même façon.
pub const REMEDE: &str =
    "lance-moi par systemd (`systemctl --user start pilote-ecran`), pas depuis ce terminal";

/// Lit `/proc/self/attr/current` tel que le noyau l'écrit : `unconfined`, ou `profil (mode)`.
pub fn analyser(brut: &str) -> Confinement {
    let t = brut.trim().trim_matches(char::from(0)).trim();
    if t.is_empty() {
        return Confinement {
            profil: "inconnu".into(),
            mode: None,
            confine: false,
            conseil: None,
        };
    }
    let (profil, mode) = match t.rsplit_once(" (") {
        Some((p, m)) if m.ends_with(')') => (p.trim(), Some(m.trim_end_matches(')').trim().to_string())),
        _ => (t, None),
    };
    let confine = profil != "unconfined";
    Confinement {
        profil: profil.to_string(),
        mode,
        confine,
        conseil: confine.then(|| {
            format!(
                "service lancé sous le profil AppArmor « {profil} » (terminal confiné) : le bus d'accessibilité du \
                 poste peut refuser ses lectures — {REMEDE}"
            )
        }),
    }
}

/// Le confinement du processus, lu une fois.
pub fn courant() -> &'static Confinement {
    static C: OnceLock<Confinement> = OnceLock::new();
    C.get_or_init(|| analyser(&std::fs::read_to_string("/proc/self/attr/current").unwrap_or_default()))
}

/// Une erreur parle-t-elle d'un refus d'accès du bus (AppArmor) ?
pub fn est_refus_d_acces(erreur: &str) -> bool {
    let e = erreur.to_lowercase();
    e.contains("accessdenied") || e.contains("apparmor") || e.contains("access denied")
}

/// Ajoute la cause à un message d'erreur qui parle d'un refus d'accès (sinon le rend tel quel).
pub fn nommer_la_cause_avec(erreur: String, c: &Confinement) -> String {
    if !est_refus_d_acces(&erreur) || erreur.contains("CAUSE :") {
        return erreur;
    }
    if c.confine {
        format!(
            "{erreur} — CAUSE : le service tourne sous le profil AppArmor « {} » (lancé depuis un terminal confiné, \
             pas par systemd) ; {REMEDE}",
            c.profil
        )
    } else {
        format!(
            "{erreur} — CAUSE : accès refusé par le bus (AppArmor), alors que le service n'est pas confiné (profil \
             « {} ») : c'est l'application visée ou le bus qui l'est",
            c.profil
        )
    }
}

/// Idem, avec le confinement du processus.
pub fn nommer_la_cause(erreur: String) -> String {
    nommer_la_cause_avec(erreur, courant())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profils_du_noyau() {
        let c = analyser("unconfined\n");
        assert_eq!((c.profil.as_str(), c.confine, c.mode.clone()), ("unconfined", false, None));
        assert!(c.conseil.is_none());
        // Le cas de l'essai réel : terminal de VS Code (snap).
        let c = analyser("snap.code.code (complain)\n");
        assert_eq!(c.profil, "snap.code.code");
        assert_eq!(c.mode.as_deref(), Some("complain"));
        assert!(c.confine, "complain confine aussi : le bus D-Bus refuse quand même");
        let conseil = c.conseil.expect("conseil");
        assert!(conseil.contains("snap.code.code") && conseil.contains("systemd"), "{conseil}");
        let c = analyser("firefox (enforce)");
        assert_eq!((c.profil.as_str(), c.mode.as_deref(), c.confine), ("firefox", Some("enforce"), true));
        // AppArmor absent : rien d'affirmé.
        let c = analyser("");
        assert_eq!((c.profil.as_str(), c.confine), ("inconnu", false));
    }

    /// Défaut 1 : « AT-SPI refusé » doit dire POURQUOI et QUOI FAIRE.
    #[test]
    fn un_refus_d_acces_nomme_la_cause() {
        let confine = analyser("snap.code.code (complain)");
        let brut = ":1.42 : cache : org.freedesktop.DBus.Error.AccessDenied: An AppArmor policy prevents this sender";
        let m = nommer_la_cause_avec(brut.to_string(), &confine);
        assert!(m.starts_with(brut), "{m}");
        assert!(m.contains("CAUSE : le service tourne sous le profil AppArmor « snap.code.code »"), "{m}");
        assert!(m.contains("systemctl --user start pilote-ecran"), "{m}");
        // Jamais deux fois.
        assert_eq!(nommer_la_cause_avec(m.clone(), &confine), m);
        // Une autre erreur n'est pas touchée.
        let autre = "cache : délai dépassé".to_string();
        assert_eq!(nommer_la_cause_avec(autre.clone(), &confine), autre);
        // Service non confiné : la cause est ailleurs, et on le dit.
        let libre = analyser("unconfined");
        let m = nommer_la_cause_avec(brut.to_string(), &libre);
        assert!(m.contains("n'est pas confiné"), "{m}");
    }
}
