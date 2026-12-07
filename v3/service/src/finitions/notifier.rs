//! Le dernier barreau prévient l'utilisateur (décision 3 du 12/11/2026) : notification ntfy AVEC la capture.
//!
//! Quand rien n'a marché (P5 : cible introuvable ; A6 : aucun chemin n'a agi), l'utilisateur reçoit sur son
//! téléphone une notification avec la capture de la fenêtre, pour reprendre la main. Réglages ntfy repris de l'ancien
//! outil (`ecran.py`, `cmd_captcha`) : sujet lu dans `~/.config/pilote-ecran/ntfy_topic`, serveur `ntfy.sh`, image
//! en pièce jointe (`PUT`, en-tête `Filename`). Le sujet n'est jamais affiché, journalisé, ni passé en argument d'un
//! processus (il part dans la configuration de `curl`, sur son entrée standard).
//!
//! Règles :
//! - **activée par défaut sur le poste** ; `ECRAN_NTFY=0` (ou `REGARD_NTFY=0`) la coupe ;
//! - **jamais depuis un essai** : la notification est ÉCRITE dans `notifications.ndjson` du dossier d'état, à la
//!   place (c'est ce que les scénarios de banc relisent) ;
//! - **au plus une par cible et par période** (10 min), et jamais deux à moins de 30 s d'écart, quelle que soit la
//!   cible : un agent qui boucle ne réveille pas l'utilisateur en rafale ;
//! - **aucune donnée sensible ne sort du poste** (règle RGPD, qui prime) : la capture d'une fenêtre du logiciel
//!   métier n'est PAS jointe — la notification part sans image et dit où la capture est restée, sur le poste.
//!   Motifs de titre réglables par `ECRAN_NTFY_SANS_CAPTURE` (liste à virgules ; le défaut est un exemple) ;
//! - le texte ne dit que l'agent, le verbe et la situation en deux mots : ni titre de fenêtre, ni libellé, ni valeur.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use ecran_commun::Requete;
use serde_json::json;

use crate::agir::gardes::Dossiers;

/// Au plus une notification par cible toutes les 10 minutes.
pub const PERIODE_S: f64 = 600.0;
/// Jamais deux notifications à moins de 30 s d'écart.
pub const ECART_MIN_S: f64 = 30.0;
/// Le fichier des notifications d'un essai.
pub const FICHIER_ESSAI: &str = "notifications.ndjson";
/// Fenêtres dont la capture ne sort jamais du poste (données sensibles), sauf réglage contraire.
pub const SANS_CAPTURE_DEFAUT: &str = "logiciel métier";

/// La limite « une par cible et par période ».
#[derive(Default)]
pub struct Limite {
    par_cible: HashMap<String, f64>,
    derniere: Option<f64>,
}

impl Limite {
    /// Peut-on prévenir pour cette cible, à cet instant ? Si oui, c'est noté. Sinon, la raison.
    pub fn permet(&mut self, cle: &str, maintenant: f64) -> Result<(), String> {
        if let Some(t) = self.par_cible.get(cle) {
            if maintenant - t < PERIODE_S {
                return Err(format!("déjà prévenu pour cette cible il y a {} s", (maintenant - t) as i64));
            }
        }
        if let Some(t) = self.derniere {
            if maintenant - t < ECART_MIN_S {
                return Err(format!("déjà prévenu il y a {} s", (maintenant - t) as i64));
            }
        }
        self.par_cible.retain(|_, t| maintenant - *t < PERIODE_S);
        self.par_cible.insert(cle.to_string(), maintenant);
        self.derniere = Some(maintenant);
        Ok(())
    }
}

fn limite() -> &'static Mutex<Limite> {
    static L: OnceLock<Mutex<Limite>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(Limite::default()))
}

/// La clé de limitation : le verbe et la cible telle que l'agent l'a désignée (jamais envoyée ni journalisée).
pub fn cle_de(requete: &Requete) -> String {
    format!(
        "{}|{}",
        requete.geste.verbe(),
        requete.cible.as_ref().map(|c| c.decrire()).unwrap_or_default()
    )
}

/// La fenêtre peut-elle montrer des données sensibles ? (Titre ou application contenant un des motifs.)
pub fn donnees_sensibles(titre: &str, app: &str, motifs: &str) -> bool {
    let (t, a) = (titre.to_lowercase(), app.to_lowercase());
    motifs
        .split(',')
        .map(|m| m.trim().to_lowercase())
        .filter(|m| !m.is_empty())
        .any(|m| t.contains(&m) || a.contains(&m))
}

