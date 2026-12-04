//! Le caviardage à la source : mots de passe, codes et jetons de réponse retirés avant d'écrire la capture (lot L2).
//!
//! Une capture propre. Le but n'est pas de faire la leçon à qui se connecte : c'est qu'une connexion capturée ne soit
//! jamais rejouée (un portail qui n'admet qu'une tentative bloque le compte) et qu'aucun secret ne dorme dans un
//! fichier. [`super::Releve`] applique ce qui suit à chaque échange AVANT de le ranger : avant le HAR, `meta.json`,
//! le décompte (3 000 échanges, 64 Mo) et tout `voir`. Le masque d'affichage (`--valeurs`) ne change pas.
//!
//! - Noms FORTS ([`nom_fort`]) : une liste à part de celle du masque, qui serait trop large pour détruire une donnée
//!   (`code_postal` reste rejouable). Leur valeur devient [`MARQUE`] dans un corps urlencoded (encodée), JSON (toute
//!   profondeur) ou une adresse ; un corps multipart n'est pas gardé. Le nom d'un champ `type=password` lu dans une
//!   page capturée devient fort pour la suite de la capture.
//! - Retour d'authentification ([`adresse`]) : `code`, `ticket`, `state`, `SAMLResponse`, `id_token`,
//!   `access_token` retirés d'une adresse qui en a l'air (requête, `Location` d'une réponse, `Referer`, page
//!   d'origine).
//! - Réponses : feuilles JSON aux noms forts ou de jeton, champs HTML de mot de passe et anti-CSRF, `<meta csrf>`,
//!   en-têtes de réponse aux noms secrets (inutiles au rejeu) ; un corps binaire n'est jamais gardé (son type et sa
//!   taille seulement).
//! - Gardés tels quels : `Authorization` et les en-têtes anti-CSRF des REQUÊTES, dont le rejeu a besoin (le HAR est
//!   privé, 0600).
//!
//! [`MARQUE`] n'est jamais une valeur rejouable : un échange qui la porte, une connexion ([`est_connexion`]) ou un
//! envoi multipart non gardé ne se rejouent pas ([`refus`]), même avec `--ecrire`. Un compte rendu ([`compte_rendu`])
//! ne donne que des nombres : ni valeur, ni nom de champ.
//!
//! Le filtre de capture vit ici aussi : `--site` ([`valider_sites`], [`site_par_defaut`]) et le juge des sites de santé
//! de la plateforme ([`Juge`]), jamais gardés ni rejoués. Les listes propres à un poste restent dans son code.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{corps_json, court, decoder, decouper, encoder, entete, est_formulaire, paires, Echange, Meta};

/// Ce qui remplace une valeur retirée. Jamais une valeur rejouable.
pub const MARQUE: &str = "‹caviardé›";

/// Ce que promet une capture qui démarre (la preuve de `capturer`).
pub const PROMESSE: &str = "mots de passe, codes et jetons retirés avant l'écriture ; une connexion ne se rejoue \
    jamais ; sites de santé jamais gardés";

/// La marque dans une adresse ou un formulaire (encodée).
fn marque_url() -> String {
    encoder(MARQUE)
}

/// La sorte d'un nom fort (pour le compte rendu, et pour reconnaître une connexion).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sorte {
    /// Mot de passe, code confidentiel.
    MotDePasse,
    /// Code à usage unique ou code PIN : il fait aussi une connexion.
    Code,
    /// Cryptogramme d'une carte.
    Carte,
    /// Jeton ou secret d'application (`access_token`, `client_secret`, assertion SAML…).
    Jeton,
}

/// Un nom compacté : en minuscules, sans accent, lettres et chiffres seulement (`Mot_de_passe` → `motdepasse`,
/// `clé` → `cle`).
fn compact(nom: &str) -> String {
    super::plage::sans_accent(nom).chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Un nom FORT : sa valeur est retirée de la capture, où qu'elle soit (corps, adresse, réponse). Comparé compacté.
pub fn nom_fort(nom: &str) -> Option<Sorte> {
    let c = compact(nom);
    if c.is_empty() {
        return None;
    }
    const MDP: [&str; 4] = ["pass", "passe", "pwd", "mdp"];
    // `codeacces`, `codeperso` : le « code d'accès » ou « code personnel » d'un espace en ligne, fort même quand la
    // page de connexion n'a pas été capturée (son nom n'a pas pu être appris).
    const DANS_MDP: [&str; 9] = [
        "password",
        "passwd",
        "passcode",
        "passphrase",
        "motdepasse",
        "confidentiel",
        "codesecret",
        "codeacces",
        "codeperso",
    ];
    const CODES: [&str; 3] = ["otp", "totp", "pin"];
    const CARTE: [&str; 7] = ["cvv", "cvc", "cryptogramme", "pan", "cardnumber", "numerocarte", "numerodecarte"];
    const JETONS: [&str; 5] = ["accesstoken", "refreshtoken", "idtoken", "assertion", "samlresponse"];
    let mot = |l: &[&str]| l.contains(&c.as_str());
    let bords = |m: &str| c.starts_with(m) || c.ends_with(m);
    if mot(&MDP) || DANS_MDP.iter().any(|m| c.contains(m)) || bords("pwd") || bords("mdp") {
        Some(Sorte::MotDePasse)
    } else if mot(&CODES) {
        Some(Sorte::Code)
    } else if mot(&CARTE) {
        Some(Sorte::Carte)
    } else if mot(&JETONS) || (c.contains("secret") && !c.contains("secretari")) {
        Some(Sorte::Jeton)
    } else {
        None
    }
}

/// Une valeur qui a la forme d'un jeton JWT (`eyJ….….…`), quel que soit son nom.
fn jwt(s: &str) -> bool {
    let p: Vec<&str> = s.split('.').collect();
    s.starts_with("eyJ")
        && p.len() == 3
        && p[0].len() >= 10
        && p[1].len() >= 2
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.=".contains(c))
}

/// Un nom de jeton ou de session dans une RÉPONSE (jamais rejouée : rien à préserver) : plus large que les noms forts,
/// sans les mots du masque d'affichage qui détruiraient une donnée (`code`, `key`, `iban`, `nir`, `sig`…).
fn nom_de_jeton(nom: &str) -> bool {
    const DANS: [&str; 12] = [
        "token", "jeton", "csrf", "xsrf", "apikey", "cleapi", "sessionid", "sessid", "jwt", "nonce", "viewstate",
        "eventvalidation",
    ];
    let c = compact(nom);
    DANS.iter().any(|m| c.contains(m)) || matches!(c.as_str(), "sid" | "session" | "bearer" | "cle" | "clef")
}

/// Les chiffres d'une valeur écrite comme un numéro (espaces et tirets permis) ; `None` : autre chose qu'un numéro.
fn chiffres(v: &str) -> Option<Vec<u32>> {
    let c: Option<Vec<u32>> = v.chars().filter(|c| !matches!(c, ' ' | '-')).map(|c| c.to_digit(10)).collect();
    c.filter(|c| !c.is_empty())
}

/// Une valeur à l'allure d'un numéro de carte bancaire : 16 chiffres (2… à 6…) ou 15 (34…, 37…), clé de Luhn juste.
/// Treize chiffres n'en sont pas (un CIP, un code-barres), ni quatorze (un SIRET). Retirée d'une RÉPONSE et masquée
/// à l'affichage ; dans un ENVOI, seul le voisinage d'un cryptogramme la désigne ([`suite_de_carte`]) : un numéro de
/// commande de seize chiffres reste rejouable.
pub(super) fn numero_de_carte(v: &str) -> bool {
    let Some(c) = chiffres(v) else { return false };
    let forme = match c.len() {
        16 => (2..=6).contains(&c[0]),
        15 => c[0] == 3 && matches!(c[1], 4 | 7),
        _ => false,
    };
    let double = |d: u32| if d * 2 > 9 { d * 2 - 9 } else { d * 2 };
    forme && c.iter().rev().enumerate().map(|(i, d)| if i % 2 == 1 { double(*d) } else { *d }).sum::<u32>() % 10 == 0
}

/// À côté d'un cryptogramme (même objet, même formulaire), toute suite de 13 à 19 chiffres est un numéro de carte, clé
/// juste ou non.
fn suite_de_carte(v: &str) -> bool {
    chiffres(v).is_some_and(|c| (13..=19).contains(&c.len()))
}

// ---------------------------------------------------------------------------------------------------------------
// Le bilan : des nombres, jamais une valeur ni un nom.

/// Ce qui a été retiré à la capture, par sorte.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bilan {
    /// Mots de passe et codes confidentiels retirés des envois.
    #[serde(default)]
    pub mots_de_passe: u32,
    /// Codes à usage unique, PIN, cryptogrammes retirés des envois.
    #[serde(default)]
    pub codes: u32,
    /// Jetons et secrets d'application retirés des envois.
    #[serde(default)]
    pub jetons_envoi: u32,
    /// Jetons retirés des réponses (JSON, champs HTML, en-têtes).
    #[serde(default)]
    pub jetons_reponse: u32,
    /// Codes et jetons retirés d'une adresse (requête, `Location`).
    #[serde(default)]
    pub adresses: u32,
    /// Corps de réponse binaires non gardés.
    #[serde(default)]
    pub binaires: u32,
    /// Envois multipart non gardés.
    #[serde(default)]
    pub multiparts: u32,
}

impl Bilan {
    /// Les valeurs retirées (les corps non gardés à part).
    pub fn valeurs(&self) -> u32 {
        self.mots_de_passe + self.codes + self.jetons_envoi + self.jetons_reponse + self.adresses
    }

    pub fn ajouter(&mut self, b: &Bilan) {
        self.mots_de_passe += b.mots_de_passe;
        self.codes += b.codes;
        self.jetons_envoi += b.jetons_envoi;
        self.jetons_reponse += b.jetons_reponse;
        self.adresses += b.adresses;
        self.binaires += b.binaires;
        self.multiparts += b.multiparts;
    }

    fn envoi(&mut self, s: Sorte) {
        match s {
            Sorte::MotDePasse => self.mots_de_passe += 1,
            Sorte::Code | Sorte::Carte => self.codes += 1,
            Sorte::Jeton => self.jetons_envoi += 1,
        }
    }
}

fn nombre(n: u64, un: &str, plusieurs: &str) -> String {
    format!("{n} {}", if n == 1 { un } else { plusieurs })
}

