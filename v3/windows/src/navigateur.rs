//! Le navigateur de l'agent sous Windows (03/12/2026) : `ecran navigateur ouvrir [URL] [--profil NOM] | liste |
//! fermer [PORT|PROFIL]`. Chrome (ou Edge, toujours présent), VISIBLE, lancé par `ecran` avec un port de débogage
//! (9225-9229, sur 127.0.0.1) et un profil à lui (`%LOCALAPPDATA%\pilote-ecran\navigateurs\NOM`) : jamais le
//! navigateur de l'utilisateur ni ses sessions. Le profil `pilote` (par défaut) garde ses connexions d'un jour à
//! l'autre ; `jetable` est effacé à la fermeture.
//!
//! Provenance : le registre `navigateurs.json` (port, pid, profil, agent). Un navigateur est à l'agent si le processus
//! « browser » qui tient le port (`SystemInfo.getProcessInfo`) est celui que `ecran` a lancé. Un navigateur que
//! l'utilisateur a ouvert lui-même n'est jamais écouté (`ecran api`) : dans le doute, il est à lui.
//!
//! Portable (le lancement, lui, passe par `actions::lancer_suivi` dans `service.rs` : réservation, fenêtres retenues).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ecran_commun::Code;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::devtools;

/// Ports de débogage des navigateurs d'agent (les mêmes que sous Linux).
pub const PLAGE: (u16, u16) = (9225, 9229);

/// Une entrée du registre des navigateurs d'agent.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Entree {
    pub port: u16,
    pub pid: u32,
    pub profil: String,
    /// Dossier du profil (`--user-data-dir`).
    pub dossier: String,
    /// L'agent qui l'a lancé.
    pub par: String,
    pub ts: f64,
    /// L'exécutable (Chrome ou Edge).
    #[serde(default)]
    pub programme: String,
}

impl Entree {
    pub fn nom(&self) -> String {
        format!("navigateur {} (profil {})", self.port, self.profil)
    }
}

/// Un refus : code, message, suite conseillée.
pub type Refus = (Code, String, Option<String>);

pub fn chemin_registre(dossier: &Path) -> PathBuf {
    dossier.join("navigateurs.json")
}

pub fn lire(dossier: &Path) -> Vec<Entree> {
    std::fs::read(chemin_registre(dossier))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn ecrire(dossier: &Path, entrees: &[Entree]) -> Result<(), String> {
    let p = chemin_registre(dossier);
    let tmp = p.with_extension("tmp");
    let texte = serde_json::to_vec_pretty(entrees).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, texte).map_err(|e| format!("{} : {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{} : {e}", p.display()))
}

/// `pilote` par défaut ; lettres, chiffres, - et _ (40 au plus).
pub fn profil_valide(p: Option<&str>) -> Result<String, String> {
    let p = p.map(str::trim).filter(|p| !p.is_empty()).unwrap_or("pilote");
    if p.chars().count() > 40 || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("--profil : pilote, jetable, ou un nom (lettres, chiffres, - et _ ; 40 au plus)".into());
    }
    Ok(p.to_string())
}

pub fn dossier_profil(dossier: &Path, profil: &str) -> PathBuf {
    dossier.join("navigateurs").join(profil)
}

/// L'exécutable du navigateur : `ECRAN_NAVIGATEUR`, sinon Chrome, sinon Edge (toujours là sous Windows 10/11).
pub fn executable() -> Result<String, String> {
    if let Ok(v) = std::env::var("ECRAN_NAVIGATEUR") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Ok(v);
        }
    }
    let mut candidats: Vec<PathBuf> = vec![];
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Ok(d) = std::env::var(var) {
            candidats.push(PathBuf::from(&d).join(r"Google\Chrome\Application\chrome.exe"));
        }
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(d) = std::env::var(var) {
            candidats.push(PathBuf::from(&d).join(r"Microsoft\Edge\Application\msedge.exe"));
        }
    }
    candidats
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string())
        .ok_or_else(|| "ni Chrome ni Edge trouvé (ECRAN_NAVIGATEUR pour donner le chemin d'un navigateur)".into())
}

