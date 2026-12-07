//! `ecran captcha X Y L H [--message "…"]` : un CAPTCHA n'est jamais résolu par le pilote. La zone est découpée,
//! agrandie ×3, écrite dans `captcha.png`, et envoyée à l'utilisateur par ntfy (pièce jointe) ; il la lit et répond dans la
//! conversation, puis l'agent tape le code (`ecran.py:cmd_captcha`, demande de l'utilisateur du 09/11/2026).
//!
//! Lecture seule : aucun clic, aucune frappe. En ESSAI (dossier d'état détourné, banc) rien n'est envoyé : ce qui
//! serait parti est écrit dans `captcha-envoi.json`, à côté de l'image. Le sujet ntfy (`~/.config/pilote-ecran/ntfy_topic`) n'est
//! jamais affiché ni journalisé.

use std::process::Stdio;
use std::time::Duration;

use serde_json::json;

use crate::pont::Etat;

use super::{args, dessin, Demande, Sortie};

const TITRE: &str = "pilote-ecran - captcha a lire";
const MESSAGE_DEFAUT: &str = "Code de securite a lire : reponds-le dans la conversation Claude.";
/// Délai de l'envoi (curl), comme l'ancien outil (15 s).
const DELAI_ENVOI: Duration = Duration::from_secs(15);

