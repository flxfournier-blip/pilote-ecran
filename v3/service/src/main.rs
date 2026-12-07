//! ecran-service — l'écran en données vivantes pour un agent, sans capture (copie du service `regard`), et le
//! moteur d'actions d'ecran v3 (`agir/`, routes `POST /agir`, `POST /trouver`, `GET /journal`).
//!
//! Trois sources, une vérité : X11 (fenêtres, géométrie, redessins), AT-SPI (contenu), annonces
//! des applications. Un modèle versionné, des identités stables, un diff par lecteur, un pont
//! HTTP local. Le milieu (affichage, bus AT-SPI, dossier d'état, port) est fixé au démarrage (`milieu.rs`).

mod agir;
mod alerte;
mod arbre;
mod devtools;
mod entrees;
mod finitions;
mod image;
mod milieu;
mod modele;
mod navigateur;
mod pixels;
mod pont;
mod poste;
mod qwen;
mod regard;
mod shell;
#[cfg(test)]
mod tests;
mod veille;
mod x11;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, RwLock};

use modele::{maintenant, Bureau, Fenetre, Wid, SHELL};
use x11::Evenement;

pub type Partage = Arc<RwLock<Bureau>>;

fn log(s: &str) {
    eprintln!("{} {s}", modele::heure(maintenant()));
}

/// L'arrêt demandé — SIGTERM (systemd, `banc.sh demonter`) ou SIGINT : une ligne au journal du service (quel signal,
/// l'heure), l'événement `veille/arret` et le dernier état si la veille tourne, la capture `ecran api` en cours
/// écrite telle qu'elle est (2 s au plus), puis la sortie, code 0. Relecture finale du 04/12 (C42) : ce chemin était
/// tenu par la veille seule — rien au journal du service, la capture en cours perdue sans un mot, et, la veille
/// éteinte (`ECRAN_VEILLE=0`), aucun traitement du tout.
async fn guetter_l_arret() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut terme), Ok(mut interruption)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
        return;
    };
    let nom = tokio::select! {
        _ = terme.recv() => "SIGTERM",
        _ = interruption.recv() => "SIGINT",
    };
    log(&format!("arrêt demandé ({nom}) : le service s'arrête"));
    if let Some(v) = veille::get() {
        v.arreter();
    }
    match tokio::time::timeout(Duration::from_secs(2), navigateur::api::ecrire_a_l_arret()).await {
        Ok(Some(ligne)) => log(&ligne),
        Ok(None) => {}
        Err(_) => log("capture en cours NON écrite à l'arrêt du service : 2 s n'ont pas suffi"),
    }
    // Un court répit pour qui d'autre range en sortant, puis la fin (comme le signal l'aurait fait).
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::process::exit(0);
}

/// Les fichiers du pilote (`stop`, `pilote`) : réservation et arrêt, lus sans les modifier.
pub(crate) fn lire_pilote(dossier: &str) -> Value {
    let stop = std::fs::read_to_string(format!("{dossier}/stop"))
        .ok()
        .map(|s| s.trim().to_string());
    let pilote = std::fs::read_to_string(format!("{dossier}/pilote"))
        .ok()
        .map(|s| s.trim().to_string());
    match (stop, pilote) {
        (None, None) => Value::Null,
        (s, p) => {
            // `pilote` est un JSON écrit par `ecran` ({"agent": …, …}) ; à défaut, le premier mot.
            let agent = p.as_ref().and_then(|p| {
                serde_json::from_str::<Value>(p)
                    .ok()
                    .and_then(|v| {
                        v.get("agent")
                            .and_then(|a| a.as_str())
                            .map(|a| a.to_string())
                    })
                    .or_else(|| p.split_whitespace().next().map(|a| a.to_string()))
            });
            json!({"stop": s, "agent": agent, "reservation": p})
        }
    }
}

fn est_cadre(titre: &str) -> bool {
    titre.to_lowercase().contains("pilote l'écran")
}

fn main() {
    // Avant tout fil (finitions) : rôle « tenir le presse-papiers », réglages de l'allocateur, affichage vivant.
    let preparation = finitions::avant_les_fils();
    match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(moteur) => moteur.block_on(principal(preparation)),
        Err(e) => {
            eprintln!("✗ ecran-service ne démarre pas : moteur tokio impossible ({e})");
            std::process::exit(1);
        }
    }
}

