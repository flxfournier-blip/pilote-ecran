//! La garde de GNOME Shell (03/12/2026).
//!
//! Le 12/11/2026, la v3 a fait planter GNOME Shell (signal 11) : la vue avait quitté le bureau du pilote, vidé de son
//! appli, et GNOME (bureaux dynamiques) l'avait retiré ; dès la seconde suivante, chaque relecture de l'arbre
//! d'accessibilité de GNOME Shell (toutes les 15 s) lui faisait écrire `g_object_ref: assertion 'G_IS_OBJECT
//! (object)' failed`, jusqu'au plantage quatre minutes plus tard. L'ancien `regard` relit le même arbre toutes les
//! 15 s depuis des semaines, sur un poste où aucun bureau n'est retiré : aucune assertion, aucun plantage (journal du
//! 01 au 03/12). Le danger est donc la relecture APRÈS le retrait d'un bureau.
//!
//! Règle : dès que le nombre de bureaux BAISSE, plus aucune lecture de l'arbre de GNOME Shell tant que ce GNOME
//! Shell vit. La barre du haut et le dock restent protégés par leur bande (`_NET_WORKAREA`) ; on les vise par un
//! point (`ecran chercher "Nom"` le donne, lu à l'image, puis `cliquer X Y --zone barre`). Un GNOME Shell relancé (autre fenêtre
//! `_NET_SUPPORTING_WM_CHECK`, c'est-à-dire un autre gestionnaire de fenêtres) repart propre. L'état est écrit dans
//! `shell-garde.json` (dossier d'état) : un service relancé ne l'oublie pas.
//!
//! Relecture finale du 04/12/2026 (C21) : la règle ne tenait que pour `lire_shell`. `/applis`, l'écoute du focus et la
//! veille interrogeaient encore GNOME Shell (nom, rôle, état, enfants) à chaque menu de la barre que l'utilisateur ouvrait.
//! Tout lecteur AT-SPI pose désormais LA même question avant de construire un proxy : [`interdit`] — « cet émetteur
//! est-il GNOME Shell pendant la suspension ? », jugé sur le pid de l'émetteur (demandé au bus, jamais à GNOME Shell).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::modele::maintenant;

/// Ce que la garde sait du GNOME Shell en cours.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Garde {
    /// La fenêtre `_NET_SUPPORTING_WM_CHECK` du gestionnaire de fenêtres (change quand GNOME Shell redémarre).
    pub wm: Option<u32>,
    /// Le dernier nombre de bureaux lu.
    pub bureaux: Option<u32>,
    /// Depuis quand la lecture de GNOME Shell est suspendue (secondes depuis 1970), et pourquoi.
    pub suspendue_depuis: Option<f64>,
    #[serde(default)]
    pub raison: String,
}

static GARDE: Mutex<Option<Garde>> = Mutex::new(None);

fn verrou() -> std::sync::MutexGuard<'static, Option<Garde>> {
    GARDE.lock().unwrap_or_else(|e| e.into_inner())
}

/// La lecture de l'arbre de GNOME Shell est-elle suspendue ? Rend la raison, à dire à l'agent.
pub fn suspendue() -> Option<String> {
    verrou().as_ref().and_then(|g| g.suspendue_depuis.map(|_| g.raison.clone()))
}

/// Le nom du processus `pid` (`/proc/PID/comm`).
fn nom_du_processus(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string())
}

/// [`interdit`], pur : sous suspension, un émetteur dont le processus est `gnome-shell` — ou dont le pid n'a pas pu
/// être lu (défaut fermé : on ne l'interroge pas) ; hors suspension, personne.
pub fn interdit_selon(g: &Garde, pid: Option<u32>, nom: impl Fn(u32) -> Option<String>) -> bool {
    g.suspendue_depuis.is_some() && pid.is_none_or(|p| nom(p).as_deref() == Some("gnome-shell"))
}

