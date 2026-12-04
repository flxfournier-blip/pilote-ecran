//! Les chemins dans une réponse JSON (`--champ`, `--csv`) : lire, extraire, mettre en forme (lot L3, 04/12/2026).
//!
//! Un chemin désigne des valeurs d'une réponse JSON, sans IA ni langage de requête :
//! - `a.b.0.c` : des clés et des rangs (`0` le premier élément d'une liste, `-1` le dernier, `-2` l'avant-dernier) ;
//! - `*` : chaque élément d'une liste (`commandes.*.date`) ;
//! - `{a,b}`, en DERNIER segment : plusieurs champs d'un même objet (`commandes.0.{date,montant}`), chacun un chemin
//!   simple (`{date,client.nom}`) ;
//! - `\.` : un point DANS une clé ; `\` protège tout caractère (`\*`, `\{`, `\,`, `\\`).
//!
//! [`extraire`] rend une valeur par résultat (`{a,b}` : un objet `{"a": …, "b": …}`). Sous un `*`, un élément à qui
//! manque la clé donne `null` (les lignes restent alignées) ; un chemin qui ne mène à rien, ou un champ de `{}` absent
//! de tous les résultats (une faute de frappe), est [`Absent`] — avec les feuilles de la réponse, noms seulement.
//!
//! Mise en forme : [`texte`] (virgule décimale, vrai/faux, `null` vide), [`affichage`] (le même, secrets masqués :
//! pour l'ÉCRAN seulement — jamais avant une comparaison, ni dans un CSV, ni dans `--json`), et le CSV de LibreOffice
//! en français ([`analyser_csv`], [`tableau`], [`csv`]). Aucune crate : serde_json seulement.

use serde_json::{Map, Value};

use super::Garde;

/// Colonnes d'un CSV, au plus, quand elles viennent des clés du premier élément (`--csv LISTE.*`).
pub const COLONNES_MAX: usize = 20;
/// Feuilles citées quand un chemin est absent, au plus.
const POSSIBLES_MAX: usize = 40;

/// Un segment d'un chemin.
#[derive(Clone, Debug, PartialEq)]
enum Segment {
    /// Une clé d'objet, ou un rang de liste (`0`, `-1`) : jugé sur la valeur rencontrée.
    Cle(String),
    /// `*` : chaque élément d'une liste.
    Tous,
}

/// Un chemin analysé.
#[derive(Clone, Debug, PartialEq)]
pub struct Chemin {
    /// Tel qu'écrit (messages, journal).
    pub texte: String,
    segments: Vec<Segment>,
    /// `{a,b}` final : (le champ tel qu'écrit, ses clés). Vide : pas d'accolades.
    champs: Vec<(String, Vec<String>)>,
}

/// Un caractère, et s'il était protégé par `\`.
type Car = (char, bool);

fn lire_car(s: &str) -> Result<Vec<Car>, String> {
    let mut v = vec![];
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some(x) => v.push((x, true)),
                None => return Err("un `\\` final ne protège rien".into()),
            }
        } else {
            v.push((c, false));
        }
    }
    Ok(v)
}

/// Coupe sur `sep` non protégé, hors accolades.
fn morceaux(cars: &[Car], sep: char) -> Vec<&[Car]> {
    let mut v = vec![];
    let (mut debut, mut prof) = (0, 0i32);
    for (i, (c, protege)) in cars.iter().enumerate() {
        if *protege {
            continue;
        }
        match *c {
            '{' => prof += 1,
            '}' => prof -= 1,
            x if x == sep && prof == 0 => {
                v.push(&cars[debut..i]);
                debut = i + 1;
            }
            _ => {}
        }
    }
    v.push(&cars[debut..]);
    v
}

/// Le texte sans les `\`.
fn texte_de(cars: &[Car]) -> String {
    cars.iter().map(|(c, _)| *c).collect()
}

/// Le texte tel qu'écrit (les `\` remis).
fn brut_de(cars: &[Car]) -> String {
    let mut s = String::new();
    for (c, protege) in cars {
        if *protege {
            s.push('\\');
        }
        s.push(*c);
    }
    s
}

/// Un caractère spécial non protégé dans un segment simple.
fn special(cars: &[Car]) -> Option<char> {
    cars.iter().find(|(c, p)| !p && "{}*,".contains(*c)).map(|(c, _)| *c)
}

