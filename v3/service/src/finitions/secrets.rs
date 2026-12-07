//! Les CLÉS des champs remplis en `--secret` (jamais leurs valeurs), gardées dans le dossier d'état (0600) : un champ
//! qui n'est ni de rôle « password text » ni nommé comme un secret (« Numéro fiscal », « Code reçu par SMS ») reste
//! masqué après un redémarrage du service — `regard`, `/carte`, `/texte` et la veille ne le relisent pas en clair
//! (relecture du 12/11 : le masque ne vivait qu'en mémoire).

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Le fichier, dans le dossier d'état.
pub const FICHIER: &str = "cles-secretes";
/// Au-delà, le fichier est réduit à ses dernières lignes.
const MAX_LIGNES: usize = 2000;

/// Les clés retenues (fichier absent ou illisible : aucune).
pub fn charger(etat: &Path) -> HashSet<String> {
    std::fs::read(etat.join(FICHIER))
        .map(|o| {
            String::from_utf8_lossy(&o)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Retient une clé (ajoutée au fichier, 0600). Les erreurs sont avalées : le masque en mémoire reste.
pub fn retenir(etat: &Path, cle: &str) {
    let cle = cle.trim();
    if cle.is_empty() || cle.contains('\n') {
        return;
    }
    let p = etat.join(FICHIER);
    if charger(etat).contains(cle) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&p) {
        let _ = writeln!(f, "{cle}");
    }
    let n = std::fs::read(&p).map(|o| o.iter().filter(|b| **b == b'\n').count()).unwrap_or(0);
    if n > MAX_LIGNES {
        let toutes: Vec<String> = String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default())
            .lines()
            .map(String::from)
            .collect();
        let garder = &toutes[toutes.len().saturating_sub(MAX_LIGNES / 2)..];
        let tmp = etat.join(format!(".{FICHIER}.{}", std::process::id()));
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp) {
            let _ = f.write_all(format!("{}\n", garder.join("\n")).as_bytes());
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// Retient une clé dans le dossier d'état du service (s'il y a un milieu installé).
pub fn retenir_au_service(cle: &str) {
    if let Some(m) = crate::milieu::get() {
        retenir(&m.dossiers.etat, cle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn les_cles_secretes_survivent_au_redemarrage() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("tmp");
        assert!(charger(t.path()).is_empty());
        retenir(t.path(), ":1.42/org/a11y/atspi/accessible/77");
        retenir(t.path(), "devtools|9435|p|c|f|l|r|12");
        retenir(t.path(), ":1.42/org/a11y/atspi/accessible/77");
        let c = charger(t.path());
        assert_eq!(c.len(), 2);
        assert!(c.contains("devtools|9435|p|c|f|l|r|12"));
        let droits = std::fs::metadata(t.path().join(FICHIER)).expect("fichier").permissions().mode() & 0o777;
        assert_eq!(droits, 0o600);
        retenir(t.path(), "a\nb");
        assert_eq!(charger(t.path()).len(), 2, "une clé à plusieurs lignes n'est pas écrite");
    }
}
