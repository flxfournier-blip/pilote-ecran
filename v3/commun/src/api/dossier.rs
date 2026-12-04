//! Le dossier lisible des captures (lot L6 du 03/12/2026) : ce qu'un humain ou un agent lit pour se resservir d'une
//! capture sans la rouvrir, et un `client.py` qui fait des appels gardés des fonctions Python.
//!
//! - `R/ID/LISEZMOI.md` : la carte des points d'entrée de la capture, ses appels gardés (la commande exacte pour les
//!   relancer), comment en garder un autre, l'historique de ses relances (`R/ID/relances.ndjson`, posé par le rejeu) ;
//! - `R/LISEZMOI.md` : l'index — les appels gardés, les captures, l'usage de `client.py` ;
//! - `R/client.py` : une fonction par appel gardé en LECTURE SÛRE ([`lecture_sure`]) ; chacune passe par
//!   `ecran api relancer NOM --json --rendre` (STOP, réservation, politesse, verdict et journal s'y appliquent comme à
//!   la commande). Ni identifiant, ni jeton, ni valeur dedans, et aucune connexion ouverte par le script lui-même (au
//!   contraire de l'outil qui a donné l'idée). Il est à la RACINE des captures, pas dans le dossier d'une capture :
//!   `garder --remplacer` change la capture d'un appel, et un script ne doit pas casser pour autant.
//!
//! AUCUNE VALEUR dans ces fichiers : ni paramètre gardé, ni en-tête, ni réponse — des noms, des adresses modèles et la
//! FORME des réponses (une clé d'objet qui a l'allure d'une donnée y est masquée, et une liste n'a pas de longueur).
//! Fichiers privés (0600), écrits d'un coup, réécrits seulement si leur contenu change (l'en-tête de `client.py` porte
//! la date des captures, jamais celle de la génération).
//!
//! Les textes sont des fonctions pures ([`fonctions`], [`lisezmoi`], [`index`], [`client_py`]) ; [`refaire`] et
//! [`apres`] lisent les captures et écrivent, pour la commande de chaque plateforme, qui ne donne que ses noms
//! ([`LINUX`], [`WINDOWS`]) et sa liste de sites à relancer à la main.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Echange, Garde, Meta};

/// Le dossier lisible d'une capture, et l'index à la racine des captures.
pub const LISEZMOI: &str = "LISEZMOI.md";
/// Les appels gardés en fonctions Python, à la racine des captures.
pub const CLIENT: &str = "client.py";
/// L'historique des relances d'une capture : une ligne JSON par relance, sans valeur, posée par le rejeu (lot L1).
pub const HISTORIQUE: &str = super::historique::FICHIER;
/// Le titre de la DERNIÈRE section de `LISEZMOI.md` : après une relance, elle seule est refaite (sans relire la
/// capture, qui peut peser 64 Mo).
const TITRE_HISTORIQUE: &str = "## Historique des relances (20 dernières)";
const HISTORIQUE_MAX: usize = 20;

/// Les noms propres à une plateforme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plateforme {
    /// La commande, dans les commandes montrées et par défaut dans `client.py` (variable `ECRAN`).
    pub ecran: &'static str,
    /// L'interpréteur Python des exemples.
    pub python: &'static str,
}

pub const LINUX: Plateforme = Plateforme { ecran: "ecran", python: "python3" };
pub const WINDOWS: Plateforme = Plateforme { ecran: "ecran.exe", python: "python" };

// ---------------------------------------------------------------------------------------------------------------
// Une lecture sûre (critique du 03/12/2026, point 3).

fn sans_accent(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' | 'á' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' => 'i',
        'ô' | 'ö' | 'ó' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ç' => 'c',
        'ÿ' => 'y',
        'ñ' => 'n',
        autre => autre,
    }
}

/// Une lecture SÛRE, à relancer sans Félix (client.py, surveillances, MCP, séries) : GET ou HEAD, et rien à l'allure
/// d'une action. Jugée par LE juge de [`super::plage::lecture_sure_adresse`] (relecture finale du 04/12, C20 : ce
/// fichier tenait sa propre liste de mots, qui ne disait pas la même chose), sur l'adresse modèle d'un appel gardé —
/// elle ne porte aucune valeur (`?q=…`), seuls ses segments et ses noms de paramètres y comptent.
pub fn lecture_sure(methode: &str, url: &str) -> bool {
    super::plage::lecture_sure_adresse(methode, url).is_ok()
}

// ---------------------------------------------------------------------------------------------------------------
// Les fonctions de client.py.

/// Ce que Python ne permet pas comme nom, ou que `client.py` utilise déjà : mots-clés, fonctions natives, modules
/// importés, noms internes. Un tel nom reçoit un `_` final.
const RESERVES_PY: &[&str] = &[
    // Mots-clés (et ceux « souples » des versions récentes).
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield", "match", "case", "type",
    // Fonctions natives.
    "abs", "aiter", "all", "anext", "any", "ascii", "bin", "bool", "breakpoint", "bytearray", "bytes", "callable",
    "chr", "classmethod", "compile", "complex", "copyright", "credits", "delattr", "dict", "dir", "divmod",
    "enumerate", "eval", "exec", "exit", "filter", "float", "format", "frozenset", "getattr", "globals", "hasattr",
    "hash", "help", "hex", "id", "input", "int", "isinstance", "issubclass", "iter", "len", "license", "list",
    "locals", "map", "max", "memoryview", "min", "next", "object", "oct", "open", "ord", "pow", "print", "property",
    "quit", "range", "repr", "reversed", "round", "set", "setattr", "slice", "sorted", "staticmethod", "str", "sum",
    "super", "tuple", "vars", "zip",
    // Ce que client.py importe ou définit.
    "argparse", "base64", "json", "os", "subprocess", "sys", "main",
];
/// Les noms d'arguments que `client.py` prend déjà (`champs`, `--champ`, `--help`, et ses noms internes).
const RESERVES_ARG: &[&str] = &["champs", "champ", "help", "ecran_appel", "ecran_fonction", "ecran_champs"];

/// Un identifiant Python ASCII : lettres sans accents, `-`, `.` et le reste deviennent `_` ; `prefixe` devant un nom
/// qui ne commence pas par une lettre ; `_` après un nom réservé. `minuscules` : pour les noms de fonctions.
fn identifiant(s: &str, minuscules: bool, prefixe: &str, reserves: &[&str]) -> String {
    let mut o = String::new();
    for c in s.chars() {
        let c = if minuscules { c.to_lowercase().next().unwrap_or(c) } else { c };
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => o.push(c),
            'œ' | 'Œ' => o.push_str(if c.is_uppercase() { "OE" } else { "oe" }),
            'æ' | 'Æ' => o.push_str(if c.is_uppercase() { "AE" } else { "ae" }),
            _ => {
                let bas = c.to_lowercase().next().map(sans_accent).unwrap_or(c);
                if bas.is_ascii_alphabetic() {
                    o.push(if c.is_uppercase() { bas.to_ascii_uppercase() } else { bas });
                } else {
                    o.push('_');
                }
            }
        }
    }
    if !o.starts_with(|c: char| c.is_ascii_alphabetic()) {
        o = format!("{prefixe}{o}");
    }
    if RESERVES_PY.contains(&o.as_str()) || reserves.contains(&o.as_str()) {
        o.push('_');
    }
    o
}

/// `base`, ou `base_2`, `base_3`… : le premier qui n'est pas déjà pris.
fn unique(base: String, pris: &BTreeSet<String>) -> String {
    if !pris.contains(&base) {
        return base;
    }
    (2..).map(|k| format!("{base}_{k}")).find(|n| !pris.contains(n)).unwrap_or(base)
}

/// Les paramètres qu'un appel gardé laisse changer, lus dans son adresse modèle : ceux de la requête, puis les
/// segments variables du chemin (`chemin.N`). Pour une lecture, ce sont tous ceux de `--param`.
fn parametres_du_modele(modele: &str) -> Vec<String> {
    let (_, chemin, q) = super::decouper(modele);
    let mut v: Vec<String> = vec![];
    for (k, _) in super::paires(&q) {
        if !v.contains(&k) {
            v.push(k);
        }
    }
    for s in chemin.split('/') {
        if let Some(n) = s.strip_prefix("{chemin.").and_then(|x| x.strip_suffix('}')) {
            v.push(format!("chemin.{n}"));
        }
    }
    v
}

/// Pourquoi un appel gardé n'a pas de fonction dans `client.py`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raison {
    /// Hors GET/HEAD/OPTIONS : `--ecrire` à chaque relance, jamais sans Félix.
    Ecriture,
    /// Un GET qui agit (déconnexion, suppression…), ou OPTIONS : pas une lecture sûre.
    Action,
    /// Un site où une seule tentative est permise : à la main seulement.
    Manuel,
}

impl Raison {
    fn texte(self) -> &'static str {
        match self {
            Raison::Ecriture => "écriture, non générée",
            Raison::Action => "pas une lecture sûre (déconnexion, suppression, validation, panier, paiement…), non générée",
            Raison::Manuel => "site à relancer à la main seulement, non généré",
        }
    }

    /// La commande à la place de la fonction.
    fn commande(self, p: Plateforme, nom: &str) -> String {
        match self {
            Raison::Ecriture => format!("`{} api relancer {nom} --ecrire`, jamais sans Félix", p.ecran),
            Raison::Action => format!("`{} api relancer {nom}`, jamais sans Félix", p.ecran),
            Raison::Manuel => format!("`{} api relancer {nom}`, à la main", p.ecran),
        }
    }
}

/// Ce que le dossier dit d'un appel gardé : sa fonction Python et ses paramètres, ou pourquoi il n'en a pas.
#[derive(Clone, Debug, PartialEq)]
pub struct Fonction {
    pub garde: Garde,
    /// Le nom de sa fonction (et de sa sous-commande) dans `client.py`, ou pourquoi elle n'y est pas.
    pub python: Result<String, Raison>,
    /// Les autres noms de sa sous-commande (le nom de l'appel gardé, s'il diffère et n'est pas déjà pris).
    pub alias: Vec<String>,
    /// (nom Python, vrai nom) : les paramètres que la fonction prend. Un paramètre au nom secret (jeton, mot de
    /// passe…) ne s'y donne pas : il ne passerait que par la ligne de commande, lisible par tout le poste.
    pub parametres: Vec<(String, String)>,
    /// Les extraits par défaut (`--champ` gardé avec l'appel), s'il y en a.
    pub champs: Vec<String>,
    /// La forme de sa réponse, relue dans sa capture (sans valeur).
    pub forme: Option<String>,
    /// Sa surveillance (lot L5) : son calendrier et ce qui la notifie, sans état ni valeur.
    pub surveillance: Option<String>,
}

impl Fonction {
    /// `stock(q="…")` : l'appel d'exemple.
    fn exemple(&self) -> Option<String> {
        let nom = self.python.as_ref().ok()?;
        let arg = self.parametres.first().map(|(py, _)| format!("{py}=\"…\"")).unwrap_or_default();
        Some(format!("{nom}({arg})"))
    }

    /// `--q …` : l'option d'exemple de la sous-commande.
    fn option(&self) -> String {
        self.parametres.first().map(|(py, _)| format!(" --{py} …")).unwrap_or_default()
    }
}

/// Les fonctions des appels gardés (dans l'ordre des noms) : nom assaini, mots réservés suffixés de `_`, doublons
/// suffixés de `_2`… ; paramètres aux noms Python sûrs (`chemin.3` → `chemin_3`), avec leur vrai nom. Une écriture,
/// une lecture qui agit, un site de `manuels` (motifs de [`super::sites`]) : pas de fonction, la raison.
pub fn fonctions(gardes: &[Garde], manuels: &[String]) -> Vec<Fonction> {
    let mut gardes = gardes.to_vec();
    gardes.sort_by_key(|g| g.nom.to_lowercase());
    let mut pris: BTreeSet<String> = BTreeSet::new();
    let mut v: Vec<Fonction> = gardes
        .into_iter()
        .map(|g| {
            let python = if !super::est_lecture(&g.methode) {
                Err(Raison::Ecriture)
            } else if !lecture_sure(&g.methode, &g.modele) {
                Err(Raison::Action)
            } else if super::sites::correspond(&g.origine, manuels) || super::sites::correspond(&g.modele, manuels) {
                Err(Raison::Manuel)
            } else {
                let n = unique(identifiant(&g.nom, true, "appel_", &[]), &pris);
                pris.insert(n.clone());
                Ok(n)
            };
            let mut noms: BTreeSet<String> = BTreeSet::new();
            let parametres = parametres_du_modele(&g.modele)
                .into_iter()
                .filter(|k| !super::nom_secret(k))
                .map(|k| {
                    let py = unique(identifiant(&k, false, "p_", RESERVES_ARG), &noms);
                    noms.insert(py.clone());
                    (py, k)
                })
                .collect();
            Fonction { garde: g, python, alias: vec![], parametres, champs: vec![], forme: None, surveillance: None }
        })
        .collect();
    // Le nom de l'appel gardé, s'il diffère de celui de sa fonction, sert aussi de sous-commande (`client.py
    // mes-colis`) — sauf s'il est déjà le nom ou l'autre nom d'une autre.
    for f in &mut v {
        if let Ok(n) = &f.python {
            if f.garde.nom != *n && !pris.contains(&f.garde.nom) && super::nom_valide(&f.garde.nom) {
                pris.insert(f.garde.nom.clone());
                f.alias.push(f.garde.nom.clone());
            }
        }
    }
    v
}

