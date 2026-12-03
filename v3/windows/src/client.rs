//! La commande `ecran <verbe>` (MODULE « commande » — agent E). Signature FIXÉE : `principal(args) -> code`.
//!
//! Cliente HTTP minimale (std seulement : `TcpStream` vers 127.0.0.1:port, HTTP/1.1, `Connection: close`, en-tête
//! `X-Ecran-Jeton`), mêmes verbes, mêmes options et même sortie que la v3 Linux (`README.md` du dépôt v3,
//! `ecran_commun::forme::texte` pour une enveloppe), codes de sortie 0/1/2/3/4. Plus : `ecran installer` /
//! `ecran desinstaller` (tâche planifiée « à l'ouverture de session » qui lance `ecran service` caché).

#![allow(dead_code)]

/// Point d'entrée de la commande ; rend le code de sortie.
pub fn principal(args: &[String]) -> i32 {
    let _ = args;
    eprintln!("✗ commande : pas encore écrite");
    1
}
