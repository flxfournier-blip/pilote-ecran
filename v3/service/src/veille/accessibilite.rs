//! Le savoir-faire de démarrage de l'ancienne veille (`veille.py:activer_accessibilite`) : GTK, Qt et Electron
//! n'exposent rien tant que le réglage `toolkit-accessibility` du bureau est faux. S'il l'est, il est activé — et un
//! événement `veille/accessibilite` le dit (les applis déjà ouvertes n'émettront qu'après leur redémarrage).
//! Jamais `screen-reader-enabled` (il lancerait le lecteur d'écran Orca). Rien n'est écrit sous STOP.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::Veille;

const SCHEMA: &str = "org.gnome.desktop.interface";
const CLE: &str = "toolkit-accessibility";

/// Faut-il activer le réglage ? Seulement s'il est lu « false », et jamais sous STOP.
pub fn doit_activer(lu: &str, stop: bool) -> bool {
    !stop && lu.trim() == "false"
}

/// `gsettings ARGS…`, borné à 5 s ; rend sa sortie standard.
async fn gsettings(args: &[&str]) -> Option<String> {
    let enfant = tokio::process::Command::new("gsettings")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let sortie = tokio::time::timeout(Duration::from_secs(5), enfant.wait_with_output()).await.ok()?.ok()?;
    sortie.status.success().then(|| String::from_utf8_lossy(&sortie.stdout).to_string())
}

/// Au démarrage de la veille, une fois.
pub async fn activer(v: Arc<Veille>) {
    let Some(lu) = gsettings(&["get", SCHEMA, CLE]).await else {
        return;
    };
    let stop = v.lieu.dossiers.chemin("stop").exists();
    if !doit_activer(&lu, stop) {
        return;
    }
    if gsettings(&["set", SCHEMA, CLE, "true"]).await.is_some() {
        v.emettre(
            "veille",
            "accessibilite",
            "accessibilité activée (toolkit-accessibility) : les applis déjà ouvertes n'émettront qu'après redémarrage",
            json!({}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_seulement_si_faux_et_jamais_sous_stop() {
        assert!(doit_activer("false\n", false));
        assert!(!doit_activer("true\n", false));
        assert!(!doit_activer("false\n", true), "rien n'est écrit sous STOP");
        assert!(!doit_activer("", false), "réglage illisible : on ne touche à rien");
    }
}
