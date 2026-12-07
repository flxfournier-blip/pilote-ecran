//! Les finitions du 12/11/2026 (branche `fin/finitions`) : ce qui manquait pour mettre pilote-écran en service.
//!
//! - [`jeton`] : les routes qui AGISSENT sont réservées à la commande `ecran` (décision 2 de l'utilisateur) ;
//! - [`confinement`] : un service lancé depuis un terminal confiné (AppArmor) le dit, et nomme la cause d'un refus
//!   AT-SPI (défaut 1 de l'essai réel) ;
//! - [`affichage`] : l'affichage X11 vivant retrouvé au démarrage par l'unité systemd (jamais « :0 » en dur) ;
//! - [`memoire`] : la mémoire résidente mesurée et tenue (défaut 4) ;
//! - [`deplacer`] : `fenetre --deplacer DX DY` ;
//! - [`presse`] : le presse-papiers (`taper --coller`, `copier`, `presse-papiers`, purge après un secret) ;
//! - [`notifier`] : au dernier barreau, la notification ntfy à l'utilisateur avec la capture (décision 3).

pub mod affichage;
pub mod confinement;
pub mod deplacer;
pub mod jeton;
pub mod memoire;
pub mod notifier;
pub mod presse;
pub mod relecture;
pub mod secrets;

#[cfg(test)]
mod tests_regard;

/// Ce que le service a préparé avant de démarrer ses fils (voir [`avant_les_fils`]).
pub struct Preparation {
    pub affichage: affichage::Decision,
    pub malloc_regle: bool,
}

/// En tête de `main`, AVANT tout fil d'exécution : le mode « tenir le presse-papiers » (un autre rôle du même
/// binaire, qui ne rend pas la main), les réglages de l'allocateur (défaut 4) et l'affichage vivant demandé par
/// l'unité systemd.
pub fn avant_les_fils() -> Preparation {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(presse::ARG_TENIR) {
        std::process::exit(presse::tenir(args.get(1).map(String::as_str)));
    }
    let malloc_regle = memoire::regler_malloc();
    Preparation {
        affichage: affichage::preparer(),
        malloc_regle,
    }
}

/// Une fois le milieu installé : le journal de démarrage (affichage retrouvé, confinement), le jeton des routes qui
/// agissent (sans lui le service ne démarre pas), l'entretien de la mémoire. `Err` : la raison de ne pas démarrer.
pub fn au_demarrage(m: &crate::milieu::Milieu, p: &Preparation, log: impl Fn(&str)) -> Result<(), String> {
    match &p.affichage {
        affichage::Decision::Inchange => {}
        affichage::Decision::Vivant { display, remplace: Some(ancien) } => log(&format!(
            "affichage vivant retrouvé : {display} (DISPLAY hérité {ancien} n'a plus de prise X11)"
        )),
        affichage::Decision::Vivant { display, remplace: None } => {
            log(&format!("affichage vivant : {display}"))
        }
        affichage::Decision::Refuse(r) => log(&format!("⚠ {r}")),
    }
    if !p.malloc_regle {
        log("⚠ réglages de l'allocateur refusés par glibc : la mémoire libérée peut ne pas être rendue au système");
    }
    let c = confinement::courant();
    match &c.conseil {
        Some(conseil) => log(&format!("⚠ {conseil}")),
        None => log(&format!("confinement AppArmor : {}", c.profil)),
    }
    let chemin = jeton::installer(&m.dossiers.etat)?;
    log(&format!(
        "jeton des routes qui agissent écrit dans {} (0600) : /agir, /fenetre… réservées à la commande `ecran`",
        chemin.display()
    ));
    tokio::spawn(memoire::entretenir());
    Ok(())
}
