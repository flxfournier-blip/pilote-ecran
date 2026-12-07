//! Tests sans écran : le modèle (identités, deltas, diff par lecteur, hors vue) et le rendu.

use crate::modele::{maintenant, Bureau, Fenetre, Lecture, Lu, SHELL};
use crate::regard::{page, Options};
use crate::x11::Geo;

fn lu(cle: &str, role: &str, nom: &str, x: i32, y: i32) -> Lu {
    Lu {
        cle_source: cle.into(),
        role: role.into(),
        role_atspi: role.into(),
        nom: nom.into(),
        texte: None,
        valeur: None,
        etats: vec![],
        x,
        y,
        w: 100,
        h: 30,
        parent_cle: None,
        profondeur: 1,
        enfants: 0,
        source: None,
    }
}

#[test]
fn positionnement_par_les_pixels() {
    use crate::pixels::{mal_positionne, positionner, Ligne};
    let zone = (0, 0, 2560, 1440);
    let mut els = vec![
        lu(":1.14/icone/1", "texte", "Dossier personnel", 0, 0),
        lu(
            ":1.14/icone/2",
            "texte",
            "Reunion_Atlas_15-09-2026_deroule.pdf",
            0,
            0,
        ),
    ];
    for e in els.iter_mut() {
        e.w = 2560;
        e.h = 1440;
    }
    let mal: Vec<usize> = els
        .iter()
        .enumerate()
        .filter(|(_, l)| mal_positionne(l, zone))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(mal, vec![0, 1]);
    let lignes = vec![
        Ligne {
            texte: "Dossier personnel".into(),
            x: 2340,
            y: 120,
            w: 150,
            h: 18,
            confiance: 90.0,
        },
        Ligne {
            texte: "Reunion_Atlas_15-".into(),
            x: 2330,
            y: 260,
            w: 160,
            h: 18,
            confiance: 85.0,
        },
        Ligne {
            texte: "Corbeille".into(),
            x: 2350,
            y: 40,
            w: 80,
            h: 18,
            confiance: 92.0,
        },
    ];
    assert_eq!(positionner(&mut els, &lignes, &mal), 2);
    assert_eq!((els[0].x, els[0].y), (2340, 120));
    assert_eq!(els[0].source.as_deref(), Some("atspi+ocr"));
    assert_eq!(
        (els[1].x, els[1].y),
        (2330, 260),
        "le nom long est retrouvé par sa première ligne"
    );
}

#[test]
fn image_reduite_et_empreintes() {
    use crate::pixels::{ecart, redimensionner, vignette, Image};
    let (w, h) = (2560u32, 1440u32);
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    // Un rectangle clair en haut à gauche sur fond noir.
    for y in 0..200 {
        for x in 0..400 {
            let k = ((y * w + x) * 3) as usize;
            rgb[k] = 230;
            rgb[k + 1] = 230;
            rgb[k + 2] = 230;
        }
    }
    let img = Image { w, h, rgb };
    let petite = redimensionner(&img, 1288);
    assert_eq!(petite.w % 28, 0);
    assert!(petite.w <= 1288 && petite.h < 800);
    let claire = vignette(&img, 0, 0, 400, 200);
    let sombre = vignette(&img, 1000, 1000, 400, 200);
    assert!(claire.iter().all(|v| *v > 200));
    assert!(ecart(&claire, &claire) == 0.0);
    assert!(
        ecart(&claire, &sombre) > 0.5,
        "une empreinte différente doit s'écarter"
    );
}

#[test]
fn captcha_signale_jamais_resolu() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![lu(
            ":1.9/a/1",
            "case",
            "Je ne suis pas un robot",
            120,
            120,
        )]),
    );
    let d = b.fenetres[&7].deduction();
    assert_eq!(d["captcha"], true);
    assert!(d["attend"].as_str().unwrap().contains("CAPTCHA"));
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

fn bureau_avec_fenetre() -> Bureau {
    let mut b = Bureau::nouveau();
    b.largeur = 2560;
    b.hauteur = 1440;
    let mut f = Fenetre::nouvelle(
        7,
        "Essai".into(),
        "appli".into(),
        Some(42),
        Some(Geo {
            x: 100,
            y: 100,
            l: 800,
            h: 600,
            marges: (0, 0, 0, 0),
        }),
    );
    f.active = true;
    b.fenetres.insert(7, f);
    b.active = 7;
    b.empilement = vec![7];
    b
}

