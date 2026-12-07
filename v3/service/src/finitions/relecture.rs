//! `taper` relit le champ qui a le focus (défaut 3 de l'essai réel du 11/11/2026).
//!
//! Sans cible, `taper` frappe dans la fenêtre de travail, là où est le focus. Il rendait « contenu du champ non
//! relu » alors que l'arbre donne ce champ (AT-SPI `Text` pour GTK, Qt ; DevTools pour une page web) : `regard` le
//! relisait juste. Le barreau physique cherche donc le champ au focus dans le modèle, lit son texte avant et après la
//! frappe, et dit « relu conforme » ou ce qui est réellement affiché.
//!
//! Cette relecture ne dégrade jamais un succès : la cible n'a pas été désignée par l'agent, et une application peut
//! transformer la saisie (complétion, mise en forme) ou ne rien exposer (invite sans écho d'un terminal). Non
//! conforme = « envoyé, non vérifié », avec ce qui est affiché, pour que l'agent relise avant de continuer.

use ecran_commun::Effet;

use crate::agir::Tentative;
use crate::modele::{Bureau, Element, Wid};

/// Le champ de saisie qui a le focus dans la fenêtre `wid` : (référence `eN`, nom). `None` si le modèle n'en montre
/// pas un seul de façon sûre (aucun, ou plusieurs).
fn saisissable(e: &Element) -> bool {
    matches!(e.role.as_str(), "champ" | "compteur") || e.interfaces.iter().any(|i| i.eq_ignore_ascii_case("EditableText"))
}

/// L'élément de la fenêtre `wid` que le bus a annoncé au focus (sa clé), s'il y est.
fn focus_annonce<'a>(b: &Bureau, f: &'a crate::modele::Fenetre) -> Option<&'a Element> {
    let cle = b.focus.as_ref()?.get("cle")?.as_str().filter(|c| !c.is_empty())?;
    f.elements.iter().find(|e| e.cle_source == cle)
}

/// Les rôles qu'une frappe ACTIONNE (espace, Entrée) : un bouton, une case, un lien, un onglet, un élément de menu.
const ACTIONNES_PAR_LA_FRAPPE: &[&str] = &["bouton", "case", "radio", "lien", "menu", "onglet"];

/// Le focus annoncé par le bus est-il, dans la fenêtre `wid`, un élément qu'une frappe actionnerait (pas un champ) ?
/// Rend (nom, rôle). Relecture du 12/11 : `taper` sans cible après un clic sur « Valider » envoyait l'espace du
/// texte au bouton (le formulaire était validé) et répondait ✓, faute d'avoir vu où était le focus.
pub fn focus_actionnable(b: &Bureau, wid: Wid) -> Option<(String, String)> {
    let f = b.fenetres.get(&wid)?;
    let e = focus_annonce(b, f)?;
    (!saisissable(e) && ACTIONNES_PAR_LA_FRAPPE.contains(&e.role.as_str())).then(|| (e.nom.clone(), e.role.clone()))
}

pub fn champ_au_focus(b: &Bureau, wid: Wid) -> Option<(String, String)> {
    let f = b.fenetres.get(&wid)?;
    // D'abord l'objet que le bus a annoncé au focus (sa clé), s'il est dans cette fenêtre. S'il y est sans être un
    // champ, le focus n'est sur AUCUN champ : un état « focus » resté dans le modèle est périmé (relecture du 12/11).
    if let Some(e) = focus_annonce(b, f) {
        return saisissable(e).then(|| (e.id.clone(), e.nom.clone()));
    }
    // Sinon l'élément de la fenêtre qui porte l'état « focus » (page web lue par DevTools, toolkit sans annonce).
    let mut au_focus = f
        .elements
        .iter()
        .filter(|e| saisissable(e) && e.etats.iter().any(|s| s == "focus"));
    match (au_focus.next(), au_focus.next()) {
        (Some(e), None) => Some((e.id.clone(), e.nom.clone())),
        _ => None,
    }
}

fn abrege(t: &str, max: usize) -> String {
    let propre: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if propre.chars().count() <= max {
        propre
    } else {
        format!("{}…", propre.chars().take(max).collect::<String>())
    }
}

/// `apres` est-il `avant` avec `tape` inséré d'un bloc (au curseur, où qu'il soit) ?
pub fn insere(avant: &str, apres: &str, tape: &str) -> bool {
    let (a, p, t): (Vec<char>, Vec<char>, Vec<char>) =
        (avant.chars().collect(), apres.chars().collect(), tape.chars().collect());
    if p.len() != a.len() + t.len() {
        return false;
    }
    // Toutes les positions d'insertion possibles : le préfixe commun peut déborder sur le texte tapé.
    let commun = a.iter().zip(p.iter()).take_while(|(x, y)| x == y).count();
    (0..=commun).rev().any(|i| p[i..i + t.len()] == t[..] && p[i + t.len()..] == a[i..])
}

