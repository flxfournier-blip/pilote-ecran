//! L'historique des relances d'un appel gardé : une ligne par relance, sans aucune valeur (lot L1).
//!
//! Chaque `appeler` ou `relancer` qui atteint le `fetch` ajoute une ligne à `R/ID/relances.ndjson` (ID : la capture
//! source ; 0600, dossier 0700) :
//!
//! ```text
//! {"ts":"2026-12-03T09:00:00","par":"claude","appel":"compte","numero":14,"methode":"GET","params":["mois"],
//!  "verdict":"conforme","statut":200,"octets":3412,"ms":182,"onglet_ouvert":false}
//! ```
//!
//! Les NOMS des paramètres, jamais leurs valeurs ; ni adresse, ni réponse. Au-delà de 1 000 lignes, le fichier est
//! réécrit avec les 500 dernières. `ecran api liste` en tire « dernière relance 03/12 09:00 conforme » ; le dossier
//! lisible d'une capture (lot L6) et les surveillances (lot L5) le relisent.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Le fichier, dans le dossier de la capture source.
pub const FICHIER: &str = "relances.ndjson";
/// Au-delà, le fichier est réécrit…
pub const MAX_LIGNES: usize = 1000;
/// … avec les dernières.
pub const GARDEES: usize = 500;

/// Une relance.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ligne {
    /// L'heure locale (`AAAA-MM-JJTHH:MM:SS`).
    pub ts: String,
    /// L'agent (ou `script`, `felix`…).
    pub par: String,
    /// L'appel gardé relancé ; `null` pour un `appeler` direct.
    pub appel: Option<String>,
    /// Le numéro de l'échange dans la capture.
    pub numero: usize,
    pub methode: String,
    /// Les NOMS des paramètres appliqués (gardés et donnés), jamais leurs valeurs.
    pub params: Vec<String>,
    /// `conforme`, `session_perdue`… (`verdict::Etat::nom`).
    pub verdict: String,
    pub statut: u64,
    pub octets: u64,
    pub ms: u64,
    pub onglet_ouvert: bool,
}

/// Les noms de paramètres `NOM=VALEUR` (la valeur jamais gardée), sans doublon, dans l'ordre.
pub fn noms(parametres: &[String]) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for p in parametres {
        let n = super::court(p.split('=').next().unwrap_or("").trim(), 40);
        if !n.is_empty() && !v.contains(&n) {
            v.push(n);
        }
    }
    v
}

/// Un identifiant de capture utilisable comme dossier (jamais un chemin lu ailleurs).
fn dossier(racine: &Path, id: &str) -> Result<PathBuf, String> {
    let sur = !id.is_empty()
        && id.len() <= 80
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !id.starts_with('-');
    if !sur || id == super::APPELS {
        return Err(format!("historique : identifiant de capture illisible « {} »", super::court(id, 40)));
    }
    Ok(racine.join(id))
}

/// Ajoute une ligne à l'historique de la capture `id` ; au-delà de 1 000 lignes, le fichier est réécrit avec les
/// 500 dernières (d'un coup).
pub fn ajouter(racine: &Path, id: &str, l: &Ligne) -> Result<(), String> {
    let d = dossier(racine, id)?;
    super::dossier_prive(racine)?;
    super::dossier_prive(&d)?;
    let f = d.join(FICHIER);
    let ligne = serde_json::to_string(l).map_err(|e| e.to_string())?;
    let existant = std::fs::read_to_string(&f).unwrap_or_default();
    let n = existant.lines().filter(|x| !x.trim().is_empty()).count();
    if n + 1 > MAX_LIGNES {
        let mut garde: Vec<&str> = existant.lines().filter(|x| !x.trim().is_empty()).collect();
        let debut = garde.len().saturating_sub(GARDEES - 1);
        garde.drain(..debut);
        let mut texte = garde.join("\n");
        texte.push('\n');
        texte.push_str(&ligne);
        texte.push('\n');
        return super::ecrire_prive(&f, texte.as_bytes());
    }
    let mut o = std::fs::OpenOptions::new();
    o.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut fichier = o.open(&f).map_err(|e| format!("{} : {e}", f.display()))?;
    fichier.write_all(format!("{ligne}\n").as_bytes()).map_err(|e| format!("{} : {e}", f.display()))
}

/// Les `n` dernières relances de la capture `id` (de la plus ancienne à la plus récente).
pub fn lire(racine: &Path, id: &str, n: usize) -> Vec<Ligne> {
    let Ok(d) = dossier(racine, id) else {
        return vec![];
    };
    let v: Vec<Ligne> = std::fs::read_to_string(d.join(FICHIER))
        .unwrap_or_default()
        .lines()
        .filter_map(|x| serde_json::from_str(x).ok())
        .collect();
    let debut = v.len().saturating_sub(n);
    v[debut..].to_vec()
}