#[test]
fn identite_stable_et_jamais_reattribuee() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![
            lu(":1.9/a/1", "bouton", "Envoyer", 120, 120),
            lu(":1.9/a/2", "champ", "Nom", 120, 200),
        ]),
    );
    let ids: Vec<String> = b.fenetres[&7]
        .elements
        .iter()
        .map(|e| e.id.clone())
        .collect();
    assert_eq!(ids, vec!["e1", "e2"]);
    // Le bouton disparaît puis revient : même objet, même identité ; un nouvel objet reçoit e3.
    b.enregistrer(7, lecture(vec![lu(":1.9/a/2", "champ", "Nom", 120, 200)]));
    b.enregistrer(
        7,
        lecture(vec![
            lu(":1.9/a/1", "bouton", "Envoyer", 120, 120),
            lu(":1.9/a/3", "lien", "Aide", 120, 300),
        ]),
    );
    let ids: Vec<String> = b.fenetres[&7]
        .elements
        .iter()
        .map(|e| e.id.clone())
        .collect();
    assert_eq!(ids, vec!["e1", "e3"]);
}

#[test]
fn relecture_identique_ne_produit_aucun_delta() {
    let mut b = bureau_avec_fenetre();
    let d1 = b.enregistrer(
        7,
        lecture(vec![lu(":1.9/a/1", "bouton", "Envoyer", 120, 120)]),
    );
    assert!(d1.is_some());
    let rev = b.revision;
    std::thread::sleep(std::time::Duration::from_millis(5));
    let d2 = b.enregistrer(
        7,
        lecture(vec![lu(":1.9/a/1", "bouton", "Envoyer", 120, 120)]),
    );
    assert!(
        d2.is_none(),
        "une relecture identique ne doit pas publier de révision"
    );
    assert_eq!(b.revision, rev);
}

#[test]
fn delta_detaille_ajouts_modifications_retraits() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![
            lu(":1.9/a/1", "bouton", "Envoyer", 120, 120),
            lu(":1.9/a/2", "champ", "Nom", 120, 200),
        ]),
    );
    let mut modifie = lu(":1.9/a/2", "champ", "Nom", 120, 200);
    modifie.texte = Some("Jean".into());
    let d = b
        .enregistrer(
            7,
            lecture(vec![modifie, lu(":1.9/a/3", "lien", "Aide", 120, 300)]),
        )
        .expect("delta");
    assert_eq!(d["type"], "fenetre");
    assert_eq!(d["ajoutes"].as_array().unwrap().len(), 1);
    assert_eq!(d["modifies"].as_array().unwrap().len(), 1);
    assert_eq!(
        d["retires"].as_array().unwrap(),
        &vec![serde_json::json!("e1")]
    );
    assert_eq!(
        d["precedent"].as_u64().unwrap() + 1,
        d["revision"].as_u64().unwrap()
    );
}

#[test]
fn hors_vue_quand_le_centre_sort_de_la_fenetre() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![
            lu(":1.9/a/1", "bouton", "Visible", 120, 120),
            lu(":1.9/a/2", "bouton", "Défilé", 120, 900),
        ]),
    );
    let els = &b.fenetres[&7].elements;
    assert!(!els[0].hors_vue);
    assert!(
        els[1].hors_vue,
        "un élément sous le bord de la fenêtre est hors vue"
    );
}

#[test]
fn diff_par_lecteur_independant() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![lu(":1.9/a/1", "bouton", "Envoyer", 120, 120)]),
    );
    assert!(b.diff("claude").premier);
    b.memoriser("claude");
    b.enregistrer(
        7,
        lecture(vec![
            lu(":1.9/a/1", "bouton", "Envoyer", 120, 120),
            lu(":1.9/a/2", "lien", "Aide", 120, 300),
        ]),
    );
    let dc = b.diff("claude");
    assert_eq!(dc.ajoutes.len(), 1);
    assert!(dc.retires.is_empty());
    // Codex n'a jamais regardé : pour lui, tout est nouveau ; la mémoire de Claude n'a pas bougé.
    assert!(b.diff("codex").premier);
    b.enregistrer(7, lecture(vec![lu(":1.9/a/2", "lien", "Aide", 120, 300)]));
    let dc = b.diff("claude");
    assert_eq!(dc.retires.len(), 1);
    assert_eq!(dc.retires[0].id, "e1");
}

