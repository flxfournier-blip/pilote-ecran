//! L'écran « en mode texte » : la fenêtre active (ou toutes) en lignes compactes, une par élément — la réponse de
//! `GET /texte[?tout=1]` et de `ecran veille --texte [--tout]` (`veille.py:LecteurTexte`, `compacter`).
//!
//! L'ancienne veille relisait l'arbre AT-SPI à chaque demande (jusqu'à 2 s, dans sa boucle) ; ici les lignes
//! viennent du modèle du service, déjà tenu à jour : quelques microsecondes, et rien n'est demandé à l'application.

use serde_json::{json, Value};

use crate::modele::{Element, Fenetre, Wid, SHELL};
use crate::Partage;

use super::horodatage;

/// Un élément → une ligne courte pour un agent : `bouton « Envoyer » [focus]`, `champ « Nom » = DUPONT`.
pub fn compacter(e: &Element) -> String {
    ligne(e, true)
}

/// La même ligne SANS le contenu d'un champ éditable : ce qui part au journal des événements ne porte jamais ce
/// que quelqu'un est en train de taper. Un terminal garde son texte (il n'affiche pas les mots de passe).
pub fn compacter_discret(e: &Element) -> String {
    let editable = e.role == "champ" || e.etats.iter().any(|s| s == "éditable");
    ligne(e, !editable || e.role_atspi == "terminal")
}

fn ligne(e: &Element, avec_texte: bool) -> String {
    let mut l = if e.role.is_empty() { "?".to_string() } else { e.role.clone() };
    if !e.nom.is_empty() {
        l.push_str(&format!(" « {} »", e.nom));
    }
    if avec_texte {
        if let Some(t) = e.texte.as_deref().filter(|t| !t.is_empty()) {
            l.push_str(&format!(" = {t}"));
        }
    }
    if !e.etats.is_empty() {
        l.push_str(&format!(" [{}]", e.etats.join(", ")));
    }
    l
}

fn lignes(f: &Fenetre) -> Vec<String> {
    f.elements.iter().map(compacter).collect()
}

/// `GET /texte` : `{ts, fenetre, pid, applis_atspi, elements, lignes}` ; avec `tout`, `{ts, fenetre_active,
/// fenetres: [{app, titre, active, elements, lignes}]}` — les formes de l'ancien pont.
pub async fn lire(partage: &Partage, tout: bool) -> Value {
    let b = partage.read().await;
    let ts = horodatage();
    let active = b.fenetre_active();
    if !tout {
        let Some(f) = active else {
            return json!({"ts": ts, "fenetre": "", "pid": null, "applis_atspi": 0, "elements": 0, "lignes": []});
        };
        let l = lignes(f);
        return json!({"ts": ts, "fenetre": f.titre, "pid": f.pid, "applis_atspi": usize::from(!l.is_empty()),
                      "elements": l.len(), "lignes": l});
    }
    // Toutes les fenêtres d'applis (pas le shell) : l'active d'abord, puis du dessus vers le dessous.
    let rang = |w: Wid| b.empilement.iter().rposition(|x| *x == w).map(|p| b.empilement.len() - p).unwrap_or(usize::MAX);
    let mut fen: Vec<&Fenetre> = b.fenetres.values().filter(|f| f.wid != SHELL).collect();
    fen.sort_by_key(|f| (!f.active, rang(f.wid)));
    let sortie: Vec<Value> = fen
        .iter()
        .map(|f| {
            let l = lignes(f);
            json!({"app": f.app, "titre": f.titre, "active": f.active, "elements": l.len(), "lignes": l})
        })
        .collect();
    json!({"ts": ts, "fenetre_active": active.map(|f| f.titre.clone()).unwrap_or_default(), "fenetres": sortie})
}

/// Ce que le modèle dit d'une zone d'une fenêtre.
#[derive(Debug, PartialEq)]
pub enum Zone {
    /// Rien à dire POUR L'INSTANT : le modèle est occupé (on n'attend pas), ou il n'a pas encore lu cette fenêtre.
    PasEncore,
    /// La fenêtre a été lue et n'expose aucun arbre (Tk, jeu, vidéo) : inutile de redemander avant un moment.
    SansArbre,
    /// Les lignes des éléments qui touchent la zone (8 au plus ; aucune si rien n'y est déclaré).
    Lignes(Vec<String>),
}

