//! `ecran fenetre MOTIF --deplacer DX DY` : déplacement RELATIF d'une fenêtre, en pixels, après son activation
//! (`ecran.py:cmd_fenetre`, qui passait par `xdotool windowmove --relative`). Dernière forme de `fenetre` encore
//! confiée à l'ancien outil ; portée le 12/11/2026 (finitions).
//!
//! Le déplacement est demandé au gestionnaire de fenêtres (`_NET_MOVERESIZE_WINDOW`, gravité statique : la position
//! est celle de la fenêtre cliente) et la géométrie est RELUE : la réponse dit d'où à où la fenêtre est allée — une
//! fenêtre agrandie ne bouge pas, et on le voit.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde_json::json;

use crate::agir::gardes;
use crate::entrees::ConnexionX;
use crate::x11::{self, Geo};

/// Déplace la fenêtre de (dx, dy) et rend sa géométrie avant et après (relue, 600 ms au plus). Bloquant.
pub fn deplacer(display: Option<&str>, wid: u32, dx: i32, dy: i32) -> Result<(Geo, Geo), String> {
    let x = ConnexionX::ouvrir(display)?;
    let avant = x11::geometrie(&x, wid)?;
    // Gravité statique (10) ; x et y fournis (bits 8 et 9) ; source « pager » (2 << 12), toujours honorée par mutter.
    let drapeaux = 10 | (1 << 8) | (1 << 9) | (2 << 12);
    x11::message_racine(
        &x,
        wid,
        "_NET_MOVERESIZE_WINDOW",
        [drapeaux, (avant.x + dx) as u32, (avant.y + dy) as u32, 0, 0],
    )?;
    let fin = Instant::now() + Duration::from_millis(600);
    loop {
        std::thread::sleep(Duration::from_millis(30));
        let apres = x11::geometrie(&x, wid)?;
        if (apres.x, apres.y) != (avant.x, avant.y) || Instant::now() >= fin {
            return Ok((avant, apres));
        }
    }
}

/// Le corps de `POST /deplacer`.
#[derive(serde::Deserialize)]
pub struct Demande {
    motif: String,
    lecteur: String,
    #[serde(default)]
    etat: Option<String>,
    dx: i32,
    dy: i32,
}