async fn principal(preparation: finitions::Preparation) {
    // Le milieu : ECRAN_PORT (sinon REGARD_PORT, sinon 8793), PILOTE_ETAT, DISPLAY tel quel (jamais remplacé),
    // REGARD_CDP_PORTS. Un essai (PILOTE_ETAT détourné) hors banc ou sur un port du poste est refusé ici.
    let milieu = match milieu::Milieu::depuis_env() {
        Ok(m) => milieu::installer(m),
        Err(e) => {
            eprintln!("✗ ecran-service ne démarre pas : {e}");
            std::process::exit(1);
        }
    };
    let port = milieu.port;
    let dossier = milieu.dossiers.etat.to_string_lossy().to_string();
    let display = milieu.display.clone();
    // Les `eN` ne se réattribuent jamais d'une session à l'autre : compteur repris d'un fichier. Sur le poste, à
    // côté du journal (survit au redémarrage de la session), et au-delà de l'ancien regard (qui part de e1) ; en
    // essai, dans le dossier d'état du banc.
    let mut bureau = Bureau::nouveau();
    // Les champs remplis en `--secret` avant un redémarrage restent masqués (clés seulement, fichier 0600).
    bureau.secrets = crate::finitions::secrets::charger(&milieu.dossiers.etat);
    if milieu.essai {
        bureau.reprendre_compteur(milieu.dossiers.chemin("compteur-refs"), 0);
    } else {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        bureau.reprendre_compteur(
            std::path::PathBuf::from(home).join(".local/state/pilote-ecran/compteur-refs"),
            100_000,
        );
    }
    // Le réveil du lecteur est celui du modèle : une relecture pressée (`Bureau::presser`) le sonne elle-même.
    let reveil = bureau.reveil.clone();
    let partage: Partage = Arc::new(RwLock::new(bureau));
    let (diffusion, _) = broadcast::channel::<Value>(512);
    let (cibles_tx, cibles_rx) = mpsc::channel::<arbre::Demande>(8);
    log(&format!(
        "ecran-service démarre : port {port}, affichage {}, état du pilote dans {dossier} ({}), DevTools {:?}{}",
        display.as_deref().unwrap_or("AUCUN (X11 indisponible)"),
        if milieu.essai { "ESSAI" } else { "poste réel" },
        milieu.ports_cdp,
        if milieu.cdp_ecartes.is_empty() {
            String::new()
        } else {
            format!(" (écartés en essai : {:?})", milieu.cdp_ecartes)
        }
    ));

    // Finitions : affichage retrouvé, confinement AppArmor, jeton des routes qui agissent, entretien de la mémoire.
    if let Err(e) = finitions::au_demarrage(milieu, &preparation, log) {
        eprintln!("✗ ecran-service ne démarre pas : {e}");
        std::process::exit(1);
    }

    // Keycodes restés prêtés par une frappe interrompue (arrêt brutal du service) : rendus au démarrage, sur une
    // connexion à part bornée (le module physique les rend aussi au début de chaque frappe).
    if let Some(d) = display.clone() {
        let fichier = milieu.dossiers.chemin(agir::physique::FICHIER_EMPRUNTS);
        if fichier.exists() {
            let r = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::task::spawn_blocking(move || {
                    let x = entrees::ConnexionX::ouvrir(Some(&d))?;
                    x.borner(Some(std::time::Instant::now() + std::time::Duration::from_secs(2)));
                    entrees::reparer_emprunts(&x, &fichier)
                }),
            )
            .await;
            match r {
                Ok(Ok(Ok(n))) if n > 0 => log(&format!("{n} keycode(s) prêté(s) rendu(s) au démarrage")),
                Ok(Ok(Err(e))) => log(&format!("keycodes prêtés non rendus au démarrage : {e}")),
                Err(_) | Ok(Err(_)) => log("keycodes prêtés : pas de réponse X11 au démarrage"),
                _ => {}
            }
        }
    }

    // X11 : un fil bloquant, des événements typés.
    let (x_tx, mut x_rx) = mpsc::unbounded_channel::<Evenement>();
    {
        let display = display.clone();
        std::thread::Builder::new()
            .name("x11".into())
            .spawn(move || x11::fil(display, x_tx))
            .expect("fil X11");
    }
    // DevTools : les pages des navigateurs lancés avec un port de débogage, devant ou derrière.
    let dev = devtools::Devtools::nouveau(partage.clone(), reveil.clone());
    tokio::spawn(dev.clone().scruter());
    // La veille : l'écran en ÉVÉNEMENTS (veille.jsonl, etat.json, pont de compatibilité 8792), dans ses propres
    // tâches et sur ses propres connexions ; démarrée avant le pont HTTP, qui sert ses routes (ECRAN_VEILLE=0 l'éteint).
    veille::demarrer(milieu, partage.clone(), dev.clone());
    tokio::spawn(guetter_l_arret());
    // AT-SPI : le lecteur (lectures, cibles) et l'écoute des événements.
    {
        let (p, d, r, dv) = (
            partage.clone(),
            diffusion.clone(),
            reveil.clone(),
            dev.clone(),
        );
        tokio::spawn(async move { arbre::boucle(p, d, r, cibles_rx, dv).await });
    }
    // Le moteur d'actions : ses demandes AT-SPI passent par le même canal que les lectures.
    let moteur = {
        let r = agir::Ressources {
            partage: partage.clone(),
            lecteur: cibles_tx.clone(),
            devtools: dev.clone(),
            diffusion: diffusion.clone(),
            milieu,
        };
        Arc::new(agir::Moteur::nouveau(&r))
    };
    // Le poste partagé : le cadre et la vigie, tenus tant qu'une réservation dure (fils à part, X11 bloquant).
    poste::lancer(milieu, partage.clone());
    // Le pont HTTP.
    {
        let etat = pont::Etat {
            partage: partage.clone(),
            diffusion: diffusion.clone(),
            cibles: cibles_tx,
            devtools: dev.clone(),
            demarre: maintenant(),
            moteur,
            milieu,
        };
        tokio::spawn(async move {
            if let Err(e) = pont::servir(etat, port).await {
                eprintln!("pont HTTP impossible sur 127.0.0.1:{port} : {e}");
                std::process::exit(2);
            }
        });
    }
    // La garde de GNOME Shell : plus de lecture de son arbre après le retrait d'un bureau (plantage du 12/11).
    tokio::spawn(shell::veiller(display.clone(), milieu.dossiers.etat.clone()));
    // Le shell GNOME (barre, dock) : une entrée sans fenêtre X11.
    {
        let mut b = partage.write().await;
        let mut f = Fenetre::nouvelle(
            SHELL,
            modele::TITRE_SHELL.into(),
            "gnome-shell".into(),
            None,
            None,
        );
        f.etat = "indisponible";
        b.fenetres.insert(SHELL, f);
        b.programmer(SHELL);
    }

    let mut tic = tokio::time::interval(Duration::from_millis(250));
    let mut dernier_pilote = Value::Null;
    let mut dernier_visibles: Vec<(Wid, bool)> = vec![];
    let mut derniere_garde = maintenant();
    let ocr_disponible = pixels::disponible();
    log(&format!(
        "secours OCR (tesseract) : {}",
        if ocr_disponible {
            "disponible"
        } else {
            "ABSENT"
        }
    ));
    loop {
        tokio::select! {
            Some(ev) = x_rx.recv() => {
                // Finitions : affichage perdu plus de 30 s en mode « vivant » (unité systemd) → on s'arrête, systemd
                // relance et l'affichage vivant est retrouvé (la session a pu redémarrer sur un autre numéro).
                match &ev {
                    Evenement::Erreur(_) => {
                        let vivant = finitions::affichage::mode_vivant(milieu.essai);
                        if finitions::affichage::x11_en_erreur(vivant, maintenant()) {
                            log("affichage X11 perdu depuis plus de 30 s : arrêt (code 75), systemd relance et retrouve l'affichage vivant");
                            std::process::exit(finitions::affichage::CODE_AFFICHAGE_PERDU);
                        }
                    }
                    _ => finitions::affichage::x11_repond(),
                }
                let mut b = partage.write().await;
                b.derniere_x11 = maintenant();
                let mut deltas: Vec<Value> = vec![];
                let mut relire: Vec<Wid> = vec![];
                match ev {
                    Evenement::Ecran { largeur, hauteur } => { b.largeur = largeur; b.hauteur = hauteur; }
                    Evenement::Ouverte { wid, titre, classe, pid, geo } => {
                        if est_cadre(&titre) { continue; }
                        let f = Fenetre::nouvelle(wid, titre.clone(), classe.clone(), pid, geo);
                        b.fenetres.insert(wid, f);
                        b.tracer(format!("fenêtre ouverte : {classe} « {titre} »"));
                        relire.push(wid);
                    }
                    Evenement::Fermee { wid } => {
                        b.a_relire.remove(&wid);
                        b.derniers_essais.remove(&wid);
                        b.presses.remove(&wid);
                        if let Some(d) = b.fermer(wid) { deltas.push(d); }
                    }
                    Evenement::Titre { wid, titre } => {
                        if est_cadre(&titre) { continue; }
                        if let Some(f) = b.fenetres.get_mut(&wid) {
                            if f.titre != titre {
                                let av = f.titre.clone();
                                f.titre = titre.clone();
                                b.tracer(format!("titre : « {av} » → « {titre} »"));
                                relire.push(wid);
                            }
                        }
                    }
                    Evenement::Geometrie { wid, geo } => {
                        if let Some(f) = b.fenetres.get_mut(&wid) {
                            if f.geo != Some(geo) { f.geo = Some(geo); relire.push(wid); }
                        }
                    }
                    Evenement::Active { wid } => {
                        if b.active != wid {
                            b.active = wid;
                            for f in b.fenetres.values_mut() { f.active = f.wid == wid; }
                            let t = b.fenetres.get(&wid).map(|f| format!("{} « {} »", f.app, f.titre)).unwrap_or_else(|| "aucune".into());
                            b.tracer(format!("fenêtre active : {t}"));
                            if wid != 0 { relire.push(wid); }
                            deltas.push(b.publier_contexte());
                        }
                    }
                    Evenement::Empilement(e) => {
                        if b.empilement != e { b.empilement = e; deltas.push(b.publier_contexte()); }
                    }
                    Evenement::Pointeur { x, y } => { b.pointeur = Some((x, y)); }
                    Evenement::Visibles(v) => {
                        if v != dernier_visibles {
                            dernier_visibles = v.clone();
                            let mut change = false;
                            for (w, vis) in v {
                                if let Some(f) = b.fenetres.get_mut(&w) {
                                    if f.visible != Some(vis) { f.visible = Some(vis); change = true; if vis { relire.push(w); } }
                                }
                            }
                            if change { deltas.push(b.publier_contexte()); }
                        }
                    }
                    Evenement::Dessin { wid, .. } => {
                        let now = maintenant();
                        let mut programmer = false;
                        if let Some(f) = b.fenetres.get_mut(&wid) {
                            let d = &mut f.dessin;
                            d.compte += 1;
                            if now - d.fenetre_debut >= 1.0 {
                                let continu = d.compte >= 10;
                                if continu != d.continu { d.continu = continu; }
                                d.compte = 0;
                                d.fenetre_debut = now;
                            }
                            let derniere_lecture = f.observe_a.unwrap_or(0.0);
                            // Une fenêtre qui se redessine en continu (vidéo) n'est relue que toutes les 2 s.
                            programmer = !d.continu || now - derniere_lecture > 2.0;
                            d.dernier = now;
                        }
                        if programmer { relire.push(wid); }
                    }
                    Evenement::Erreur(e) => { log(&e); alerte::alerter(&mut b, "X11", true, e); }
                }
                for w in relire { b.programmer(w); }
                drop(b);
                for d in deltas { let _ = diffusion.send(d); }
                reveil.notify_one();
            }
            _ = tic.tick() => {
                let mut b = partage.write().await;
                let now = maintenant();
                // Filet de sécurité : l'active toutes les 2 s, les autres toutes les 20 s — un contrôle, pas un signal
                // de changement (`programmer_filet`).
                let mut relire = vec![];
                for f in b.fenetres.values() {
                    if f.wid == SHELL { continue; }
                    let periode = if f.wid == b.active { 2.0 } else { 20.0 };
                    if now - b.derniers_essais.get(&f.wid).copied().unwrap_or(0.0) >= periode && !b.a_relire.contains_key(&f.wid) {
                        relire.push(f.wid);
                    }
                }
                for w in relire { b.programmer_filet(w); }
                if now - derniere_garde >= 10.0 {
                    derniere_garde = now;
                    alerte::veiller(&mut b, ocr_disponible);
                }
                let p = lire_pilote(&dossier);
                if p != dernier_pilote {
                    dernier_pilote = p.clone();
                    b.pilote = p;
                    let d = b.publier_contexte();
                    drop(b);
                    let _ = diffusion.send(d);
                } else {
                    drop(b);
                }
                reveil.notify_one();
            }
        }
    }
}