/// Ce que l'application déclare dans une zone de l'écran (`bbox` = x1, y1, x2, y2), sans le contenu des champs.
/// Appelé depuis le fil X11 de la veille : jamais bloquant.
pub fn lignes_zone(partage: &Partage, wid: Wid, bbox: (i32, i32, i32, i32)) -> Zone {
    let Ok(b) = partage.try_read() else {
        return Zone::PasEncore;
    };
    let Some(f) = b.fenetres.get(&wid) else {
        return Zone::PasEncore;
    };
    if f.elements.is_empty() {
        // Jamais essayée par le lecteur : elle vient d'ouvrir, son arbre arrive.
        return if b.derniers_essais.contains_key(&wid) { Zone::SansArbre } else { Zone::PasEncore };
    }
    let (x1, y1, x2, y2) = bbox;
    Zone::Lignes(
        f.elements
            .iter()
            .filter(|e| !e.hors_vue && e.x < x2 && e.x + e.w > x1 && e.y < y2 && e.y + e.h > y1)
            .map(|e| super::couper(&compacter_discret(e), 160))
            .take(8)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::Bureau;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn element(role: &str, nom: &str, texte: Option<&str>, etats: &[&str], boite: (i32, i32, i32, i32)) -> Element {
        let mut e = Element::factice("e1", ":1.5/a");
        e.role = role.into();
        e.nom = nom.into();
        e.texte = texte.map(String::from);
        e.etats = etats.iter().map(|s| s.to_string()).collect();
        (e.x, e.y, e.w, e.h) = boite;
        e
    }

    fn bureau() -> Partage {
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(7, "Témoin".into(), "temoin.py".into(), Some(42), None);
        f.active = true;
        f.elements = vec![
            element("champ", "Recherche", Some("abc"), &["focus", "éditable"], (10, 10, 200, 30)),
            element("bouton", "OK", None, &[], (10, 50, 80, 30)),
            element("texte", "Résultat", Some("clics=1"), &[], (10, 500, 300, 20)),
        ];
        b.fenetres.insert(7, f);
        b.fenetres.insert(9, Fenetre::nouvelle(9, "Muette".into(), "Tk".into(), None, None));
        b.derniers_essais.insert(9, 1.0);
        b.fenetres.insert(11, Fenetre::nouvelle(11, "Vient d'ouvrir".into(), "gedit".into(), None, None));
        b.active = 7;
        b.empilement = vec![9, 7];
        Arc::new(RwLock::new(b))
    }

    /// Port de la fin de `test_veille.py:PontTest` : la ligne compacte d'un élément.
    #[test]
    fn compacter_un_element() {
        let e = element("champ", "Recherche", Some("abc"), &["focus"], (0, 0, 1, 1));
        assert_eq!(compacter(&e), "champ « Recherche » = abc [focus]");
        assert_eq!(compacter_discret(&e), "champ « Recherche » [focus]", "le journal ne porte pas la saisie");
        let mut terminal = element("terminal", "", Some("$ make"), &["éditable"], (0, 0, 1, 1));
        terminal.role_atspi = "terminal".into();
        assert_eq!(compacter_discret(&terminal), "terminal = $ make [éditable]");
        assert_eq!(compacter(&element("", "", None, &[], (0, 0, 1, 1))), "?");
    }

    #[tokio::test]
    async fn fenetre_active_puis_tout_l_ecran() {
        let p = bureau();
        let d = lire(&p, false).await;
        assert_eq!(d["fenetre"], "Témoin");
        assert_eq!(d["pid"], 42);
        assert_eq!(d["elements"], 3);
        assert_eq!(d["lignes"][0], "champ « Recherche » = abc [focus, éditable]");
        assert_eq!(d["lignes"][1], "bouton « OK »");
        let t = lire(&p, true).await;
        assert_eq!(t["fenetre_active"], "Témoin");
        let f = t["fenetres"].as_array().expect("fenêtres");
        assert_eq!(f.len(), 3);
        assert_eq!((f[0]["titre"].as_str(), f[0]["active"].as_bool()), (Some("Témoin"), Some(true)));
        assert_eq!((f[1]["titre"].as_str(), f[1]["elements"].as_u64()), (Some("Muette"), Some(0)));
    }

    #[tokio::test]
    async fn lignes_d_une_zone_sans_le_contenu_des_champs() {
        let p = bureau();
        // La zone couvre le champ et le bouton, pas le résultat.
        assert_eq!(
            lignes_zone(&p, 7, (0, 0, 400, 100)),
            Zone::Lignes(vec!["champ « Recherche » [focus, éditable]".to_string(), "bouton « OK »".to_string()])
        );
        assert_eq!(
            lignes_zone(&p, 7, (0, 480, 400, 540)),
            Zone::Lignes(vec!["texte « Résultat » = clics=1".to_string()])
        );
        assert_eq!(lignes_zone(&p, 7, (900, 900, 950, 950)), Zone::Lignes(vec![]), "arbre lisible, rien dans la zone");
        assert_eq!(lignes_zone(&p, 9, (0, 0, 400, 100)), Zone::SansArbre, "fenêtre muette, déjà lue : pas d'arbre");
        assert_eq!(lignes_zone(&p, 11, (0, 0, 400, 100)), Zone::PasEncore, "fenêtre pas encore lue : on redemandera");
        assert_eq!(lignes_zone(&p, 12345, (0, 0, 1, 1)), Zone::PasEncore, "fenêtre inconnue du modèle");
        // Le modèle occupé (une écriture en cours) : on n'attend pas, et on ne conclut rien.
        let ecriture = p.try_write().expect("verrou libre");
        assert_eq!(lignes_zone(&p, 7, (0, 0, 400, 100)), Zone::PasEncore);
        drop(ecriture);
    }
}
