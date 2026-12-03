//! Les gestes : tout ce qu'une personne fait sur un écran, en un vocabulaire fermé.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::cible::Cible;

/// Bouton de la souris.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bouton {
    #[default]
    Gauche,
    Milieu,
    Droit,
}

/// Un texte à saisir (`taper`, `remplir`).
///
/// Jamais affiché : `Debug` ne montre que sa longueur, pour qu'aucun `{:?}` ne fasse fuir un secret dans un journal.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Saisie {
    /// Le texte lui-même (argument de la commande, ou entrée standard déjà lue par la commande).
    Texte(String),
    /// « Lis-le sur l'entrée standard » : la COMMANDE le remplace par [`Saisie::Texte`] avant d'appeler le service ;
    /// le service refuse une `Stdin` qui lui arriverait (il n'a pas l'entrée standard de l'appelant).
    Stdin,
}

impl Saisie {
    /// Nombre de caractères (pas d'octets), `None` tant que l'entrée standard n'est pas lue.
    pub fn longueur(&self) -> Option<usize> {
        match self {
            Saisie::Texte(t) => Some(t.chars().count()),
            Saisie::Stdin => None,
        }
    }

    /// Le texte, s'il est connu.
    pub fn texte(&self) -> Option<&str> {
        match self {
            Saisie::Texte(t) => Some(t),
            Saisie::Stdin => None,
        }
    }
}

impl fmt::Debug for Saisie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Saisie::Texte(t) => write!(f, "Texte(<{} caractère(s)>)", t.chars().count()),
            Saisie::Stdin => write!(f, "Stdin"),
        }
    }
}

/// Comment `remplir` traite le contenu déjà présent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeRemplir {
    /// Le champ contient exactement la valeur après le geste (état absolu : idempotent).
    #[default]
    Remplacer,
    /// La valeur s'ajoute à la fin (NON idempotent : refaire double le texte).
    Ajouter,
    /// Le champ est vidé (la valeur est ignorée).
    Vider,
}

/// Sens du défilement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sens {
    Haut,
    #[default]
    Bas,
    Gauche,
    Droite,
}

fn un() -> u8 {
    1
}
/// Crans de molette par défaut (`ecran.py:cmd_defiler`).
fn cinq() -> u32 {
    5
}
fn dix() -> f64 {
    10.0
}

/// Ce que l'agent demande de faire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verbe", rename_all = "snake_case")]
pub enum Geste {
    /// `cliquer` (`--double` : nombre 2, `--triple` : 3, `--droit`, `--milieu`).
    Cliquer {
        #[serde(default)]
        bouton: Bouton,
        #[serde(default = "un")]
        nombre: u8,
    },
    /// `survoler` (ancien `souris X Y | eN`) : amener le pointeur sans cliquer.
    Survoler,
    /// `taper "texte"` / `taper --stdin` : frappe dans la cible, ou dans la fenêtre de travail sans cible.
    Taper {
        texte: Saisie,
    },
    /// `touche K [K…]` : noms xdotool (`Return`, `ctrl+l`, `alt+F4`…).
    Touche {
        combos: Vec<String>,
    },
    /// `remplir eN "valeur"` (et `vider eN` = mode `Vider`) ; `secret` : jamais affiché, jamais journalisé,
    /// vérifié par la longueur seulement.
    Remplir {
        valeur: Saisie,
        #[serde(default)]
        secret: bool,
        #[serde(default)]
        mode: ModeRemplir,
        #[serde(default)]
        multiligne: bool,
    },
    Cocher,
    Decocher,
    /// `choisir eN "option"` : une liste native ou maison.
    Choisir {
        option: String,
    },
    /// `regler eN 85` : curseur, compteur.
    Regler {
        valeur: f64,
    },
    /// `defiler bas [N] [--a X Y | eN]` (N : 5 par défaut, 1 à 50).
    Defiler {
        sens: Sens,
        #[serde(default = "cinq")]
        quantite: u32,
    },
    /// `glisser eN eM` ou `glisser eN X Y`.
    Glisser {
        vers: Cible,
    },
    /// `montrer eN` : amener un élément hors vue à l'écran.
    Montrer,
    /// `lire eN` : le texte complet d'un élément (lecture, permise sous STOP).
    Lire,
    /// `attendre S`, `attendre --texte "…"`, `attendre --disparu "…"` (lecture, permise sous STOP).
    Attendre {
        #[serde(default)]
        texte: Option<String>,
        #[serde(default)]
        disparu: bool,
        #[serde(default = "dix")]
        delai_s: f64,
    },
}