#[test]
fn recouvrement_par_une_fenetre_au_dessus() {
    let mut b = bureau_avec_fenetre();
    let mut haut = Fenetre::nouvelle(
        9,
        "Dialogue".into(),
        "appli".into(),
        Some(42),
        Some(Geo {
            x: 300,
            y: 300,
            l: 200,
            h: 200,
            marges: (0, 0, 0, 0),
        }),
    );
    haut.visible = Some(true);
    b.fenetres.insert(9, haut);
    b.empilement = vec![7, 9];
    assert!(b.recouvert(7, 350, 350).is_some());
    assert!(b.recouvert(7, 150, 150).is_none());
    assert!(
        b.recouvert(9, 350, 350).is_none(),
        "la fenêtre du dessus n'est recouverte par personne"
    );
}

#[test]
fn page_marque_les_changements_et_les_references() {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(
        7,
        lecture(vec![lu(":1.9/a/1", "bouton", "Envoyer", 120, 120)]),
    );
    b.memoriser("claude");
    let mut focus = lu(":1.9/a/2", "champ", "Nom", 120, 200);
    focus.etats = vec!["focus".into()];
    b.enregistrer(
        7,
        lecture(vec![lu(":1.9/a/1", "bouton", "Envoyer", 120, 120), focus]),
    );
    let p = page(
        &b,
        &Options {
            lecteur: "claude".into(),
            ..Default::default()
        },
    );
    assert!(p.contains("✚ 1 nouveaux"), "{p}");
    assert!(p.contains("✚ champ « Nom » (focus)  e2"), "{p}");
    assert!(p.contains("bouton « Envoyer »  e1"), "{p}");
    assert!(p.contains("attend une saisie dans « Nom »"), "{p}");
}

#[test]
fn budget_garde_le_focus_et_les_dialogues() {
    let mut b = bureau_avec_fenetre();
    let mut els: Vec<Lu> = (0..300)
        .map(|i| {
            lu(
                &format!(":1.9/t/{i}"),
                "texte",
                &format!("ligne {i}"),
                120,
                120 + i,
            )
        })
        .collect();
    let mut d = lu(
        ":1.9/d",
        "dialogue",
        "Enregistrer les modifications ?",
        200,
        200,
    );
    d.profondeur = 1;
    els.push(d);
    let mut f = lu(":1.9/f", "champ", "Réponse", 200, 240);
    f.etats = vec!["focus".into()];
    els.push(f);
    b.enregistrer(7, lecture(els));
    let p = page(
        &b,
        &Options {
            lecteur: "x".into(),
            lignes: 40,
            ..Default::default()
        },
    );
    assert!(
        p.contains("dialogue « Enregistrer les modifications ? »"),
        "{p}"
    );
    assert!(p.contains("champ « Réponse » (focus)"), "{p}");
    assert!(p.contains("non montrés"), "{p}");
    assert!(p.lines().count() < 70, "{}", p.lines().count());
}

#[test]
fn fenetre_muette_renvoie_au_secours() {
    let b = bureau_avec_fenetre();
    let p = page(
        &b,
        &Options {
            lecteur: "x".into(),
            ..Default::default()
        },
    );
    assert!(p.contains("muette"), "{p}");
    assert!(p.contains("ecran voir"), "{p}");
}

#[test]
fn shell_et_contexte_dans_l_instantane() {
    let mut b = bureau_avec_fenetre();
    b.fenetres.insert(
        SHELL,
        Fenetre::nouvelle(
            SHELL,
            "barre du haut".into(),
            "gnome-shell".into(),
            None,
            None,
        ),
    );
    b.programmer(7);
    assert_eq!(
        b.prochaine(),
        None,
        "une demande de moins de 100 ms n'est pas encore prête"
    );
    let inst = b.instantane(None);
    assert_eq!(inst["sans_capture"], true);
    assert_eq!(inst["contexte"]["fenetre_active"], "0x7");
    assert_eq!(inst["fenetres"][0]["wid"], "0x7", "l'active en premier");
}