/// Le compte rendu d'une capture écrite : des NOMBRES seulement (ni valeur, ni nom de champ du site).
/// « caviardé à l'écriture : 1 mot de passe, 2 jetons de réponse, 1 code dans une adresse ; 3 corps binaires non
/// gardés ; 12 échanges hors des sites demandés ».
pub fn compte_rendu(m: &Meta) -> String {
    let c = &m.caviardage;
    let valeurs: Vec<String> = [
        (c.mots_de_passe, "mot de passe", "mots de passe"),
        (
            c.codes,
            "code secret (code à usage unique, PIN ou carte)",
            "codes secrets (code à usage unique, PIN ou carte)",
        ),
        (c.jetons_envoi, "jeton envoyé", "jetons envoyés"),
        (c.jetons_reponse, "jeton de réponse", "jetons de réponse"),
        (c.adresses, "code dans une adresse", "codes dans une adresse"),
    ]
    .into_iter()
    .filter(|(n, _, _)| *n > 0)
    .map(|(n, un, plusieurs)| nombre(u64::from(n), un, plusieurs))
    .collect();
    let mut parties = vec![if valeurs.is_empty() {
        "rien à caviarder à l'écriture".to_string()
    } else {
        format!("caviardé à l'écriture : {}", valeurs.join(", "))
    }];
    let autres = [
        (u64::from(c.binaires), "corps binaire non gardé", "corps binaires non gardés"),
        (u64::from(c.multiparts), "envoi multipart non gardé", "envois multipart non gardés"),
        (m.hors_sites as u64, "échange hors des sites demandés", "échanges hors des sites demandés"),
        (m.ecartes_sante as u64, "échange d'un site de santé écarté", "échanges de sites de santé écartés"),
        (m.ecartes_tiers as u64, "échange du compte d'un tiers écarté", "échanges du compte d'un tiers écartés"),
    ];
    parties.extend(autres.into_iter().filter(|(n, _, _)| *n > 0).map(|(n, un, plusieurs)| nombre(n, un, plusieurs)));
    parties.join(" ; ")
}

// ---------------------------------------------------------------------------------------------------------------
// Les adresses.

/// Les noms d'un retour d'authentification, retirés d'une adresse qui en a l'air.
const RETOUR: [&str; 8] =
    ["code", "ticket", "state", "samlresponse", "idtoken", "accesstoken", "refreshtoken", "sessionstate"];

/// Le chemin d'une adresse (absolue ou relative), sans requête ni fragment, en minuscules.
fn chemin_de(u: &str) -> String {
    let sans = u.split(['?', '#']).next().unwrap_or(u);
    let chemin = match sans.find("://") {
        Some(i) => {
            let r = &sans[i + 3..];
            r.find('/').map(|j| &r[j..]).unwrap_or("/")
        }
        None => sans,
    };
    chemin.to_lowercase()
}

/// Les mots d'un chemin : suites de lettres et de chiffres.
fn mots(chemin: &str) -> impl Iterator<Item = &str> {
    chemin.split(|c: char| !c.is_ascii_alphanumeric()).filter(|m| !m.is_empty())
}

/// Un chemin de retour d'authentification : rappel, OAuth, SSO, CAS, SAML, connexion, autorisation.
fn chemin_d_authentification(chemin: &str) -> bool {
    mots(chemin).any(|m| {
        m.contains("callback")
            || m.starts_with("oauth")
            || m.starts_with("authoriz")
            || m.contains("login")
            || m.contains("connexion")
            || matches!(m, "sso" | "cas" | "saml")
    })
}

/// Les paires `a=b&c=d` dont le nom est jugé secret par `juger`, valeur remplacée par la marque (encodée) ; le reste
/// garde son encodage d'origine. Rend le texte et la sorte de chaque valeur retirée (une valeur vide ne compte pas).
fn caviarder_paires(q: &str, juger: &dyn Fn(&str) -> Option<Sorte>) -> (String, Vec<Sorte>) {
    let mut retires = vec![];
    let marque = marque_url();
    // À côté d'un cryptogramme, le numéro de la carte part aussi, quel que soit son nom.
    let carte = paires(q).iter().any(|(k, _)| nom_fort(k) == Some(Sorte::Carte));
    let v: Vec<String> = q
        .split('&')
        .map(|p| match p.split_once('=') {
            // Une requête GraphQL portée par un formulaire ou par l'adresse (`query=mutation { … }`, reprise de C4 :
            // seul un corps JSON était lu) : son texte, sans la valeur de ses arguments au nom secret.
            Some((k, val)) if decoder(k, true).eq_ignore_ascii_case("query") && decoder(val, true).contains('{') => {
                let (texte, sortes) = caviarder_graphql(&decoder(val, true), juger);
                if sortes.is_empty() {
                    p.to_string()
                } else {
                    retires.extend(sortes);
                    format!("{k}={}", encoder(&texte))
                }
            }
            Some((k, val)) if !val.is_empty() && val != marque => {
                match juger(&decoder(k, true)).or_else(|| (carte && suite_de_carte(&decoder(val, true))).then_some(Sorte::Carte)) {
                    Some(s) => {
                        retires.push(s);
                        format!("{k}={marque}")
                    }
                    None => p.to_string(),
                }
            }
            _ => p.to_string(),
        })
        .collect();
    (v.join("&"), retires)
}

/// Une adresse sans ses secrets : (adresse, nombre de valeurs retirées). Les noms forts toujours ; les noms d'un retour
/// d'authentification quand l'adresse en a l'air (chemin de connexion ou de rappel, ou `code` ET `state`), dans la
/// requête comme dans le fragment ; un JWT dans le chemin.
pub fn adresse(u: &str) -> (String, u32) {
    let (avant, fragment) = match u.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (u, None),
    };
    let (base, requete) = match avant.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (avant, None),
    };
    let presents: BTreeSet<String> = [requete, fragment]
        .into_iter()
        .flatten()
        .flat_map(|q| paires(q).into_iter().map(|(k, _)| compact(&k)))
        .collect();
    let retour =
        chemin_d_authentification(&chemin_de(base)) || (presents.contains("code") && presents.contains("state"));
    let juger = |k: &str| {
        nom_fort(k).or_else(|| (retour && RETOUR.contains(&compact(k).as_str())).then_some(Sorte::Jeton))
    };
    let mut n = 0u32;
    // Un JWT dans le chemin (lien magique, session dans l'adresse).
    let debut = base.find("://").map(|i| i + 3).unwrap_or(0);
    let base = match base[debut..].find('/') {
        Some(j) => {
            let (tete, chemin) = base.split_at(debut + j);
            let segs: Vec<String> = chemin
                .split('/')
                .map(|s| {
                    if jwt(&decoder(s, false)) {
                        n += 1;
                        marque_url()
                    } else {
                        s.to_string()
                    }
                })
                .collect();
            format!("{tete}{}", segs.join("/"))
        }
        None => base.to_string(),
    };
    let mut sortie = base;
    if let Some(q) = requete {
        let (q, r) = caviarder_paires(q, &juger);
        n += r.len() as u32;
        sortie = format!("{sortie}?{q}");
    }
    if let Some(f) = fragment {
        let f = if f.contains('=') {
            let (f, r) = caviarder_paires(f, &juger);
            n += r.len() as u32;
            f
        } else {
            f.to_string()
        };
        sortie = format!("{sortie}#{f}");
    }
    (sortie, n)
}

// ---------------------------------------------------------------------------------------------------------------
// Les corps.

/// Une valeur JSON qui n'a rien à cacher (rien, vide, déjà caviardée).
fn vide(x: &Value) -> bool {
    x.is_null() || x.as_str().is_some_and(|s| s.is_empty() || s == MARQUE)
}

/// Les valeurs JSON dont le nom est jugé secret (toute profondeur) deviennent la marque ; dans une `reponse`, aussi
/// celles qui ont la forme d'un JWT, quel que soit leur nom, et les valeurs simples au nom de jeton ou de session
/// ([`nom_de_jeton`] ; un objet `session` est parcouru) : un jeton émis ne sert jamais au rejeu ; un ENVOI garde les
/// siens, rejoués comme `Authorization`.
fn caviarder_json(v: &mut Value, juger: &dyn Fn(&str) -> Option<Sorte>, reponse: bool, retires: &mut Vec<Sorte>) {
    match v {
        Value::Object(o) => {
            // À côté d'un cryptogramme, le numéro de la carte part aussi, quel que soit son nom (envoi ou réponse).
            let carte = o.keys().any(|k| nom_fort(k) == Some(Sorte::Carte));
            for (k, x) in o.iter_mut() {
                match juger(k) {
                    Some(s) if !vide(x) => {
                        *x = json!(MARQUE);
                        retires.push(s);
                    }
                    Some(_) => {}
                    None if carte && !x.is_object() && !x.is_array() && suite_de_carte(&super::texte_de(x)) => {
                        *x = json!(MARQUE);
                        retires.push(Sorte::Carte);
                    }
                    None if reponse && !x.is_object() && !x.is_array() && !vide(x) && nom_de_jeton(k) => {
                        *x = json!(MARQUE);
                        retires.push(Sorte::Jeton);
                    }
                    None => caviarder_json(x, juger, reponse, retires),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| caviarder_json(x, juger, reponse, retires)),
        Value::String(s) if reponse && (jwt(s) || numero_de_carte(s)) => {
            retires.push(if jwt(s) { Sorte::Jeton } else { Sorte::Carte });
            *v = json!(MARQUE);
        }
        // Un numéro de carte écrit en NOMBRE (reprise de C4 : seules les chaînes étaient jugées).
        Value::Number(n) if reponse && numero_de_carte(&n.to_string()) => {
            retires.push(Sorte::Carte);
            *v = json!(MARQUE);
        }
        // Un JSON rangé dans une chaîne (`{"d": "{\"password\": …}"}`) : lu et caviardé comme un autre.
        Value::String(s) => {
            if let Some(mut dedans) = json_dans_une_chaine(s) {
                let avant = retires.len();
                caviarder_json(&mut dedans, juger, reponse, retires);
                if retires.len() > avant {
                    *s = dedans.to_string();
                }
            }
        }
        _ => {}
    }
}

/// Le JSON (objet ou liste) qu'une chaîne porte en entier, s'il y en a un.
pub(super) fn json_dans_une_chaine(s: &str) -> Option<Value> {
    let t = s.trim_start();
    (t.starts_with('{') || t.starts_with('[')).then(|| serde_json::from_str::<Value>(t).ok()).flatten().filter(|v| v.is_object() || v.is_array())
}

/// Les noms d'un corps JSON, toute profondeur.
fn noms_json(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                out.push(k.clone());
                noms_json(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| noms_json(x, out)),
        _ => {}
    }
}

/// Les noms des champs d'un corps multipart (`Content-Disposition: form-data; name="…"`).
fn noms_multipart(c: &str) -> Vec<String> {
    c.match_indices("name=\"")
        .filter_map(|(i, m)| {
            let reste = &c[i + m.len()..];
            reste.find('"').map(|j| reste[..j].to_string())
        })
        .collect()
}

fn multipart(e: &Echange) -> bool {
    entete(&e.entetes, "content-type").is_some_and(|c| c.to_lowercase().contains("multipart/"))
}

/// Un corps de texte qui a la forme d'un formulaire (`a=b&c=d`), envoyé sans le dire (`fetch` avec un texte pose
/// `text/plain`).
fn forme_de_formulaire(c: &str) -> bool {
    !c.is_empty()
        && c.split('&').all(|p| {
            p.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.chars().all(|x| x.is_ascii_alphanumeric() || "_.-[]%".contains(x))
            })
        })
}

