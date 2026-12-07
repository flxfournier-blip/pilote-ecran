//! Un client HTTP/1.1 minimal vers le service local (127.0.0.1 seulement) : pas de dépendance, démarrage immédiat.
//! Chaque étape est bornée : connexion 1 s, écriture 5 s, lecture `delai`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// La réponse : code HTTP et corps.
#[derive(Debug, PartialEq, Eq)]
pub struct Reponse {
    pub code: u16,
    pub corps: Vec<u8>,
}

/// `POST chemin` avec un corps JSON.
pub fn poster(port: u16, chemin: &str, json: &[u8], delai: Duration) -> Result<Reponse, String> {
    envoyer(port, "POST", chemin, Some(json), delai)
}

/// `GET chemin` (le chemin porte déjà sa requête, voir [`requete`]).
pub fn obtenir(port: u16, chemin: &str, delai: Duration) -> Result<Reponse, String> {
    envoyer(port, "GET", chemin, None, delai)
}

/// `?a=1&b=deux%20mots` : paramètres encodés (RFC 3986, octets UTF-8), vides omis.
pub fn requete(chemin: &str, params: &[(&str, &str)]) -> String {
    let mut s = chemin.to_string();
    let mut premier = true;
    for (k, v) in params {
        s.push(if premier { '?' } else { '&' });
        premier = false;
        s.push_str(&encoder(k));
        s.push('=');
        s.push_str(&encoder(v));
    }
    s
}

fn encoder(v: &str) -> String {
    let mut s = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn envoyer(
    port: u16,
    methode: &str,
    chemin: &str,
    json: Option<&[u8]>,
    delai: Duration,
) -> Result<Reponse, String> {
    let adresse = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut flux = TcpStream::connect_timeout(&adresse, Duration::from_secs(1))
        .map_err(|e| format!("service injoignable sur 127.0.0.1:{port} ({e})"))?;
    flux.set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    flux.set_read_timeout(Some(delai))
        .map_err(|e| e.to_string())?;
    let corps = json.unwrap_or(&[]);
    let type_corps = if json.is_some() {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    // Décision 2 du 12/11 : les routes qui agissent exigent le jeton du service (fichier 0600 du dossier d'état) ;
    // la commande le présente sur tout POST. Jamais affiché, jamais journalisé.
    let jeton = if methode == "POST" {
        crate::finitions::jeton::entete()
    } else {
        String::new()
    };
    let entete = format!(
        "{methode} {chemin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{type_corps}{jeton}\
         Content-Length: {}\r\nConnection: close\r\nUser-Agent: ecran\r\n\r\n",
        corps.len()
    );
    flux.write_all(entete.as_bytes())
        .and_then(|_| flux.write_all(corps))
        .map_err(|e| format!("envoi au service impossible ({e})"))?;
    let mut brut = vec![];
    flux.read_to_end(&mut brut).map_err(|e| {
        format!(
            "pas de réponse complète du service en {:.0} s ({e})",
            delai.as_secs_f64()
        )
    })?;
    lire_reponse(&brut)
}

/// Analyse une réponse HTTP/1.1 (longueur connue ou découpage « chunked »).
pub fn lire_reponse(brut: &[u8]) -> Result<Reponse, String> {
    let fin = brut
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("réponse HTTP sans en-têtes")?;
    let tete = String::from_utf8_lossy(&brut[..fin]);
    let corps = &brut[fin + 4..];
    let mut lignes = tete.split("\r\n");
    let statut = lignes.next().unwrap_or("");
    let code = statut
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("ligne de statut illisible : « {statut} »"))?;
    let decoupe = lignes.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let corps = if decoupe {
        dechunker(corps)?
    } else {
        corps.to_vec()
    };
    Ok(Reponse { code, corps })
}

fn dechunker(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    loop {
        let fin = b
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("morceau HTTP sans taille")?;
        let taille_txt = String::from_utf8_lossy(&b[..fin]);
        let taille = usize::from_str_radix(taille_txt.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| format!("taille de morceau illisible : « {taille_txt} »"))?;
        b = &b[fin + 2..];
        if taille == 0 {
            return Ok(out);
        }
        if b.len() < taille {
            return Err("morceau HTTP tronqué".into());
        }
        out.extend_from_slice(&b[..taille]);
        b = b.get(taille + 2..).unwrap_or(&[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reponse_simple_et_decoupee() {
        let r = lire_reponse(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").expect("simple");
        assert_eq!(
            r,
            Reponse {
                code: 200,
                corps: b"{}".to_vec()
            }
        );
        let r = lire_reponse(b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n")
            .expect("chunked");
        assert_eq!(
            r,
            Reponse {
                code: 404,
                corps: b"abcde".to_vec()
            }
        );
        assert!(lire_reponse(b"pas du http").is_err());
    }

    #[test]
    fn parametres_encodes() {
        assert_eq!(
            requete(
                "/regard",
                &[("lecteur", "claude"), ("fenetre", "Témoin 95 & co")]
            ),
            "/regard?lecteur=claude&fenetre=T%C3%A9moin%2095%20%26%20co"
        );
        assert_eq!(requete("/sante", &[]), "/sante");
    }
}