/// Les en-têtes HTTP n'acceptent que l'ASCII : accents repliés, le reste remplacé (`ecran.py` : `encode("ascii")`).
pub fn ascii(s: &str) -> String {
    s.replace("« ", "\"")
        .replace(" »", "\"")
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'É' | 'È' | 'Ê' => 'E',
            'À' | 'Â' => 'A',
            '«' | '»' => '"',
            '’' => '\'',
            '—' | '–' => '-',
            c if c.is_ascii() && !c.is_ascii_control() => c,
            _ => '?',
        })
        .collect()
}

/// Ce qu'on dit à l'utilisateur : l'agent, le verbe, la situation en deux mots. Jamais une donnée de l'écran.
pub fn message(requete: &Requete, situation: &str) -> String {
    crate::agir::gardes::message_utilisateur(requete, situation)
}

/// Une notification prête à partir.
#[derive(Clone, Debug, PartialEq)]
pub struct Avis {
    pub cle: String,
    pub message: String,
    /// La capture prise pour l'utilisateur (chemin local), s'il y en a une.
    pub capture: Option<PathBuf>,
    /// Vrai si la capture peut sortir du poste (pas une fenêtre à données sensibles).
    pub joindre: bool,
}

/// Prépare l'avis. La capture n'est jointe (elle part sur ntfy.sh, un relais public) que si elle montre UNE SEULE
/// fenêtre (`fenetre` : son titre et sa classe ; `None` = une zone, l'écran entier, ou inconnu), qui n'est pas une
/// fenêtre à données sensibles, et que rien ne la retient (`retenue` : une fenêtre de l'utilisateur, un geste `--secret`).
/// Relecture du 12/11 : la capture de TOUT l'écran partait alors qu'une fenêtre du logiciel métier y était visible, et celle
/// d'une fenêtre de l'utilisateur (VS Code, terminal) partait aussi. Sinon : notification sans image, capture gardée.
pub fn preparer(
    requete: &Requete,
    situation: &str,
    capture: Option<&str>,
    fenetre: Option<(&str, &str)>,
    motifs_sans_capture: &str,
    retenue: Option<&str>,
) -> Avis {
    let sensible = fenetre.is_some_and(|(t, a)| donnees_sensibles(t, a, motifs_sans_capture));
    let capture = capture.map(PathBuf::from).filter(|p| p.exists());
    let mut m = message(requete, situation);
    let raison = if capture.is_none() {
        None
    } else if sensible {
        Some("fenetre a donnees sensibles : rien ne sort du poste")
    } else if fenetre.is_none() {
        Some("pas la capture d'une seule fenetre d'agent")
    } else {
        retenue
    };
    let joindre = capture.is_some() && raison.is_none();
    if let (Some(_), Some(r)) = (&capture, raison) {
        m.push_str(&format!(" Capture non jointe ({r}), elle est dans le dossier d'etat."));
    }
    Avis { cle: cle_de(requete), message: m, capture, joindre }
}

/// Le sujet ntfy du poste (`~/.config/pilote-ecran/ntfy_topic`), validé (lettres, chiffres, tiret, souligné). Jamais affiché.
fn sujet() -> Option<String> {
    let maison = std::env::var("HOME").ok()?;
    let s = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic")).ok()?.trim().to_string();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))).then_some(s)
}

/// La configuration de `curl` (lue sur son entrée standard : rien de sensible dans la ligne de commande).
pub fn config_curl(sujet: &str, avis: &Avis) -> String {
    let mut c = String::new();
    let ligne = |c: &mut String, k: &str, v: &str| {
        c.push_str(&format!("{k} = \"{}\"\n", v.replace('\\', "\\\\").replace('"', "\\\"")));
    };
    ligne(&mut c, "url", &format!("https://ntfy.sh/{sujet}"));
    c.push_str("silent\nmax-time = 15\n");
    ligne(&mut c, "output", "/dev/null");
    ligne(&mut c, "header", "Title: pilote-ecran : a toi");
    ligne(&mut c, "header", "Priority: default");
    ligne(&mut c, "header", "Tags: eyes");
    match avis.capture.as_ref().filter(|_| avis.joindre) {
        Some(p) => {
            ligne(&mut c, "header", &format!("Message: {}", ascii(&avis.message)));
            ligne(&mut c, "header", "Filename: ecran.png");
            ligne(&mut c, "upload-file", &p.to_string_lossy());
        }
        None => ligne(&mut c, "data", &avis.message),
    }
    c
}

