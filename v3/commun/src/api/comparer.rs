//! Comparer deux relevés d'un même appel (lot L5) : éléments nouveaux, changés, disparus.
//!
//! [`ecarts`] compare deux réponses JSON et rend les CHEMINS qui diffèrent (jamais les valeurs : elles ne sortent que
//! par [`valeurs`], à la demande, sur le poste) :
//! - deux objets : une clé ajoutée (✚), retirée (✖), une valeur changée (✎) ;
//! - deux listes : leurs éléments sont appariés par une clé d'élément (`id`, `numero`, `reference`, `ref`, `cip`,
//!   `uuid` : la première que portent tous les éléments, sans doublon), à défaut par le couple `date` + `montant`, à
//!   défaut par la position. Un élément ajouté en tête d'une liste à clé compte pour UN ajout, pas pour un décalage ;
//! - 50 écarts au plus (le reste est compté) ;
//! - les chemins VOLATILS (un horodatage, un `requestId` : ce qui change d'un appel à l'autre sans rien dire) sont
//!   ignorés ; [`volatils_entre`] les trouve en comparant deux réponses prises à quelques secondes d'écart.
//!
//! Un chemin s'écrit comme ceux de `--champ` (`paiements.0.montant`, `\.` pour un point dans une clé) ; un chemin
//! volatil généralise les rangs (`evenements.*.vu_a`). Une réponse qui n'est pas du JSON (une page HTML) se compare
//! d'un bloc : « page changée », ou rien. Aucune crate : serde_json seulement.

use serde_json::Value;

use super::chemin;

/// Écarts rendus, au plus.
pub const MAX_ECARTS: usize = 50;
/// Chemins volatils retenus, au plus.
pub const MAX_VOLATILS: usize = 20;
/// Les clés qui identifient un élément de liste, dans l'ordre où elles sont essayées.
const CLES: &[&str] = &["id", "numero", "reference", "ref", "cip", "uuid"];
/// Chemins cités dans un résumé, par sorte, au plus.
const CITES: usize = 5;

/// Un pas d'un chemin.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pas {
    /// Une clé d'objet.
    Cle(String),
    /// Le rang d'un élément de liste.
    Rang(usize),
    /// Un extrait de `--champ`, nommé par son chemin tel qu'écrit (montré tel quel, jamais protégé).
    Champ(String),
}

/// La sorte d'un écart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sorte {
    Ajout,
    Retrait,
    Change,
}

/// Un écart : sa sorte, son chemin (dans la réponse d'après ; dans celle d'avant pour un retrait).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ecart {
    pub sorte: Sorte,
    pub chemin: String,
    /// Le chemin dans la réponse d'avant (retrait, changement) et dans celle d'après (ajout, changement).
    avant: Vec<Pas>,
    apres: Vec<Pas>,
    /// Le dernier pas est-il un élément de liste ?
    element: bool,
}

/// Ce qu'une comparaison a trouvé.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Comparaison {
    pub ecarts: Vec<Ecart>,
    /// Les écarts au-delà de [`MAX_ECARTS`], comptés.
    pub en_plus: usize,
    /// Une réponse comparée d'un bloc (pas du JSON) : « page changée », « réponse changée ».
    pub bloc: Option<&'static str>,
}

impl Comparaison {
    /// Rien n'a changé (hors chemins volatils).
    pub fn rien(&self) -> bool {
        self.ecarts.is_empty() && self.en_plus == 0 && self.bloc.is_none()
    }