/// LA question de tout lecteur AT-SPI avant de toucher à un objet (arbre, `/applis`, focus, veille) : cet émetteur
/// (`pid` : celui de son nom de bus, demandé au bus) est-il GNOME Shell pendant la suspension ? Vrai : aucun appel
/// vers lui, pas même son nom ou son rôle.
pub fn interdit(pid: Option<u32>) -> bool {
    let g = verrou().clone();
    g.is_some_and(|g| interdit_selon(&g, pid, nom_du_processus))
}

/// Une observation : `wm` (fenêtre du gestionnaire), `bureaux` (leur nombre). Rend vrai si la garde vient de changer
/// (à écrire). Pure, pour les tests.
pub fn observer(g: &mut Garde, wm: Option<u32>, bureaux: Option<u32>, maintenant: f64, heure: &str) -> bool {
    let mut change = false;
    if wm.is_some() && g.wm != wm {
        // Un autre gestionnaire de fenêtres (GNOME Shell relancé, ou le premier vu) : son arbre est neuf.
        *g = Garde { wm, bureaux, suspendue_depuis: None, raison: String::new() };
        return true;
    }
    if let (Some(avant), Some(n)) = (g.bureaux, bureaux) {
        if n < avant && g.suspendue_depuis.is_none() {
            g.suspendue_depuis = Some(maintenant);
            g.raison = format!(
                "lecture de GNOME Shell suspendue depuis {heure} : un bureau a été retiré ({avant} → {n}) ; relire \
                 GNOME Shell à ce moment l'a fait planter le 12/11. Jusqu'à son redémarrage, la barre et le dock se \
                 visent par un point : `ecran chercher \"Nom\"` (texte lu à l'image) le donne, puis \
                 `ecran cliquer X Y --zone barre|dock`"
            );
            change = true;
        }
    }
    if bureaux.is_some() && g.bureaux != bureaux {
        g.bureaux = bureaux;
        change = true;
    }
    change
}

fn fichier(dossier: &Path) -> PathBuf {
    dossier.join("shell-garde.json")
}