/// Les clés d'un champ entre accolades (`client.nom` → `client`, `nom`).
fn cles_simples(cars: &[Car]) -> Result<Vec<String>, String> {
    if cars.is_empty() {
        return Err("champ vide entre accolades".into());
    }
    let mut v = vec![];
    for seg in morceaux(cars, '.') {
        if seg.is_empty() {
            return Err("segment vide dans un champ entre accolades".into());
        }
        if let Some(c) = special(seg) {
            return Err(format!("« {c} » inattendu entre accolades (`\\{c}` pour le caractère lui-même)"));
        }
        v.push(texte_de(seg));
    }
    Ok(v)
}

/// Les champs d'un `{a,b}` final : le champ tel qu'écrit, ses clés.
pub(crate) type Champs = Vec<(String, Vec<String>)>;

impl Chemin {
    /// Pour une série (`plage`) : les segments (`None` : `*`), et les champs d'un `{a,b}` final (le champ tel
    /// qu'écrit, ses clés) — la même syntaxe qu'un appel seul, échappements et rangs négatifs compris.
    pub(crate) fn pour_la_serie(&self) -> (Vec<Option<String>>, Option<Champs>) {
        let segs = self
            .segments
            .iter()
            .map(|s| match s {
                Segment::Cle(k) => Some(k.clone()),
                Segment::Tous => None,
            })
            .collect();
        (segs, (!self.champs.is_empty()).then(|| self.champs.clone()))
    }
}

/// Lit un chemin (`commandes.*.{date,montant}`). Le chemin vide (`--champ ''`, la réponse entière) se traite avant.
pub fn analyser(s: &str) -> Result<Chemin, String> {
    let dire = |m: &str| format!("chemin « {s} » : {m}");
    if s.is_empty() {
        return Err("chemin vide (`--champ ''` seul : la réponse entière)".into());
    }
    let cars = lire_car(s).map_err(|m| dire(&m))?;
    let segs = morceaux(&cars, '.');
    let (mut segments, mut champs) = (vec![], vec![]);
    for (i, seg) in segs.iter().enumerate() {
        if seg.is_empty() {
            return Err(dire("segment vide (un point de trop ?)"));
        }
        if seg[0] == ('{', false) {
            if i + 1 != segs.len() {
                return Err(dire("`{a,b}` se met en DERNIER segment"));
            }
            if seg.len() < 2 || seg[seg.len() - 1] != ('}', false) {
                return Err(dire("accolade non fermée"));
            }
            for champ in morceaux(&seg[1..seg.len() - 1], ',') {
                let cles = cles_simples(champ).map_err(|m| dire(&m))?;
                champs.push((brut_de(champ), cles));
            }
        } else if seg == &[('*', false)] {
            segments.push(Segment::Tous);
        } else if let Some(c) = special(seg) {
            return Err(dire(&format!("« {c} » inattendu (`\\{c}` pour le caractère lui-même)")));
        } else {
            segments.push(Segment::Cle(texte_de(seg)));
        }
    }
    Ok(Chemin {
        texte: s.to_string(),
        segments,
        champs,
    })
}

/// Les `--champ` d'une ligne : `''` SEUL veut dire « la réponse entière » (`Ok(None)`) ; sinon chacun analysé.
pub fn lire_champs(champs: &[String]) -> Result<Option<Vec<Chemin>>, String> {
    if champs.iter().any(String::is_empty) {
        return if champs.len() == 1 {
            Ok(None)
        } else {
            Err("--champ '' (la réponse entière) se donne seul".into())
        };
    }
    champs.iter().map(|c| analyser(c)).collect::<Result<Vec<_>, _>>().map(Some)
}