    /// Le nombre d'écarts d'une sorte.
    pub fn nombre(&self, s: Sorte) -> usize {
        self.ecarts.iter().filter(|e| e.sorte == s).count()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Chemins.

/// Une clé protégée comme dans un chemin de `--champ` (`.`, `*`, `{`, `}`, `,` et `\` précédés de `\`).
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

/// Le chemin écrit ; `general` : les rangs deviennent `*` (la forme d'un chemin volatil).
fn ecrire(p: &[Pas], general: bool) -> String {
    p.iter()
        .map(|x| match x {
            Pas::Cle(k) => proteger(k),
            Pas::Rang(_) if general => "*".to_string(),
            Pas::Rang(i) => i.to_string(),
            Pas::Champ(c) => c.clone(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Les segments d'un chemin écrit (`\` protège le caractère suivant), sans les retirer.
fn segments(s: &str) -> Vec<String> {
    let mut v = vec![String::new()];
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                v.last_mut().expect("un segment").push('\\');
                if let Some(x) = it.next() {
                    v.last_mut().expect("un segment").push(x);
                }
            }
            '.' => v.push(String::new()),
            c => v.last_mut().expect("un segment").push(c),
        }
    }
    v
}

/// Un chemin volatil donné (`--volatil items.0.ts`) sous sa forme générale (`items.*.ts`) : un rang devient `*`.
pub fn generaliser(s: &str) -> String {
    segments(s.trim())
        .into_iter()
        .map(|x| if !x.is_empty() && x.chars().all(|c| c.is_ascii_digit() || c == '-') && x != "-" { "*".to_string() } else { x })
        .collect::<Vec<_>>()
        .join(".")
}

/// Un chemin volatil bien formé (celui de `--volatil`) : un chemin de `--champ` sans `{a,b}`.
pub fn volatil_valide(s: &str) -> Result<String, String> {
    if s.contains('{') && !s.contains("\\{") {
        return Err(format!("--volatil « {} » : pas d'accolades (un chemin à la fois)", super::court(s, 60)));
    }
    chemin::analyser(s.trim()).map_err(|m| format!("--volatil : {m}"))?;
    Ok(generaliser(s))
}

/// Le chemin `p` (forme générale) est-il volatil, ou sous un chemin volatil ?
fn ignore(p: &[Pas], volatils: &[String]) -> bool {
    if volatils.is_empty() || p.is_empty() {
        return false;
    }
    let g = ecrire(p, true);
    volatils.iter().any(|v| !v.is_empty() && (g == *v || g.starts_with(&format!("{v}."))))
}

// ---------------------------------------------------------------------------------------------------------------
// Comparer.

/// Une valeur simple (texte ou nombre) qui peut identifier un élément.
fn identifiant(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(format!("t:{s}")),
        Value::Number(n) => Some(format!("n:{}", n.as_f64().unwrap_or(0.0))),
        _ => None,
    }
}

/// La clé d'un élément selon la règle d'appariement : `Some(nom)` pour une clé d'élément, `None` pour date + montant.
fn cle_de(e: &Value, regle: Option<&str>) -> Option<String> {
    let o = e.as_object()?;
    match regle {
        Some(k) => identifiant(o.get(k)?),
        None => Some(format!("{}|{}", identifiant(o.get("date")?)?, identifiant(o.get("montant")?)?)),
    }
}

/// Toutes les clés présentes et sans doublon, dans chaque liste ?
fn regle_tient(a: &[Value], b: &[Value], regle: Option<&str>) -> bool {
    [a, b].iter().all(|l| {
        let mut vues = std::collections::BTreeSet::new();
        l.iter().all(|e| cle_de(e, regle).is_some_and(|k| vues.insert(k)))
    })
}

/// La règle d'appariement de deux listes : `Some(Some(cle))`, `Some(None)` (date + montant), `None` (la position).
/// Deux listes vides, ou l'une vide : la position suffit.
fn regle(a: &[Value], b: &[Value]) -> Option<Option<&'static str>> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    if let Some(k) = CLES.iter().find(|k| regle_tient(a, b, Some(k))) {
        return Some(Some(k));
    }
    regle_tient(a, b, None).then_some(None)
}

fn egales(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

struct Collecte<'a> {
    volatils: &'a [String],
    c: Comparaison,
}