/// Le message en ASCII (un en-tête HTTP ne porte pas d'accents : `encode("ascii", "replace")`).
pub fn message_ascii(m: &str) -> String {
    m.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// Les quatre entiers de la zone (`ecran.py:cmd_captcha`).
pub fn zone_demandee(args_: &[String]) -> Result<(super::Zone, Option<String>), String> {
    let mut reste = args_.to_vec();
    let message = args::extraire_option(&mut reste, "--message")?;
    let vals = args::libres(&reste);
    if vals.len() != 4 {
        return Err(
            "usage : ecran captcha X Y L H [--message \"…\"]  (zone écran du code, en pixels)"
                .into(),
        );
    }
    let mut z = [0i32; 4];
    for (i, v) in vals.iter().enumerate() {
        z[i] = v
            .trim()
            .parse::<i32>()
            .map_err(|_| "X Y L H doivent être des entiers".to_string())?;
    }
    if z[2] <= 0 || z[3] <= 0 {
        return Err("largeur et hauteur doivent être positives".into());
    }
    Ok(((z[0], z[1], z[2], z[3]), message))
}

pub async fn captcha(e: Etat, d: Demande) -> Sortie {
    match captcha_(&e, &d).await {
        Ok(s) | Err(s) => s,
    }
}

async fn captcha_(e: &Etat, d: &Demande) -> Result<Sortie, Sortie> {
    let mut s = Sortie::nouvelle();
    let (zone, message) = zone_demandee(&d.args).map_err(Sortie::usage)?;
    let (img, _, _) = super::capturer(e, zone).await.map_err(Sortie::usage)?;
    let dossiers = &e.milieu.dossiers;
    let grande = tokio::task::spawn_blocking(move || {
        dessin::redimensionner(&img, img.w * 3, img.h * 3, true)
    })
    .await
    .map_err(|x| Sortie::usage(format!("agrandissement impossible : {x}")))?;
    let (w, h) = (grande.w, grande.h);
    super::ecrire_png(dossiers, "captcha.png", grande)
        .await
        .map_err(Sortie::usage)?;
    let png = dossiers.chemin("captcha.png");
    let texte = message_ascii(message.as_deref().unwrap_or(MESSAGE_DEFAUT));
    // Jamais d'envoi depuis un essai : ce qui serait parti est écrit à côté de l'image.
    if !dossiers.est_reel() || e.milieu.essai {
        let envoi = json!({
            "envoye": false, "raison": "essai : jamais de notification depuis un banc",
            "service": "ntfy", "titre": TITRE, "message": texte, "priorite": "high", "etiquettes": "eyes",
            "fichier": "captcha.png", "taille": [w, h], "zone": [zone.0, zone.1, zone.2, zone.3],
            "agent": d.lecteur, "ts": super::maintenant(),
        });
        super::ecrire_fichier(dossiers, "captcha-envoi.json", envoi.to_string().as_bytes())
            .map_err(Sortie::usage)?;
        s.ligne(format!(
            "✓ captcha découpé : {} ({w}×{h}) — (test : pas d'envoi ntfy ; ce qui serait parti : {})",
            png.display(),
            dossiers.chemin("captcha-envoi.json").display()
        ));
        return Ok(s);
    }
    let maison = std::env::var("HOME").unwrap_or_default();
    let sujet = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic"))
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    if sujet.is_empty()
        || !sujet
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
    {
        return Err(Sortie::usage(format!(
            "envoi ntfy impossible (pas de sujet lisible dans ~/.config/pilote-ecran/ntfy_topic) — l'image est dans {}",
            png.display()
        )));
    }
    // Le sujet par l'entrée standard de curl (`--config -`), jamais en argument (relecture du 12/11).
    let config = ecran_commun::ntfy::configuration(
        &sujet,
        &[&format!("Title: {TITRE}"), "Filename: captcha.png", &format!("Message: {texte}"), "Priority: high", "Tags: eyes"],
        ecran_commun::ntfy::Corps::Fichier(&png),
        15,
    );
    let envoi = async move {
        use tokio::io::AsyncWriteExt;
        let mut enfant = tokio::process::Command::new("curl")
            .args(["-S", "-f"])
            .args(ecran_commun::ntfy::ARGUMENTS)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut entree) = enfant.stdin.take() {
            let _ = entree.write_all(config.as_bytes()).await;
            let _ = entree.shutdown().await;
        }
        enfant.wait_with_output().await
    };
    let resultat = tokio::time::timeout(DELAI_ENVOI + Duration::from_secs(2), envoi).await;
    let erreur = match resultat {
        Ok(Ok(o)) if o.status.success() => None,
        // Le message de curl peut citer l'adresse : elle porte le sujet, on ne la recopie pas.
        Ok(Ok(o)) => Some(format!("curl a rendu {}", o.status)),
        Ok(Err(x)) => Some(format!("curl impossible à lancer : {x}")),
        Err(_) => Some("pas de réponse en 17 s".to_string()),
    };
    if let Some(m) = erreur {
        return Err(Sortie::usage(format!(
            "envoi ntfy impossible ({m}) — l'image est dans {}",
            png.display()
        )));
    }
    s.ligne(format!(
        "✓ captcha envoyé à l'utilisateur (ntfy, {w}×{h}) : {}",
        png.display()
    ));
    s.ligne(
        "  → attends sa réponse dans la conversation, puis `ecran taper \"<code>\"` dans le champ.",
    );
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn zone_et_message_du_captcha() {
        assert_eq!(
            zone_demandee(&v(&["10", "20", "300", "80"])),
            Ok(((10, 20, 300, 80), None))
        );
        assert_eq!(
            zone_demandee(&v(&["10", "20", "300", "80", "--message", "Code à lire"])),
            Ok(((10, 20, 300, 80), Some("Code à lire".into())))
        );
        assert!(zone_demandee(&v(&["10", "20", "300"]))
            .expect_err("trois")
            .starts_with("usage : ecran captcha"));
        assert_eq!(
            zone_demandee(&v(&["a", "20", "300", "80"])),
            Err("X Y L H doivent être des entiers".into())
        );
        assert_eq!(
            zone_demandee(&v(&["10", "20", "0", "80"])),
            Err("largeur et hauteur doivent être positives".into())
        );
    }

    #[test]
    fn message_sans_accent_dans_l_en_tete() {
        assert_eq!(
            message_ascii("Code à lire : réponds"),
            "Code ? lire : r?ponds"
        );
        assert_eq!(
            message_ascii("ligne\nsuivante"),
            "ligne?suivante",
            "jamais un saut de ligne dans un en-tête"
        );
        assert_eq!(message_ascii(MESSAGE_DEFAUT), MESSAGE_DEFAUT);
    }
}