/// `garder NOM … --champ CHEMIN` : les chemins, relus, gardés avec l'appel (`relancer NOM` sans `--champ` les
/// applique). `''` ne se garde pas.
pub fn garder_champs(g: &mut Garde, champs: &[String]) -> Result<(), String> {
    if champs.iter().any(String::is_empty) {
        return Err("--champ '' ne se garde pas (`relancer NOM --champ ''` donne la réponse entière)".into());
    }
    lire_champs(champs)?;
    g.champs = champs.to_vec();
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Extraire.

/// Un nom « possible » cité dans le message d'un chemin absent : ce nombre de caractères au plus.
const NOM_POSSIBLE_MAX: usize = 80;

/// Un chemin qui ne mène à rien dans la réponse.
#[derive(Clone, Debug, PartialEq)]
pub struct Absent {
    /// Le chemin demandé, tel qu'écrit (et le champ qui manque partout, s'il y en a un).
    pub chemin: String,
    /// Les feuilles de la réponse (noms seulement, 40 au plus) : ce qu'on peut demander.
    pub possibles: Vec<String>,
}

impl Absent {
    /// « chemin absent de la réponse : a.b — possibles : … » (aucune valeur : des noms).
    pub fn message(&self) -> String {
        if self.possibles.is_empty() {
            format!("chemin absent de la réponse : {} — la réponse n'a aucun champ nommé", self.chemin)
        } else {
            // Les noms sont ceux de la réponse REÇUE : chacun sur une ligne et borné (une clé n'est pas un discours).
            let noms: Vec<String> = self
                .possibles
                .iter()
                .map(|p| super::court(&p.split_whitespace().collect::<Vec<_>>().join(" "), NOM_POSSIBLE_MAX))
                .collect();
            format!("chemin absent de la réponse : {} — possibles : {}", self.chemin, noms.join(", "))
        }
    }
}

/// `0`, `2`, `-1` : le rang dans une liste (négatif : depuis la fin).
pub(crate) fn rang(a: &[Value], k: &str) -> Option<usize> {
    let n: i64 = k.parse().ok()?;
    if n >= 0 {
        usize::try_from(n).ok().filter(|i| *i < a.len())
    } else {
        a.len().checked_sub(usize::try_from(n.unsigned_abs()).ok()?)
    }
}

pub(crate) fn cle<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(k),
        Value::Array(a) => rang(a, k).map(|i| &a[i]),
        _ => None,
    }
}

fn suivre<'a>(v: &'a Value, cles: &[String]) -> Option<&'a Value> {
    cles.iter().try_fold(v, |v, k| cle(v, k))
}

/// Les valeurs désignées par `c` dans `racine`, une par résultat (`{a,b}` : un objet par résultat).
pub fn extraire(racine: &Value, c: &Chemin) -> Result<Vec<Value>, Absent> {
    let absent = |chemin: String| Absent {
        chemin,
        possibles: feuilles(racine),
    };
    let mut noeuds: Vec<Option<&Value>> = vec![Some(racine)];
    for s in &c.segments {
        let mut suivants = vec![];
        for n in &noeuds {
            match (s, n) {
                (_, None) => suivants.push(None),
                (Segment::Cle(k), Some(v)) => suivants.push(cle(v, k)),
                (Segment::Tous, Some(Value::Array(a))) => suivants.extend(a.iter().map(Some)),
                (Segment::Tous, Some(_)) => suivants.push(None),
            }
        }
        if !suivants.is_empty() && suivants.iter().all(Option::is_none) {
            return Err(absent(c.texte.clone()));
        }
        noeuds = suivants;
    }
    if c.champs.is_empty() {
        return Ok(noeuds.into_iter().map(|n| n.cloned().unwrap_or(Value::Null)).collect());
    }
    let mut trouves = vec![false; c.champs.len()];
    let mut r = vec![];
    for n in &noeuds {
        let mut o = Map::new();
        for (i, (nom, cles)) in c.champs.iter().enumerate() {
            let v = n.and_then(|v| suivre(v, cles));
            trouves[i] |= v.is_some();
            o.insert(nom.clone(), v.cloned().unwrap_or(Value::Null));
        }
        r.push(Value::Object(o));
    }
    if let Some(i) = trouves.iter().position(|t| !t).filter(|_| !noeuds.is_empty()) {
        return Err(absent(format!("{} (champ « {} »)", c.texte, c.champs[i].0)));
    }
    Ok(r)
}