/// Relecture du 11/11 : le compteur des eN repartait de e1 à chaque démarrage ; un eN lu avant un redémarrage
/// désignait un AUTRE objet, et il était actionné. Repris d'un fichier, il ne réattribue jamais un ancien numéro.
#[test]
fn en_jamais_reattribue_apres_un_redemarrage() {
    let t = tempfile::tempdir().expect("tmp");
    let f = t.path().join("compteur-refs");
    let mut b = Bureau::nouveau();
    b.reprendre_compteur(f.clone(), 0);
    let premiers: Vec<String> = (0..5).map(|i| b.id_pour(&format!(":1.1/a/{i}"))).collect();
    assert_eq!(premiers[0], "e1");
    drop(b);
    // Le service redémarre : même fichier, mêmes clés vues dans un autre ordre.
    let mut b = Bureau::nouveau();
    b.reprendre_compteur(f.clone(), 0);
    let n = |id: &str| id[1..].parse::<u64>().expect("eN");
    for i in 0..5 {
        let id = b.id_pour(&format!(":1.1/autre/{i}"));
        assert!(
            premiers.iter().all(|p| n(&id) > n(p)),
            "{id} réutilise un numéro de la session précédente"
        );
    }
    // Sans fichier (poste, première fois) : on part au-delà de l'ancien regard.
    let mut b = Bureau::nouveau();
    b.reprendre_compteur(t.path().join("absent/compteur-refs"), 100_000);
    assert_eq!(b.id_pour("x"), "e100001");
}

// ---------------------------------------------------------------------------------------------------------------
// Défaut 4 de l'écran réel (12/11/2026) : juste après un clic, `regard` montrait la valeur d'avant (« relecture en
// attente ») — la relecture d'une fenêtre calme attendait son repos (jusqu'à 4 s) et le regard ne l'attendait pas.

/// Le libellé « Résultat » d'une appli d'essai, tel qu'une lecture le rend.
fn resultat(texte: &str) -> Lu {
    let mut l = lu(":1.9/a/9", "texte", "Résultat", 120, 400);
    l.texte = Some(texte.into());
    l
}

/// Un lecteur d'essai : l'ordonnancement d'`arbre::boucle` (prochaine fenêtre, génération au début, lecture
/// enregistrée, lecture finie, delta diffusé), qui lit « l'application » dans `appli`.
async fn lecteur_d_essai(
    partage: crate::Partage,
    diffusion: tokio::sync::broadcast::Sender<serde_json::Value>,
    appli: std::sync::Arc<std::sync::Mutex<String>>,
    fin: tokio::time::Instant,
) {
    let reveil = partage.read().await.reveil.clone();
    while tokio::time::Instant::now() < fin {
        let suivante = partage.read().await.prochaine();
        if let Some(w) = suivante {
            let g = {
                let mut b = partage.write().await;
                b.derniers_essais.insert(w, maintenant());
                b.generations.get(&w).copied().unwrap_or(0)
            };
            let texte = appli.lock().unwrap().clone();
            let mut b = partage.write().await;
            let d = b.enregistrer(w, lecture(vec![resultat(&texte)]));
            b.lecture_finie(w, g);
            if let Some(d) = d {
                let _ = diffusion.send(d);
            }
            continue;
        }
        tokio::select! {
            _ = reveil.notified() => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
        }
    }
}

/// La fenêtre 7 lue (« clics=0 ») et calme depuis longtemps : son repos est monté à 4 s, elle vient d'être relue.
fn bureau_calme() -> Bureau {
    let mut b = bureau_avec_fenetre();
    b.enregistrer(7, lecture(vec![resultat("résultat : clics=0")]));
    b.repos.insert(7, 4.0);
    b.derniers_essais.insert(7, maintenant());
    b
}