/// Un formulaire, déclaré ou à sa forme.
fn formulaire(e: &Echange, c: &str) -> bool {
    let ct = entete(&e.entetes, "content-type").unwrap_or_default().to_lowercase();
    est_formulaire(e) || ((ct.is_empty() || ct.starts_with("text/plain")) && forme_de_formulaire(c))
}

/// Les noms des champs envoyés dans le corps d'un échange (JSON, formulaire, multipart).
fn noms_du_corps(e: &Echange) -> Vec<String> {
    let Some(c) = e.corps.as_deref() else {
        return vec![];
    };
    if let Some(v) = corps_json(e) {
        let mut out = vec![];
        noms_json(&v, &mut out);
        out
    } else if multipart(e) {
        noms_multipart(c)
    } else if formulaire(e, c) {
        paires(c).into_iter().map(|(k, _)| k).collect()
    } else {
        vec![]
    }
}

/// Les chemins qui disent une connexion.
const CHEMINS_DE_CONNEXION: [&str; 16] = [
    "login",
    "log-in",
    "log_in",
    "connexion",
    "signin",
    "sign-in",
    "sign_in",
    "signon",
    "logon",
    "authenticate",
    "authentification",
    "oauth/token",
    "oauth2/token",
    "identification",
    "j_security_check",
    "/sso",
];

fn chemin_de_connexion(url: &str) -> bool {
    let c = chemin_de(url);
    CHEMINS_DE_CONNEXION.iter().any(|m| c.contains(m)) || mots(&c).any(|m| m == "sso")
}

/// Une connexion : un POST qui envoie un mot de passe, un code à usage unique ou un PIN, ou dont le chemin dit une
/// connexion (login, connexion, signin, logon, authenticate, oauth/token, sso, identification, j_security_check…).
/// Jugé aussi sur une capture d'avant ce lot (le corps y est encore en clair).
pub fn est_connexion(e: &Echange) -> bool {
    e.methode.eq_ignore_ascii_case("POST")
        && (chemin_de_connexion(&e.url)
            || noms_du_corps(e).iter().any(|n| matches!(nom_fort(n), Some(Sorte::MotDePasse | Sorte::Code))))
}

/// Le juge des envois : un nom fort, ou le nom d'un champ de mot de passe vu dans une page capturée.
fn juge_envoi<'a>(appris: &'a BTreeSet<String>) -> impl Fn(&str) -> Option<Sorte> + 'a {
    move |k: &str| nom_fort(k).or_else(|| appris.contains(&compact(k)).then_some(Sorte::MotDePasse))
}

/// Le corps d'un envoi, arrivé avec l'événement ou relu ensuite (`envoi_lu`) : multipart non gardé, valeurs des noms
/// forts retirées d'un JSON ou d'un formulaire. La connexion est jugée AVANT (sur les noms du corps entier).
pub(super) fn corps_envoi(e: &mut Echange, appris: &BTreeSet<String>) -> Bilan {
    let mut b = Bilan::default();
    let juger = juge_envoi(appris);
    let post = e.methode.eq_ignore_ascii_case("POST");
    e.connexion = e.connexion
        || est_connexion(e)
        || (post && noms_du_corps(e).iter().any(|n| appris.contains(&compact(n))));
    let Some(c) = e.corps.take() else {
        return b;
    };
    if multipart(e) {
        ajouter_omis(e, format!("multipart, {} octets", c.len()));
        b.multiparts += 1;
        return b;
    }
    let mut retires = vec![];
    let c = if let Some(mut v) = serde_json::from_str::<Value>(&c).ok().filter(|v| v.is_object() || v.is_array()) {
        caviarder_json(&mut v, &juger, false, &mut retires);
        // Une requête GraphQL : un argument écrit dans son texte (`motDePasse: "…"`) est une valeur comme une autre ;
        // un mot de passe ou un code envoyé ainsi fait aussi une connexion (relecture finale du 04/12).
        let avant = retires.len();
        match &mut v {
            Value::Array(a) => a.iter_mut().for_each(|x| requete_graphql(x, &juger, &mut retires)),
            x => requete_graphql(x, &juger, &mut retires),
        }
        e.connexion |= post && retires[avant..].iter().any(|s| matches!(s, Sorte::MotDePasse | Sorte::Code));
        if retires.is_empty() {
            c
        } else {
            v.to_string()
        }
    } else if formulaire(e, &c) {
        let (f, r) = caviarder_paires(&c, &juger);
        retires = r;
        f
    } else {
        // Ni JSON ni formulaire (reprise de C4 : gardé tel quel) : une requête GraphQL brute (`application/graphql`),
        // un XML (le texte des éléments au nom fort), un autre texte (`NOM=valeur`, `NOM: "valeur"`).
        let ct = entete(&e.entetes, "content-type").unwrap_or_default().to_lowercase();
        let (t, r) = if ct.contains("graphql") {
            caviarder_graphql(&c, &juger)
        } else if c.trim_start().starts_with('<') {
            let (t, mut r) = caviarder_elements(&c, &juger);
            let (t, r2) = caviarder_texte(&t, &juger, false);
            r.extend(r2);
            (t, r)
        } else {
            caviarder_texte(&c, &juger, true)
        };
        retires = r;
        t
    };
    // Un mot de passe ou un code retiré d'un envoi, quel qu'en soit le porteur : une connexion.
    e.connexion |= post && retires.iter().any(|s| matches!(s, Sorte::MotDePasse | Sorte::Code));
    retires.into_iter().for_each(|s| b.envoi(s));
    e.corps = Some(c);
    b
}

/// Le texte d'une requête GraphQL (`{"query": "mutation { … }"}`), sans la valeur de ses arguments au nom secret.
fn requete_graphql(v: &mut Value, juger: &dyn Fn(&str) -> Option<Sorte>, retires: &mut Vec<Sorte>) {
    if let Some(Value::String(q)) = v.get_mut("query") {
        let (texte, sortes) = caviarder_graphql(q, juger);
        if !sortes.is_empty() {
            *q = texte;
            retires.extend(sortes);
        }
    }
}

/// L'envoi d'un échange qui vient d'être vu (`requestWillBeSent`) : son adresse, sa page d'origine, son `Referer`, ses
/// en-têtes, son corps. Une page d'origine ou un `Referer` sont des copies d'une adresse déjà comptée : caviardés sans
/// compter. Des en-têtes : un identifiant `Authorization: Basic …` (c'est un mot de passe, pas un jeton de session) et
/// un en-tête au nom de mot de passe ou de code ; un jeton (`Bearer`, `X-Auth-Token`, anti-CSRF) reste, le rejeu en a
/// besoin. Un en-tête caviardé ne part pas au rejeu (le navigateur ajoute de lui-même un identifiant `Basic` qu'il
/// tient).
pub(super) fn envoi(e: &mut Echange, appris: &BTreeSet<String>) -> Bilan {
    let mut b = Bilan::default();
    let (url, n) = adresse(&e.url);
    e.url = url;
    b.adresses += n;
    e.document = adresse(&e.document).0;
    for (k, v) in e.entetes.iter_mut() {
        if k.eq_ignore_ascii_case("referer") {
            *v = adresse(v).0;
        } else if v.as_str() != MARQUE {
            let basic = k.eq_ignore_ascii_case("authorization") && v.trim_start().to_lowercase().starts_with("basic ");
            // `X-OTP` : le nom sans son préfixe d'en-tête maison.
            let bas = k.to_lowercase();
            let nom = bas.strip_prefix("x-").unwrap_or(&bas);
            let sorte = if basic { Some(Sorte::MotDePasse) } else { nom_fort(nom).filter(|s| *s != Sorte::Jeton) };
            if let Some(s) = sorte {
                *v = MARQUE.to_string();
                b.envoi(s);
            }
        }
    }
    b.ajouter(&corps_envoi(e, appris));
    b
}

/// Ajoute ce qui n'a pas été gardé d'un corps (l'envoi, puis la réponse).
pub(super) fn ajouter_omis(e: &mut Echange, quoi: String) {
    e.corps_omis = Some(match e.corps_omis.take() {
        Some(avant) => format!("{avant} ; {quoi}"),
        None => quoi,
    });
}

/// Un en-tête de réponse au nom secret : jamais utile au rejeu (qui rejoue les en-têtes de la REQUÊTE).
fn entete_secret(nom: &str) -> bool {
    let c = compact(nom);
    const MOTS: [&str; 8] = ["token", "secret", "csrf", "xsrf", "apikey", "session", "authorization", "password"];
    nom_fort(nom).is_some() || MOTS.iter().any(|m| c.contains(m))
}

/// Les en-têtes d'une réponse (ou d'une redirection) : `Location` sans ses codes, en-têtes secrets retirés.
pub(super) fn entetes_reponse(e: &mut Echange) -> Bilan {
    let mut b = Bilan::default();
    for (k, v) in e.entetes_rep.iter_mut() {
        if k.eq_ignore_ascii_case("location") || k.eq_ignore_ascii_case("content-location") {
            let (u, n) = adresse(v);
            *v = u;
            b.adresses += n;
        } else if entete_secret(k) && !v.is_empty() && v != MARQUE {
            *v = MARQUE.to_string();
            b.jetons_reponse += 1;
        }
    }
    b
}

/// Un type de contenu binaire : son corps n'est jamais gardé (ni même demandé).
pub(super) fn binaire(mime: &str) -> bool {
    const TEXTES: [&str; 8] = ["json", "xml", "javascript", "ecmascript", "html", "csv", "urlencoded", "graphql"];
    let m = mime.to_lowercase();
    let texte = m.starts_with("text/") || TEXTES.iter().any(|x| m.contains(x));
    !texte && ["image/", "audio/", "video/", "font/", "model/", "application/"].iter().any(|p| m.starts_with(p))
}

