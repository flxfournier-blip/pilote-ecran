//! La rétention des captures (lot L9 ; critique du plan, point 9 ; décision du 03/12/2026) : une capture — son HAR
//! porte des réponses complètes et les jetons des en-têtes rejoués — n'est pas gardée telle quelle pour toujours.
//!
//! - [`compacter`] : ne garde dans le HAR que les échanges d'un appel gardé, leurs réponses RETIRÉES : une réponse
//!   JSON devient sa forme (les clés, chaque valeur remplacée par une valeur vide de son type : le verdict « forme
//!   changée » se juge encore), toute autre n'a plus que son type et sa taille ; les en-têtes de réponse réduits à
//!   `content-type` et `location` ; la page d'où partait l'échange réduite à son origine. La requête reste entière
//!   (le rejeu en a besoin) : `relancer` marche encore. `voir` ne montre plus que ces échanges, `garder` un autre point
//!   n'est plus possible. Idempotent : une capture compactée ne l'est pas deux fois.
//! - [`effacer`] : le dossier de la capture — refusé si un appel gardé en dépend ([`appels_de`]) ; la commande peut
//!   oublier ces appels d'abord (`--avec-appels`).
//! - [`agees`] : les captures écrites il y a plus de N jours ; [`RETENTION_JOURS`] par défaut
//!   (`ECRAN_API_RETENTION_JOURS`, 0 : jamais) — après chaque `arreter`, la commande compacte celles qui ont passé
//!   l'âge ; lancée par un agent, jamais avant [`RETENTION_JOURS`] ([`jours_appliques`]).
//! - [`taille`] : ce que pèsent les captures sur le disque (dit par `liste`).
//!
//! Aucune valeur au journal ni dans les messages : des identifiants de capture, des nombres.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use super::{Echange, Meta};

/// Les captures sont compactées passé cet âge (jours), sauf réglage.
pub const RETENTION_JOURS: u32 = 90;
/// La variable du réglage : un nombre de jours, 0 pour jamais.
pub const VARIABLE: &str = "ECRAN_API_RETENTION_JOURS";
/// Un âge au plus (10 ans) : au-delà, c'est une faute de frappe.
const AGE_MAX: u32 = 3650;

/// Le réglage lu : `None` = jamais compacter ; absent, vide ou illisible : [`RETENTION_JOURS`].
pub fn jours_de_retention(v: Option<&str>) -> Option<u32> {
    match v.map(str::trim).filter(|x| !x.is_empty()).map(str::parse::<u32>) {
        Some(Ok(0)) => None,
        Some(Ok(n)) => Some(n.min(AGE_MAX)),
        _ => Some(RETENTION_JOURS),
    }
}

/// L'âge que la rétention AUTOMATIQUE applique (après `arreter` et `liste`, au tour des surveillances), selon qui a
/// lancé la commande (relecture finale du 04/12, C35 : `api compacter` est refusé à un agent, mais
/// `ECRAN_API_RETENTION_JOURS=1 ecran api liste` compactait tout ce qui avait plus d'un jour). Félix à son terminal
/// et la minuterie (l'environnement de son unité) : le réglage tel quel. Un agent : jamais moins que
/// [`RETENTION_JOURS`] — la variable posée sur sa ligne peut allonger l'âge ou couper la compaction (0), pas la hâter.
pub fn jours_appliques(v: Option<&str>, par_un_agent: bool) -> Option<u32> {
    let reglage = jours_de_retention(v);
    if par_un_agent {
        reglage.map(|n| n.max(RETENTION_JOURS))
    } else {
        reglage
    }
}

/// `--avant 30j` : un âge en jours (`Nj`, 1 à 3650).
pub fn lire_age(s: &str) -> Result<u32, String> {
    let n = s
        .trim()
        .strip_suffix('j')
        .and_then(|x| x.parse::<u32>().ok())
        .filter(|n| (1..=AGE_MAX).contains(n));
    n.ok_or_else(|| format!("--avant « {} » : un âge en jours, de 1j à {AGE_MAX}j (`--avant 90j`)", super::court(s, 20)))
}