#[tokio::test]
async fn regard_apres_un_changement_attend_la_relecture_pressee() {
    use crate::agir::verifier::{attendre_relectures, ATTENTE_REGARD};
    use crate::regard::relectures_attendues;
    use std::sync::{Arc, Mutex};
    use tokio::time::{Duration, Instant};

    let partage: crate::Partage = Arc::new(tokio::sync::RwLock::new(bureau_calme()));
    let (diffusion, _) = tokio::sync::broadcast::channel(64);
    let appli = Arc::new(Mutex::new("résultat : clics=0".to_string()));
    tokio::spawn(lecteur_d_essai(
        partage.clone(),
        diffusion.clone(),
        appli.clone(),
        Instant::now() + Duration::from_secs(4),
    ));
    // Le clic : l'application change son libellé et l'annonce (événement AT-SPI → `programmer`).
    *appli.lock().unwrap() = "résultat : clics=1".into();
    partage.write().await.programmer(7);
    // Sans relecture pressée, le repos de 4 s la retient : c'est le défaut (le regard montrait « clics=0 »).
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(partage.read().await.prochaine(), None, "le repos retient la relecture");
    assert!(page(&*partage.read().await, &Options::default()).contains("clics=0"));

    // Le regard : la relecture en attente est pressée et attendue, bornée.
    let o = Options {
        lecteur: "claude".into(),
        ..Default::default()
    };
    let attendues = relectures_attendues(&*partage.read().await, &o);
    assert_eq!(attendues.len(), 1, "{attendues:?}");
    let t0 = Instant::now();
    {
        let mut b = partage.write().await;
        for (w, _) in &attendues {
            assert!(b.presser(*w));
        }
    }
    let restantes = attendre_relectures(&partage, &diffusion, &attendues, t0 + ATTENTE_REGARD).await;
    assert!(restantes.is_empty(), "relue à temps : {restantes:?}");
    assert!(t0.elapsed() < Duration::from_millis(1000), "attente {:?}", t0.elapsed());
    let p = page(&*partage.read().await, &o);
    assert!(p.contains("clics=1") && !p.contains("clics=0"), "{p}");
    assert!(!p.contains("relecture en attente"), "{p}");
    // Plus rien en attente : le regard suivant n'attend rien.
    assert!(relectures_attendues(&*partage.read().await, &o).is_empty());
}

#[test]
fn filet_de_securite_ne_fait_rien_attendre() {
    let mut b = bureau_calme();
    let g = b.generations.get(&7).copied().unwrap_or(0);
    b.programmer_filet(7);
    assert!(b.a_relire.contains_key(&7), "le contrôle est bien demandé au lecteur");
    assert_eq!(b.generations.get(&7).copied().unwrap_or(0), g, "aucun changement déclaré");
    assert_eq!(b.fenetres[&7].etat, "observe", "pas « à relire » : rien ne dit qu'elle a changé");
    assert!(crate::regard::relectures_attendues(&b, &Options::default()).is_empty());
}

#[test]
fn signal_pendant_la_lecture_la_laisse_a_relire() {
    let mut b = bureau_calme();
    b.programmer(7);
    // Le lecteur commence (génération notée), un nouveau signal arrive pendant la lecture.
    let g = b.generations[&7];
    b.derniers_essais.insert(7, maintenant());
    b.programmer(7);
    b.enregistrer(7, lecture(vec![resultat("résultat : clics=1")]));
    b.lecture_finie(7, g);
    assert_eq!(b.fenetres[&7].etat, "a_relire", "l'enregistrement ne doit plus remettre « observé »");
    assert!(b.relecture_due(7) && b.a_relire.contains_key(&7));
    assert!(b.relue_depuis(7, g) && !b.relue_depuis(7, g + 1));
    // La lecture suivante, commencée après le signal, rattrape.
    let g2 = b.generations[&7];
    b.enregistrer(7, lecture(vec![resultat("résultat : clics=2")]));
    b.lecture_finie(7, g2);
    assert_eq!(b.fenetres[&7].etat, "observe");
    assert!(!b.relecture_due(7) && !b.a_relire.contains_key(&7));
}