impl Collecte<'_> {
    fn noter(&mut self, sorte: Sorte, avant: &[Pas], apres: &[Pas], element: bool) {
        let ou = if sorte == Sorte::Retrait { avant } else { apres };
        if ignore(ou, self.volatils) {
            return;
        }
        if self.c.ecarts.len() >= MAX_ECARTS {
            self.c.en_plus += 1;
            return;
        }
        self.c.ecarts.push(Ecart {
            sorte,
            chemin: ecrire(ou, false),
            avant: avant.to_vec(),
            apres: apres.to_vec(),
            element,
        });
    }

    fn comparer(&mut self, a: &Value, b: &Value, pa: &mut Vec<Pas>, pb: &mut Vec<Pas>) {
        if ignore(pb, self.volatils) {
            return;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                for (k, vb) in y {
                    pb.push(Pas::Cle(k.clone()));
                    match x.get(k) {
                        Some(va) => {
                            pa.push(Pas::Cle(k.clone()));
                            self.comparer(va, vb, pa, pb);
                            pa.pop();
                        }
                        None => self.noter(Sorte::Ajout, pa, pb, false),
                    }
                    pb.pop();
                }
                for k in x.keys().filter(|k| !y.contains_key(*k)) {
                    pa.push(Pas::Cle(k.clone()));
                    self.noter(Sorte::Retrait, pa, pb, false);
                    pa.pop();
                }
            }
            (Value::Array(x), Value::Array(y)) => match regle(x, y) {
                Some(r) => {
                    let index: std::collections::BTreeMap<String, usize> =
                        x.iter().enumerate().filter_map(|(i, e)| Some((cle_de(e, r)?, i))).collect();
                    let mut vus = std::collections::BTreeSet::new();
                    for (j, eb) in y.iter().enumerate() {
                        pb.push(Pas::Rang(j));
                        match cle_de(eb, r).and_then(|k| index.get(&k).copied()) {
                            Some(i) => {
                                vus.insert(i);
                                pa.push(Pas::Rang(i));
                                self.comparer(&x[i], eb, pa, pb);
                                pa.pop();
                            }
                            None => self.noter(Sorte::Ajout, pa, pb, true),
                        }
                        pb.pop();
                    }
                    for i in (0..x.len()).filter(|i| !vus.contains(i)) {
                        pa.push(Pas::Rang(i));
                        self.noter(Sorte::Retrait, pa, pb, true);
                        pa.pop();
                    }
                }
                None => {
                    for i in 0..x.len().max(y.len()) {
                        match (x.get(i), y.get(i)) {
                            (Some(ea), Some(eb)) => {
                                pa.push(Pas::Rang(i));
                                pb.push(Pas::Rang(i));
                                self.comparer(ea, eb, pa, pb);
                                pa.pop();
                                pb.pop();
                            }
                            (None, Some(_)) => {
                                pb.push(Pas::Rang(i));
                                self.noter(Sorte::Ajout, pa, pb, true);
                                pb.pop();
                            }
                            (Some(_), None) => {
                                pa.push(Pas::Rang(i));
                                self.noter(Sorte::Retrait, pa, pb, true);
                                pa.pop();
                            }
                            (None, None) => {}
                        }
                    }
                }
            },
            _ if egales(a, b) => {}
            _ => {
                let element = matches!(pb.last(), Some(Pas::Rang(_)));
                self.noter(Sorte::Change, pa, pb, element)
            }
        }
    }
}

/// Les écarts entre deux réponses JSON, chemins volatils ignorés (forme générale : [`generaliser`]).
pub fn ecarts(avant: &Value, apres: &Value, volatils: &[String]) -> Comparaison {
    let mut c = Collecte {
        volatils,
        c: Comparaison::default(),
    };
    c.comparer(avant, apres, &mut vec![], &mut vec![]);
    c.c
}

/// Les chemins volatils entre deux réponses prises à quelques secondes d'écart : les valeurs CHANGÉES (pas un élément
/// ajouté ni une clé apparue : ce serait une vraie nouvelle), sous leur forme générale, sans doublon ; jamais la
/// réponse entière.
pub fn volatils_entre(a: &Value, b: &Value) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for e in ecarts(a, b, &[]).ecarts.iter().filter(|e| e.sorte == Sorte::Change && !e.apres.is_empty()) {
        let g = ecrire(&e.apres, true);
        if !v.contains(&g) && v.len() < MAX_VOLATILS {
            v.push(g);
        }
    }
    v
}