/// Le JSON d'une réponse (un objet ou une liste), précédé ou non d'un préfixe anti-XSSI (`)]}',`, `while(1);`…) :
/// l'indice où il commence, et sa valeur.
pub fn json_de_reponse(t: &str) -> Option<(usize, Value)> {
    let i = t.char_indices().take(32).find(|(_, c)| matches!(c, '{' | '['))?.0;
    serde_json::from_str::<Value>(&t[i..]).ok().filter(|v| v.is_object() || v.is_array()).map(|v| (i, v))
}

/// Le corps d'une réponse relu de DevTools, AVANT d'être rangé : rien s'il est binaire ; jetons retirés d'un JSON
/// (même derrière un préfixe anti-XSSI) ; d'une page, les champs de mot de passe (leur nom est appris), les champs et
/// attributs au nom de jeton, les jetons d'un script ; d'un XML, le texte des éléments au nom secret ; d'un texte, les
/// valeurs au nom de jeton ; partout, les JWT (relecture finale du 04/12 : une réponse n'est jamais rejouée).
pub(super) fn corps_reponse(texte: String, base64: bool, appris: &mut BTreeSet<String>) -> (Option<String>, Bilan) {
    let mut b = Bilan::default();
    if base64 {
        b.binaires += 1;
        return (None, b);
    }
    if let Some((i, mut v)) = json_de_reponse(&texte) {
        let juger = |k: &str| nom_fort(k).or_else(|| compact(k).ends_with("token").then_some(Sorte::Jeton));
        let mut retires = vec![];
        caviarder_json(&mut v, &juger, true, &mut retires);
        b.jetons_reponse += retires.len() as u32;
        return (Some(if retires.is_empty() { texte } else { format!("{}{v}", &texte[..i]) }), b);
    }
    let jeton = |k: &str| nom_fort(k).or_else(|| nom_de_jeton(k).then_some(Sorte::Jeton));
    let balises = texte.trim_start().starts_with('<') || texte.to_ascii_lowercase().contains("<input");
    let mut t = texte;
    if balises {
        let (page, n) = caviarder_html(&t, appris);
        let (page, elements) = caviarder_elements(&page, &jeton);
        b.jetons_reponse += n + elements.len() as u32;
        t = page;
    }
    // Hors d'une page, une valeur nue compte aussi (`jeton=abc` dans un texte brut, un JSON par ligne).
    let (t, retires) = caviarder_texte(&t, &jeton, !balises);
    b.jetons_reponse += retires.len() as u32;
    (Some(t), b)
}

/// Le corps d'une réponse VIVANTE (un rejeu : `appeler`, `relancer`, le MCP) tel qu'il se MONTRE, à l'écran ou à un
/// agent : le caviardage d'une réponse capturée ([`corps_reponse`] — les mêmes noms, les mêmes formes, la même
/// marque), pour qu'un rejeu n'affiche pas les jetons que la capture vient de retirer (relecture finale du 04/12,
/// C16). Rien à caviarder : le texte tel quel. `--brut`, `--vers` et le corps de `--json` restent la réponse entière.
pub fn reponse_montrable(texte: &str) -> String {
    corps_reponse(texte.to_string(), false, &mut BTreeSet::new()).0.unwrap_or_default()
}

/// Les en-têtes d'une réponse vivante (`donnees.entetes` de `--json`) : ceux qu'une capture caviarde
/// ([`entetes_reponse`] : `X-CSRF-Token`, un jeton de session…) portent la marque ; les autres restent.
pub fn entetes_montrables(h: &Value) -> Value {
    let Some(o) = h.as_object() else { return h.clone() };
    let masquer = |k: &str, v: &Value| entete_secret(k) && !vide(v);
    Value::Object(o.iter().map(|(k, v)| (k.clone(), if masquer(k, v) { json!(MARQUE) } else { v.clone() })).collect())
}

/// Un caractère d'un nom dans un texte (attribut, variable ou clé d'un script, argument) : lettres, chiffres, `_`,
/// `$`, `-`, `.`.
fn de_nom(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'-' | b'.')
}

/// Le texte, chaque retrait (début, fin, sorte) remplacé par la marque ; des retraits qui se recouvrent n'en font
/// qu'un. Rend aussi les sortes retirées.
fn retirer(t: &str, mut retraits: Vec<(usize, usize, Sorte)>) -> (String, Vec<Sorte>) {
    if retraits.is_empty() {
        return (t.to_string(), vec![]);
    }
    retraits.sort_unstable_by_key(|r| (r.0, r.1));
    let (mut sortie, mut sortes, mut j) = (String::with_capacity(t.len()), vec![], 0);
    for (s, e, sorte) in retraits {
        if s >= j {
            sortie.push_str(&t[j..s]);
            sortie.push_str(MARQUE);
            sortes.push(sorte);
        }
        j = j.max(e);
    }
    sortie.push_str(&t[j..]);
    (sortie, sortes)
}

/// Un texte sans ses jetons (balayage, sans analyseur) : tout JWT, où qu'il soit ; et la valeur de `NOM = "…"` ou
/// `NOM: '…'` quand `juger(NOM)` le dit — un attribut (`data-csrf="…"`), une variable ou une clé d'un script
/// (`"csrfToken": "…"`), un argument d'une requête GraphQL (`motDePasse: "…"`, `"""…"""` compris). `nue` : aussi une
/// valeur sans guillemets (`jeton=abc` dans un texte brut), jusqu'au premier blanc ou séparateur.
pub(super) fn caviarder_texte(t: &str, juger: &dyn Fn(&str) -> Option<Sorte>, nue: bool) -> (String, Vec<Sorte>) {
    balayer(t, &|nom, _| juger(nom), if nue { Nue::Toute } else { Nue::Aucune })
}

/// Le texte d'une requête GraphQL sans la valeur de ses arguments secrets (reprise de C4) : ceux au nom jugé secret,
/// entre guillemets ou écrits en NOMBRE (`otp: 48291377` ; jamais une variable `$code` ni un mot nu : le rejeu en a
/// besoin) ; un numéro de carte à sa clé de Luhn, où qu'il soit ; et, quand la requête nomme un cryptogramme, toute
/// suite de 13 à 19 chiffres (`payer(numero: "…", cvv: "…")`).
pub(super) fn caviarder_graphql(q: &str, juger: &dyn Fn(&str) -> Option<Sorte>) -> (String, Vec<Sorte>) {
    let cryptogramme = q.split(|c: char| !de_nom(c as u8) || !c.is_ascii()).any(|nom| nom_fort(nom) == Some(Sorte::Carte));
    balayer(
        q,
        &|nom, valeur| {
            juger(nom).or_else(|| (numero_de_carte(valeur) || (cryptogramme && suite_de_carte(valeur))).then_some(Sorte::Carte))
        },
        Nue::Nombres,
    )
}

/// Les valeurs sans guillemets qu'un balayage retire.
#[derive(Clone, Copy, PartialEq)]
enum Nue {
    Aucune,
    /// Un nombre seulement (un argument GraphQL écrit en chiffres).
    Nombres,
    /// Toute valeur, jusqu'au premier blanc ou séparateur (`jeton=abc` dans un texte brut).
    Toute,
}

/// Le balayage de [`caviarder_texte`] ; `juger` reçoit le nom ET la valeur.
fn balayer(t: &str, juger: &dyn Fn(&str, &str) -> Option<Sorte>, nue: Nue) -> (String, Vec<Sorte>) {
    const PORTEE: usize = 8 * 1024;
    let b = t.as_bytes();
    let mut retraits = vec![];
    let mut i = 0;
    while i < b.len() {
        if !de_nom(b[i]) || (i > 0 && de_nom(b[i - 1])) {
            i += 1;
            continue;
        }
        let d = i;
        while i < b.len() && de_nom(b[i]) {
            i += 1;
        }
        let nom = &t[d..i];
        if jwt(nom) {
            retraits.push((d, i, Sorte::Jeton));
            continue;
        }
        // Le guillemet qui ferme un nom entre guillemets (`"apiKey": "…"`), des blancs, puis `:` ou `=`.
        let mut j = i;
        if j < b.len() && d > 0 && matches!(b[j], b'"' | b'\'') && b[d - 1] == b[j] {
            j += 1;
        }
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= b.len() || !matches!(b[j], b':' | b'=') {
            continue;
        }
        j += 1;
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        let valeur = match b.get(j) {
            Some(&q) if q == b'"' || q == b'\'' => {
                // `"""…"""` (GraphQL), sinon jusqu'au même guillemet, hors `\"`.
                let triple = b[j..].starts_with(b"\"\"\"");
                let s = if triple { j + 3 } else { j + 1 };
                let fin = b.len().min(s + PORTEE);
                let mut e = s;
                while e < fin && !(if triple { b[e..].starts_with(b"\"\"\"") } else { b[e] == q }) {
                    e += if b[e] == b'\\' { 2 } else { 1 };
                }
                (e < fin).then_some((s, e))
            }
            Some(_) if nue == Nue::Toute => {
                let e = (j..b.len()).find(|&k| b[k].is_ascii_whitespace() || b"&;,<>\"')}]".contains(&b[k])).unwrap_or(b.len());
                Some((j, e))
            }
            Some(c) if nue == Nue::Nombres && (c.is_ascii_digit() || (*c == b'-' && b.get(j + 1).is_some_and(u8::is_ascii_digit))) => {
                let e = (j + 1..b.len()).find(|&k| !(b[k].is_ascii_digit() || b[k] == b'.')).unwrap_or(b.len());
                Some((j, e))
            }
            _ => None,
        };
        if let Some((s, e)) = valeur.filter(|(s, e)| e > s && t.is_char_boundary(*e) && &t[*s..*e] != MARQUE) {
            if let Some(sorte) = juger(nom, &t[s..e]) {
                retraits.push((s, e, sorte));
                i = e;
            }
        }
    }
    retirer(t, retraits)
}

/// Un XML sans ses secrets : le texte d'un élément dont le nom (sans préfixe d'espace de noms) est jugé secret
/// (`<token>…</token>`, `<ns:password>…</ns:password>`).
fn caviarder_elements(t: &str, juger: &dyn Fn(&str) -> Option<Sorte>) -> (String, Vec<Sorte>) {
    let mut retraits = vec![];
    let mut i = 0;
    while let Some(d) = t[i..].find('<').map(|k| i + k) {
        i = d + 1;
        let Some(f) = t[d..].find('>').map(|k| d + k) else { break };
        let nom = t[d + 1..f].split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let Some(sorte) = juger(nom.rsplit(':').next().unwrap_or(nom)).filter(|_| !nom.is_empty()) else { continue };
        // Le texte jusqu'à la balise suivante, qui doit fermer celle-ci.
        let Some(e) = t[f + 1..].find('<').map(|k| f + 1 + k) else { break };
        let texte = t[f + 1..e].trim();
        if t[e..].starts_with(&format!("</{nom}")) && !texte.is_empty() && texte != MARQUE {
            retraits.push((f + 1, e, sorte));
            i = e;
        }
    }
    retirer(t, retraits)
}