/// Écrit la notification dans le fichier d'un essai (jamais envoyée) et rend son chemin.
fn ecrire_essai(d: &Dossiers, avis: &Avis) -> std::io::Result<PathBuf> {
    let p = d.chemin(FICHIER_ESSAI);
    std::fs::create_dir_all(&d.etat)?;
    let ligne = json!({
        "ts": crate::agir::gardes::horodatage_local(std::time::SystemTime::now()),
        "titre": "pilote-ecran : a toi",
        "message": avis.message,
        "capture": avis.capture,
        "capture_jointe": avis.joindre,
        "cle": avis.cle,
    });
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
    writeln!(f, "{ligne}")?;
    Ok(p)
}

/// Prévient l'utilisateur (ou dit pourquoi non). Rend la phrase du chemin de l'action. `essai` : rien ne part, la
/// notification est écrite dans le dossier d'état.
pub async fn prevenir(d: &Dossiers, essai: bool, avis: Avis) -> String {
    let coupe = |nom: &str| std::env::var(nom).map(|v| v.trim() == "0").unwrap_or(false);
    if !essai && (coupe("ECRAN_NTFY") || coupe("REGARD_NTFY")) {
        return "non prévenu (notifications coupées : ECRAN_NTFY=0)".into();
    }
    let now = crate::modele::maintenant();
    if let Err(r) = limite().lock().unwrap_or_else(|e| e.into_inner()).permet(&avis.cle, now) {
        return format!("non prévenu ({r})");
    }
    if essai || !d.est_reel() {
        return match ecrire_essai(d, &avis) {
            Ok(p) => format!("non prévenu (essai : notification écrite dans {}, jamais envoyée)", p.display()),
            Err(e) => format!("non prévenu (essai ; notification non écrite : {e})"),
        };
    }
    let Some(sujet) = sujet() else {
        return "non prévenu (pas de sujet ntfy lisible dans ~/.config/pilote-ecran/ntfy_topic)".into();
    };
    let config = config_curl(&sujet, &avis);
    let lance = tokio::process::Command::new("curl")
        .args(["--config", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(false)
        .spawn();
    match lance {
        Ok(mut enfant) => {
            // Envoi détaché (curl borné à 15 s) : l'action ne l'attend pas ; aucun accusé n'est prétendu.
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                if let Some(mut entree) = enfant.stdin.take() {
                    let _ = entree.write_all(config.as_bytes()).await;
                    let _ = entree.shutdown().await;
                }
                let _ = tokio::time::timeout(std::time::Duration::from_secs(20), enfant.wait()).await;
            });
            if avis.joindre {
                "notification envoyée à l'utilisateur (ntfy, avec la capture, sans accusé)".into()
            } else if avis.capture.is_some() {
                "notification envoyée à l'utilisateur (ntfy, SANS la capture : elle reste sur le poste)".into()
            } else {
                "notification envoyée à l'utilisateur (ntfy, sans capture, sans accusé)".into()
            }
        }
        Err(e) => format!("non prévenu (curl impossible : {e})"),
    }
}

/// Envoie une notification ntfy détachée (curl borné, l'appelant ne l'attend pas) : la configuration — le sujet
/// compris — passe par l'entrée standard de `curl --config -`, jamais par sa ligne de commande (relecture du 12/11).
pub fn envoyer_detache(config: String) -> Result<(), String> {
    let mut enfant = tokio::process::Command::new("curl")
        .args(ecran_commun::ntfy::ARGUMENTS)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(false)
        .spawn()
        .map_err(|e| format!("curl impossible : {e}"))?;
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        if let Some(mut entree) = enfant.stdin.take() {
            let _ = entree.write_all(config.as_bytes()).await;
            let _ = entree.shutdown().await;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(20), enfant.wait()).await;
    });
    Ok(())
}

