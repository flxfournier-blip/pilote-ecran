//! Le jeton des routes qui agissent (décision 2 du 12/11/2026, relecture L032 : « le pont permet d'agir »).
//!
//! Généré au démarrage du service (32 octets de `/dev/urandom`, en hexadécimal), écrit dans `<dossier d'état>/jeton`
//! en 0600, lu par la commande `ecran` qui le présente dans l'en-tête `X-Ecran-Jeton`. Sans lui, une route qui agit
//! répond 401 et RIEN ne part. Les lectures restent ouvertes en local (hôte de boucle locale, pas un navigateur).
//!
//! Ce qui « agit » : par défaut TOUTE requête qui n'est pas une lecture (`GET`, `HEAD`) — une route ajoutée demain
//! est protégée sans qu'on y pense — sauf la courte liste [`POST_SANS_EFFET`] des POST qui ne font que lire ou
//! déclarer (le TPE simulé poste `/annonce` sans jeton : contrat F13).
//!
//! Le jeton n'est jamais journalisé ni rendu : `Debug` le masque, les refus ne le citent pas, la comparaison est en
//! temps constant.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

/// Nom du fichier dans le dossier d'état.
pub const FICHIER: &str = "jeton";
/// En-tête HTTP qui le porte (minuscules : forme canonique des en-têtes).
pub const ENTETE: &str = "x-ecran-jeton";
/// Les POST qui n'agissent pas sur l'écran : une application déclare ce qu'elle affiche (`/annonce`), une attente
/// (`/attendre`), ce que voient les barreaux de perception (`/trouver`), l'œil (`/oeil`).
pub const POST_SANS_EFFET: &[&str] = &["/annonce", "/attendre", "/trouver", "/oeil"];

/// Le secret partagé avec la commande. Jamais affiché.
#[derive(Clone, PartialEq, Eq)]
pub struct Jeton(String);

impl std::fmt::Debug for Jeton {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Jeton(<masqué, {} caractères>)", self.0.len())
    }
}

impl Jeton {
    /// 32 octets du noyau, en hexadécimal (64 caractères).
    pub fn generer() -> std::io::Result<Jeton> {
        let mut octets = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut octets)?;
        Ok(Jeton(octets.iter().map(|o| format!("{o:02x}")).collect()))
    }

    #[cfg(test)]
    pub fn de(s: &str) -> Jeton {
        Jeton(s.to_string())
    }

    /// Écrit le jeton dans `dossier/jeton`, en 0600, sans instant où il serait lisible par d'autres : fichier
    /// temporaire créé en 0600 (`O_EXCL`), puis renommage atomique.
    pub fn ecrire(&self, dossier: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dossier)?;
        let tmp = dossier.join(format!("{FICHIER}.tmp.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(self.0.as_bytes())?;
        f.sync_all()?;
        let fin = dossier.join(FICHIER);
        std::fs::rename(&tmp, &fin)?;
        Ok(fin)
    }

    /// Le jeton présenté est-il le bon ? Comparaison en temps constant (aucune sortie anticipée sur le premier
    /// octet différent ; la longueur, elle, n'est pas un secret).
    pub fn accepte(&self, presente: Option<&[u8]>) -> bool {
        let Some(p) = presente else { return false };
        let attendu = self.0.as_bytes();
        if p.len() != attendu.len() {
            return false;
        }
        let mut ecart = 0u8;
        for (a, b) in attendu.iter().zip(p.iter()) {
            ecart |= a ^ b;
        }
        std::hint::black_box(ecart) == 0
    }
}

static JETON: OnceLock<Jeton> = OnceLock::new();

/// Génère le jeton du service, l'écrit dans le dossier d'état et le garde en mémoire. Une seule fois, au démarrage.
pub fn installer(dossier: &Path) -> Result<PathBuf, String> {
    let j = Jeton::generer().map_err(|e| format!("jeton impossible à générer (/dev/urandom) : {e}"))?;
    let chemin = j
        .ecrire(dossier)
        .map_err(|e| format!("jeton impossible à écrire dans {} : {e}", dossier.display()))?;
    let _ = JETON.set(j);
    Ok(chemin)
}

/// Cette requête doit-elle présenter le jeton ?
pub fn exige(methode: &Method, chemin: &str) -> bool {
    !(methode == Method::GET
        || methode == Method::HEAD
        || (methode == Method::POST && POST_SANS_EFFET.contains(&chemin)))
}

/// Le refus : 401, une enveloppe d'usage (la commande l'affiche telle quelle) et le champ `erreur` des autres routes.
/// Ne cite ni le jeton attendu ni celui présenté.
pub fn refus(chemin: &str, presente: bool) -> Response {
    let m = message_refus(chemin, presente);
    let mut v = serde_json::to_value(ecran_commun::Enveloppe::usage("?", m.clone()))
        .unwrap_or_else(|_| serde_json::json!({}));
    if let Some(o) = v.as_object_mut() {
        o.insert("erreur".into(), serde_json::json!(m));
    }
    (StatusCode::UNAUTHORIZED, Json(v)).into_response()
}

/// Les mots du refus. Ils ne disent pas où est le jeton (relecture finale du 04/12, C37) : les juges de `ecran api`
/// (qui écrit, à qui vont les valeurs) vivent dans la commande, et ce message n'a pas à servir de mode d'emploi à un
/// `curl` qui passerait à côté d'eux.
fn message_refus(chemin: &str, presente: bool) -> String {
    format!(
        "jeton {} : la route {chemin} agit, elle est réservée à la commande `ecran` — passe par elle ; rien n'est parti",
        if presente { "refusé" } else { "absent" }
    )
}