/// Les noms des appels gardés qui viennent de cette capture.
pub fn appels_de(racine: &Path, id: &str) -> Vec<String> {
    super::gardes(racine).into_iter().filter(|g| g.capture == id).map(|g| g.nom).collect()
}

/// Les captures écrites (finies) il y a plus de `jours` jours, à l'instant `maintenant` (secondes depuis l'époque).
pub fn agees(racine: &Path, maintenant: f64, jours: u32) -> Vec<Meta> {
    let limite = maintenant - f64::from(jours) * 86_400.0;
    super::metas(racine)
        .into_iter()
        .filter(|m| m.fin.unwrap_or(m.debut) > 0.0 && m.fin.unwrap_or(m.debut) < limite)
        .collect()
}

/// Ce que pèsent les captures (octets), et leur nombre.
pub fn taille(racine: &Path) -> (u64, usize) {
    let metas = super::metas(racine);
    let octets = metas
        .iter()
        .map(|m| {
            std::fs::read_dir(racine.join(&m.id))
                .map(|it| it.flatten().filter_map(|f| f.metadata().ok()).filter(|x| x.is_file()).map(|x| x.len()).sum::<u64>())
                .unwrap_or(0)
        })
        .sum();
    (octets, metas.len())
}

/// « 184 Ko », « 3,2 Mo ».
pub fn octets_lisibles(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} o"),
        n if n < 1024 * 1024 => format!("{} Ko", n.div_ceil(1024)),
        n => format!("{:.1} Mo", n as f64 / (1024.0 * 1024.0)).replace('.', ","),
    }
}

/// Ce qu'une compaction a fait (des nombres).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bilan {
    pub id: String,
    /// Les numéros des échanges gardés (ceux des appels gardés).
    pub gardes: Vec<usize>,
    /// Les échanges retirés.
    pub retires: usize,
    /// La taille du HAR avant et après (octets).
    pub avant: u64,
    pub apres: u64,
    /// Déjà compactée : rien n'a changé.
    pub deja: bool,
}

/// Une valeur JSON réduite à sa forme : les clés gardées, chaque valeur remplacée par une valeur vide de son type
/// (`""`, `0`, `false`, `null`). Un objet dont une clé a l'allure d'une donnée (un code, un identifiant) devient `{}` :
/// sa forme n'est plus exigée au verdict, et la donnée ne reste pas.
pub fn squelette(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.keys().all(|k| super::dossier::cle_montrable(k)) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), squelette(x))).collect())
        }
        Value::Object(_) => Value::Object(Default::default()),
        Value::Array(a) => Value::Array(a.iter().map(squelette).collect()),
        Value::String(_) => Value::String(String::new()),
        Value::Number(_) => Value::from(0),
        Value::Bool(_) => Value::Bool(false),
        Value::Null => Value::Null,
    }
}

/// Un échange gardé, réduit : la réponse retirée (JSON : sa forme), les en-têtes de réponse utiles au verdict
/// seulement, la page d'origine réduite à son origine. La requête reste entière.
fn reduire(mut e: Echange) -> Echange {
    e.reponse = match (&e.reponse, e.base64) {
        (Some(t), false) => serde_json::from_str::<Value>(t).ok().map(|v| squelette(&v).to_string()),
        _ => None,
    };
    e.base64 = false;
    e.entetes_rep
        .retain(|(k, _)| k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("location"));
    if !e.document.is_empty() {
        e.document = format!("{}/", super::origine(&e.document));
    }
    e
}

