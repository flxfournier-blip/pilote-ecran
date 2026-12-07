//! Les bulles natives du navigateur (« Enregistrer le mot de passe ? », « Restaurer les pages ? », clé d'accès,
//! permission…) : dessinées par Chrome PAR-DESSUS la page, absentes du DOM. Le contrôle DevTools d'une cible
//! (`elementFromPoint`) ne les voit pas ; un vrai clic tombe dedans (leçon du 08/11, carte 04 L137). Elles sont en
//! revanche dans l'arbre AT-SPI de la fenêtre (relevé au banc le 12/11 : `alerte « Restaurer les pages ? »`, avec sa
//! boîte et ses boutons) : on les y lit, et un geste dont le point tombe sous une bulle est refusé AVANT envoi, avec
//! le nom de la bulle — au lieu de cliquer dedans ou au travers.

use crate::agir::{Boite, Candidat};
use crate::modele::{Bureau, Element};

/// Une bulle native ouverte dans une fenêtre de navigateur.
#[derive(Clone, Debug, PartialEq)]
pub struct Bulle {
    pub id: String,
    pub nom: String,
    pub boite: Boite,
    /// Ses boutons (nom, eN), pour dire à l'agent comment la fermer.
    pub boutons: Vec<(String, String)>,
}

fn est_page(e: &Element) -> bool {
    e.cle_source.starts_with("devtools|")
}

fn est_bulle(e: &Element) -> bool {
    !est_page(e)
        && !e.cle_source.starts_with("ocr|")
        && matches!(e.role.as_str(), "alerte" | "dialogue")
        && e.w > 0
        && e.h > 0
}

/// `e` est-il la bulle `bulle`, ou l'un de ses descendants (chaîne des parents du modèle) ?
fn dans_la_bulle(elements: &[Element], e: &Element, bulle: &str) -> bool {
    let mut courant = Some(e);
    for _ in 0..64 {
        let Some(c) = courant else { return false };
        if c.id == bulle {
            return true;
        }
        courant = c
            .parent
            .as_deref()
            .and_then(|p| elements.iter().find(|x| x.id == p));
    }
    false
}

/// `e` est-il dans le contenu web lu par AT-SPI (un ancêtre « document ») ? Un dialogue de la PAGE (`<dialog>`,
/// `role=dialog`, bandeau de cookies) n'est pas une bulle du navigateur : il est dans le DOM, DevTools le voit.
fn sous_un_document(elements: &[Element], e: &Element) -> bool {
    let mut courant = e.parent.as_deref().and_then(|p| elements.iter().find(|x| x.id == p));
    for _ in 0..64 {
        let Some(c) = courant else { return false };
        if c.role == "document" {
            return true;
        }
        courant = c.parent.as_deref().and_then(|p| elements.iter().find(|x| x.id == p));
    }
    false
}

/// Les bulles natives ouvertes dans la fenêtre `wid` : éléments d'accessibilité de rôle alerte ou dialogue qui ne
/// viennent pas de la page (ni clé DevTools, ni ancêtre « document » dans l'arbre AT-SPI). Seulement dans une
/// fenêtre dont la page est lue par DevTools : ailleurs (appli GTK, page lue par AT-SPI seul), un dialogue est un
/// dialogue ordinaire.
pub fn bulles(b: &Bureau, wid: u32) -> Vec<Bulle> {
    let Some(f) = b.fenetres.get(&wid) else {
        return vec![];
    };
    if !f.elements.iter().any(est_page) {
        return vec![];
    }
    f.elements
        .iter()
        .filter(|e| est_bulle(e) && !sous_un_document(&f.elements, e))
        .map(|e| Bulle {
            id: e.id.clone(),
            nom: if e.nom.is_empty() {
                "sans nom".to_string()
            } else {
                e.nom.clone()
            },
            boite: Boite {
                x: e.x,
                y: e.y,
                w: e.w,
                h: e.h,
            },
            boutons: f
                .elements
                .iter()
                .filter(|x| x.role == "bouton" && !x.nom.is_empty() && x.id != e.id && dans_la_bulle(&f.elements, x, &e.id))
                .map(|x| (x.nom.clone(), x.id.clone()))
                .take(6)
                .collect(),
        })
        .collect()
}