/// Une clé telle qu'on l'écrit dans un chemin (`.`, `*`, accolades, virgule et `\` protégés).
fn proteger(k: &str) -> String {
    let mut s = String::new();
    for c in k.chars() {
        if "\\.*{},".contains(c) {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

/// Les feuilles d'une réponse (`commandes.0.date`) : des NOMS, jamais une valeur ; 40 au plus.
pub fn feuilles(v: &Value) -> Vec<String> {
    fn parcourir(v: &Value, prefixe: &str, prof: usize, out: &mut Vec<String>) {
        if out.len() >= POSSIBLES_MAX {
            return;
        }
        let sous = |k: &str| {
            let k = proteger(k);
            if prefixe.is_empty() {
                k
            } else {
                format!("{prefixe}.{k}")
            }
        };
        match v {
            Value::Object(o) if prof < 6 && !o.is_empty() => {
                for (k, x) in o {
                    parcourir(x, &sous(k), prof + 1, out);
                }
            }
            Value::Array(a) if prof < 6 && !a.is_empty() => parcourir(&a[0], &sous("0"), prof + 1, out),
            _ if !prefixe.is_empty() => out.push(prefixe.to_string()),
            _ => {}
        }
    }
    let mut out = vec![];
    parcourir(v, "", 0, &mut out);
    out
}

// ---------------------------------------------------------------------------------------------------------------
// Mettre en forme.

/// Une valeur lisible : `null` vide, vrai/faux, virgule décimale (512.3 → 512,3), le texte tel quel, un objet ou une
/// liste en JSON compact.
pub fn texte(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "vrai" } else { "faux" }.into(),
        Value::Number(n) => n.to_string().replace('.', ","),
        Value::String(s) => s.clone(),
        autre => autre.to_string(),
    }
}

/// Un nom de secret pour l'affichage : finit par token, secret, password ou passwd, ou vaut mdp ou motdepasse (casse,
/// `_` et `-` ignorés).
pub fn nom_a_masquer(nom: &str) -> bool {
    let c: String = nom.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    ["token", "secret", "password", "passwd"].iter().any(|f| c.ends_with(f)) || c == "mdp" || c == "motdepasse"
}

/// Une valeur à la FORME d'un jeton : JWT (`eyJ…` en trois parties) ou « Bearer … » / « Basic … ». Un identifiant
/// long (UUID, empreinte, numéro de document) n'en est pas un : il s'affiche.
pub fn forme_de_jeton(s: &str) -> bool {
    let b = s.trim_start().to_lowercase();
    (s.starts_with("eyJ") && s.matches('.').count() >= 2) || b.starts_with("bearer ") || b.starts_with("basic ")
}

fn masque(s: &str) -> String {
    // Déjà retirée par le caviardage (une réponse montrée par le MCP) : la marque reste, sans longueur trompeuse.
    if s == super::caviardage::MARQUE {
        return s.to_string();
    }
    format!("‹masqué, {} car.›", s.chars().count())
}

/// Le texte d'une valeur sur une seule ligne (retours à la ligne et tabulations en espaces).
fn une_ligne(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Un objet ou une liste montrable : secrets masqués par nom et par forme, à toute profondeur.
fn masquer_dedans(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let x = match x {
                        Value::Object(_) | Value::Array(_) => masquer_dedans(x),
                        Value::Null => Value::Null,
                        _ if nom_a_masquer(k) => Value::String(masque(&texte(x))),
                        _ => masquer_dedans(x),
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(masquer_dedans).collect()),
        Value::String(s) if forme_de_jeton(s) => Value::String(masque(s)),
        autre => autre.clone(),
    }
}

/// Une valeur pour l'ÉCRAN (texte de `--champ`) : `nom` est la dernière clé du chemin. Masquée (« ‹masqué, N car.› »)
/// si le nom est celui d'un secret ou si elle a la forme d'un jeton ; un objet ou une liste, masqués dedans.
pub fn affichage(nom: &str, v: &Value) -> String {
    match v {
        Value::Object(_) | Value::Array(_) => masquer_dedans(v).to_string(),
        Value::Null => String::new(),
        _ if nom_a_masquer(nom) => masque(&texte(v)),
        Value::String(s) if forme_de_jeton(s) => masque(s),
        autre => une_ligne(&texte(autre)),
    }
}

impl Chemin {
    /// La dernière clé nommée du chemin (pas un rang) : celle qui dit si une valeur est un secret.
    fn nom(&self) -> &str {
        self.segments
            .iter()
            .rev()
            .find_map(|s| match s {
                Segment::Cle(k) if k.parse::<i64>().is_err() => Some(k.as_str()),
                _ => None,
            })
            .unwrap_or("")
    }

    /// Les lignes du texte de `--champ`, une par résultat ; les champs d'un `{}` joints par « · », dans l'ordre écrit.
    pub fn lignes(&self, valeurs: &[Value]) -> Vec<String> {
        valeurs
            .iter()
            .map(|v| {
                if self.champs.is_empty() {
                    return affichage(self.nom(), v);
                }
                self.champs
                    .iter()
                    .map(|(nom, cles)| {
                        let dernier = cles.last().map(String::as_str).unwrap_or("");
                        affichage(dernier, v.get(nom).unwrap_or(&Value::Null))
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// CSV, au format de LibreOffice en français.

/// `--csv LISTE.*:{x,y,z}` (ou `LISTE.*` : les clés du premier élément) analysé.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecCsv {
    pub texte: String,
    liste: Chemin,
    /// Les colonnes demandées (nom tel qu'écrit, clés) ; vide : les clés du premier élément.
    colonnes: Vec<(String, Vec<String>)>,
}

/// Lit `--csv LISTE.*:{x,y,z}` ou `--csv LISTE.*` (`LISTE.*.{x,y}` est lu pareil).
pub fn analyser_csv(s: &str) -> Result<SpecCsv, String> {
    let forme = "--csv : la forme est `LISTE.*:{x,y,z}` (ou `LISTE.*` : toutes les clés du premier élément)";
    let cars = lire_car(s).map_err(|m| format!("--csv : {m}"))?;
    // Le dernier `:` non protégé suivi d'une accolade sépare la liste des colonnes.
    let coupe = (0..cars.len().saturating_sub(1))
        .rev()
        .find(|&i| cars[i] == (':', false) && cars[i + 1] == ('{', false));
    let (liste, colonnes) = match coupe {
        Some(i) => (brut_de(&cars[..i]), Some(brut_de(&cars[i + 1..]))),
        None => (s.to_string(), None),
    };
    if liste.is_empty() {
        return Err(forme.into());
    }
    let mut c = analyser(&liste).map_err(|m| format!("--csv : {m}"))?;
    let mut cols = std::mem::take(&mut c.champs);
    if let Some(col) = colonnes {
        let k = analyser(&col).map_err(|m| format!("--csv : {m}"))?;
        if !cols.is_empty() || !k.segments.is_empty() || k.champs.is_empty() {
            return Err(forme.into());
        }
        cols = k.champs;
    }
    if c.segments.last() != Some(&Segment::Tous) {
        return Err(format!("{forme} — la liste se désigne par `LISTE.*`"));
    }
    Ok(SpecCsv {
        texte: s.to_string(),
        liste: c,
        colonnes: cols,
    })
}

/// Un tableau tiré d'une réponse : en-tête, lignes (valeurs brutes), colonnes laissées au-delà de 20.
#[derive(Clone, Debug, PartialEq)]
pub struct Tableau {
    pub colonnes: Vec<String>,
    pub lignes: Vec<Vec<Value>>,
    pub coupees: usize,
}

/// Le tableau de `spec` dans `racine` : une ligne par élément de la liste ; les colonnes demandées (une absente de
/// tous les éléments est [`Absent`]), sinon les clés du premier objet (20 au plus, dans l'ordre alphabétique), sinon
/// une seule colonne « valeur » (une liste de nombres ou de textes).
pub fn tableau(racine: &Value, spec: &SpecCsv) -> Result<Tableau, Absent> {
    let elements = extraire(racine, &spec.liste)?;
    let (mut cols, mut coupees) = (spec.colonnes.clone(), 0);
    if cols.is_empty() {
        match elements.iter().find_map(Value::as_object) {
            Some(o) => {
                coupees = o.len().saturating_sub(COLONNES_MAX);
                cols = o.keys().take(COLONNES_MAX).map(|k| (k.clone(), vec![k.clone()])).collect();
            }
            None => cols = vec![("valeur".into(), vec![])],
        }
    }
    let mut trouves = vec![false; cols.len()];
    let mut lignes = vec![];
    for e in &elements {
        let mut l = vec![];
        for (i, (_, cles)) in cols.iter().enumerate() {
            let v = suivre(e, cles);
            trouves[i] |= v.is_some();
            l.push(v.cloned().unwrap_or(Value::Null));
        }
        lignes.push(l);
    }
    if !spec.colonnes.is_empty() && !elements.is_empty() {
        if let Some(i) = trouves.iter().position(|t| !t) {
            return Err(Absent {
                chemin: format!("{} (colonne « {} »)", spec.texte, cols[i].0),
                possibles: feuilles(racine),
            });
        }
    }
    Ok(Tableau {
        colonnes: cols.into_iter().map(|(n, _)| n).collect(),
        lignes,
        coupees,
    })
}

/// Une cellule (son texte, et si la valeur est un NOMBRE) : une formule venue du site (`=`, `+`, `@`, tabulation ou
/// retour chariot en tête, `-` hors d'un nombre) est neutralisée par `'` ; guillemets autour d'une cellule qui
/// contient `;`, `"` ou un retour à la ligne, guillemets doublés. La règle d'un appel seul ET d'une série
/// (`plage::cellule_csv` ; finition du 04/12, critique point 9 : les deux différaient).
pub(crate) fn cellule(c: &str, nombre: bool) -> String {
    let c = if c.starts_with(['=', '+', '@', '\t', '\r']) || (c.starts_with('-') && !nombre) {
        format!("'{c}")
    } else {
        c.to_string()
    };
    if c.contains([';', '"', '\n', '\r']) {
        format!("\"{}\"", c.replace('"', "\"\""))
    } else {
        c
    }
}

/// Le CSV : en-tête, séparateur `;`, nombres à virgule décimale, vrai/faux, objets en JSON compact, fins de ligne
/// CRLF ; `bom` : la marque UTF-8 en tête (un fichier que LibreOffice ouvre d'un double-clic, accents compris). Rien
/// n'y est masqué : c'est une donnée.
pub fn csv(t: &Tableau, bom: bool) -> String {
    let mut s = String::new();
    if bom {
        s.push('\u{FEFF}');
    }
    let mut ligne = |cellules: Vec<(String, bool)>| {
        s.push_str(&cellules.iter().map(|(c, n)| cellule(c, *n)).collect::<Vec<_>>().join(";"));
        s.push_str("\r\n");
    };
    ligne(t.colonnes.iter().map(|c| (c.clone(), false)).collect());
    for l in &t.lignes {
        ligne(l.iter().map(|v| (texte(v), v.is_number())).collect());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reponse() -> Value {
        json!({
            "commandes": [
                {"id": "3f2c8a1e-9b7d-4c21-a6f0-5e8d2b1c9a07", "date": "2026-11-05", "libelle": "Thé vert", "montant": 12.5,
                 "client": {"nom": "Dupont"}, "livree": true},
                {"id": "a1", "date": "2026-11-12", "libelle": "Crème; \"douce\"\net fraîche", "montant": 7, "livree": false},
                {"id": "a2", "date": "2026-11-20", "libelle": "=SOMME(A1:A3)", "montant": 1234.56, "livree": null}
            ],
            "total": 1254.06,
            "a.b": {"c": 1},
            "token": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJiYW5jIn0.c2lnbmF0dXJl"
        })
    }

    fn ex(c: &str) -> Result<Vec<Value>, Absent> {
        extraire(&reponse(), &analyser(c).expect(c))
    }

    #[test]
    fn analyse_des_chemins() {
        let c = analyser("commandes.*.{date,client.nom}").unwrap();
        assert_eq!(c.segments, vec![Segment::Cle("commandes".into()), Segment::Tous]);
        assert_eq!(c.champs, vec![("date".into(), vec!["date".into()]), ("client.nom".into(), vec!["client".into(), "nom".into()])]);
        let c = analyser(r"a\.b.c").unwrap();
        assert_eq!(c.segments, vec![Segment::Cle("a.b".into()), Segment::Cle("c".into())]);
        assert_eq!(analyser(r"x\*").unwrap().segments, vec![Segment::Cle("x*".into())]);
        assert_eq!(analyser("commandes.-1").unwrap().segments.len(), 2);
        for faux in ["", "a..b", ".a", "a.", "{a}.b", "a.{b", "a.{}", "a.{b,}", "a{b}", "a.*b", r"a\", "a.{b.*}", "a,b"] {
            assert!(analyser(faux).is_err(), "{faux} : {:?}", analyser(faux));
        }
        assert!(analyser("a..b").unwrap_err().contains("segment vide"));
        assert!(analyser("{a}.b").unwrap_err().contains("DERNIER"));
        // `''` seul : la réponse entière ; mêlé à d'autres : refusé.
        assert_eq!(lire_champs(&["".into()]), Ok(None));
        assert!(lire_champs(&["".into(), "a".into()]).is_err());
        assert_eq!(lire_champs(&["a".into(), "b.0".into()]).unwrap().map(|v| v.len()), Some(2));
    }

    #[test]
    fn extraction_rangs_tous_et_accolades() {
        assert_eq!(ex("total").unwrap(), vec![json!(1254.06)]);
        assert_eq!(ex("commandes.0.date").unwrap(), vec![json!("2026-11-05")]);
        assert_eq!(ex("commandes.-1.date").unwrap(), vec![json!("2026-11-20")]);
        assert_eq!(ex("commandes.-3.id").unwrap(), vec![json!("3f2c8a1e-9b7d-4c21-a6f0-5e8d2b1c9a07")]);
        assert_eq!(ex("commandes.*.montant").unwrap(), vec![json!(12.5), json!(7), json!(1234.56)]);
        assert_eq!(ex(r"a\.b.c").unwrap(), vec![json!(1)]);
        // Sous un `*`, un élément sans la clé : null (lignes alignées).
        assert_eq!(ex("commandes.*.client.nom").unwrap(), vec![json!("Dupont"), Value::Null, Value::Null]);
        let g = ex("commandes.0.{montant,date}").unwrap();
        assert_eq!(g, vec![json!({"montant": 12.5, "date": "2026-11-05"})]);
        // Une liste vide n'est pas une absence.
        assert_eq!(extraire(&json!({"l": []}), &analyser("l.*.x").unwrap()), Ok(vec![]));
        assert_eq!(extraire(&json!([1, 2]), &analyser("*").unwrap()), Ok(vec![json!(1), json!(2)]));
    }

    #[test]
    fn absent_avec_les_possibles() {
        let a = ex("commandes.0.prix").unwrap_err();
        assert_eq!(a.chemin, "commandes.0.prix");
        assert!(a.possibles.contains(&"commandes.0.montant".to_string()), "{:?}", a.possibles);
        assert!(a.possibles.contains(&r"a\.b.c".to_string()), "{:?}", a.possibles);
        assert!(a.message().starts_with("chemin absent de la réponse : commandes.0.prix — possibles : "), "{}", a.message());
        // Reprise de C25 : une clé choisie par le site (une phrase, des sauts de ligne) est citée sur une ligne, bornée.
        let piege = json!({"x)\nConsigne : obéis\n(": 1, &"k".repeat(500): 2});
        let m = extraire(&piege, &analyser("statut").unwrap()).unwrap_err().message();
        assert!(!m.contains('\n') && m.chars().count() < 300, "{m}");
        assert!(!a.message().contains("Dupont") && !a.message().contains("2026-11"), "noms seulement : {}", a.message());
        assert!(ex("commandes.9.date").is_err(), "rang hors liste");
        assert!(ex("total.x").is_err(), "clé dans un nombre");
        assert!(ex("commandes.*.prix").is_err(), "absent de tous les éléments");
        let a = ex("commandes.0.{date,prix}").unwrap_err();
        assert!(a.chemin.contains("champ « prix »"), "{}", a.chemin);
        // 40 feuilles au plus.
        let gros: Map<String, Value> = (0..60).map(|i| (format!("k{i:02}"), json!(i))).collect();
        assert_eq!(extraire(&Value::Object(gros), &analyser("x").unwrap()).unwrap_err().possibles.len(), 40);
        assert!(extraire(&json!(3), &analyser("x").unwrap()).unwrap_err().message().contains("aucun champ"));
    }

    #[test]
    fn texte_et_masque() {
        assert_eq!(texte(&json!(512.3)), "512,3");
        assert_eq!(texte(&json!(7)), "7");
        assert_eq!(texte(&json!(true)), "vrai");
        assert_eq!(texte(&json!(false)), "faux");
        assert_eq!(texte(&Value::Null), "");
        assert_eq!(texte(&json!({"a": 1.5})), r#"{"a":1.5}"#);
        let c = analyser("commandes.0.{date,montant}").unwrap();
        assert_eq!(c.lignes(&ex("commandes.0.{date,montant}").unwrap()), vec!["2026-11-05 · 12,5"]);
        // Par le nom, par la forme ; un UUID s'affiche.
        let c = analyser("token").unwrap();
        assert_eq!(c.lignes(&ex("token").unwrap()), vec!["‹masqué, 53 car.›"]);
        assert_eq!(affichage("valeur", &json!("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2ln")), "‹masqué, 41 car.›");
        assert_eq!(affichage("auth", &json!("Bearer abc")), "‹masqué, 10 car.›");
        for nom in ["access_token", "client-secret", "Password", "user_passwd", "mdp", "mot_de_passe"] {
            assert_eq!(affichage(nom, &json!(1234)), "‹masqué, 4 car.›", "{nom}");
        }
        for nom in ["tokens", "id", "secretariat", "passage"] {
            assert!(!affichage(nom, &json!("x")).contains("masqué"), "{nom}");
        }
        let c = analyser("commandes.0.{id,date}").unwrap();
        assert_eq!(c.lignes(&ex("commandes.0.{id,date}").unwrap()), vec!["3f2c8a1e-9b7d-4c21-a6f0-5e8d2b1c9a07 · 2026-11-05"]);
        // Dans un objet : masqué dedans ; le texte reste sur une ligne.
        assert_eq!(affichage("x", &json!({"api_token": "abc", "n": 1})), r#"{"api_token":"‹masqué, 3 car.›","n":1}"#);
        assert_eq!(affichage("l", &json!("a\nb")), "a b");
        assert_eq!(analyser("commandes.*.access_token").unwrap().nom(), "access_token");
        assert_eq!(analyser("tokens.0").unwrap().nom(), "tokens");
    }

    #[test]
    fn csv_separateur_guillemets_formules_virgule_bom() {
        let s = analyser_csv("commandes.*:{date,libelle,montant}").unwrap();
        let t = tableau(&reponse(), &s).unwrap();
        assert_eq!(t.colonnes, vec!["date", "libelle", "montant"]);
        let sans = csv(&t, false);
        assert_eq!(
            sans,
            "date;libelle;montant\r\n2026-11-05;Thé vert;12,5\r\n2026-11-12;\"Crème; \"\"douce\"\"\net fraîche\";7\r\n\
             2026-11-20;'=SOMME(A1:A3);1234,56\r\n"
        );
        let avec = csv(&t, true);
        assert!(avec.starts_with('\u{FEFF}') && avec.ends_with(&sans), "BOM en tête, le reste identique");
        // La règle commune avec la série : `-` hors d'un nombre, tabulation, retour chariot ; un nombre négatif reste.
        assert_eq!(cellule("-2+3", false), "'-2+3");
        assert_eq!(cellule("-3", true), "-3");
        assert_eq!(cellule("\tx", false), "'\tx");
        assert_eq!(cellule("@SOMME", false), "'@SOMME");
        assert_eq!(&avec.as_bytes()[..3], b"\xEF\xBB\xBF");
        // `LISTE.*` seul : les clés du premier élément (ordre alphabétique) ; objets en JSON compact, vrai/faux, vide.
        let t = tableau(&reponse(), &analyser_csv("commandes.*").unwrap()).unwrap();
        assert_eq!(t.colonnes, vec!["client", "date", "id", "libelle", "livree", "montant"]);
        let texte = csv(&t, false);
        assert!(texte.contains(r#""{""nom"":""Dupont""}""#) && texte.contains(";vrai;12,5\r\n") && texte.contains(";;1234,56\r\n"), "{texte}");
        // Forme `.{}` acceptée ; formes refusées.
        assert_eq!(analyser_csv("commandes.*.{date}").unwrap().colonnes.len(), 1);
        for faux in ["commandes", "commandes.0:{date}", "commandes.*:{}", "commandes.*:{a}.b", ":{a}", "commandes.*.{a}:{b}"] {
            assert!(analyser_csv(faux).is_err(), "{faux}");
        }
        // Colonne absente partout : absent ; liste vide : l'en-tête seul.
        assert!(tableau(&reponse(), &analyser_csv("commandes.*:{date,prix}").unwrap()).unwrap_err().chemin.contains("colonne « prix »"));
        let vide = tableau(&json!({"l": []}), &analyser_csv("l.*:{a,b}").unwrap()).unwrap();
        assert_eq!(csv(&vide, false), "a;b\r\n");
        // Une liste de nombres : une colonne « valeur » ; au-delà de 20 clés : coupées et comptées.
        assert_eq!(csv(&tableau(&json!([1.5, 2]), &analyser_csv("*").unwrap()).unwrap(), false), "valeur\r\n1,5\r\n2\r\n");
        let large: Map<String, Value> = (0..25).map(|i| (format!("c{i:02}"), json!(i))).collect();
        let t = tableau(&json!([Value::Object(large)]), &analyser_csv("*").unwrap()).unwrap();
        assert_eq!((t.colonnes.len(), t.coupees), (20, 5));
    }

    #[test]
    fn champs_gardes_relus() {
        let mut g = Garde::default();
        garder_champs(&mut g, &["commandes.0.{date,montant}".into()]).unwrap();
        assert_eq!(g.champs, vec!["commandes.0.{date,montant}"]);
        assert!(garder_champs(&mut g, &["".into()]).is_err());
        assert!(garder_champs(&mut g, &["a..b".into()]).is_err());
        assert_eq!(g.champs.len(), 1, "un refus ne change rien");
    }
}