/// « Chrome », « Edge », ou le nom du fichier.
pub fn nom_programme(chemin: &str) -> String {
    let f = chemin.rsplit(['\\', '/']).next().unwrap_or(chemin).to_lowercase();
    if f.starts_with("msedge") {
        "Edge".into()
    } else if f.starts_with("chrome") {
        "Chrome".into()
    } else {
        f
    }
}

/// Les arguments du navigateur de l'agent : port de débogage sur la boucle locale, profil à lui, accessibilité
/// (UI Automation lit la page), aucune option qui cache l'automatisation.
pub fn arguments(port: u16, profil: &Path, url: Option<&str>) -> Vec<String> {
    vec![
        format!("--remote-debugging-port={port}"),
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--user-data-dir={}", profil.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--force-renderer-accessibility".into(),
        "--new-window".into(),
        url.unwrap_or("about:blank").to_string(),
    ]
}

/// Une adresse qu'on ouvre : http(s) seulement (ni `javascript:`, ni `file:`, ni pages internes).
pub fn adresse_valide(u: &str) -> Result<String, String> {
    let u = u.trim();
    let bas = u.to_lowercase();
    if bas.starts_with("http://") || bas.starts_with("https://") {
        return Ok(u.to_string());
    }
    if bas == "about:blank" {
        return Ok(u.to_string());
    }
    if !bas.contains("://") && !bas.contains(':') && bas.contains('.') && !bas.contains(' ') {
        return Ok(format!("https://{u}"));
    }
    Err(format!("adresse « {} » refusée : http(s) seulement", u.chars().take(60).collect::<String>()))
}

/// Les navigateurs d'agent vivants : le port répond et son navigateur a le pid inscrit. Les entrées mortes sont
/// retirées du registre.
pub async fn vivants(dossier: &Path) -> Vec<Entree> {
    let entrees = lire(dossier);
    let mut bons = vec![];
    for e in &entrees {
        if devtools::repond(e.port).await && devtools::pid_du_navigateur(e.port).await.ok() == Some(e.pid) {
            bons.push(e.clone());
        }
    }
    if bons.len() != entrees.len() {
        let _ = ecrire(dossier, &bons);
    }
    bons
}

/// Le navigateur d'agent visé (port ou profil), ou le seul ouvert, ou le dernier ouvert par cet agent.
pub async fn choisir(dossier: &Path, demande: Option<&str>, lecteur: &str) -> Result<Entree, Refus> {
    let tous = vivants(dossier).await;
    if let Some(n) = demande.map(str::trim).filter(|n| !n.is_empty()) {
        if let Some(e) = tous.iter().find(|e| n.parse::<u16>().ok() == Some(e.port) || e.profil == n) {
            return Ok(e.clone());
        }
        // Un port qui répond sans être au registre : un navigateur que l'utilisateur a ouvert lui-même.
        if let Ok(p) = n.parse::<u16>() {
            if devtools::repond(p).await {
                return Err((
                    Code::Usage,
                    format!(
                        "le navigateur du port {p} n'a pas été ouvert par `ecran navigateur ouvrir` : c'est celui de \
                         l'utilisateur — rien n'y est écouté ni envoyé"
                    ),
                    Some("`ecran navigateur ouvrir [URL]` pour ouvrir TON navigateur".into()),
                ));
            }
        }
        return Err((
            Code::Introuvable,
            format!("navigateur « {n} » introuvable (port ou profil)"),
            Some("`ecran navigateur liste`".into()),
        ));
    }
    match tous.len() {
        0 => Err((
            Code::Introuvable,
            "aucun navigateur d'agent ouvert".into(),
            Some("`ecran navigateur ouvrir URL` lance le tien (fenêtre visible)".into()),
        )),
        1 => Ok(tous[0].clone()),
        n => {
            let mut miens: Vec<&Entree> = tous.iter().filter(|e| e.par == lecteur).collect();
            miens.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
            miens.first().map(|e| (*e).clone()).ok_or((
                Code::Introuvable,
                format!(
                    "{n} navigateurs d'agent ouverts ({}) : lequel ?",
                    tous.iter().map(Entree::nom).collect::<Vec<_>>().join(", ")
                ),
                Some("ajoute `--navigateur PORT` (ou le nom du profil)".into()),
            ))
        }
    }
}