/// Une valeur à l'allure d'un INSTANT ou d'une durée — ce qui bouge tout seul dans une réponse : une heure
/// (`09:20`), une date (`2026-12-07`, `07/12/2026`), « il y a 3 h », `2 hours ago`, un horodatage en secondes ou en
/// millisecondes. Un statut, un libellé, un solde, un stock n'en ont pas l'allure : un vrai suivi.
pub fn allure_d_instant(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64().is_some_and(|x| x >= 1.0e9),
        Value::String(s) => {
            let b = s.as_bytes();
            let chiffre = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
            let heure = (1..b.len()).any(|i| b[i] == b':' && chiffre(i - 1) && chiffre(i + 1) && chiffre(i + 2));
            let date = (2..b.len()).any(|i| {
                matches!(b[i], b'-' | b'/') && chiffre(i - 2) && chiffre(i - 1) && chiffre(i + 1) && chiffre(i + 2) && b.get(i + 3) == Some(&b[i])
            });
            let bas = s.to_lowercase();
            let duree = bas.contains("il y a") || bas.ends_with(" ago") || bas.contains("à l'instant") || bas.contains("just now");
            heure || date || duree
        }
        _ => false,
    }
}

/// Entre deux contenus JSON de même forme : y a-t-il des valeurs changées, et ont-elles TOUTES l'allure d'un instant
/// ([`allure_d_instant`], avant comme après) ? Hors des chemins `ignores` (forme générale : `a.*.b`). Une forme
/// différente (une clé, un élément de plus ou de moins), autre chose que du JSON : non.
pub fn seuls_des_instants(a: &Contenu, b: &Contenu, ignores: &[String]) -> bool {
    fn marche(a: &Value, b: &Value, chemin: &mut Vec<String>, ignores: &[String], vus: &mut usize) -> bool {
        if ignores.contains(&chemin.join(".")) {
            return true;
        }
        let mut sous = |k: &str, x: &Value, y: &Value, vus: &mut usize| {
            chemin.push(k.to_string());
            let bon = marche(x, y, chemin, ignores, vus);
            chemin.pop();
            bon
        };
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len() && x.iter().all(|(k, vx)| y.get(k).is_some_and(|vy| sous(k, vx, vy, vus)))
            }
            (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(vx, vy)| sous("*", vx, vy, vus)),
            (Value::Object(_) | Value::Array(_), _) | (_, Value::Object(_) | Value::Array(_)) => false,
            _ if a == b => true,
            _ => {
                *vus += 1;
                allure_d_instant(a) && allure_d_instant(b)
            }
        }
    }
    let (Contenu::Json(x), Contenu::Json(y)) = (a, b) else {
        return false;
    };
    let mut vus = 0;
    marche(x, y, &mut vec![], ignores, &mut vus) && vus > 0
}

// ---------------------------------------------------------------------------------------------------------------
// Ce qu'on compare : une réponse, ou ses extraits.

/// Le contenu d'un relevé, prêt à comparer.
#[derive(Clone, Debug, PartialEq)]
pub enum Contenu {
    Json(Value),
    /// Une réponse texte qui n'est pas du JSON (une page HTML) : comparée d'un bloc.
    Texte(String),
    /// Un fichier, ou une réponse trop grande pour être gardée : son empreinte seulement.
    Empreinte(u64),
}

