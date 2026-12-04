//! Le verdict d'une relance : réponse conforme, session perdue, anti-robot, limite, forme changée ou erreur du site
//! (lot L1, 04/12/2026).
//!
//! Le rejeu d'avant suivait les redirections et tenait pour réussi tout statut de 200 à 399 : une page de connexion
//! sortait avec un ✓. Désormais :
//! - une LECTURE dont la capture n'était pas une redirection part avec `redirect: 'manual'` ([`mode_redirection`]) :
//!   la page de connexion (et FranceConnect) n'est jamais touchée, la redirection se voit (`opaqueredirect`) ; une
//!   écriture, ou une capture qui était déjà une redirection (lien signé vers un fichier), suit ;
//! - [`juger`] lit la réponse contre l'échange capturé, règles dans l'ordre (voir la fonction) ; une réponse 2xx qui
//!   est une page de connexion n'est jamais conforme, lecture ou écriture, redirection suivie ou non : un champ de mot
//!   de passe, une page HTML à la place d'un JSON ou d'un fichier capturés, une redirection suivie jusqu'à une page
//!   qui a l'adresse d'une connexion ;
//! - avant tout envoi, [`jeton_expire`] refuse un jeton d'accès capturé déjà périmé : le site n'est pas touché.
//!
//! Aucun texte d'ici ne cite une valeur ni la requête d'une adresse : des statuts, des origines, des NOMS de champs.

use serde_json::{json, Value};

use super::politesse::{date_http, Horloge};
use super::{court, entete, est_lecture, forme, origine, origine_d_appel, paires, tronquer, Echange, Resultat};

/// Le verdict d'une relance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Etat {
    #[default]
    Conforme,
    SessionPerdue,
    Bloque,
    Limite,
    FormeChangee,
    Introuvable,
    ErreurSite,
    /// Un autre statut 4xx (400, 405, 409, 422…) : le site refuse la requête telle qu'elle est.
    RequeteRefusee,
    EchecReseau,
}

impl Etat {
    pub fn nom(self) -> &'static str {
        match self {
            Etat::Conforme => "conforme",
            Etat::SessionPerdue => "session_perdue",
            Etat::Bloque => "bloque",
            Etat::Limite => "limite",
            Etat::FormeChangee => "forme_changee",
            Etat::Introuvable => "introuvable",
            Etat::ErreurSite => "erreur_site",
            Etat::RequeteRefusee => "requete_refusee",
            Etat::EchecReseau => "echec_reseau",
        }
    }
}

/// Le verdict : l'état, pourquoi (sans valeur), la suite exacte.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verdict {
    pub etat: Etat,
    /// Pourquoi, sans aucune valeur : « 401 Unauthorized », « page HTML avec mot de passe au lieu du JSON attendu
    /// {…} ». Pour un conforme : une note (« champs nouveaux : … »), ou rien.
    pub raison: String,
    /// La suite exacte (vide pour un conforme).
    pub suite: String,
    /// `Retry-After`, en secondes.
    pub reessayer_s: Option<u64>,
    /// Les champs obligatoires absents (10 noms au plus, jamais une valeur).
    pub manquants: Vec<String>,
    /// L'origine appelée (celle de la politesse).
    pub origine: String,
    /// L'origine de la page d'où part l'appel (celle des cookies, où se reconnecter).
    pub page: String,
    pub statut: u64,
    /// Une lecture (GET, HEAD, OPTIONS) ?
    pub lecture: bool,
    /// Le `fetch` est-il parti ? (Non : l'onglet ouvert pour l'appel est arrivé ailleurs.)
    pub parti: bool,
}

impl Verdict {
    pub fn conforme(&self) -> bool {
        self.etat == Etat::Conforme
    }

    /// La ligne du compte rendu, sans symbole (la forme du texte met ✓ ou ✗) ni valeur.
    pub fn resume(&self) -> String {
        match self.etat {
            Etat::Conforme => {
                if self.raison.is_empty() {
                    "conforme".into()
                } else {
                    format!("conforme ({})", self.raison)
                }
            }
            Etat::SessionPerdue => {
                let fin = if !self.parti {
                    "l'appel n'est pas parti"
                } else if self.lecture {
                    "rien d'autre n'est parti"
                } else {
                    "l'écriture n'a sans doute pas été faite : vérifie sur le site"
                };
                format!("session perdue sur {} : {} — {fin}", self.page, self.raison)
            }
            Etat::Bloque => format!(
                "{} a déclenché son anti-robot ({}) : aucun nouvel essai, appels vers ce site en pause 24 h",
                self.origine, self.raison
            ),
            Etat::Limite => format!(
                "{} limite les appels ({}{})",
                self.origine,
                self.statut,
                self.reessayer_s.map(|s| format!(", réessayer dans {s} s")).unwrap_or_default()
            ),
            Etat::FormeChangee => format!("le site a changé sa réponse : {}", self.raison),
            Etat::Introuvable => format!("{} : {}", self.statut, self.raison),
            Etat::ErreurSite => format!("le site est en panne ({})", self.raison),
            Etat::RequeteRefusee => format!("le site refuse la requête ({})", self.raison),
            Etat::EchecReseau => format!("l'appel a échoué dans la page : {}", self.raison),
        }
    }

    /// Ce que `donnees` gagne : `verdict`, `verdict_raison`, `reessayer_s`, `manquants`.
    pub fn donnees(&self) -> Value {
        json!({"verdict": self.etat.nom(), "verdict_raison": self.raison, "reessayer_s": self.reessayer_s,
            "manquants": self.manquants})
    }

    /// La suite d'une limite : quand relancer (l'heure locale), puisque rien n'est réessayé tout seul ici.
    fn apres_limite(&mut self, h: &Horloge) {
        let attente = self.reessayer_s.map(|s| s as f64).unwrap_or(super::politesse::PAUSE_LIMITE_S);
        self.suite = format!(
            "la politesse attend : relance après {} (rien n'est réessayé tout seul, sauf une lecture qui peut attendre une minute au plus)",
            h.quand(h.epoch + attente)
        );
    }
}

/// Le mode de redirection du rejeu : `manual` pour une lecture dont la capture n'était pas une redirection (la page
/// de connexion n'est jamais touchée) ; `follow` sinon (une écriture suivie d'un 303 reste confirmable, un lien qui
/// redirige vers un fichier reste suivi).
pub fn mode_redirection(e: &Echange) -> &'static str {
    if est_lecture(&e.methode) && !capture_redirigee(e) {
        "manual"
    } else {
        "follow"
    }
}

fn capture_redirigee(e: &Echange) -> bool {
    e.statut.is_some_and(|s| (300..400).contains(&s))
}

/// Un en-tête de la réponse rejouée (noms en minuscules : ceux de `fetch`).
fn entete_rep<'a>(r: &'a Resultat, nom: &str) -> Option<&'a str> {
    r.entetes.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(nom)).and_then(|(_, v)| v.as_str())
}

/// Un champ de mot de passe dans une page HTML (`<input type="password">`, guillemets ou non).
fn champ_mot_de_passe(html: &str) -> bool {
    let b: String = html.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ").replace(" =", "=").replace("= ", "=");
    b.contains("type=\"password\"") || b.contains("type='password'") || b.contains("type=password")
}

