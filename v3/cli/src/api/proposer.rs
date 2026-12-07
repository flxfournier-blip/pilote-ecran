//! `ecran api proposer` côté commande Linux (lot L8, 04/12/2026) : une ÉCRITURE préparée par un agent (ajouter au
//! panier d'un grossiste, demander une attestation) ne part qu'après le feu vert de l'utilisateur, donné AU POSTE.
//!
//! - `proposer NOM [--param K=V]…` : pour un appel gardé qui n'est PAS une lecture sûre (sinon code 1 : « c'est une
//!   lecture : `ecran api relancer NOM` »). Rien n'est envoyé au site. La commande dépose une demande dans la file
//!   d'approbation existante (`approbation demander`, chemin `ECRAN_APPROBATION`, défaut `~/.local/bin/approbation`),
//!   puis écrit le BON qui porte les valeurs, `R/bons/BON.json` (0600, création exclusive ; BON = `b` + 8 chiffres
//!   hexadécimaux tirés au hasard). Titre, détail et commande de la demande ne portent AUCUNE valeur, ni le nom de
//!   l'appel (un agent l'a choisi) : la file pousse titre et détail vers ntfy.sh (en ligne) et lance la commande par
//!   un shell. Plafonds : 5 bons en attente par agent, 10 dépôts par heure sur le poste.
//! - `bons` : bon, appel, agent, NOMS des paramètres, état, péremption ; `bon voir BON` : le détail, valeurs comprises,
//!   sur le poste.
//! - `executer BON` : ce que la file lance sur « oui ». Refusé, code 1, RIEN NE PART : lancé par un agent (son
//!   environnement, ou un client d'agent n'importe où dans la chaîne de ses ancêtres jusqu'à l'init — un `approbation
//!   oui N` tapé par un agent compris) ; pas AU POSTE (l'entrée standard n'est pas un terminal : le bouton Approuver du
//!   téléphone, qui approuverait à l'aveugle — décision du 03/12/2026 ; le bon reste en attente) ; bon absent, périmé
//!   (12 h) ou déjà pris ; appel gardé changé (capture, numéro, méthode, adresse, paramètres gardés) ou disparu.
//!   Sinon le bon passe ATOMIQUEMENT d'« attente » à « envoi » (un renommage), la relance part (`relancer NOM --param …
//!   --ecrire --rendre` par `appel_interne` : réservation « approbation », STOP, politesse, verdict, journal), et le
//!   bon devient `BON.fait.json` (0600) : `fait` (verdict, statut, réponse : 64 Ko au plus), `session_perdue` (le site
//!   n'a pas pris l'écriture), `non_parti` (refus avant l'envoi : propose à nouveau) ou `peut_etre_parti` (JAMAIS
//!   rejoué). Sa sortie standard et sa sortie d'erreur ne portent aucune valeur ni le nom de l'appel : la file en
//!   pousse la dernière ligne vers ntfy après un « oui » du téléphone.
//!
//! C'est une garde contre l'élan d'un agent, pas une serrure contre un agent hostile du même compte (il peut écrire un
//! fichier, ouvrir un terminal) : la documentation le dit tel quel. Jamais programmé, jamais en série (ni `--pour`, ni
//! `--toutes-pages`), aucun outil MCP d'écriture, aucun paramètre secret ni échange caviardé (`preparer_appel`).

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use ecran_commun::api::politesse::Horloge;
use ecran_commun::api::{self as commun, plage, Garde, Perdu};
use ecran_commun::{Code, Effet, Enveloppe, Livraison, Preuve};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::identite;
use crate::navigateur::Demande;
use crate::pilote::{self, Etat};

/// L'usage des sous-verbes (ajouté au message d'usage d'`ecran api`).
pub const USAGE: &str = "proposer NOM [--param NOM=VALEUR]… | bons | bon voir BON | executer BON";
/// Les sous-verbes de ce lot.
const SOUS_VERBES: &[&str] = &["proposer", "bons", "bon", "executer"];
/// Le dossier des bons, dans le dossier des captures.
const DOSSIER: &str = "bons";
/// Un bon non exécuté se périme (comme une demande de la file d'approbation).
const PEREMPTION_S: f64 = 12.0 * 3600.0;
/// Bons en attente par agent, au plus.
const EN_ATTENTE_MAX: usize = 5;
/// Dépôts par heure sur le poste, au plus.
const DEPOTS_PAR_HEURE: usize = 10;
/// La réponse du site gardée dans le bon fait, au plus (octets).
const REPONSE_MAX: usize = 64 * 1024;
/// L'agent de l'exécution (réservation, journal, historique).
const AGENT_D_EXECUTION: &str = "approbation";
/// Le délai de la relance d'un bon : un site lent, un onglet à ouvrir ; une écriture coupée par le délai serait
/// « peut-être partie ».
const DELAI_S: f64 = 60.0;
/// La variable du chemin de l'outil d'approbation.
const VARIABLE_OUTIL: &str = "ECRAN_APPROBATION";

// Les états d'un bon (le suffixe du fichier fait foi : `BON.json` en attente, `.envoi.json`, `.fait.json`).
const ATTENTE: &str = "attente";
const ENVOI: &str = "envoi";
const FAIT: &str = "fait";
const SESSION_PERDUE: &str = "session_perdue";
const NON_PARTI: &str = "non_parti";
const PEUT_ETRE_PARTI: &str = "peut_etre_parti";

// ---------------------------------------------------------------------------------------------------------------
// La ligne.

/// `api proposer|bons|bon|executer …` : `None` si ce n'est pas l'un d'eux.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    SOUS_VERBES.contains(&quoi).then(|| lire(quoi, reste, d))
}

/// Une option commune d'`ecran api` donnée sur la ligne, qu'aucun de ces sous-verbes ne prend.
fn autre(d: &Demande) -> Option<&'static str> {
    [
        ("--brut", d.brut),
        ("--valeurs", d.valeurs),
        ("--remplacer", d.remplacer),
        ("--navigateur", d.navigateur.is_some()),
        ("--delai", d.delai_s.is_some()),
        ("--site", !d.sites.is_empty()),
        ("--champ", !d.champs.is_empty()),
        ("--csv", d.csv.is_some()),
        ("--vers", d.vers.is_some()),
        ("--max-pages", d.max_pages.is_some()),
        ("--pause", d.pause_s.is_some()),
        ("--liste", d.liste.is_some()),
        ("--comparer", d.comparer),
        ("--rendre", d.rendre),
        ("--reprendre", d.reprendre),
    ]
    .into_iter()
    .find_map(|(o, donnee)| donnee.then_some(o))
}

/// Un nom de paramètre qu'un bon accepte : lettres, chiffres, `_`, `.` et `-` (40 au plus).
fn nom_de_parametre_valide(k: &str) -> bool {
    !k.is_empty() && k.len() <= 40 && k.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

fn lire(quoi: &str, reste: &[String], d: &mut Demande) -> Result<(), String> {
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    if d.pour.is_some() || d.toutes_pages {
        return Err(format!("api {quoi} : une écriture à la fois, jamais en série (ni --pour, ni --toutes-pages)"));
    }
    if d.ecrire {
        return Err(format!(
            "api {quoi} : pas de --ecrire — c'est le feu vert de l'utilisateur, au poste, qui fait partir l'écriture (`ecran api executer BON`)"
        ));
    }
    if let Some(o) = autre(d) {
        return Err(format!("api {quoi} : {o} ne va pas avec ce sous-verbe"));
    }
    if quoi != "proposer" && !d.parametres.is_empty() {
        return Err(format!("api {quoi} : --param va avec `api proposer`"));
    }
    let bon = |b: &String| {
        if id_valide(b) {
            Ok(Some(b.clone()))
        } else {
            Err(format!("api {quoi} : « {} » n'est pas un bon (b suivi de 8 chiffres hexadécimaux : `ecran api bons`)", commun::court(b, 20)))
        }
    };
    match (quoi, reste) {
        ("proposer", [n]) => {
            if !commun::nom_valide(n) {
                return Err(format!("api proposer NOM : {}", commun::NOM_ILLISIBLE));
            }
            for (k, _) in commun::lire_parametres(&d.parametres)? {
                if !nom_de_parametre_valide(&k) {
                    return Err(format!(
                        "api proposer : le paramètre « {} » n'a pas un nom de bon (lettres, chiffres, _ . et -)",
                        commun::court(&k, 40)
                    ));
                }
            }
            d.nom = Some(n.clone());
        }
        ("proposer", _) => return Err(format!("api {USAGE} : un seul appel gardé à proposer (`ecran api liste`)")),
        ("bons", []) => {}
        ("bons", _) => return Err("api bons : aucun argument (`ecran api bon voir BON` pour un bon)".into()),
        ("bon", [v, b]) if v == "voir" => d.bon = bon(b)?,
        ("bon", _) => return Err("api bon voir BON (`ecran api bons` pour la liste)".into()),
        ("executer", [b]) => {
            if d.json {
                return Err("api executer BON : sans --json (sa sortie est la dernière ligne que la file d'approbation relit)".into());
            }
            d.bon = bon(b)?;
        }
        _ => return Err("api executer BON : un seul bon".into()),
    }
    Ok(())
}

/// Les sous-verbes de ce lot, entièrement ici (rien n'est envoyé au service sauf la relance d'`executer`).
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || !SOUS_VERBES.contains(&d.quoi.as_deref()?) {
        return None;
    }
    let (e, donnees) = match d.quoi.as_deref() {
        Some("proposer") => proposer(d),
        Some("bons") => bons(),
        Some("bon") => voir(d.bon.as_deref().unwrap_or("")),
        _ => executer(d.bon.as_deref().unwrap_or("")),
    };
    Some(imprimer(&e, donnees, d.json))
}

/// Le texte de l'enveloppe ; `--json` : l'enveloppe et ses données.
fn imprimer(e: &Enveloppe, donnees: Option<Value>, json: bool) -> i32 {
    if !json {
        return crate::agir::rendre(e, false);
    }
    let mut v = serde_json::to_value(e).unwrap_or_else(|_| json!({"ok": false, "code_sortie": 1}));
    if let (Some(o), Some(d)) = (v.as_object_mut(), donnees) {
        o.insert("donnees".into(), d);
    }
    println!("{v}");
    i32::from(e.code_sortie.valeur())
}