/// Un texte fait seulement de puces (champ masqué) ?
fn masque(t: &str) -> bool {
    !t.is_empty() && t.chars().all(|c| matches!(c, '•' | '●' | '*' | '∙' | '⚫'))
}

/// Juge une frappe dans le champ au focus. Conforme → « vérifié » ; sinon l'effet de `t` est gardé (jamais dégradé)
/// et la preuve dit ce que le champ affiche. Ne cite JAMAIS le texte tapé.
pub fn juger(t: Tentative, nom: &str, tape: &str, avant: Option<&str>, apres: Option<&str>, stable: bool) -> Tentative {
    let champ = if nom.trim().is_empty() {
        "champ au focus".to_string()
    } else {
        format!("champ « {} »", abrege(nom, 40))
    };
    let n = tape.chars().count();
    let Some(apres) = apres else {
        return t.avec_preuve("relu", format!("{champ} : contenu non relu (l'application ne l'expose pas)"));
    };
    let n_apres = apres.chars().count();
    let conforme = match avant {
        // Inséré au curseur ; ou le champ ne contient plus QUE la saisie (elle a remplacé une sélection : `ctrl+a`
        // puis `taper`, le geste courant pour remplacer un contenu) ; ou un champ masqué qui a grandi d'autant.
        Some(a) => insere(a, apres, tape) || apres == tape || (masque(apres) && n_apres == a.chars().count() + n),
        // Pas de lecture d'avant : on ne conclut que si le champ contient exactement ce qui a été tapé.
        None => apres == tape,
    };
    if conforme {
        let preuves = t.preuves.clone();
        let mut v = Tentative::envoye(Effet::Verifie, format!("saisie relue conforme dans le {champ}"));
        v.preuves = preuves;
        return v.avec_preuve("relu", format!("{champ} relu conforme : les {n} caractère(s) y sont"));
    }
    let quand = if stable { "" } else { " (relecture pas encore stable)" };
    if avant == Some(apres) {
        return t.avec_preuve(
            "relu",
            format!("{champ} relu INCHANGÉ{quand} : il affiche « {} » ({n_apres} caractère(s)) — le focus était-il ailleurs ?", abrege(apres, 80)),
        );
    }
    t.avec_preuve(
        "relu",
        format!("{champ} relu, NON conforme{quand} : il affiche « {} » ({n_apres} caractère(s), {n} tapés)", abrege(apres, 80)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::{maintenant, Fenetre, Lecture, Lu};
    use ecran_commun::Livraison;
    use serde_json::json;

    fn lu(cle: &str, role: &str, nom: &str, etats: &[&str]) -> Lu {
        Lu {
            cle_source: cle.into(),
            role: role.into(),
            role_atspi: role.into(),
            nom: nom.into(),
            texte: None,
            valeur: None,
            etats: etats.iter().map(|s| s.to_string()).collect(),
            x: 10,
            y: 10,
            w: 100,
            h: 30,
            parent_cle: None,
            profondeur: 1,
            enfants: 0,
            source: None,
        }
    }

    fn bureau(els: Vec<Lu>) -> Bureau {
        let mut b = Bureau::nouveau();
        b.fenetres.insert(7, Fenetre::nouvelle(7, "Essai".into(), "appli".into(), Some(1), None));
        b.enregistrer(
            7,
            Lecture {
                elements: Some(els),
                source: "atspi".into(),
                voie: "cache",
                tronquee: false,
                lecture_ms: 1,
                observe_a: maintenant(),
                lisible: true,
                scene: None,
            },
        );
        b
    }

    #[test]
    fn le_champ_au_focus_par_la_cle_annoncee_puis_par_l_etat() {
        let mut b = bureau(vec![
            lu(":1.9/a/1", "champ", "Nom", &[]),
            lu(":1.9/a/2", "champ", "Prénom", &[]),
            lu(":1.9/a/3", "bouton", "Valider", &[]),
        ]);
        assert_eq!(champ_au_focus(&b, 7), None, "aucun focus connu");
        b.focus = Some(json!({"cle": ":1.9/a/2", "role": "text", "nom": "Prénom"}));
        assert_eq!(champ_au_focus(&b, 7).map(|c| c.1), Some("Prénom".into()));
        // Le focus sur un bouton : pas un champ, rien à relire.
        b.focus = Some(json!({"cle": ":1.9/a/3"}));
        assert_eq!(champ_au_focus(&b, 7), None);
        // Page web : pas de clé commune, l'état « focus » de l'élément DevTools fait foi — s'il est unique.
        let mut b = bureau(vec![
            lu("devtools|9420|p|1|f|l|r|11", "champ", "Adresse", &["focus"]),
            lu("devtools|9420|p|1|f|l|r|12", "champ", "Ville", &[]),
        ]);
        b.focus = Some(json!({"cle": ":1.30/x/9"}));
        assert_eq!(champ_au_focus(&b, 7).map(|c| c.1), Some("Adresse".into()));
        let b = bureau(vec![
            lu(":1.9/a/1", "champ", "A", &["focus"]),
            lu(":1.9/a/2", "champ", "B", &["focus"]),
        ]);
        assert_eq!(champ_au_focus(&b, 7), None, "deux champs au focus : on ne devine pas");
        assert_eq!(champ_au_focus(&b, 99), None, "fenêtre inconnue");
    }

    /// Relecture du 12/11 : après un clic sur « Valider », le modèle garde l'état « focus » du champ « Nom » (périmé)
    /// alors que le bus annonce le bouton. Le champ n'est PAS pris pour le focus, et le bouton est désigné : `taper`
    /// le refuse (une espace l'aurait actionné).
    #[test]
    fn un_bouton_au_focus_n_est_pas_un_champ_et_se_signale() {
        let mut b = bureau(vec![
            lu(":1.9/a/1", "champ", "Nom", &["focus"]),
            lu(":1.9/a/3", "bouton", "Valider", &[]),
        ]);
        assert_eq!(champ_au_focus(&b, 7).map(|c| c.1), Some("Nom".into()), "sans annonce : l'état fait foi");
        assert_eq!(focus_actionnable(&b, 7), None);
        b.focus = Some(json!({"cle": ":1.9/a/3", "role": "push button", "nom": "Valider"}));
        assert_eq!(champ_au_focus(&b, 7), None, "l'état « focus » du champ est périmé");
        assert_eq!(focus_actionnable(&b, 7), Some(("Valider".into(), "bouton".into())));
        // Le focus annoncé dans une AUTRE fenêtre, ou sur un champ : rien à refuser.
        b.focus = Some(json!({"cle": ":1.40/z/1"}));
        assert_eq!(focus_actionnable(&b, 7), None);
        b.focus = Some(json!({"cle": ":1.9/a/1"}));
        assert_eq!(focus_actionnable(&b, 7), None);
        assert_eq!(champ_au_focus(&b, 7).map(|c| c.1), Some("Nom".into()));
    }

    #[test]
    fn insertion_d_un_bloc_ou_qu_il_soit() {
        assert!(insere("", "abc", "abc"));
        assert!(insere("Bonjour", "Bonjour Jean", " Jean"));
        assert!(insere("aa", "aaa", "a"));
        assert!(insere("rue des Lilas", "12 rue des Lilas", "12 "));
        assert!(insere("abcd", "abXYcd", "XY"));
        assert!(insere("aXb", "aXXb", "X"));
        assert!(!insere("abc", "abc", "x"));
        assert!(!insere("abc", "abcx", "y"));
        assert!(!insere("abc", "xbc", "x"));
    }

    /// Défaut 3 : « relu conforme », ou ce qui est réellement affiché — sans jamais citer ce qui a été tapé ni
    /// transformer un envoi réussi en échec.
    #[test]
    fn relu_conforme_ou_ce_qui_est_affiche() {
        let envoye = || Tentative::envoye(Effet::EnvoyeNonVerifie, "56 caractère(s) sur 56 envoyé(s)");
        let t = juger(envoye(), "Nom", "MARCHAND", Some(""), Some("MARCHAND"), true);
        assert_eq!(t.effet, Effet::Verifie);
        assert!(t.preuves.iter().any(|p| p.detail.contains("relu conforme : les 8 caractère(s) y sont")), "{:?}", t.preuves);
        // L'appli a transformé la saisie : envoyé, non vérifié, et on dit ce qu'elle affiche.
        let t = juger(envoye(), "Nom", "secret-tape", Some(""), Some("Marchand"), true);
        assert_eq!((t.effet, t.livraison), (Effet::EnvoyeNonVerifie, Livraison::Envoye));
        let d = &t.preuves.last().expect("preuve").detail;
        assert!(d.contains("NON conforme") && d.contains("« Marchand »") && !d.contains("secret-tape"), "{d}");
        // Inchangé : dit, sans devenir un échec (invite sans écho, focus ailleurs).
        let t = juger(envoye(), "", "abc", Some("x"), Some("x"), true);
        assert_eq!(t.effet, Effet::EnvoyeNonVerifie);
        assert!(t.preuves.last().expect("preuve").detail.contains("INCHANGÉ"));
        // Champ masqué : jugé à la longueur.
        let t = juger(envoye(), "Mot de passe", "abcd", Some("••"), Some("••••••"), true);
        assert_eq!(t.effet, Effet::Verifie);
        // La saisie a remplacé une sélection (`ctrl+a` puis `taper`) : le champ ne contient plus qu'elle — conforme
        // (essai du 12/11 au banc : « NON conforme : il affiche « abc » (3 caractère(s), 3 tapés) »).
        let t = juger(envoye(), "Nom", "abc", Some("MARCHAND fictif"), Some("abc"), true);
        assert_eq!(t.effet, Effet::Verifie);
        // Non relu.
        let t = juger(envoye(), "Nom", "abc", None, None, false);
        assert!(t.preuves.last().expect("preuve").detail.contains("non relu"));
    }
}