/// Le marqueur d'anti-robot d'une réponse : un en-tête (`cf-mitigated`, `x-datadome`, `x-px…`), ou un mot dans ses
/// 2 premiers Ko. Le marqueur est un mot fixe de la liste, jamais un texte du site.
fn anti_robot(r: &Resultat) -> Option<String> {
    for k in ["cf-mitigated", "x-datadome"] {
        if entete_rep(r, k).is_some() {
            return Some(format!("en-tête {k}"));
        }
    }
    if r.entetes.as_object().is_some_and(|o| o.keys().any(|k| k.to_lowercase().starts_with("x-px"))) {
        return Some("en-tête x-px".into());
    }
    if r.base64 {
        return None;
    }
    let debut = tronquer(&r.corps, 2048).to_lowercase();
    [
        ("challenge-platform", "« challenge-platform »"),
        ("just a moment", "« Just a moment »"),
        ("px-captcha", "« px-captcha »"),
        ("captcha", "« captcha »"),
        ("_incapsula_resource", "« _Incapsula_Resource »"),
        ("reference #", "« Reference # »"),
    ]
    .into_iter()
    .find(|(m, _)| debut.contains(m))
    .map(|(_, nom)| format!("{nom} dans la page"))
}

/// Une adresse signée (lien de téléchargement à usage unique ou à durée courte) : un paramètre de signature.
fn lien_signe(url: &str) -> bool {
    const SIGNES: &[&str] = &[
        "signature",
        "sig",
        "x-amz-signature",
        "x-goog-signature",
        "x-amz-expires",
        "x-goog-expires",
        "expires",
        "hmac",
    ];
    let (_, _, q) = super::decouper(url);
    paires(&q).iter().any(|(k, _)| SIGNES.contains(&k.to_lowercase().as_str()))
}

/// `Retry-After` en secondes : un nombre, ou une date HTTP (comptée depuis l'en-tête `Date` du site, sinon depuis
/// maintenant).
fn retry_after(r: &Resultat, h: &Horloge) -> Option<u64> {
    let v = entete_rep(r, "retry-after")?.trim();
    if let Ok(n) = v.parse::<u64>() {
        return Some(n);
    }
    let quand = date_http(v)?;
    let depuis = entete_rep(r, "date").and_then(date_http).unwrap_or(h.epoch);
    Some((quand - depuis).max(0.0).ceil() as u64)
}

fn recu_html(r: &Resultat) -> bool {
    !r.base64 && (r.type_.to_lowercase().contains("html") || r.corps.trim_start().starts_with('<'))
}

/// Une page HTML déclarée comme telle (`Content-Type`), sans deviner sur le corps : un XML commence aussi par `<`.
fn type_html(r: &Resultat) -> bool {
    !r.base64 && r.type_.to_lowercase().contains("html")
}

/// Un chemin qui a l'adresse d'une page de connexion (`/connexion`, `/login`, `/oauth2/authorize`, `…/auth`…) : des
/// mots fixes, regardés segment par segment.
fn chemin_de_connexion(chemin: &str) -> bool {
    const DANS: &[&str] = &[
        "login",
        "logon",
        "signin",
        "sign-in",
        "sign_in",
        "connexion",
        "authentif",
        "authoriz",
        "authoris",
        "oauth",
        "identification",
    ];
    const EXACTS: &[&str] = &["sso", "auth", "cas", "connect", "identifiant"];
    chemin
        .to_lowercase()
        .split('/')
        .any(|s| DANS.iter().any(|m| s.contains(m)) || EXACTS.contains(&s))
}

/// Où menait la redirection capturée (`Location`, absolue ou relative) : (origine, chemin), sans la requête.
fn destination_capturee(c: &Echange) -> Option<(String, String)> {
    let loc = entete(&c.entetes_rep, "location")?;
    let loc = loc.trim();
    if loc.is_empty() {
        return None;
    }
    let (o, chemin, _) = super::decouper(&c.url);
    let l = loc.to_lowercase();
    let absolue = if l.starts_with("http://") || l.starts_with("https://") {
        loc.to_string()
    } else if let Some(reste) = loc.strip_prefix("//") {
        format!("{}//{reste}", o.split("//").next().unwrap_or("https:"))
    } else if loc.starts_with('/') {
        format!("{o}{loc}")
    } else {
        format!("{o}{}{loc}", &chemin[..chemin.rfind('/').map_or(0, |i| i + 1)])
    };
    let (o, p, _) = super::decouper(&absolue);
    Some((o.to_lowercase(), p))
}

/// Une réponse 2xx arrivée au bout d'une redirection SUIVIE, qui est une page de connexion sans champ de mot de passe
/// (identifiant d'abord, clavier virtuel, FranceConnect) : la raison, sans valeur. Une page HTML dont le chemin a
/// l'adresse d'une connexion alors que ni l'adresse capturée ni sa destination ne l'avaient ; pour une lecture qui
/// redirigeait déjà à la capture, aussi une page HTML sur une autre origine que la destination capturée.
fn redirige_vers_connexion(c: &Echange, r: &Resultat, lecture: bool) -> Option<String> {
    if r.redirige.as_bool() != Some(true) || !type_html(r) {
        return None;
    }
    let finale = r.url.as_str().filter(|u| !u.is_empty())?;
    let (o_finale, p_finale, _) = super::decouper(finale);
    let o_finale = o_finale.to_lowercase();
    let destination = destination_capturee(c);
    let deja = chemin_de_connexion(&super::decouper(&c.url).1)
        || destination.as_ref().is_some_and(|(_, p)| chemin_de_connexion(p));
    if chemin_de_connexion(&p_finale) && !deja {
        return Some(format!("redirigé vers une page HTML qui a l'adresse d'une page de connexion, sur {o_finale}"));
    }
    match destination {
        Some((o, _)) if lecture && capture_redirigee(c) && o != o_finale => Some(format!(
            "redirigé vers une page HTML sur {o_finale}, une autre origine que la destination capturée ({o})"
        )),
        _ => None,
    }
}

/// La réponse capturée : était-ce du JSON, et sa valeur si elle se relit.
fn json_capture(c: &Echange) -> (bool, Option<Value>) {
    let v = c
        .reponse
        .as_deref()
        .filter(|_| !c.base64)
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .filter(|v| v.is_object() || v.is_array());
    let est = v.is_some() || c.mime.to_lowercase().contains("json");
    (est, v)
}

/// Ce qui tient la place d'une clé à l'allure d'une donnée dans un chemin (un objet indexé par un IBAN, un code, une
/// adresse : [`super::dossier::cle_montrable`]) : elle n'est jamais nommée, mais elle COMPTE, comme `*` pour une liste
/// (reprise de C7 : sautée avec tout ce qu'elle porte, une erreur JSON en 200 à sa place était jugée conforme).
const CLE: &str = "‹clé›";

/// Les chemins communs à plusieurs éléments (d'une liste, ou d'un objet indexé) : ceux que TOUS portent.
fn communs(avant: Option<Vec<Vec<String>>>, c: Vec<Vec<String>>) -> Vec<Vec<String>> {
    match avant {
        None => c,
        Some(avant) => avant.into_iter().filter(|k| c.contains(k)).collect(),
    }
}