/// L'indice du `>` qui ferme la balise ouverte en `d` : hors guillemets sur 8 Kio ; au-delà, ou sur un guillemet
/// jamais fermé (un bout de script, une page mal formée), le premier `>` qui suit ; sinon la fin du texte. Borné :
/// un guillemet perdu n'emporte jamais la suite de la page.
fn fin_de_balise(b: &[u8], d: usize) -> usize {
    const PORTEE: usize = 8 * 1024;
    let mut q: Option<u8> = None;
    for (j, &c) in b.iter().enumerate().take(d + 1 + PORTEE).skip(d + 1) {
        match q {
            Some(x) if c == x => q = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => q = Some(c),
            None if c == b'>' => return j,
            None => {}
        }
    }
    b[d + 1..].iter().position(|&c| c == b'>').map_or(b.len(), |j| d + 1 + j)
}

/// Les attributs d'une balise entre `debut` et `fin` : (nom en minuscules, début et fin de sa valeur).
fn attributs(bas: &str, debut: usize, fin: usize) -> Vec<(String, usize, usize)> {
    let b = bas.as_bytes();
    let mut v = vec![];
    let mut j = debut;
    while j < fin {
        while j < fin && (b[j].is_ascii_whitespace() || b[j] == b'/') {
            j += 1;
        }
        let ns = j;
        while j < fin && !b[j].is_ascii_whitespace() && !matches!(b[j], b'=' | b'>' | b'/') {
            j += 1;
        }
        let nom = bas[ns..j].to_string();
        while j < fin && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < fin && b[j] == b'=' {
            j += 1;
            while j < fin && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < fin && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j] as char;
                let vs = j + 1;
                let ve = bas[vs..fin].find(q).map(|x| vs + x).unwrap_or(fin);
                v.push((nom, vs, ve));
                j = ve + 1;
            } else {
                let vs = j;
                while j < fin && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                v.push((nom, vs, j));
            }
        } else if !nom.is_empty() {
            v.push((nom, j, j));
        }
        if j == ns {
            j += 1;
        }
    }
    v
}

/// Une page HTML sans ses secrets (balayage de texte, sans analyseur) : la valeur des champs `type=password`, des
/// champs dont le nom dit un jeton ([`nom_de_jeton`] : `csrf`, `_token`, `__RequestVerificationToken`, `token`,
/// `__VIEWSTATE`, `nonce`…) ou un nom fort, et le `content` des `<meta name=csrf-token|_csrf>`. Rend la page et le nombre de valeurs retirées ; le nom des champs de
/// mot de passe est appris.
///
/// Seuls les `<input` et les `<meta` sont lus, et chacun pour lui : le balayage reprend juste après chaque `<`. Un
/// commentaire (`<!-- … d'identification -->`), une comparaison de script (`i<n`), une apostrophe échappée ou un
/// `<input` de script au guillemet jamais fermé ne font donc jamais sauter la suite de la page.
fn caviarder_html(t: &str, appris: &mut BTreeSet<String>) -> (String, u32) {
    let bas = t.to_ascii_lowercase();
    let b = bas.as_bytes();
    let mut retraits: Vec<(usize, usize)> = vec![];
    let mut i = 0;
    while let Some(k) = bas[i..].find('<') {
        let d = i + k;
        i = d + 1;
        // Le nom de la balise s'arrête à un blanc, `/` ou `>` (`<input-maison` n'en est pas un).
        let est = |n: &str| {
            bas[d + 1..].starts_with(n)
                && b.get(d + 1 + n.len()).is_some_and(|c| c.is_ascii_whitespace() || matches!(c, b'/' | b'>'))
        };
        let balise = if est("input") {
            "input"
        } else if est("meta") {
            "meta"
        } else {
            continue;
        };
        let attrs = attributs(&bas, d + 1 + balise.len(), fin_de_balise(b, d));
        let valeur = |n: &str| attrs.iter().find(|(a, _, _)| a == n).map(|(_, s, e)| (*s, *e));
        let texte = |n: &str| valeur(n).map(|(s, e)| bas[s..e].to_string()).unwrap_or_default();
        let (secret, cible) = if balise == "input" {
            let (genre, nom) = (texte("type"), texte("name"));
            if genre == "password" && !nom.is_empty() {
                appris.insert(compact(&nom));
            }
            (genre == "password" || nom_de_jeton(&nom) || nom_fort(&nom).is_some(), valeur("value"))
        } else {
            let nom = texte("name");
            let csrf = matches!(nom.as_str(), "csrf-token" | "_csrf" | "csrf_token" | "xsrf-token" | "csrf");
            (csrf, valeur("content"))
        };
        if let Some((s, e)) = cible.filter(|(s, e)| secret && e > s && &t[*s..*e] != MARQUE) {
            retraits.push((s, e));
        }
    }
    // Une balise dans la valeur d'une autre (`value="<input …>"`) : des retraits qui se recouvrent, fondus en un seul.
    retraits.sort_unstable();
    let mut sortie = String::with_capacity(t.len());
    let (mut j, mut n) = (0, 0u32);
    for (s, e) in retraits {
        if s >= j {
            sortie.push_str(&t[j..s]);
            sortie.push_str(MARQUE);
            n += 1;
        }
        j = j.max(e);
    }
    sortie.push_str(&t[j..]);
    (sortie, n)
}

// ---------------------------------------------------------------------------------------------------------------
// Le rejeu : ce qui ne se rejoue jamais.

/// L'échange porte-t-il la marque (dans son adresse ou son corps) ?
pub fn porte_la_marque(e: &Echange) -> bool {
    let marque = marque_url();
    let dans = |s: &str| s.contains(MARQUE) || s.contains(&marque);
    dans(&e.url) || e.corps.as_deref().is_some_and(dans)
}

/// Un échange qui ne se rejoue jamais, même avec `--ecrire` : une connexion (une seule tentative), un secret retiré à
/// la capture, un envoi multipart non gardé. `Some(raison)`, sans valeur.
pub fn refus(e: &Echange) -> Option<String> {
    let n = e.numero;
    if e.connexion || est_connexion(e) {
        Some(format!("la n° {n} est une connexion : elle ne se rejoue jamais (une seule tentative)"))
    } else if porte_la_marque(e) {
        Some(format!("la n° {n} portait un secret retiré à la capture : elle ne se rejoue pas"))
    } else if e.corps.is_none() && multipart(e) {
        Some(format!("la n° {n} envoyait un formulaire multipart, non gardé à la capture : elle ne se rejoue pas"))
    } else {
        None
    }
}

