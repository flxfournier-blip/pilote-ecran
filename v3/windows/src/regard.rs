//! La page `ecran regard` (MODULE « lecture » — agent A ; PORTABLE, testé sous Linux aussi). Signatures FIXÉES.
//!
//! Même page que la v3 Linux (`service/src/regard.rs`, `cli/src/regarder.rs`), sans ce qui n'existe pas ici
//! (DevTools, annonces, zones barre/dock) : une scène d'une ligne, « depuis ton dernier regard : ✚ N nouveaux ✎ N
//! modifiés ✖ N disparus » (détaillés, bornés), la fenêtre cible en plan (une ligne par nœud, indentée par
//! profondeur : `rôle « nom » : valeur (états) eN`, les nœuds sans nom ni valeur et sans enfant nommé repliés), puis
//! les autres fenêtres en une ligne chacune. Une fenêtre de l'utilisateur est marquée « (à l'utilisateur : lecture
//! seule, --dans pour agir) ». Un secret s'affiche `••••` (jamais sa valeur).

#![allow(dead_code)]

use crate::modele::{Carte, Delta, Fenetre};

/// Les options de `GET /regard`.
#[derive(Clone, Debug, Default)]
pub struct OptionsRegard {
    pub lecteur: String,
    /// `--fenetre MOTIF` : la fenêtre lue (sinon l'active).
    pub fenetre: Option<String>,
    /// `--element eN` : seulement ce nœud et son sous-arbre.
    pub element: Option<String>,
    /// `--tout` : aucun repli, aucune coupe.
    pub tout: bool,
    /// `--lignes N` : plafond de lignes du plan (défaut 150).
    pub lignes: usize,
    pub sans_memoire: bool,
}

/// La page lue par l'agent.
pub fn rendre_page(carte: &Carte, delta: Option<&Delta>, o: &OptionsRegard) -> String {
    let _ = (carte, delta, o);
    String::from("regard : pas encore écrit\n")
}

/// `ecran fenetres` : `▶ 0x000A1B2C  TITRE (au-dessus) (réduite) [processus.exe]`, une par ligne, la plus en avant
/// d'abord ; ▶ = active.
pub fn rendre_fenetres(fenetres: &[Fenetre]) -> String {
    let _ = fenetres;
    String::new()
}

/// `ecran champs` : les contrôles de saisie de la fenêtre (champ, case, radio, liste déroulante, curseur, compteur) :
/// `eN  rôle « libellé » = valeur (états)` ; `tout` ajoute boutons, liens, onglets, éléments de menu.
pub fn rendre_champs(carte: &Carte, tout: bool) -> String {
    let _ = (carte, tout);
    String::new()
}
