//! Le corps de `POST /agir`.

use serde::{Deserialize, Serialize};

use crate::cible::Cible;
use crate::geste::Geste;

/// Une zone de l'écran hors de la zone de travail, qu'un geste ne touche que s'il la vise EXPRÈS
/// (01-conception § 2 ter) : la barre du haut ou le dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneEcran {
    Barre,
    Dock,
}

impl ZoneEcran {
    /// `barre` ou `dock` (le mot de l'option `--zone`).
    pub fn depuis_mot(s: &str) -> Option<ZoneEcran> {
        match s.trim().to_lowercase().as_str() {
            "barre" => Some(ZoneEcran::Barre),
            "dock" => Some(ZoneEcran::Dock),
            _ => None,
        }
    }

    /// Le mot de l'option.
    pub fn mot(self) -> &'static str {
        match self {
            ZoneEcran::Barre => "barre",
            ZoneEcran::Dock => "dock",
        }
    }

    /// Le nom dit à l'agent (« la barre du haut », « le dock »).
    pub fn nom(self) -> &'static str {
        match self {
            ZoneEcran::Barre => "la barre du haut",
            ZoneEcran::Dock => "le dock",
        }
    }
}

/// Les options d'une action (celles du contrat `cartes/05` § 5.1 qui changent le geste ; les autres restent à la
/// commande).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Options {
    /// `--dans "Titre"` : la fenêtre (sous-chaîne du titre) où le geste doit tomber ; seule levée de la règle des
    /// fenêtres de Félix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dans: Option<String>,
    /// `--lent` : trajet progressif du pointeur (~2 s), STOP contrôlé pendant le trajet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lent: bool,
    /// `--avec MOD` (répétable) : modificateurs tenus pendant le geste (`ctrl`, `shift`, `alt`, `super`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avec: Vec<String>,
    /// `--verifier "…"` : texte qui doit apparaître après le geste, sinon code 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    /// `--delai S` : échéance unique de l'action (défaut et plafond fixés par le service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delai_max_s: Option<f64>,
    /// `--json` : la commande imprime l'enveloppe en JSON (le service répond toujours en JSON).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub json: bool,
    /// `--coller` : saisie par le presse-papiers (purgé ensuite).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coller: bool,
    /// Touche à envoyer après une saisie conforme : `Return` (`--entree`) ou `Tab` (`--tab`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub puis: Option<String>,
    /// `taper --coller --secret` : le texte collé est un secret — le presse-papiers est vidé juste après le collage
    /// (finitions du 12/11/2026 ; `remplir --secret` porte son propre drapeau dans le geste).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// `taper --multiligne` : les sauts de ligne du texte sont VOULUS (éditeur, zone de texte) et partent comme la
    /// touche Entrée ; sans cette option, un saut de ligne dans `taper` est refusé (il validerait un formulaire).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiligne: bool,
    /// `--zone barre|dock` : le geste vise EXPRÈS la barre du haut ou le dock. Sans elle, un geste qui vise une
    /// appli n'y atterrit jamais (refus avant envoi) ; avec elle, la cible est cherchée dans cette zone et le point
    /// doit y tomber.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneEcran>,
}

/// Une demande d'action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Requete {
    /// Qui agit (`PILOTE_AGENT`, sinon déduit du client) : réservation, journal, mémoire du regard.
    pub lecteur: String,
    pub geste: Geste,
    /// Absente pour `taper`/`touche` dans la fenêtre de travail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cible: Option<Cible>,
    #[serde(default)]
    pub options: Options,
    /// Dossier d'état de la commande (`PILOTE_ETAT` résolu) : le service refuse s'il en garde un autre, pour qu'une
    /// commande d'essai ne pilote jamais le service du poste, ni l'inverse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etat: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geste::Bouton;

    #[test]
    fn requete_minimale() {
        let r: Requete = serde_json::from_str(
            r#"{"lecteur":"claude","geste":{"verbe":"cliquer"},"cible":{"forme":"ref","id":"e12"}}"#,
        )
        .expect("requête minimale");
        assert_eq!(r.options, Options::default());
        assert_eq!(
            r.geste,
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 1
            }
        );
        let aller_retour: Requete =
            serde_json::from_str(&serde_json::to_string(&r).expect("json")).expect("relu");
        assert_eq!(aller_retour, r);
    }

    #[test]
    fn zone_de_l_ecran_visee_expres() {
        assert_eq!(ZoneEcran::depuis_mot("barre"), Some(ZoneEcran::Barre));
        assert_eq!(ZoneEcran::depuis_mot(" Dock "), Some(ZoneEcran::Dock));
        assert_eq!(ZoneEcran::depuis_mot("travail"), None);
        assert_eq!(ZoneEcran::depuis_mot("0"), None);
        // Absente par défaut et absente du JSON : une ancienne commande et un ancien service s'entendent.
        let o = Options::default();
        assert_eq!(o.zone, None);
        assert_eq!(serde_json::to_string(&o).expect("json"), "{}");
        let o: Options = serde_json::from_str(r#"{"zone":"dock"}"#).expect("zone");
        assert_eq!(o.zone, Some(ZoneEcran::Dock));
        assert_eq!(serde_json::to_string(&o).expect("json"), r#"{"zone":"dock"}"#);
        assert_eq!(ZoneEcran::Barre.mot(), "barre");
    }
}