/// La bulle qui recouvre le point de geste de ce candidat (le centre de sa boîte), s'il y en a une — sauf si la
/// cible EST la bulle ou l'un de ses éléments (on a le droit de cliquer « Fermer » ou « Restaurer »).
pub fn recouvrant(b: &Bureau, c: &Candidat) -> Option<Bulle> {
    let (wid, boite) = (c.wid?, c.boite?);
    let (cx, cy) = boite.centre();
    let f = b.fenetres.get(&wid)?;
    let element = c
        .id
        .as_deref()
        .and_then(|id| f.elements.iter().find(|e| e.id == id))
        .or_else(|| {
            c.cle
                .as_deref()
                .and_then(|k| f.elements.iter().find(|e| e.cle_source == k))
        });
    bulles(b, wid).into_iter().find(|bu| {
        let dedans = cx >= bu.boite.x && cx < bu.boite.x + bu.boite.w && cy >= bu.boite.y && cy < bu.boite.y + bu.boite.h;
        dedans && !element.is_some_and(|e| dans_la_bulle(&f.elements, e, &bu.id))
    })
}

/// Le bouton qui ferme la bulle SANS rien décider : « Fermer », sinon un refus sans suite (« Non, merci », « Pas
/// maintenant », « Annuler »). Jamais « Jamais » (un réglage durable), « Enregistrer » ni « Restaurer ».
fn bouton_neutre(bu: &Bulle) -> Option<&(String, String)> {
    let nom = |n: &str| n.trim().to_lowercase();
    bu.boutons
        .iter()
        .find(|(n, _)| matches!(nom(n).as_str(), "fermer" | "close"))
        .or_else(|| {
            bu.boutons.iter().find(|(n, _)| {
                let n = nom(n);
                ["non", "pas maintenant", "plus tard", "annuler", "ignorer", "no thanks", "not now"]
                    .iter()
                    .any(|p| n.starts_with(p))
            })
        })
}