/// Les chemins OBLIGATOIRES d'une réponse capturée : dans un objet, ses clés jusqu'à la profondeur 4 ; dans une
/// liste d'objets, les clés présentes dans TOUS ses éléments (`liste.*.clé`, 200 éléments regardés au plus). Les clés
/// à l'allure d'une donnée d'un objet font UN chemin, `‹clé›` ([`CLE`]) : il faut encore au moins une telle clé (ou
/// l'objet vide, sous un champ), et ce que toutes portaient (`comptes.‹clé›.solde`).
fn obligatoires(v: &Value, prefixe: &[String], prof: usize, out: &mut Vec<Vec<String>>) {
    if prof >= 4 {
        return;
    }
    match v {
        Value::Object(o) => {
            let mut indexes: Option<Vec<Vec<String>>> = None;
            for (k, x) in o.iter().take(400) {
                let mut p = prefixe.to_vec();
                if super::dossier::cle_montrable(k) {
                    p.push(k.clone());
                    out.push(p.clone());
                    obligatoires(x, &p, prof + 1, out);
                } else {
                    p.push(CLE.into());
                    let mut c = vec![];
                    obligatoires(x, &p, prof + 1, &mut c);
                    indexes = Some(communs(indexes, c));
                }
            }
            if let Some(c) = indexes {
                let mut p = prefixe.to_vec();
                p.push(CLE.into());
                out.push(p);
                out.extend(c);
            }
        }
        Value::Array(a) if !a.is_empty() => {
            let mut p = prefixe.to_vec();
            p.push("*".into());
            let mut tous: Option<Vec<Vec<String>>> = None;
            for x in a.iter().take(200) {
                let mut c = vec![];
                obligatoires(x, &p, prof, &mut c);
                tous = Some(communs(tous, c));
            }
            out.extend(tous.unwrap_or_default());
        }
        _ => {}
    }
}

/// Tous les chemins d'une réponse (une liste : ceux d'au moins un de ses éléments), jusqu'à la profondeur 4 ; les
/// clés à l'allure d'une donnée y sont `‹clé›` (un « champ nouveau » ne dit jamais une valeur).
fn chemins(v: &Value, prefixe: &[String], prof: usize, out: &mut Vec<Vec<String>>) {
    if prof >= 4 {
        return;
    }
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter().take(400) {
                let mut p = prefixe.to_vec();
                p.push(if super::dossier::cle_montrable(k) { k.clone() } else { CLE.into() });
                if !out.contains(&p) {
                    out.push(p.clone());
                }
                chemins(x, &p, prof + 1, out);
            }
        }
        Value::Array(a) => {
            let mut p = prefixe.to_vec();
            p.push("*".into());
            for x in a.iter().take(200) {
                chemins(x, &p, prof, out);
            }
        }
        _ => {}
    }
}

/// Le chemin est-il là ? Un `null` couvre tout ce qui est dessous (une valeur absente, pas une forme changée) ; une
/// liste vide aussi (jamais un changement) ; dans une liste, un élément qui l'a suffit. `‹clé›` : une clé à l'allure
/// d'une donnée dont la valeur porte la suite ; un objet VIDE en tient lieu sous un champ (plus aucun compte : comme
/// une liste vide), pas à la racine (`racine` : une réponse `{}` n'est pas un objet indexé).
fn present(v: &Value, p: &[String], racine: bool) -> bool {
    let Some((t, reste)) = p.split_first() else {
        return true;
    };
    match v {
        Value::Null => true,
        Value::Array(a) if t == "*" => a.is_empty() || a.iter().any(|x| present(x, reste, false)),
        Value::Object(o) if t == CLE => {
            let mut donnees = o.iter().filter(|(k, _)| !super::dossier::cle_montrable(k)).map(|(_, x)| x).peekable();
            if donnees.peek().is_none() {
                o.is_empty() && !racine
            } else {
                donnees.any(|x| present(x, reste, false))
            }
        }
        Value::Object(o) if t != "*" => o.get(t).is_some_and(|x| present(x, reste, false)),
        _ => false,
    }
}

/// Les chemins de `v` les plus hauts (« a » plutôt que « a » et « a.b »), écrits `a.b`, 10 au plus.
fn plus_hauts(v: Vec<Vec<String>>) -> Vec<String> {
    let mut gardes: Vec<Vec<String>> = vec![];
    for p in v {
        if !gardes.iter().any(|g| p.starts_with(g)) {
            gardes.push(p);
        }
    }
    gardes.into_iter().take(10).map(|p| p.join(".")).collect()
}

/// La suite d'une session perdue : se reconnecter dans le navigateur de l'agent, puis relancer.
fn reconnexion(page: &str) -> String {
    format!("reconnecte-toi sur {page} dans le navigateur de l'agent (`ecran onglet nouveau {page}/`), puis relance")
}

