//! Les lectures par IMAGE et la compatibilité des captures : `voir`, `texte`, `chercher`, `lire` (numéro, `tN`,
//! `--zone`, `@"ancre"`), `decrire`, `captcha`, `diff`, `attendre` sur des pixels, et les options `--img`, `--voir`,
//! `--attendre` des actions.
//!
//! La commande ne fait qu'acheminer : les arguments partent tels quels au service (`POST /image/<sous-commande>`,
//! corps `{lecteur, etat, args}`), qui les analyse comme l'ancien outil, capture, lit, et rend `{code, stdout,
//! stderr}` — imprimés tels quels. Lecture seule : ni réservation ni cadre, permise sous STOP (le bandeau est sur la
//! sortie d'erreur). `ecran regard` reste la lecture normale ; celles-ci sont le repli par l'image.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::{client, identite};

/// Au-delà, l'image de la dernière `voir` est réputée périmée (`ecran.py:SEUIL_VIEUX`).
const SEUIL_VIEUX: f64 = 60.0;

/// Ce que le service a rendu pour une lecture par image.
#[derive(Debug, Default, PartialEq)]
pub struct Sortie {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub phases: Option<Value>,
}

/// Le délai de lecture de la réponse : une attente dure jusqu'à `--max S` (600 s au plus), une description jusqu'à
/// 90 s de Qwen ; les autres lectures (capture et texte lu) tiennent en une minute.
pub fn delai(commande: &str, args: &[String]) -> Duration {
    let apres = |nom: &str| {
        args.iter()
            .position(|a| a == nom)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.trim().parse::<f64>().ok())
    };
    let secs = match commande {
        "attendre" => {
            apres("--max")
                .or_else(|| apres("--stable"))
                .unwrap_or(60.0)
                .clamp(1.0, 600.0)
                + 45.0
        }
        "verdict" => apres("--attendre").unwrap_or(1.5).clamp(0.0, 30.0) + 30.0,
        "decrire" => 150.0,
        _ => 90.0,
    };
    Duration::from_secs_f64(secs)
}

/// Appelle `POST /image/<commande>` et rend la sortie du service (ou l'erreur d'acheminement, code 1).
pub fn appeler(port: u16, commande: &str, args: &[String]) -> Sortie {
    let corps = json!({
        "lecteur": identite::agent_courant(),
        "etat": identite::dossier_etat().to_string_lossy(),
        "args": args,
    });
    let echec = |m: String| Sortie {
        code: 1,
        stderr: format!("✗ {commande} : {m}\n"),
        ..Default::default()
    };
    let r = match client::poster(
        port,
        &format!("/image/{commande}"),
        corps.to_string().as_bytes(),
        delai(commande, args),
    ) {
        Ok(r) => r,
        Err(m) => {
            return echec(format!(
                "{m} — les lectures par image passent par le service ecran (127.0.0.1:{port} ; PILOTE_REGARD_PORT pour un autre port)"
            ))
        }
    };
    let v: Value = match serde_json::from_slice(&r.corps) {
        Ok(v) => v,
        Err(_) if r.code == 404 => {
            return echec(format!(
                "le service sur le port {port} ne connaît pas /image/{commande} (ancien regard ?) : PILOTE_REGARD_PORT doit viser ecran-service"
            ))
        }
        Err(e) => return echec(format!("réponse illisible du service (HTTP {}) : {e}", r.code)),
    };
    if r.code != 200 {
        return echec(
            v.get("erreur")
                .and_then(|e| e.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("HTTP {}", r.code)),
        );
    }
    lire_sortie(&v)
}

/// La sortie `{code, stdout, stderr, phases?}` du service.
pub fn lire_sortie(v: &Value) -> Sortie {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    Sortie {
        code: v.get("code").and_then(|c| c.as_i64()).unwrap_or(1) as i32,
        stdout: s("stdout"),
        stderr: s("stderr"),
        phases: v.get("phases").cloned().filter(|p| !p.is_null()),
    }
}

/// `--profil` (toute sous-commande de l'ancien outil l'acceptait) : ôté des arguments ; les durées vont sur la
/// sortie d'erreur, au format `PROFIL {"total_s":…, "phases_inclusives":{…}}`.
pub fn sans_profil(args: &[String]) -> (Vec<String>, bool) {
    let reste: Vec<String> = args.iter().filter(|a| *a != "--profil").cloned().collect();
    let profil = reste.len() != args.len();
    (reste, profil)
}