impl Geste {
    /// Le verbe, tel que l'agent le tape.
    pub fn verbe(&self) -> &'static str {
        match self {
            Geste::Cliquer { .. } => "cliquer",
            Geste::Survoler => "survoler",
            Geste::Taper { .. } => "taper",
            Geste::Touche { .. } => "touche",
            Geste::Remplir {
                mode: ModeRemplir::Vider,
                ..
            } => "vider",
            Geste::Remplir { .. } => "remplir",
            Geste::Cocher => "cocher",
            Geste::Decocher => "decocher",
            Geste::Choisir { .. } => "choisir",
            Geste::Regler { .. } => "regler",
            Geste::Defiler { .. } => "defiler",
            Geste::Glisser { .. } => "glisser",
            Geste::Montrer => "montrer",
            Geste::Lire => "lire",
            Geste::Attendre { .. } => "attendre",
        }
    }

    /// Le participe passé de la première ligne d'un succès (« ✓ cliqué « Valider » (e12) »).
    pub fn participe(&self) -> &'static str {
        match self {
            Geste::Cliquer { nombre: 2, .. } => "double-cliqué",
            Geste::Cliquer { nombre: 3, .. } => "triple-cliqué",
            Geste::Cliquer {
                bouton: Bouton::Droit,
                ..
            } => "cliqué (droit)",
            Geste::Cliquer {
                bouton: Bouton::Milieu,
                ..
            } => "cliqué (milieu)",
            Geste::Cliquer { .. } => "cliqué",
            Geste::Survoler => "survolé",
            Geste::Taper { .. } => "tapé",
            Geste::Touche { .. } => "touche envoyée",
            Geste::Remplir {
                mode: ModeRemplir::Vider,
                ..
            } => "vidé",
            Geste::Remplir {
                mode: ModeRemplir::Ajouter,
                ..
            } => "complété",
            Geste::Remplir { .. } => "rempli",
            Geste::Cocher => "coché",
            Geste::Decocher => "décoché",
            Geste::Choisir { .. } => "choisi",
            Geste::Regler { .. } => "réglé",
            Geste::Defiler { .. } => "défilé",
            Geste::Glisser { .. } => "glissé",
            Geste::Montrer => "montré",
            Geste::Lire => "lu",
            Geste::Attendre { .. } => "vu",
        }
    }

    /// Geste à état absolu : le refaire ne change rien s'il a déjà pris effet. Seuls ceux-là autorisent la descente
    /// « envoyé, relu inchangé » (01-conception § 2 bis, point 1 : cocher, décocher, remplir en remplacement, choisir,
    /// régler — JAMAIS cliquer, taper, touche, glisser, défiler).
    pub fn idempotent(&self) -> bool {
        matches!(
            self,
            Geste::Cocher
                | Geste::Decocher
                | Geste::Choisir { .. }
                | Geste::Regler { .. }
                | Geste::Remplir {
                    mode: ModeRemplir::Remplacer | ModeRemplir::Vider,
                    ..
                }
        )
    }

    /// Geste dont le succès ne se déclare que sur une RELECTURE CONFORME (« ✓ = relu conforme ; code 2 = ce qui est
    /// réellement affiché », contrat d'AGENTS.md et de l'ancien `cmd_remplir`) : remplir, vider, cocher, décocher,
    /// choisir, régler. Envoyé sans relecture conforme = code 2, « relis avant de continuer ».
    pub fn exige_relecture(&self) -> bool {
        matches!(
            self,
            Geste::Remplir { .. }
                | Geste::Cocher
                | Geste::Decocher
                | Geste::Choisir { .. }
                | Geste::Regler { .. }
        )
    }

    /// Lecture pure : rien n'est envoyé à l'application, permise sous STOP et sans réservation.
    pub fn est_lecture(&self) -> bool {
        matches!(self, Geste::Lire | Geste::Attendre { .. })
    }

    /// Le geste a-t-il besoin d'une cible ? (`taper` et `touche` vont, sans cible, dans la fenêtre de travail ;
    /// `attendre` sans cible attend sur l'écran entier.)
    pub fn exige_cible(&self) -> bool {
        !matches!(
            self,
            Geste::Taper { .. }
                | Geste::Touche { .. }
                | Geste::Attendre { .. }
                | Geste::Defiler { .. }
        )
    }

    /// Une valeur secrète est-elle en jeu ?
    pub fn secret(&self) -> bool {
        matches!(self, Geste::Remplir { secret: true, .. })
    }

    /// La saisie portée par le geste, s'il y en a une.
    pub fn saisie(&self) -> Option<&Saisie> {
        match self {
            Geste::Taper { texte } => Some(texte),
            Geste::Remplir { valeur, .. } => Some(valeur),
            _ => None,
        }
    }

    /// La saisie, modifiable (la commande y remplace `Stdin` par le texte lu).
    pub fn saisie_mut(&mut self) -> Option<&mut Saisie> {
        match self {
            Geste::Taper { texte } => Some(texte),
            Geste::Remplir { valeur, .. } => Some(valeur),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_ne_montre_jamais_la_saisie() {
        let g = Geste::Remplir {
            valeur: Saisie::Texte("motdepasse-tres-secret".into()),
            secret: true,
            mode: ModeRemplir::Remplacer,
            multiligne: false,
        };
        let d = format!("{g:?}");
        assert!(!d.contains("secret-"), "{d}");
        assert!(d.contains("22 caractère"), "{d}");
    }

    #[test]
    fn idempotence_restreinte_aux_etats_absolus() {
        assert!(Geste::Cocher.idempotent());
        assert!(Geste::Choisir { option: "x".into() }.idempotent());
        let remplacer = Geste::Remplir {
            valeur: Saisie::Texte("a".into()),
            secret: false,
            mode: ModeRemplir::Remplacer,
            multiligne: false,
        };
        assert!(remplacer.idempotent());
        let ajouter = Geste::Remplir {
            valeur: Saisie::Texte("a".into()),
            secret: false,
            mode: ModeRemplir::Ajouter,
            multiligne: false,
        };
        assert!(!ajouter.idempotent());
        for g in [
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 1,
            },
            Geste::Taper {
                texte: Saisie::Texte("a".into()),
            },
            Geste::Touche {
                combos: vec!["Return".into()],
            },
            Geste::Defiler {
                sens: Sens::Bas,
                quantite: 3,
            },
            Geste::Glisser {
                vers: Cible::Point { x: 1, y: 2 },
            },
            Geste::Survoler,
            Geste::Montrer,
        ] {
            assert!(!g.idempotent(), "{g:?}");
        }
    }

    #[test]
    fn json_du_geste() {
        let g: Geste = serde_json::from_str(r#"{"verbe":"cliquer"}"#).expect("cliquer par défaut");
        assert_eq!(
            g,
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 1
            }
        );
        let g = Geste::Taper {
            texte: Saisie::Stdin,
        };
        let s = serde_json::to_string(&g).expect("sérialisable");
        assert_eq!(s, r#"{"verbe":"taper","texte":"stdin"}"#);
        let g: Geste = serde_json::from_str(
            r#"{"verbe":"remplir","valeur":{"texte":"DUPONT"},"mode":"ajouter"}"#,
        )
        .expect("remplir");
        assert_eq!(g.verbe(), "remplir");
        assert_eq!(g.saisie().and_then(|s| s.longueur()), Some(6));
    }
}