/// Juge la réponse rejouée `r` contre l'échange capturé `c`. Les règles, dans l'ordre :
/// 1. (échec du `fetch` : [`juger_echec`]) ;
/// 2. 403, 429 ou 503 avec un marqueur anti-robot → bloqué ;
/// 3. 403 ou 410 sur une adresse signée → introuvable (« lien à usage unique ») ;
/// 4. 401, 403, 407, 419, 440 → session perdue (un 401 sur un jeton d'accès capturé, un 403 sur un jeton anti-CSRF :
///    dit) ;
/// 5. une lecture redirigée (non suivie) alors que la capture n'était pas une redirection → session perdue ;
/// 6. réponse 2xx, une page de connexion → session perdue : lecture dont la capture était du JSON et HTML reçu ;
///    lecture dont la capture était d'un autre type connu (PDF, image, CSV, XML…) et une page HTML reçue ; un champ de
///    mot de passe que la page capturée n'avait pas (lecture ou écriture, redirection suivie ou non) ; une redirection
///    suivie jusqu'à une page de connexion ([`redirige_vers_connexion`]) ;
/// 7. 429, ou 503 avec `Retry-After` → limite ;
/// 8. 404, 410 → introuvable ; 5xx → erreur du site ; un autre statut hors 2xx et 3xx → requête refusée ;
/// 9. lecture 2xx, JSON capturé : clés obligatoires absentes, ou plus du JSON → forme changée ; des clés nouvelles
///    seules → conforme, avec la note ;
/// 10. sinon : conforme.
pub fn juger(c: &Echange, r: &Resultat, h: &Horloge) -> Verdict {
    let lecture = est_lecture(&c.methode);
    let s = r.statut;
    let statut_texte = r.statut_texte();
    let mut v = Verdict {
        origine: origine(&c.url),
        page: origine_d_appel(c),
        statut: s,
        lecture,
        parti: true,
        ..Default::default()
    };
    let perdue = |mut v: Verdict, raison: String| {
        v.etat = Etat::SessionPerdue;
        v.suite = reconnexion(&v.page);
        v.raison = raison;
        v
    };
    if matches!(s, 403 | 429 | 503) {
        if let Some(m) = anti_robot(r) {
            v.etat = Etat::Bloque;
            v.raison = format!("{s}, {m}");
            v.suite = format!(
                "dis-le à Félix : qu'il ouvre le site lui-même dans le navigateur de l'agent ; `ecran api politesse {} --reprendre`, à son terminal, quand c'est réglé",
                v.origine
            );
            return v;
        }
    }
    if matches!(s, 403 | 410) && lien_signe(&c.url) {
        v.etat = Etat::Introuvable;
        v.raison = "lien signé à usage unique ou expiré".into();
        v.suite = "refais une capture (`ecran api capturer`) : un lien signé ne sert qu'une fois, ou peu de temps".into();
        return v;
    }
    if matches!(s, 401 | 403 | 407 | 419 | 440) {
        if s == 401 && entete(&c.entetes, "authorization").is_some() {
            let mut v = perdue(v, format!("{statut_texte} : le jeton d'accès capturé (Authorization) est refusé"));
            v.suite = format!(
                "ce jeton vit souvent quelques minutes (la page le renouvelle en mémoire) : refais une capture courte juste avant de relancer, puis `ecran api garder NOM N --remplacer` ; si la page est déconnectée elle aussi, {}",
                reconnexion(&v.page)
            );
            return v;
        }
        let mut v = perdue(v, statut_texte);
        if s == 403 && c.entetes.iter().any(|(k, _)| k.to_lowercase().contains("csrf") || k.to_lowercase().contains("xsrf")) {
            v.suite.push_str(" ; jeton anti-CSRF figé probable : la relance de cet appel ne tiendra pas d'un jour à l'autre");
        }
        return v;
    }
    if r.opaque {
        return perdue(v, "redirigé, non suivi, au lieu de la réponse attendue".into());
    }
    let (attendu_json, capture) = json_capture(c);
    let forme_attendue = capture.as_ref().map(|x| court(&forme(x, 0), 160)).unwrap_or_else(|| "JSON".into());
    if (200..300).contains(&s) {
        let mdp = if r.pwd { " avec mot de passe" } else { "" };
        if lecture && attendu_json && recu_html(r) {
            return perdue(v, format!("page HTML{mdp} au lieu du JSON attendu {forme_attendue}"));
        }
        // Un fichier ou une autre ressource capturés (le type de la réponse capturée, pas celui d'une redirection).
        let type_capture = c.mime.trim().to_lowercase();
        if lecture && !capture_redirigee(c) && !type_capture.is_empty() && !type_capture.contains("html") && type_html(r) {
            return perdue(v, format!("page HTML{mdp} au lieu du {} capturé", court(&type_capture, 60)));
        }
        // Lecture ou écriture : un champ de mot de passe que la page capturée n'avait pas (un 302 capturé n'en a aucun).
        let capture_mdp = !c.base64 && c.reponse.as_deref().is_some_and(champ_mot_de_passe);
        if r.pwd && !capture_mdp {
            let apres = if r.redirige.as_bool() == Some(true) {
                r.url.as_str().map(|u| format!(", après redirection vers {}", origine(u))).unwrap_or_default()
            } else {
                String::new()
            };
            return perdue(v, format!("une page de connexion (champ mot de passe) en réponse{apres}"));
        }
        if let Some(raison) = redirige_vers_connexion(c, r, lecture) {
            return perdue(v, raison);
        }
    }
    let ra = retry_after(r, h);
    if s == 429 || (s == 503 && ra.is_some()) {
        v.etat = Etat::Limite;
        v.reessayer_s = ra;
        v.raison = statut_texte;
        v.apres_limite(h);
        return v;
    }
    if matches!(s, 404 | 410) {
        v.etat = Etat::Introuvable;
        v.raison = "l'adresse n'existe plus sur le site".into();
        v.suite = "refais une capture (`ecran api capturer`), puis `ecran api garder NOM N --remplacer`".into();
        return v;
    }
    if s >= 500 {
        v.etat = Etat::ErreurSite;
        v.raison = statut_texte;
        v.suite = "réessaie plus tard (rien n'est réessayé tout seul)".into();
        return v;
    }
    if !(200..400).contains(&s) {
        v.etat = Etat::RequeteRefusee;
        v.raison = statut_texte;
        v.suite = "relis l'échange (`ecran api voir ID N --valeurs`) : un paramètre manquant ou mal formé ? sinon refais une capture".into();
        return v;
    }
    if lecture && attendu_json && (200..300).contains(&s) && !r.tronque && !r.base64 {
        match serde_json::from_str::<Value>(&r.corps).ok().filter(|x| x.is_object() || x.is_array()) {
            None => {
                v.etat = Etat::FormeChangee;
                let recu = if r.corps.trim().is_empty() {
                    "réponse vide".to_string()
                } else if r.type_.is_empty() {
                    "réponse qui n'est plus du JSON".to_string()
                } else {
                    format!("réponse {} qui n'est plus du JSON", court(&r.type_, 60))
                };
                v.raison = format!("{recu} (attendu {forme_attendue})");
            }
            Some(recue) => {
                let Some(cap) = capture else {
                    return v;
                };
                let mut obl = vec![];
                obligatoires(&cap, &[], 0, &mut obl);
                let manquants = plus_hauts(obl.into_iter().filter(|p| !present(&recue, p, true)).collect());
                if !manquants.is_empty() {
                    v.etat = Etat::FormeChangee;
                    v.raison = format!(
                        "{} {} (attendu {forme_attendue})",
                        manquants.join(", "),
                        if manquants.len() == 1 { "absent" } else { "absents" }
                    );
                    v.manquants = manquants;
                } else {
                    let (mut avant, mut apres) = (vec![], vec![]);
                    chemins(&cap, &[], 0, &mut avant);
                    chemins(&recue, &[], 0, &mut apres);
                    let nouveaux = plus_hauts(apres.into_iter().filter(|p| !avant.contains(p)).collect());
                    if !nouveaux.is_empty() {
                        v.raison = format!("champs nouveaux : {}", nouveaux.join(", "));
                    }
                    return v;
                }
            }
        }
        v.suite = "refais une capture (`ecran api capturer`), puis `ecran api garder NOM N --remplacer`".into();
    }
    v
}

/// Le `fetch` a échoué dans la page (réseau, CORS, page fermée) : `raison` est le message du navigateur.
pub fn juger_echec(c: &Echange, raison: &str) -> Verdict {
    let lecture = est_lecture(&c.methode);
    Verdict {
        etat: Etat::EchecReseau,
        raison: court(raison, 160),
        suite: if lecture {
            "une lecture : rien n'a pu être modifié ; réseau, CORS ou page fermée : `ecran page`, puis relance".into()
        } else {
            "réseau, CORS ou page fermée : `ecran page`, puis relance ; la requête est peut-être partie : relis le site avant".into()
        },
        origine: origine(&c.url),
        page: origine_d_appel(c),
        lecture,
        parti: true,
        ..Default::default()
    }
}

/// L'onglet ouvert pour un appel gardé est arrivé sur une autre origine (une page de connexion, FranceConnect) : la
/// session est perdue, et l'appel n'est pas parti.
pub fn onglet_ailleurs(c: &Echange, arrivee: &str) -> Verdict {
    let page = origine_d_appel(c);
    Verdict {
        etat: Etat::SessionPerdue,
        raison: format!("l'onglet ouvert sur {page}/ est arrivé sur {arrivee} (une page de connexion ?)"),
        suite: reconnexion(&page),
        origine: origine(&c.url),
        page,
        lecture: est_lecture(&c.methode),
        parti: false,
        ..Default::default()
    }
}