/// La dernière relance de chaque appel gardé, toutes captures confondues (clé : le nom en minuscules).
pub fn derniere_par_appel(racine: &Path) -> BTreeMap<String, Ligne> {
    let mut m: BTreeMap<String, Ligne> = BTreeMap::new();
    let Ok(it) = std::fs::read_dir(racine) else {
        return m;
    };
    for d in it.flatten() {
        let id = d.file_name().to_string_lossy().to_string();
        if id == super::APPELS || !d.path().is_dir() {
            continue;
        }
        for l in lire(racine, &id, MAX_LIGNES) {
            let Some(nom) = l.appel.as_ref().map(|n| n.to_lowercase()) else {
                continue;
            };
            if m.get(&nom).is_none_or(|x| x.ts <= l.ts) {
                m.insert(nom, l);
            }
        }
    }
    m
}

/// Ce que `ecran api liste` ajoute à un appel gardé : « · dernière relance 03/12 09:00 conforme » ou
/// « · jamais relancé ».
pub fn mention(l: Option<&Ligne>) -> String {
    match l {
        Some(l) => {
            let jour = format!("{}/{}", l.ts.get(8..10).unwrap_or("?"), l.ts.get(5..7).unwrap_or("?"));
            format!(" · dernière relance {jour} {} {}", l.ts.get(11..16).unwrap_or("?"), l.verdict)
        }
        None => " · jamais relancé".to_string(),
    }
}

/// La même chose pour `liste --json` : `{ts, verdict, statut}` ou `null`.
pub fn mention_json(l: Option<&Ligne>) -> Value {
    l.map(|l| json!({"ts": l.ts, "verdict": l.verdict, "statut": l.statut, "par": l.par}))
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bac(nom: &str) -> PathBuf {
        let t = std::env::temp_dir().join(format!("ecran-historique-{nom}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        t
    }

    fn ligne(i: usize, appel: Option<&str>, verdict: &str) -> Ligne {
        Ligne {
            ts: format!("2026-12-03T09:{:02}:{:02}", (i / 60) % 60, i % 60),
            par: "claude".into(),
            appel: appel.map(String::from),
            numero: 14,
            methode: "GET".into(),
            params: noms(&["mois=2026-11".into(), "page=2".into(), "mois=2026-12".into()]),
            verdict: verdict.into(),
            statut: 200,
            octets: 3412,
            ms: 182,
            onglet_ouvert: false,
        }
    }

    #[test]
    fn ligne_sans_valeur_et_droits() {
        let r = bac("droits");
        ajouter(&r, "20261203-090000-essai", &ligne(1, Some("suivi"), "conforme")).unwrap();
        let f = r.join("20261203-090000-essai").join(FICHIER);
        let texte = std::fs::read_to_string(&f).unwrap();
        assert_eq!(
            texte.trim(),
            r#"{"ts":"2026-12-03T09:00:01","par":"claude","appel":"suivi","numero":14,"methode":"GET","params":["mois","page"],"verdict":"conforme","statut":200,"octets":3412,"ms":182,"onglet_ouvert":false}"#
        );
        assert!(!texte.contains("2026-11") && !texte.contains("page=2"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert!(ajouter(&r, "../ailleurs", &ligne(1, None, "conforme")).is_err());
        assert!(ajouter(&r, "appels", &ligne(1, None, "conforme")).is_err());
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Au-delà de 1 000 lignes : les 500 dernières, toujours 0600.
    #[test]
    fn rotation_1000_vers_500() {
        let r = bac("rotation");
        let id = "20261203-090000";
        for i in 0..MAX_LIGNES {
            ajouter(&r, id, &ligne(i, Some("compte"), "conforme")).unwrap();
        }
        assert_eq!(lire(&r, id, 5000).len(), MAX_LIGNES);
        ajouter(&r, id, &ligne(MAX_LIGNES, Some("compte"), "session_perdue")).unwrap();
        let v = lire(&r, id, 5000);
        assert_eq!(v.len(), GARDEES);
        assert_eq!(v.last().unwrap().verdict, "session_perdue");
        assert_eq!(v.first().unwrap(), &ligne(MAX_LIGNES + 1 - GARDEES, Some("compte"), "conforme"));
        assert_eq!(lire(&r, id, 3).len(), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let f = r.join(id).join(FICHIER);
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn derniere_relance_par_appel() {
        let r = bac("derniere");
        ajouter(&r, "20261201-080000", &ligne(5, Some("Compte"), "conforme")).unwrap();
        ajouter(&r, "20261203-090000", &ligne(7, Some("compte"), "session_perdue")).unwrap();
        ajouter(&r, "20261203-090000", &ligne(9, None, "conforme")).unwrap();
        ajouter(&r, "20261203-090000", &ligne(2, Some("colis"), "conforme")).unwrap();
        let m = derniere_par_appel(&r);
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(m["compte"].verdict, "session_perdue");
        assert_eq!(mention(m.get("compte")), " · dernière relance 03/12 09:00 session_perdue");
        assert_eq!(mention(None), " · jamais relancé");
        assert_eq!(mention_json(m.get("colis"))["verdict"], "conforme");
        let _ = std::fs::remove_dir_all(&r);
    }
}