/// Les motifs des fenêtres dont la capture ne sort pas (`ECRAN_NTFY_SANS_CAPTURE`, défaut `logiciel métier`).
pub fn motifs_sans_capture() -> String {
    std::env::var("ECRAN_NTFY_SANS_CAPTURE").unwrap_or_else(|_| SANS_CAPTURE_DEFAUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::{Cible, Geste, Options};

    fn req(agent: &str, motif: &str) -> Requete {
        Requete {
            lecteur: agent.into(),
            geste: Geste::Cliquer { bouton: Default::default(), nombre: 1 },
            cible: Some(Cible::Texte { motif: motif.into(), n: None, zone: None }),
            options: Options::default(),
            etat: None,
        }
    }

    /// Décision 3 : au plus une notification par cible et par période, et jamais en rafale.
    #[test]
    fn une_par_cible_et_par_periode() {
        let mut l = Limite::default();
        assert!(l.permet("cliquer|@\"Valider\"", 1000.0).is_ok());
        let e = l.permet("cliquer|@\"Valider\"", 1100.0).expect_err("même cible, 100 s après");
        assert!(e.contains("déjà prévenu pour cette cible il y a 100 s"), "{e}");
        // Une autre cible : permise, mais pas à moins de 30 s de la précédente.
        assert!(l.permet("cliquer|@\"Envoyer\"", 1010.0).is_err(), "rafale");
        assert!(l.permet("cliquer|@\"Envoyer\"", 1031.0).is_ok());
        // La période passée, la même cible prévient de nouveau.
        assert!(l.permet("cliquer|@\"Valider\"", 1000.0 + PERIODE_S + 1.0).is_ok());
    }

    /// La règle RGPD de l'utilisateur prime : la capture d'une fenêtre du logiciel métier ne sort jamais du poste.
    #[test]
    fn la_capture_d_une_fenetre_a_donnees_sensibles_n_est_pas_jointe() {
        let t = tempfile::tempdir().expect("tmp");
        let png = t.path().join("ecran.png");
        std::fs::write(&png, b"\x89PNG").expect("png");
        let r = req("claude", "DUPONT Jean");
        let ch = png.to_string_lossy().to_string();
        let a = preparer(&r, "cible introuvable", Some(&ch), Some(("Calculatrice", "gnome-calculator")), "logiciel métier", None);
        assert!(a.joindre && a.capture.is_some());
        let a = preparer(&r, "cible introuvable", Some(&ch), Some(("Logiciel métier V2 — Accueil", "firefox")), "logiciel métier", None);
        assert!(!a.joindre, "fenêtre du logiciel métier : la capture reste sur le poste");
        assert!(a.message.contains("Capture non jointe"), "{}", a.message);
        let c = config_curl("sujet-fictif", &a);
        assert!(!c.contains("upload-file") && !c.contains("ecran.png"), "{c}");
        // Le texte ne porte aucune donnée de l'écran (ni libellé de la cible, ni titre de la fenêtre).
        assert!(!a.message.contains("DUPONT") && !a.message.contains("Accueil"), "{}", a.message);
        assert!(donnees_sensibles("x", "Logiciel métier", "logiciel métier"));
        assert!(donnees_sensibles("Accueil", "", "logiciel métier, accueil"));
        assert!(!donnees_sensibles("Accueil", "", ""));
        // Une capture qui n'existe pas n'est jamais annoncée.
        let a = preparer(&r, "x", Some("/nonexistant/ecran.png"), None, "logiciel métier", None);
        assert!(a.capture.is_none() && !a.joindre);
    }

    /// Relecture du 12/11 : la capture ne part que si elle montre UNE fenêtre d'agent — jamais l'écran entier (une
    /// fenêtre du logiciel métier peut y être visible), jamais une fenêtre de l'utilisateur, jamais pendant un geste `--secret`.
    #[test]
    fn la_capture_ne_part_que_pour_une_seule_fenetre_d_agent() {
        let t = tempfile::tempdir().expect("tmp");
        let png = t.path().join("ecran.png");
        std::fs::write(&png, b"\x89PNG").expect("png");
        let ch = png.to_string_lossy().to_string();
        let r = req("claude", "Valider la facture");
        let a = preparer(&r, "cible introuvable", Some(&ch), None, "logiciel métier", None);
        assert!(!a.joindre, "écran entier : rien ne sort");
        assert!(a.message.contains("Capture non jointe (pas la capture d'une seule fenetre d'agent)"), "{}", a.message);
        assert!(!config_curl("sujet-fictif", &a).contains("upload-file"));
        let a = preparer(&r, "x", Some(&ch), Some(("secrets.env - projet - Visual Studio Code", "code")), "logiciel métier", Some("fenetre de l'utilisateur"));
        assert!(!a.joindre && a.message.contains("fenetre de l'utilisateur"), "{}", a.message);
        let a = preparer(&r, "x", Some(&ch), Some(("Connexion", "google-chrome")), "logiciel métier", Some("geste --secret"));
        assert!(!a.joindre);
        assert!(preparer(&r, "x", Some(&ch), Some(("Banc formulaire", "google-chrome")), "logiciel métier", None).joindre);
        // Le descripteur de la capture dit la fenêtre seule qu'elle montre ; une zone ou l'écran : aucune.
        std::fs::write(t.path().join("ecran.json"), r#"{"fenetre": 83886083}"#).expect("json");
        assert_eq!(crate::pixels::fenetre_de_la_capture(&png), Some(83886083));
        std::fs::write(t.path().join("ecran.json"), r#"{"fenetre": null}"#).expect("json");
        assert_eq!(crate::pixels::fenetre_de_la_capture(&png), None);
        std::fs::write(t.path().join("ecran.json"), r#"{"fenetre": 0}"#).expect("json");
        assert_eq!(crate::pixels::fenetre_de_la_capture(&png), None, "le shell n'est pas une fenêtre");
        std::fs::remove_file(t.path().join("ecran.json")).expect("rm");
        assert_eq!(crate::pixels::fenetre_de_la_capture(&png), None);
    }

    #[test]
    fn la_configuration_de_curl_porte_la_capture_et_jamais_le_sujet_en_argument() {
        let t = tempfile::tempdir().expect("tmp");
        let png = t.path().join("ecran.png");
        std::fs::write(&png, b"\x89PNG").expect("png");
        let a = preparer(&req("claude", "Valider"), "aucun chemin", Some(&png.to_string_lossy()), Some(("Agent", "tk")), "logiciel métier", None);
        let c = config_curl("sujet-fictif", &a);
        assert!(c.contains("url = \"https://ntfy.sh/sujet-fictif\""), "{c}");
        assert!(c.contains(&format!("upload-file = \"{}\"", png.display())), "{c}");
        assert!(c.contains("header = \"Filename: ecran.png\""), "{c}");
        assert!(c.contains("header = \"Message: pilote-ecran : \\\"claude\\\" est bloque"), "{c}");
        assert!(c.is_ascii() || !c.contains("Message: pilote-é"), "en-têtes en ASCII");
        assert_eq!(ascii("« Prévu », à toi — ça"), "\"Prevu\", a toi - ca");
    }

    /// Jamais depuis un essai : la notification est écrite dans le dossier d'état, avec le chemin de la capture.
    #[tokio::test]
    async fn en_essai_la_notification_est_ecrite_jamais_envoyee() {
        let t = tempfile::tempdir().expect("tmp");
        let d = Dossiers { etat: t.path().join("etat"), reel: t.path().join("reel") };
        let png = t.path().join("ecran.png");
        std::fs::write(&png, b"\x89PNG").expect("png");
        let r = req("claude", "Cible-essai-notifier");
        let a = preparer(&r, "cible introuvable", Some(&png.to_string_lossy()), Some(("Muette", "tk")), "logiciel métier", None);
        let m = prevenir(&d, true, a.clone()).await;
        assert!(m.starts_with("non prévenu (essai : notification écrite dans"), "{m}");
        let lignes = std::fs::read_to_string(d.chemin(FICHIER_ESSAI)).expect("fichier");
        let v: serde_json::Value = serde_json::from_str(lignes.lines().next().expect("ligne")).expect("json");
        assert_eq!(v["capture_jointe"], true);
        assert_eq!(v["capture"], png.to_string_lossy().as_ref());
        assert!(v["message"].as_str().expect("message").contains("« claude » est bloqué"));
        // Même cible, aussitôt : rien de plus.
        let m = prevenir(&d, true, a).await;
        assert!(m.contains("déjà prévenu"), "{m}");
        assert_eq!(std::fs::read_to_string(d.chemin(FICHIER_ESSAI)).expect("fichier").lines().count(), 1);
    }
}