/// Juge une requête contre un jeton donné (pur : testable sans service).
pub fn juger(jeton: Option<&Jeton>, methode: &Method, chemin: &str, h: &HeaderMap) -> Result<(), bool> {
    if !exige(methode, chemin) {
        return Ok(());
    }
    let presente = h.get(ENTETE).map(|v| v.as_bytes());
    match jeton {
        Some(j) if j.accepte(presente) => Ok(()),
        _ => Err(presente.is_some()),
    }
}

/// La couche du pont : toute requête qui agit doit présenter le jeton du service. Sans jeton installé (ne devrait
/// pas arriver : le service ne démarre pas sans lui), tout ce qui agit est refusé.
pub async fn garde(req: axum::extract::Request, suite: axum::middleware::Next) -> Response {
    match juger(JETON.get(), req.method(), req.uri().path(), req.headers()) {
        Ok(()) => suite.run(req).await,
        Err(presente) => refus(req.uri().path(), presente),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn genere_ecrit_en_0600_et_ne_s_affiche_jamais() {
        let t = tempfile::tempdir().expect("tmp");
        let j = Jeton::generer().expect("urandom");
        assert_eq!(j.0.len(), 64);
        assert!(j.0.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(j, Jeton::generer().expect("urandom"), "deux jetons ne se ressemblent pas");
        let p = j.ecrire(t.path()).expect("écrit");
        assert_eq!(p, t.path().join("jeton"));
        let mode = std::fs::metadata(&p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "lisible par son seul propriétaire");
        assert_eq!(std::fs::read_to_string(&p).expect("lu"), j.0);
        // Réécrit (redémarrage du service) : toujours 0600, plus aucun fichier temporaire.
        let j2 = Jeton::generer().expect("urandom");
        j2.ecrire(t.path()).expect("réécrit");
        assert_eq!(std::fs::read_to_string(&p).expect("lu"), j2.0);
        assert_eq!(std::fs::read_dir(t.path()).expect("dossier").count(), 1);
        let d = format!("{j:?}");
        assert!(!d.contains(&j.0) && d.contains("masqué"), "{d}");
    }

    #[test]
    fn comparaison_exacte() {
        let j = Jeton::de("abcdef0123456789");
        assert!(j.accepte(Some(b"abcdef0123456789")));
        assert!(!j.accepte(Some(b"abcdef012345678a")));
        assert!(!j.accepte(Some(b"abcdef012345678")));
        assert!(!j.accepte(Some(b"")));
        assert!(!j.accepte(None));
    }

    #[test]
    fn ce_qui_agit_exige_le_jeton_les_lectures_non() {
        for (m, c, attendu) in [
            (Method::GET, "/regard", false),
            (Method::GET, "/sante", false),
            (Method::GET, "/carte/flux", false),
            (Method::POST, "/annonce", false),
            (Method::POST, "/attendre", false),
            (Method::POST, "/trouver", false),
            (Method::POST, "/oeil", false),
            (Method::POST, "/agir", true),
            (Method::POST, "/fenetre", true),
            (Method::POST, "/presse-papiers", true),
            (Method::POST, "/route-de-demain", true),
            (Method::PUT, "/regard", true),
            (Method::DELETE, "/presse-papiers", true),
        ] {
            assert_eq!(exige(&m, c), attendu, "{m} {c}");
        }
    }

    /// Décision 2 : sans jeton → refus, avec un faux → refus, avec le bon → passe ; une lecture passe sans rien.
    #[test]
    fn sans_jeton_refus_avec_le_bon_passe() {
        let j = Jeton::de("0123456789abcdef");
        let mut h = HeaderMap::new();
        assert_eq!(juger(Some(&j), &Method::POST, "/agir", &h), Err(false));
        assert_eq!(juger(Some(&j), &Method::GET, "/regard", &h), Ok(()));
        assert_eq!(juger(Some(&j), &Method::POST, "/annonce", &h), Ok(()));
        h.insert(ENTETE, HeaderValue::from_static("0123456789abcdee"));
        assert_eq!(juger(Some(&j), &Method::POST, "/agir", &h), Err(true));
        h.insert(ENTETE, HeaderValue::from_static("0123456789abcdef"));
        assert_eq!(juger(Some(&j), &Method::POST, "/agir", &h), Ok(()));
        // Sans jeton installé : rien de ce qui agit ne passe, même avec un en-tête.
        assert_eq!(juger(None, &Method::POST, "/agir", &h), Err(true));
    }

    #[test]
    fn le_refus_ne_cite_aucun_jeton() {
        let r = refus("/agir", true);
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    /// Relecture finale du 04/12 (C37) : le refus ne dit pas OÙ est le jeton — un agent pressé, ou une consigne
    /// injectée, n'y lit pas le mode d'emploi d'un `curl` qui passerait à côté des juges de la commande.
    #[test]
    fn le_refus_ne_dit_pas_ou_est_le_jeton() {
        for presente in [false, true] {
            let m = message_refus("/navigateur", presente);
            assert!(!m.contains("/jeton") && !m.contains("dossier d'état") && !m.contains("0600"), "{m}");
            assert!(m.contains("réservée à la commande `ecran`") && m.contains("rien n'est parti"), "{m}");
        }
        assert!(message_refus("/agir", false).starts_with("jeton absent"));
        assert!(message_refus("/agir", true).starts_with("jeton refusé"));
    }
}
