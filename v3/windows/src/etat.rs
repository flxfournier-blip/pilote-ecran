//! Le dossier d'état, le port et le jeton : ce que le service et la commande partagent (SOCLE — ne pas changer les
//! signatures sans l'intégration).
//!
//! Dossier : `%LOCALAPPDATA%\pilote-ecran` (ou `PILOTE_ETAT`). On y trouve :
//! - `jeton` : 64 caractères hexadécimaux, créé par le service au premier démarrage ; la commande l'envoie dans
//!   l'en-tête `X-Ecran-Jeton`. Sans lui, le service refuse tout sauf `/sante` (une page web ne peut pas piloter le
//!   poste en écrivant à 127.0.0.1).
//! - `service.json` : `{pid, port, depuis}` du service en marche.
//! - `pilote`, `stop`, `journal.jsonl` : réservation, arrêt, journal (module poste).
//! - `ecran.png`, `ecran.json` : dernière capture (module image).

#![allow(dead_code)]

use std::path::PathBuf;

/// Port du pont HTTP local (le même que sous Linux, pour que les agents n'aient rien à réapprendre).
pub const PORT_DEFAUT: u16 = 8793;
/// En-tête qui porte le jeton.
pub const ENTETE_JETON: &str = "x-ecran-jeton";
/// Réservation inactive plus longtemps que ça : expirée.
pub const EXPIRATION_RESERVATION_S: u64 = 30 * 60;

/// Le dossier d'état (créé au besoin).
pub fn dossier() -> PathBuf {
    let d = match std::env::var("PILOTE_ETAT") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ => match std::env::var("LOCALAPPDATA") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v).join("pilote-ecran"),
            _ => std::env::temp_dir().join("pilote-ecran"),
        },
    };
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Le port : `PILOTE_REGARD_PORT`, sinon 8793.
pub fn port() -> u16 {
    std::env::var("PILOTE_REGARD_PORT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(PORT_DEFAUT)
}

/// Le jeton du service : `ECRAN_JETON` (commande lancée d'ailleurs), sinon le fichier `jeton`.
pub fn lire_jeton() -> Option<String> {
    if let Ok(v) = std::env::var("ECRAN_JETON") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Some(v);
        }
    }
    std::fs::read_to_string(dossier().join("jeton")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Le jeton, créé s'il n'existe pas (service seulement).
pub fn jeton_ou_creer() -> Result<String, String> {
    if let Ok(s) = std::fs::read_to_string(dossier().join("jeton")) {
        let s = s.trim().to_string();
        if s.len() >= 32 {
            return Ok(s);
        }
    }
    let mut octets = [0u8; 32];
    getrandom::fill(&mut octets).map_err(|e| format!("aléa indisponible : {e}"))?;
    let jeton: String = octets.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(dossier().join("jeton"), &jeton).map_err(|e| format!("jeton non écrit : {e}"))?;
    Ok(jeton)
}

/// Comparaison à temps constant (le jeton ne se devine pas octet par octet).
pub fn jeton_egal(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Secondes depuis l'époque Unix (horodatages du journal et de la réservation).
pub fn maintenant() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jeton_temps_constant() {
        assert!(jeton_egal("abc", "abc"));
        assert!(!jeton_egal("abc", "abd"));
        assert!(!jeton_egal("abc", "abcd"));
    }
}