#[test]
fn evenement_rapproche_compte_si_une_lecture_a_commence() {
    let mut b = bureau_calme();
    let marque = maintenant();
    b.programmer(7);
    // La demande attend son tour : un événement 50 ms plus tard s'y fond.
    b.derniers_essais.insert(7, marque - 1.0);
    assert!(b.signal_en_file(7, Some(marque), marque + 0.05));
    // Une lecture a commencé depuis la marque : elle a pu se faire avant ce changement, l'événement compte.
    b.derniers_essais.insert(7, marque + 0.02);
    assert!(!b.signal_en_file(7, Some(marque), marque + 0.05));
    // Hors de la fenêtre de 150 ms, ou sans marque : il compte toujours.
    b.derniers_essais.insert(7, marque - 1.0);
    assert!(!b.signal_en_file(7, Some(marque), marque + 0.2));
    assert!(!b.signal_en_file(7, None, marque));
}

#[test]
fn jamais_pressee_shell_pixels_video() {
    let mut b = bureau_calme();
    b.fenetres.insert(
        SHELL,
        Fenetre::nouvelle(SHELL, "barre du haut".into(), "gnome-shell".into(), None, None),
    );
    assert!(!b.presser(SHELL), "gnome-shell garde sa propre garde (plantage du 12/11)");
    assert!(!b.a_relire.contains_key(&SHELL));
    let mut f = Fenetre::nouvelle(8, "Muette".into(), "tk".into(), Some(43), None);
    f.etat = "indisponible";
    b.fenetres.insert(8, f);
    assert!(!b.presser(8), "une fenêtre sans source se lit sur ses pixels (tesseract)");
    let mut ocr = resultat("Valider");
    ocr.source = Some("ocr".into());
    b.enregistrer(8, lecture(vec![ocr]));
    assert!(!b.presser(8), "lue sur ses pixels : son rythme (5 s) est gardé");
    b.fenetres.get_mut(&7).unwrap().dessin.continu = true;
    assert!(!b.presser(7), "une vidéo change sans cesse");
    b.fenetres.get_mut(&7).unwrap().dessin.continu = false;
    assert!(b.presser(7));
    assert!(b.a_relire.contains_key(&7) && b.presses.contains_key(&7));
    assert_eq!(b.fenetres[&7].etat, "observe", "presser ne déclare rien dépassé");
}

#[test]
fn relecture_pressee_passe_outre_le_repos() {
    let mut b = bureau_calme();
    b.programmer(7);
    b.a_relire.insert(7, maintenant() - 0.2);
    assert_eq!(b.prochaine(), None, "repos de 4 s");
    assert!(b.presser(7));
    assert_eq!(b.prochaine(), Some(7));
    // Une lecture commencée AVANT la demande ne la sert pas ; celle d'après, si : une seule fois, puis le repos.
    let g = b.generations[&7];
    b.derniers_essais.insert(7, maintenant() - 0.05);
    b.lecture_finie(7, g);
    assert!(b.presses.contains_key(&7), "lecture commencée avant la demande");
    b.derniers_essais.insert(7, maintenant());
    b.lecture_finie(7, g);
    assert!(!b.presses.contains_key(&7), "servie");
    b.programmer(7);
    b.a_relire.insert(7, maintenant() - 0.2);
    assert_eq!(b.prochaine(), None, "un signal suivant reprend le rythme normal (une appli bavarde)");
    // Une demande jamais servie s'éteint après DUREE_PRESSE.
    b.presses.insert(7, maintenant() - crate::modele::DUREE_PRESSE - 0.1);
    assert_eq!(b.prochaine(), None);
}

#[test]
fn page_dit_une_relecture_attendue_sans_arrivee() {
    let mut b = bureau_calme();
    b.programmer(7);
    let o = Options {
        lecteur: "claude".into(),
        en_relecture: [7].into_iter().collect(),
        attente_ms: 1500,
        ..Default::default()
    };
    let p = page(&b, &o);
    assert!(
        p.contains("relecture en attente (pas finie après 1,5 s d'attente : `ecran lire eN` fait foi)"),
        "{p}"
    );
    // Sans attente vaine, une fenêtre tout juste signalée ne dit rien (lue il y a moins de 1,5 s).
    let p = page(&b, &Options::default());
    assert!(!p.contains("relecture en attente"), "{p}");
}