/// La ligne `PROFIL …` : le total mesuré par la commande et les phases mesurées par le service.
pub fn ligne_profil(total: f64, phases: Option<&Value>) -> String {
    let mut incl = serde_json::Map::new();
    if let Some(Value::Object(p)) = phases {
        for (k, v) in p {
            if let Some(s) = v.as_f64() {
                incl.insert(
                    k.clone(),
                    json!({"s": (s * 1000.0).round() / 1000.0, "n": 1}),
                );
            }
        }
    }
    format!(
        "PROFIL {}",
        json!({"total_s": (total * 1000.0).round() / 1000.0, "phases_inclusives": incl})
    )
}

/// Une lecture par image, de bout en bout : acheminée, imprimée, son code rendu.
pub fn executer(commande: &str, args: &[String]) -> i32 {
    let debut = Instant::now();
    let (args, profil) = sans_profil(args);
    let port = match identite::port_service() {
        Ok(p) => p,
        Err(m) => {
            eprintln!("✗ {m}");
            return 1;
        }
    };
    let s = appeler(port, commande, &args);
    print!("{}", s.stdout);
    eprint!("{}", s.stderr);
    if profil {
        eprintln!(
            "{}",
            ligne_profil(debut.elapsed().as_secs_f64(), s.phases.as_ref())
        );
    }
    s.code
}

/// `cliquer X Y --img` : des coordonnées relevées sur l'IMAGE de la dernière `voir` → pixels écran, par le
/// descripteur `ecran.json` (origine et échelle). Rend le point et, si l'image a plus de 60 s, l'avertissement.
pub fn point_image(x: i32, y: i32) -> Result<((i32, i32), Option<String>), String> {
    let chemin = identite::dossier_etat().join("ecran.json");
    let texte = std::fs::read_to_string(chemin).unwrap_or_default();
    let maintenant = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    convertir(&texte, x, y, maintenant)
}

/// Le calcul de [`point_image`] : écran = origine + image ÷ échelle (`ecran.py:cible`).
pub fn convertir(
    descripteur: &str,
    x: i32,
    y: i32,
    maintenant: f64,
) -> Result<((i32, i32), Option<String>), String> {
    const ABSENT: &str = "--img : pas d'image décrite (ecran.json) — refais `ecran voir`";
    let v: Value = serde_json::from_str(descripteur).map_err(|_| ABSENT.to_string())?;
    let o = v.get("origine").and_then(|o| o.as_array());
    let coord = |i: usize| o.and_then(|o| o.get(i)).and_then(|c| c.as_f64());
    let (Some(ox), Some(oy), Some(e)) = (
        coord(0),
        coord(1),
        v.get("echelle")
            .and_then(|e| e.as_f64())
            .filter(|e| *e > 0.0 && e.is_finite()),
    ) else {
        return Err(ABSENT.into());
    };
    let age = maintenant - v.get("ts").and_then(|t| t.as_f64()).unwrap_or(0.0);
    let vieux = (age > SEUIL_VIEUX)
        .then(|| format!("⚠ image vieille de {} s — l'écran a pu changer", age as i64));
    let point = (
        (ox + x as f64 / e).round() as i32,
        (oy + y as f64 / e).round() as i32,
    );
    Ok((point, vieux))
}

/// Avant une action lancée avec `--attendre S` ou `--voir` : le service capture l'écran d'avant (en mémoire).
/// Une capture impossible n'empêche pas l'action ; l'avertissement du service est recopié.
pub fn avant_action(port: u16) {
    let s = appeler(port, "avant", &[]);
    eprint!("{}", s.stderr);
}