// ---------------------------------------------------------------------------------------------------------------
// Sans valeur : la forme d'une réponse, et le texte des fichiers.

/// Une clé d'objet qui a l'allure d'un nom de champ (et non d'une donnée : un code, un identifiant, un libellé, une
/// adresse électronique). `@` se lit en tête seulement (`@id`, `@odata.type`) : `jean.dupont@exemple.fr` est une
/// donnée. Limite connue, telle qu'elle est : un nom propre écrit d'un seul mot, sans accent, en clé
/// (`{beneficiaires: {Lucie: …}}`, `{ayants: {LEROY: …}}`, `jean.dupont`), en majuscules aussi, a l'allure d'un nom
/// de champ — une API en PascalCase (`{Id, Nom, Total}`) s'écrit de même. Une clé accentuée (`prénom`) ou à espaces
/// n'est pas nommée : le verdict la compte sous `‹clé›`.
pub(super) fn cle_montrable(k: &str) -> bool {
    let corps = k.strip_prefix('@').unwrap_or(k);
    corps.starts_with(|c: char| c.is_ascii_alphabetic() || "_$".contains(c))
        && k.len() <= 40
        && corps.chars().all(|c| c.is_ascii_alphanumeric() || "_.$:-".contains(c))
        && !super::variable(k)
}

/// La forme d'une valeur JSON, sans aucune valeur ni longueur de liste ; les clés qui ont l'allure d'une donnée
/// (`{"3400935955838": …}`) deviennent une seule `‹clé›` ([`super::forme`], sans les longueurs).
pub fn forme_sure(v: &Value, prof: usize) -> String {
    super::forme_selon(v, prof, false)
}

/// La réponse d'un échange, sans valeur : « 200 · JSON {resultats: [{…}]} », « 200 · page HTML »…
pub fn forme_reponse(e: &Echange) -> String {
    let statut = e.statut.map(|s| s.to_string()).unwrap_or_else(|| "sans réponse".into());
    let mime = if e.mime.is_empty() { "?" } else { e.mime.as_str() };
    let corps = match (&e.reponse, e.base64) {
        (Some(r), false) => match serde_json::from_str::<Value>(r) {
            Ok(v) => format!("JSON {}", forme_sure(&v, 0)),
            Err(_) if mime.contains("html") => "page HTML".into(),
            Err(_) => format!("texte ({mime})"),
        },
        (Some(_), true) => format!("binaire ({mime})"),
        (None, _) if e.taille > 0 => format!("{mime}, corps non gardé"),
        (None, _) => String::new(),
    };
    if corps.is_empty() {
        statut
    } else {
        format!("{statut} · {corps}")
    }
}

/// Un texte d'une ligne : les caractères de contrôle (saut de ligne compris) deviennent des espaces.
fn une_ligne(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect()
}

/// Une cellule de tableau Markdown : une ligne, `|` échappé.
fn cellule(s: &str) -> String {
    une_ligne(s).replace('|', "\\|")
}

/// Du code en ligne : `…`, sans accent grave dedans.
fn code(s: &str) -> String {
    format!("`{}`", une_ligne(s).replace('`', "'"))
}

/// `2026-12-03T21:45:07` → (`03/12/2026`, `21:45`).
fn date_heure(local: &str) -> Option<(String, String)> {
    let (a, m, j, hm) = (local.get(0..4)?, local.get(5..7)?, local.get(8..10)?, local.get(11..16)?);
    Some((format!("{j}/{m}/{a}"), hm.to_string()))
}