/// La phrase du refus, et la suite conseillée.
pub fn refus(bu: &Bulle) -> (String, String) {
    (
        format!(
            "la bulle du navigateur « {} » ({}) recouvre la cible : elle n'est pas dans la page, un clic tomberait \
             dedans — rien n'est envoyé",
            bu.nom, bu.id
        ),
        match bouton_neutre(bu) {
            Some((n, id)) => format!(
                "ferme la bulle d'abord : `ecran cliquer {id}` (« {n} »), ou `ecran touche Escape` ; puis refais le geste"
            ),
            None => format!(
                "ferme la bulle d'abord : `ecran touche Escape`, ou choisis l'un de ses boutons ({}) ; puis refais le geste",
                if bu.boutons.is_empty() {
                    "`ecran regard` pour les lire".to_string()
                } else {
                    bu.boutons.iter().map(|(n, id)| format!("{id} « {n} »")).collect::<Vec<_>>().join(", ")
                }
            ),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::Fenetre;

    fn el(id: &str, cle: &str, role: &str, nom: &str, b: (i32, i32, i32, i32), parent: Option<&str>) -> Element {
        let mut e = Element::factice(id, cle);
        e.role = role.into();
        e.nom = nom.into();
        (e.x, e.y, e.w, e.h) = b;
        e.parent = parent.map(String::from);
        e
    }

    /// La fenêtre relevée au banc le 12/11 : la bulle « Restaurer les pages ? » en haut à droite de la page.
    fn bureau() -> Bureau {
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(0x70, "Connexion fictive - Google Chrome".into(), "Google-chrome".into(), None, None);
        f.elements = vec![
            el("e49", ":1.3/org/a11y/atspi/accessible/9", "alerte", "Restaurer les pages ?", (1190, 126, 334, 268), None),
            el("e53", ":1.3/org/a11y/atspi/accessible/10", "bouton", "Fermer", (1477, 151, 24, 22), Some("e49")),
            el("e65", ":1.3/org/a11y/atspi/accessible/11", "bouton", "Restaurer", (1399, 325, 98, 40), Some("e49")),
            el("e59", ":1.3/org/a11y/atspi/accessible/12", "bouton", "Actualiser", (150, 90, 28, 28), None),
            el("e83", "devtools|9415|P|c|f|l|1|1", "document", "Connexion fictive", (56, 137, 1468, 1171), None),
            el("e86", "devtools|9415|P|c|f|l|1|20", "bouton", "Bouton sous la bulle", (1288, 217, 136, 21), Some("e83")),
            el("e89", "devtools|9415|P|c|f|l|1|21", "bouton", "Se connecter", (64, 291, 95, 21), Some("e83")),
        ];
        b.fenetres.insert(0x70, f);
        b
    }

    fn candidat(b: &Bureau, id: &str) -> Candidat {
        let (f, e) = b.trouver(id).expect("élément");
        Candidat::depuis_element(e, f.wid, &f.titre, &f.app)
    }

    #[test]
    fn la_bulle_est_lue_avec_ses_boutons() {
        let b = bureau();
        let l = bulles(&b, 0x70);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].nom, "Restaurer les pages ?");
        assert_eq!(
            l[0].boutons,
            vec![("Fermer".to_string(), "e53".to_string()), ("Restaurer".to_string(), "e65".to_string())]
        );
    }

    #[test]
    fn une_cible_de_page_sous_la_bulle_est_refusee_pas_ses_voisines() {
        let b = bureau();
        let sous = recouvrant(&b, &candidat(&b, "e86")).expect("recouverte");
        assert_eq!(sous.id, "e49");
        let (message, suite) = refus(&sous);
        assert!(message.contains("Restaurer les pages ?") && message.contains("rien n'est envoyé"), "{message}");
        assert!(suite.contains("ecran cliquer e53"), "{suite}");
        // Hors de la bulle : la page reste pilotable.
        assert!(recouvrant(&b, &candidat(&b, "e89")).is_none());
        // Un point brut ou un texte lu sur l'image, sous la bulle : refusé aussi (candidat sans élément du modèle).
        let mut point = Candidat::vide();
        point.wid = Some(0x70);
        point.boite = Some(Boite { x: 1300, y: 200, w: 1, h: 1 });
        assert!(recouvrant(&b, &point).is_some());
    }

    /// « Enregistrer le mot de passe ? », relevée au banc le 12/11 : boutons « Jamais », « Non, merci »,
    /// « Enregistrer ». La suite conseillée ferme sans rien décider — jamais « Jamais » (réglage durable du site).
    #[test]
    fn la_suite_ne_propose_jamais_un_bouton_qui_decide() {
        let mdp = Bulle {
            id: "e78".into(),
            nom: "Enregistrer le mot de passe ?".into(),
            boite: Boite { x: 2019, y: 76, w: 462, h: 424 },
            boutons: vec![("Jamais".into(), "e83".into()), ("Non, merci".into(), "e84".into()), ("Enregistrer".into(), "e85".into())],
        };
        let (_, suite) = refus(&mdp);
        assert!(suite.contains("ecran cliquer e84") && suite.contains("Non, merci"), "{suite}");
        assert!(!suite.contains("e83") && !suite.contains("e85"), "{suite}");
        // Aucun bouton neutre : on ne choisit pas à la place de l'agent, on les lui montre.
        let autre = Bulle { boutons: vec![("Autoriser".into(), "e1".into()), ("Bloquer".into(), "e2".into())], ..mdp.clone() };
        let (_, suite) = refus(&autre);
        assert!(suite.starts_with("ferme la bulle d'abord : `ecran touche Escape`"), "{suite}");
        assert!(suite.contains("e1 « Autoriser »") && suite.contains("e2 « Bloquer »"), "{suite}");
    }

    #[test]
    fn les_boutons_de_la_bulle_restent_cliquables() {
        let b = bureau();
        for id in ["e49", "e53", "e65"] {
            assert!(recouvrant(&b, &candidat(&b, id)).is_none(), "{id} fait partie de la bulle");
        }
    }

    #[test]
    fn un_dialogue_de_la_page_lu_par_atspi_n_est_pas_une_bulle() {
        // Au premier plan, l'arbre AT-SPI de Chrome porte aussi le contenu web : un bandeau `role=dialog` de la page
        // (sous le « document ») ne doit jamais faire refuser un clic sur son propre bouton « Accepter ».
        let mut b = bureau();
        let f = b.fenetres.get_mut(&0x70).expect("fenêtre");
        f.elements.retain(|e| e.id != "e49" && e.parent.as_deref() != Some("e49"));
        f.elements.push(el("e62", ":1.3/org/a11y/atspi/accessible/30", "document", "Connexion fictive", (56, 137, 1468, 1171), None));
        f.elements.push(el("e95", ":1.3/org/a11y/atspi/accessible/31", "dialogue", "", (300, 400, 600, 300), Some("e62")));
        f.elements.push(el("e96", "devtools|9415|P|c|f|l|1|40", "bouton", "Accepter", (500, 600, 100, 30), Some("e83")));
        assert!(bulles(&b, 0x70).is_empty());
        assert!(recouvrant(&b, &candidat(&b, "e96")).is_none());
    }

    #[test]
    fn sans_page_devtools_un_dialogue_n_est_pas_une_bulle() {
        // Une appli GTK avec une boîte de dialogue, ou une page lue par AT-SPI seul : pas notre affaire.
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(0x71, "Éditeur".into(), "gedit".into(), None, None);
        f.elements = vec![
            el("e1", ":1.9/a/1", "dialogue", "Enregistrer ?", (100, 100, 400, 200), None),
            el("e2", ":1.9/a/2", "bouton", "Valider", (200, 200, 80, 30), None),
        ];
        b.fenetres.insert(0x71, f);
        assert!(bulles(&b, 0x71).is_empty());
        assert!(recouvrant(&b, &candidat(&b, "e2")).is_none());
    }
}