/// L'empreinte d'un texte (FNV-1a, 64 bits) : pour comparer sans garder.
pub fn empreinte(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

impl Contenu {
    /// Le contenu d'une réponse : `corps` tel que le service le rend (`base64` : un fichier).
    pub fn depuis(corps: &str, base64: bool, tronque: bool) -> Contenu {
        if base64 || tronque {
            return Contenu::Empreinte(empreinte(corps));
        }
        match serde_json::from_str::<Value>(corps) {
            Ok(v) => Contenu::Json(v),
            Err(_) => Contenu::Texte(corps.to_string()),
        }
    }

    /// Les seuls extraits de `champs` (chemins de `--champ`), sous un objet `{chemin écrit: valeur}` : un résultat
    /// seul donne sa valeur, plusieurs (ou un chemin à `*`) une liste ; un chemin absent, `null`. Sans champ, ou pas du JSON : tel quel.
    pub fn extraits(self, champs: &[String]) -> Contenu {
        let champs: Vec<&String> = champs.iter().filter(|c| !c.is_empty()).collect();
        let Contenu::Json(v) = &self else {
            return self;
        };
        if champs.is_empty() {
            return self;
        }
        let mut o = serde_json::Map::new();
        for c in champs {
            // Sous un `*`, toujours une liste (sa forme ne dépend pas du nombre d'éléments).
            let tous = segments(c).iter().any(|s| s == "*");
            let x = match chemin::analyser(c).map(|ch| chemin::extraire(v, &ch)) {
                Ok(Ok(mut l)) if l.len() == 1 && !tous => l.remove(0),
                Ok(Ok(l)) => Value::Array(l),
                _ => Value::Null,
            };
            o.insert(c.clone(), x);
        }
        Contenu::Json(Value::Object(o))
    }
}

/// Compare deux contenus ; avec des extraits, chaque chemin écrit est un pas montré tel quel (`paiements.0.montant`).
pub fn comparer(avant: &Contenu, apres: &Contenu, volatils: &[String], extraits: bool) -> Comparaison {
    match (avant, apres) {
        (Contenu::Json(a), Contenu::Json(b)) if extraits => {
            let (Some(x), Some(y)) = (a.as_object(), b.as_object()) else {
                return ecarts(a, b, volatils);
            };
            let mut c = Collecte {
                volatils,
                c: Comparaison::default(),
            };
            for (k, vb) in y {
                let p = vec![Pas::Champ(k.clone())];
                match x.get(k) {
                    Some(va) => c.comparer(va, vb, &mut p.clone(), &mut p.clone()),
                    None => c.noter(Sorte::Ajout, &[], &p, false),
                }
            }
            c.c
        }
        (Contenu::Json(a), Contenu::Json(b)) => ecarts(a, b, volatils),
        (Contenu::Texte(a), Contenu::Texte(b)) if a == b => Comparaison::default(),
        (Contenu::Texte(_), Contenu::Texte(_)) => Comparaison {
            bloc: Some("page changée"),
            ..Default::default()
        },
        (Contenu::Empreinte(a), Contenu::Empreinte(b)) if a == b => Comparaison::default(),
        _ => Comparaison {
            bloc: Some("réponse changée"),
            ..Default::default()
        },
    }
}

/// Les volatils entre deux contenus (des extraits : sous leur chemin écrit). Pas du JSON : aucun.
pub fn volatils_contenus(a: &Contenu, b: &Contenu, extraits: bool) -> Vec<String> {
    let (Contenu::Json(x), Contenu::Json(y)) = (a, b) else {
        return vec![];
    };
    if !extraits {
        return volatils_entre(x, y);
    }
    comparer(a, b, &[], true)
        .ecarts
        .iter()
        .filter(|e| e.sorte == Sorte::Change && !e.apres.is_empty())
        .map(|e| ecrire(&e.apres, true))
        .fold(vec![], |mut v, g| {
            if !v.contains(&g) && v.len() < MAX_VOLATILS {
                v.push(g);
            }
            v
        })
}

// ---------------------------------------------------------------------------------------------------------------
// Le dire.

/// « paiements.0, solde » (5 chemins au plus, « … » au-delà).
fn citer(c: &Comparaison, s: Sorte) -> String {
    let v: Vec<&str> = c.ecarts.iter().filter(|e| e.sorte == s).map(|e| e.chemin.as_str()).collect();
    let mut t = v.iter().take(CITES).map(|x| if x.is_empty() { "(la réponse)" } else { x }).collect::<Vec<_>>().join(", ");
    if v.len() > CITES {
        t.push_str(", …");
    }
    t
}

/// Le résumé d'une comparaison, sans aucune valeur : « ✚ 1 élément (paiements.0) · ✎ solde · ✖ rien (ignorés :
/// genere_a) » ; « page changée » ; « rien de changé ».
pub fn resume(c: &Comparaison, volatils: &[String]) -> String {
    let ignores = if volatils.is_empty() { String::new() } else { format!(" (ignorés : {})", volatils.join(", ")) };
    if let Some(b) = c.bloc {
        return b.to_string();
    }
    if c.rien() {
        return format!("rien de changé{ignores}");
    }
    let n = c.nombre(Sorte::Ajout);
    let ajouts = if n == 0 {
        "✚ rien".to_string()
    } else {
        let tous_elements = c.ecarts.iter().filter(|e| e.sorte == Sorte::Ajout).all(|e| e.element);
        let mot = match (tous_elements, n > 1) {
            (true, false) => "élément",
            (true, true) => "éléments",
            (false, false) => "ajout",
            (false, true) => "ajouts",
        };
        format!("✚ {n} {mot} ({})", citer(c, Sorte::Ajout))
    };
    let change = if c.nombre(Sorte::Change) == 0 { "✎ rien".to_string() } else { format!("✎ {}", citer(c, Sorte::Change)) };
    let retire = if c.nombre(Sorte::Retrait) == 0 { "✖ rien".to_string() } else { format!("✖ {}", citer(c, Sorte::Retrait)) };
    let plus = if c.en_plus > 0 { format!(" — et {} écart(s) de plus", c.en_plus) } else { String::new() };
    format!("{ajouts} · {change} · {retire}{plus}{ignores}")
}

/// La valeur au bout d'un chemin.
fn au_bout<'a>(v: &'a Value, p: &[Pas]) -> Option<&'a Value> {
    p.iter().try_fold(v, |v, x| match (x, v) {
        (Pas::Cle(k) | Pas::Champ(k), Value::Object(o)) => o.get(k),
        (Pas::Rang(i), Value::Array(a)) => a.get(*i),
        _ => None,
    })
}