fn charger(dossier: &Path) -> Garde {
    std::fs::read(fichier(dossier))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn ecrire(dossier: &Path, g: &Garde) {
    if let Ok(t) = serde_json::to_vec_pretty(g) {
        let p = fichier(dossier);
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

fn heure_locale() -> String {
    let h = crate::agir::gardes::horodatage_local(std::time::SystemTime::now());
    h.get(11..16).unwrap_or(&h).to_string()
}

/// Lit (`_NET_SUPPORTING_WM_CHECK`, `_NET_NUMBER_OF_DESKTOPS`) sur une connexion X à part.
fn lire(x: &crate::entrees::ConnexionX) -> Result<(Option<u32>, Option<u32>), String> {
    let wm = crate::x11::propriete_u32(x, x.racine, "_NET_SUPPORTING_WM_CHECK")?.first().copied();
    let (_, n) = crate::x11::bureaux(x)?;
    Ok((wm, n))
}

/// La veille de la garde : une lecture par seconde (deux propriétés de la racine, rien d'autre). Charge l'état écrit
/// au démarrage : un retrait de bureau vu avant un redémarrage du service compte encore, pour le même GNOME Shell.
pub async fn veiller(display: Option<String>, dossier: PathBuf) {
    *verrou() = Some(charger(&dossier));
    let Some(d) = display else { return };
    let mut x: Option<crate::entrees::ConnexionX> = None;
    loop {
        if x.is_none() {
            let d2 = d.clone();
            x = tokio::task::spawn_blocking(move || crate::entrees::ConnexionX::ouvrir(Some(&d2)).ok())
                .await
                .ok()
                .flatten();
        }
        if let Some(c) = x.take() {
            let r = tokio::task::spawn_blocking(move || {
                c.borner(Some(std::time::Instant::now() + Duration::from_secs(2)));
                let r = lire(&c);
                (c, r)
            })
            .await;
            let Ok((c, lu)) = r else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            match lu {
                Ok((wm, n)) => {
                    let ecrire_maintenant = {
                        let mut v = verrou();
                        let g = v.get_or_insert_with(Garde::default);
                        let avant = g.suspendue_depuis;
                        let change = observer(g, wm, n, maintenant(), &heure_locale());
                        if avant.is_none() && g.suspendue_depuis.is_some() {
                            eprintln!("[shell] {}", g.raison);
                        }
                        change.then(|| g.clone())
                    };
                    if let Some(g) = ecrire_maintenant {
                        ecrire(&dossier, &g);
                    }
                    x = Some(c);
                }
                // Connexion perdue : rouverte au tour suivant.
                Err(_) => x = None,
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_bureau_retire_suspend_la_lecture() {
        let mut g = Garde::default();
        assert!(observer(&mut g, Some(10), Some(2), 1.0, "22:00"));
        assert_eq!(g.suspendue_depuis, None);
        // Un bureau de plus (le bureau du pilote) : rien de suspendu.
        observer(&mut g, Some(10), Some(3), 2.0, "22:01");
        assert_eq!(g.suspendue_depuis, None);
        // Retiré : suspendu, avec la raison.
        assert!(observer(&mut g, Some(10), Some(2), 3.0, "22:02"));
        assert_eq!(g.suspendue_depuis, Some(3.0));
        assert!(g.raison.contains("22:02") && g.raison.contains("3 → 2"), "{}", g.raison);
        // Il le reste, même si un bureau revient.
        observer(&mut g, Some(10), Some(3), 4.0, "22:03");
        assert_eq!(g.suspendue_depuis, Some(3.0));
        // GNOME Shell relancé (autre fenêtre du gestionnaire) : arbre neuf, lecture permise.
        assert!(observer(&mut g, Some(11), Some(2), 5.0, "22:04"));
        assert_eq!(g.suspendue_depuis, None);
        assert_eq!(g.bureaux, Some(2));
    }

    /// Relecture finale du 04/12 (C21) : la question unique des lecteurs AT-SPI.
    #[test]
    fn gnome_shell_interdit_pendant_la_suspension() {
        let nom = |p: u32| match p {
            4242 => Some("gnome-shell".to_string()),
            77 => Some("gnome-text-edit".to_string()),
            _ => None,
        };
        let mut g = Garde::default();
        observer(&mut g, Some(10), Some(3), 1.0, "22:00");
        assert!(!interdit_selon(&g, Some(4242), nom), "hors suspension : GNOME Shell se lit");
        assert!(!interdit_selon(&g, None, nom));
        observer(&mut g, Some(10), Some(2), 2.0, "22:01");
        assert!(g.suspendue_depuis.is_some());
        assert!(interdit_selon(&g, Some(4242), nom), "sous suspension : aucun appel vers GNOME Shell");
        assert!(!interdit_selon(&g, Some(77), nom), "une application ordinaire reste lue");
        assert!(!interdit_selon(&g, Some(5), nom), "un processus au nom illisible n'est pas GNOME Shell");
        assert!(interdit_selon(&g, None, nom), "émetteur au pid inconnu : défaut fermé");
        // GNOME Shell relancé (autre `_NET_SUPPORTING_WM_CHECK`) : son arbre est neuf, il se lit de nouveau.
        observer(&mut g, Some(11), Some(2), 3.0, "22:02");
        assert!(!interdit_selon(&g, Some(4242), nom));
        // Le vrai `/proc` : ce processus d'essai n'est pas GNOME Shell.
        assert_ne!(nom_du_processus(std::process::id()).as_deref(), Some("gnome-shell"));
        assert_eq!(nom_du_processus(u32::MAX), None);
    }

    #[test]
    fn rien_lu_rien_ne_change() {
        let mut g = Garde { wm: Some(1), bureaux: Some(2), ..Default::default() };
        assert!(!observer(&mut g, None, None, 1.0, "22:00"));
        assert_eq!(g.suspendue_depuis, None);
    }

    #[test]
    fn ecrit_puis_relu() {
        let d = tempfile::tempdir().unwrap();
        let g = Garde { wm: Some(7), bureaux: Some(2), suspendue_depuis: Some(5.0), raison: "x".into() };
        ecrire(d.path(), &g);
        assert_eq!(charger(d.path()), g);
    }
}
