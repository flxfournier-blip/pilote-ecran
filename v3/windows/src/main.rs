//! `ecran.exe` — pilote d'écran v3 pour Windows.
//!
//! - `ecran service [--port N] [--detache]` : le service qui tient l'écran, lancé DANS la session de l'utilisateur (inscrit
//!   à l'ouverture de session sous `HKCU\…\Run` par `ecran installer`). Jamais depuis une session SSH : elle n'a pas de bureau.
//! - `ecran <verbe> …` : la commande de l'agent, cliente HTTP du service (127.0.0.1, jeton). Par SSH, la commande
//!   parle au service de la session ouverte : `ssh poste ecran regard`.
//!
//! Hors Windows, le binaire ne fait que le dire (le dépôt se vérifie aussi sous Linux : `cargo check`).

#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod client;
mod etat;
#[cfg(windows)]
mod entrees;
#[cfg(windows)]
mod image;
mod modele;
#[cfg(windows)]
mod poste;
mod regard;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("service") => service::principal(&args[1..]),
        _ => client::principal(&args),
    };
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    // Les modules portables restent compilés et testés partout.
    let _ = (etat::PORT_DEFAUT, regard::rendre_fenetres(&[]));
    eprintln!("ecran (Windows) : cet exécutable ne fonctionne que sous Windows 10/11.");
    std::process::exit(1);
}