/// La dernière clé nommée d'un chemin (celle qui dit si une valeur est un secret, pour l'affichage).
fn nom(p: &[Pas]) -> &str {
    p.iter()
        .rev()
        .find_map(|x| match x {
            Pas::Cle(k) => Some(k.as_str()),
            Pas::Champ(c) => Some(c.rsplit('.').next().unwrap_or(c)),
            Pas::Rang(_) => None,
        })
        .unwrap_or("")
}

/// `--valeurs` : les valeurs ajoutées, changées ou retirées, une ligne chacune, POUR L'ÉCRAN DU POSTE (masquées comme
/// `--champ` : secrets par nom, jetons par forme). Jamais au journal ni dans une notification.
pub fn valeurs(c: &Comparaison, avant: &Contenu, apres: &Contenu) -> Vec<String> {
    let (Contenu::Json(a), Contenu::Json(b)) = (avant, apres) else {
        return vec![];
    };
    let montrer = |v: Option<&Value>, p: &[Pas]| v.map(|x| chemin::affichage(nom(p), x)).unwrap_or_else(|| "?".into());
    c.ecarts
        .iter()
        .map(|e| {
            let ou = if e.chemin.is_empty() { "(la réponse)" } else { e.chemin.as_str() };
            match e.sorte {
                Sorte::Ajout => format!("✚ {ou} : {}", montrer(au_bout(b, &e.apres), &e.apres)),
                Sorte::Retrait => format!("✖ {ou} : {}", montrer(au_bout(a, &e.avant), &e.avant)),
                Sorte::Change => format!(
                    "✎ {ou} : {} → {}",
                    montrer(au_bout(a, &e.avant), &e.avant),
                    montrer(au_bout(b, &e.apres), &e.apres)
                ),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chemins(c: &Comparaison, s: Sorte) -> Vec<String> {
        c.ecarts.iter().filter(|e| e.sorte == s).map(|e| e.chemin.clone()).collect()
    }

    /// Un élément ajouté en tête d'une liste à clé compte pour UN ajout (pas un décalage de toute la liste).
    #[test]
    fn ajout_en_tete_apparie_par_id() {
        let avant = json!({"paiements": [{"id": 7, "montant": 10.5}, {"id": 6, "montant": 3}], "solde": 12.5});
        let apres = json!({"paiements": [{"id": 8, "montant": 512.3}, {"id": 7, "montant": 10.5}, {"id": 6, "montant": 3}], "solde": 524.8});
        let c = ecarts(&avant, &apres, &[]);
        assert_eq!(chemins(&c, Sorte::Ajout), vec!["paiements.0"]);
        assert_eq!(chemins(&c, Sorte::Change), vec!["solde"]);
        assert!(chemins(&c, Sorte::Retrait).is_empty());
        assert_eq!(resume(&c, &[]), "✚ 1 élément (paiements.0) · ✎ solde · ✖ rien");
        // Par position (sans clé), la même liste aurait trois écarts.
        let sans = |v: &Value| json!(v["paiements"].as_array().unwrap().iter().map(|e| json!({"m": e["montant"]})).collect::<Vec<_>>());
        assert_eq!(ecarts(&sans(&avant), &sans(&apres), &[]).ecarts.len(), 3);
        // Les valeurs, à la demande seulement.
        let v = valeurs(&c, &Contenu::Json(avant), &Contenu::Json(apres));
        assert_eq!(v, vec!["✚ paiements.0 : {\"id\":8,\"montant\":512.3}", "✎ solde : 12,5 → 524,8"]);
    }

    /// Les clés d'élément dans l'ordre, puis date + montant ; une clé en double ou absente : la suivante.
    #[test]
    fn appariement_cle_puis_date_montant_puis_position() {
        let a = json!([{"cip": "1", "id": 1}, {"cip": "2", "id": 1}]);
        let b = json!([{"cip": "2", "id": 1}, {"cip": "1", "id": 1}]);
        assert!(ecarts(&a, &b, &[]).rien(), "id en double : apparié par cip, l'ordre ne compte pas");
        let a = json!([{"date": "2026-11-05", "montant": 512.3, "libelle": "x"}]);
        let b = json!([{"date": "2026-12-05", "montant": 512.3, "libelle": "x"}, {"date": "2026-11-05", "montant": 512.3, "libelle": "y"}]);
        let c = ecarts(&a, &b, &[]);
        assert_eq!((chemins(&c, Sorte::Ajout), chemins(&c, Sorte::Change)), (vec!["0".to_string()], vec!["1.libelle".to_string()]));
        let c = ecarts(&json!([1, 2]), &json!([1, 3, 4]), &[]);
        assert_eq!((chemins(&c, Sorte::Change), chemins(&c, Sorte::Ajout)), (vec!["1".to_string()], vec!["2".to_string()]));
        let c = ecarts(&json!({"l": [{"id": 1}, {"id": 2}]}), &json!({"l": [{"id": 2}]}), &[]);
        assert_eq!(chemins(&c, Sorte::Retrait), vec!["l.0"], "le retrait se dit à sa place d'avant");
    }

    /// Les volatils : trouvés entre deux appels, ignorés ensuite (rangs généralisés), jamais la réponse entière.
    #[test]
    fn volatils_trouves_puis_ignores() {
        let a = json!({"genere_a": "2026-12-04T10:00:00", "requestId": "a1", "evenements": [{"code": "PEC", "vu_a": 1}], "n": 1});
        let b = json!({"genere_a": "2026-12-04T10:00:05", "requestId": "b2", "evenements": [{"code": "PEC", "vu_a": 2}], "n": 1});
        let v = volatils_entre(&a, &b);
        assert_eq!(v, vec!["evenements.*.vu_a", "genere_a", "requestId"], "dans l'ordre des clés");
        let c = json!({"genere_a": "x", "requestId": "y", "evenements": [{"code": "LIV", "vu_a": 3}, {"code": "PEC", "vu_a": 4}], "n": 1});
        let r = ecarts(&b, &c, &v);
        assert_eq!(chemins(&r, Sorte::Change), vec!["evenements.0.code"], "positions : le code a changé ; vu_a ignoré");
        assert_eq!(chemins(&r, Sorte::Ajout), vec!["evenements.1"]);
        assert!(resume(&r, &v).ends_with("(ignorés : evenements.*.vu_a, genere_a, requestId)"), "{}", resume(&r, &v));
        assert!(volatils_entre(&json!(1), &json!(2)).is_empty(), "jamais la réponse entière");
        assert!(volatils_entre(&json!({"l": []}), &json!({"l": [1]})).is_empty(), "un ajout n'est pas volatil");
        assert_eq!(generaliser("items.0.ts"), "items.*.ts");
        assert_eq!(generaliser("a\\.b.-1"), "a\\.b.*");
        assert_eq!(volatil_valide("items.0.ts"), Ok("items.*.ts".into()));
        assert!(volatil_valide("a.{b,c}").is_err() && volatil_valide("a..b").is_err());
    }

    /// Liste vide, réponse identique, 50 écarts au plus, HTML d'un bloc, fichiers par empreinte.
    #[test]
    fn vide_identique_plafond_html() {
        assert!(ecarts(&json!({"l": []}), &json!({"l": []}), &[]).rien());
        assert_eq!(resume(&ecarts(&json!({"a": 1}), &json!({"a": 1.0}), &[]), &[]), "rien de changé");
        let c = ecarts(&json!({"l": []}), &json!({"l": (0..60).collect::<Vec<_>>()}), &[]);
        assert_eq!((c.ecarts.len(), c.en_plus), (50, 10));
        assert!(resume(&c, &[]).contains("et 10 écart(s) de plus"));
        let h1 = Contenu::depuis("<html><body>a</body></html>", false, false);
        let h2 = Contenu::depuis("<html><body>b</body></html>", false, false);
        assert_eq!(comparer(&h1, &h1, &[], false).bloc, None);
        assert_eq!(resume(&comparer(&h1, &h2, &[], false), &[]), "page changée");
        assert!(valeurs(&comparer(&h1, &h2, &[], false), &h1, &h2).is_empty(), "jamais le texte d'une page");
        let f = Contenu::depuis("JVBERi0=", true, false);
        assert_eq!(comparer(&f, &Contenu::depuis("JVBERi1=", true, false), &[], false).bloc, Some("réponse changée"));
        assert_eq!(comparer(&f, &h1, &[], false).bloc, Some("réponse changée"));
    }

    /// Avec `--champ`, seuls les extraits se comparent, sous leur chemin écrit.
    #[test]
    fn seuls_les_extraits() {
        let a = Contenu::Json(json!({"paiements": [{"date": "2026-11-05", "montant": 512.3}], "genere_a": 1}));
        let b = Contenu::Json(json!({"paiements": [{"date": "2026-12-05", "montant": 512.3}], "genere_a": 2}));
        let champs = vec!["paiements.0.date".to_string()];
        let (x, y) = (a.clone().extraits(&champs), b.clone().extraits(&champs));
        let c = comparer(&x, &y, &[], true);
        assert_eq!(chemins(&c, Sorte::Change), vec!["paiements.0.date"], "genere_a n'est pas extrait");
        assert_eq!(valeurs(&c, &x, &y), vec!["✎ paiements.0.date : 2026-11-05 → 2026-12-05"]);
        let z = b.extraits(&["paiements.*.montant".to_string(), "absent".to_string()]);
        assert_eq!(z, Contenu::Json(json!({"paiements.*.montant": [512.3], "absent": null})));
        assert_eq!(volatils_contenus(&x, &y, true), vec!["paiements.0.date"]);
        // Un secret ne s'affiche pas, même avec --valeurs.
        let c = ecarts(&json!({"jeton": "a"}), &json!({"jeton": "b"}), &[]);
        assert_eq!(valeurs(&c, &Contenu::Json(json!({"jeton": "a"})), &Contenu::Json(json!({"jeton": "b"}))).len(), 1);
        let c = ecarts(&json!({"access_token": "abc"}), &json!({"access_token": "def"}), &[]);
        let v = valeurs(&c, &Contenu::Json(json!({"access_token": "abc"})), &Contenu::Json(json!({"access_token": "def"})));
        assert!(v[0].contains("masqué") && !v[0].contains("def"), "{v:?}");
    }
}