/// Après cette action : écran stabilisé (S secondes au plus), « changement … » ou « aucun changement visible »,
/// et l'image d'après avec `--voir`. `parti` faux (rien n'a été envoyé) : la capture d'avant est seulement oubliée.
pub fn verdict_action(port: u16, attendre: Option<f64>, voir: bool, parti: bool) -> Sortie {
    let mut args: Vec<String> = vec![];
    if !parti {
        args.push("--abandon".into());
    }
    if let Some(s) = attendre {
        args.push("--attendre".into());
        args.push(format!("{}", s as i64));
    }
    if voir {
        args.push("--voir".into());
    }
    appeler(port, "verdict", &args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn coordonnees_image_vers_ecran() {
        // Fenêtre active à l'échelle 1 : écran = origine + image.
        let d = r#"{"ts": 1000.0, "origine": [874, 418], "echelle": 1.0, "taille": [812, 604], "mode": "fenetre"}"#;
        assert_eq!(convertir(d, 100, 50, 1010.0), Ok(((974, 468), None)));
        // Aperçu réduit (échelle 0,5) : écran = image × 2.
        let d = r#"{"ts": 1000.0, "origine": [0, 0], "echelle": 0.5, "taille": [1280, 720], "mode": "apercu"}"#;
        assert_eq!(convertir(d, 700, 450, 1010.0), Ok(((1400, 900), None)));
        // `--zone` (échelle 1) : écran = image + (X, Y) de la zone.
        let d = r#"{"ts": 1000.0, "origine": [1690, 100], "echelle": 1, "taille": [800, 1150], "mode": "fenetre"}"#;
        assert_eq!(convertir(d, 10, 20, 1010.0), Ok(((1700, 120), None)));
        // Écran entier réduit à 1 920 px (échelle 0,75).
        let d = r#"{"ts": 1000.0, "origine": [0, 0], "echelle": 0.75, "taille": [1920, 1080], "mode": "plein"}"#;
        assert_eq!(convertir(d, 1050, 675, 1010.0), Ok(((1400, 900), None)));
        // Image de plus de 60 s : convertie, et on le dit.
        let (p, avert) = convertir(d, 1050, 675, 1075.0).expect("convertie");
        assert_eq!(p, (1400, 900));
        assert_eq!(
            avert.as_deref(),
            Some("⚠ image vieille de 75 s — l'écran a pu changer")
        );
        // Pas de descripteur, descripteur illisible, échelle nulle : refus, jamais un point inventé.
        for mauvais in [
            "",
            "pas du json",
            r#"{"origine": [0, 0]}"#,
            r#"{"origine": [0, 0], "echelle": 0}"#,
            r#"{"origine": [0], "echelle": 1}"#,
        ] {
            assert_eq!(
                convertir(mauvais, 1, 2, 0.0),
                Err("--img : pas d'image décrite (ecran.json) — refais `ecran voir`".into()),
                "{mauvais}"
            );
        }
    }

    #[test]
    fn sortie_du_service_et_profil() {
        let s = lire_sortie(
            &json!({"code": 2, "stdout": "ETAT ok\n", "stderr": "⚠ zone rognée\n",
                                    "phases": {"capture": 0.0214, "ocr": 1.2}}),
        );
        assert_eq!(
            (s.code, s.stdout.as_str(), s.stderr.as_str()),
            (2, "ETAT ok\n", "⚠ zone rognée\n")
        );
        assert_eq!(
            ligne_profil(1.5004, s.phases.as_ref()),
            r#"PROFIL {"phases_inclusives":{"capture":{"n":1,"s":0.021},"ocr":{"n":1,"s":1.2}},"total_s":1.5}"#
        );
        // Une réponse sans code n'est jamais un succès.
        assert_eq!(lire_sortie(&json!({})).code, 1);
        let (reste, profil) = sans_profil(&v(&["--zone", "1", "2", "3", "4", "--profil"]));
        assert!(profil);
        assert_eq!(reste, v(&["--zone", "1", "2", "3", "4"]));
        assert!(!sans_profil(&v(&["--json"])).1);
    }

    #[test]
    fn delai_de_lecture_selon_la_commande() {
        assert_eq!(delai("voir", &[]), Duration::from_secs(90));
        assert_eq!(delai("decrire", &[]), Duration::from_secs(150));
        assert_eq!(
            delai("attendre", &v(&["--stable", "6", "--max", "120"])),
            Duration::from_secs(165)
        );
        assert_eq!(
            delai("attendre", &v(&["--texte", "x"])),
            Duration::from_secs(105)
        );
        assert_eq!(
            delai("verdict", &v(&["--attendre", "3", "--voir"])),
            Duration::from_secs(33)
        );
    }
}