/// La valeur actuelle d'un paramètre de l'échange (`--param NOM=…`) : adresse, segment du chemin, JSON, formulaire.
fn valeur_actuelle(e: &Echange, k: &str) -> Option<String> {
    let (_, chemin, q) = decouper(&e.url);
    if let Some((_, v)) = paires(&q).into_iter().find(|(x, _)| x == k) {
        return Some(v);
    }
    if let Some(n) = k.strip_prefix("chemin.").and_then(|n| n.parse::<usize>().ok()) {
        return chemin.split('/').nth(n).map(|s| decoder(s, false));
    }
    if let Some(v) = corps_json(e) {
        let mut x = &v;
        for p in k.split('.') {
            x = match x {
                Value::Object(o) => o.get(p)?,
                Value::Array(a) => a.get(p.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        return Some(x.as_str().map(String::from).unwrap_or_else(|| x.to_string()));
    }
    let c = e.corps.as_deref()?;
    formulaire(e, c).then(|| paires(c).into_iter().find(|(x, _)| x == k).map(|(_, v)| v)).flatten()
}

/// `--param` : un secret ne se passe jamais en argument (nom fort, ou valeur retirée à la capture), et la marque n'est
/// jamais une valeur. Le refus ne cite jamais la valeur (l'appelant dit ce qui n'est pas fait).
pub fn refus_parametres(e: &Echange, params: &[(String, String)]) -> Result<(), String> {
    for (k, v) in params {
        if v.contains(MARQUE) {
            return Err(format!("--param {} : « {MARQUE} » n'est pas une valeur", court(k, 40)));
        }
        let dernier = k.rsplit('.').next().unwrap_or(k);
        if nom_fort(dernier).is_some() || valeur_actuelle(e, k).as_deref() == Some(MARQUE) {
            return Err(format!("--param {} : un secret ne se passe jamais en argument", court(k, 40)));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Le filtre de capture : `--site`, les sites de santé.

/// Le juge des sites de santé d'une plateforme : (adresse, adresse réellement jointe si connue) → jamais gardé ni
/// rejoué. Chaque plateforme pose sa liste (`ECRAN_API_SITES_SANTE`) et ses règles.
pub type Juge = Arc<dyn Fn(&str, Option<SocketAddr>) -> bool + Send + Sync>;

/// Le juge des sites de santé, tenu par le relevé.
#[derive(Clone)]
pub struct Sante(pub Juge);

impl fmt::Debug for Sante {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sante(…)")
    }
}

/// La règle commune : un motif de la liste désigne l'adresse, ou l'adresse jointe (`http://IP:PORT/`).
pub fn sante_selon(liste: &[String], url: &str, distante: Option<SocketAddr>) -> bool {
    super::sites::correspond(url, liste)
        || distante.is_some_and(|a| super::sites::correspond(&format!("http://{a}/"), liste))
}

/// Un échange d'un site de santé : son adresse (et l'adresse jointe), ou la page d'où il part.
pub fn de_sante(juge: &Juge, e: &Echange) -> bool {
    juge(&e.url, e.adresse_jointe()) || (!e.document.is_empty() && juge(&e.document, None))
}

/// Un motif de `--site` qui désigne un site de santé (jugé en http et en https quand le schéma manque).
pub fn motif_de_sante(juge: &Juge, motif: &str) -> bool {
    if motif.contains("://") {
        return juge(motif, None);
    }
    juge(&format!("http://{motif}/"), None) || juge(&format!("https://{motif}/"), None)
}

/// `--site` : des motifs déjà bien formés (`sites::motif_valide`) ; un nom seul sans point ni port (`fr`, `com`)
/// désignerait tout un domaine de premier niveau — refusé, sauf `localhost`.
pub fn valider_sites(motifs: &[String]) -> Result<(), String> {
    for m in motifs {
        if !m.contains("://") && !m.contains('.') && !m.contains(':') && m != "localhost" {
            return Err(format!(
                "--site « {} » désignerait tout un domaine : donne le site (exemple.fr, hôte:port ou https://origine)",
                court(m, 40)
            ));
        }
    }
    Ok(())
}

/// Le site gardé quand `--site` manque : celui de l'onglet actif au début de la capture. Une adresse IP, un nom sans
/// point ou un port écrit : l'origine exacte ; sinon l'hôte sans `www.`, sous-domaines compris
/// (`https://www.exemple.fr/a` → `exemple.fr`, qui garde aussi `api.exemple.fr`). Pas une page web (`about:blank`,
/// `chrome://…`) : rien.
pub fn site_par_defaut(url: &str) -> Option<String> {
    let u = url.trim();
    let bas = u.to_lowercase();
    if !(bas.starts_with("http://") || bas.starts_with("https://")) {
        return None;
    }
    let origine = super::origine(u);
    let hote = super::hote(u);
    let port_ecrit =
        origine.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let ip = hote.starts_with('[') || hote.parse::<std::net::Ipv4Addr>().is_ok();
    let motif = if ip || port_ecrit || !hote.contains('.') {
        origine
    } else {
        hote.strip_prefix("www.").filter(|h| h.contains('.')).unwrap_or(&hote).to_string()
    };
    super::sites::motif_valide(&motif).then_some(motif)
}

/// Les sites d'une capture : ceux donnés, sans doublon, ou celui de l'onglet actif. Rend (sites, par défaut ?).
pub fn sites_de_capture(donnes: &[String], onglet_actif: Option<&str>) -> (Vec<String>, bool) {
    if donnes.is_empty() {
        return match onglet_actif.and_then(site_par_defaut) {
            Some(s) => (vec![s], true),
            None => (vec![], false),
        };
    }
    let mut v: Vec<String> = vec![];
    for m in donnes {
        let m = m.trim().trim_end_matches('/').to_lowercase();
        if !v.contains(&m) {
            v.push(m);
        }
    }
    (v, false)
}

/// Ce qu'une capture garde, en une ligne (sans valeur) : pour la réponse de `capturer`.
pub fn ligne_sites(sites: &[String], par_defaut: bool) -> String {
    match (sites.is_empty(), par_defaut) {
        (true, _) => "tous les sites (l'onglet actif n'est pas une page web : `--site` pour choisir)".to_string(),
        (false, true) => {
            format!("site gardé : {} (celui de l'onglet actif ; `--site` pour en choisir d'autres)", sites.join(", "))
        }
        (false, false) => format!("sites gardés : {}", sites.join(", ")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le relevé : bilan par échange.

/// Le bilan de chaque échange gardé (par numéro), tenu par le relevé : un échange retiré ensuite (site de santé reconnu
/// à son adresse jointe) ne compte plus.
#[derive(Debug, Default)]
pub(super) struct Bilans(BTreeMap<usize, Bilan>);

impl Bilans {
    pub(super) fn ajouter(&mut self, numero: usize, b: &Bilan) {
        self.0.entry(numero).or_default().ajouter(b);
    }

    pub(super) fn retirer(&mut self, numero: usize) {
        self.0.remove(&numero);
    }

    /// La somme, pour les échanges encore gardés.
    pub(super) fn total(&self, gardes: &[Echange]) -> Bilan {
        let mut t = Bilan::default();
        for e in gardes {
            if let Some(b) = self.0.get(&e.numero) {
                t.ajouter(b);
            }
        }
        t
    }
}

/// L'adresse jointe d'une réponse DevTools (`remoteIPAddress`, `remotePort`).
pub(super) fn distante(r: &Value) -> Option<SocketAddr> {
    let ip = super::sites::adresse(r["remoteIPAddress"].as_str()?)?;
    let port = r["remotePort"].as_u64().and_then(|p| u16::try_from(p).ok())?;
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echange(methode: &str, url: &str, corps: Option<&str>, ct: &str) -> Echange {
        Echange {
            numero: 3,
            genre: "fetch".into(),
            methode: methode.into(),
            url: url.into(),
            document: "https://www.exemple.fr/".into(),
            entetes: if ct.is_empty() { vec![] } else { vec![("Content-Type".into(), ct.into())] },
            corps: corps.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn noms_forts_et_noms_ordinaires() {
        for (n, s) in [
            ("password", Sorte::MotDePasse),
            ("Mot_de_passe", Sorte::MotDePasse),
            ("motDePasse", Sorte::MotDePasse),
            ("j_password", Sorte::MotDePasse),
            ("new-password", Sorte::MotDePasse),
            ("pwd", Sorte::MotDePasse),
            ("pass", Sorte::MotDePasse),
            ("mdp", Sorte::MotDePasse),
            ("codeConfidentiel", Sorte::MotDePasse),
            ("codeAcces", Sorte::MotDePasse),
            ("code_acces", Sorte::MotDePasse),
            ("codePersonnel", Sorte::MotDePasse),
            ("otp", Sorte::Code),
            ("TOTP", Sorte::Code),
            ("pin", Sorte::Code),
            ("cvv", Sorte::Carte),
            ("cryptogramme", Sorte::Carte),
            ("client_secret", Sorte::Jeton),
            ("codeSecret", Sorte::MotDePasse),
            ("access_token", Sorte::Jeton),
            ("refreshToken", Sorte::Jeton),
            ("id_token", Sorte::Jeton),
            ("SAMLResponse", Sorte::Jeton),
            ("assertion", Sorte::Jeton),
        ] {
            assert_eq!(nom_fort(n), Some(s), "{n}");
        }
        for n in ["code_postal", "code", "code_promo", "passage", "compass", "nom", "email", "token", "csrf", "q", "page", "secretariat", "pincode", "politique_confidentialite"] {
            assert_eq!(nom_fort(n), None, "{n}");
        }
    }

    #[test]
    fn formulaire_et_json_imbrique() {
        let mut f = echange(
            "POST",
            "https://www.exemple.fr/api/profil",
            Some("identifiant=dupont&motdepasse=s%C3%A9cret-1&code_postal=59000&otp="),
            "application/x-www-form-urlencoded",
        );
        let b = corps_envoi(&mut f, &BTreeSet::new());
        let c = f.corps.clone().unwrap();
        assert_eq!(c, format!("identifiant=dupont&motdepasse={}&code_postal=59000&otp=", marque_url()));
        assert_eq!((b.mots_de_passe, b.codes, b.valeurs()), (1, 0, 1), "une valeur vide ne compte pas");
        assert!(f.connexion, "un mot de passe envoyé : une connexion");

        let mut j = echange(
            "PUT",
            "https://www.exemple.fr/api/compte",
            Some(r#"{"compte":{"email":"a@b.fr","credentials":{"password":"x1","otp":"123456"}},"liste":[{"client_secret":"s"}],"jeton":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln","code_postal":"59000"}"#),
            "application/json",
        );
        let b = corps_envoi(&mut j, &BTreeSet::new());
        let v: Value = serde_json::from_str(j.corps.as_deref().unwrap()).unwrap();
        assert_eq!(v["compte"]["credentials"]["password"], MARQUE);
        assert_eq!(v["compte"]["credentials"]["otp"], MARQUE);
        assert_eq!(v["liste"][0]["client_secret"], MARQUE);
        assert!(v["jeton"].as_str().unwrap().starts_with("eyJ"), "le JWT d'un ENVOI reste (rejoué comme Authorization)");
        assert_eq!(v["code_postal"], "59000", "code_postal reste rejouable");
        assert_eq!(v["compte"]["email"], "a@b.fr");
        assert_eq!((b.mots_de_passe, b.codes, b.jetons_envoi), (1, 1, 1));
        assert!(!j.connexion, "un PUT n'est pas une connexion (mais il ne se rejoue plus : la marque)");
        assert!(refus(&j).unwrap().contains("portait un secret"));

        // Un texte à la forme d'un formulaire, envoyé sans le dire.
        let mut t = echange("POST", "https://www.exemple.fr/x", Some("login=a&pwd=b"), "text/plain;charset=UTF-8");
        corps_envoi(&mut t, &BTreeSet::new());
        assert_eq!(t.corps.unwrap(), format!("login=a&pwd={}", marque_url()));
    }

    /// Les en-têtes d'un envoi : un identifiant `Basic` (un mot de passe) et un en-tête au nom de code sont retirés, et
    /// ne partent pas au rejeu ; un jeton de session (`Bearer`, anti-CSRF) reste, le rejeu en a besoin.
    #[test]
    fn entetes_d_un_envoi() {
        let mut e = echange("GET", "https://www.exemple.fr/api/releves?mois=11", None, "");
        e.entetes = vec![
            ("Authorization".into(), "Basic ZHVwb250OnNlY3JldA==".into()),
            ("X-OTP".into(), "123456".into()),
            ("X-CSRF-Token".into(), "csrf-1".into()),
            ("X-Auth-Token".into(), "session-2".into()),
            ("Accept".into(), "application/json".into()),
        ];
        let b = envoi(&mut e, &BTreeSet::new());
        assert_eq!((b.mots_de_passe, b.codes), (1, 1));
        assert_eq!((e.entetes[0].1.as_str(), e.entetes[1].1.as_str()), (MARQUE, MARQUE));
        assert_eq!((e.entetes[2].1.as_str(), e.entetes[3].1.as_str()), ("csrf-1", "session-2"));
        assert!(refus(&e).is_none(), "une lecture ordinaire se rejoue");
        let a = crate::api::preparer_appel(&e, &[]).unwrap();
        let envoyes: Vec<&String> = a.entetes.as_object().unwrap().keys().collect();
        assert_eq!(envoyes, vec!["Accept", "X-Auth-Token", "X-CSRF-Token"], "le caviardé ne part pas");
        let mut porteur = echange("GET", "https://www.exemple.fr/api/x", None, "");
        porteur.entetes = vec![("Authorization".into(), "Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln".into())];
        envoi(&mut porteur, &BTreeSet::new());
        assert!(porteur.entetes[0].1.starts_with("Bearer eyJ"), "un jeton Bearer reste");
    }

    #[test]
    fn multipart_non_garde_mais_connexion_reconnue() {
        let corps = "------x\r\nContent-Disposition: form-data; name=\"login\"\r\n\r\na\r\n------x\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nsecret-mp\r\n------x--\r\n";
        let mut m = echange("POST", "https://www.exemple.fr/api/session", Some(corps), "multipart/form-data; boundary=----x");
        let b = corps_envoi(&mut m, &BTreeSet::new());
        assert_eq!(m.corps, None);
        assert_eq!(m.corps_omis.as_deref(), Some(format!("multipart, {} octets", corps.len()).as_str()));
        assert_eq!(b.multiparts, 1);
        assert!(m.connexion, "le mot de passe vu avant de jeter le corps");
        let r = refus(&m).unwrap();
        assert!(r.contains("connexion"), "{r}");
        // Un envoi multipart sans mot de passe : pas une connexion, mais ne se rejoue pas sans son corps.
        let mut f = echange("POST", "https://www.exemple.fr/api/piece", Some("------x\r\nContent-Disposition: form-data; name=\"fichier\"\r\n\r\nx\r\n"), "multipart/form-data; boundary=----x");
        corps_envoi(&mut f, &BTreeSet::new());
        assert!(!f.connexion);
        assert!(refus(&f).unwrap().contains("multipart"));
    }

    #[test]
    fn retours_d_authentification_dans_les_adresses() {
        let (u, n) = adresse("https://www.exemple.fr/oauth2/callback?code=abc123&state=xyz&lang=fr");
        assert_eq!(u, format!("https://www.exemple.fr/oauth2/callback?code={m}&state={m}&lang=fr", m = marque_url()));
        assert_eq!(n, 2);
        // `code` ET `state` : retirés sur tout chemin ; `code` seul sur un chemin ordinaire : gardé.
        assert_eq!(adresse("https://www.exemple.fr/retour?code=a&state=b").1, 2);
        assert_eq!(adresse("https://www.exemple.fr/api/villes?code=59000").1, 0);
        assert_eq!(adresse("https://www.exemple.fr/api/villes?code_postal=59000&page=2").1, 0);
        // Un nom fort, partout ; le fragment d'un retour OAuth implicite ; un JWT dans le chemin.
        let (u, n) = adresse("https://www.exemple.fr/api/x?password=p&q=1");
        assert_eq!((u.contains("q=1"), u.contains("password=p"), n), (true, false, 1));
        let (u, n) = adresse("/connexion/retour#access_token=jeton&token_type=bearer");
        assert_eq!(u, format!("/connexion/retour#access_token={}&token_type=bearer", marque_url()));
        assert_eq!(n, 1);
        let (u, n) = adresse("https://www.exemple.fr/lien/eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln/ouvrir");
        assert_eq!((u, n), (format!("https://www.exemple.fr/lien/{}/ouvrir", marque_url()), 1));
        // CAS (ticket), SAML : sur leur chemin.
        assert_eq!(adresse("https://sso.exemple.fr/cas/login?service=x&ticket=ST-1").1, 1);
        assert_eq!(adresse("https://www.exemple.fr/saml/acs?SAMLResponse=PHNhbWw%2B").1, 1);
        // Un chemin qui contient « cas » sans en être un : rien.
        assert_eq!(adresse("https://www.exemple.fr/vacances?code=a&ticket=b").1, 0);
    }

    #[test]
    fn location_d_une_redirection_et_entetes_de_reponse() {
        let mut e = echange("POST", "https://www.exemple.fr/connexion", Some("a=b"), "application/x-www-form-urlencoded");
        e.entetes_rep = vec![
            ("Location".into(), "/connexion/retour?code=c0de&state=5tate".into()),
            ("X-Auth-Token".into(), "jeton-de-reponse".into()),
            ("Content-Type".into(), "text/html".into()),
        ];
        let b = entetes_reponse(&mut e);
        assert_eq!(e.entetes_rep[0].1, format!("/connexion/retour?code={m}&state={m}", m = marque_url()));
        assert_eq!(e.entetes_rep[1].1, MARQUE);
        assert_eq!(e.entetes_rep[2].1, "text/html");
        assert_eq!((b.adresses, b.jetons_reponse), (2, 1));
    }

    #[test]
    fn page_html_champ_cache_et_meta_csrf() {
        let page = r#"<html><head><meta name="csrf-token" content="meta-jeton-1"><META NAME='_csrf' CONTENT='meta-jeton-2'>
<meta name="description" content="Boutique"></head><body><form method="post" action="/connexion">
<input type="hidden" name="authenticity_token" value="cache-jeton-3">
<input name="_token" type="hidden" value='cache-jeton-4' />
<input type=password name=codeAcces value=prerempli>
<input type="text" name="identifiant" value="dupont">
<input type="hidden" name="etape" value="2">
<input type="password" name="mdp_vide" value="">
</form></body></html>"#;
        let mut appris = BTreeSet::new();
        let (t, n) = caviarder_html(page, &mut appris);
        for s in ["meta-jeton-1", "meta-jeton-2", "cache-jeton-3", "cache-jeton-4", "prerempli"] {
            assert!(!t.contains(s), "{s} : {t}");
        }
        assert_eq!(n, 5);
        assert!(t.contains(r#"content="Boutique""#) && t.contains(r#"value="dupont""#) && t.contains(r#"value="2""#));
        assert!(appris.contains("codeacces") && appris.contains("mdpvide"), "{appris:?}");
        // Le nom appris est fort pour la suite de la capture.
        let mut f = echange("POST", "https://www.exemple.fr/api/espace", Some("numero=12&codeAcces=4321"), "application/x-www-form-urlencoded");
        let b = corps_envoi(&mut f, &appris);
        assert!(!f.corps.as_deref().unwrap().contains("4321"));
        assert_eq!(b.mots_de_passe, 1);
        assert!(f.connexion, "un mot de passe appris envoyé : une connexion");
    }

    /// Les pièges d'une vraie page (relecture du 04/12) : une apostrophe dans un commentaire, une comparaison et une
    /// apostrophe échappée dans un script, un `<input` de script au guillemet jamais fermé. Le balayage ne lit que les
    /// `<input` et les `<meta`, chacun pour lui : la suite de la page est caviardée comme sans piège, et le nom du champ
    /// de mot de passe (qui n'est pas un nom fort) est appris.
    #[test]
    fn page_html_aux_pieges() {
        let formulaire = r#"<meta name="csrf-token" content="meta-jeton-1"><form method="post" action="/espace/valider">
<input type="hidden" name="csrf" value="cache-jeton-2"><label>Code d'accès</label>
<input type="password" name="zoneSaisie" value="prerempli-3"><input type="text" name="identifiant" value="dupont"></form>"#;
        for piege in [
            "<!-- Formulaire d'identification -->",
            r"<script>for(var i=0;i<n;i++){} alert('Vous n\'êtes pas connecté')</script>",
            r#"<script>var h = "<input value='" + v;</script>"#,
            "<p>Si 3 < 4, l'accès est ouvert</p>",
        ] {
            let mut appris = BTreeSet::new();
            let page = format!("<html><head>{piege}</head><body>{formulaire}</body></html>");
            let (t, n) = caviarder_html(&page, &mut appris);
            for s in ["meta-jeton-1", "cache-jeton-2", "prerempli-3"] {
                assert!(!t.contains(s), "{piege} : {s} reste : {t}");
            }
            assert_eq!(n, 3, "{piege}");
            assert!(t.contains(piege) && t.contains(r#"value="dupont""#) && t.contains("Code d'accès"), "{t}");
            assert!(appris.contains("zonesaisie"), "{piege} : {appris:?}");
        }
        // Un `<input` dans la valeur d'un autre : une seule marque, sans chevauchement.
        let (t, n) = caviarder_html(r#"<input type=password value="<input type=password value=x>"> fin"#, &mut BTreeSet::new());
        assert_eq!((t.as_str(), n), (r#"<input type=password value="‹caviardé›"> fin"#, 1));
        // Un guillemet jamais fermé : la balise s'arrête au premier `>`, la suite est lue.
        let (t, n) = caviarder_html(r#"<meta name='csrf content=x><input type=password value=y>"#, &mut BTreeSet::new());
        assert_eq!((t.as_str(), n), (r#"<meta name='csrf content=x><input type=password value=‹caviardé›>"#, 1));
    }

    #[test]
    fn jetons_d_une_reponse_json_et_corps_binaire() {
        let mut appris = BTreeSet::new();
        let r = r#"{"access_token":"at-1","refresh_token":"rt-2","token":"t-3","expires_in":3600,"profil":{"nom":"X","sessionToken":"st-4"},"donnee":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln"}"#;
        let (t, b) = corps_reponse(r.to_string(), false, &mut appris);
        let t = t.unwrap();
        for s in ["at-1", "rt-2", "t-3", "st-4", "eyJ"] {
            assert!(!t.contains(s), "{s} : {t}");
        }
        assert!(t.contains("3600") && t.contains("\"nom\":\"X\""));
        assert_eq!(b.jetons_reponse, 5, "un JWT d'une réponse, quel que soit son nom");
        // Rien à retirer : le texte d'origine, à l'octet près.
        let (t, b) = corps_reponse("{ \"resultats\": [] }".into(), false, &mut appris);
        assert_eq!((t.as_deref(), b.valeurs()), (Some("{ \"resultats\": [] }"), 0));
        let (t, b) = corps_reponse("JVBERi0xLjQ=".into(), true, &mut appris);
        assert_eq!((t, b.binaires), (None, 1));
        assert!(binaire("application/pdf") && binaire("image/png") && binaire("application/octet-stream"));
        assert!(!binaire("application/json") && !binaire("application/vnd.api+json") && !binaire("text/html") && !binaire(""));
    }

    /// Relecture finale du 04/12 (C6) : les jetons courants d'une RÉPONSE ne dorment plus dans capture.har — le jeton
    /// anti-CSRF d'ASP.NET, un champ caché `token`, un `ViewState`, un attribut `data-csrf`, un jeton et un JWT d'un
    /// `<script>` ; dans un JSON, `sessionId`, `apiKey`, `csrf`, `jeton` (même derrière un préfixe anti-XSSI, même sur
    /// plusieurs lignes) ; dans un XML, le texte d'un élément au nom secret ; partout, les JWT. Une donnée reste : un
    /// identifiant saisi, un nom, `code_postal` ; un objet `session` est parcouru, pas effacé.
    /// Relecture finale du 04/12 (C16) : ce qu'un rejeu MONTRE d'une réponse vivante — le caviardage de la capture ;
    /// un identifiant de 36 caractères reste affiché, un texte sans jeton reste tel quel.
    #[test]
    fn reponse_vivante_montrable() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln";
        let corps = format!(
            r#"{{"access_token": "AT-BANC", "auth": {{"bearer": "{jwt}"}}, "sessionId": "S-1", "apiKey": "K-2", "csrf": "C-3",
 "utilisateur": "banc", "dossier": "3f2c8a1e-9b7d-4c21-a6f0-5e8d2b1c9a07", "code_postal": "59000"}}"#
        );
        let t = reponse_montrable(&corps);
        for secret in ["AT-BANC", "eyJ", "S-1", "K-2", "C-3"] {
            assert!(!t.contains(secret), "{secret} : {t}");
        }
        assert!(t.contains(MARQUE) && t.contains("banc") && t.contains("3f2c8a1e-9b7d-4c21-a6f0-5e8d2b1c9a07") && t.contains("59000"), "{t}");
        let page = r#"<html><body><form><input type="hidden" name="_csrf" value="CSRF-BANC"><input name="q" value="doliprane"></form></body></html>"#;
        let t = reponse_montrable(page);
        assert!(!t.contains("CSRF-BANC") && t.contains("doliprane"), "{t}");
        let sans = r#"{"resultats": [{"cip": "3400935955838", "nom": "Doliprane 1000 mg", "prix": 2.18}],  "total": 1}"#;
        assert_eq!(reponse_montrable(sans), sans, "rien à retirer : le texte tel quel, espaces compris");
        let h = json!({"content-type": "application/json", "x-csrf-token": "ENTETE-BANC", "x-request-id": "abc"});
        assert_eq!(entetes_montrables(&h), json!({"content-type": "application/json", "x-csrf-token": MARQUE, "x-request-id": "abc"}));
    }

    #[test]
    fn jetons_courants_d_une_reponse() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln";
        let lire = |t: String| {
            let (t, b) = corps_reponse(t, false, &mut BTreeSet::new());
            (t.unwrap(), b.jetons_reponse)
        };
        let page = format!(
            r#"<!doctype html><html><head><title>Espace</title></head><body data-csrf="data-3" class="accueil">
<form><input type="hidden" name="__RequestVerificationToken" value="rvt-1"><input type="hidden" name="token" value="nu-2">
<input type="hidden" name="__VIEWSTATE" value="vs-11"><input type="text" name="identifiant" value="dupont"></form>
<script>var j = "{jwt}"; var csrfToken = 'js-12'; window.reglages = {{"apiKey": "js-13", "langue": "fr"}};
if (a < b) {{ titre = "Mes documents"; }}</script></body></html>"#
        );
        let (t, n) = lire(page);
        for s in ["rvt-1", "nu-2", "data-3", "vs-11", "js-12", "js-13", "eyJ"] {
            assert!(!t.contains(s), "{s} reste : {t}");
        }
        assert_eq!(n, 7, "{t}");
        for s in [r#"value="dupont""#, r#"class="accueil""#, r#""langue": "fr""#, r#"titre = "Mes documents""#, "<title>Espace</title>"] {
            assert!(t.contains(s), "{s} perdu : {t}");
        }
        let json = format!(
            r#"{{"sessionId":"s-4","apiKey":"k-5","csrf":"c-6","jeton":"j-7","nom":"DUPONT","code_postal":"59000","cip":"3400935955838","session":{{"sid":"s-14","ouverte":true}},"lien":"{jwt}"}}"#
        );
        let (t, n) = lire(json.clone());
        for s in ["s-4", "k-5", "c-6", "j-7", "s-14", "eyJ"] {
            assert!(!t.contains(s), "{s} reste : {t}");
        }
        assert_eq!(n, 6);
        for s in [r#""nom":"DUPONT""#, r#""code_postal":"59000""#, r#""cip":"3400935955838""#, r#""ouverte":true"#] {
            assert!(t.contains(s), "{s} perdu : {t}");
        }
        // Derrière un préfixe anti-XSSI, le JSON est lu de même, et le préfixe gardé.
        let (t, n) = lire(format!(")]}}',\n{json}"));
        assert!(t.starts_with(")]}',\n{") && n == 6 && !t.contains("s-4") && !t.contains("j-7") && t.contains("DUPONT"), "{t}");
        // Un JSON par ligne : pas un JSON, mais ses jetons partent quand même.
        let (t, n) = lire("{\"jeton\":\"j-15\",\"n\":1}\n{\"jeton\":\"j-16\",\"n\":2}\n".into());
        assert!(n == 2 && !t.contains("j-15") && !t.contains("j-16") && t.contains("\"n\":2"), "{t}");
        // Un corps texte : les JWT, et une valeur nue au nom de jeton.
        let (t, n) = lire(format!("etat=ok ; jeton=t-8 ; {jwt}\n"));
        assert!(n == 2 && !t.contains("eyJ") && !t.contains("t-8") && t.starts_with("etat=ok ; jeton=‹caviardé› ; "), "{t}");
        // Un XML : le texte des éléments au nom secret, les JWT.
        let (t, n) = lire(format!(
            "<?xml version=\"1.0\"?><session><ns:token>x-9</ns:token><password>p-10</password><jwt>{jwt}</jwt><nom>DUPONT</nom></session>"
        ));
        assert!(n == 3 && !t.contains("x-9") && !t.contains("p-10") && !t.contains("eyJ") && t.contains("<nom>DUPONT</nom>"), "{t}");
        // Rien à retirer : le texte d'origine, à l'octet près.
        for intact in ["<html><body><p>Bonjour, l'été</p></body></html>", "date;montant\r\n2026-11-05;12,5\r\n"] {
            assert_eq!(lire(intact.to_string()), (intact.to_string(), 0));
        }
        // Un ENVOI garde ses jetons, dont le rejeu a besoin : seuls les noms forts partent.
        let mut e = echange("POST", "https://www.exemple.fr/api/x", Some(r#"{"csrf":"c-6","jeton":"j-7","sessionId":"s-4"}"#), "application/json");
        assert_eq!(corps_envoi(&mut e, &BTreeSet::new()).valeurs(), 0);
        assert!(e.corps.as_deref().is_some_and(|c| c.contains("c-6") && c.contains("j-7") && c.contains("s-4")));
    }

    #[test]
    fn connexions_reconnues() {
        for (m, u, c, ct) in [
            ("POST", "https://www.exemple.fr/connexion", Some("a=1"), "application/x-www-form-urlencoded"),
            ("POST", "https://www.exemple.fr/api/auth/login", Some("{}"), "application/json"),
            ("POST", "https://idp.exemple.fr/oauth2/token", Some("grant_type=x"), "application/x-www-form-urlencoded"),
            ("POST", "https://www.exemple.fr/j_security_check", None, ""),
            ("POST", "https://www.exemple.fr/users/sign_in", None, ""),
            ("POST", "https://www.exemple.fr/auth/sso", None, ""),
            ("POST", "https://www.exemple.fr/api/session", Some(r#"{"user":"a","password":"b"}"#), "application/json"),
            ("POST", "https://www.exemple.fr/api/verifier", Some("otp=123456"), "application/x-www-form-urlencoded"),
        ] {
            assert!(est_connexion(&echange(m, u, c, ct)), "{u}");
        }
        for (m, u) in [("GET", "https://www.exemple.fr/connexion"), ("POST", "https://www.exemple.fr/api/panier"), ("POST", "https://www.exemple.fr/assortiment")] {
            assert!(!est_connexion(&echange(m, u, Some("{}"), "application/json")), "{m} {u}");
        }
    }

    #[test]
    fn parametres_secrets_refuses() {
        let e = echange(
            "POST",
            "https://www.exemple.fr/api/x?q=1",
            Some(&format!(r#"{{"jeton_maison":"{MARQUE}","quantite":2}}"#)),
            "application/json",
        );
        let p = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        let err = refus_parametres(&e, &p("password", "valeur-secrete")).unwrap_err();
        assert!(err.contains("un secret ne se passe jamais en argument") && !err.contains("valeur-secrete"), "{err}");
        assert!(refus_parametres(&e, &p("jeton_maison", "v")).unwrap_err().contains("jamais en argument"), "valeur retirée à la capture");
        assert!(refus_parametres(&e, &p("q", MARQUE)).unwrap_err().contains("n'est pas une valeur"));
        assert!(refus_parametres(&e, &p("quantite", "3")).is_ok());
        assert!(refus_parametres(&e, &p("q", "2")).is_ok());
    }

    #[test]
    fn sites_de_capture_et_par_defaut() {
        assert_eq!(site_par_defaut("https://www.exemple.fr/espace?x=1").as_deref(), Some("exemple.fr"));
        assert_eq!(site_par_defaut("https://api.exemple.fr/").as_deref(), Some("api.exemple.fr"));
        assert_eq!(site_par_defaut("https://www.exemple.fr:8443/").as_deref(), Some("https://www.exemple.fr:8443"));
        assert_eq!(site_par_defaut("http://127.0.0.1:8080/x").as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(site_par_defaut("http://localhost:3000/").as_deref(), Some("http://localhost:3000"));
        assert_eq!(site_par_defaut("about:blank"), None);
        assert_eq!(site_par_defaut("chrome://newtab/"), None);
        assert_eq!(sites_de_capture(&[], Some("http://127.0.0.1:8080/")), (vec!["http://127.0.0.1:8080".to_string()], true));
        assert_eq!(sites_de_capture(&[], Some("about:blank")), (vec![], false));
        let s = vec!["exemple.fr".to_string(), "Exemple.fr".into(), "https://autre.fr/".into()];
        assert_eq!(sites_de_capture(&s, Some("http://x.fr/")), (vec!["exemple.fr".to_string(), "https://autre.fr".into()], false));
        assert!(valider_sites(&["exemple.fr".into(), "localhost".into(), "poste:8080".into(), "http://poste".into()]).is_ok());
        assert!(valider_sites(&["fr".into()]).unwrap_err().contains("tout un domaine"));
        assert!(ligne_sites(&[], false).contains("tous les sites"));
        assert!(ligne_sites(&["exemple.fr".into()], true).contains("onglet actif"));
        // Le juge commun : un motif de la liste, sur l'adresse ou sur l'adresse jointe.
        let liste = crate::api::sites::liste(Some("sante.exemple,127.0.0.1:8039"));
        assert!(sante_selon(&liste, "https://pro.sante.exemple/", None));
        assert!(sante_selon(&liste, "http://nom.public.exemple/", "127.0.0.1:8039".parse().ok()));
        assert!(!sante_selon(&liste, "https://exemple.fr/", "203.0.113.7:443".parse().ok()));
        let juge: Juge = Arc::new(move |u, d| sante_selon(&liste, u, d));
        assert!(motif_de_sante(&juge, "sante.exemple") && motif_de_sante(&juge, "https://pro.sante.exemple"));
        assert!(!motif_de_sante(&juge, "exemple.fr"));
    }

    #[test]
    fn compte_rendu_en_nombres() {
        let mut m = Meta::default();
        assert_eq!(compte_rendu(&m), "rien à caviarder à l'écriture");
        m.caviardage = Bilan { mots_de_passe: 1, jetons_reponse: 2, adresses: 1, binaires: 3, ..Default::default() };
        m.hors_sites = 12;
        assert_eq!(
            compte_rendu(&m),
            "caviardé à l'écriture : 1 mot de passe, 2 jetons de réponse, 1 code dans une adresse ; 3 corps binaires non gardés ; 12 échanges hors des sites demandés"
        );
    }
}