/// Base64 (normal ou « url »), sans remplissage obligatoire.
fn base64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let propre: Vec<u8> = s.bytes().filter(|c| *c != b'=').collect();
    let mut o = Vec::with_capacity(propre.len() * 3 / 4);
    for bloc in propre.chunks(4) {
        let mut n: u32 = 0;
        for (i, c) in bloc.iter().enumerate() {
            n |= val(*c)? << (18 - 6 * i);
        }
        let k = match bloc.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        for i in 0..k {
            o.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(o)
}

/// L'échéance (`exp`) d'un jeton JWT (`eyJ….….…`), lue sans le vérifier : rien n'est décidé sur son contenu, sauf
/// qu'il est périmé.
fn echeance_jwt(v: &str) -> Option<f64> {
    let t = v.trim();
    let t = if t.len() > 7 && t[..7].eq_ignore_ascii_case("bearer ") { t[7..].trim() } else { t };
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() != 3 || !parts[0].starts_with("eyJ") {
        return None;
    }
    let charge: Value = serde_json::from_slice(&base64(parts[1])?).ok()?;
    charge["exp"].as_f64()
}

/// Avant tout envoi : un jeton d'accès capturé (JWT, dans un en-tête rejoué) déjà périmé (ou qui le sera dans 5 s) ?
/// Son échéance. Le site n'est pas touché, la politesse ne compte rien : refais une capture courte.
pub fn jeton_expire(c: &Echange, h: &Horloge) -> Option<f64> {
    c.entetes
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("cookie"))
        .filter_map(|(_, v)| echeance_jwt(v))
        .filter(|exp| *exp <= h.epoch + 5.0)
        .reduce(f64::min)
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: Horloge = Horloge {
        epoch: 1_796_374_800.0,
        local: String::new(),
    };

    fn horloge() -> Horloge {
        Horloge {
            local: "2026-12-04T10:00:00".into(),
            ..H
        }
    }

    fn capture(methode: &str, statut: u16, mime: &str, reponse: Option<&str>) -> Echange {
        Echange {
            numero: 4,
            genre: "fetch".into(),
            methode: methode.into(),
            url: "https://api.exemple.fr/v1/compte?mois=2026-11".into(),
            document: "https://www.exemple.fr/espace".into(),
            statut: Some(statut),
            mime: mime.into(),
            reponse: reponse.map(String::from),
            ..Default::default()
        }
    }

    fn recu(statut: u64, type_: &str, corps: &str, entetes: Value) -> Resultat {
        Resultat {
            statut,
            texte: match statut {
                200 => "OK",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                429 => "Too Many Requests",
                503 => "Service Unavailable",
                _ => "",
            }
            .into(),
            type_: type_.into(),
            corps: corps.into(),
            taille: corps.len() as u64,
            entetes,
            ..Default::default()
        }
    }

    const COMPTE: &str = r#"{"titulaire":"DUPONT BANC","solde":12.5,"paiements":[{"date":"2026-11-05","montant":512.3,"libelle":"x"},{"date":"2026-10-05","montant":498.1}]}"#;

    fn json_capture_get() -> Echange {
        capture("GET", 200, "application/json", Some(COMPTE))
    }

    /// Aucun texte d'un verdict ne cite une valeur de la capture ni de la réponse, ni la requête de l'adresse.
    fn sans_valeur(v: &Verdict) {
        let t = format!("{} {} {} {:?}", v.resume(), v.raison, v.suite, v.manquants);
        for interdit in ["DUPONT", "12.5", "512", "498", "2026-11", "mois=", "secret-de-test"] {
            assert!(!t.contains(interdit), "« {interdit} » dans : {t}");
        }
    }

    #[test]
    fn mode_de_redirection() {
        assert_eq!(mode_redirection(&json_capture_get()), "manual");
        assert_eq!(mode_redirection(&capture("GET", 302, "", None)), "follow", "une capture déjà redirigée reste suivie");
        assert_eq!(mode_redirection(&capture("POST", 200, "application/json", None)), "follow", "une écriture suit");
        assert_eq!(mode_redirection(&capture("HEAD", 200, "", None)), "manual");
    }

    /// La table (capture, résultat) → verdict.
    #[test]
    fn table_des_verdicts() {
        let h = horloge();
        let c = json_capture_get();
        let ok = juger(&c, &recu(200, "application/json", COMPTE, json!({})), &h);
        assert_eq!((ok.etat, ok.raison.as_str()), (Etat::Conforme, ""));

        // 401 : session perdue.
        let v = juger(&c, &recu(401, "application/json", "{}", json!({})), &h);
        assert_eq!(v.etat, Etat::SessionPerdue);
        assert!(v.resume().starts_with("session perdue sur https://www.exemple.fr : 401 Unauthorized — rien d'autre n'est parti"), "{}", v.resume());
        assert!(v.suite.contains("`ecran onglet nouveau https://www.exemple.fr/`"), "{}", v.suite);
        sans_valeur(&v);

        // Lecture redirigée (non suivie) alors que la capture était un 200.
        let mut r = recu(0, "", "", json!({}));
        r.opaque = true;
        let v = juger(&c, &r, &h);
        assert_eq!(v.etat, Etat::SessionPerdue);
        assert!(v.raison.contains("redirigé, non suivi"), "{}", v.raison);

        // Capture 302, suivie : conforme.
        let c302 = capture("GET", 302, "", None);
        assert_eq!(juger(&c302, &recu(200, "application/pdf", "", json!({})), &h).etat, Etat::Conforme);

        // JSON attendu, HTML reçu avec un mot de passe.
        let mut r = recu(200, "text/html; charset=utf-8", "<html><form><input type=password name=mdp></form></html>", json!({}));
        r.pwd = true;
        let v = juger(&c, &r, &h);
        assert_eq!(v.etat, Etat::SessionPerdue);
        assert_eq!(
            v.raison,
            "page HTML avec mot de passe au lieu du JSON attendu {paiements: [{date: texte, libelle: texte, montant: nombre}] ×2, solde: nombre, titulaire: texte}"
        );
        sans_valeur(&v);

        // 403 + cf-mitigated : bloqué.
        let v = juger(&c, &recu(403, "text/html", "<html>…</html>", json!({"cf-mitigated": "challenge"})), &h);
        assert_eq!(v.etat, Etat::Bloque);
        assert!(v.resume().contains("anti-robot (403, en-tête cf-mitigated)") && v.resume().contains("pause 24 h"), "{}", v.resume());
        let v = juger(&c, &recu(403, "text/html", "<script src=/cdn-cgi/challenge-platform/x.js>", json!({})), &h);
        assert_eq!(v.etat, Etat::Bloque);
        assert!(v.raison.contains("challenge-platform"), "{}", v.raison);

        // 429 avec Retry-After en secondes, puis en date HTTP (comptée depuis l'en-tête Date du site).
        let v = juger(&c, &recu(429, "application/json", "{}", json!({"retry-after": "2"})), &h);
        assert_eq!((v.etat, v.reessayer_s), (Etat::Limite, Some(2)));
        assert!(v.resume().contains("limite les appels (429, réessayer dans 2 s)"), "{}", v.resume());
        assert!(v.suite.contains("relance après 10:00"), "{}", v.suite);
        let r = recu(429, "", "", json!({"retry-after": "Fri, 04 Dec 2026 10:00:00 GMT", "date": "Fri, 04 Dec 2026 09:30:00 GMT"}));
        let v = juger(&c, &r, &h);
        assert_eq!((v.etat, v.reessayer_s), (Etat::Limite, Some(1800)));
        assert!(v.suite.contains("relance après 10:30"), "{}", v.suite);
        // 503 : limite avec Retry-After, panne sans ; une page de maintenance HTML n'est jamais « session perdue ».
        assert_eq!(juger(&c, &recu(503, "", "", json!({"retry-after": "30"})), &h).etat, Etat::Limite);
        let v = juger(&c, &recu(503, "text/html", "<html>Maintenance</html>", json!({})), &h);
        assert_eq!(v.etat, Etat::ErreurSite);
        assert!(v.resume().contains("en panne (503"), "{}", v.resume());
        assert_eq!(juger(&c, &recu(404, "text/html", "<html>introuvable</html>", json!({})), &h).etat, Etat::Introuvable);
        assert_eq!(juger(&c, &recu(400, "application/json", "{}", json!({})), &h).etat, Etat::RequeteRefusee);

        // Clé obligatoire disparue.
        let v = juger(&c, &recu(200, "application/json", r#"{"titulaire":"x","solde_ttc":1,"paiements":[]}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::FormeChangee);
        assert_eq!(v.manquants, vec!["solde"]);
        assert!(v.resume().starts_with("le site a changé sa réponse : solde absent (attendu {paiements: "), "{}", v.resume());
        sans_valeur(&v);
        // Dans une liste : `date` et `montant` sont dans tous les éléments, `libelle` dans un seul.
        let v = juger(&c, &recu(200, "application/json", r#"{"titulaire":"x","solde":1,"paiements":[{"date":"d"}]}"#, json!({})), &h);
        assert_eq!(v.manquants, vec!["paiements.*.montant"]);
        // Clé optionnelle disparue (`libelle`) : conforme.
        let v = juger(&c, &recu(200, "application/json", r#"{"titulaire":"x","solde":1,"paiements":[{"date":"d","montant":2}]}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::Conforme, "{v:?}");
        // Liste vide : conforme ; null : conforme.
        for corps in [r#"{"titulaire":"x","solde":1,"paiements":[]}"#, r#"{"titulaire":null,"solde":1,"paiements":null}"#] {
            assert_eq!(juger(&c, &recu(200, "application/json", corps, json!({})), &h).etat, Etat::Conforme, "{corps}");
        }
        // Clé nouvelle seule : conforme, avec la note.
        let v = juger(&c, &recu(200, "application/json", r#"{"titulaire":"x","solde":1,"devise":"EUR","paiements":[{"date":"d","montant":2,"id":7}]}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::Conforme);
        assert_eq!(v.raison, "champs nouveaux : devise, paiements.*.id");
        sans_valeur(&v);
        // Plus du JSON du tout (et pas du HTML).
        let v = juger(&c, &recu(200, "text/plain", "ok", json!({})), &h);
        assert_eq!(v.etat, Etat::FormeChangee);
        assert!(v.raison.starts_with("réponse text/plain qui n'est plus du JSON"), "{}", v.raison);
    }

    #[test]
    fn jetons_et_liens_signes() {
        let h = horloge();
        // 401 sur un échange qui portait une Authorization : le message dit le jeton, pas seulement la session.
        let mut c = json_capture_get();
        c.entetes = vec![("Authorization".into(), "Bearer secret-de-test".into())];
        let v = juger(&c, &recu(401, "", "", json!({})), &h);
        assert_eq!(v.etat, Etat::SessionPerdue);
        assert!(v.raison.contains("jeton d'accès capturé (Authorization) est refusé") && v.suite.contains("capture courte"), "{v:?}");
        sans_valeur(&v);
        // 403 sur un échange avec un jeton anti-CSRF : dit.
        let mut c = json_capture_get();
        c.entetes = vec![("X-CSRF-Token".into(), "secret-de-test".into())];
        let v = juger(&c, &recu(403, "application/json", "{}", json!({})), &h);
        assert!(v.suite.contains("jeton anti-CSRF figé probable"), "{}", v.suite);
        sans_valeur(&v);
        // Un lien signé : 403 ou 410 → « lien à usage unique ».
        let mut c = capture("GET", 200, "application/pdf", None);
        c.url = "https://docs.exemple.fr/attestation.pdf?X-Amz-Signature=abc&X-Amz-Expires=60".into();
        let v = juger(&c, &recu(403, "application/xml", "<Error/>", json!({})), &h);
        assert_eq!(v.etat, Etat::Introuvable);
        assert!(v.resume().contains("lien signé à usage unique"), "{}", v.resume());
        assert!(!v.resume().contains("abc"));

        // Jeton JWT capturé, déjà périmé : refusé avant l'envoi ; valide : rien.
        let jwt = |exp: u64| {
            let b64 = |s: &str| {
                const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
                let b = s.as_bytes();
                let mut o = String::new();
                for ch in b.chunks(3) {
                    let n = (u32::from(ch[0]) << 16) | (u32::from(*ch.get(1).unwrap_or(&0)) << 8) | u32::from(*ch.get(2).unwrap_or(&0));
                    for i in 0..=ch.len() {
                        o.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
                    }
                }
                o
            };
            format!("{}.{}.sig", b64(r#"{"alg":"HS256","typ":"JWT"}"#), b64(&format!(r#"{{"sub":"x","exp":{exp}}}"#)))
        };
        let mut c = json_capture_get();
        c.entetes = vec![("Authorization".into(), format!("Bearer {}", jwt(1_796_374_000)))];
        assert_eq!(jeton_expire(&c, &h), Some(1_796_374_000.0));
        c.entetes = vec![("Authorization".into(), format!("Bearer {}", jwt(1_796_378_400)))];
        assert_eq!(jeton_expire(&c, &h), None, "valide une heure encore");
        c.entetes = vec![("X-Jeton".into(), jwt(1))];
        assert_eq!(jeton_expire(&c, &h), Some(1.0), "dans un autre en-tête aussi");
        c.entetes = vec![("Authorization".into(), "Bearer opaque-pas-un-jwt".into())];
        assert_eq!(jeton_expire(&c, &h), None);
    }

    #[test]
    fn ecriture_et_echecs() {
        let h = horloge();
        // Une écriture suivie jusqu'à une page de connexion : jamais un ✓.
        let c = capture("POST", 201, "application/json", Some(r#"{"id":3}"#));
        let mut r = recu(200, "text/html", "<input type=\"password\">", json!({}));
        r.pwd = true;
        let v = juger(&c, &r, &h);
        assert_eq!(v.etat, Etat::SessionPerdue);
        assert!(v.resume().contains("l'écriture n'a sans doute pas été faite"), "{}", v.resume());
        // Une écriture suivie d'un 303 vers une page ordinaire : conforme.
        assert_eq!(juger(&c, &recu(200, "text/html", "<html>merci</html>", json!({})), &h).etat, Etat::Conforme);
        // fetch échoué : une lecture n'a rien pu modifier ; une écriture est peut-être partie.
        let v = juger_echec(&json_capture_get(), "Failed to fetch");
        assert_eq!(v.etat, Etat::EchecReseau);
        assert!(v.suite.starts_with("une lecture : rien n'a pu être modifié"), "{}", v.suite);
        assert!(juger_echec(&c, "Failed to fetch").suite.contains("peut-être partie"));
        // L'onglet ouvert est arrivé ailleurs : session perdue, l'appel n'est pas parti.
        let v = onglet_ailleurs(&json_capture_get(), "https://connexion.exemple.fr");
        assert_eq!((v.etat, v.parti), (Etat::SessionPerdue, false));
        assert!(v.resume().ends_with("— l'appel n'est pas parti"), "{}", v.resume());
        assert_eq!(v.donnees()["verdict"], "session_perdue");
    }

    /// Une page de connexion en 2xx n'est jamais conforme, quel que soit le type capturé (critique des relecteurs du
    /// 04/12 : capture 302 suivie jusqu'à /connexion, capture PDF servie par la page de connexion en place).
    #[test]
    fn pages_de_connexion_en_2xx() {
        let h = horloge();
        let connexion = "<html><form><input name=identifiant><input type=password name=mdp></form></html>";
        let suivi = |statut: u64, type_: &str, corps: &str, finale: &str| {
            let mut r = recu(statut, type_, corps, json!({}));
            r.redirige = json!(true);
            r.url = json!(finale);
            r.pwd = champ_mot_de_passe(corps);
            r
        };
        let mut c302 = capture("GET", 302, "text/html", None);
        c302.url = "https://www.exemple.fr/attestation/telecharger?annee=2026".into();
        c302.entetes_rep = vec![("Location".into(), "/fichiers/attestation.pdf?signature=secret-de-test".into())];

        // (A) Capture 302 (lien vers une attestation), suivie : la session tombée, le site redirige vers /connexion,
        // 200 HTML avec un mot de passe.
        let v = juger(&c302, &suivi(200, "text/html; charset=utf-8", connexion, "https://www.exemple.fr/connexion?retour=x"), &h);
        assert_eq!(v.etat, Etat::SessionPerdue, "{v:?}");
        assert_eq!(v.raison, "une page de connexion (champ mot de passe) en réponse, après redirection vers https://www.exemple.fr");
        assert!(v.resume().starts_with("session perdue sur https://www.exemple.fr : ") && v.resume().ends_with("rien d'autre n'est parti"));
        sans_valeur(&v);
        // … même sans mot de passe (identifiant d'abord, clavier virtuel) : l'adresse finale est celle d'une connexion.
        let sans_mdp = "<html><form><input name=identifiant><button>Suivant</button></form></html>";
        let v = juger(&c302, &suivi(200, "text/html", sans_mdp, "https://www.exemple.fr/identification/etape-1"), &h);
        assert_eq!(v.etat, Etat::SessionPerdue, "{v:?}");
        assert!(v.raison.contains("l'adresse d'une page de connexion"), "{}", v.raison);
        sans_valeur(&v);
        // … ou une page HTML sur une autre origine que la destination capturée (FranceConnect).
        let v = juger(&c302, &suivi(200, "text/html", "<html>Choisissez un compte</html>", "https://fc.exemple.org/accueil"), &h);
        assert_eq!(v.etat, Etat::SessionPerdue, "{v:?}");
        assert!(v.raison.contains("sur https://fc.exemple.org, une autre origine que la destination capturée (https://www.exemple.fr)"), "{}", v.raison);
        sans_valeur(&v);
        // Le cas ordinaire : la redirection suivie jusqu'au fichier, ou jusqu'à la page HTML capturée.
        let mut pdf = suivi(200, "application/pdf", "JVBERi0=", "https://www.exemple.fr/fichiers/attestation.pdf?signature=autre");
        pdf.base64 = true;
        assert_eq!(juger(&c302, &pdf, &h).etat, Etat::Conforme);
        let mut cpage = c302.clone();
        cpage.entetes_rep = vec![("location".into(), "https://www.exemple.fr/espace/accueil".into())];
        assert_eq!(juger(&cpage, &suivi(200, "text/html", "<html>Accueil</html>", "https://www.exemple.fr/espace/accueil/"), &h).etat, Etat::Conforme);
        // Une adresse capturée qui menait déjà à une connexion (le lien « se connecter ») : son arrivée n'est pas jugée.
        let mut clogin = c302.clone();
        clogin.entetes_rep = vec![("Location".into(), "/login".into())];
        assert_eq!(juger(&clogin, &suivi(200, "text/html", sans_mdp, "https://www.exemple.fr/login"), &h).etat, Etat::Conforme);

        // (B) Capture 200 application/pdf : le site rend sa page de connexion en place, 200, avec ou sans mot de passe.
        let mut cpdf = capture("GET", 200, "application/pdf", Some("JVBERi0xLjQ="));
        cpdf.base64 = true;
        let mut r = recu(200, "text/html; charset=utf-8", connexion, json!({}));
        r.pwd = true;
        let v = juger(&cpdf, &r, &h);
        assert_eq!(v.etat, Etat::SessionPerdue, "{v:?}");
        assert_eq!(v.raison, "page HTML avec mot de passe au lieu du application/pdf capturé");
        sans_valeur(&v);
        assert_eq!(juger(&cpdf, &recu(200, "text/html", sans_mdp, json!({})), &h).etat, Etat::SessionPerdue);
        // Le PDF reçu : conforme ; un XML capturé et reçu (commence par « < ») aussi.
        let mut r = recu(200, "application/pdf", "JVBERi0xLjQ=", json!({}));
        r.base64 = true;
        assert_eq!(juger(&cpdf, &r, &h).etat, Etat::Conforme);
        let cxml = capture("GET", 200, "application/xml", Some("<releve/>"));
        assert_eq!(juger(&cxml, &recu(200, "application/xml", "<releve n=\"2\"/>", json!({})), &h).etat, Etat::Conforme);

        // Une page HTML capturée : un champ de mot de passe qu'elle n'avait pas → session perdue ; la page capturée en
        // avait un (changer son mot de passe) → conforme.
        let chtml = capture("GET", 200, "text/html", Some("<html><h1>Mes documents</h1></html>"));
        let mut r = recu(200, "text/html", connexion, json!({}));
        r.pwd = true;
        assert_eq!(juger(&chtml, &r, &h).etat, Etat::SessionPerdue);
        assert_eq!(juger(&chtml, &recu(200, "text/html", "<html><h1>Mes documents</h1></html>", json!({})), &h).etat, Etat::Conforme);
        let csecu = capture("GET", 200, "text/html", Some("<form><input type=\"password\" name=nouveau></form>"));
        assert_eq!(juger(&csecu, &r, &h).etat, Etat::Conforme);

        // Une écriture suivie jusqu'à une connexion sans mot de passe : jamais un ✓ ; jusqu'à sa page « merci » : ✓.
        let mut cpost = capture("POST", 303, "text/html", None);
        cpost.entetes_rep = vec![("Location".into(), "/merci".into())];
        let v = juger(&cpost, &suivi(200, "text/html", sans_mdp, "https://api.exemple.fr/connexion"), &h);
        assert_eq!(v.etat, Etat::SessionPerdue, "{v:?}");
        assert!(v.resume().contains("l'écriture n'a sans doute pas été faite"), "{}", v.resume());
        assert_eq!(juger(&cpost, &suivi(200, "text/html", "<html>merci</html>", "https://api.exemple.fr/merci"), &h).etat, Etat::Conforme);
    }

    #[test]
    fn adresses_de_connexion() {
        for p in ["/connexion", "/fr/login.html", "/oauth2/authorize", "/realms/x/protocol/openid-connect/auth", "/sso", "/Identification/etape-1"] {
            assert!(chemin_de_connexion(p), "{p}");
        }
        for p in ["/fichiers/attestation.pdf", "/espace/accueil", "/assos/dossiers", "/auteurs", "/connectes"] {
            assert!(!chemin_de_connexion(p), "{p}");
        }
        let mut c = capture("GET", 302, "", None);
        for (loc, attendu) in [
            ("/b/c", ("https://api.exemple.fr", "/b/c")),
            ("c?x=1", ("https://api.exemple.fr", "/v1/c")),
            ("//cdn.exemple.fr/f.pdf", ("https://cdn.exemple.fr", "/f.pdf")),
            ("HTTPS://Docs.Exemple.fr/a?retour=https://x", ("https://docs.exemple.fr", "/a")),
        ] {
            c.entetes_rep = vec![("Location".into(), loc.into())];
            assert_eq!(destination_capturee(&c), Some((attendu.0.to_string(), attendu.1.to_string())), "{loc}");
        }
    }

    /// Relecture finale du 04/12 (C7) : un objet indexé par une donnée (un IBAN, une adresse électronique) — ses clés
    /// ne sont pas des champs : le verdict ne les nomme ni « absentes » (un compte de moins n'est pas une forme
    /// changée), ni « nouvelles », ni dans la forme attendue ; un champ qui manque SOUS une telle clé non plus.
    #[test]
    fn le_verdict_ne_nomme_pas_une_cle_de_donnees() {
        let h = horloge();
        let c = capture(
            "GET",
            200,
            "application/json",
            Some(r#"{"comptes":{"FR7630001007941234567890185":{"solde":1},"FR7612345678901234567890123":{"solde":2}},"total":2}"#),
        );
        let dit = |v: &Verdict| format!("{} {} {} {:?}", v.resume(), v.raison, v.suite, v.manquants);
        // Un compte de moins, un autre de plus (indexé par une adresse) : conforme, sans rien nommer.
        let r = recu(200, "application/json", r#"{"comptes":{"FR7630001007941234567890185":{"solde":1},"jean.dupont@exemple.fr":{"solde":3}},"total":2}"#, json!({}));
        let v = juger(&c, &r, &h);
        assert_eq!(v.etat, Etat::Conforme, "{v:?}");
        assert!(!dit(&v).contains("FR76") && !dit(&v).contains("dupont"), "{}", dit(&v));
        // Un vrai champ disparu : dit, et la forme attendue écrit `‹clé›`.
        let v = juger(&c, &recu(200, "application/json", r#"{"comptes":{}}"#, json!({})), &h);
        assert_eq!((v.etat, v.manquants.clone()), (Etat::FormeChangee, vec!["total".to_string()]));
        assert!(dit(&v).contains("{comptes: {‹clé›: {solde: nombre}}, total: nombre}") && !dit(&v).contains("FR76"), "{}", dit(&v));
        // Une page de connexion à la place : la raison ne cite pas l'IBAN non plus.
        let v = juger(&c, &recu(200, "text/html", "<html><form><input type=password></form></html>", json!({})), &h);
        assert!(v.etat == Etat::SessionPerdue && !dit(&v).contains("FR76"), "{}", dit(&v));
    }

    /// Reprise de C7 : pour ne nommer aucune clé à l'allure d'une donnée, le verdict les SAUTAIT, avec tout ce
    /// qu'elles portent — une erreur JSON en 200 à la place d'un objet indexé était jugée conforme. Ces clés ne sont
    /// toujours pas nommées, mais elles comptent : « ‹clé› » tient leur place, comme `*` celle d'une liste.
    #[test]
    fn le_verdict_voit_encore_une_erreur_a_la_place_d_un_objet_indexe() {
        let h = horloge();
        let dit = |v: &Verdict| format!("{} {} {} {:?}", v.resume(), v.raison, v.suite, v.manquants);
        // Un objet indexé en tête (la forme exacte du constat).
        let c = capture("GET", 200, "application/json", Some(r#"{"FR7630001007941234567890185": {"solde": 1}, "VAL-CLE-DUPONT Jean": 3}"#));
        for corps in [r#"{"erreur":"session expiree","code":"AUTH"}"#, "{}", "[]"] {
            let v = juger(&c, &recu(200, "application/json", corps, json!({})), &h);
            assert_eq!(v.etat, Etat::FormeChangee, "{corps} : {v:?}");
            assert!(!dit(&v).contains("FR76") && !dit(&v).contains("DUPONT"), "{}", dit(&v));
        }
        // Témoin : d'autres comptes, la même forme — conforme, sans rien nommer.
        let v = juger(&c, &recu(200, "application/json", r#"{"FR7612345678901234567890123": {"solde": 9}}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::Conforme, "{v:?}");
        assert!(!dit(&v).contains("FR76"), "{}", dit(&v));
        // Un objet indexé sous un champ : remplacé par un texte, ou ses éléments sans leur champ.
        let c = capture("GET", 200, "application/json", Some(r#"{"comptes": {"FR7630001007941234567890185": {"solde": 1}}}"#));
        let v = juger(&c, &recu(200, "application/json", r#"{"comptes":"indisponible"}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::FormeChangee, "{v:?}");
        let v = juger(&c, &recu(200, "application/json", r#"{"comptes":{"FR7612345678901234567890123":{"erreur":"x"}}}"#, json!({})), &h);
        assert_eq!((v.etat, v.manquants.clone()), (Etat::FormeChangee, vec!["comptes.‹clé›.solde".to_string()]), "{v:?}");
        // Des clés accentuées, avec une espace ou qui commencent par un chiffre comptent encore (sans être nommées).
        let c = capture("GET", 200, "application/json", Some(r#"{"prénom": "x", "Date de naissance": "y", "2fa": true}"#));
        let v = juger(&c, &recu(200, "application/json", r#"{"erreur":"x"}"#, json!({})), &h);
        assert_eq!((v.etat, v.manquants.clone()), (Etat::FormeChangee, vec!["‹clé›".to_string()]), "{v:?}");
        let v = juger(&c, &recu(200, "application/json", r#"{"prénom": "z", "Date de naissance": "y", "2fa": false}"#, json!({})), &h);
        assert_eq!(v.etat, Etat::Conforme, "{v:?}");
    }

    #[test]
    fn champ_de_mot_de_passe() {
        assert!(champ_mot_de_passe("<INPUT name=x TYPE = \"password\">"));
        assert!(champ_mot_de_passe("<input type='password'/>"));
        assert!(!champ_mot_de_passe("<input type=\"text\" placeholder=\"password\">"));
    }
}