/// `POST /deplacer` : route qui agit (jeton exigé). Garde-fous d'une action (STOP, réservation du détenteur), et la
/// fenêtre doit être l'ACTIVE : la commande vient de l'activer par `/fenetre`, qui a jugé la règle des fenêtres de
/// l'utilisateur — une fenêtre qui n'est pas passée par là n'est jamais déplacée.
pub async fn route(
    axum::extract::State(e): axum::extract::State<crate::pont::Etat>,
    corps: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let rendre = |code: ecran_commun::Code, message: String, plus: serde_json::Value| {
        let mut v = json!({"ok": code == ecran_commun::Code::Succes, "code": code.valeur(), "message": message});
        if let (Some(o), serde_json::Value::Object(p)) = (v.as_object_mut(), plus) {
            o.extend(p);
        }
        (StatusCode::OK, axum::Json(v)).into_response()
    };
    let d: Demande = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, axum::Json(json!({"erreur": "requête illisible (JSON attendu)"})))
                .into_response()
        }
    };
    let dossiers = &e.milieu.dossiers;
    if d.etat.as_deref().is_some_and(|p| !gardes::meme_dossier(std::path::Path::new(p), &dossiers.etat)) {
        return rendre(
            ecran_commun::Code::Usage,
            format!("dossier d'état de la commande ≠ celui du service ({}) : rien n'est fait", dossiers.etat.display()),
            json!({}),
        );
    }
    if !(-5000..=5000).contains(&d.dx) || !(-5000..=5000).contains(&d.dy) {
        return rendre(ecran_commun::Code::Usage, "DX et DY : de -5000 à 5000 pixels".into(), json!({}));
    }
    let etat_pilote = gardes::lire(dossiers);
    let exiger_cadre = gardes::GardesFichiers::nouveau(dossiers.clone()).exiger_cadre;
    if let Err(r) = gardes::controler(&etat_pilote, &d.lecteur, exiger_cadre)
        .and_then(|_| gardes::exiger_detenteur(&etat_pilote, &d.lecteur))
    {
        return rendre(r.code, r.message, json!({"suite": r.suite}));
    }
    let display = e.milieu.display.clone();
    let liste = match crate::pont::bureau::borne(Duration::from_secs(5), {
        let display = display.clone();
        move || crate::pont::bureau::lister(display.as_deref())
    })
    .await
    {
        Ok(l) => l,
        Err(m) => return rendre(ecran_commun::Code::Usage, m, json!({})),
    };
    let pile: Vec<u32> = e.partage.read().await.empilement.clone();
    let choisie = match crate::pont::bureau::choisir(&liste.fenetres, &pile, &d.motif) {
        Ok((f, _)) => f.clone(),
        Err(m) => return rendre(ecran_commun::Code::Introuvable, m, json!({})),
    };
    if !choisie.active {
        return rendre(
            ecran_commun::Code::Introuvable,
            format!("« {} » ({}) n'est pas la fenêtre active : rien n'est déplacé", choisie.titre, choisie.id),
            json!({"suite": "`ecran fenetre MOTIF --deplacer DX DY` l'active d'abord"}),
        );
    }
    // Relecture du 12/11 : la route jugeait sur la seule activation faite AVANT par `/fenetre` — entre les deux, la
    // fenêtre active peut changer (l'utilisateur clique SA fenêtre dont le titre contient le motif). Règle 4 jugée ICI, sur la
    // fenêtre choisie (provenance comprise) ; jamais une fenêtre de l'utilisateur, même avec `--dans`.
    let mut garde = gardes::GardesFichiers::nouveau(dossiers.clone());
    garde.partage = Some(e.partage.clone());
    garde.juge = crate::navigateur::registre::Juge::du_milieu(e.milieu);
    let mut c = crate::agir::Candidat::vide();
    c.wid = Some(choisie.wid);
    c.fenetre = Some(choisie.titre.clone());
    c.app = Some(choisie.classe.clone());
    let info = garde.info(c.wid).await;
    if let Some(f) = gardes::fenetre_de_l_utilisateur_avec(&c, info.as_ref(), None) {
        return rendre(
            ecran_commun::Code::Usage,
            format!("« {f} » est une fenêtre de l'utilisateur : elle n'est jamais déplacée (règle 4)"),
            json!({}),
        );
    }
    // Une seule chose à la fois sur l'écran (tour du moteur) ; la souris immobile ; STOP et réservation RELUS après
    // l'attente du tour.
    let _tour = match e.moteur.tour_pour(false, Duration::from_secs(10)).await {
        Ok(t) => t,
        Err(crate::agir::TourRefuse::GesteEnCours(a)) => {
            return rendre(ecran_commun::Code::Introuvable, format!("{} : rien n'est déplacé", a.refus_second_geste("fenetre --deplacer")), json!({}))
        }
        Err(crate::agir::TourRefuse::Echeance) => {
            return rendre(ecran_commun::Code::Introuvable, "une autre action est en cours : rien n'est déplacé".into(), json!({}))
        }
    };
    let etat_pilote = gardes::lire(dossiers);
    if let Err(r) = gardes::controler(&etat_pilote, &d.lecteur, exiger_cadre)
        .and_then(|_| gardes::exiger_detenteur(&etat_pilote, &d.lecteur))
    {
        return rendre(r.code, r.message, json!({"suite": r.suite}));
    }
    if let Err(r) = crate::pont::souris_immobile(&e).await {
        return rendre(r.code, r.message, json!({"suite": r.suite}));
    }
    let _en_cours = crate::agir::ActionEnCours::decrite(crate::agir::ActionDecrite::nouvelle(
        &d.lecteur,
        "fenetre --deplacer",
        &d.motif,
        false,
        &dossiers.etat,
    ));
    let (wid, dx, dy) = (choisie.wid, d.dx, d.dy);
    let r = crate::pont::bureau::borne(Duration::from_secs(4), move || deplacer(display.as_deref(), wid, dx, dy)).await;
    gardes::journaliser(
        dossiers,
        &json!({"ts": gardes::horodatage_local(std::time::SystemTime::now()), "agent": d.lecteur,
                "commande": "fenetre", "args": [d.motif, "--deplacer", d.dx.to_string(), d.dy.to_string()],
                "sortie": if r.is_ok() { 0 } else { 2 }, "fenetre": choisie.titre, "par": "ecran-service"}),
    );
    match r {
        Ok((avant, apres)) => rendre(
            ecran_commun::Code::Succes,
            String::new(),
            json!({"titre": choisie.titre, "id": choisie.id, "avant": [avant.x, avant.y],
                   "apres": [apres.x, apres.y, apres.l, apres.h]}),
        ),
        Err(m) => rendre(ecran_commun::Code::Introuvable, format!("déplacement : {m}"), json!({})),
    }
}