/// Le premier port libre de la plage (ni au registre, ni à l'écoute).
pub async fn port_libre(dossier: &Path) -> Option<u16> {
    let pris: Vec<u16> = lire(dossier).iter().map(|e| e.port).collect();
    for p in PLAGE.0..=PLAGE.1 {
        if !pris.contains(&p) && tokio::net::TcpStream::connect(("127.0.0.1", p)).await.is_err() {
            return Some(p);
        }
    }
    None
}

/// Attend que le port réponde (au plus `delai`).
pub async fn attendre_port(port: u16, delai: Duration) -> bool {
    let fin = tokio::time::Instant::now() + delai;
    while tokio::time::Instant::now() < fin {
        if devtools::repond(port).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    false
}

/// `ecran navigateur liste` : (texte, données).
pub async fn liste(dossier: &Path) -> (String, Value) {
    let tous = vivants(dossier).await;
    let mut lignes = vec![];
    let mut donnees = vec![];
    for e in &tous {
        let onglets = devtools::cibles(e.port).await.unwrap_or_default();
        lignes.push(format!(
            "  port {} · profil {} · {} · processus {} · lancé par {} · {} onglet(s)",
            e.port,
            e.profil,
            nom_programme(&e.programme),
            e.pid,
            e.par,
            onglets.iter().filter(|c| c.genre == "page").count()
        ));
        for c in onglets.iter().filter(|c| c.genre == "page") {
            lignes.push(format!("      « {} » — {}", c.titre.chars().take(60).collect::<String>(), c.url));
        }
        donnees.push(json!({"port": e.port, "profil": e.profil, "pid": e.pid, "par": e.par, "programme": e.programme,
            "onglets": onglets.iter().filter(|c| c.genre == "page").map(|c| json!({"titre": c.titre, "url": c.url})).collect::<Vec<_>>()}));
    }
    (lignes.join("\n"), json!(donnees))
}

/// Ferme un navigateur d'agent (port relu fermé), le retire du registre, efface un profil jetable.
pub async fn fermer(dossier: &Path, demande: Option<&str>, lecteur: &str) -> Result<(Entree, bool), Refus> {
    let e = choisir(dossier, demande, lecteur).await?;
    devtools::fermer_navigateur(e.port).await.map_err(|m| (Code::Introuvable, m, None))?;
    let fin = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < fin && devtools::repond(e.port).await {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let ferme = !devtools::repond(e.port).await;
    if ferme {
        let reste: Vec<Entree> = lire(dossier).into_iter().filter(|x| x.port != e.port).collect();
        let _ = ecrire(dossier, &reste);
        if e.profil.starts_with("jetable") {
            // Le profil d'un navigateur jetable part avec lui (jamais un autre dossier que le sien).
            let d = PathBuf::from(&e.dossier);
            if d.starts_with(dossier.join("navigateurs")) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    Ok((e, ferme))
}

/// Lot L9 : après `navigateur ouvrir URL` (`service.rs`), la suite dit qu'un appel gardé part de ce site (l'adresse
/// relue de l'onglet) — l'agent prend le raccourci au lieu de cliquer. Rien n'est rejoué ; les noms des appels
/// seulement. Ici (portable) pour être éprouvé sous Linux aussi. Sur un site de `ECRAN_API_SITES_PERSONNELS` (vide par
/// défaut ; aucun lecteur n'y est tenu pour local, comme au MCP) : `--vers DOSSIER`, jamais la commande nue.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn astuce_api(dossier: &Path, env: &mut ecran_commun::Enveloppe, url: &str) {
    let personnels = ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_PERSONNELS").ok().as_deref());
    astuce_api_selon(dossier, env, url, &personnels);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn astuce_api_selon(dossier: &Path, env: &mut ecran_commun::Enveloppe, url: &str, personnels: &[String]) {
    use ecran_commun::api::dossier as d;
    if env.code_sortie != Code::Succes {
        return;
    }
    if let Some(a) = d::astuce(d::WINDOWS, &crate::trafic::racine(dossier), url, personnels) {
        env.suite = Some(d::suite_avec_astuce(env.suite.take(), a));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profils_et_adresses() {
        assert_eq!(profil_valide(None).unwrap(), "pilote");
        assert_eq!(profil_valide(Some("jetable")).unwrap(), "jetable");
        assert!(profil_valide(Some("../x")).is_err());
        assert_eq!(adresse_valide("https://exemple.fr/a").unwrap(), "https://exemple.fr/a");
        assert_eq!(adresse_valide("exemple.fr").unwrap(), "https://exemple.fr");
        assert!(adresse_valide("javascript:alert(1)").is_err());
        assert!(adresse_valide("file:///C:/x").is_err());
    }

    #[test]
    fn arguments_du_navigateur() {
        let a = arguments(9225, Path::new(r"C:\Users\x\AppData\Local\pilote-ecran\navigateurs\pilote"), None);
        assert!(a.contains(&"--remote-debugging-port=9225".to_string()));
        assert!(a.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(a.iter().any(|x| x.starts_with("--user-data-dir=")));
        assert_eq!(a.last().unwrap(), "about:blank");
        assert!(!a.iter().any(|x| x.contains("headless") || x.contains("automation")));
        assert_eq!(nom_programme(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"), "Edge");
        assert_eq!(nom_programme(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), "Chrome");
    }

    #[test]
    fn registre_aller_retour() {
        let d = std::env::temp_dir().join(format!("ecran-nav-essai-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let e = Entree { port: 9225, pid: 42, profil: "pilote".into(), par: "claude".into(), ..Default::default() };
        ecrire(&d, std::slice::from_ref(&e)).unwrap();
        assert_eq!(lire(&d), vec![e]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Lot L9 : `navigateur ouvrir URL` sur un site d'où part un appel gardé — la suite le dit (commande Windows),
    /// ajoutée à la suite d'origine ; une enveloppe en échec, un autre site : rien.
    #[test]
    fn astuce_apres_navigateur_ouvrir() {
        use crate::trafic;
        let d = std::env::temp_dir().join(format!("ecran-win-astuce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let appels = trafic::racine(&d).join(ecran_commun::api::APPELS);
        std::fs::create_dir_all(&appels).expect("dossier");
        let g = ecran_commun::api::Garde {
            nom: "produits".into(),
            methode: "GET".into(),
            origine: "http://127.0.0.1:8080".into(),
            modele: "http://127.0.0.1:8080/api/produits?q=…".into(),
            capture: "20261204-090000".into(),
            ..Default::default()
        };
        std::fs::write(appels.join("produits.json"), serde_json::to_vec(&g).expect("json")).expect("garde");
        let mut env = trafic::fait("navigateur", "navigateur ouvert", "devtools", vec![]);
        env.suite = Some("pilote ses pages".into());
        astuce_api(&d, &mut env, "http://127.0.0.1:8080/");
        let s = env.suite.clone().unwrap_or_default();
        assert!(
            s.starts_with("pilote ses pages ; un appel gardé existe pour ce site : produits (`ecran.exe api relancer produits`)"),
            "{s}"
        );
        let mut autre = trafic::fait("navigateur", "navigateur ouvert", "devtools", vec![]);
        astuce_api(&d, &mut autre, "http://127.0.0.1:9090/");
        assert_eq!(autre.suite, None, "un autre site");
        let mut echec = trafic::pas_fait("navigateur", Code::Introuvable, "non", None);
        astuce_api(&d, &mut echec, "http://127.0.0.1:8080/");
        assert_eq!(echec.suite, None, "pas après un échec");
        // Un site de données personnelles : `--vers DOSSIER`, jamais la commande nue.
        let mut perso = trafic::fait("navigateur", "navigateur ouvert", "devtools", vec![]);
        astuce_api_selon(&d, &mut perso, "http://127.0.0.1:8080/", &["127.0.0.1:8080".into()]);
        let s = perso.suite.unwrap_or_default();
        assert!(s.contains("produits (`ecran.exe api relancer produits --vers DOSSIER`") && !s.contains("produits`)"), "{s}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