/// La taille d'un fichier (0 s'il manque).
fn poids(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Compacte la capture `motif` (identifiant, son début ou son nom) : voir l'en-tête du module. `le` : l'heure locale
/// de la compaction, notée dans `meta.json` (`compactee`).
pub fn compacter(racine: &Path, motif: &str, le: &str) -> Result<Bilan, String> {
    let (m, ech, har) = super::lire(racine, Some(motif))?;
    let avant = poids(&har);
    if !m.compactee.is_empty() {
        return Ok(Bilan { id: m.id, gardes: vec![], retires: 0, avant, apres: avant, deja: true });
    }
    let numeros: BTreeSet<usize> =
        super::gardes(racine).into_iter().filter(|g| g.capture == m.id).map(|g| g.numero).collect();
    let total = ech.len();
    let gardes: Vec<Echange> = ech.into_iter().filter(|e| numeros.contains(&e.numero)).map(reduire).collect();
    let mut m2 = m.clone();
    m2.echanges = gardes.len();
    m2.compactee = le.to_string();
    let dossier = racine.join(&m.id);
    super::ecrire(&dossier, &m2, &gardes)?;
    Ok(Bilan {
        id: m.id,
        gardes: gardes.iter().map(|e| e.numero).collect(),
        retires: total - gardes.len(),
        avant,
        apres: poids(&har),
        deja: false,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// La ligne et le geste, communs aux deux commandes (Linux : `cli/src/api/retention.rs` ; Windows :
// `windows/src/api_retention.rs`).

/// L'usage de ces deux sous-verbes.
pub const USAGE: &str = "effacer ID|--avant Nj [--avec-appels] | compacter ID|--avant Nj";

/// Ce que dit une ligne `effacer|compacter …`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ligne {
    pub capture: Option<String>,
    pub avant_jours: Option<u32>,
    pub avec_appels: bool,
}

/// Les mots qui suivent `effacer` ou `compacter` (options comprises, dans l'ordre de la ligne).
pub fn lire_ligne(quoi: &str, reste: &[String]) -> Result<Ligne, String> {
    let usage = if quoi == "effacer" {
        "api effacer ID [--avec-appels] | api effacer --avant Nj [--avec-appels]"
    } else {
        "api compacter ID | api compacter --avant Nj"
    };
    let mut l = Ligne::default();
    let mut i = 0;
    while i < reste.len() {
        match reste[i].as_str() {
            "--avant" => {
                let v = reste.get(i + 1).ok_or_else(|| format!("{usage} : --avant attend un âge (`--avant 90j`)"))?;
                l.avant_jours = Some(lire_age(v)?);
                i += 2;
            }
            "--avec-appels" if quoi == "effacer" => {
                l.avec_appels = true;
                i += 1;
            }
            x if x.starts_with("--") => return Err(format!("option non reconnue pour api {quoi} : {x}")),
            x => {
                if l.capture.is_some() {
                    return Err(format!("{usage} : une seule capture (ou --avant)"));
                }
                if !super::dossier::id_sur(x) {
                    return Err(format!("{usage} : « {} » n'est pas une capture (`ecran api liste`)", super::court(x, 40)));
                }
                l.capture = Some(x.to_string());
                i += 1;
            }
        }
    }
    match (&l.capture, l.avant_jours) {
        (Some(_), Some(_)) => Err(format!("{usage} : une capture OU --avant, pas les deux")),
        (None, None) => Err(format!("{usage} : nomme la capture (`ecran api liste`), ou --avant Nj")),
        _ => Ok(l),
    }
}

/// Ce que le geste a fait : une ligne par capture, et les données de `--json` (des identifiants et des nombres).
#[derive(Clone, Debug, Default)]
pub struct Rapport {
    pub lignes: Vec<String>,
    pub faits: usize,
    pub refus: usize,
    pub captures: Vec<Value>,
}

/// Les captures visées : celle nommée, ou celles écrites il y a plus de `--avant` jours.
fn cibles(racine: &Path, l: &Ligne, maintenant: f64) -> Result<Vec<String>, String> {
    match (&l.capture, l.avant_jours) {
        (Some(id), _) => Ok(vec![super::resoudre(&super::metas(racine), id)?.id.clone()]),
        (None, Some(j)) => Ok(agees(racine, maintenant, j).into_iter().map(|m| m.id).collect()),
        (None, None) => Err("aucune capture visée".into()),
    }
}

/// Compacte les captures `ids` (voir [`compacter`]).
pub fn compacter_tout(racine: &Path, ids: &[String], le: &str) -> Rapport {
    let mut r = Rapport::default();
    for id in ids {
        match compacter(racine, id, le) {
            Ok(b) if b.deja => {
                r.faits += 1;
                r.lignes.push(format!("  = {id} : déjà compactée"));
                r.captures.push(serde_json::json!({"capture": id, "fait": true, "deja": true}));
            }
            Ok(b) => {
                r.faits += 1;
                r.lignes.push(format!(
                    "  ✓ {id} : {} échange(s) gardé(s){}, {} retiré(s) — {} → {}",
                    b.gardes.len(),
                    if b.gardes.is_empty() {
                        String::new()
                    } else {
                        format!(" (n° {})", b.gardes.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", "))
                    },
                    b.retires,
                    octets_lisibles(b.avant),
                    octets_lisibles(b.apres)
                ));
                r.captures.push(serde_json::json!({"capture": id, "fait": true, "gardes": b.gardes, "retires": b.retires,
                                                   "avant": b.avant, "apres": b.apres}));
            }
            Err(m) => {
                r.refus += 1;
                r.lignes.push(format!("  ✗ {id} : {m}"));
                r.captures.push(serde_json::json!({"capture": id, "fait": false, "raison": m}));
            }
        }
    }
    r
}

/// Efface les captures `ids` (voir [`effacer`]) ; avec `avec_appels`, `oublier(NOM)` est appelé d'abord pour chaque
/// appel gardé de la capture (la commande de la plateforme : le service et ses crochets) et rend s'il l'a fait.
pub fn effacer_tout(racine: &Path, ids: &[String], avec_appels: bool, mut oublier: impl FnMut(&str) -> bool) -> Rapport {
    let mut r = Rapport::default();
    for id in ids {
        let mut oublies = vec![];
        if avec_appels {
            for nom in appels_de(racine, id) {
                if oublier(&nom) {
                    oublies.push(nom);
                }
            }
        }
        match effacer(racine, id) {
            Ok((id, octets)) => {
                r.faits += 1;
                let plus = if oublies.is_empty() { String::new() } else { format!(" ; appel(s) oublié(s) : {}", oublies.join(", ")) };
                r.lignes.push(format!("  ✓ {id} effacée ({}){plus}", octets_lisibles(octets)));
                r.captures.push(serde_json::json!({"capture": id, "fait": true, "octets": octets, "appels_oublies": oublies}));
            }
            Err(m) => {
                r.refus += 1;
                r.lignes.push(format!("  ✗ {m}"));
                r.captures.push(serde_json::json!({"capture": id, "fait": false, "raison": m, "appels_oublies": oublies}));
            }
        }
    }
    r
}

/// Le geste entier : les captures visées, puis [`compacter_tout`] ou [`effacer_tout`]. `Err` : aucune capture de ce
/// nom (rien n'est fait).
pub fn faire(
    racine: &Path,
    quoi: &str,
    l: &Ligne,
    maintenant: f64,
    le: &str,
    oublier: impl FnMut(&str) -> bool,
) -> Result<Rapport, String> {
    let ids = cibles(racine, l, maintenant)?;
    Ok(if quoi == "compacter" { compacter_tout(racine, &ids, le) } else { effacer_tout(racine, &ids, l.avec_appels, oublier) })
}

/// L'enveloppe d'un geste (le texte, le code : 0 tout fait, 1 tout refusé, 2 en partie).
pub fn enveloppe(quoi: &str, l: &Ligne, r: &Result<Rapport, String>) -> crate::Enveloppe {
    use crate::{Code, Effet, Livraison, Preuve};
    let mut e = crate::Enveloppe::pour("api");
    e.livraison = Livraison::NonEnvoye;
    let r = match r {
        Ok(r) => r,
        Err(m) => {
            e.resume = format!("api {quoi} : {m}");
            e.code_sortie = Code::Introuvable;
            e.effet = Effet::SansEffetProbable;
            e.suite = Some("`ecran api liste` pour les captures écrites".into());
            return e;
        }
    };
    if r.captures.is_empty() {
        e.resume = format!("api {quoi} : aucune capture de plus de {} jours — rien à faire", l.avant_jours.unwrap_or(0));
        e.code_sortie = Code::Succes;
        e.effet = Effet::Verifie;
        return e;
    }
    e.lu = Some(r.lignes.join("\n"));
    e.resume = match (quoi, r.faits, r.refus) {
        ("compacter", n, 0) => format!("{n} capture(s) compactée(s) : seuls les échanges des appels gardés restent, réponses retirées"),
        ("compacter", n, k) => format!("{n} capture(s) compactée(s), {k} refusée(s)"),
        (_, n, 0) => format!("{n} capture(s) effacée(s)"),
        (_, n, k) => format!("{n} capture(s) effacée(s), {k} refusée(s) (un appel gardé en dépend)"),
    };
    if r.refus == 0 {
        e.code_sortie = Code::Succes;
        e.effet = Effet::Verifie;
        e.preuves.push(Preuve::new("relu", "relu sur le disque"));
    } else {
        e.code_sortie = if r.faits == 0 { Code::Usage } else { Code::Introuvable };
        e.effet = if r.faits == 0 { Effet::Refuse } else { Effet::Partiel };
        e.suite = Some(if quoi == "effacer" {
            "`--avec-appels` oublie d'abord les appels gardés (surveillance et relevé compris) ; ou `ecran api compacter ID` ne garde que leurs échanges".into()
        } else {
            "`ecran api liste`".into()
        });
    }
    e
}

/// Les arguments du journal pour chaque capture traitée (identifiant, nombres ; jamais une valeur) et leur code.
pub fn journal(quoi: &str, r: &Rapport) -> Vec<(Vec<String>, i32)> {
    r.captures
        .iter()
        .map(|x| {
            let mut args = vec![quoi.to_string(), x["capture"].as_str().unwrap_or("").to_string()];
            if let Some(n) = x["retires"].as_u64() {
                args.push(format!("{n} échange(s) retiré(s)"));
            }
            if let Some(n) = x["appels_oublies"].as_array().map(Vec::len).filter(|n| *n > 0) {
                args.push(format!("{n} appel(s) oublié(s)"));
            }
            (args, if x["fait"] == Value::Bool(true) { 0 } else { 1 })
        })
        .collect()
}

/// Efface le dossier de la capture `motif`. Refusé (rien n'est effacé) si un appel gardé en dépend : la liste est dite.
pub fn effacer(racine: &Path, motif: &str) -> Result<(String, u64), String> {
    let metas = super::metas(racine);
    let m = super::resoudre(&metas, motif)?.clone();
    let appels = appels_de(racine, &m.id);
    if !appels.is_empty() {
        return Err(format!(
            "la capture {} sert à {} appel(s) gardé(s) : {} — rien n'est effacé (`--avec-appels` les oublie d'abord, ou \
             `ecran api compacter {}` ne garde que leurs échanges)",
            m.id,
            appels.len(),
            appels.join(", "),
            m.id
        ));
    }
    let dossier = racine.join(&m.id);
    // Jamais un chemin lu dans un fichier : le dossier est celui de la liste, sous la racine.
    if dossier.parent() != Some(racine) || !super::dossier::id_sur(&m.id) {
        return Err(format!("capture {} : identifiant illisible, rien n'est effacé", super::court(&m.id, 60)));
    }
    let octets = std::fs::read_dir(&dossier)
        .map(|it| it.flatten().filter_map(|f| f.metadata().ok()).map(|x| x.len()).sum())
        .unwrap_or(0);
    std::fs::remove_dir_all(&dossier).map_err(|e| format!("{} : {e}", dossier.display()))?;
    Ok((m.id, octets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Garde;
    use serde_json::json;

    const VALEURS: [&str; 5] = ["DUPONT", "3400935955838", "512.3", "jean.dupont@exemple.fr", "/clients?nom="];

    fn echange(numero: usize, methode: &str, url: &str, reponse: Option<&str>) -> Echange {
        Echange {
            numero,
            genre: "fetch".into(),
            methode: methode.into(),
            url: url.into(),
            document: "https://www.exemple.fr/clients?nom=DUPONT".into(),
            statut: Some(200),
            mime: "application/json".into(),
            reponse: reponse.map(String::from),
            entetes: vec![("Authorization".into(), "Bearer abc".into())],
            entetes_rep: vec![
                ("Content-Type".into(), "application/json".into()),
                ("X-Dossier".into(), "DUPONT".into()),
                ("Location".into(), "/suite".into()),
            ],
            ..Default::default()
        }
    }

    fn dossier(nom: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ecran-retention-{nom}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn reglages_et_ages() {
        assert_eq!(jours_de_retention(None), Some(90));
        assert_eq!(jours_de_retention(Some(" ")), Some(90));
        assert_eq!(jours_de_retention(Some("0")), None);
        assert_eq!(jours_de_retention(Some("30")), Some(30));
        assert_eq!(jours_de_retention(Some("trente")), Some(90), "illisible : le défaut, jamais « jamais »");
        // Relecture finale du 04/12 (C35) : la variable posée sur SA ligne par un agent ne raccourcit jamais la rétention
        // (`ECRAN_API_RETENTION_JOURS=1 ecran api liste` compactait tout ce qui avait plus d'un jour).
        for (variable, agent, attendu) in [
            (Some("1"), true, Some(90)),
            (Some("89"), true, Some(90)),
            (Some("365"), true, Some(365)),
            (Some("0"), true, None),
            (None, true, Some(90)),
            (Some("trente"), true, Some(90)),
            (Some("1"), false, Some(1)),
            (Some("30"), false, Some(30)),
            (Some("0"), false, None),
            (None, false, Some(90)),
        ] {
            assert_eq!(jours_appliques(variable, agent), attendu, "{variable:?}, agent : {agent}");
        }
        assert_eq!(lire_age("30j"), Ok(30));
        for faux in ["30", "0j", "j", "-3j", "4000j", "3m"] {
            assert!(lire_age(faux).is_err(), "{faux}");
        }
        assert_eq!(octets_lisibles(900), "900 o");
        assert_eq!(octets_lisibles(184 * 1024), "184 Ko");
        assert_eq!(octets_lisibles(3_400_000), "3,2 Mo");
    }

    #[test]
    fn la_forme_sans_les_valeurs() {
        let v = json!({"paiements": [{"date": "2026-11-05", "montant": 512.3, "ok": true, "note": null}],
                       "par_cip": {"3400935955838": {"stock": 2}}, "total": 1});
        let s = squelette(&v);
        assert_eq!(s, json!({"paiements": [{"date": "", "montant": 0, "ok": false, "note": null}], "par_cip": {}, "total": 0}));
    }

    /// Une capture de trois échanges, dont un gardé : après compaction, seul celui-là reste, sans aucune valeur de
    /// réponse ; il se relit (le rejeu en a besoin), le verdict « forme changée » se juge encore ; une seconde
    /// compaction ne change rien ; effacer est refusé tant que l'appel gardé existe.
    #[test]
    fn compacter_puis_effacer() {
        let r = dossier("c");
        let m = Meta { id: "20261204-090000-boutique".into(), nom: "boutique".into(), debut: 1.0, fin: Some(2.0), ..Default::default() };
        let corps = r#"{"paiements": [{"date": "2026-11-05", "montant": 512.3, "nom": "DUPONT"}], "courriel": "jean.dupont@exemple.fr"}"#;
        let ech = vec![
            echange(1, "GET", "https://www.exemple.fr/api/profil", Some(r#"{"nom": "DUPONT"}"#)),
            echange(2, "GET", "https://www.exemple.fr/api/paiements?du=2026-11-01", Some(corps)),
            echange(3, "GET", "https://www.exemple.fr/doc.pdf", Some("JVBERi0x")),
        ];
        crate::api::ecrire(&r.join(&m.id), &m, &ech).expect("capture");
        let g = Garde {
            nom: "paiements".into(),
            capture: m.id.clone(),
            numero: 2,
            methode: "GET".into(),
            modele: "https://www.exemple.fr/api/paiements?du=…".into(),
            origine: "https://www.exemple.fr".into(),
            ..Default::default()
        };
        std::fs::create_dir_all(r.join(crate::api::APPELS)).unwrap();
        std::fs::write(r.join("appels/paiements.json"), serde_json::to_vec(&g).unwrap()).unwrap();
        assert_eq!(appels_de(&r, &m.id), vec!["paiements".to_string()]);
        let e = effacer(&r, "boutique").expect_err("un appel gardé en dépend");
        assert!(e.contains("1 appel(s) gardé(s) : paiements") && e.contains("--avec-appels"), "{e}");

        let b = compacter(&r, "boutique", "2026-12-04T09:00:00").expect("compacter");
        assert_eq!((b.gardes.clone(), b.retires, b.deja), (vec![2], 2, false), "{b:?}");
        assert!(b.apres < b.avant, "{b:?}");
        let texte = std::fs::read_to_string(r.join(&m.id).join("capture.har")).unwrap()
            + &std::fs::read_to_string(r.join(&m.id).join("meta.json")).unwrap();
        for x in VALEURS {
            assert!(!texte.contains(x), "{x} resté : {texte}");
        }
        let (m2, ech2, _) = crate::api::lire(&r, Some(&m.id)).expect("relue");
        assert_eq!((m2.echanges, m2.compactee.as_str(), ech2.len(), ech2[0].numero), (1, "2026-12-04T09:00:00", 1, 2));
        let x = &ech2[0];
        assert_eq!(x.url, "https://www.exemple.fr/api/paiements?du=2026-11-01", "la requête reste entière");
        assert_eq!(x.entetes, vec![("Authorization".to_string(), "Bearer abc".to_string())]);
        assert_eq!(x.document, "https://www.exemple.fr/");
        assert_eq!(x.entetes_rep.len(), 2, "{:?}", x.entetes_rep);
        let forme: Value = serde_json::from_str(x.reponse.as_deref().unwrap()).unwrap();
        assert_eq!(forme, json!({"paiements": [{"date": "", "montant": 0, "nom": ""}], "courriel": ""}));
        // Le verdict se juge encore sur la forme : une réponse sans `paiements` a changé de forme.
        use crate::api::verdict::{juger, Etat};
        let h = crate::api::politesse::Horloge { epoch: 1_800_000_000.0, local: "2027-01-15T10:00:00".into() };
        let recu = |corps: &str| crate::api::Resultat {
            statut: 200,
            texte: "OK".into(),
            type_: "application/json".into(),
            corps: corps.into(),
            ..Default::default()
        };
        assert_eq!(juger(x, &recu(r#"{"paiements": [{"date": "x", "montant": 1, "nom": "y"}], "courriel": "z"}"#), &h).etat, Etat::Conforme);
        assert_eq!(juger(x, &recu(r#"{"autre": 1}"#), &h).etat, Etat::FormeChangee);

        let b = compacter(&r, &m.id, "2026-12-05T09:00:00").expect("seconde");
        assert!(b.deja, "{b:?}");
        std::fs::remove_file(r.join("appels/paiements.json")).unwrap();
        let (id, octets) = effacer(&r, "boutique").expect("plus d'appel gardé");
        assert!(id == m.id && octets > 0 && !r.join(&m.id).exists());
        assert!(effacer(&r, "boutique").is_err(), "déjà effacée");
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn les_captures_agees_et_leur_poids() {
        let r = dossier("a");
        for (id, fin) in [("20260801-090000-vieille", 1_000.0), ("20261204-090000-recente", 9_000_000.0)] {
            let m = Meta { id: id.into(), debut: fin - 10.0, fin: Some(fin), ..Default::default() };
            crate::api::ecrire(&r.join(id), &m, &[]).expect("capture");
        }
        let maintenant = 9_000_000.0 + 3600.0;
        let ids: Vec<String> = agees(&r, maintenant, 90).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["20260801-090000-vieille".to_string()]);
        let (octets, n) = taille(&r);
        assert!(octets > 0 && n == 2, "{octets} {n}");
        let _ = std::fs::remove_dir_all(&r);
    }
}