/// Une enveloppe de refus (rien n'est parti) : code, résumé, suite.
fn refus(code: Code, resume: impl Into<String>, suite: Option<&str>) -> (Enveloppe, Option<Value>) {
    let mut e = Enveloppe::usage("api", resume);
    e.code_sortie = code;
    e.effet = if code == Code::Usage { Effet::Refuse } else { Effet::SansEffetProbable };
    e.suite = suite.map(String::from);
    (e, None)
}

/// Une enveloppe réussie sur le poste (rien n'est envoyé au site).
fn fait(resume: impl Into<String>, preuves: Vec<Preuve>) -> Enveloppe {
    let mut e = Enveloppe::pour("api");
    e.resume = resume.into();
    e.code_sortie = Code::Succes;
    e.effet = Effet::Verifie;
    e.livraison = Livraison::NonEnvoye;
    e.preuves = preuves;
    e
}

// ---------------------------------------------------------------------------------------------------------------
// Le bon.

/// Un bon d'écriture : ce que l'utilisateur approuve, valeurs comprises (sur le poste seulement, 0600).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
struct Bon {
    bon: String,
    /// Le nom de l'appel gardé.
    appel: String,
    capture: String,
    numero: usize,
    methode: String,
    modele: String,
    origine: String,
    /// Les paramètres gardés de l'appel, tels qu'à la proposition : s'ils changent, le bon ne part pas.
    #[serde(default)]
    gardes: Vec<(String, String)>,
    /// Ce qui partira : les paramètres gardés, puis ceux donnés (qui priment), dates vivantes résolues.
    #[serde(default)]
    params: Vec<(String, String)>,
    /// L'adresse qui partira, paramètres appliqués (relecture finale du 04/12, C18 : `bon voir` ne montrait que
    /// l'adresse modèle). Sur le poste seulement, comme les valeurs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adresse: Option<String>,
    /// L'agent qui a proposé.
    par: String,
    /// L'heure locale du dépôt, et le même instant en secondes depuis 1970.
    cree: String,
    cree_s: f64,
    expire: String,
    expire_s: f64,
    /// Le numéro de la demande dans la file d'approbation.
    #[serde(default)]
    approbation: Option<u64>,
    etat: String,
    // Après la prise : l'heure, puis la fin et ce qu'a dit la relance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pris: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fini: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    statut: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suite: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reponse: Option<Value>,
    /// La réponse du site retirée par la rétention (son heure locale) : le bon reste, son verdict et son statut aussi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reponse_retiree: Option<String>,
}

/// Où est le bon : son fichier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lieu {
    Attente,
    Envoi,
    Fait,
}

impl Lieu {
    fn suffixe(self) -> &'static str {
        match self {
            Lieu::Attente => ".json",
            Lieu::Envoi => ".envoi.json",
            Lieu::Fait => ".fait.json",
        }
    }
}

/// `b` et 8 chiffres hexadécimaux (minuscules) : jamais un chemin.
fn id_valide(s: &str) -> bool {
    s.len() == 9 && s.starts_with('b') && s[1..].chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// Un identifiant tiré au hasard (`/dev/urandom`).
fn nouvel_id() -> String {
    let mut o = [0u8; 4];
    let lu = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut o));
    if lu.is_err() {
        // Sans /dev/urandom : l'instant et le processus (une collision est refusée à la création exclusive).
        let n = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        o = (n ^ std::process::id().rotate_left(16)).to_le_bytes();
    }
    format!("b{:08x}", u32::from_le_bytes(o))
}

fn dossier(racine: &Path) -> PathBuf {
    racine.join(DOSSIER)
}

fn chemin(racine: &Path, id: &str, lieu: Lieu) -> PathBuf {
    dossier(racine).join(format!("{id}{}", lieu.suffixe()))
}

/// Le dossier des bons, privé (0700).
fn dossier_prive(d: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d).map_err(|e| format!("{} : {e}", d.display()))?;
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{} : {e}", d.display()))
}

/// Écrit un fichier qui ne doit pas exister (création exclusive, 0600), d'un coup ; effacé s'il n'a pas pu être écrit.
fn ecrire_exclusif(chemin: &Path, contenu: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(chemin)
        .map_err(|e| format!("{} : {e}", chemin.display()))?;
    if let Err(e) = f.write_all(contenu).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(chemin);
        return Err(format!("{} : {e}", chemin.display()));
    }
    Ok(())
}

/// Remplace d'un coup un fichier À SOI (le bon pris, en envoi) : un `.tmp` exclusif puis un renommage ; le `.tmp`
/// est effacé après une erreur.
fn remplacer(chemin: &Path, contenu: &[u8]) -> Result<(), String> {
    let tmp = chemin.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    ecrire_exclusif(&tmp, contenu)?;
    std::fs::rename(&tmp, chemin).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{} : {e}", chemin.display())
    })
}

fn lire_fichier(p: &Path) -> Option<Bon> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Un bon et son lieu (fait, puis envoi, puis attente : le plus avancé fait foi). Un fichier qui se dit un autre bon
/// est ignoré.
fn lire_bon(racine: &Path, id: &str) -> Option<(Bon, Lieu)> {
    if !id_valide(id) {
        return None;
    }
    [Lieu::Fait, Lieu::Envoi, Lieu::Attente]
        .into_iter()
        .find_map(|l| lire_fichier(&chemin(racine, id, l)).filter(|b| b.bon == id).map(|b| (b, l)))
}

/// Tous les bons, du plus récent au plus ancien.
fn tous(racine: &Path) -> Vec<(Bon, Lieu)> {
    let mut ids: Vec<String> = std::fs::read_dir(dossier(racine))
        .map(|it| {
            it.flatten()
                .filter_map(|e| {
                    let f = e.file_name().to_string_lossy().to_string();
                    let id = f.split('.').next()?.to_string();
                    (id_valide(&id) && f.ends_with(".json")).then_some(id)
                })
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    let mut v: Vec<(Bon, Lieu)> = ids.iter().filter_map(|id| lire_bon(racine, id)).collect();
    v.sort_by(|a, b| b.0.cree_s.total_cmp(&a.0.cree_s));
    v
}

/// Écrit un bon NEUF (création exclusive) : jamais deux fois le même.
fn creer(racine: &Path, b: &Bon) -> Result<PathBuf, String> {
    dossier_prive(racine)?;
    dossier_prive(&dossier(racine))?;
    let p = chemin(racine, &b.bon, Lieu::Attente);
    let texte = serde_json::to_vec_pretty(b).map_err(|e| e.to_string())?;
    ecrire_exclusif(&p, &texte)?;
    Ok(p)
}

/// Prend le bon : `BON.json` → `BON.envoi.json`, un renommage (atomique) ; un second preneur ne trouve plus rien.
fn prendre(racine: &Path, id: &str) -> Result<(), String> {
    let (envoi, fait) = (chemin(racine, id, Lieu::Envoi), chemin(racine, id, Lieu::Fait));
    if envoi.exists() || fait.exists() {
        return Err("déjà pris".into());
    }
    std::fs::rename(chemin(racine, id, Lieu::Attente), &envoi).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "déjà pris".to_string(),
        _ => format!("impossible à prendre ({e})"),
    })
}

/// Le bon fini : `BON.fait.json` (création exclusive, 0600), puis l'envoi effacé.
fn finir(racine: &Path, b: &Bon) -> Result<(), String> {
    let texte = serde_json::to_vec_pretty(b).map_err(|e| e.to_string())?;
    ecrire_exclusif(&chemin(racine, &b.bon, Lieu::Fait), &texte)?;
    let _ = std::fs::remove_file(chemin(racine, &b.bon, Lieu::Envoi));
    Ok(())
}

/// La rétention des bons exécutés (finition du 04/12, critique point 9 : `BON.fait.json` gardait jusqu'à 64 Ko de
/// réponse du site, valeurs comprises, sans fin) : ceux déposés il y a plus de `jours` jours perdent la réponse du
/// site ; le bon reste (qui, quoi, quand, verdict, statut). Rend le nombre de bons allégés.
pub(super) fn compacter_bons(racine: &Path, maintenant: f64, jours: u32, le: &str) -> usize {
    let limite = maintenant - f64::from(jours) * 86_400.0;
    let mut n = 0;
    for (mut b, lieu) in tous(racine) {
        if lieu != Lieu::Fait || b.reponse.is_none() || b.cree_s > limite {
            continue;
        }
        b.reponse = None;
        b.reponse_retiree = Some(le.to_string());
        if let Ok(t) = serde_json::to_vec_pretty(&b) {
            n += usize::from(remplacer(&chemin(racine, &b.bon, Lieu::Fait), &t).is_ok());
        }
    }
    n
}

fn perime(b: &Bon, maintenant: f64) -> bool {
    maintenant >= b.expire_s
}

/// Les plafonds d'un dépôt : 5 bons en attente (non périmés) par agent, 10 dépôts par heure sur le poste.
fn plafonds(bons: &[(Bon, Lieu)], agent: &str, maintenant: f64) -> Result<(), String> {
    let attente = bons.iter().filter(|(b, l)| *l == Lieu::Attente && b.par == agent && !perime(b, maintenant)).count();
    if attente >= EN_ATTENTE_MAX {
        return Err(format!(
            "« {agent} » a déjà {attente} bons en attente ({EN_ATTENTE_MAX} au plus) : rien n'est proposé — l'utilisateur les traite d'abord (`ecran api bons`)"
        ));
    }
    let heure = bons.iter().filter(|(b, _)| (maintenant - b.cree_s).abs() < 3600.0).count();
    if heure >= DEPOTS_PAR_HEURE {
        return Err(format!(
            "{heure} bons déposés dans l'heure ({DEPOTS_PAR_HEURE} au plus) : rien n'est proposé — une écriture se décide, elle ne s'enchaîne pas"
        ));
    }
    Ok(())
}

