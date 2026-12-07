//! Défaut 2 de l'essai réel (11/11/2026) : `regard --fenetre MOTIF --tout` sortait TOUTES les fenêtres.

use crate::modele::{maintenant, Bureau, Fenetre, Lecture, Lu};
use crate::regard::{page, Options};
use crate::x11::Geo;

fn lu(cle: &str, role: &str, nom: &str, y: i32) -> Lu {
    Lu {
        cle_source: cle.into(),
        role: role.into(),
        role_atspi: role.into(),
        nom: nom.into(),
        texte: None,
        valeur: None,
        etats: vec![],
        x: 120,
        y,
        w: 100,
        h: 30,
        parent_cle: None,
        profondeur: 1,
        enfants: 0,
        source: None,
    }
}

fn lecture(els: Vec<Lu>) -> Lecture {
    Lecture {
        elements: Some(els),
        source: "atspi".into(),
        voie: "cache",
        tronquee: false,
        lecture_ms: 3,
        observe_a: maintenant(),
        lisible: true,
        scene: None,
    }
}

fn bureau_a_deux_fenetres() -> Bureau {
    let mut b = Bureau::nouveau();
    b.largeur = 2560;
    b.hauteur = 1440;
    for (wid, titre, app) in [(7, "Calculatrice", "gnome-calculator"), (9, "Brouillon — Éditeur", "gedit")] {
        let geo = Geo { x: 100, y: 100, l: 800, h: 600, marges: (0, 0, 0, 0) };
        let mut f = Fenetre::nouvelle(wid, titre.into(), app.into(), Some(40 + wid), Some(geo));
        f.active = wid == 7;
        b.fenetres.insert(wid, f);
    }
    b.active = 7;
    b.empilement = vec![9, 7];
    b.enregistrer(7, lecture(vec![lu(":1.9/a/1", "bouton", "Égal", 120)]));
    b.enregistrer(9, lecture(vec![lu(":1.11/a/1", "bouton", "Enregistrer", 160)]));
    b
}

fn rendre(fenetre: Option<&str>, tout: bool) -> String {
    let b = bureau_a_deux_fenetres();
    page(
        &b,
        &Options {
            lecteur: "claude".into(),
            fenetre: fenetre.map(String::from),
            tout,
            ..Default::default()
        },
    )
}

#[test]
fn fenetre_et_tout_ne_sortent_que_la_fenetre_demandee() {
    let p = rendre(Some("Brouillon"), true);
    assert!(p.contains("bouton « Enregistrer »"), "{p}");
    assert!(!p.contains("Calculatrice") && !p.contains("« Égal »"), "l'autre fenêtre ne doit pas sortir :\n{p}");
    // Le motif vaut aussi pour le nom de l'application.
    let p = rendre(Some("gnome-calc"), true);
    assert!(p.contains("« Égal »") && !p.contains("Enregistrer"), "{p}");
}

#[test]
fn fenetre_sans_tout_inchange_et_tout_seul_sort_tout() {
    let p = rendre(Some("Brouillon"), false);
    assert!(p.contains("bouton « Enregistrer »") && !p.contains("« Égal »"), "{p}");
    // `--tout` sans motif : toutes les fenêtres, détaillées (comportement d'avant, gardé).
    let p = rendre(None, true);
    assert!(p.contains("« Égal »") && p.contains("« Enregistrer »"), "{p}");
    // Ni l'un ni l'autre : l'active en détail, l'autre en une ligne.
    let p = rendre(None, false);
    assert!(p.contains("« Égal »") && p.contains("Brouillon") && !p.contains("« Enregistrer »"), "{p}");
    // Un motif qui ne correspond à rien : la page le dit, sans rien sortir d'autre.
    let p = rendre(Some("Absente"), true);
    assert!(p.contains("aucune fenêtre active détaillée") && !p.contains("« Égal »"), "{p}");
}