/// « le 03/12/2026 de 21:45 à 21:52 », « du 03/12/2026 23:50 au 04/12/2026 00:10 », « le 03/12/2026 à 21:45 ».
fn periode(m: &Meta) -> String {
    match (date_heure(&m.debut_local), date_heure(&m.fin_local)) {
        (Some((j1, h1)), Some((j2, h2))) if j1 == j2 => format!("le {j1} de {h1} à {h2}"),
        (Some((j1, h1)), Some((j2, h2))) => format!("du {j1} {h1} au {j2} {h2}"),
        (Some((j1, h1)), None) => format!("le {j1} à {h1}"),
        _ => "à une date inconnue".into(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// LISEZMOI.md d'une capture.

/// La section « historique » : les dernières relances (la plus récente d'abord), lues dans `relances.ndjson`. Des
/// champs connus seulement (quand, appel, par, verdict, statut, octets, ms) : aucune valeur n'y est jamais.
pub fn bloc_historique(relances: &[Value]) -> String {
    let mut l = vec![TITRE_HISTORIQUE.to_string(), String::new()];
    if relances.is_empty() {
        l.push("Aucune relance notée.".into());
        return l.join("\n") + "\n";
    }
    l.push("| quand | appel | par | verdict | statut | octets | ms |".into());
    l.push("|---|---|---|---|---|---|---|".into());
    let nombre = |v: &Value| v.as_u64().map(|n| n.to_string()).unwrap_or_else(|| "—".into());
    let texte = |v: &Value| v.as_str().map(cellule).unwrap_or_else(|| "—".into());
    for r in relances.iter().rev().take(HISTORIQUE_MAX) {
        let appel = match r["appel"].as_str() {
            Some(n) => cellule(n),
            None => format!("n° {}", nombre(&r["numero"])),
        };
        l.push(format!(
            "| {} | {appel} | {} | {} | {} | {} | {} |",
            cellule(&super::heure(r["ts"].as_str().unwrap_or(""))),
            texte(&r["par"]),
            texte(&r["verdict"]),
            nombre(&r["statut"]),
            nombre(&r["octets"]),
            nombre(&r["ms"]),
        ));
    }
    l.join("\n") + "\n"
}

/// Le `LISEZMOI.md` d'une capture : la carte, ses appels gardés (parmi `fonctions`, celles de TOUS les appels
/// gardés : un nom de fonction se juge sur l'ensemble), les autres points à garder, l'historique de ses relances.
pub fn lisezmoi(p: Plateforme, m: &Meta, ech: &[Echange], fonctions: &[Fonction], relances: &[Value]) -> String {
    let pts = super::points(ech);
    let mut l: Vec<String> = vec![];
    l.push(format!("# Capture « {} » ({})", une_ligne(&super::nom_ou_id(m)), m.id));
    l.push(String::new());
    let profil = if m.profil.is_empty() { String::new() } else { format!(" (profil {})", une_ligne(&m.profil)) };
    l.push(format!(
        "Faite {} par {}, navigateur {}{profil} · {} échange(s) · {} point(s) d'entrée",
        periode(m),
        if m.par.is_empty() { "?".to_string() } else { une_ligne(&m.par) },
        m.port,
        ech.len(),
        pts.len()
    ));
    let mut notes = vec![];
    if !m.arret.is_empty() && m.arret != "demandé" {
        notes.push(format!("arrêtée d'elle-même ({})", une_ligne(&m.arret)));
    }
    if m.perdus > 0 {
        notes.push(format!("{} événement(s) DevTools perdu(s) : peut-être incomplète", m.perdus));
    }
    if m.pleine {
        notes.push("plafond de 3 000 échanges atteint".into());
    }
    if !notes.is_empty() {
        l.push(String::new());
        l.push(format!("⚠ {}.", notes.join(" ; ")));
    }
    l.push(String::new());
    l.push(
        "Ce fichier ne contient aucune valeur de réponse ni de paramètre : des noms, des adresses modèles, des formes \
         (limite : un mot du chemin d'une adresse et un nom de champ sont écrits tels que le site les écrit — un nom \
         propre en minuscules ou à seule initiale majuscule dans un chemin, un nom propre d'un seul mot en clé, s'y \
         liraient). Les réponses du site sont dans capture.har, sur ce poste seulement (0600)."
            .into(),
    );
    l.push(format!(
        "Les appels gardés de toutes les captures, en fonctions Python : `../{CLIENT}` (index : `../{LISEZMOI}`)."
    ));

    // La carte.
    l.push(String::new());
    l.push("## Points d'entrée".into());
    l.push(String::new());
    if pts.is_empty() {
        l.push("Aucun échange gardé.".into());
    } else {
        l.push("| n° | méthode | adresse modèle | paramètres | réponse (forme) |".into());
        l.push("|---|---|---|---|---|".into());
        for pt in &pts {
            let x = &ech[pt.exemple];
            let params = super::parametres_de(x);
            l.push(format!(
                "| {} | {} | {} | {} | {} |",
                pt.numeros.last().copied().unwrap_or(0),
                cellule(&pt.methode),
                cellule(&format!("{}{}", pt.origine, pt.modele)),
                if params.is_empty() { "—".to_string() } else { cellule(&params.join(", ")) },
                cellule(&forme_reponse(x)),
            ));
        }
    }

    // Ses appels gardés.
    l.push(String::new());
    l.push("## Appels gardés".into());
    let les_siens: Vec<&Fonction> = fonctions.iter().filter(|f| f.garde.capture == m.id).collect();
    if les_siens.is_empty() {
        l.push(String::new());
        l.push("Aucun appel gardé depuis cette capture (plus bas : comment en garder un).".into());
    }
    for f in &les_siens {
        let g = &f.garde;
        l.push(String::new());
        l.push(format!("### {} — {} {}", g.nom, une_ligne(&g.methode), une_ligne(&g.modele)));
        l.push(String::new());
        let x = ech.iter().find(|x| x.numero == g.numero && x.methode == g.methode);
        // Les paramètres de l'échange (une écriture a aussi ceux de son corps), noms secrets écartés.
        let params: Vec<String> = match x {
            Some(x) => super::parametres_de(x),
            None => parametres_du_modele(&g.modele),
        }
        .into_iter()
        .filter(|k| !super::nom_secret(k))
        .collect();
        let options: String = params.iter().map(|k| format!(" [--param {k}=…]")).collect();
        let ecrire = if super::est_lecture(&g.methode) { "" } else { " --ecrire" };
        let noms = g.noms();
        l.push(format!(
            "- relancer : {} ; paramètres gardés : {}",
            code(&format!("{} api relancer {}{options}{ecrire}", p.ecran, g.nom)),
            if noms.is_empty() { "aucun".to_string() } else { format!("{} (noms seulement)", une_ligne(&noms.join(", "))) }
        ));
        if !super::est_lecture(&g.methode) {
            l.push(format!("- {} : --ecrire à CHAQUE relance, jamais sans Félix", une_ligne(&g.methode)));
        }
        if !f.champs.is_empty() {
            let c: Vec<String> = f.champs.iter().map(|c| code(c)).collect();
            l.push(format!("- extraits par défaut : {}", c.join(", ")));
        }
        if x.is_none() {
            l.push(format!("- ⚠ la n° {} n'est plus dans cette capture : refais une capture, puis `garder {} N --remplacer`", g.numero, g.nom));
        }
        // Lot L5 : sa surveillance, ou comment la poser (une lecture sûre, hors des sites à relancer à la main).
        match (&f.surveillance, &f.python) {
            (Some(s), _) => l.push(format!(
                "- surveillé : {} — {}",
                une_ligne(s),
                code(&format!("{} api surveillances", p.ecran))
            )),
            (None, Ok(_)) => l.push(format!(
                "- le surveiller : {}",
                code(&format!("{} api surveiller {} --toutes 1h [--quand 'CHEMIN == VALEUR'] [--etiquette MOT]", p.ecran, g.nom))
            )),
            _ => {}
        }
        match (&f.python, f.exemple()) {
            (Ok(n), Some(ex)) => l.push(format!(
                "- depuis Python : {} puis {}, ou {}",
                code(&format!("from client import {n}")),
                code(&ex),
                code(&format!("{} client.py {n}{}", p.python, f.option()))
            )),
            (Err(r), _) => l.push(format!("- depuis Python : {}", r.texte())),
            _ => {}
        }
    }

    // Les autres points.
    l.push(String::new());
    l.push("## Garder un autre point d'entrée".into());
    l.push(String::new());
    l.push(format!(
        "{}, N pris dans la carte (rien n'est envoyé au site ; une lecture se relance ensuite par son nom, et devient une \
         fonction de `{CLIENT}`).",
        code(&format!("{} api garder NOM {} N [--param …] [--champ …]", p.ecran, m.id))
    ));
    let autres: Vec<_> = pts.iter().filter(|pt| !les_siens.iter().any(|f| pt.numeros.contains(&f.garde.numero))).collect();
    if !autres.is_empty() {
        l.push(String::new());
    }
    for pt in autres {
        let n = pt.numeros.last().copied().unwrap_or(0);
        let adresse = format!("{}{}", pt.origine, pt.modele);
        let note = if !super::est_lecture(&pt.methode) {
            " — écriture : --ecrire à chaque relance, jamais sans Félix"
        } else if !lecture_sure(&pt.methode, &adresse) {
            " — pas une lecture sûre : à la main, jamais sans Félix"
        } else if pt.genres.iter().all(|g| g == "document") {
            " — une page"
        } else {
            ""
        };
        l.push(format!(
            "- {} — {} {}{note}",
            code(&format!("{} api garder NOM {} {n}", p.ecran, m.id)),
            une_ligne(&pt.methode),
            une_ligne(&adresse)
        ));
    }

    l.push(String::new());
    let mut t = l.join("\n") + "\n";
    t.push_str(&bloc_historique(relances));
    t
}

/// Le texte d'un `LISEZMOI.md` de capture, sa section « historique » refaite ; `None` si elle n'y est pas (il faut
/// tout refaire).
pub fn remplacer_historique(texte: &str, relances: &[Value]) -> Option<String> {
    let i = texte.rfind(&format!("\n{TITRE_HISTORIQUE}\n"))?;
    Some(format!("{}{}", &texte[..=i], bloc_historique(relances)))
}

// ---------------------------------------------------------------------------------------------------------------
// L'index et client.py, à la racine des captures.

/// Le `LISEZMOI.md` de la racine des captures : les appels gardés, l'usage de `client.py`, les captures.
pub fn index(p: Plateforme, metas: &[Meta], fonctions: &[Fonction], racine: &Path) -> String {
    let mut l: Vec<String> = vec![];
    l.push("# ecran api — appels gardés et captures".into());
    l.push(String::new());
    l.push(format!(
        "Ce fichier ne contient aucune valeur. Chaque capture a son `{LISEZMOI}` (la carte de ses points d'entrée, ses \
         appels gardés, l'historique de ses relances) ; `{CLIENT}` fait des appels gardés en lecture des fonctions Python."
    ));
    l.push(String::new());
    l.push("## Appels gardés".into());
    l.push(String::new());
    if fonctions.is_empty() {
        l.push(format!(
            "Aucun : {} (le numéro vient de la carte d'une capture).",
            code(&format!("{} api garder NOM ID N [--param …]", p.ecran))
        ));
    } else {
        l.push("| appel | méthode | adresse modèle | capture | depuis Python |".into());
        l.push("|---|---|---|---|---|".into());
        for f in fonctions {
            let g = &f.garde;
            let capture = if metas.iter().any(|m| m.id == g.capture) {
                format!("[{0}]({0}/{LISEZMOI}) n° {1}", g.capture, g.numero)
            } else {
                format!("{} n° {} (EFFACÉE : à refaire)", cellule(&g.capture), g.numero)
            };
            let python = match (&f.python, f.exemple()) {
                (Ok(_), Some(ex)) => code(&ex),
                (Err(r), _) => r.texte().to_string(),
                _ => "—".into(),
            };
            l.push(format!(
                "| {} | {} | {} | {capture} | {} |",
                cellule(&g.nom),
                cellule(&g.methode),
                cellule(&g.modele),
                cellule(&python)
            ));
        }
        l.push(String::new());
        l.push(format!(
            "Relancer : {} ; hors GET/HEAD, --ecrire à CHAQUE relance, jamais sans Félix.",
            code(&format!("{} api relancer NOM [--param NOM=VALEUR]…", p.ecran))
        ));
    }

    l.push(String::new());
    l.push(format!("## {CLIENT}"));
    l.push(String::new());
    l.push(format!(
        "Une fonction par appel gardé en lecture sûre ; chacune passe par {} : STOP, réservation (rendue après \
         l'appel), politesse, verdict et journal s'appliquent comme à la commande. Ni identifiant, ni jeton, ni valeur \
         dedans ; il n'ouvre aucune connexion lui-même. Refait à chaque garder et oublier (et par `{} api dossier`).",
        code(&format!("{} api relancer NOM --json --rendre", p.ecran)),
        p.ecran
    ));
    let ex = fonctions.iter().find(|f| f.python.is_ok());
    let (nom, appel, option) = match ex {
        Some(f) => (
            f.python.clone().unwrap_or_default(),
            f.exemple().unwrap_or_default(),
            f.option(),
        ),
        None => ("NOM".into(), "NOM()".into(), String::new()),
    };
    l.push(String::new());
    l.push("```".into());
    l.push(format!("{} {}/{CLIENT} {nom}{option}", p.python, une_ligne(&racine.to_string_lossy())));
    l.push(String::new());
    l.push("import sys".into());
    l.push(format!("sys.path.insert(0, {})", chaine_py(&racine.to_string_lossy())));
    l.push(format!("from client import {nom}"));
    l.push(appel);
    l.push("```".into());
    l.push(String::new());
    l.push(
        "Erreurs (toutes des `ErreurEcran`, avec `.code`) : `Refus` (1, rien n'est parti), `NonConforme` (2, avec \
         `.verdict` et `.suite` ; `SessionPerdue`, `FormeChangee`, `Limite`, `Bloque`), `Stop` (3, Félix a la main), \
         `Reserve` (4, l'écran est à un autre agent). La variable `ECRAN` choisit la commande."
            .into(),
    );

    l.push(String::new());
    l.push("## Captures".into());
    l.push(String::new());
    if metas.is_empty() {
        l.push(format!("Aucune : {}.", code(&format!("{} api capturer [NOM]", p.ecran))));
    } else {
        l.push("| capture | nom | faite | par | échanges | points d'entrée |".into());
        l.push("|---|---|---|---|---|---|".into());
        for m in metas {
            l.push(format!(
                "| [{0}]({0}/{LISEZMOI}) | {1} | {2} | {3} | {4} | {5} |",
                m.id,
                cellule(&super::nom_ou_id(m)),
                cellule(&periode(m)),
                cellule(if m.par.is_empty() { "?" } else { &m.par }),
                m.echanges,
                m.points
            ));
        }
    }
    l.join("\n") + "\n"
}

/// Une chaîne Python entre guillemets (tout caractère de contrôle échappé : rien ne sort de la chaîne).
fn chaine_py(s: &str) -> String {
    format!("\"{}\"", echapper_py(s))
}

/// L'intérieur d'une chaîne Python : `\` et `"` échappés, contrôles en `\xNN` / `\uNNNN`.
fn echapper_py(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x100 && c.is_control() => o.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// Une docstring de fonction : chaque ligne échappée, indentée de 4.
fn docstring(lignes: &[String]) -> String {
    let mut o = String::from("    \"\"\"");
    for (i, x) in lignes.iter().enumerate() {
        if i > 0 {
            o.push('\n');
            if !x.is_empty() {
                o.push_str("    ");
            }
        }
        o.push_str(&echapper_py(x));
    }
    o.push_str(if lignes.len() > 1 { "\n    \"\"\"\n" } else { "\"\"\"\n" });
    o
}

/// Un commentaire Python d'une ligne (aucun saut de ligne ne s'y glisse).
fn commentaire(s: &str) -> String {
    format!("# {}\n", une_ligne(s))
}

/// Le module : docstring, imports, exceptions (`@ECRAN@` et `@PYTHON@` remplacés).
const CLIENT_DEBUT: &str = r#""""Les appels gardés d'« ecran api », en fonctions Python : une par appel gardé en lecture sûre.

Chaque fonction relance son appel par la commande `@ECRAN@ api relancer NOM --json --rendre` : c'est le navigateur de
l'agent qui interroge le site, avec SA session. Ce fichier ne contient ni identifiant, ni jeton, ni valeur, et n'ouvre
aucune connexion lui-même : STOP, réservation, politesse, verdict et journal s'appliquent comme à la commande, et la
réservation prise par l'appel est rendue après lui (--rendre).

    from client import NOM              # ce dossier dans sys.path
    NOM(param="…")                      # la réponse : JSON décodé, texte, ou octets (binaire)
    NOM(champs=["a.0.b"])               # les extraits (--champ) plutôt que la réponse entière

    @PYTHON@ client.py NOM --param …       # la même chose, la réponse en JSON sur la sortie

Un paramètre laissé à None prend la valeur gardée (`@ECRAN@ api garder … --param`), sinon celle de la capture.
Erreurs, toutes des ErreurEcran (`.code`, `.reponse`, `.suite`) : Refus (code 1, rien n'est parti), NonConforme
(code 2, avec `.verdict` ; ses filles SessionPerdue, FormeChangee, Limite, Bloque), Stop (code 3 : Félix a la main),
Reserve (code 4 : l'écran est à un autre agent). La variable ECRAN choisit la commande (« @ECRAN@ » par défaut).
Python 3.8 ou plus, bibliothèque standard seulement.
"""
import argparse
import base64
import json
import os
import subprocess
import sys

ECRAN = os.environ.get("ECRAN", "@ECRAN@")
DELAI_S = 180


class ErreurEcran(Exception):
    """Un appel qui n'a pas abouti : `code` (celui d'ecran), `reponse` (sa réponse JSON, ou None), `suite`."""

    def __init__(self, message, code, reponse=None, suite=None):
        Exception.__init__(self, message)
        self.code = code
        self.reponse = reponse
        self.suite = suite


class Refus(ErreurEcran):
    """Code 1 : refusé avant de partir (usage, garde-fou, ecran ou son service injoignable) ; rien n'est parti."""


class NonConforme(ErreurEcran):
    """Code 2 : pas la réponse attendue ; `verdict` (session_perdue, forme_changee…) et `suite` disent quoi faire."""

    def __init__(self, message, code=2, reponse=None, verdict=None, suite=None):
        ErreurEcran.__init__(self, message, code, reponse, suite)
        self.verdict = verdict


class SessionPerdue(NonConforme):
    """La session du site est tombée : se reconnecter dans le navigateur de l'agent, puis relancer."""


class FormeChangee(NonConforme):
    """Le site a changé la forme de sa réponse : refaire une capture, puis garder l'appel de nouveau."""


class Limite(NonConforme):
    """Le site limite les appels : relancer plus tard."""


class Bloque(NonConforme):
    """L'anti-robot du site s'est déclenché : aucun nouvel essai, le site est mis en pause."""


class Stop(ErreurEcran):
    """Code 3 : STOP, Félix a la main ; rien ne repart avant son « ecran reprendre »."""


class Reserve(ErreurEcran):
    """Code 4 : l'écran est réservé par un autre agent ; rien n'est parti."""


_PAR_VERDICT = {"session_perdue": SessionPerdue, "forme_changee": FormeChangee, "limite": Limite, "bloque": Bloque}
_PAR_CODE = {1: Refus, 3: Stop, 4: Reserve}

"#;

/// Les fonctions internes et la ligne de commande.
const CLIENT_FIN: &str = r#"

def _texte(valeur):
    if isinstance(valeur, str):
        return valeur
    return json.dumps(valeur, ensure_ascii=False)


def _resultat(donnees):
    if "extraits" in donnees:
        return donnees["extraits"]
    corps = donnees.get("corps") or ""
    if donnees.get("base64"):
        return base64.b64decode(corps)
    if "json" in (donnees.get("type") or "").lower():
        try:
            return json.loads(corps)
        except ValueError:
            pass
    return corps


def _motif(erreur):
    """Le motif d'un refus écrit sur l'erreur seulement (ligne de commande refusée, Windows, ancien outil) : sa
    dernière ligne « ✗ … », sinon sa dernière ligne, sans le « ✗ »."""
    lignes = [x.strip() for x in (erreur or "").splitlines() if x.strip()]
    ligne = ([x for x in lignes if x.startswith("✗")] or lignes or [""])[-1]
    return ligne.lstrip("✗").strip()


def _relancer(fonction, valeurs, champs):
    """`ecran api relancer NOM --json --rendre [--param VRAI_NOM=VALEUR]… [--champ C]…` : une liste d'arguments,
    jamais un shell ; l'agent (PILOTE_AGENT) est celui de l'environnement."""
    appel = APPELS[fonction]
    args = [ECRAN, "api", "relancer", appel["nom"], "--json", "--rendre"]
    for nom, valeur in valeurs.items():
        if valeur is not None:
            args += ["--param", appel["parametres"][nom] + "=" + _texte(valeur)]
    for champ in champs or ():
        args += ["--champ", champ]
    try:
        fini = subprocess.run(args, capture_output=True, encoding="utf-8", errors="replace", timeout=DELAI_S)
    except OSError as e:
        raise Refus("la commande « %s » ne se lance pas (%s) : rien n'est parti" % (ECRAN, e.strerror or e), 1) from None
    except subprocess.TimeoutExpired:
        raise NonConforme("ecran n'a pas répondu en %d s : l'appel est peut-être parti" % DELAI_S) from None
    try:
        reponse = json.loads(fini.stdout)
    except ValueError:
        reponse = None
    if isinstance(reponse, dict):
        message = reponse.get("resume") or ("ecran : code %d" % fini.returncode)
        donnees = reponse.get("donnees") or {}
        suite = reponse.get("suite")
        if fini.returncode == 0:
            return _resultat(donnees)
    else:
        reponse, donnees, suite = None, {}, None
        message = (fini.returncode and _motif(fini.stderr)) or "réponse illisible d'ecran (code %d)" % fini.returncode
    code = fini.returncode or 2
    if code == 2:
        verdict = donnees.get("verdict")
        raise _PAR_VERDICT.get(verdict, NonConforme)(message, 2, reponse, verdict, suite)
    if code == 3:
        message = "Félix a la main : " + message
    raise _PAR_CODE.get(code, ErreurEcran)(message, code, reponse, suite)


def _ecrire(flux, texte):
    try:
        flux.buffer.write(texte.encode("utf-8"))
        flux.flush()
    except AttributeError:
        flux.write(texte)


class _Analyse(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        _ecrire(sys.stderr, "✗ %s\n" % message)
        sys.exit(1)


def main(argv=None):
    p = _Analyse(prog="client.py", description="Les appels gardés d'« ecran api » : une sous-commande par appel, "
                 "la réponse en JSON sur la sortie, le code d'ecran en code de sortie.")
    sous = p.add_subparsers(dest="ecran_appel", metavar="APPEL")
    for fonction in sorted(APPELS):
        appel = APPELS[fonction]
        s = sous.add_parser(fonction, aliases=appel["alias"], help="relance l'appel gardé « %s »" % appel["nom"])
        for nom, vrai in appel["parametres"].items():
            s.add_argument("--" + nom, dest=nom, metavar="VALEUR", help="--param %s=…" % vrai.replace("%", "%%"))
        s.add_argument("--champ", dest="ecran_champs", action="append", metavar="CHEMIN", help="un extrait (répétable)")
        s.set_defaults(ecran_fonction=fonction)
    a = p.parse_args(argv)
    fonction = getattr(a, "ecran_fonction", None)
    if fonction is None:
        p.error("un appel parmi : %s" % (", ".join(sorted(APPELS)) or "aucun (garde d'abord un appel en lecture)"))
    valeurs = {nom: getattr(a, nom) for nom in APPELS[fonction]["parametres"]}
    try:
        r = _relancer(fonction, valeurs, a.ecran_champs)
    except ErreurEcran as e:
        _ecrire(sys.stderr, "✗ %s\n" % e)
        if e.suite:
            _ecrire(sys.stderr, "→ %s\n" % e.suite)
        return e.code
    if isinstance(r, bytes):
        sys.stdout.buffer.write(r)
        sys.stdout.flush()
    else:
        _ecrire(sys.stdout, json.dumps(r, ensure_ascii=False, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
"#;

/// `client.py` : une fonction par appel gardé en lecture sûre (un commentaire à la place des autres). L'en-tête porte
/// la date des captures d'où viennent les appels, jamais celle de la génération : le fichier ne change que si les
/// appels changent.
pub fn client_py(p: Plateforme, fonctions: &[Fonction], metas: &[Meta]) -> String {
    let mut o = String::new();
    o.push_str(&format!(
        "# Généré par « {} api » — ne pas modifier : refait à chaque garder/oublier (et par `{} api dossier`).\n",
        p.ecran, p.ecran
    ));
    let captures: BTreeSet<&str> = fonctions.iter().map(|f| f.garde.capture.as_str()).collect();
    if captures.is_empty() {
        o.push_str("# Aucun appel gardé.\n");
    } else {
        o.push_str(&format!("# {} appel(s) gardé(s), depuis la ou les captures :\n", fonctions.len()));
    }
    for id in captures {
        let quand = metas
            .iter()
            .find(|m| m.id == id)
            .map(|m| format!("capture faite {}", periode(m)))
            .unwrap_or_else(|| "capture effacée".into());
        o.push_str(&commentaire(&format!("  {id} ({quand})")));
    }
    o.push_str(&CLIENT_DEBUT.replace("@ECRAN@", p.ecran).replace("@PYTHON@", p.python));

    // La table : fonction → appel gardé, autres noms de sous-commande, paramètres (nom Python → vrai nom).
    o.push_str("# Les appels : le nom de la fonction → l'appel gardé, ses autres noms en ligne de commande, et ses\n");
    o.push_str("# paramètres (nom Python → vrai nom, celui de `--param`).\n");
    o.push_str("APPELS = {\n");
    for f in fonctions {
        let Ok(n) = &f.python else { continue };
        let alias: Vec<String> = f.alias.iter().map(|a| chaine_py(a)).collect();
        let params: Vec<String> =
            f.parametres.iter().map(|(py, vrai)| format!("{}: {}", chaine_py(py), chaine_py(vrai))).collect();
        o.push_str(&format!(
            "    {}: {{\"nom\": {}, \"alias\": [{}], \"parametres\": {{{}}}}},\n",
            chaine_py(n),
            chaine_py(&f.garde.nom),
            alias.join(", "),
            params.join(", ")
        ));
    }
    o.push_str("}\n");

    for f in fonctions {
        let g = &f.garde;
        o.push_str("\n\n");
        let n = match &f.python {
            Ok(n) => n,
            Err(r) => {
                o.push_str(&commentaire(&format!(
                    "{} — {} {} : {} — {}",
                    g.nom,
                    g.methode,
                    g.modele,
                    r.texte(),
                    r.commande(p, &g.nom)
                )));
                continue;
            }
        };
        let args: Vec<String> = f.parametres.iter().map(|(py, _)| format!("{py}=None")).collect();
        o.push_str(&format!("def {n}({}champs=None):\n", args.iter().map(|a| format!("{a}, ")).collect::<String>()));
        let mut doc = vec![format!(
            "{} {} — appel gardé « {} » (n° {} de la capture {}).",
            g.methode, g.modele, g.nom, g.numero, g.capture
        )];
        doc.push(String::new());
        if f.parametres.is_empty() {
            doc.push("Aucun paramètre.".into());
        } else {
            let noms: Vec<String> = f
                .parametres
                .iter()
                .map(|(py, vrai)| if py == vrai { py.clone() } else { format!("{py} ({vrai})") })
                .collect();
            doc.push(format!("Paramètres (None : la valeur gardée, sinon celle de la capture) : {}.", noms.join(", ")));
        }
        let gardes = g.noms();
        if !gardes.is_empty() {
            doc.push(format!("Paramètres gardés : {}.", gardes.join(", ")));
        }
        if !f.champs.is_empty() {
            doc.push(format!("Extraits par défaut : {}.", f.champs.join(", ")));
        }
        doc.push(format!("Réponse (forme) : {}.", f.forme.as_deref().unwrap_or("inconnue (capture illisible)")));
        doc.push("champs : une liste de chemins (--champ) ; la fonction rend alors les extraits.".into());
        o.push_str(&docstring(&doc));
        let valeurs: Vec<String> = f.parametres.iter().map(|(py, _)| format!("{}: {py}", chaine_py(py))).collect();
        o.push_str(&format!("    return _relancer({}, {{{}}}, champs)\n", chaine_py(n), valeurs.join(", ")));
    }
    o.push_str(CLIENT_FIN);
    o
}

// ---------------------------------------------------------------------------------------------------------------
// Lire les captures, écrire les fichiers.

/// Les fichiers d'un passage : (chemin, écrit — faux : déjà à jour).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ecrits {
    pub fichiers: Vec<(PathBuf, bool)>,
}

impl Ecrits {
    /// Le chemin d'un fichier du passage, par son nom (`LISEZMOI.md` d'une capture : le premier).
    pub fn chemin(&self, nom: &str) -> Option<&Path> {
        self.fichiers.iter().map(|(c, _)| c.as_path()).find(|c| c.file_name().is_some_and(|f| f == nom))
    }
}

/// Écrit `texte` (privé, d'un coup) s'il diffère de ce qui est déjà là ; vrai s'il a été écrit. Un échec ne laisse
/// pas de fichier temporaire.
fn ecrire_si_change(chemin: &Path, texte: &str) -> Result<bool, String> {
    if std::fs::read(chemin).ok().as_deref() == Some(texte.as_bytes()) {
        return Ok(false);
    }
    super::ecrire_prive(chemin, texte.as_bytes()).inspect_err(|_| {
        let _ = std::fs::remove_file(chemin.with_extension("tmp"));
    })?;
    Ok(true)
}

/// Les dernières lignes lisibles de `relances.ndjson` (dans l'ordre du fichier).
fn lire_relances(dossier: &Path) -> Vec<Value> {
    let texte = std::fs::read_to_string(dossier.join(HISTORIQUE)).unwrap_or_default();
    let v: Vec<Value> = texte
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(Value::is_object)
        .collect();
    let debut = v.len().saturating_sub(HISTORIQUE_MAX);
    v[debut..].to_vec()
}

/// Les extraits par défaut d'un appel gardé : le champ `champs` de son fichier, s'il y en a un.
fn champs_gardes(racine: &Path, nom: &str) -> Vec<String> {
    let Ok(chemin) = super::chemin_garde(racine, nom) else { return vec![] };
    std::fs::read(chemin)
        .ok()
        .and_then(|o| serde_json::from_slice::<Value>(&o).ok())
        .and_then(|v| {
            v.get("champs")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        })
        .unwrap_or_default()
}

/// Les fonctions des appels gardés, avec leurs extraits par défaut ; `formes` : la forme de la réponse de chacune,
/// relue dans sa capture (une capture à la fois, chacune lue une fois).
fn lire_fonctions(racine: &Path, metas: &[Meta], manuels: &[String], formes: bool) -> Vec<Fonction> {
    let mut fs = fonctions(&super::gardes(racine), manuels);
    let surveillances = super::surveillance::lire(racine).unwrap_or_default();
    for f in &mut fs {
        f.champs = champs_gardes(racine, &f.garde.nom);
        f.surveillance = surveillances.trouver(&f.garde.nom).map(|s| s.description());
    }
    if formes {
        let captures: BTreeSet<String> =
            fs.iter().filter(|f| f.python.is_ok()).map(|f| f.garde.capture.clone()).collect();
        for id in captures {
            let Some(m) = metas.iter().find(|m| m.id == id) else { continue };
            let Ok((_, ech, _)) = super::lire_har(racine, m) else { continue };
            for f in fs.iter_mut().filter(|f| f.garde.capture == id && f.python.is_ok()) {
                f.forme = ech
                    .iter()
                    .find(|x| x.numero == f.garde.numero && x.methode == f.garde.methode)
                    .map(forme_reponse);
            }
        }
    }
    fs
}

/// Un identifiant de capture tel qu'un dossier peut le porter (jamais un chemin lu dans une réponse).
pub(super) fn id_sur(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Refait le `LISEZMOI.md` de chacune des captures `ids` (identifiants EXACTS ; une capture absente est passée),
/// l'index, et `client.py` si `client` ou s'il manque.
fn refaire_tout(racine: &Path, p: Plateforme, manuels: &[String], ids: &[String], client: bool) -> Result<Ecrits, String> {
    let metas = super::metas(racine);
    let client = client || !racine.join(CLIENT).exists();
    let fs = lire_fonctions(racine, &metas, manuels, client);
    let mut e = Ecrits::default();
    let mut faits: BTreeSet<&str> = BTreeSet::new();
    for id in ids {
        let Some(m) = metas.iter().find(|m| &m.id == id) else { continue };
        if !faits.insert(m.id.as_str()) {
            continue;
        }
        let (m, ech, _) = super::lire_har(racine, m)?;
        let dossier = racine.join(&m.id);
        let chemin = dossier.join(LISEZMOI);
        let ecrit = ecrire_si_change(&chemin, &lisezmoi(p, &m, &ech, &fs, &lire_relances(&dossier)))?;
        e.fichiers.push((chemin, ecrit));
    }
    let chemin = racine.join(LISEZMOI);
    let ecrit = ecrire_si_change(&chemin, &index(p, &metas, &fs, racine))?;
    e.fichiers.push((chemin, ecrit));
    if client {
        let chemin = racine.join(CLIENT);
        let ecrit = ecrire_si_change(&chemin, &client_py(p, &fs, &metas))?;
        e.fichiers.push((chemin, ecrit));
    }
    Ok(e)
}

/// Après une relance : la section « historique » du `LISEZMOI.md` de la capture, refaite seule (sans relire la
/// capture) ; s'il n'y en a pas encore, tout le dossier.
fn refaire_historique(racine: &Path, p: Plateforme, manuels: &[String], id: &str) -> Result<Ecrits, String> {
    let dossier = racine.join(id);
    if !dossier.join("capture.har").is_file() {
        return Ok(Ecrits::default());
    }
    let chemin = dossier.join(LISEZMOI);
    let nouveau = std::fs::read_to_string(&chemin)
        .ok()
        .and_then(|t| remplacer_historique(&t, &lire_relances(&dossier)));
    match nouveau {
        Some(t) => {
            let ecrit = ecrire_si_change(&chemin, &t)?;
            Ok(Ecrits { fichiers: vec![(chemin, ecrit)] })
        }
        None => refaire_tout(racine, p, manuels, &[id.to_string()], false),
    }
}

/// Les captures dont le `LISEZMOI.md` montre l'appel gardé `nom` (`garder --remplacer` peut l'avoir changé de
/// capture : l'ancienne ne doit plus le montrer).
fn captures_qui_citent(racine: &Path, nom: &str) -> Vec<String> {
    let titre = format!("### {} — ", nom.to_lowercase());
    super::metas(racine)
        .into_iter()
        .filter(|m| {
            std::fs::read_to_string(racine.join(&m.id).join(LISEZMOI))
                .is_ok_and(|t| t.lines().any(|l| l.to_lowercase().starts_with(&titre)))
        })
        .map(|m| m.id)
        .collect()
}

/// Le dossier de la capture manque, ou il est plus vieux que la capture (une capture arrêtée d'elle-même s'écrit
/// sans la commande).
fn perime(racine: &Path, id: &str) -> bool {
    let dossier = racine.join(id);
    let date = |n: &str| std::fs::metadata(dossier.join(n)).and_then(|m| m.modified()).ok();
    match (date("capture.har"), date(LISEZMOI)) {
        (Some(_), None) => true,
        (Some(har), Some(l)) => l < har,
        (None, _) => false,
    }
}

/// `ecran api dossier [ID]` : refait le dossier lisible de la capture (la plus récente sans motif), l'index et
/// `client.py`. Rend la capture et les fichiers.
pub fn refaire(racine: &Path, p: Plateforme, manuels: &[String], motif: Option<&str>) -> Result<(Meta, Ecrits), String> {
    let metas = super::metas(racine);
    let m = match super::motif_utile(motif) {
        None => metas.first().ok_or_else(|| "aucune capture".to_string())?,
        Some(x) => super::resoudre(&metas, x)?,
    }
    .clone();
    let e = refaire_tout(racine, p, manuels, std::slice::from_ref(&m.id), true)?;
    Ok((m, e))
}

/// Après une réponse du service à `ecran api QUOI` (`reussi` : son code 0 ; `donnees` : ce qu'il a rendu) : ce qui
/// est à refaire, et le passage. `None` : rien à faire.
/// - `arreter` : le dossier de la capture écrite, l'index (et `client.py` s'il manque) ;
/// - `garder`, `oublier` : le dossier de la capture de l'appel (et de celles qui le montraient encore), l'index,
///   `client.py` ;
/// - `appeler`, `relancer` (réussi ou non : la relance est à l'historique) : l'historique de la capture ;
/// - `voir` : le dossier de la capture s'il manque ou est plus vieux qu'elle.
pub fn apres(
    racine: &Path,
    p: Plateforme,
    manuels: &[String],
    quoi: &str,
    reussi: bool,
    donnees: &Value,
) -> Option<Result<Ecrits, String>> {
    let id_de = |v: &Value| v.as_str().filter(|x| id_sur(x)).map(String::from);
    match quoi {
        "arreter" if reussi => {
            let id = id_de(&donnees["id"])?;
            Some(refaire_tout(racine, p, manuels, &[id], false))
        }
        "garder" | "oublier" if reussi => {
            let (id, nom) = if quoi == "garder" {
                (id_de(&donnees["appel"]["capture"])?, donnees["appel"]["nom"].as_str()?)
            } else {
                (id_de(&donnees["capture"])?, donnees["oublie"].as_str()?)
            };
            let mut ids = vec![id];
            ids.extend(captures_qui_citent(racine, nom));
            Some(refaire_tout(racine, p, manuels, &ids, true))
        }
        "appeler" | "relancer" => {
            let id = id_de(&donnees["capture"])?;
            Some(refaire_historique(racine, p, manuels, &id))
        }
        "voir" if reussi && donnees["en_cours"].as_bool() != Some(true) => {
            let id = id_de(&donnees["capture"]).or_else(|| id_de(&donnees["capture"]["id"]))?;
            perime(racine, &id).then(|| refaire_tout(racine, p, manuels, &[id], false))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// L'astuce après une navigation (lot L9) : un appel gardé existe pour ce site.

/// Lectures sûres nommées par l'astuce, au plus (les autres : `api liste`).
const ASTUCE_MAX: usize = 3;

/// Après `aller URL`, `onglet nouveau URL` ou `navigateur ouvrir URL` (l'adresse RELUE de la page) : la suite qui dit
/// qu'un appel gardé part de la même origine (« un appel gardé existe pour ce site : produits (`ecran api relancer
/// produits`) »), pour que l'agent prenne le raccourci plutôt que de cliquer. Rien n'est rejoué ; seuls les NOMS des
/// appels gardés sont dits, jamais une valeur ni une adresse. `None` : aucun appel gardé de ce site.
///
/// `sans_valeurs` : les sites (motifs de [`super::sites`]) dont les valeurs ne vont pas au lecteur de la réponse (des
/// données personnelles lues par un agent en ligne) ; pour leurs appels, l'astuce ne donne JAMAIS la commande nue,
/// qui écrirait la réponse sur sa sortie, mais `--vers DOSSIER` (un fichier sur le poste).
pub fn astuce(p: Plateforme, racine: &Path, url: &str, sans_valeurs: &[String]) -> Option<String> {
    astuce_pour(p, &super::gardes(racine), url, sans_valeurs)
}

/// L'appel gardé relève-t-il d'un des motifs ? Jugé sur l'origine de sa page ET sur son adresse modèle (une API sur un
/// autre hôte que sa page).
fn garde_sur(g: &Garde, motifs: &[String]) -> bool {
    !motifs.is_empty()
        && (super::sites::correspond(&format!("{}/", g.origine), motifs) || super::sites::correspond(&g.modele, motifs))
}

/// [`astuce`] sur des appels gardés donnés. Les lectures sûres ont leur commande (3 au plus) ; une écriture, un GET
/// qui agit ne sont que comptés (`api liste`), jamais montrés avec une commande à lancer.
pub fn astuce_pour(p: Plateforme, gardes: &[Garde], url: &str, sans_valeurs: &[String]) -> Option<String> {
    let (o, _, _) = super::decouper(url);
    let o = o.to_lowercase();
    if !(o.starts_with("http://") || o.starts_with("https://")) {
        return None;
    }
    let meme: Vec<&Garde> = gardes
        .iter()
        .filter(|g| super::origine(&g.origine).trim_end_matches('/') == o.trim_end_matches('/'))
        .collect();
    if meme.is_empty() {
        return None;
    }
    let (lectures, autres): (Vec<&&Garde>, Vec<&&Garde>) =
        meme.iter().partition(|g| lecture_sure(&g.methode, &g.modele));
    let mut morceaux: Vec<String> = lectures
        .iter()
        .take(ASTUCE_MAX)
        .map(|g| {
            if garde_sur(g, sans_valeurs) {
                format!(
                    "{} (`{} api relancer {} --vers DOSSIER` : données personnelles, rangées dans un fichier du poste, \
                     jamais sur ta sortie)",
                    g.nom, p.ecran, g.nom
                )
            } else {
                format!("{} (`{} api relancer {}`)", g.nom, p.ecran, g.nom)
            }
        })
        .collect();
    let restent = lectures.len().saturating_sub(ASTUCE_MAX);
    if restent > 0 {
        morceaux.push(format!("et {restent} autre(s)"));
    }
    if !autres.is_empty() {
        morceaux.push(format!(
            "{} écriture(s) gardée(s), jamais relancée(s) sans accord",
            autres.len()
        ));
    }
    let tete = if meme.len() == 1 {
        "un appel gardé existe pour ce site"
    } else {
        "des appels gardés existent pour ce site"
    };
    let liste = if restent > 0 || !autres.is_empty() {
        format!(" — `{} api liste`", p.ecran)
    } else {
        String::new()
    };
    Some(format!("{tete} : {}{liste} ; rien n'est rejoué tout seul", morceaux.join(", ")))
}

/// La suite d'une enveloppe, augmentée de l'astuce (`suite ; astuce`).
pub fn suite_avec_astuce(suite: Option<String>, astuce: String) -> String {
    match suite.filter(|s| !s.trim().is_empty()) {
        Some(s) => format!("{s} ; {astuce}"),
        None => astuce,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CIP: &str = "3400935955838";
    const PRODUIT: &str = "Doliprane 1000 mg";
    const JETON: &str = "jeton-csrf-essai-42";
    const COOKIE: &str = "sess-essai-7f3a9c";
    const GARDEE: &str = "ibuprofene-gardee";
    const COURRIEL: &str = "jean.dupont@exemple.fr";

    fn echange(numero: usize, methode: &str, url: &str) -> Echange {
        Echange {
            numero,
            genre: "fetch".into(),
            methode: methode.into(),
            url: url.into(),
            document: "https://www.exemple.fr/catalogue".into(),
            statut: Some(200),
            mime: "application/json".into(),
            ..Default::default()
        }
    }

    /// Une capture PIÉGÉE : des valeurs partout (requêtes, en-têtes, corps, réponses, une clé qui est un code, une
    /// autre qui est une adresse électronique), et un appel gardé avec une valeur.
    fn piege() -> (Meta, Vec<Echange>, Vec<Garde>) {
        let m = Meta {
            id: "20261203-214500-boutique".into(),
            nom: "boutique".into(),
            par: "claude".into(),
            port: 9225,
            profil: "pilote".into(),
            debut_local: "2026-12-03T21:45:00".into(),
            fin_local: "2026-12-03T21:52:10".into(),
            arret: "demandé".into(),
            ..Default::default()
        };
        let mut page = echange(1, "GET", "https://www.exemple.fr/catalogue?recherche=doliprane");
        page.genre = "document".into();
        page.mime = "text/html".into();
        page.reponse = Some(format!("<html><title>{PRODUIT}</title></html>"));
        let mut get = echange(2, "GET", "https://www.exemple.fr/api/produits/123456?q=doliprane&page=1&token=abc");
        get.entetes = vec![("X-CSRF-Token".into(), JETON.into()), ("Cookie".into(), format!("session={COOKIE}"))];
        get.reponse = Some(
            json!({"resultats": [{"cip": CIP, "nom": PRODUIT, "prix": 2.18, "dispo": true}], "total": 1,
                "par_cip": {CIP: {"stock": 12}}, "partages": {COURRIEL: {"droit": "droit-total-essai"}}})
            .to_string(),
        );
        let mut post = echange(3, "POST", "https://www.exemple.fr/api/panier");
        post.entetes = vec![("Content-Type".into(), "application/json".into()), ("X-CSRF-Token".into(), JETON.into())];
        post.corps = Some(json!({"cip": CIP, "quantite": 4321}).to_string());
        post.reponse = Some(json!({"lignes": 9876}).to_string());
        let mut sortir = echange(4, "GET", "https://www.exemple.fr/compte/logout?retour=accueil");
        sortir.reponse = Some("{}".into());
        let ech = vec![page, get, post, sortir];
        let g = |nom: &str, n: usize, params: Vec<(String, String)>| {
            let x = &ech[n - 1];
            Garde {
                nom: nom.into(),
                capture: m.id.clone(),
                numero: n,
                methode: x.methode.clone(),
                modele: super::super::adresse_montrable(&x.url, false),
                origine: "https://www.exemple.fr".into(),
                parametres: params,
                par: "claude".into(),
                garde_le: "2026-12-03T22:00:00".into(),
                champs: vec![],
                profil: String::new(),
            }
        };
        let gardes = vec![
            g("produits", 2, vec![("q".into(), GARDEE.into())]),
            g("panier", 3, vec![("quantite".into(), "4321".into())]),
            g("sortir", 4, vec![]),
        ];
        (m, ech, gardes)
    }

    /// Les feuilles (4 caractères ou plus) des réponses, des corps, des en-têtes, des requêtes et des paramètres
    /// gardés : aucune ne doit paraître.
    fn feuilles_piegees(ech: &[Echange], gardes: &[Garde]) -> Vec<String> {
        fn feuilles(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(o) => o.values().for_each(|x| feuilles(x, out)),
                Value::Array(a) => a.iter().for_each(|x| feuilles(x, out)),
                Value::String(s) => out.push(s.clone()),
                Value::Number(n) => out.push(n.to_string()),
                _ => {}
            }
        }
        let mut v = vec![PRODUIT.to_string(), CIP.into(), JETON.into(), COOKIE.into(), COURRIEL.into(), "dupont".into()];
        for e in ech {
            for t in e.reponse.iter().chain(e.corps.iter()) {
                if let Ok(j) = serde_json::from_str::<Value>(t) {
                    feuilles(&j, &mut v);
                }
            }
            v.extend(e.entetes.iter().filter(|(k, _)| k != "Content-Type").map(|(_, x)| x.clone()));
            let (_, _, q) = super::super::decouper(&e.url);
            v.extend(super::super::paires(&q).into_iter().map(|(_, x)| x));
        }
        for g in gardes {
            v.extend(g.parametres.iter().map(|(_, x)| x.clone()));
        }
        v.retain(|x| x.chars().count() >= 4);
        v
    }

    #[test]
    fn balayage_aucune_valeur_dans_les_fichiers() {
        let (m, ech, gardes) = piege();
        let mut fs = fonctions(&gardes, &[]);
        for f in &mut fs {
            f.forme = ech.iter().find(|x| x.numero == f.garde.numero).map(forme_reponse);
        }
        let relances = vec![json!({"ts": "2026-12-03T22:10:00", "par": "claude", "appel": "produits", "numero": 2,
            "methode": "GET", "params": ["q"], "verdict": "conforme", "statut": 200, "octets": 3412, "ms": 182,
            "onglet_ouvert": false})];
        let textes = [
            lisezmoi(LINUX, &m, &ech, &fs, &relances),
            index(LINUX, std::slice::from_ref(&m), &fs, Path::new("/r/api")),
            client_py(LINUX, &fs, std::slice::from_ref(&m)),
            client_py(WINDOWS, &fs, std::slice::from_ref(&m)),
        ];
        let pieges = feuilles_piegees(&ech, &gardes);
        assert!(pieges.contains(&GARDEE.to_string()) && pieges.contains(&"2.18".to_string()), "{pieges:?}");
        for t in &textes {
            for x in &pieges {
                assert!(!t.contains(x.as_str()), "« {x} » paraît :\n{t}");
            }
            assert!(!t.to_lowercase().contains("doliprane"), "{t}");
        }
        // Ce qui doit y être, en revanche : la carte, sans valeur.
        let l = &textes[0];
        assert!(l.starts_with("# Capture « boutique » (20261203-214500-boutique)\n"), "{l}");
        assert!(l.contains("Faite le 03/12/2026 de 21:45 à 21:52 par claude, navigateur 9225 (profil pilote) · 4 échange(s) · 4 point(s) d'entrée"), "{l}");
        assert!(l.contains("| 2 | GET | https://www.exemple.fr/api/produits/{chemin.3} | q, page, token, chemin.3 | 200 · JSON {"), "{l}");
        assert!(l.contains("JSON {par_cip: {‹clé›: {stock: nombre}}, partages: {‹clé›: {droit: texte}}, resultats: [{cip: texte, dispo: booléen, nom: texte, prix: nombre}], total: nombre}"), "{l}");
        assert!(l.contains("### produits — GET https://www.exemple.fr/api/produits/{chemin.3}?q=…&page=…&token=…"), "{l}");
        assert!(l.contains("`ecran api relancer produits [--param q=…] [--param page=…] [--param chemin.3=…]`"), "le jeton n'est pas un paramètre à donner : {l}");
        assert!(l.contains("paramètres gardés : q (noms seulement)"), "{l}");
        assert!(l.contains("`from client import produits` puis `produits(q=\"…\")`, ou `python3 client.py produits --q …`"), "{l}");
        assert!(l.contains("`ecran api relancer panier [--param cip=…] [--param quantite=…] --ecrire`"), "{l}");
        assert!(l.contains("### sortir — GET") && l.contains("pas une lecture sûre"), "{l}");
        assert!(l.contains("- `ecran api garder NOM 20261203-214500-boutique 1` — GET https://www.exemple.fr/catalogue — une page"), "{l}");
        assert!(l.contains("| 03/12 22:10 | produits | claude | conforme | 200 | 3412 | 182 |"), "{l}");
        let c = &textes[2];
        assert!(c.contains("ECRAN = os.environ.get(\"ECRAN\", \"ecran\")"), "{c}");
        assert!(textes[3].contains("ECRAN = os.environ.get(\"ECRAN\", \"ecran.exe\")"));
        assert!(c.contains("def produits(q=None, page=None, chemin_3=None, champs=None):"), "{c}");
        assert!(c.contains("\"produits\": {\"nom\": \"produits\", \"alias\": [], \"parametres\": {\"q\": \"q\", \"page\": \"page\", \"chemin_3\": \"chemin.3\"}},"), "{c}");
        assert!(c.contains("# panier — POST https://www.exemple.fr/api/panier : écriture, non générée — `ecran api relancer panier --ecrire`, jamais sans Félix"), "{c}");
        assert!(!c.contains("def panier") && !c.contains("def sortir"), "{c}");
        assert!(c.contains("# Généré par « ecran api »") && c.contains("20261203-214500-boutique (capture faite le 03/12/2026 de 21:45 à 21:52)"), "{c}");
        // Aucun accès réseau : le module n'importe que la bibliothèque standard, sans rien qui ouvre une connexion.
        for mot in ["urllib", "http.client", "requests", "socket"] {
            assert!(!c.contains(mot), "{mot}");
        }
        let imports: Vec<&str> = c.lines().filter(|l| l.starts_with("import ") || l.starts_with("from ")).collect();
        assert_eq!(imports, ["import argparse", "import base64", "import json", "import os", "import subprocess", "import sys"]);
        assert!(!c.contains("shell=") && !c.contains("env="), "jamais de shell ; l'environnement (PILOTE_AGENT compris) tel quel");
    }

    #[test]
    fn noms_de_fonctions_assainis_reserves_et_doublons() {
        let g = |nom: &str| Garde {
            nom: nom.into(),
            methode: "GET".into(),
            modele: "https://exemple.fr/api/x".into(),
            origine: "https://exemple.fr".into(),
            capture: "20261203-214500".into(),
            ..Default::default()
        };
        let fs = fonctions(&[g("Mes-Colis"), g("mes_colis"), g("json"), g("2fa"), g("_prive"), g("class"), g("print")], &[]);
        let noms: Vec<(String, String, Vec<String>)> =
            fs.iter().map(|f| (f.garde.nom.clone(), f.python.clone().unwrap(), f.alias.clone())).collect();
        assert_eq!(
            noms,
            vec![
                ("2fa".into(), "appel_2fa".into(), vec!["2fa".into()]),
                ("_prive".into(), "appel__prive".into(), vec!["_prive".into()]),
                ("class".into(), "class_".into(), vec!["class".into()]),
                ("json".into(), "json_".into(), vec!["json".into()]),
                ("Mes-Colis".into(), "mes_colis".into(), vec!["Mes-Colis".into()]),
                ("mes_colis".into(), "mes_colis_2".into(), vec![]),
                ("print".into(), "print_".into(), vec!["print".into()]),
            ],
            "le second « mes_colis » ne prend pas un nom déjà pris comme autre nom"
        );
    }

    #[test]
    fn table_des_parametres_vers_leur_vrai_nom() {
        let g = Garde {
            nom: "x".into(),
            methode: "GET".into(),
            modele: "https://exemple.fr/api/a/{chemin.3}/b?a.b.0.c=…&a_b_0_c=…&prénom=…&class=…&champs=…&help=…&9z=…&access_token=…&_t=…"
                .into(),
            origine: "https://exemple.fr".into(),
            ..Default::default()
        };
        let f = &fonctions(&[g], &[])[0];
        let p: Vec<(&str, &str)> = f.parametres.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(
            p,
            vec![
                ("a_b_0_c", "a.b.0.c"),
                ("a_b_0_c_2", "a_b_0_c"),
                ("prenom", "prénom"),
                ("class_", "class"),
                ("champs_", "champs"),
                ("help_", "help"),
                ("p_9z", "9z"),
                ("p__t", "_t"),
                ("chemin_3", "chemin.3"),
            ],
            "le jeton (nom secret) ne se donne pas"
        );
        let c = client_py(LINUX, std::slice::from_ref(f), &[]);
        assert!(c.contains("def x(a_b_0_c=None, a_b_0_c_2=None, prenom=None, class_=None, champs_=None, help_=None, p_9z=None, p__t=None, chemin_3=None, champs=None):"), "{c}");
        assert!(c.contains("\"prenom\": \"prénom\"") && c.contains("\"chemin_3\": \"chemin.3\""), "{c}");
        assert!(c.contains("Paramètres (None : la valeur gardée, sinon celle de la capture) : a_b_0_c (a.b.0.c),"), "{c}");
    }

    #[test]
    fn barre_echappee_et_rien_ne_sort_d_une_ligne() {
        assert_eq!(cellule("a|b\nc"), "a\\|b c");
        assert_eq!(code("a`b\n"), "`a'b `");
        let (m, mut ech, _) = piege();
        ech[1].url = "https://www.exemple.fr/api/x?a%7Cb=1&c%0Ad=2".into();
        let l = lisezmoi(LINUX, &m, &ech, &[], &[]);
        let ligne = l.lines().find(|x| x.starts_with("| 2 |")).expect("ligne du point");
        assert!(ligne.contains("| a\\|b, c d |"), "{ligne}");
        // Dans client.py : un nom piégé ne sort ni d'un commentaire ni d'une chaîne.
        let g = Garde {
            nom: "ecrire".into(),
            methode: "POST".into(),
            modele: "https://exemple.fr/api?x\nimport os=…".into(),
            capture: m.id.clone(),
            ..Default::default()
        };
        let lit = Garde { nom: "lire".into(), methode: "GET".into(), modele: "https://exemple.fr/api?\"\"\"\n\\=…".into(), ..g.clone() };
        let c = client_py(LINUX, &fonctions(&[g, lit], &[]), std::slice::from_ref(&m));
        assert!(!c.lines().any(|l| l.starts_with("import os=")), "{c}");
        assert!(c.contains("# ecrire — POST https://exemple.fr/api?x import os=… :"), "{c}");
        assert!(c.contains("https://exemple.fr/api?\\\"\\\"\\\"\\n\\\\=…"), "{c}");
        assert!(c.contains("def lire(p______=None, champs=None):"), "{c}");
        assert!(c.contains("\"p______\": \"\\\"\\\"\\\"\\n\\\\\""), "{c}");
    }

    /// Une clé n'est montrée que si elle a l'allure d'un nom de champ : `@` en tête seulement (`@id`, `@odata.type`),
    /// jamais une adresse électronique ni un code.
    #[test]
    fn cles_montrables() {
        for k in ["@id", "@odata.context", "$ref", "_t", "nom", "a.b", "x-total", "ns:type", "total2"] {
            assert!(cle_montrable(k), "{k}");
        }
        for k in ["jean.dupont@exemple.fr", "a@b", "nom@", "@id@x", "3400935955838", "2026-12-03", "Jean Dupont", "é", ""] {
            assert!(!cle_montrable(k), "{k}");
        }
        let v = json!({"partages": {"jean.dupont@exemple.fr": {"droit": "x"}, "marie@exemple.fr": {"droit": "y"}}, "@id": "z"});
        assert_eq!(forme_sure(&v, 0), "{@id: texte, partages: {‹clé›: {droit: texte}}}");
    }

    #[test]
    fn lectures_sures() {
        for (m, u) in [
            ("GET", "https://s.fr/api/produits?q=…"),
            ("GET", "https://s.fr/api/paiements?mois=2026-11"),
            ("GET", "https://s.fr/api/commandes/{chemin.3}"),
            ("HEAD", "https://s.fr/api/address"),
            ("get", "https://s.fr/"),
        ] {
            assert!(lecture_sure(m, u), "{m} {u}");
        }
        for (m, u) in [
            ("POST", "https://s.fr/api/produits"),
            ("OPTIONS", "https://s.fr/api/produits"),
            ("GET", "https://s.fr/logout"),
            ("GET", "https://s.fr/compte/doLogout"),
            ("GET", "https://s.fr/sign-out"),
            ("GET", "https://s.fr/api/d%C3%A9connexion"),
            ("GET", "https://s.fr/panier/ajouter?cip=1"),
            ("GET", "https://s.fr/commande/valider"),
            ("GET", "https://s.fr/api/x?action=liste"),
            ("GET", "https://s.fr/api/x?OP=1"),
            ("GET", "https://s.fr/api/x?delete=1"),
            ("GET", "https://s.fr/Paiement/Payer"),
            ("GET", "https://s.fr/form/submit"),
            ("GET", "https://s.fr/signoff"),
            // Une valeur à l'allure d'une action se juge aussi (une adresse modèle n'en porte pas).
            ("GET", "https://s.fr/api/produits?q=supprimer"),
        ] {
            assert!(!lecture_sure(m, u), "{m} {u}");
        }
    }

    #[test]
    fn site_manuel_sans_fonction() {
        let g = Garde {
            nom: "releve".into(),
            methode: "GET".into(),
            modele: "https://www.banque.example/api/releve".into(),
            origine: "https://www.banque.example".into(),
            ..Default::default()
        };
        let fs = fonctions(std::slice::from_ref(&g), &["banque.example".into()]);
        assert_eq!(fs[0].python, Err(Raison::Manuel));
        let c = client_py(LINUX, &fs, &[]);
        assert!(c.contains("# releve — GET https://www.banque.example/api/releve : site à relancer à la main seulement, non généré — `ecran api relancer releve`, à la main"), "{c}");
        assert!(fonctions(&[g], &[])[0].python.is_ok());
    }

    #[test]
    fn historique_refait_seul() {
        let (m, ech, gardes) = piege();
        let fs = fonctions(&gardes, &[]);
        let avant = lisezmoi(LINUX, &m, &ech, &fs, &[]);
        assert!(avant.ends_with("## Historique des relances (20 dernières)\n\nAucune relance notée.\n"), "{avant}");
        let r: Vec<Value> = (0..25)
            .map(|i| json!({"ts": format!("2026-12-04T09:{i:02}:00"), "par": "script", "appel": null, "numero": 2,
                "verdict": "session_perdue", "statut": 401, "octets": 10, "ms": 5}))
            .collect();
        let apres = remplacer_historique(&avant, &r).expect("section trouvée");
        assert_eq!(apres, lisezmoi(LINUX, &m, &ech, &fs, &r), "le même texte que tout refaire");
        let lignes: Vec<&str> = apres.lines().filter(|l| l.starts_with("| 04/12")).collect();
        assert_eq!(lignes.len(), 20);
        assert_eq!(lignes[0], "| 04/12 09:24 | n° 2 | script | session_perdue | 401 | 10 | 5 |", "la plus récente d'abord");
        assert!(remplacer_historique("# autre chose\n", &r).is_none());
    }

    /// Écrire : privé, d'un coup, réécrit seulement s'il change ; l'historique seul après une relance ; `voir` refait
    /// un dossier manquant ou plus vieux que la capture ; `garder --remplacer` retire l'appel de l'ancienne capture.
    #[test]
    fn ecrire_le_dossier() {
        let d = std::env::temp_dir().join(format!("ecran-api-dossier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (m, ech, gardes) = piege();
        super::super::ecrire(&d.join(&m.id), &m, &ech).unwrap();

        // Après arreter : le dossier de la capture, l'index, client.py (qui manquait).
        let e = apres(&d, LINUX, &[], "arreter", true, &json!({"id": m.id})).unwrap().unwrap();
        let noms: Vec<String> = e.fichiers.iter().map(|(c, _)| c.strip_prefix(&d).unwrap().display().to_string()).collect();
        assert_eq!(noms, [format!("{}/LISEZMOI.md", m.id), "LISEZMOI.md".into(), "client.py".into()]);
        assert!(e.fichiers.iter().all(|(_, ecrit)| *ecrit));
        #[cfg(unix)]
        for (c, _) in &e.fichiers {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(c).unwrap().permissions().mode() & 0o777, 0o600, "{}", c.display());
        }
        assert!(std::fs::read_dir(&d).unwrap().chain(std::fs::read_dir(d.join(&m.id)).unwrap()).all(|f| {
            f.unwrap().path().extension().is_none_or(|x| x != "tmp")
        }));
        // Rien n'a changé : rien n'est réécrit.
        let e = apres(&d, LINUX, &[], "arreter", true, &json!({"id": m.id})).unwrap().unwrap();
        assert!(e.fichiers.iter().all(|(_, ecrit)| !*ecrit), "{e:?}");

        // Après garder : la section de l'appel, la fonction.
        super::super::ecrire_garde(&d, &gardes[0], false).unwrap();
        let e = apres(&d, LINUX, &[], "garder", true, &json!({"appel": {"nom": "produits", "capture": m.id}})).unwrap().unwrap();
        assert_eq!(e.fichiers.len(), 3);
        let l = std::fs::read_to_string(d.join(&m.id).join(LISEZMOI)).unwrap();
        assert!(l.contains("### produits — GET"), "{l}");
        let c = std::fs::read_to_string(d.join(CLIENT)).unwrap();
        assert!(c.contains("def produits(") && c.contains("Réponse (forme) : 200 · JSON {par_cip"), "{c}");
        assert!(!c.contains(GARDEE));
        // Lot L5 : la section de l'appel dit comment le surveiller, puis sa surveillance (sans état ni valeur).
        assert!(l.contains("- le surveiller : `ecran api surveiller produits --toutes 1h"), "{l}");
        let mut f = super::super::surveillance::Fichier::default();
        f.surveillances.push(super::super::surveillance::Surveillance {
            nom: "produits".into(),
            rythme: super::super::surveillance::Rythme::Toutes { toutes_min: 60 },
            heures: Some([8, 20]),
            etiquette: Some("stock".into()),
            params: vec![("q".into(), GARDEE.into())],
            ..Default::default()
        });
        super::super::surveillance::ecrire(&d, &f).unwrap();
        refaire(&d, LINUX, &[], Some(&m.id)).unwrap();
        let l = std::fs::read_to_string(d.join(&m.id).join(LISEZMOI)).unwrap();
        assert!(
            l.contains("- surveillé : toutes les 1 h de 8 h à 20 h · notifiée quand la réponse change (« Surveillance stock ») — `ecran api surveillances`"),
            "{l}"
        );
        assert!(!l.contains(GARDEE), "jamais la valeur d'un paramètre de la surveillance");
        std::fs::remove_file(d.join(super::super::surveillance::FICHIER)).unwrap();

        // Après une relance : l'historique seul.
        std::fs::write(d.join(&m.id).join(HISTORIQUE), "{\"ts\":\"2026-12-04T09:00:00\",\"par\":\"claude\",\"appel\":\"produits\",\"numero\":2,\"verdict\":\"conforme\",\"statut\":200,\"octets\":3,\"ms\":4}\nillisible\n").unwrap();
        let e = apres(&d, LINUX, &[], "relancer", false, &json!({"capture": m.id})).unwrap().unwrap();
        assert_eq!(e.fichiers.len(), 1);
        assert!(std::fs::read_to_string(d.join(&m.id).join(LISEZMOI)).unwrap().contains("| 04/12 09:00 | produits | claude | conforme | 200 | 3 | 4 |"));
        // Une réponse qui désigne un chemin n'est jamais suivie.
        assert!(apres(&d, LINUX, &[], "relancer", true, &json!({"capture": "../x"})).is_none());

        // voir : rien si le dossier est à jour ; refait s'il manque.
        assert!(apres(&d, LINUX, &[], "voir", true, &json!({"capture": {"id": m.id}, "en_cours": false})).is_none());
        std::fs::remove_file(d.join(&m.id).join(LISEZMOI)).unwrap();
        assert!(apres(&d, LINUX, &[], "voir", true, &json!({"capture": {"id": m.id}, "en_cours": true})).is_none());
        let e = apres(&d, LINUX, &[], "voir", true, &json!({"capture": m.id, "numero": 2})).unwrap().unwrap();
        assert!(e.fichiers[0].1 && d.join(&m.id).join(LISEZMOI).exists());

        // garder --remplacer vers une autre capture : l'ancienne ne montre plus l'appel.
        let m2 = Meta { id: "20261204-090000-boutique".into(), debut: 5.0, ..m.clone() };
        super::super::ecrire(&d.join(&m2.id), &m2, &ech).unwrap();
        let g2 = Garde { capture: m2.id.clone(), ..gardes[0].clone() };
        super::super::ecrire_garde(&d, &g2, true).unwrap();
        let e = apres(&d, LINUX, &[], "garder", true, &json!({"appel": {"nom": "produits", "capture": m2.id}})).unwrap().unwrap();
        assert_eq!(e.fichiers.len(), 4, "les deux captures, l'index, client.py : {e:?}");
        assert!(!std::fs::read_to_string(d.join(&m.id).join(LISEZMOI)).unwrap().contains("### produits"));
        assert!(std::fs::read_to_string(d.join(&m2.id).join(LISEZMOI)).unwrap().contains("### produits"));

        // oublier : la fonction disparaît, le point revient dans « garder un autre point ».
        super::super::oublier(&d, "produits").unwrap();
        apres(&d, LINUX, &[], "oublier", true, &json!({"oublie": "produits", "capture": m2.id})).unwrap().unwrap();
        assert!(!std::fs::read_to_string(d.join(CLIENT)).unwrap().contains("def produits("));
        let l = std::fs::read_to_string(d.join(&m2.id).join(LISEZMOI)).unwrap();
        assert!(l.contains(&format!("`ecran api garder NOM {} 2` — GET", m2.id)), "{l}");

        // ecran api dossier [ID].
        let (mm, e) = refaire(&d, WINDOWS, &[], Some(&m.id)).unwrap();
        assert_eq!(mm.id, m.id);
        assert!(e.chemin(LISEZMOI).unwrap().ends_with(format!("{}/LISEZMOI.md", m.id)));
        assert!(std::fs::read_to_string(d.join(CLIENT)).unwrap().contains("\"ecran.exe\""));
        assert_eq!(refaire(&d, LINUX, &[], None).unwrap().0.id, m2.id, "sans motif : la plus récente");
        assert!(refaire(&d, LINUX, &[], Some("inconnue")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// client.py joué pour de vrai (si `python3` est là), contre une FAUSSE commande `ecran` : la liste d'arguments,
    /// les codes de sortie en exceptions, le résultat, la ligne de commande.
    #[cfg(unix)]
    #[test]
    fn client_py_contre_une_fausse_commande() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;
        if Command::new("python3").arg("-c").arg("pass").output().is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("ecran-api-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (m, ech, gardes) = piege();
        let mut fs = fonctions(&gardes, &[]);
        if let Some(f) = fs.iter_mut().find(|f| f.garde.nom == "produits") {
            f.forme = ech.get(1).map(forme_reponse);
        }
        std::fs::write(d.join(CLIENT), client_py(LINUX, &fs, std::slice::from_ref(&m))).unwrap();
        // La fausse commande : note ses arguments, rend selon FAUX (code et réponse) ; une réponse texte va sur l'erreur
        // SEULE, rien sur la sortie (un refus dès la ligne de commande, l'`echec` de Windows, l'ancien outil).
        let faux = d.join("faux-ecran");
        std::fs::write(
            &faux,
            "#!/usr/bin/env python3\nimport json, os, sys\nopen(os.environ['NOTE'], 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n\
             code, rep = json.loads(os.environ['FAUX'])\n\
             if isinstance(rep, str):\n    sys.stderr.write(rep)\nelse:\n    print(json.dumps(rep))\nsys.exit(code)\n",
        )
        .unwrap();
        std::fs::set_permissions(&faux, std::fs::Permissions::from_mode(0o700)).unwrap();
        let note = d.join("note");
        let jouer = |script: &str, faux_rep: Value| {
            let _ = std::fs::remove_file(&note);
            let o = Command::new("python3")
                .args(["-I", "-B", "-c", script])
                .env("ECRAN", &faux)
                .env("NOTE", &note)
                .env("FAUX", faux_rep.to_string())
                .current_dir(&d)
                .output()
                .unwrap();
            let args = std::fs::read_to_string(&note).unwrap_or_default();
            (String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string(), args, o.status.code())
        };
        let imp = format!("import sys; sys.path.insert(0, {}); import client; ", chaine_py(&d.to_string_lossy()));
        let ok = json!([0, {"resume": "ok", "donnees": {"type": "application/json", "corps": "{\"total\": 2}"}}]);
        let (o, e, a, c) = jouer(&format!("{imp}print(client.produits(q='ibu profene', page=2))"), ok.clone());
        assert_eq!((o.trim(), c), ("{'total': 2}", Some(0)), "{e}");
        assert_eq!(a.trim(), r#"["api", "relancer", "produits", "--json", "--rendre", "--param", "q=ibu profene", "--param", "page=2"]"#);
        let (o, _, a, _) = jouer(&format!("{imp}print(client.produits(champs=['resultats.0.nom']))"),
            json!([0, {"donnees": {"extraits": {"resultats.0.nom": "x"}, "corps": "{}"}}]));
        assert_eq!(o.trim(), "{'resultats.0.nom': 'x'}");
        assert!(a.contains("\"--champ\", \"resultats.0.nom\"") && !a.contains("--param"), "{a}");
        let (o, _, _, _) = jouer(&format!("{imp}print(client.produits())"), json!([0, {"donnees": {"base64": true, "corps": "AAEC"}}]));
        assert_eq!(o.trim(), "b'\\x00\\x01\\x02'");
        let attraper = |exc: &str| format!("{imp}\ntry:\n    client.produits()\nexcept client.{exc} as e:\n    print(type(e).__name__, e.code, getattr(e, 'verdict', None), e.suite, isinstance(e, client.ErreurEcran))\n");
        for (code, verdict, exc, attendu) in [
            (2, Some("session_perdue"), "NonConforme", "SessionPerdue 2 session_perdue reconnecte-toi True"),
            (2, Some("forme_changee"), "FormeChangee", "FormeChangee 2 forme_changee reconnecte-toi True"),
            (2, Some("limite"), "Limite", "Limite 2 limite reconnecte-toi True"),
            (2, Some("bloque"), "Bloque", "Bloque 2 bloque reconnecte-toi True"),
            (2, None, "NonConforme", "NonConforme 2 None reconnecte-toi True"),
            (1, None, "Refus", "Refus 1 None reconnecte-toi True"),
            (3, None, "Stop", "Stop 3 None reconnecte-toi True"),
            (4, None, "Reserve", "Reserve 4 None reconnecte-toi True"),
        ] {
            let rep = json!([code, {"resume": "refus", "suite": "reconnecte-toi", "donnees": {"verdict": verdict}}]);
            let (o, e, _, _) = jouer(&attraper(exc), rep);
            assert_eq!(o.trim(), attendu, "{exc} : {e}");
        }
        let (o, _, _, _) = jouer(&format!("{imp}\ntry:\n    client.produits()\nexcept client.Stop as e:\n    print(e)\n"),
            json!([3, {"resume": "ARRÊTÉ : souris bougée"}]));
        assert_eq!(o.trim(), "Félix a la main : ARRÊTÉ : souris bougée");
        // Rien sur la sortie, le motif sur l'erreur seulement : la classe du code, le motif (sa dernière ligne « ✗ »).
        let motif = format!("{imp}\ntry:\n    client.produits(champs=['total'])\nexcept client.ErreurEcran as e:\n    print(type(e).__name__, e.code, repr(str(e)), e.reponse, e.suite)\n");
        for (code, erreur, attendu) in [
            (1, "✗ api : option non reconnue pour api : --champ\n", "Refus 1 'api : option non reconnue pour api : --champ' None None"),
            (1, "⚠ avertissement\n✗ api : chemin « a..b » : segment vide\nusage : ecran api …\n", "Refus 1 'api : chemin « a..b » : segment vide' None None"),
            (4, "✗ « codex » pilote depuis 3 s", "Reserve 4 '« codex » pilote depuis 3 s' None None"),
            (3, "✗ ARRÊTÉ : souris bougée\n", "Stop 3 'Félix a la main : ARRÊTÉ : souris bougée' None None"),
            (2, "✗ le site n'a pas répondu\n", "NonConforme 2 \"le site n'a pas répondu\" None None"),
            (1, "", "Refus 1 \"réponse illisible d'ecran (code 1)\" None None"),
            (0, "rien de lisible", "NonConforme 2 \"réponse illisible d'ecran (code 0)\" None None"),
        ] {
            let (o, e, _, _) = jouer(&motif, json!([code, erreur]));
            assert_eq!(o.trim(), attendu, "{erreur:?} : {e}");
        }
        let refus = json!([1, "✗ api : option non reconnue pour api : --champ\n"]);
        let (o, e, _, _) = jouer(&format!("{imp}\ntry:\n    client.produits()\nexcept client.Refus as e:\n    print('Refus attrapé')\n"), refus.clone());
        assert_eq!(o.trim(), "Refus attrapé", "{e}");
        // La ligne de commande : la sous-commande, ses options, le code d'ecran en code de sortie.
        let cli = |args: &[&str], rep: Value| {
            let _ = std::fs::remove_file(&note);
            let o = Command::new("python3").arg("-I").arg("-B").arg(d.join(CLIENT)).args(args)
                .env("ECRAN", &faux).env("NOTE", &note).env("FAUX", rep.to_string()).output().unwrap();
            (String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string(),
                std::fs::read_to_string(&note).unwrap_or_default(), o.status.code())
        };
        let (o, e, a, c) = cli(&["produits", "--q", "ibuprofene", "--chemin_3", "7"], ok.clone());
        assert_eq!((c, o.trim()), (Some(0), "{\n  \"total\": 2\n}"), "{e}");
        assert!(a.contains("\"q=ibuprofene\"") && a.contains("\"chemin.3=7\""), "{a}");
        let (_, e, _, c) = cli(&["produits"], json!([3, {"resume": "ARRÊTÉ", "suite": "attends Félix"}]));
        assert_eq!(c, Some(3));
        assert!(e.contains("✗ Félix a la main : ARRÊTÉ") && e.contains("→ attends Félix"), "{e}");
        let (o, e, a, c) = cli(&["produits", "--champ", "total"], refus);
        assert_eq!((c, o.as_str(), e.as_str()), (Some(1), "", "✗ api : option non reconnue pour api : --champ\n"), "le motif, une fois");
        assert!(a.contains("\"--champ\", \"total\""), "{a}");
        let (_, _, a, c) = cli(&["panier"], ok.clone());
        assert_eq!((c, a.as_str()), (Some(1), ""), "pas de sous-commande pour une écriture, rien ne part");
        let (_, _, a, c) = cli(&[], ok);
        assert_eq!((c, a.as_str()), (Some(1), ""));
        // La commande introuvable : Refus, code 1.
        let o = Command::new("python3").args(["-I", "-B"]).arg(d.join(CLIENT)).arg("produits")
            .env("ECRAN", d.join("absente")).output().unwrap();
        assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Lot L9 : l'astuce après une navigation — la même origine seulement, les lectures sûres avec leur commande, une
    /// écriture comptée sans commande, jamais une valeur ni une adresse.
    #[test]
    fn astuce_apres_une_navigation() {
        let g = |nom: &str, methode: &str, modele: &str, origine: &str| Garde {
            nom: nom.into(),
            methode: methode.into(),
            modele: modele.into(),
            origine: origine.into(),
            capture: "20261203-214500".into(),
            parametres: vec![("q".into(), GARDEE.into())],
            ..Default::default()
        };
        let produits = g("produits", "GET", "https://www.exemple.fr/api/produits?q=…", "https://www.exemple.fr");
        let panier = g("panier", "POST", "https://www.exemple.fr/api/panier", "https://www.exemple.fr");
        let sortie = g("sortie", "GET", "https://www.exemple.fr/deconnexion", "https://www.exemple.fr");
        let ailleurs = g("ailleurs", "GET", "https://autre.exemple.fr/api/x", "https://autre.exemple.fr");
        let a = astuce_pour(LINUX, &[produits.clone(), ailleurs.clone()], "https://WWW.exemple.fr/catalogue?q=x#haut", &[])
            .expect("même origine");
        assert_eq!(
            a,
            "un appel gardé existe pour ce site : produits (`ecran api relancer produits`) ; rien n'est rejoué tout seul"
        );
        let a = astuce_pour(WINDOWS, &[produits.clone(), panier.clone(), sortie.clone()], "https://www.exemple.fr/", &[])
            .expect("trois appels");
        assert!(a.starts_with("des appels gardés existent pour ce site : produits (`ecran.exe api relancer produits`)"), "{a}");
        assert!(a.contains("2 écriture(s) gardée(s), jamais relancée(s) sans accord — `ecran.exe api liste`"), "{a}");
        assert!(!a.contains("panier") && !a.contains("sortie") && !a.contains(GARDEE) && !a.contains("/api/"), "{a}");
        // Une autre origine (port, schéma, sous-domaine), une page interne du navigateur : rien.
        for u in ["https://www.exemple.fr:8443/", "http://www.exemple.fr/", "https://exemple.fr/", "about:blank", ""] {
            assert_eq!(astuce_pour(LINUX, std::slice::from_ref(&produits), u, &[]), None, "{u}");
        }
        // Au-delà de trois lectures : les autres comptées, `api liste`.
        let v: Vec<Garde> = (1..=5).map(|i| g(&format!("l{i}"), "GET", "https://www.exemple.fr/api/l", "https://www.exemple.fr")).collect();
        let a = astuce_pour(LINUX, &v, "https://www.exemple.fr/x", &[]).expect("cinq");
        assert!(a.contains("l3 (`ecran api relancer l3`), et 2 autre(s) — `ecran api liste`") && !a.contains("l4"), "{a}");
        // Relecture du lot L9 : un site dont les valeurs ne vont pas au lecteur (données personnelles, agent en ligne) —
        // jamais la commande nue, toujours `--vers DOSSIER` ; jugé sur l'origine de la page et sur l'adresse modèle.
        let perso = vec!["exemple.fr".to_string()];
        let a = astuce_pour(LINUX, &[produits.clone(), panier.clone()], "https://www.exemple.fr/", &perso).expect("perso");
        assert!(a.contains("produits (`ecran api relancer produits --vers DOSSIER` : données personnelles"), "{a}");
        assert!(!a.contains("relancer produits`)") && a.contains("1 écriture(s) gardée(s)"), "{a}");
        let api = g("api", "GET", "https://api.exemple.fr/v1/x", "https://www.autre.fr");
        let a = astuce_pour(LINUX, std::slice::from_ref(&api), "https://www.autre.fr/", &perso).expect("modèle");
        assert!(a.contains("relancer api --vers DOSSIER"), "{a}");
        let a = astuce_pour(LINUX, std::slice::from_ref(&produits), "https://www.exemple.fr/", &["autre.fr".into()]);
        assert!(a.is_some_and(|a| a.contains("relancer produits`)")), "un autre site personnel : la commande nue");
        assert_eq!(suite_avec_astuce(None, "A".into()), "A");
        assert_eq!(suite_avec_astuce(Some("S".into()), "A".into()), "S ; A");
        assert_eq!(suite_avec_astuce(Some(" ".into()), "A".into()), "A");
        // Sur le disque : les appels gardés de la racine.
        let d = std::env::temp_dir().join(format!("ecran-astuce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(astuce(LINUX, &d, "https://www.exemple.fr/", &[]), None, "aucun appel gardé");
        std::fs::create_dir_all(d.join("appels")).unwrap();
        std::fs::write(d.join("appels/produits.json"), serde_json::to_vec(&produits).unwrap()).unwrap();
        assert!(astuce(LINUX, &d, "https://www.exemple.fr/", &[]).is_some_and(|a| a.contains("produits")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