/// L'état d'un bon, en mots ; en attente : périmé ou non.
fn etat_texte(b: &Bon, lieu: Lieu, h: &Horloge) -> String {
    match lieu {
        Lieu::Attente if perime(b, h.epoch) => format!("PÉRIMÉ depuis {} (jamais exécuté)", h.quand(b.expire_s)),
        Lieu::Attente => format!("en attente du feu vert de l'utilisateur, au poste — périme à {}", h.quand(b.expire_s)),
        Lieu::Envoi => "en cours d'envoi (ou interrompu : peut-être parti, jamais rejoué)".into(),
        Lieu::Fait => match b.etat.as_str() {
            FAIT => format!(
                "fait — réponse {}{}",
                b.statut.map(|s| s.to_string()).unwrap_or_else(|| "?".into()),
                b.verdict.as_deref().map(|v| format!(", {v}")).unwrap_or_default()
            ),
            SESSION_PERDUE => "session perdue : le site n'a pas pris l'écriture".into(),
            NON_PARTI => "non parti : refusé avant l'envoi".into(),
            PEUT_ETRE_PARTI => "PEUT-ÊTRE PARTI (réponse perdue) : jamais rejoué".into(),
            autre => autre.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ce qui part vers la file d'approbation : AUCUNE valeur.

/// Un nom de paramètre montrable dans une notification : chaque morceau (séparé par `.`) est un petit indice (`0`,
/// `chemin.3`) ou un nom de champ (une lettre ou `_` en tête, 30 au plus, jamais 5 chiffres de suite) ; un nom qui a
/// l'allure d'une donnée (`par_cip.3400935955838`) ne sort pas.
fn nom_montrable(n: &str) -> bool {
    !n.is_empty()
        && n.split('.').all(|m| {
            let indice = !m.is_empty() && m.len() <= 3 && m.chars().all(|c| c.is_ascii_digit());
            let champ = m.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && m.len() <= 30
                && m.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
                && !m.as_bytes().windows(5).any(|w| w.iter().all(u8::is_ascii_digit));
            indice || champ
        })
}

/// Les noms des paramètres pour la notification (« ‹paramètre› » pour un nom à l'allure d'une donnée).
fn noms_pour_la_file(params: &[(String, String)]) -> String {
    if params.is_empty() {
        return "aucun".into();
    }
    let v: Vec<&str> = params.iter().map(|(k, _)| if nom_montrable(k) { k.as_str() } else { "‹paramètre›" }).collect();
    v.join(", ")
}

/// La méthode, si c'en est une (`POST`, `DELETE`…).
fn methode_montrable(m: &str) -> &str {
    if !m.is_empty() && m.len() <= 10 && m.chars().all(|c| c.is_ascii_uppercase()) {
        m
    } else {
        "écriture"
    }
}

/// Le titre de la demande : la méthode et le bon, ni le nom de l'appel (un agent l'a choisi), ni une valeur.
fn titre(b: &Bon) -> String {
    format!("ecran api : 1 écriture ({}, bon {})", methode_montrable(&b.methode), b.bon)
}

/// Le détail de la demande : les NOMS des paramètres et où lire les valeurs.
fn detail(b: &Bon) -> String {
    format!(
        "paramètres : {} — valeurs sur le poste seulement : `ecran api bon voir {}` ; à approuver AU POSTE (le bouton Approuver du téléphone ne l'exécute pas)",
        noms_pour_la_file(&b.params),
        b.bon
    )
}

/// Une valeur pour un shell : entre apostrophes.
fn citer(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// La commande que la file lance sur « oui » : le bon, rien d'autre (la file l'exécute par un shell).
fn commande(exe: &str, id: &str) -> String {
    format!("PILOTE_AGENT={AGENT_D_EXECUTION} {} api executer {id}", citer(exe))
}

/// L'outil d'approbation : `ECRAN_APPROBATION`, sinon `~/.local/bin/approbation` — sur le poste réel seulement : dans
/// un essai, la variable est obligatoire (une doublure), jamais la vraie file (elle notifie le téléphone de l'utilisateur).
fn outil_selon(variable: Option<String>, reel: bool, home: &str) -> Result<PathBuf, String> {
    match variable.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(v) => Ok(PathBuf::from(v)),
        None if reel => Ok(PathBuf::from(home).join(".local/bin/approbation")),
        None => Err(format!(
            "essai (PILOTE_ETAT détourné) : {VARIABLE_OUTIL} doit viser une doublure — jamais la vraie file d'approbation, qui notifie le téléphone de l'utilisateur ; rien n'est proposé"
        )),
    }
}

/// Le numéro de la demande, lu dans « demande n° 7 déposée ».
fn numero_de_demande(sortie: &str) -> Option<u64> {
    sortie.split("n°").nth(1)?.split_whitespace().next()?.parse().ok()
}

/// Dépose la demande : `approbation demander TITRE --detail … --commande … --risque haut`. Rend son numéro (s'il a
/// pu être lu) et si la notification est partie.
fn deposer(outil: &Path, titre: &str, detail: &str, commande: &str) -> Result<(Option<u64>, bool), String> {
    let mut c = Command::new(outil);
    c.args(["demander", titre, "--detail", detail, "--commande", commande, "--risque", "haut"]);
    let o = pilote::executer_borne(&mut c, Duration::from_secs(40))
        .map_err(|m| format!("file d'approbation ({}) : {m}", outil.display()))?;
    if !o.status.success() {
        return Err(format!(
            "la file d'approbation ({}) a refusé la demande (code {})",
            outil.display(),
            o.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into())
        ));
    }
    let s = String::from_utf8_lossy(&o.stdout);
    Ok((numero_de_demande(&s), !s.contains("notification non partie")))
}

// ---------------------------------------------------------------------------------------------------------------
// proposer

/// L'heure réelle du poste (le dépôt, la péremption).
fn horloge() -> Horloge {
    Horloge { epoch: pilote::secondes(SystemTime::now()), local: pilote::horodatage_local() }
}

/// Ce qui partira, jugé avant tout dépôt : paramètres gardés puis donnés, dates vivantes résolues (au jour du dépôt :
/// l'utilisateur approuve ce qu'il lit), puis l'appel préparé comme au rejeu (nom inconnu, paramètre secret, échange
/// caviardé : refusés) ; une LECTURE sûre n'a rien à approuver. `Err` : (code, message, suite), sans valeur.
fn juger(g: &Garde, x: &commun::Echange, donnes: &[String], h: &plage::Horloge) -> Result<Vec<(String, String)>, (Code, String, String)> {
    let usage = |m: String| (Code::Usage, format!("{m} — rien n'est proposé"), String::new());
    let fusion = commun::fusionner(&g.parametres, donnes).map_err(usage)?;
    let resolus = plage::resoudre(&fusion, x, h).map_err(usage)?;
    commun::preparer_appel(x, &resolus).map_err(|m| match m.contains("rien n'est parti") {
        true => (Code::Usage, m.replace("rien n'est parti", "rien n'est proposé"), String::new()),
        false => usage(m),
    })?;
    let paires = commun::lire_parametres(&resolus).map_err(usage)?;
    if let Some((k, _)) = paires.iter().find(|(k, _)| !nom_de_parametre_valide(k)) {
        return Err(usage(format!("le paramètre « {} » n'a pas un nom de bon (lettres, chiffres, _ . et -)", commun::court(k, 40))));
    }
    if ecran_commun::mcp::lecture_avec(x, &[], &paires).is_ok() {
        return Err((
            Code::Usage,
            format!("« {} » est une lecture ({} {}) : rien à approuver, rien n'est proposé", g.nom, g.methode, g.modele),
            format!("c'est une lecture : `ecran api relancer {}`", g.nom),
        ));
    }
    Ok(paires)
}

fn proposer(d: &Demande) -> (Enveloppe, Option<Value>) {
    let etat = Etat::depuis_env();
    let agent = identite::agent_courant();
    let racine = crate::api::racine();
    let nom = d.nom.as_deref().unwrap_or("");
    let home = std::env::var("HOME").unwrap_or_default();
    let outil = match outil_selon(std::env::var(VARIABLE_OUTIL).ok(), etat.est_reel(), &home) {
        Ok(o) => o,
        Err(m) => return refus(Code::Usage, m, None),
    };
    let g = match commun::lire_garde(&racine, nom) {
        Ok(g) => g,
        Err(m) => return refus(Code::Usage, format!("{m} : rien n'est proposé"), Some("`ecran api liste` pour les appels gardés")),
    };
    let x = match commun::echange_garde(&racine, &g) {
        Ok((_, x)) => x,
        Err(p) => {
            let r = match p {
                Perdu::Efface => format!("la capture de « {nom} » a été effacée"),
                Perdu::Change(r) => r,
            };
            return refus(
                Code::Introuvable,
                format!("{r} : rien n'est proposé"),
                Some(&format!("refais une capture, puis `ecran api garder {nom} N --remplacer`")),
            );
        }
    };
    let h = horloge();
    let dates = plage::Horloge::du_poste(&h.local, etat.est_reel());
    let params = match juger(&g, &x, &d.parametres, &dates) {
        Ok(p) => p,
        Err((code, m, suite)) => return refus(code, m, (!suite.is_empty()).then_some(suite.as_str())),
    };
    let existants = tous(&racine);
    if let Err(m) = plafonds(&existants, &agent, h.epoch) {
        return refus(Code::Usage, m, Some("`ecran api bons` pour l'état des bons"));
    }
    // Un identifiant libre (une collision est encore refusée par la création exclusive).
    let Some(id) = (0..8).map(|_| nouvel_id()).find(|i| lire_bon(&racine, i).is_none() && !chemin(&racine, i, Lieu::Attente).exists())
    else {
        return refus(Code::Introuvable, "aucun identifiant de bon libre : rien n'est proposé", None);
    };
    let mut b = Bon {
        bon: id.clone(),
        appel: g.nom.clone(),
        capture: g.capture.clone(),
        numero: g.numero,
        methode: g.methode.clone(),
        modele: g.modele.clone(),
        origine: g.origine.clone(),
        gardes: g.parametres.clone(),
        adresse: commun::appliquer(&x, &params).ok().map(|(url, _)| url),
        params,
        par: agent.clone(),
        cree: h.local.clone(),
        cree_s: h.epoch,
        expire: h.local_de(h.epoch + PEREMPTION_S),
        expire_s: h.epoch + PEREMPTION_S,
        approbation: None,
        etat: ATTENTE.into(),
        ..Default::default()
    };
    // La demande d'abord, le bon ensuite : un bon en attente n'est jamais réécrit (un bon pris ne doit pas pouvoir
    // revenir). Une approbation plus rapide que l'écriture du bon trouve « aucun bon » : rien ne part.
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "ecran".into());
    let (numero, notifiee) = match deposer(&outil, &titre(&b), &detail(&b), &commande(&exe, &id)) {
        Ok(r) => r,
        Err(m) => {
            return refus(
                Code::Introuvable,
                format!("{m} : rien n'est proposé"),
                Some("la file d'approbation est-elle installée (`ECRAN_APPROBATION`, sinon ~/.local/bin/approbation) ?"),
            )
        }
    };
    b.approbation = numero;
    if let Err(m) = creer(&racine, &b) {
        return refus(
            Code::Introuvable,
            format!("bon impossible à écrire ({m}) : la demande d'approbation déposée ne fera rien (« aucun bon ») — rien n'est proposé"),
            None,
        );
    }
    let noms: Vec<String> = b.params.iter().map(|(k, _)| k.clone()).collect();
    let mut args = vec![format!("bon={id}"), format!("appel={}", g.nom)];
    args.extend(noms.iter().map(|k| format!("param {}", commun::court(k, 40))));
    args.extend(numero.map(|n| format!("approbation n°{n}")));
    pilote::journaliser(&etat, &agent, "api proposer", &args, 0, "");
    let oui = match numero {
        Some(n) => format!("`approbation oui {n}` (ou `ecran api executer {id}`)"),
        None => format!("`ecran api executer {id}`"),
    };
    let mut preuves = vec![
        Preuve::new("bon", format!("{} (0600), sur le poste", chemin(&racine, &id, Lieu::Attente).display())),
        Preuve::new(
            "paramètres",
            format!(
                "{} — leurs valeurs sont dans le bon, jamais dans la notification",
                if noms.is_empty() { "aucun".to_string() } else { noms.join(", ") }
            ),
        ),
        Preuve::new("péremption", format!("{} (12 h)", h.quand(b.expire_s))),
    ];
    if !notifiee {
        preuves.push(Preuve::new("notification", "⚠ non partie : préviens l'utilisateur toi-même"));
    }
    let mut e = fait(
        format!(
            "bon {id} déposé : 1 écriture ({}) de « {} » attend le feu vert de l'utilisateur, AU POSTE{} — rien n'est parti",
            methode_montrable(&g.methode),
            g.nom,
            numero.map(|n| format!(" (demande d'approbation n° {n})")).unwrap_or_default()
        ),
        preuves,
    );
    e.suite = Some(format!(
        "L'utilisateur, à un terminal du poste : `ecran api bon voir {id}`, puis {oui} — un agent ne l'exécute pas, le téléphone non plus ; `ecran api bons` pour l'état"
    ));
    let donnees = json!({"bon": id, "approbation": numero, "appel": g.nom, "methode": g.methode, "parametres": noms,
        "expire": b.expire, "notification": notifiee});
    (e, Some(donnees))
}

// ---------------------------------------------------------------------------------------------------------------
// bons, bon voir

fn bons() -> (Enveloppe, Option<Value>) {
    let racine = crate::api::racine();
    let h = horloge();
    let v = tous(&racine);
    let attente = v.iter().filter(|(b, l)| *l == Lieu::Attente && !perime(b, h.epoch)).count();
    let lignes: Vec<String> = v
        .iter()
        .map(|(b, l)| {
            let noms: Vec<&str> = b.params.iter().map(|(k, _)| k.as_str()).collect();
            format!(
                "  {} · « {} » ({} {}) · par {} le {} · paramètres : {}{} · {}",
                b.bon,
                b.appel,
                b.methode,
                b.modele,
                b.par,
                b.cree.replace('T', " "),
                if noms.is_empty() { "aucun".into() } else { noms.join(", ") },
                b.approbation.map(|n| format!(" · demande n° {n}")).unwrap_or_default(),
                etat_texte(b, *l, &h)
            )
        })
        .collect();
    let mut e = fait(
        format!("{} bon(s) d'écriture, {attente} en attente", v.len()),
        vec![Preuve::new("lu", format!("{} (valeurs : `ecran api bon voir BON`)", dossier(&racine).display()))],
    );
    if !lignes.is_empty() {
        e.lu = Some(lignes.join("\n"));
    }
    let liste: Vec<Value> = v
        .iter()
        .map(|(b, l)| {
            json!({"bon": b.bon, "appel": b.appel, "methode": b.methode, "modele": b.modele, "agent": b.par,
                "parametres": b.params.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(), "etat": match l {
                    Lieu::Attente if perime(b, h.epoch) => "perime",
                    Lieu::Attente => ATTENTE,
                    Lieu::Envoi => ENVOI,
                    Lieu::Fait => b.etat.as_str(),
                }, "cree": b.cree, "expire": b.expire, "approbation": b.approbation, "verdict": b.verdict,
                "statut": b.statut})
        })
        .collect();
    (e, Some(json!({"bons": liste})))
}

/// Le texte d'une réponse gardée (un fichier binaire : sa taille).
fn reponse_texte(r: &Value) -> Option<String> {
    let corps = r["corps"].as_str()?;
    if r["base64"].as_bool() == Some(true) {
        return Some(format!("(réponse binaire de {} octets)", r["taille"].as_u64().unwrap_or(0)));
    }
    // Montrée comme la réponse d'un rejeu : sans les jetons qu'une capture retire (relecture finale du 04/12, C16).
    let montre = commun::caviardage::reponse_montrable(corps);
    Some(commun::tronquer(&montre, 4000) + if montre.len() > 4000 { "\n… (coupée : le bon en garde 64 Ko)" } else { "" })
}

/// Ce qu'un agent en ligne ne lit pas dans le bon d'un site personnel (les valeurs de ces sites ne vont qu'à Charli ou
/// à l'utilisateur au poste) : la réponse du site (finition du 04/12 — un document d'un site personnel proposé par un agent,
/// exécutée par l'utilisateur) ; l'adresse qui partira, qui porte les valeurs CAPTURÉES du chemin et de la requête (reprise
/// de C18 : `bon voir` les montrait depuis que le bon garde cette adresse) — elle devient l'adresse sans valeurs ; et
/// les paramètres gardés avec l'appel, réduits à leur nom. Les paramètres donnés à `proposer` restent : l'agent les
/// a écrits lui-même. Rend les preuves qui le disent.
fn retenir(b: &mut Bon, id: &str) -> Vec<Preuve> {
    let mut preuves = vec![];
    if b.reponse.take().is_some() {
        preuves.push(Preuve::new(
            "réponse",
            format!("retenue : un site de données personnelles — elle ne va pas à un agent en ligne ; l'utilisateur la lit au poste (`ecran api bon voir {id}`)"),
        ));
    }
    if let Some(a) = b.adresse.as_mut() {
        *a = commun::adresse_montrable(a, false);
        preuves.push(Preuve::new(
            "valeurs de l'adresse",
            "retenues : un site de données personnelles — l'utilisateur lit l'adresse entière au poste, avant d'exécuter",
        ));
    }
    b.gardes.iter_mut().for_each(|(_, v)| *v = "…".into());
    preuves
}

fn voir(id: &str) -> (Enveloppe, Option<Value>) {
    let racine = crate::api::racine();
    let Some((mut b, lieu)) = lire_bon(&racine, id) else {
        return refus(Code::Usage, format!("aucun bon {id}"), Some("`ecran api bons` pour la liste"));
    };
    let h = horloge();
    // Avant toute preuve : ce qu'un agent en ligne ne lit pas du bon d'un site personnel.
    let origine = format!("{}/", b.origine);
    let retenues = if crate::api::retenue(&[&origine, &b.modele], &crate::api::personnels_retenus()) {
        retenir(&mut b, id)
    } else {
        vec![]
    };
    let mut preuves = vec![
        Preuve::new("lu", format!("{}, sur le poste", chemin(&racine, id, lieu).display())),
        Preuve::new("appel", format!("« {} » — {} {} (capture {}, n° {})", b.appel, b.methode, b.modele, b.capture, b.numero)),
        Preuve::new("origine", b.origine.clone()),
    ];
    if let Some(a) = &b.adresse {
        preuves.push(Preuve::new("adresse qui partira", a.clone()));
    }
    preuves.extend([
        Preuve::new(
            "proposé",
            format!(
                "par {} le {}{}",
                b.par,
                b.cree.replace('T', " "),
                b.approbation.map(|n| format!(" ; demande d'approbation n° {n}")).unwrap_or_default()
            ),
        ),
    ]);
    if b.params.is_empty() {
        preuves.push(Preuve::new("paramètres", "aucun (l'appel tel que capturé)"));
    }
    for (k, v) in &b.params {
        preuves.push(Preuve::new(format!("paramètre {k}"), v.clone()));
    }
    if let Some(p) = &b.pris {
        preuves.push(Preuve::new("pris", format!("le {}", p.replace('T', " "))));
    }
    if let Some(r) = &b.resume {
        preuves.push(Preuve::new("relance", r.clone()));
    }
    let mut e = fait(format!("bon {id} — {}", etat_texte(&b, lieu, &h)), preuves);
    e.suite = match lieu {
        Lieu::Attente if !perime(&b, h.epoch) => Some(format!(
            "pour l'exécuter, AU POSTE : {}`ecran api executer {id}`",
            b.approbation.map(|n| format!("`approbation oui {n}` ou ")).unwrap_or_default()
        )),
        Lieu::Attente => Some("périmé : propose à nouveau si c'est encore voulu".into()),
        _ => b.suite.clone(),
    };
    e.preuves.extend(retenues);
    if let Some(le) = &b.reponse_retiree {
        e.preuves.push(Preuve::new("réponse", format!("retirée par la rétention le {}", le.replace('T', " "))));
    }
    e.lu = b.reponse.as_ref().and_then(reponse_texte);
    let donnees = serde_json::to_value(&b).ok();
    (e, donnees)
}

// ---------------------------------------------------------------------------------------------------------------
// executer

/// L'environnement d'un client d'agent (Claude Code, Codex, Hermès).
fn environnement_d_agent(var: impl Fn(&str) -> Option<String>, noms: &[String]) -> bool {
    var("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || var("CLAUDE_CODE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
        || noms.iter().any(|k| k.starts_with("CODEX_") || k.starts_with("HERMES_"))
}

/// Qui lance `executer` : l'utilisateur seulement. `environnement` : celui d'un client d'agent ; `session` :
/// `identite::session_courante` (le client le plus proche, ou `PILOTE_SESSION`) ; `chaine` : TOUS les clients
/// d'agent au-dessus, jusqu'à l'init (`identite::clients_depuis` ; `None` : la chaîne ne se remonte pas). `Err` :
/// pourquoi.
fn juger_lanceur(environnement: bool, session: Option<&str>, chaine: Option<&[String]>) -> Result<(), String> {
    let client = |s: &str| s.split(':').next().unwrap_or("?").to_string();
    if environnement {
        return Err("lancé depuis l'environnement d'un client d'agent (Claude Code, Codex ou Hermès)".into());
    }
    match (chaine, session) {
        (None, _) => Err("la chaîne des processus au-dessus ne se remonte pas jusqu'à l'init (bac à sable d'agent ?)".into()),
        (Some([premier, ..]), _) => Err(format!("un client d'agent ({}) est au-dessus de la commande", client(premier))),
        (Some([]), Some(s)) => Err(format!("une session d'agent est déclarée ({})", client(s))),
        (Some([]), None) => Ok(()),
    }
}

/// Le lanceur de CETTE commande ([`juger_lanceur`]) : `Ok` pour l'utilisateur à son terminal, `Err(pourquoi)` pour un agent.
/// Le juge d'`executer`, et celui de `--ecrire` tapé à `appeler` ou `relancer` (`crate::api::refus_d_ecriture`).
pub(super) fn lanceur() -> Result<(), String> {
    let noms: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    let declaree = std::env::var("PILOTE_SESSION").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    lanceur_depuis(Path::new("/proc"), std::process::id(), environnement_d_agent(|k| std::env::var(k).ok(), &noms), declaree)
}

/// [`lanceur`] sur un `/proc` donné : `environnement` (celui d'un client d'agent), `declaree` (`PILOTE_SESSION`).
/// Le SEUL juge de « L'utilisateur à son terminal » : `executer`, `--ecrire`, et — relecture finale du 04/12, C39 —
/// `politesse --reprendre`, `effacer`, `compacter`, l'âge de la rétention d'office.
pub(super) fn lanceur_depuis(proc: &Path, pid: u32, environnement: bool, declaree: Option<String>) -> Result<(), String> {
    let session = declaree.or_else(|| identite::session_depuis(proc, pid));
    juger_lanceur(environnement, session.as_deref(), identite::clients_depuis(proc, pid).as_deref())
}

/// L'appel gardé est-il encore celui du bon ? Capture, numéro, méthode, adresse modèle, origine, paramètres gardés.
fn garde_inchangee(b: &Bon, g: &Garde) -> bool {
    g.capture == b.capture
        && g.numero == b.numero
        && g.methode == b.methode
        && g.modele == b.modele
        && g.origine == b.origine
        && g.parametres == b.gardes
}

/// Une valeur à passer telle quelle au rejeu : un `@` en tête se double (sinon le service la lirait comme une date
/// vivante — elle est déjà résolue dans le bon).
fn tel_quel(v: &str) -> String {
    if v.starts_with('@') {
        format!("@{v}")
    } else {
        v.to_string()
    }
}

/// La relance du bon : `relancer NOM --param …(tous) --ecrire --json --rendre`.
fn demande_de_relance(b: &Bon) -> Demande {
    Demande {
        verbe: "api".into(),
        quoi: Some("relancer".into()),
        nom: Some(b.appel.clone()),
        parametres: b.params.iter().map(|(k, v)| format!("{k}={}", tel_quel(v))).collect(),
        ecrire: true,
        json: true,
        rendre: true,
        delai_s: Some(DELAI_S),
        ..Default::default()
    }
}

/// Ce qu'est devenue l'écriture, d'après l'enveloppe et les données de la relance.
#[derive(Clone, Debug, PartialEq)]
enum Issue {
    /// Partie, le site a répondu : son statut et le verdict.
    Faite { statut: u64, verdict: String },
    /// Session perdue (avant l'envoi, ou le site l'a refusée : 401, page de connexion) : rien n'est fait.
    SessionPerdue { statut: Option<u64> },
    /// Refusée avant l'envoi : rien n'est parti (le code de la relance).
    NonPartie { code: i32 },
    /// On ne sait pas : JAMAIS rejouée.
    PeutEtrePartie,
}

fn issue(e: &Enveloppe, donnees: Option<&Value>, code: i32) -> Issue {
    let statut = donnees.and_then(|d| d["statut"].as_u64());
    let verdict = donnees.and_then(|d| d["verdict"].as_str()).unwrap_or("").to_string();
    match e.livraison {
        Livraison::PeutEtreEnvoye => Issue::PeutEtrePartie,
        _ if verdict == "session_perdue" => Issue::SessionPerdue { statut },
        Livraison::Envoye => match statut {
            Some(statut) => Issue::Faite { statut, verdict },
            // Envoyé, mais aucune réponse lue : on ne sait pas.
            None => Issue::PeutEtrePartie,
        },
        Livraison::NonEnvoye => Issue::NonPartie { code: if code == 0 { 2 } else { code } },
    }
}

/// Ce qu'on garde de la réponse dans le bon fait (64 Ko au plus).
fn reponse_gardee(d: &Value) -> Value {
    let corps = d["corps"].as_str().unwrap_or("");
    json!({"statut": d["statut"], "type": d["type"], "taille": d["taille"], "base64": d["base64"],
        "corps": commun::tronquer(corps, REPONSE_MAX), "tronque": corps.len() > REPONSE_MAX || d["tronque"].as_bool() == Some(true),
        "verdict": d["verdict"], "verdict_raison": d["verdict_raison"], "ms": d["ms"]})
}

/// L'enveloppe de fin d'`executer` : AUCUNE valeur, ni le nom de l'appel (la file pousse la dernière ligne de la
/// sortie vers ntfy après un « oui » du téléphone).
fn enveloppe_de_fin(id: &str, i: &Issue) -> Enveloppe {
    let detail = format!("le détail : `ecran api bon voir {id}`");
    let mut e = Enveloppe::pour("api");
    match i {
        Issue::Faite { statut, verdict } if verdict == "conforme" => {
            e.resume = format!("bon {id} : écriture faite — réponse {statut}, conforme");
            e.code_sortie = Code::Succes;
            e.livraison = Livraison::Envoye;
            e.effet = Effet::Verifie;
            e.preuves = vec![Preuve::new("bon", format!("{id}.fait.json : verdict, statut et réponse, sur le poste"))];
            e.suite = Some(detail);
        }
        Issue::Faite { statut, verdict } => {
            e.resume = format!("bon {id} : écriture partie, réponse {statut} ({verdict}) — rien n'est rejoué");
            e.code_sortie = Code::Introuvable;
            e.livraison = Livraison::Envoye;
            e.effet = Effet::EnvoyeNonVerifie;
            e.suite = Some(format!("vérifie sur le site avant de proposer à nouveau ; {detail}"));
        }
        Issue::SessionPerdue { statut } => {
            e.resume = format!(
                "bon {id} : session perdue{} — le site n'a pas pris l'écriture, rien n'est rejoué",
                statut.map(|s| format!(" ({s})")).unwrap_or_default()
            );
            e.code_sortie = Code::Introuvable;
            e.livraison = if statut.is_some() { Livraison::Envoye } else { Livraison::NonEnvoye };
            e.effet = Effet::SansEffetProbable;
            e.suite = Some(format!("reconnecte-toi sur le site dans le navigateur de l'agent, puis propose à nouveau ; {detail}"));
        }
        Issue::NonPartie { code } => {
            let (cause, quoi) = match code {
                3 => (Code::Stop, "STOP : l'utilisateur a la main"),
                4 => (Code::Reserve, "écran réservé par un autre agent"),
                1 => (Code::Usage, "refusé avant l'envoi"),
                _ => (Code::Introuvable, "refusé avant l'envoi"),
            };
            e.resume = format!("bon {id} : rien n'est parti ({quoi}) — une approbation = une exécution");
            e.code_sortie = cause;
            e.effet = if cause == Code::Usage { Effet::Refuse } else { Effet::SansEffetProbable };
            e.suite = Some(format!("propose à nouveau si c'est encore voulu ; {detail}"));
        }
        Issue::PeutEtrePartie => {
            e.resume = format!("bon {id} : écriture PEUT-ÊTRE partie (réponse perdue) — jamais rejouée");
            e.code_sortie = Code::Introuvable;
            e.livraison = Livraison::PeutEtreEnvoye;
            e.effet = Effet::EnvoyeNonVerifie;
            e.suite = Some(format!("vérifie sur le site ce qui a été fait, avant toute nouvelle proposition ; {detail}"));
        }
    }
    e
}

fn executer(id: &str) -> (Enveloppe, Option<Value>) {
    let etat = Etat::depuis_env();
    let racine = crate::api::racine();
    let refuser = |raison: &str, resume: String, suite: Option<String>| {
        pilote::journaliser(&etat, &identite::agent_courant(), "api executer refusé", &[format!("bon={id}"), raison.into()], 1, "");
        refus(Code::Usage, resume, suite.as_deref())
    };
    // L'utilisateur seulement : ni l'environnement ni un ancêtre d'un client d'agent (`approbation oui N` tapé par un agent).
    if let Err(m) = lanceur() {
        return refuser(
            "agent",
            format!("bon {id} : réservé à l'utilisateur, au poste — {m} : un agent n'exécute pas un bon, ni par `approbation oui` ; rien n'est parti"),
            Some(format!("dis-le à l'utilisateur : à un terminal du poste, `ecran api bon voir {id}` puis `ecran api executer {id}`")),
        );
    }
    // Au poste : un terminal (le bouton du téléphone lance la commande sans terminal : il approuverait à l'aveugle).
    if !std::io::stdin().is_terminal() {
        return refuser(
            "pas au poste",
            format!("bon {id} : à approuver AU POSTE, à un terminal du poste (le bouton Approuver du téléphone ne l'exécute pas) — rien n'est parti, le bon reste en attente"),
            Some(format!("au poste : `ecran api bon voir {id}`, puis `ecran api executer {id}`")),
        );
    }
    let h = horloge();
    let Some((mut b, lieu)) = lire_bon(&racine, id) else {
        return refuser("absent", format!("aucun bon {id} — rien n'est parti"), Some("`ecran api bons` pour la liste".into()));
    };
    if lieu != Lieu::Attente {
        return refuser(
            "déjà pris",
            format!("bon {id} déjà pris ({}) : une approbation = une exécution — rien n'est parti", etat_texte(&b, lieu, &h)),
            Some(format!("`ecran api bon voir {id}` ; propose à nouveau si c'est encore voulu")),
        );
    }
    if perime(&b, h.epoch) {
        return refuser(
            "périmé",
            format!("bon {id} périmé depuis {} (12 h après le dépôt) — rien n'est parti", h.quand(b.expire_s)),
            Some("propose à nouveau si c'est encore voulu".into()),
        );
    }
    match commun::lire_garde(&racine, &b.appel) {
        Ok(g) if garde_inchangee(&b, &g) => {}
        Ok(_) => {
            return refuser(
                "appel changé",
                format!("bon {id} : l'appel gardé a changé depuis la proposition (capture, numéro, adresse ou paramètres gardés) — rien n'est parti"),
                Some(format!("propose à nouveau (`ecran api bon voir {id}` dit lequel)")),
            )
        }
        Err(_) => {
            return refuser(
                "appel disparu",
                format!("bon {id} : l'appel gardé n'existe plus — rien n'est parti"),
                Some(format!("`ecran api bon voir {id}` dit lequel ; garde-le à nouveau, puis propose")),
            )
        }
    }
    if let Err(m) = prendre(&racine, id) {
        return refuser("déjà pris", format!("bon {id} {m} : une approbation = une exécution — rien n'est parti"), None);
    }
    b.etat = ENVOI.into();
    b.pris = Some(h.local.clone());
    if let Ok(t) = serde_json::to_vec_pretty(&b) {
        let _ = remplacer(&chemin(&racine, id, Lieu::Envoi), &t);
    }
    // La relance, au nom de l'approbation (réservation, cadre, journal, historique).
    std::env::set_var("PILOTE_AGENT", AGENT_D_EXECUTION);
    let (env, brut, code) = crate::api::appel_interne(demande_de_relance(&b));
    let donnees = brut.as_ref().and_then(|v| v.get("donnees"));
    let i = issue(&env, donnees, code);
    b.etat = match &i {
        Issue::Faite { .. } => FAIT,
        Issue::SessionPerdue { .. } => SESSION_PERDUE,
        Issue::NonPartie { .. } => NON_PARTI,
        Issue::PeutEtrePartie => PEUT_ETRE_PARTI,
    }
    .into();
    b.fini = Some(pilote::horodatage_local());
    b.verdict = donnees.and_then(|d| d["verdict"].as_str()).map(String::from);
    b.statut = donnees.and_then(|d| d["statut"].as_u64());
    b.resume = Some(env.resume.clone());
    b.suite = env.suite.clone();
    b.reponse = donnees.filter(|d| d.get("statut").is_some()).map(reponse_gardee);
    let ecrit = finir(&racine, &b);
    let mut args = vec![format!("bon={id}"), format!("appel={}", b.appel), format!("état={}", b.etat)];
    args.extend(b.verdict.as_ref().map(|v| format!("verdict={v}")));
    args.extend(b.statut.map(|s| format!("statut={s}")));
    let mut e = enveloppe_de_fin(id, &i);
    pilote::journaliser(&etat, AGENT_D_EXECUTION, "api executer", &args, i32::from(e.code_sortie.valeur()), "");
    if let Err(m) = ecrit {
        // Le bon reste « en envoi » : jamais repris, et `bons` le dit (peut-être parti).
        e.preuves.push(Preuve::new("bon", format!("⚠ fin non écrite ({}) : le bon reste « en envoi »", commun::court(&m, 120))));
    }
    (e, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigateur::analyser as analyser_ligne;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    fn h(epoch: f64) -> Horloge {
        Horloge { epoch, local: commun::iso_utc(epoch).chars().take(19).collect() }
    }

    fn bon(id: &str, par: &str, cree_s: f64) -> Bon {
        let h = h(cree_s);
        Bon {
            bon: id.into(),
            appel: "panier-secret".into(),
            capture: "20261204-090000-essai".into(),
            numero: 3,
            methode: "POST".into(),
            modele: "http://127.0.0.1:8123/api/panier".into(),
            origine: "http://127.0.0.1:8123".into(),
            gardes: vec![("cip".into(), "3400935955838".into())],
            params: vec![("cip".into(), "3400930000042".into()), ("quantite".into(), "2".into())],
            par: par.into(),
            cree: h.local.clone(),
            cree_s,
            expire: h.local_de(cree_s + PEREMPTION_S),
            expire_s: cree_s + PEREMPTION_S,
            approbation: Some(7),
            etat: ATTENTE.into(),
            ..Default::default()
        }
    }

    /// Reprise de C18 : le bon garde « l'adresse qui partira », paramètres appliqués — donc les valeurs CAPTURÉES de
    /// l'adresse (un identifiant dans le chemin ou la requête). Relu par un agent en ligne, le bon d'un site
    /// personnel ne les montre pas : l'adresse sans valeurs, les paramètres gardés par leur nom, la réponse retenue.
    #[test]
    fn un_bon_d_un_site_personnel_ne_montre_pas_l_adresse_capturee() {
        let mut b = bon("b0000001", "claude", 1_000.0);
        b.methode = "GET".into();
        b.modele = "http://127.0.0.1:8123/api/panier/addToCart?cip=…&qte=…".into();
        b.adresse = Some("http://127.0.0.1:8123/api/dossiers/1990199123456/addToCart?cip=3400930000000&qte=1".into());
        b.reponse = Some(json!({"corps": "{\"solde\": 512.3}"}));
        let preuves = retenir(&mut b, "b0000001");
        let tout = format!("{} {preuves:?}", serde_json::to_string(&b).unwrap());
        for valeur in ["3400930000000", "1990199123456", "3400935955838", "512.3"] {
            assert!(!tout.contains(valeur), "{valeur} : {tout}");
        }
        assert!(b.adresse.as_deref().is_some_and(|a| a.contains("/api/dossiers/") && a.contains("cip=…")), "{:?}", b.adresse);
        assert_eq!(b.gardes, vec![("cip".to_string(), "…".to_string())], "les paramètres gardés : leur nom");
        assert!(b.reponse.is_none() && preuves.iter().any(|p| p.detail.contains("retenue")), "{preuves:?}");
        // Les paramètres donnés par l'agent lui-même restent (il les a écrits).
        assert!(b.params.iter().any(|(k, v)| k == "quantite" && v == "2"));
    }

    #[test]
    fn lignes_des_sous_verbes() {
        let d = a(&["api", "proposer", "panier", "--param", "cip=3400930000042", "--param", "quantite=2"]).expect("proposer");
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref(), d.parametres.len()), (Some("proposer"), Some("panier"), 2));
        assert!(!crate::navigateur::agit(&d), "rien n'est envoyé au site : aucune réservation");
        assert!(a(&["api", "proposer", "panier", "--json"]).expect("json").json);
        assert_eq!(a(&["api", "bons"]).expect("bons").quoi.as_deref(), Some("bons"));
        assert_eq!(a(&["api", "bon", "voir", "b0a1b2c3d"]).expect("voir").bon.as_deref(), Some("b0a1b2c3d"));
        assert_eq!(a(&["api", "executer", "b0a1b2c3d"]).expect("executer").bon.as_deref(), Some("b0a1b2c3d"));
        let refuse = |l: &[&str], morceau: &str| {
            let e = a(l).expect_err(&format!("{l:?}"));
            assert!(e.contains(morceau), "{l:?} : {e}");
        };
        refuse(&["api", "proposer", "panier", "--pour", "quantite=1..3"], "jamais en série");
        refuse(&["api", "proposer", "panier", "--toutes-pages"], "jamais en série");
        refuse(&["api", "proposer", "panier", "--ecrire"], "pas de --ecrire");
        refuse(&["api", "proposer", "panier", "--brut"], "--brut ne va pas");
        refuse(&["api", "proposer", "panier", "--champ", "id"], "--champ ne va pas");
        refuse(&["api", "proposer", "panier", "--rendre"], "--rendre ne va pas");
        refuse(&["api", "proposer", "panier", "--navigateur", "9540"], "--navigateur ne va pas");
        refuse(&["api", "proposer", "panier", "--inconnue"], "option non reconnue pour api : --inconnue");
        refuse(&["api", "proposer"], "un seul appel");
        refuse(&["api", "proposer", "a", "b"], "un seul appel");
        refuse(&["api", "proposer", "a b"], "NOM");
        refuse(&["api", "proposer", "panier", "--param", "filtre[date]=1"], "nom de bon");
        refuse(&["api", "bons", "--param", "q=1"], "--param va avec `api proposer`");
        refuse(&["api", "bons", "x"], "aucun argument");
        refuse(&["api", "bon", "b0a1b2c3d"], "api bon voir BON");
        refuse(&["api", "bon", "voir", "../../etc"], "n'est pas un bon");
        refuse(&["api", "executer", "B0A1B2C3"], "n'est pas un bon");
        refuse(&["api", "executer", "b0a1b2c3d", "--json"], "sans --json");
        refuse(&["api", "executer", "b0a1b2c3d", "--ecrire"], "pas de --ecrire");
        refuse(&["api", "executer"], "un seul bon");
        assert!(crate::api::usage_en_plus().contains(USAGE), "l'usage d'`ecran api`");
    }

    #[test]
    fn identifiants() {
        for _ in 0..50 {
            let i = nouvel_id();
            assert!(id_valide(&i), "{i}");
        }
        for faux in ["b0a1b2c3", "b0a1b2c3dd", "c0a1b2c3d", "b0A1b2c3d", "b0a1b2g3d", "b0a1/2c3d", ""] {
            assert!(!id_valide(faux), "{faux}");
        }
    }

    /// Création exclusive (0600, dossier 0700), usage unique par renommage, fin écrite une fois.
    #[test]
    fn retention_des_bons_faits() {
        let t = tempfile::tempdir().expect("temporaire");
        let r = t.path();
        let mut vieux = bon("b0000aaaa", "claude", 1_000.0);
        vieux.reponse = Some(json!({"corps": "{\"attestation\": 4242}"}));
        vieux.verdict = Some("conforme".into());
        let mut recent = bon("b0000bbbb", "claude", 100.0 * 86_400.0);
        recent.reponse = Some(json!({"corps": "{}"}));
        let attente = bon("b0000cccc", "claude", 1_000.0);
        dossier_prive(&dossier(r)).expect("dossier");
        for b in [&vieux, &recent] {
            ecrire_exclusif(&chemin(r, &b.bon, Lieu::Fait), &serde_json::to_vec(b).unwrap()).expect("fait");
        }
        ecrire_exclusif(&chemin(r, &attente.bon, Lieu::Attente), &serde_json::to_vec(&attente).unwrap()).expect("attente");
        assert_eq!(compacter_bons(r, 100.0 * 86_400.0 + 10.0, 90, "2026-12-04T10:00:00"), 1);
        let (v, lieu) = lire_bon(r, "b0000aaaa").expect("relu");
        assert_eq!((lieu, v.reponse.is_none(), v.verdict.as_deref()), (Lieu::Fait, true, Some("conforme")));
        assert_eq!(v.reponse_retiree.as_deref(), Some("2026-12-04T10:00:00"));
        assert!(lire_bon(r, "b0000bbbb").expect("récent").0.reponse.is_some(), "moins de 90 jours : gardée");
        assert_eq!(lire_bon(r, "b0000cccc").expect("attente").1, Lieu::Attente);
        assert_eq!(compacter_bons(r, 100.0 * 86_400.0 + 10.0, 90, "x"), 0, "déjà fait");
    }

    #[test]
    fn creation_exclusive_et_usage_unique() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("temporaire");
        let r = t.path();
        let b = bon("b00000001", "claude", 1_800_000_000.0);
        let p = creer(r, &b).expect("créé");
        assert_eq!(std::fs::metadata(&p).expect("bon").permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dossier(r)).expect("dossier").permissions().mode() & 0o777, 0o700);
        assert!(creer(r, &b).is_err(), "le même bon deux fois : refusé");
        assert_eq!(lire_bon(r, "b00000001"), Some((b.clone(), Lieu::Attente)));
        prendre(r, "b00000001").expect("pris");
        assert_eq!(prendre(r, "b00000001"), Err("déjà pris".into()), "une seconde prise : refusée");
        assert_eq!(lire_bon(r, "b00000001").map(|x| x.1), Some(Lieu::Envoi));
        let mut fini = b.clone();
        fini.etat = FAIT.into();
        finir(r, &fini).expect("fini");
        assert_eq!(lire_bon(r, "b00000001").map(|x| x.1), Some(Lieu::Fait));
        assert!(!chemin(r, "b00000001", Lieu::Envoi).exists());
        assert!(finir(r, &fini).is_err(), "la fin n'est écrite qu'une fois");
        assert_eq!(prendre(r, "b00000001"), Err("déjà pris".into()));
        // Un fichier qui se dit un autre bon est ignoré ; un identifiant illisible ne se lit pas.
        std::fs::write(chemin(r, "b00000002", Lieu::Attente), serde_json::to_vec(&bon("b00000003", "x", 1.0)).expect("json")).expect("faux");
        assert_eq!(lire_bon(r, "b00000002"), None);
        assert_eq!(lire_bon(r, "../b00000001"), None);
        assert_eq!(tous(r).len(), 1);
        // Remplacer : le .tmp ne reste pas.
        remplacer(&chemin(r, "b00000001", Lieu::Fait), b"{}").expect("remplacé");
        assert!(!dossier(r).join("b00000001.fait.tmp").exists());
    }

    #[test]
    fn peremption_et_plafonds_a_heure_fixe() {
        let t0 = 1_800_000_000.0;
        let b = bon("b00000001", "claude", t0);
        assert!(!perime(&b, t0 + PEREMPTION_S - 1.0));
        assert!(perime(&b, t0 + PEREMPTION_S));
        assert!(etat_texte(&b, Lieu::Attente, &h(t0 + PEREMPTION_S + 60.0)).starts_with("PÉRIMÉ"));
        assert!(etat_texte(&b, Lieu::Attente, &h(t0)).starts_with("en attente"));
        // 5 en attente pour claude : le 6e refusé ; un autre agent passe ; un périmé ne compte pas.
        let cinq: Vec<(Bon, Lieu)> = (0..5).map(|i| (bon(&format!("b0000001{i}"), "claude", t0 - 7200.0), Lieu::Attente)).collect();
        assert!(plafonds(&cinq, "claude", t0).expect_err("6e").contains("5 au plus"));
        assert_eq!(plafonds(&cinq, "charli", t0), Ok(()));
        assert_eq!(plafonds(&cinq, "claude", t0 - 7200.0 + PEREMPTION_S), Ok(()), "périmés : ne comptent plus");
        let pris: Vec<(Bon, Lieu)> = cinq.iter().map(|(b, _)| (b.clone(), Lieu::Fait)).collect();
        assert_eq!(plafonds(&pris, "claude", t0), Ok(()), "faits : ne comptent pas");
        // 10 dépôts dans l'heure (tous agents, tous états) : le 11e refusé ; une heure plus tard, permis.
        let dix: Vec<(Bon, Lieu)> = (0..10).map(|i| (bon(&format!("b000002{i:02}"), &format!("a{i}"), t0 - 600.0), Lieu::Fait)).collect();
        assert!(plafonds(&dix, "claude", t0).expect_err("11e").contains("dans l'heure"));
        assert_eq!(plafonds(&dix, "claude", t0 + 3001.0), Ok(()));
    }

    /// Le balayage : rien de ce qui part vers la file (titre, détail, commande) ne porte une valeur, ni le nom de
    /// l'appel ; un nom de paramètre à l'allure d'une donnée ne sort pas.
    #[test]
    fn rien_de_ce_qui_part_vers_la_file_ne_porte_une_valeur() {
        let mut b = bon("b0a1b2c3d", "claude", 1_800_000_000.0);
        b.params.push(("par_cip.3400935955838.stock".into(), "9".into()));
        b.params.push(("chemin.3".into(), "commande-77".into()));
        let tout = format!("{}\n{}\n{}", titre(&b), detail(&b), commande("/opt/ecran d'essai/ecran", &b.bon));
        for interdit in ["3400930000042", "3400935955838", "quantite=2", "commande-77", "panier", "secret", "127.0.0.1", "=9"] {
            assert!(!tout.contains(interdit), "« {interdit} » dans : {tout}");
        }
        assert!(titre(&b).contains("POST") && titre(&b).contains("bon b0a1b2c3d"), "{}", titre(&b));
        assert!(detail(&b).contains("cip, quantite, ‹paramètre›, chemin.3"), "{}", detail(&b));
        assert!(detail(&b).contains("ecran api bon voir b0a1b2c3d") && detail(&b).contains("AU POSTE"));
        assert_eq!(commande("/opt/ecran d'essai/ecran", "b0a1b2c3d"), r"PILOTE_AGENT=approbation '/opt/ecran d'\''essai/ecran' api executer b0a1b2c3d");
        for (n, ok) in [("quantite", true), ("a.b.0.c", true), ("chemin.12", true), ("_id", true), ("3400935955838", false), ("x.12345", false), ("ref12345", false), ("a..b", false)] {
            assert_eq!(nom_montrable(n), ok, "{n}");
        }
        assert_eq!(methode_montrable("POST"), "POST");
        assert_eq!(methode_montrable("post;rm"), "écriture");
        // Et l'issue d'une exécution, imprimée : aucune valeur, ni le nom de l'appel.
        for i in [
            Issue::Faite { statut: 201, verdict: "conforme".into() },
            Issue::Faite { statut: 500, verdict: "erreur_site".into() },
            Issue::SessionPerdue { statut: Some(401) },
            Issue::NonPartie { code: 3 },
            Issue::PeutEtrePartie,
        ] {
            let t = ecran_commun::forme::texte(&enveloppe_de_fin("b0a1b2c3d", &i));
            assert!(!t.contains("panier") && !t.contains("3400") && t.contains("bon voir b0a1b2c3d"), "{t}");
            assert_eq!(enveloppe_de_fin("b0a1b2c3d", &i).coherente(), Ok(()), "{i:?}");
        }
    }

    #[test]
    fn outil_jamais_la_vraie_file_depuis_un_essai() {
        assert_eq!(outil_selon(None, true, "/m"), Ok(PathBuf::from("/m/.local/bin/approbation")));
        assert!(outil_selon(None, false, "/m").expect_err("essai").contains("doublure"));
        assert!(outil_selon(Some("  ".into()), false, "/m").is_err());
        assert_eq!(outil_selon(Some("/banc/approbation_factice.sh".into()), false, "/m"), Ok(PathBuf::from("/banc/approbation_factice.sh")));
        assert_eq!(numero_de_demande("demande n° 12 déposée"), Some(12));
        assert_eq!(numero_de_demande("demande n° 3 déposée (notification non partie)"), Some(3));
        assert_eq!(numero_de_demande("rien"), None);
    }

    /// Une doublure de la file : ce qu'elle reçoit (ses arguments), et ce qu'elle répond.
    #[test]
    fn depot_par_la_file() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("temporaire");
        let outil = t.path().join("approbation");
        let recu = t.path().join("recu");
        std::fs::write(&outil, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'demande n° 42 déposée'\n", recu.display())).expect("outil");
        std::fs::set_permissions(&outil, std::fs::Permissions::from_mode(0o700)).expect("droits");
        let b = bon("b0a1b2c3d", "claude", 1_800_000_000.0);
        assert_eq!(deposer(&outil, &titre(&b), &detail(&b), &commande("/x/ecran", "b0a1b2c3d")), Ok((Some(42), true)));
        let args = std::fs::read_to_string(&recu).expect("reçu");
        let lignes: Vec<&str> = args.lines().collect();
        assert_eq!((lignes[0], lignes[2], lignes[4], lignes[6], lignes[7]), ("demander", "--detail", "--commande", "--risque", "haut"));
        assert!(!args.contains("3400930000042") && !args.contains("panier"), "{args}");
        std::fs::write(&outil, "#!/bin/sh\nexit 3\n").expect("outil");
        assert!(deposer(&outil, "t", "d", "c").expect_err("refus").contains("code 3"));
        assert!(deposer(&t.path().join("absent"), "t", "d", "c").is_err());
    }

    #[test]
    fn un_agent_n_execute_pas() {
        let var = |nom: &'static str| move |k: &str| (k == nom).then(|| "1".to_string());
        assert!(environnement_d_agent(var("CLAUDECODE"), &[]));
        assert!(environnement_d_agent(var("CLAUDE_CODE_ENTRYPOINT"), &[]));
        assert!(environnement_d_agent(|_| None, &["CODEX_HOME".into()]));
        assert!(environnement_d_agent(|_| None, &["HERMES_HOME".into()]));
        assert!(!environnement_d_agent(|_| None, &["HOME".into(), "PILOTE_AGENT".into(), "CLAUDE_CODE_SSE_PORT".into()]));
        let rien: &[String] = &[];
        assert_eq!(juger_lanceur(false, None, Some(rien)), Ok(()), "L'utilisateur à son terminal");
        assert!(juger_lanceur(true, None, Some(rien)).expect_err("CLAUDECODE").contains("environnement"));
        let claude = ["claude:50:777".to_string()];
        assert!(juger_lanceur(false, Some("claude:50:777"), Some(&claude)).expect_err("ancêtre").contains("(claude)"));
        let hermes_puis_claude = ["hermes:61:801".to_string(), "claude:50:777".to_string()];
        assert!(juger_lanceur(false, Some("hermes:61:801"), Some(&hermes_puis_claude)).is_err(), "Charli aussi");
        assert!(juger_lanceur(false, None, None).expect_err("inconnue").contains("init"), "bac à sable : refusé");
        assert!(juger_lanceur(false, Some("ma-session"), Some(rien)).expect_err("déclarée").contains("session"));
        // `approbation oui N` tapé dans Claude Code : la file (python3) entre Claude et la commande.
        let tmp = tempfile::tempdir().expect("tmp");
        let proc = tmp.path();
        let p = |pid, comm, args: &[&str], ppid, debut| identite::faux_processus(proc, pid, comm, args, ppid, debut);
        p(1, "systemd", &["/sbin/init"], 0, 1);
        p(10, "systemd", &["/usr/lib/systemd/systemd", "--user"], 1, 5);
        p(50, "claude", &["/maison/x/.vscode/extensions/claude-code/claude"], 10, 700);
        p(51, "bash", &["/bin/bash", "-c", "approbation oui 7"], 50, 701);
        p(52, "python3", &["/usr/bin/python3", "/maison/x/.local/bin/approbation", "oui", "7"], 51, 702);
        p(53, "sh", &["/bin/sh", "-c", "PILOTE_AGENT=approbation ecran api executer b0a1b2c3d"], 52, 703);
        p(54, "ecran", &["ecran", "api", "executer", "b0a1b2c3d"], 53, 704);
        let chaine = identite::clients_depuis(proc, 54);
        assert!(juger_lanceur(false, identite::session_depuis(proc, 54).as_deref(), chaine.as_deref()).is_err());
        // Le service de la file (systemd), après un « oui » du téléphone : pas d'agent (le terminal manque, jugé à part).
        p(60, "python3", &["/usr/bin/python3", "/maison/x/outils/approbation.py", "service"], 10, 800);
        p(61, "sh", &["/bin/sh", "-c", "PILOTE_AGENT=approbation ecran api executer b0a1b2c3d"], 60, 801);
        p(62, "ecran", &["ecran", "api", "executer", "b0a1b2c3d"], 61, 802);
        assert_eq!(juger_lanceur(false, identite::session_depuis(proc, 62).as_deref(), identite::clients_depuis(proc, 62).as_deref()), Ok(()));
        // Relecture finale du 04/12 (C19) : le vrai service d'Hermès (processus « hermes », Python lancé par `-c`),
        // l'environnement vidé par la commande (`env -i …`) : un agent quand même.
        p(70, "hermes", &["/maison/x/hermes-023/.venv/bin/python", "-I", "-c", "import runpy; runpy.run_module('hermes_cli.main')", "--profile", "maison", "gateway", "run"], 10, 900);
        p(71, "ecran", &["ecran", "api", "relancer", "panier", "--ecrire"], 70, 901);
        let refus = juger_lanceur(false, identite::session_depuis(proc, 71).as_deref(), identite::clients_depuis(proc, 71).as_deref());
        assert!(refus.expect_err("le service d'Hermès").contains("(hermes)"));
    }

    #[test]
    fn garde_changee_et_relance() {
        let b = bon("b0a1b2c3d", "claude", 1_800_000_000.0);
        let g = Garde {
            nom: "panier-secret".into(),
            capture: b.capture.clone(),
            numero: 3,
            methode: "POST".into(),
            modele: b.modele.clone(),
            origine: b.origine.clone(),
            parametres: b.gardes.clone(),
            ..Default::default()
        };
        assert!(garde_inchangee(&b, &g));
        for change in [
            Garde { capture: "20261204-100000-autre".into(), ..g.clone() },
            Garde { numero: 4, ..g.clone() },
            Garde { methode: "PUT".into(), ..g.clone() },
            Garde { modele: "http://127.0.0.1:8123/api/vider".into(), ..g.clone() },
            Garde { parametres: vec![], ..g.clone() },
            Garde { parametres: vec![("cip".into(), "autre".into())], ..g.clone() },
        ] {
            assert!(!garde_inchangee(&b, &change), "{change:?}");
        }
        let mut b2 = b.clone();
        b2.params.push(("note".into(), "@aujourdhui".into()));
        let d = demande_de_relance(&b2);
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref(), d.ecrire, d.json, d.rendre), (Some("relancer"), Some("panier-secret"), true, true, true));
        assert_eq!(d.parametres, vec!["cip=3400930000042", "quantite=2", "note=@@aujourdhui"], "une valeur en @ part telle quelle");
        assert_eq!(crate::api::valider(&d), Ok(()), "une ligne que la commande accepte");
    }

    #[test]
    fn issue_d_une_relance() {
        let env = |l: Livraison, code: Code| {
            let mut e = Enveloppe::pour("api");
            e.livraison = l;
            e.code_sortie = code;
            e
        };
        let d = |statut: Option<u64>, verdict: &str| {
            let mut v = json!({"verdict": verdict});
            if let Some(s) = statut {
                v["statut"] = json!(s);
            }
            v
        };
        let ok = d(Some(201), "conforme");
        assert_eq!(issue(&env(Livraison::Envoye, Code::Succes), Some(&ok), 0), Issue::Faite { statut: 201, verdict: "conforme".into() });
        let panne = d(Some(500), "erreur_site");
        assert_eq!(issue(&env(Livraison::Envoye, Code::Introuvable), Some(&panne), 2), Issue::Faite { statut: 500, verdict: "erreur_site".into() });
        let perdue = d(Some(401), "session_perdue");
        assert_eq!(issue(&env(Livraison::Envoye, Code::Introuvable), Some(&perdue), 2), Issue::SessionPerdue { statut: Some(401) });
        let ailleurs = d(None, "session_perdue");
        assert_eq!(issue(&env(Livraison::NonEnvoye, Code::Introuvable), Some(&ailleurs), 2), Issue::SessionPerdue { statut: None });
        let reseau = d(None, "echec_reseau");
        assert_eq!(issue(&env(Livraison::PeutEtreEnvoye, Code::Introuvable), Some(&reseau), 2), Issue::PeutEtrePartie);
        assert_eq!(issue(&env(Livraison::Envoye, Code::Introuvable), None, 2), Issue::PeutEtrePartie, "envoyé sans réponse lue");
        assert_eq!(issue(&env(Livraison::NonEnvoye, Code::Stop), None, 3), Issue::NonPartie { code: 3 });
        assert_eq!(issue(&env(Livraison::NonEnvoye, Code::Reserve), None, 4), Issue::NonPartie { code: 4 });
        assert_eq!(issue(&env(Livraison::NonEnvoye, Code::Introuvable), None, 2), Issue::NonPartie { code: 2 }, "politesse, onglet");
        assert_eq!(enveloppe_de_fin("b0a1b2c3d", &Issue::NonPartie { code: 3 }).code_sortie, Code::Stop);
        assert_eq!(enveloppe_de_fin("b0a1b2c3d", &Issue::Faite { statut: 201, verdict: "conforme".into() }).code_sortie, Code::Succes);
        // La réponse gardée : 64 Ko au plus.
        let grande = json!({"statut": 200, "corps": "x".repeat(REPONSE_MAX + 10), "verdict": "conforme"});
        let r = reponse_gardee(&grande);
        assert_eq!((r["corps"].as_str().map(str::len), r["tronque"].as_bool()), (Some(REPONSE_MAX), Some(true)));
    }

    /// Ce qui partira : les paramètres gardés puis donnés, résolus ; une lecture n'a rien à approuver ; un paramètre
    /// secret, un nom inconnu, refusés.
    #[test]
    fn juger_ce_qui_partira() {
        let x = commun::Echange {
            numero: 3,
            genre: "fetch".into(),
            methode: "POST".into(),
            url: "http://127.0.0.1:8123/api/panier".into(),
            document: "http://127.0.0.1:8123/".into(),
            entetes: vec![("Content-Type".into(), "application/json".into())],
            corps: Some(r#"{"cip":"3400935955838","quantite":1,"livraison":"2026-12-04"}"#.into()),
            ..Default::default()
        };
        let m = commun::Meta { id: "20261204-090000-essai".into(), port: 9541, ..Default::default() };
        let g = commun::nouvelle_garde("panier", &m, &x, &["cip=3400935955838".into()], "claude", "2026-12-04T09:00:00").expect("garde");
        let dates = plage::Horloge::depuis("2026-12-04T10:00:00", 1_796_374_800.0, None);
        let p = juger(&g, &x, &["quantite=2".into(), "livraison=@aujourdhui+1j".into()], &dates).expect("écriture");
        assert_eq!(
            p,
            vec![("cip".into(), "3400935955838".into()), ("quantite".into(), "2".into()), ("livraison".into(), "2026-12-05".into())],
            "gardés puis donnés, date résolue au jour du dépôt"
        );
        let (code, m1, _) = juger(&g, &x, &["inconnu=1".into()], &dates).expect_err("inconnu");
        assert!(code == Code::Usage && m1.contains("inconnu") && m1.contains("rien n'est proposé"), "{m1}");
        let lecture = commun::Echange { methode: "GET".into(), url: "http://127.0.0.1:8123/api/produits?q=a".into(), corps: None, ..x.clone() };
        let gl = commun::nouvelle_garde("produits", &m, &lecture, &[], "claude", "2026-12-04T09:00:00").expect("garde");
        let (code, m2, suite) = juger(&gl, &lecture, &[], &dates).expect_err("lecture");
        assert!(code == Code::Usage && m2.contains("est une lecture") && suite.contains("ecran api relancer produits"), "{m2} / {suite}");
        // Un GET qui agit (déconnexion, panier…) n'est pas une lecture sûre : il se propose.
        let agit = commun::Echange { methode: "GET".into(), url: "http://127.0.0.1:8123/api/panier/ajouter?cip=1".into(), corps: None, ..x.clone() };
        let ga = commun::nouvelle_garde("ajouter", &m, &agit, &[], "claude", "2026-12-04T09:00:00").expect("garde");
        assert!(juger(&ga, &agit, &[], &dates).is_ok());
        // Un secret passé en paramètre, un échange qui portait un secret retiré à la capture : refusés (lot L2).
        let (_, m3, _) = juger(&g, &x, &["password=y".into()], &dates).expect_err("secret en argument");
        assert!(m3.contains("secret") && !m3.contains("=y"), "{m3}");
        let corps = format!(r#"{{"cip":"1","quantite":1,"note":"{}"}}"#, commun::caviardage::MARQUE);
        let caviarde = commun::Echange { corps: Some(corps), ..x.clone() };
        let (_, m4, _) = juger(&g, &caviarde, &[], &dates).expect_err("caviardé");
        assert!(m4.contains("secret retiré") && m4.contains("rien n'est proposé"), "{m4}");
    }
}
