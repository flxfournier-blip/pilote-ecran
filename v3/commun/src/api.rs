//! `ecran api` — la partie commune à Linux et Windows (03/12/2026) : un site sans API devient une API.
//!
//! Idée reprise de reverse-api-engineer (kalil0321, licence MIT) — l'idée seulement, aucun code repris. Lui enregistre
//! le trafic dans un HAR et confie ce fichier (cookies et jetons compris) à une IA en ligne qui écrit un client aux
//! identifiants recopiés en dur. Ici rien ne sort du poste :
//! - [`Releve`] tient les échanges à partir des événements DevTools `Network.*` du navigateur de l'agent : pages, XHR,
//!   fetch et flux gardés ; images, scripts, polices et mesure d'audience écartés ; aucun cookie lu ni gardé ;
//! - [`ecrire`] pose la capture sur le poste (HAR 1.2, que Chrome DevTools sait ouvrir), privée (0600/0700 sous
//!   Unix ; sous Windows, `%LOCALAPPDATA%` est déjà à l'utilisateur seul) ;
//! - [`resume_texte`] et [`detail_texte`] en font la carte des points d'entrée SANS IA ni réseau, sans aucune valeur
//!   par défaut (une page peut porter des données personnelles, et l'agent qui lit peut être en ligne) ;
//! - [`preparer_appel`] et [`expression_appel`] rejouent un échange DANS une page du même site (le `fetch` du
//!   navigateur : ses cookies, sa session — aucun identifiant ne quitte le navigateur), paramètres changés ;
//!   [`refus_methode`] : hors GET/HEAD, `--ecrire` est exigé.
//!
//! Le reste — écouter les pages, demander les corps, choisir l'onglet, rendre l'enveloppe — est propre à chaque
//! plateforme (`service/src/navigateur/api.rs` sous Linux, `windows/src/api.rs` sous Windows).

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub mod caviardage;
pub mod chemin;
pub mod comparer;
pub mod dossier;
pub mod fichier;
pub mod historique;
pub mod plage;
pub mod politesse;
pub mod retention; // lot L9 : compacter, effacer, l'âge des captures
pub mod sites;
pub mod surveillance;
pub mod verdict;

/// Une capture s'arrête et s'écrit d'elle-même après ce temps (une écoute oubliée n'enregistre pas la journée).
pub const DUREE_MAX_S: u64 = 30 * 60;
/// Échanges gardés par capture, au plus.
pub const MAX_ECHANGES: usize = 3000;
/// Corps de réponse gardé, par échange (au-delà : tronqué, et dit).
pub const MAX_CORPS: usize = 2 * 1024 * 1024;
/// Corps gardés, par capture (le service tient en mémoire la capture en cours).
pub const MAX_OCTETS: u64 = 64 * 1024 * 1024;
/// Réponse d'un appel rejoué, au plus (au-delà : tronquée, et dit).
pub const MAX_SORTIE: usize = 5 * 1024 * 1024;
/// Réponse affichée en texte (le reste : `--brut` ou `--json`).
pub const LU_MAX: usize = 20_000;

/// Hôtes de mesure d'audience et de publicité : jamais une API du site.
const BRUIT: &[&str] = &[
    "google-analytics.com",
    "analytics.google.com",
    "googletagmanager.com",
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "connect.facebook.net",
    "hotjar.com",
    "hotjar.io",
    "clarity.ms",
    "segment.io",
    "segment.com",
    "sentry.io",
    "datadoghq.com",
    "datadoghq.eu",
    "nr-data.net",
    "newrelic.com",
    "xiti.com",
    "at-o.net",
    "criteo.com",
    "criteo.net",
    "taboola.com",
    "outbrain.com",
    "bat.bing.com",
    "contentsquare.net",
    "abtasty.com",
    "cookielaw.org",
    "onetrust.com",
    "trustcommander.net",
    "tagcommander.com",
    "eulerian.net",
    "piwik.pro",
    "matomo.cloud",
    "analytics.tiktok.com",
    "px.ads.linkedin.com",
];

/// En-têtes que `fetch` refuse de poser (le navigateur les met lui-même) ou qu'on ne rejoue jamais.
const INTERDITS: &[&str] = &[
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "connection",
    "content-length",
    "cookie",
    "cookie2",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "referer",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "via",
];

/// En-têtes ordinaires d'un navigateur : pas la peine de les citer dans la carte.
const ORDINAIRES: &[&str] = &[
    "accept",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "if-modified-since",
    "if-none-match",
    "origin",
    "pragma",
    "priority",
    "purpose",
    "referer",
    "upgrade-insecure-requests",
    "user-agent",
];

/// Mots d'un nom de champ ou d'en-tête qui annoncent un secret (ou une donnée qui ne se montre pas).
const SECRETS: &[&str] = &[
    "authorization",
    "auth",
    "cookie",
    "token",
    "jwt",
    "bearer",
    "secret",
    "password",
    "passwd",
    "pwd",
    "pass",
    "mdp",
    "motdepasse",
    "session",
    "sessionid",
    "sid",
    "csrf",
    "xsrf",
    "key",
    "apikey",
    "otp",
    "code",
    "pin",
    "iban",
    "bic",
    "nir",
    "cvv",
    "cvc",
    "signature",
    "sig",
    "nonce",
    "credential",
    "credentials",
    "jeton",
    "cle",
];

// ---------------------------------------------------------------------------------------------------------------
// Les données.

/// Un échange gardé : une requête et sa réponse.
#[derive(Clone, Debug, Default)]
pub struct Echange {
    pub numero: usize,
    /// `document`, `xhr`, `fetch` ou `eventsource`.
    pub genre: String,
    pub methode: String,
    pub url: String,
    /// La page d'où part l'échange (son origine décide de l'onglet où le rejouer).
    pub document: String,
    pub entetes: Vec<(String, String)>,
    pub corps: Option<String>,
    /// Début, en secondes depuis 1970.
    pub debut: f64,
    /// Horloge de DevTools au départ (pour la durée).
    pub t0: f64,
    pub duree_ms: Option<f64>,
    pub statut: Option<u16>,
    pub statut_texte: String,
    pub entetes_rep: Vec<(String, String)>,
    pub mime: String,
    pub reponse: Option<String>,
    pub base64: bool,
    pub tronque: bool,
    pub taille: u64,
    pub echec: Option<String>,
    /// Une connexion (lot L2, `caviardage::est_connexion`) : jamais rejouée, même avec `--ecrire`.
    pub connexion: bool,
    /// Ce qui n'a pas été gardé de ses corps : « multipart, N octets » (l'envoi), « application/pdf, N octets »
    /// (la réponse).
    pub corps_omis: Option<String>,
    /// Les valeurs retirées à la capture dans cet échange (mots de passe, codes, jetons).
    pub caviardes: u32,
    /// L'adresse réellement jointe (`IP:PORT`, `[IPv6]:PORT`), quand DevTools la donne.
    pub distante: Option<String>,
}

impl Echange {
    /// L'adresse réellement jointe, lue.
    pub fn adresse_jointe(&self) -> Option<SocketAddr> {
        self.distante.as_deref()?.parse().ok()
    }
}

/// Ce qu'on sait d'une capture (écrit dans `meta.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    #[serde(default)]
    pub nom: String,
    #[serde(default)]
    pub par: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub profil: String,
    #[serde(default)]
    pub debut: f64,
    /// L'heure locale du début (`AAAA-MM-JJTHH:MM:SS`), posée par la plateforme.
    #[serde(default)]
    pub debut_local: String,
    #[serde(default)]
    pub fin: Option<f64>,
    #[serde(default)]
    pub fin_local: String,
    #[serde(default)]
    pub echanges: usize,
    #[serde(default)]
    pub points: usize,
    #[serde(default)]
    pub ecartees: usize,
    #[serde(default)]
    pub perdus: u64,
    #[serde(default)]
    pub pleine: bool,
    #[serde(default)]
    pub arret: String,
    /// Lot L2 : les valeurs retirées à la capture (le détail par sorte : `caviardage`).
    #[serde(default)]
    pub caviardes: u32,
    /// Les sites gardés (`--site`, ou celui de l'onglet actif) ; vide : tous.
    #[serde(default)]
    pub sites: Vec<String>,
    /// Les échanges de sites de santé, jamais gardés.
    #[serde(default)]
    pub ecartes_sante: usize,
    /// Les échanges du compte d'un tiers du foyer, jamais gardés (relecture finale du 04/12).
    #[serde(default)]
    pub ecartes_tiers: usize,
    /// Ce qui a été retiré à la capture, par sorte (des nombres).
    #[serde(default)]
    pub caviardage: caviardage::Bilan,
    /// Les échanges hors des sites gardés (comptés aussi dans `ecartees`).
    #[serde(default)]
    pub hors_sites: usize,
    /// `--site` manquait : le site gardé est celui de l'onglet actif au début.
    #[serde(default)]
    pub site_par_defaut: bool,
    /// Lot L9 : l'heure locale de la compaction (`retention::compacter`) ; vide : la capture entière.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub compactee: String,
}

/// Ce que la plateforme doit demander à DevTools pour compléter un échange. `i` : le NUMÉRO de l'échange (stable : un
/// échange retiré entre-temps ne décale pas les autres), à rendre tel quel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ALire {
    /// `Network.getResponseBody {requestId}` sur cette page, puis [`Releve::reponse_lue`].
    Reponse { page: String, requete: String, i: usize },
    /// `Network.getRequestPostData {requestId}` sur cette page, puis [`Releve::envoi_lu`].
    Envoi { page: String, requete: String, i: usize },
}

/// Le relevé d'une capture : les échanges, tenus à jour par les événements `Network.*` de chaque page. Chaque échange
/// est caviardé AVANT d'être rangé (lot L2, [`caviardage`]) ; hors des sites demandés (`meta.sites`), d'un site de
/// santé (le juge de la plateforme, [`Releve::avec_sante`]) ou du compte d'un tiers ([`Releve::avec_tiers`]), il n'est
/// pas gardé.
#[derive(Debug, Default)]
pub struct Releve {
    pub meta: Meta,
    /// Par numéro croissant.
    pub echanges: Vec<Echange>,
    /// (page, requestId) → le numéro de l'échange en cours de cette requête.
    index: HashMap<(String, String), usize>,
    pub octets: u64,
    /// Le juge des sites de santé de la plateforme (aucun : aucun site de santé).
    sante: Option<caviardage::Sante>,
    /// Le juge des comptes de tiers de la plateforme (aucun : aucun compte de tiers).
    tiers: Option<caviardage::Sante>,
    /// Les noms des champs de mot de passe vus dans les pages capturées (compactés) : forts pour la suite.
    appris: BTreeSet<String>,
    /// Le bilan du caviardage, par échange.
    bilans: caviardage::Bilans,
    /// Le dernier numéro donné (jamais redonné).
    dernier: usize,
}

/// Les paramètres de `Network.enable` : des tampons assez grands pour relire les corps après coup.
pub fn parametres_ecoute() -> Value {
    json!({"maxTotalBufferSize": 100_000_000, "maxResourceBufferSize": 10_000_000, "maxPostDataSize": 1_000_000})
}

impl Releve {
    pub fn nouveau(meta: Meta) -> Self {
        Releve {
            meta,
            ..Default::default()
        }
    }

    /// Le juge des sites de santé de la plateforme : leurs échanges ne sont jamais gardés (`meta.ecartes_sante`).
    pub fn avec_sante(mut self, juge: caviardage::Juge) -> Self {
        self.sante = Some(caviardage::Sante(juge));
        self
    }

    /// Le juge des comptes de tiers de la plateforme (le compte d'un autre membre du foyer) : leurs échanges ne sont
    /// jamais gardés (`meta.ecartes_tiers`), même quand la capture garde « tous les sites » (démarrée sur un onglet
    /// vide, sans `--site` : relecture finale du 04/12).
    pub fn avec_tiers(mut self, juge: caviardage::Juge) -> Self {
        self.tiers = Some(caviardage::Sante(juge));
        self
    }

    fn de_sante(&self, url: &str, distante: Option<SocketAddr>) -> bool {
        !url.is_empty() && self.sante.as_ref().is_some_and(|s| (s.0)(url, distante))
    }

    fn de_tiers(&self, url: &str, distante: Option<SocketAddr>) -> bool {
        !url.is_empty() && self.tiers.as_ref().is_some_and(|s| (s.0)(url, distante))
    }

    /// La place d'un échange par son numéro (les numéros croissent ; un échange retiré n'y est plus).
    fn place(&self, numero: usize) -> Option<usize> {
        self.echanges.binary_search_by_key(&numero, |e| e.numero).ok()
    }

    /// Le bilan du caviardage d'un échange, ajouté à son compte.
    fn compter(&mut self, k: usize, b: &caviardage::Bilan) {
        let e = &mut self.echanges[k];
        e.caviardes += b.valeurs();
        self.bilans.ajouter(e.numero, b);
    }

    /// La réponse (ou la redirection) d'un échange : un site de santé ou le compte d'un tiers reconnus à leur adresse
    /// jointe retirent l'échange ; sinon statut, en-têtes caviardés, type, adresse jointe.
    fn reponse_recue(&mut self, numero: usize, r: &Value) {
        let Some(k) = self.place(numero) else {
            return;
        };
        let distante = caviardage::distante(r);
        if distante.is_some() {
            let e = &self.echanges[k];
            let sante = self.de_sante(&e.url, distante) || self.de_sante(&e.document, distante);
            if sante || self.de_tiers(&e.url, distante) || self.de_tiers(&e.document, distante) {
                self.echanges.remove(k);
                self.bilans.retirer(numero);
                if sante {
                    self.meta.ecartes_sante += 1;
                } else {
                    self.meta.ecartes_tiers += 1;
                }
                return;
            }
        }
        let e = &mut self.echanges[k];
        reponse_de(e, r);
        e.distante = distante.map(|a| a.to_string());
        let b = caviardage::entetes_reponse(e);
        self.compter(k, &b);
    }

    /// Un événement DevTools d'une page. Rend ce qu'il faut encore demander (corps de la réponse ou de l'envoi).
    pub fn evenement(&mut self, page: &str, v: &Value, maintenant: f64) -> Option<ALire> {
        let meth = v["method"].as_str().unwrap_or("");
        if !meth.starts_with("Network.") {
            return None;
        }
        let q = &v["params"];
        let rid = q["requestId"].as_str().unwrap_or("");
        if rid.is_empty() {
            return None;
        }
        let cle = (page.to_string(), rid.to_string());
        match meth {
            "Network.requestWillBeSent" => {
                // Une redirection : l'échange précédent reçoit sa réponse (3xx) ; un nouveau commence.
                if let Some(rr) = q.get("redirectResponse").filter(|x| x.is_object()) {
                    if let Some(&n) = self.index.get(&cle) {
                        self.reponse_recue(n, rr);
                        if let Some(k) = self.place(n) {
                            duree(&mut self.echanges[k], q);
                        }
                    }
                    self.index.remove(&cle);
                }
                let genre = q["type"].as_str().unwrap_or("Other");
                let req = &q["request"];
                let url = req["url"].as_str().unwrap_or("");
                if !garder(genre, url) {
                    self.meta.ecartees += 1;
                    return None;
                }
                let document = q["documentURL"].as_str().unwrap_or("");
                // Lot L2 : un site de santé (l'adresse, ou la page d'où part l'échange) n'est jamais gardé ; hors des
                // sites demandés, l'échange est écarté.
                if self.de_sante(url, None) || self.de_sante(document, None) {
                    self.meta.ecartes_sante += 1;
                    return None;
                }
                // Relecture finale du 04/12 : le compte d'un tiers du foyer non plus, quels que soient les sites de la
                // capture — « tous les sites » compris.
                if self.de_tiers(url, None) || self.de_tiers(document, None) {
                    self.meta.ecartes_tiers += 1;
                    return None;
                }
                if !self.meta.sites.is_empty() && !sites::correspond(url, &self.meta.sites) {
                    self.meta.ecartees += 1;
                    self.meta.hors_sites += 1;
                    return None;
                }
                if self.echanges.len() >= MAX_ECHANGES {
                    self.meta.pleine = true;
                    self.meta.ecartees += 1;
                    return None;
                }
                let entetes: Vec<(String, String)> = paires_json(&req["headers"])
                    .into_iter()
                    .filter(|(k, _)| !k.eq_ignore_ascii_case("cookie"))
                    .collect();
                let corps = req["postData"].as_str().map(String::from);
                let manque = corps.is_none() && req["hasPostData"].as_bool() == Some(true);
                self.dernier += 1;
                let n = self.dernier;
                let mut e = Echange {
                    numero: n,
                    genre: genre.to_lowercase(),
                    methode: req["method"].as_str().unwrap_or("GET").to_uppercase(),
                    url: url.to_string(),
                    document: document.to_string(),
                    entetes,
                    corps,
                    debut: q["wallTime"].as_f64().unwrap_or(maintenant),
                    t0: q["timestamp"].as_f64().unwrap_or(0.0),
                    ..Default::default()
                };
                // Caviardé AVANT d'être rangé : adresse, page d'origine, Referer, corps.
                let b = caviardage::envoi(&mut e, &self.appris);
                if let Some(c) = e.corps.as_mut() {
                    *c = tronquer(c, MAX_CORPS);
                }
                self.echanges.push(e);
                self.compter(self.echanges.len() - 1, &b);
                self.index.insert(cle, n);
                manque.then(|| ALire::Envoi {
                    page: page.to_string(),
                    requete: rid.to_string(),
                    i: n,
                })
            }
            "Network.responseReceived" => {
                if let Some(&n) = self.index.get(&cle) {
                    self.reponse_recue(n, &q["response"]);
                }
                None
            }
            "Network.loadingFinished" => {
                let &n = self.index.get(&cle)?;
                let k = self.place(n)?;
                let e = &mut self.echanges[k];
                e.taille = q["encodedDataLength"].as_f64().unwrap_or(0.0) as u64;
                duree(e, q);
                // Un corps binaire n'est jamais gardé, ni même demandé : son type et sa taille seulement.
                if caviardage::binaire(&e.mime) {
                    let omis = format!("{}, {} octets", e.mime, e.taille);
                    caviardage::ajouter_omis(e, omis);
                    let b = caviardage::Bilan { binaires: 1, ..Default::default() };
                    self.compter(k, &b);
                    return None;
                }
                (corps_utile(e) && self.octets < MAX_OCTETS).then(|| ALire::Reponse {
                    page: page.to_string(),
                    requete: rid.to_string(),
                    i: n,
                })
            }
            "Network.loadingFailed" => {
                if let Some(k) = self.index.get(&cle).and_then(|&n| self.place(n)) {
                    let e = &mut self.echanges[k];
                    let raison = q["errorText"].as_str().unwrap_or("échec");
                    e.echec = Some(if q["canceled"].as_bool() == Some(true) {
                        format!("annulée ({raison})")
                    } else {
                        raison.to_string()
                    });
                    duree(e, q);
                }
                None
            }
            _ => None,
        }
    }

    /// Le résultat de `Network.getResponseBody` pour l'échange n° `i` : caviardé (un corps binaire n'est jamais
    /// gardé), PUIS tronqué à 2 Mo et compté dans le plafond de la capture.
    pub fn reponse_lue(&mut self, i: usize, r: &Value) {
        let Some(k) = self.place(i) else {
            return;
        };
        let brut = r["body"].as_str().unwrap_or("").to_string();
        let b64 = r["base64Encoded"].as_bool().unwrap_or(false);
        let octets_bruts = if b64 { brut.len() / 4 * 3 } else { brut.len() };
        let (texte, b) = caviardage::corps_reponse(brut, b64, &mut self.appris);
        let Some(texte) = texte else {
            let e = &mut self.echanges[k];
            let genre = if e.mime.is_empty() { "binaire".to_string() } else { e.mime.clone() };
            caviardage::ajouter_omis(e, format!("{genre}, {octets_bruts} octets"));
            self.compter(k, &b);
            return;
        };
        let tronque = texte.len() > MAX_CORPS;
        let texte = tronquer(&texte, MAX_CORPS);
        if self.octets + texte.len() as u64 > MAX_OCTETS {
            return;
        }
        self.octets += texte.len() as u64;
        let e = &mut self.echanges[k];
        e.reponse = Some(texte);
        e.base64 = false;
        e.tronque = tronque;
        self.compter(k, &b);
    }

    /// Le résultat de `Network.getRequestPostData` pour l'échange n° `i` (un corps que l'événement ne portait pas) :
    /// caviardé, puis tronqué à 2 Mo.
    pub fn envoi_lu(&mut self, i: usize, r: &Value) {
        let (Some(s), Some(k)) = (r["postData"].as_str(), self.place(i)) else {
            return;
        };
        let e = &mut self.echanges[k];
        e.corps = Some(s.to_string());
        let b = caviardage::corps_envoi(e, &self.appris);
        if let Some(c) = e.corps.as_mut() {
            *c = tronquer(c, MAX_CORPS);
        }
        self.compter(k, &b);
    }

    /// Ferme le relevé : fin, raison, nombres (le caviardage des échanges gardés compris).
    pub fn clore(&mut self, fin: f64, fin_local: &str, raison: &str) {
        self.meta.fin = Some(fin);
        self.meta.fin_local = fin_local.to_string();
        self.meta.arret = raison.to_string();
        self.meta.echanges = self.echanges.len();
        self.meta.points = points(&self.echanges).len();
        self.meta.caviardage = self.bilans.total(&self.echanges);
        self.meta.caviardes = self.meta.caviardage.valeurs();
    }
}

fn hote(url: &str) -> String {
    let apres = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let h = apres.split(['/', '?', '#']).next().unwrap_or("");
    let h = h.rsplit('@').next().unwrap_or(h);
    let h = if h.starts_with('[') {
        h.split(']').next().map(|x| format!("{x}]")).unwrap_or_default()
    } else {
        h.split(':').next().unwrap_or("").to_string()
    };
    h.to_lowercase()
}

fn bruit(h: &str) -> bool {
    BRUIT.iter().any(|b| h == *b || h.ends_with(&format!(".{b}")))
}

/// Un échange à garder ? Pages, XHR, fetch et flux, en http(s), hors mesure d'audience.
pub fn garder(genre: &str, url: &str) -> bool {
    matches!(genre, "Document" | "XHR" | "Fetch" | "EventSource")
        && (url.starts_with("https://") || url.starts_with("http://"))
        && !bruit(&hote(url))
}

fn paires_json(h: &Value) -> Vec<(String, String)> {
    h.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn reponse_de(e: &mut Echange, r: &Value) {
    e.statut = r["status"].as_u64().map(|s| s as u16);
    e.statut_texte = r["statusText"].as_str().unwrap_or("").to_string();
    e.entetes_rep = paires_json(&r["headers"])
        .into_iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"))
        .collect();
    e.mime = r["mimeType"].as_str().unwrap_or("").to_string();
}

fn duree(e: &mut Echange, q: &Value) {
    if let Some(t) = q["timestamp"].as_f64() {
        if e.t0 > 0.0 {
            e.duree_ms = Some(((t - e.t0) * 1000.0).max(0.0));
        }
    }
}

/// Le corps de la réponse vaut-il d'être demandé ? Les échanges d'API toujours ; une page, si c'est du texte.
fn corps_utile(e: &Echange) -> bool {
    if matches!(e.statut, Some(204) | Some(304)) || e.echec.is_some() {
        return false;
    }
    match e.genre.as_str() {
        "xhr" | "fetch" => true,
        "document" => e.mime.contains("html") || e.mime.starts_with("text/") || e.mime.contains("json"),
        _ => false,
    }
}

/// Coupé à `n` octets au plus, sur une limite de caractère.
pub fn tronquer(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut k = n;
    while !s.is_char_boundary(k) {
        k -= 1;
    }
    s[..k].to_string()
}

/// Les `n` premiers caractères, et « … » s'il y en avait plus.
pub fn court(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        format!("{t}…")
    } else {
        t
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Écrire, relire.

pub fn nettoyer_nom(n: Option<&str>) -> String {
    n.unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect()
}

/// `20261203-214500[-nom]` à partir de l'heure locale `AAAA-MM-JJTHH:MM:SS`, unique dans le dossier des captures.
pub fn identifiant(racine: &Path, nom: &str, local: &str, epoch: f64) -> String {
    let chiffres: String = local.chars().filter(|c| c.is_ascii_digit()).collect();
    let base = if chiffres.len() >= 14 {
        format!("{}-{}", &chiffres[..8], &chiffres[8..14])
    } else {
        format!("{}", epoch as u64)
    };
    let base = if nom.is_empty() { base } else { format!("{base}-{nom}") };
    let mut id = base.clone();
    let mut k = 2;
    while racine.join(&id).exists() {
        id = format!("{base}-{k}");
        k += 1;
    }
    id
}

pub fn nom_ou_id(m: &Meta) -> String {
    if m.nom.is_empty() {
        m.id.clone()
    } else {
        m.nom.clone()
    }
}

#[cfg(unix)]
fn dossier_prive(d: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(d)
        .map_err(|e| format!("{} : {e}", d.display()))?;
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{} : {e}", d.display()))
}

#[cfg(not(unix))]
fn dossier_prive(d: &Path) -> Result<(), String> {
    // Sous Windows, le dossier d'état est sous %LOCALAPPDATA%, que seul l'utilisateur (et le système) lit.
    std::fs::create_dir_all(d).map_err(|e| format!("{} : {e}", d.display()))
}

fn ouvrir_prive(p: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

fn ecrire_prive(chemin: &Path, contenu: &[u8]) -> Result<(), String> {
    let tmp = chemin.with_extension("tmp");
    let mut f = ouvrir_prive(&tmp).map_err(|e| format!("{} : {e}", tmp.display()))?;
    // Lot L9 (critique, point 24) : un échec ne laisse pas de fichier temporaire (il porterait la capture).
    let ecrit = f.write_all(contenu).map_err(|e| format!("{} : {e}", tmp.display()));
    f.sync_all().ok();
    drop(f);
    let r = ecrit.and_then(|()| std::fs::rename(&tmp, chemin).map_err(|e| format!("{} : {e}", chemin.display())));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Écrit `capture.har` et `meta.json` dans `dossier` (créé privé, comme son parent). Rend le chemin du HAR.
pub fn ecrire(dossier: &Path, m: &Meta, ech: &[Echange]) -> Result<PathBuf, String> {
    if let Some(parent) = dossier.parent() {
        dossier_prive(parent)?;
    }
    dossier_prive(dossier)?;
    let har = dossier.join("capture.har");
    let texte = serde_json::to_vec(&vers_har(m, ech)).map_err(|e| e.to_string())?;
    ecrire_prive(&har, &texte)?;
    let meta = serde_json::to_vec_pretty(m).map_err(|e| e.to_string())?;
    ecrire_prive(&dossier.join("meta.json"), &meta)?;
    Ok(har)
}

/// Date ISO 8601 en UTC (HAR : `startedDateTime`).
pub fn iso_utc(t: f64) -> String {
    let ms = (t * 1000.0).round() as i64;
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (jours, s) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Jours depuis 1970 → date civile (algorithme de H. Hinnant).
    let z = jours + 719_468;
    let ere = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let jour = doy - (153 * mp + 2) / 5 + 1;
    let mois = if mp < 10 { mp + 3 } else { mp - 9 };
    let an = yoe + ere * 400 + i64::from(mois <= 2);
    format!(
        "{an:04}-{mois:02}-{jour:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        s / 3600,
        (s % 3600) / 60,
        s % 60
    )
}

fn entetes_har(h: &[(String, String)]) -> Vec<Value> {
    h.iter().map(|(k, v)| json!({"name": k, "value": v})).collect()
}

fn entete(h: &[(String, String)], nom: &str) -> Option<String> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(nom)).map(|(_, v)| v.clone())
}

pub fn vers_har(m: &Meta, ech: &[Echange]) -> Value {
    let entrees: Vec<Value> = ech
        .iter()
        .map(|e| {
            let (_, _, q) = decouper(&e.url);
            let mut req = json!({
                "method": e.methode, "url": e.url, "httpVersion": "HTTP/1.1", "headers": entetes_har(&e.entetes),
                "queryString": paires(&q).into_iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>(),
                "cookies": [], "headersSize": -1, "bodySize": e.corps.as_ref().map(|c| c.len() as i64).unwrap_or(0),
            });
            if let Some(c) = &e.corps {
                req["postData"] = json!({"mimeType": entete(&e.entetes, "content-type").unwrap_or_default(), "text": c});
            }
            let mut contenu = json!({"size": e.taille, "mimeType": e.mime});
            if let Some(r) = &e.reponse {
                contenu["text"] = json!(r);
                if e.base64 {
                    contenu["encoding"] = json!("base64");
                }
            }
            let mut x = json!({
                "startedDateTime": iso_utc(e.debut), "time": e.duree_ms.unwrap_or(0.0), "request": req,
                "response": {
                    "status": e.statut.unwrap_or(0), "statusText": e.statut_texte, "httpVersion": "HTTP/1.1",
                    "headers": entetes_har(&e.entetes_rep), "cookies": [], "content": contenu,
                    "redirectURL": entete(&e.entetes_rep, "location").unwrap_or_default(), "headersSize": -1,
                    "bodySize": e.taille,
                },
                "cache": {}, "timings": {"send": 0, "wait": e.duree_ms.unwrap_or(0.0), "receive": 0},
                "_numero": e.numero, "_genre": e.genre, "_document": e.document, "_debut": e.debut,
                "_tronque": e.tronque, "_echec": e.echec,
                "_connexion": e.connexion, "_corpsOmis": e.corps_omis, "_caviardes": e.caviardes,
            });
            // L'adresse jointe : `serverIPAddress` (HAR 1.2, l'adresse seule) et `_distante` (avec le port).
            if let Some(a) = e.adresse_jointe() {
                x["serverIPAddress"] = json!(a.ip().to_string());
                x["_distante"] = json!(a.to_string());
            }
            x
        })
        .collect();
    json!({"log": {
        "version": "1.2",
        "creator": {"name": "pilote-écran (ecran api)", "version": env!("CARGO_PKG_VERSION")},
        "pages": [], "entries": entrees, "_capture": m, "_caviardes": m.caviardes,
    }})
}

fn paires_har(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    (
                        x["name"].as_str().unwrap_or("").to_string(),
                        x["value"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn depuis_har(v: &Value) -> Vec<Echange> {
    let Some(entrees) = v["log"]["entries"].as_array() else {
        return vec![];
    };
    entrees
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let rq = &x["request"];
            let rp = &x["response"];
            let c = &rp["content"];
            Echange {
                numero: x["_numero"].as_u64().map(|n| n as usize).unwrap_or(i + 1),
                genre: x["_genre"].as_str().unwrap_or("").to_string(),
                methode: rq["method"].as_str().unwrap_or("GET").to_string(),
                url: rq["url"].as_str().unwrap_or("").to_string(),
                document: x["_document"].as_str().unwrap_or("").to_string(),
                entetes: paires_har(&rq["headers"]),
                corps: rq["postData"]["text"].as_str().map(String::from),
                debut: x["_debut"].as_f64().unwrap_or(0.0),
                t0: 0.0,
                duree_ms: x["time"].as_f64(),
                statut: rp["status"].as_u64().filter(|s| *s > 0).map(|s| s as u16),
                statut_texte: rp["statusText"].as_str().unwrap_or("").to_string(),
                entetes_rep: paires_har(&rp["headers"]),
                mime: c["mimeType"].as_str().unwrap_or("").to_string(),
                reponse: c["text"].as_str().map(String::from),
                base64: c["encoding"].as_str() == Some("base64"),
                tronque: x["_tronque"].as_bool().unwrap_or(false),
                taille: c["size"].as_u64().unwrap_or(0),
                echec: x["_echec"].as_str().map(String::from),
                connexion: x["_connexion"].as_bool().unwrap_or(false),
                corps_omis: x["_corpsOmis"].as_str().map(String::from),
                caviardes: x["_caviardes"].as_u64().map(|n| n as u32).unwrap_or(0),
                distante: x["_distante"].as_str().map(String::from),
            }
        })
        .collect()
}

/// Les captures écrites, de la plus récente à la plus ancienne. L'identifiant est celui du dossier : un `meta.json`
/// qui en dit un autre est ignoré (jamais un chemin lu dans un fichier).
pub fn metas(racine: &Path) -> Vec<Meta> {
    let mut v: Vec<Meta> = std::fs::read_dir(racine)
        .map(|it| {
            it.flatten()
                .filter_map(|d| {
                    let nom = d.file_name().to_string_lossy().to_string();
                    let m: Meta = serde_json::from_slice(&std::fs::read(d.path().join("meta.json")).ok()?).ok()?;
                    (m.id == nom).then_some(m)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| b.debut.partial_cmp(&a.debut).unwrap_or(std::cmp::Ordering::Equal));
    v
}

/// La capture nommée par un identifiant, son début, ou son nom (la plus récente de ce nom).
pub fn resoudre<'a>(liste: &'a [Meta], motif: &str) -> Result<&'a Meta, String> {
    if let Some(m) = liste.iter().find(|m| m.id == motif) {
        return Ok(m);
    }
    if let Some(m) = liste.iter().find(|m| !m.nom.is_empty() && m.nom == motif) {
        return Ok(m);
    }
    let debut: Vec<&Meta> = liste.iter().filter(|m| m.id.starts_with(motif)).collect();
    match debut.len() {
        1 => Ok(debut[0]),
        0 => Err(format!("aucune capture « {motif} »")),
        n => Err(format!("{n} captures commencent par « {motif} » : précise l'identifiant")),
    }
}

/// Relit une capture écrite : la méta, ses échanges, le chemin du HAR.
pub fn lire(racine: &Path, motif: Option<&str>) -> Result<(Meta, Vec<Echange>, PathBuf), String> {
    let liste = metas(racine);
    let m = match motif {
        None => liste.first().ok_or_else(|| "aucune capture".to_string())?,
        Some(x) => resoudre(&liste, x)?,
    };
    lire_har(racine, m)
}

/// Le HAR d'une capture listée par [`metas`] (son identifiant est le nom de son dossier).
fn lire_har(racine: &Path, m: &Meta) -> Result<(Meta, Vec<Echange>, PathBuf), String> {
    let chemin = racine.join(&m.id).join("capture.har");
    let har: Value = std::fs::read(&chemin)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| format!("capture {} illisible ({})", m.id, chemin.display()))?;
    Ok((m.clone(), depuis_har(&har), chemin))
}

/// Un motif de capture utile (`dernier` et vide = la plus récente).
pub fn motif_utile(motif: Option<&str>) -> Option<&str> {
    motif.map(str::trim).filter(|m| !m.is_empty() && *m != "dernier" && *m != "derniere")
}

/// Le motif désigne-t-il cette capture (identifiant, son début, son nom) ?
pub fn designe(m: &Meta, motif: Option<&str>) -> bool {
    motif.is_none_or(|x| m.id == x || m.nom == x || m.id.starts_with(x))
}

// ---------------------------------------------------------------------------------------------------------------
// Adresses, paramètres, secrets.

/// (origine, chemin, requête sans « ? ») ; le fragment est laissé de côté.
pub fn decouper(u: &str) -> (String, String, String) {
    let sans = u.split('#').next().unwrap_or(u);
    let (avant, requete) = sans.split_once('?').unwrap_or((sans, ""));
    let d = avant.find("://").map(|i| i + 3).unwrap_or(0);
    match avant[d..].find('/') {
        Some(i) => (avant[..d + i].to_string(), avant[d + i..].to_string(), requete.to_string()),
        None => (avant.to_string(), "/".to_string(), requete.to_string()),
    }
}

pub fn origine(u: &str) -> String {
    decouper(u).0.to_lowercase()
}

fn decoder(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' if plus => o.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(x) => {
                        o.push(x);
                        i += 2;
                    }
                    Err(_) => o.push(b'%'),
                }
            }
            x => o.push(x),
        }
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

fn encoder(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Les paires d'une requête ou d'un formulaire, décodées.
fn paires(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (decoder(k, true), decoder(v, true)),
            None => (decoder(p, true), String::new()),
        })
        .collect()
}

/// Remplace la valeur de `nom` dans une requête ou un formulaire (le reste garde son encodage d'origine).
fn remplacer_paire(q: &str, nom: &str, valeur: &str) -> Option<String> {
    let mut trouve = false;
    let v: Vec<String> = q
        .split('&')
        .map(|p| {
            let k = p.split_once('=').map(|(k, _)| k).unwrap_or(p);
            if !p.is_empty() && decoder(k, true) == nom {
                trouve = true;
                format!("{k}={}", encoder(valeur))
            } else {
                p.to_string()
            }
        })
        .collect();
    trouve.then(|| v.join("&"))
}

/// Un segment de chemin qui ressemble à un identifiant (nombre, UUID, empreinte, jeton long).
fn variable(seg: &str) -> bool {
    let s = decoder(seg, false);
    !s.is_empty()
        && (s.chars().all(|c| c.is_ascii_digit())
            || (s.len() >= 16 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
            || (s.len() >= 20
                && s.chars().any(|c| c.is_ascii_digit())
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')))
}

/// Les mots en majuscules qu'un site écrit dans ses chemins (sigles, mots d'interface) : jamais une donnée.
const MOTS_DU_SITE: &[&str] = &[
    "API", "REST", "RPC", "PDF", "CSV", "XML", "JSON", "HTML", "RSA", "SSO", "OAUTH", "RSS", "URL", "HTTP", "HTTPS",
    "WWW", "CGI", "CMS", "CDN", "FAQ", "GET", "SET", "POST", "PUT", "INFO", "LIST", "DATA", "USER", "CART", "ITEM",
    "ORDER", "ALL", "NEW", "TVA", "SAV",
];

/// Un segment de chemin qui a l'allure d'une DONNÉE plutôt que d'un mot du site (relecture finale du 04/12 : l'adresse
/// modèle se montre sans `--valeurs`, à un agent en ligne comme dans LISEZMOI.md) : une adresse électronique (`@`), ou
/// un mot tout en majuscules d'au moins trois lettres — un nom de famille (`/clients/DUPONT-Jean/`,
/// `releve_FOURNIER_2026-11.pdf`). Pas un sigle du site ([`MOTS_DU_SITE`] : `/API/v1/`, `/rest/OAUTH2/`), ni un mot
/// d'action entier (`/DELETE/42` : la lecture sûre se juge aussi sur l'adresse modèle) — mais un seul mot en
/// majuscules qui n'est ni l'un ni l'autre fait du segment une donnée (reprise de C7 : `MOREAU-Update`,
/// `avis_SAVE_DUPONT.pdf` restaient lisibles pour leur mot d'action, `CANCELLIERI` pour son début). Limite connue,
/// telle qu'elle est : un nom écrit en minuscules ou avec sa seule initiale en majuscule (`durand.sophie`,
/// `Martin-Paul`) a l'allure d'un mot du site.
fn segment_donnee(seg: &str) -> bool {
    let s = decoder(seg, false);
    let mut majuscules =
        s.split(|c: char| !c.is_alphabetic()).filter(|m| m.chars().count() >= 3 && m.chars().all(char::is_uppercase)).peekable();
    s.contains('@') || (majuscules.peek().is_some() && !majuscules.all(|m| MOTS_DU_SITE.contains(&m) || plage::mot_d_action(m)))
}

/// Un segment de chemin qui devient un paramètre `{chemin.N}` de l'adresse modèle : un identifiant, ou une donnée.
fn segment_variable(seg: &str) -> bool {
    variable(seg) || segment_donnee(seg)
}

/// `/api/produits/123` → `/api/produits/{chemin.3}` (le nom du paramètre à donner à `--param`).
pub fn modele(chemin: &str) -> String {
    chemin
        .split('/')
        .enumerate()
        .map(|(i, s)| if segment_variable(s) { format!("{{chemin.{i}}}") } else { s.to_string() })
        .collect::<Vec<_>>()
        .join("/")
}

/// Un nom masqué à l'affichage : les mots de [`SECRETS`], et tout nom fort du caviardage (`codeAcces`,
/// `codeConfidentiel`…), pour une capture d'avant le lot L2 qui les garde en clair.
fn nom_secret(nom: &str) -> bool {
    // Sans accent (`clé`), et coupé aux majuscules comme aux signes (`cleApi`, `jetonSession` : reprise de C4 — seuls
    // les mots entiers étaient reconnus, un nom composé en camelCase s'affichait).
    let mut coupe = String::with_capacity(nom.len() + 4);
    let mut avant_minuscule = false;
    for c in nom.chars() {
        if avant_minuscule && c.is_uppercase() {
            coupe.push(' ');
        }
        avant_minuscule = c.is_lowercase();
        coupe.push(c);
    }
    let bas = plage::sans_accent(&coupe);
    let compact: String = bas.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    caviardage::nom_fort(nom).is_some()
        || SECRETS.contains(&compact.as_str())
        || compact.ends_with("token")
        || compact.ends_with("secret")
        || compact.ends_with("password")
        || compact.contains("csrf")
        || compact.contains("xsrf")
        || compact.contains("jeton")
        || compact.contains("apikey")
        || compact.contains("cleapi")
        || bas
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|p| !p.is_empty() && SECRETS.contains(&p))
}

/// Une valeur qui a l'air d'un secret, quel que soit son nom (JWT, jeton long, « Bearer … », numéro de carte).
fn valeur_secrete(v: &str) -> bool {
    let b = v.to_lowercase();
    caviardage::numero_de_carte(v)
        || (v.starts_with("eyJ") && v.matches('.').count() >= 2)
        || b.starts_with("bearer ")
        || b.starts_with("basic ")
        || (v.len() >= 32
            && v.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+/=".contains(c))
            && v.chars().any(|c| c.is_ascii_digit())
            && v.chars().any(|c| c.is_ascii_alphabetic()))
}

fn masque(v: &str) -> String {
    format!("‹masqué, {} car.›", v.chars().count())
}

fn montrer(nom: &str, v: &str) -> String {
    if nom_secret(nom) || valeur_secrete(v) {
        masque(v)
    } else if nom.eq_ignore_ascii_case("query") && v.contains('{') {
        // Une requête GraphQL portée par l'adresse ou par un formulaire : son texte, sans ses arguments secrets.
        court(&graphql_montrable(v), 200)
    } else {
        court(v, 80)
    }
}

/// Le texte d'une requête GraphQL tel qu'il se montre : sans la valeur de ses arguments au nom secret.
fn graphql_montrable(q: &str) -> String {
    let secret = |n: &str| nom_secret(n).then_some(caviardage::Sorte::Jeton);
    caviardage::caviarder_graphql(q, &secret).0
}

fn texte_de(v: &Value) -> String {
    v.as_str().map(String::from).unwrap_or_else(|| v.to_string())
}

/// Une valeur JSON montrable : secrets masqués (par nom ou par allure), listes réduites à leurs 3 premiers ; le texte
/// d'une requête GraphQL (`query`) reste lisible, sans la valeur de ses arguments au nom secret.
fn masquer_json(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let x = if nom_secret(k) && !x.is_object() && !x.is_array() {
                        json!(masque(&texte_de(x)))
                    } else if let (true, Some(q)) = (k == "query", x.as_str()) {
                        json!(graphql_montrable(q))
                    } else {
                        masquer_json(x)
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        Value::Array(a) => {
            let mut r: Vec<Value> = a.iter().take(3).map(masquer_json).collect();
            if a.len() > 3 {
                r.push(json!(format!("… {} de plus", a.len() - 3)));
            }
            Value::Array(r)
        }
        Value::String(s) if valeur_secrete(s) => json!(masque(s)),
        // Un numéro de carte écrit en nombre ; un JSON rangé dans une chaîne, masqué comme un autre.
        Value::Number(n) if valeur_secrete(&n.to_string()) => json!(masque(&n.to_string())),
        Value::String(s) => match caviardage::json_dans_une_chaine(s) {
            Some(dedans) => json!(masquer_json(&dedans).to_string()),
            None => v.clone(),
        },
        autre => autre.clone(),
    }
}

/// La forme d'une valeur JSON, sans aucune valeur : `{resultats: [{id: nombre, nom: texte}] ×24, total: nombre}`. Les
/// clés qui ont l'allure d'une donnée (un objet indexé par un IBAN, un code, une adresse électronique :
/// [`dossier::cle_montrable`]) deviennent une seule `‹clé›` — partout où une forme se montre (`voir`, `arreter`, la
/// raison d'un verdict, le MCP ; relecture finale du 04/12 : seul le dossier lisible le faisait).
pub fn forme(v: &Value, prof: usize) -> String {
    forme_selon(v, prof, true)
}

/// [`forme`] ; `longueurs` : la longueur des listes (`×24`), que le dossier lisible ne dit pas.
fn forme_selon(v: &Value, prof: usize, longueurs: bool) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "booléen".into(),
        Value::Number(_) => "nombre".into(),
        Value::String(_) => "texte".into(),
        Value::Array(a) => match a.first() {
            None => "[]".into(),
            Some(x) if longueurs => format!("[{}] ×{}", forme_selon(x, prof + 1, longueurs), a.len()),
            Some(x) => format!("[{}]", forme_selon(x, prof + 1, longueurs)),
        },
        Value::Object(o) if o.is_empty() => "{}".into(),
        Value::Object(_) if prof >= 3 => "{…}".into(),
        Value::Object(o) => {
            let (mut p, mut cle_donnee, mut reste) = (vec![], false, 0);
            for (k, x) in o {
                let montrable = dossier::cle_montrable(k);
                if !montrable && std::mem::replace(&mut cle_donnee, true) {
                    continue;
                }
                if p.len() == 12 {
                    reste += 1;
                    continue;
                }
                p.push(format!("{}: {}", if montrable { k.as_str() } else { "‹clé›" }, forme_selon(x, prof + 1, longueurs)));
            }
            if reste > 0 {
                p.push(format!("… +{reste}"));
            }
            format!("{{{}}}", p.join(", "))
        }
    }
}

/// Les chemins des feuilles d'un JSON (`a.b.0.c`), pour dire ce que `--param` peut changer. Une clé à l'allure d'une
/// donnée (un objet indexé par une valeur) n'est pas listée : son chemin dirait la valeur.
fn feuilles(v: &Value, prefixe: &str, prof: usize, out: &mut Vec<String>) {
    if out.len() >= 40 {
        return;
    }
    let sous = |k: &str| if prefixe.is_empty() { k.to_string() } else { format!("{prefixe}.{k}") };
    match v {
        Value::Object(o) if prof < 4 => {
            for (k, x) in o.iter().filter(|(k, _)| dossier::cle_montrable(k)) {
                feuilles(x, &sous(k), prof + 1, out);
            }
        }
        Value::Array(a) if prof < 4 => {
            if let Some(x) = a.first() {
                feuilles(x, &sous("0"), prof + 1, out);
            }
        }
        _ if !prefixe.is_empty() => out.push(prefixe.to_string()),
        _ => {}
    }
}

fn est_formulaire(e: &Echange) -> bool {
    entete(&e.entetes, "content-type")
        .map(|c| c.to_lowercase().contains("x-www-form-urlencoded"))
        .unwrap_or(false)
}

fn corps_json(e: &Echange) -> Option<Value> {
    let c = e.corps.as_ref()?;
    serde_json::from_str::<Value>(c).ok().filter(|v| v.is_object() || v.is_array())
}

/// Ce que `--param` peut changer dans un échange.
pub fn parametres_de(e: &Echange) -> Vec<String> {
    let (_, chemin, q) = decouper(&e.url);
    let mut v: Vec<String> = vec![];
    for (k, _) in paires(&q) {
        if !v.contains(&k) {
            v.push(k);
        }
    }
    for (i, s) in chemin.split('/').enumerate() {
        if segment_variable(s) {
            v.push(format!("chemin.{i}"));
        }
    }
    if let Some(j) = corps_json(e) {
        feuilles(&j, "", 0, &mut v);
    } else if est_formulaire(e) {
        for (k, _) in paires(e.corps.as_deref().unwrap_or("")) {
            if !v.contains(&k) {
                v.push(k);
            }
        }
    }
    v
}

fn typer(ancien: &Value, s: &str) -> Value {
    match ancien {
        Value::Number(_) => s
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| s.replace(',', ".").parse::<f64>().map(|f| json!(f)))
            .unwrap_or_else(|_| json!(s)),
        Value::Bool(_) => match s {
            "true" | "vrai" | "oui" => json!(true),
            "false" | "faux" | "non" => json!(false),
            _ => json!(s),
        },
        Value::Null | Value::Object(_) | Value::Array(_) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
        Value::String(_) => json!(s),
    }
}

fn remplacer_json(v: &mut Value, chemin: &[&str], nouvelle: &str) -> bool {
    let Some((tete, reste)) = chemin.split_first() else {
        return false;
    };
    let cible = match v {
        Value::Object(o) => o.get_mut(*tete),
        Value::Array(a) => tete.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
        _ => None,
    };
    let Some(c) = cible else { return false };
    if reste.is_empty() {
        *c = typer(c, nouvelle);
        true
    } else {
        remplacer_json(c, reste, nouvelle)
    }
}

/// Le segment `n` du chemin CAPTURÉ est-il de ceux que `--param chemin.N` peut changer ([`parametres_de`]) ?
pub(crate) fn segment_modifiable(e: &Echange, n: usize) -> bool {
    n > 0 && decouper(&e.url).1.split('/').nth(n).is_some_and(segment_variable)
}

/// L'adresse et le corps d'un échange, paramètres remplacés. Un paramètre inconnu est une erreur d'usage.
pub fn appliquer(e: &Echange, params: &[(String, String)]) -> Result<(String, Option<String>), String> {
    let sans = e.url.split('#').next().unwrap_or(&e.url).to_string();
    let (mut avant, mut requete) = match sans.split_once('?') {
        Some((a, q)) => (a.to_string(), q.to_string()),
        None => (sans.clone(), String::new()),
    };
    let mut corps = e.corps.clone();
    let mut json_corps = corps_json(e);
    let mut json_change = false;
    for (k, v) in params {
        if let Some(q) = remplacer_paire(&requete, k, v) {
            requete = q;
            continue;
        }
        // Un segment du chemin : seulement un segment VARIABLE de l'adresse capturée (celui que `voir` annonce et que
        // l'adresse modèle écrit `{chemin.N}`), jamais un segment fixe — l'appel gardé viserait une autre adresse du
        // site ; ni `.`, ni `..`, ni vide : le navigateur changerait de chemin (relecture finale du 04/12, C18).
        if let Some(n) = k.strip_prefix("chemin.").and_then(|n| n.parse::<usize>().ok()).filter(|n| segment_modifiable(e, *n)) {
            if matches!(v.trim(), "" | "." | "..") {
                return Err(format!("« {k} » ne prend ni « . », ni « .. », ni une valeur vide (un segment du chemin) — rien n'est parti"));
            }
            let d = avant.find("://").map(|i| i + 3).unwrap_or(0);
            if let Some(i) = avant[d..].find('/') {
                let (base, chemin) = avant.split_at(d + i);
                let mut segs: Vec<String> = chemin.split('/').map(String::from).collect();
                if n < segs.len() {
                    segs[n] = encoder(v);
                    avant = format!("{base}{}", segs.join("/"));
                    continue;
                }
            }
        }
        if let Some(j) = json_corps.as_mut() {
            let chemin: Vec<&str> = k.split('.').collect();
            if remplacer_json(j, &chemin, v) {
                json_change = true;
                continue;
            }
        }
        if est_formulaire(e) {
            if let Some(f) = corps.as_deref().and_then(|c| remplacer_paire(c, k, v)) {
                corps = Some(f);
                continue;
            }
        }
        let connus = parametres_de(e);
        return Err(format!(
            "paramètre « {k} » inconnu pour la n° {} ; on peut changer : {}",
            e.numero,
            if connus.is_empty() { "rien (aucun paramètre)".to_string() } else { connus.join(", ") }
        ));
    }
    if json_change {
        corps = json_corps.map(|j| j.to_string());
    }
    let url = if requete.is_empty() { avant } else { format!("{avant}?{requete}") };
    Ok((url, corps))
}

// ---------------------------------------------------------------------------------------------------------------
// Lire une capture : la carte des points d'entrée.

pub struct Point {
    pub methode: String,
    pub origine: String,
    pub modele: String,
    pub numeros: Vec<usize>,
    pub statuts: BTreeSet<u16>,
    pub genres: BTreeSet<String>,
    pub params: Vec<String>,
    /// L'échange qui sert d'exemple (le dernier réussi qui a un corps, sinon le dernier).
    pub exemple: usize,
}

pub fn points(ech: &[Echange]) -> Vec<Point> {
    let mut v: Vec<Point> = vec![];
    for (i, e) in ech.iter().enumerate() {
        let (o, chemin, q) = decouper(&e.url);
        let m = modele(&chemin);
        let k = match v.iter().position(|p| p.methode == e.methode && p.origine == o && p.modele == m) {
            Some(k) => k,
            None => {
                v.push(Point {
                    methode: e.methode.clone(),
                    origine: o,
                    modele: m,
                    numeros: vec![],
                    statuts: BTreeSet::new(),
                    genres: BTreeSet::new(),
                    params: vec![],
                    exemple: i,
                });
                v.len() - 1
            }
        };
        let p = &mut v[k];
        p.numeros.push(e.numero);
        if let Some(s) = e.statut {
            p.statuts.insert(s);
        }
        p.genres.insert(e.genre.clone());
        for (nom, _) in paires(&q) {
            if !p.params.contains(&nom) {
                p.params.push(nom);
            }
        }
        let bon = |x: &Echange| x.statut.is_some_and(|s| (200..300).contains(&s)) && x.reponse.is_some();
        if bon(e) || !bon(&ech[p.exemple]) {
            p.exemple = i;
        }
    }
    // Les appels d'API d'abord, les pages ensuite (ordre d'apparition gardé dans chaque groupe).
    v.sort_by_key(|p| !p.genres.iter().any(|g| matches!(g.as_str(), "xhr" | "fetch" | "eventsource")));
    v
}

/// Les points d'entrée pour `--json`.
pub fn points_json(ech: &[Echange]) -> Vec<Value> {
    points(ech)
        .iter()
        .map(|p| {
            json!({"methode": p.methode, "origine": p.origine, "modele": p.modele, "numeros": p.numeros,
                "statuts": p.statuts, "genres": p.genres, "parametres": parametres_de(&ech[p.exemple]),
                "mime": ech[p.exemple].mime})
        })
        .collect()
}

/// Un échange pour `--json` (sans aucune valeur).
pub fn detail_json(m: &Meta, x: &Echange) -> Value {
    let (o, chemin, q) = decouper(&x.url);
    json!({
        "capture": m.id, "numero": x.numero, "methode": x.methode, "modele": modele(&chemin),
        "origine": o.to_lowercase(), "parametres": parametres_de(x), "statut": x.statut, "mime": x.mime,
        "genre": x.genre, "requete": paires(&q).into_iter().map(|(k, _)| k).collect::<Vec<_>>(),
    })
}

fn numeros_court(n: &[usize]) -> String {
    if n.len() <= 8 {
        n.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ")
    } else {
        format!(
            "{}, … ({} en tout)",
            n[..6].iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", "),
            n.len()
        )
    }
}

fn authentification(ech: &[Echange]) -> Vec<String> {
    let mut v = BTreeSet::new();
    for e in ech {
        for (k, val) in &e.entetes {
            let kl = k.to_lowercase();
            if kl == "authorization" {
                let mot = val.split_whitespace().next().unwrap_or("");
                let genre = if mot.len() <= 12 && !valeur_secrete(mot) && val.contains(' ') { mot } else { "jeton" };
                v.insert(format!("en-tête Authorization ({genre} …), rejoué tel quel"));
            } else if kl.contains("csrf") || kl.contains("xsrf") {
                v.insert(format!("jeton anti-CSRF (en-tête {k}), rejoué tel quel : il peut expirer"));
            } else if nom_secret(&kl) {
                v.insert(format!("en-tête secret {k}, rejoué tel quel"));
            }
        }
    }
    let mut r: Vec<String> = v.into_iter().collect();
    r.push("cookies de session : tenus par le navigateur (jamais lus ni enregistrés ici), rejoués avec lui".into());
    r
}

fn entetes_notables(h: &[(String, String)], valeurs: bool) -> String {
    h.iter()
        .filter(|(k, _)| {
            let kl = k.to_lowercase();
            !kl.starts_with("sec-") && !kl.starts_with(':') && !ORDINAIRES.contains(&kl.as_str())
        })
        .map(|(k, v)| {
            if nom_secret(k) || valeur_secrete(v) {
                format!("{k} {}", masque(v))
            } else if valeurs {
                format!("{k}: {}", court(v, 60))
            } else {
                k.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn titre_html(h: &str) -> Option<String> {
    let bas = h.to_lowercase();
    let i = bas.find("<title")?;
    let j = i + bas[i..].find('>')? + 1;
    let k = j + bas[j..].find("</title")?;
    Some(h.get(j..k)?.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn decrire_corps(e: &Echange, valeurs: bool) -> Option<String> {
    let c = e.corps.as_ref()?;
    if let Some(v) = corps_json(e) {
        return Some(if valeurs {
            format!("JSON {}", court(&masquer_json(&v).to_string(), 400))
        } else {
            format!("JSON {}", forme(&v, 0))
        });
    }
    if est_formulaire(e) {
        let p: Vec<String> = paires(c)
            .into_iter()
            .map(|(k, v)| if valeurs { format!("{k}={}", montrer(&k, &v)) } else { k })
            .collect();
        return Some(format!("formulaire {}", p.join("&")));
    }
    let ct = entete(&e.entetes, "content-type").unwrap_or_default();
    Some(format!("{} ({} octets)", if ct.is_empty() { "texte".to_string() } else { ct }, c.len()))
}

/// Le corps de réponse gardé en texte (vide : aucun, ou gardé en base64).
fn r_ou_vide(e: &Echange) -> &str {
    if e.base64 {
        ""
    } else {
        e.reponse.as_deref().unwrap_or("")
    }
}

fn decrire_reponse(e: &Echange, valeurs: bool, long: usize) -> String {
    let mime = if e.mime.is_empty() { "?" } else { e.mime.as_str() };
    let statut = match e.statut {
        Some(s) => format!("{s} {}", e.statut_texte).trim().to_string(),
        None => "sans réponse".into(),
    };
    // Un JSON, précédé ou non d'un préfixe anti-XSSI ; une page : sa taille et son titre ; tout autre texte (texte
    // brut, XML) n'est JAMAIS montré, même avec `--valeurs` : aucun masque ne sait le lire (relecture finale du 04/12).
    let json_lu = serde_json::from_str::<Value>(r_ou_vide(e)).ok().or_else(|| caviardage::json_de_reponse(r_ou_vide(e)).map(|(_, v)| v));
    let corps = match (&e.reponse, e.base64) {
        (Some(r), false) => match json_lu {
            Some(v) if valeurs => court(&masquer_json(&v).to_string(), long),
            Some(v) => forme(&v, 0),
            None if mime.contains("html") => {
                let t = if valeurs { titre_html(r).map(|t| format!(", titre « {} »", court(&t, 60))) } else { None };
                format!("page de {} octets{}", r.len(), t.unwrap_or_default())
            }
            None if valeurs => format!("{} octets (ni JSON ni page : jamais montré, aucun masque ne sait le lire)", r.len()),
            None => format!("{} octets", r.len()),
        },
        (Some(_), true) => format!("binaire, {} octets", e.taille),
        (None, _) if e.taille > 0 => format!("{} octets (corps non gardé)", e.taille),
        (None, _) => String::new(),
    };
    let tronque = if e.tronque { " (tronqué à 2 Mo)" } else { "" };
    if corps.is_empty() {
        format!("{statut} · {mime}")
    } else {
        format!("{statut} · {mime} — {corps}{tronque}")
    }
}

/// `2026-12-03T21:45:00` → `03/12 21:45`.
pub fn heure(local: &str) -> String {
    match (local.get(8..10), local.get(5..7), local.get(11..16)) {
        (Some(j), Some(m), Some(hm)) => format!("{j}/{m} {hm}"),
        _ if local.is_empty() => "?".into(),
        _ => local.to_string(),
    }
}

pub fn resume_texte(m: &Meta, ech: &[Echange], chemin: Option<&Path>, en_cours: bool, valeurs: bool) -> String {
    let mut l = vec![];
    let profil = if m.profil.is_empty() { String::new() } else { format!(" (profil {})", m.profil) };
    let fin = if en_cours { "EN COURS".to_string() } else { heure(&m.fin_local) };
    l.push(format!(
        "capture « {} » ({}) — navigateur {}{profil}, par {}, {} → {fin}",
        nom_ou_id(m),
        m.id,
        m.port,
        if m.par.is_empty() { "?" } else { m.par.as_str() },
        heure(&m.debut_local)
    ));
    let mut bilan = format!(
        "{} échange(s) gardé(s) ; {} écarté(s) (images, scripts, polices, mesure d'audience)",
        ech.len(),
        m.ecartees
    );
    if m.perdus > 0 {
        bilan.push_str(&format!(" ; ⚠ {} événement(s) DevTools perdu(s) : capture peut-être incomplète", m.perdus));
    }
    if m.pleine {
        bilan.push_str(" ; plafond de 3 000 échanges atteint");
    }
    if !m.arret.is_empty() && m.arret != "demandé" {
        bilan.push_str(&format!(" ; arrêtée d'elle-même : {}", m.arret));
    }
    l.push(bilan);
    for a in authentification(ech) {
        l.push(format!("authentification : {a}"));
    }
    if let Some(c) = chemin {
        l.push(format!("fichier : {} (HAR 1.2 ; Chrome DevTools l'ouvre)", c.display()));
    }
    let pts = points(ech);
    if !pts.is_empty() {
        l.push(String::new());
    }
    for (k, p) in pts.iter().enumerate() {
        let e = &ech[p.exemple];
        let statuts = if p.statuts.is_empty() {
            "sans réponse".to_string()
        } else {
            p.statuts.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("/")
        };
        let genres = p.genres.iter().cloned().collect::<Vec<_>>().join("/");
        l.push(format!(
            "{:>2}. {:<6} {}{}  ×{} · {statuts} · {genres} · n° {}",
            k + 1,
            p.methode,
            p.origine,
            p.modele,
            p.numeros.len(),
            numeros_court(&p.numeros)
        ));
        if !p.params.is_empty() {
            let (_, _, q) = decouper(&e.url);
            let t = if valeurs {
                paires(&q).iter().map(|(k, v)| format!("{k}={}", montrer(k, v))).collect::<Vec<_>>().join("&")
            } else {
                p.params.join(", ")
            };
            l.push(format!("      paramètres : {t}"));
        }
        if let Some(c) = decrire_corps(e, valeurs) {
            l.push(format!("      corps : {c}"));
        }
        if e.statut.is_some() || e.reponse.is_some() {
            l.push(format!("      réponse : {}", decrire_reponse(e, valeurs, 300)));
        }
        let ent = entetes_notables(&e.entetes, valeurs);
        if !ent.is_empty() {
            l.push(format!("      en-têtes : {ent}"));
        }
        if let Some(x) = &e.echec {
            l.push(format!("      échec : {x}"));
        }
    }
    l.join("\n")
}

/// L'adresse montrable : chemin modèle et valeurs masquées (`--valeurs` : valeurs non secrètes).
pub fn adresse_montrable(u: &str, valeurs: bool) -> String {
    let (o, chemin, q) = decouper(u);
    let chemin = if valeurs { chemin } else { modele(&chemin) };
    let q: Vec<String> = paires(&q)
        .into_iter()
        .map(|(k, v)| if valeurs { format!("{k}={}", montrer(&k, &v)) } else { format!("{k}=…") })
        .collect();
    if q.is_empty() {
        format!("{o}{chemin}")
    } else {
        format!("{o}{chemin}?{}", q.join("&"))
    }
}

pub fn detail_texte(m: &Meta, e: &Echange, valeurs: bool) -> String {
    let mut l = vec![format!(
        "n° {} — {} {}   ({}, depuis {})",
        e.numero,
        e.methode,
        adresse_montrable(&e.url, valeurs),
        e.genre,
        if valeurs { e.document.clone() } else { origine(&e.document) }
    )];
    // Lot L2 : une connexion, des valeurs retirées à la capture, un corps non gardé.
    if e.connexion || caviardage::est_connexion(e) {
        l.push("  CONNEXION : jamais rejouée (une seule tentative)".into());
    }
    if e.caviardes > 0 {
        l.push(format!(
            "  {} valeur(s) caviardée(s) à la capture (mot de passe, code ou jeton : jamais écrits)",
            e.caviardes
        ));
    }
    if let Some(o) = &e.corps_omis {
        l.push(format!("  corps non gardé à la capture : {o}"));
    }
    let ent: Vec<String> = e
        .entetes
        .iter()
        .filter(|(k, _)| !k.to_lowercase().starts_with("sec-"))
        .map(|(k, v)| {
            if nom_secret(k) || valeur_secrete(v) {
                format!("{k} {}", masque(v))
            } else if valeurs {
                format!("{k}: {}", court(v, 80))
            } else {
                k.clone()
            }
        })
        .collect();
    if !ent.is_empty() {
        l.push(format!("  en-têtes envoyés : {}", ent.join(" · ")));
    }
    if let Some(c) = decrire_corps(e, valeurs) {
        l.push(format!("  corps envoyé : {c}"));
    }
    let duree = e.duree_ms.map(|d| format!(" · {d:.0} ms")).unwrap_or_default();
    l.push(format!("  réponse : {}{duree}", decrire_reponse(e, valeurs, 2000)));
    if let Some(x) = &e.echec {
        l.push(format!("  échec : {x}"));
    }
    let p = parametres_de(e);
    l.push(format!(
        "  modifiable par --param : {}",
        if p.is_empty() { "rien".to_string() } else { p.join(", ") }
    ));
    if let Some(r) = caviardage::refus(e) {
        l.push(format!("  → ne se rejoue pas : {r}"));
        return l.join("\n");
    }
    let lecture = est_lecture(&e.methode);
    l.push(format!(
        "  → ecran api appeler {} {}{}{}",
        m.id,
        e.numero,
        p.first().map(|x| format!(" --param {x}=…")).unwrap_or_default(),
        if lecture { "" } else { " --ecrire   (n'est pas une lecture : rien d'irréversible sans Félix)" }
    ));
    l.join("\n")
}

pub fn suite_de(m: &Meta, ech: &[Echange]) -> String {
    match ech.iter().find(|e| matches!(e.genre.as_str(), "xhr" | "fetch")).or(ech.first()) {
        Some(e) => format!(
            "`ecran api voir {} {}` pour le détail d'un échange ; `ecran api appeler {} {}` le rejoue dans ton navigateur",
            m.id, e.numero, m.id, e.numero
        ),
        None => "rien de gardé : sers-toi du site pendant la capture (recherche, formulaire, liste…)".into(),
    }
}

/// Une ligne de `ecran api liste`.
pub fn ligne_liste(m: &Meta, en_cours: bool, echanges: usize) -> String {
    if en_cours {
        format!(
            "● {}  « {} » — EN COURS depuis {}, navigateur {}, {} échange(s), par {}",
            m.id,
            nom_ou_id(m),
            heure(&m.debut_local),
            m.port,
            echanges,
            m.par
        )
    } else {
        format!(
            "  {}  « {} » — {} → {}, navigateur {}, {} échange(s), {} point(s) d'entrée, par {}{}",
            m.id,
            nom_ou_id(m),
            heure(&m.debut_local),
            heure(&m.fin_local),
            m.port,
            m.echanges,
            m.points,
            m.par,
            // Lot L9 : une capture compactée ne garde que les échanges de ses appels gardés.
            if m.compactee.is_empty() { String::new() } else { format!(" · compactée ({})", heure(&m.compactee)) }
        )
    }
}

pub fn ligne_liste_json(m: &Meta, en_cours: bool, echanges: usize) -> Value {
    json!({"id": m.id, "nom": m.nom, "en_cours": en_cours, "port": m.port, "echanges": echanges, "points": m.points,
        "par": m.par, "debut": m.debut, "fin": m.fin, "compactee": (!m.compactee.is_empty()).then_some(&m.compactee)})
}

// ---------------------------------------------------------------------------------------------------------------
// Appeler : rejouer un échange DANS une page du site.

/// GET, HEAD, OPTIONS : une lecture.
pub fn est_lecture(methode: &str) -> bool {
    matches!(methode, "GET" | "HEAD" | "OPTIONS")
}

/// Hors lecture et sans `--ecrire` : le refus (résumé, suite). Rien ne part.
pub fn refus_methode(m: &Meta, e: &Echange, ecrire: bool) -> Option<(String, String)> {
    if est_lecture(&e.methode) || ecrire {
        return None;
    }
    Some((
        format!(
            "la n° {} est un {} : il peut modifier quelque chose sur le site (commande, envoi, suppression) — rien n'est parti",
            e.numero, e.methode
        ),
        format!(
            "relis-la (`ecran api voir {} {} --valeurs`) ; si c'est voulu — jamais rien d'irréversible sans Félix — ajoute --ecrire",
            m.id, e.numero
        ),
    ))
}

/// Un GET (ou un HEAD) qui AGIT ne part pas sans `--ecrire` (décision du 03/12/2026 : une écriture, GET qui agit
/// compris, ne part que validée par Félix au poste ; relecture finale du 04/12 : seule la méthode était jugée, et un
/// agent relançait `/panier/addToCart` ou `/deconnexion` d'une commande nue). Jugé comme en série, en surveillance et
/// par MCP ([`plage::lecture_sure`]) : sur l'échange capturé, et sur l'adresse qui partira (`url`, paramètres gardés
/// et donnés appliqués — `mode=supprimer` en fait une action). `qui` : « la n° N », « l'appel gardé « NOM » » ;
/// `garde` : l'appel gardé à proposer, s'il y en a un. `Some((résumé, suite))` : rien ne part ; jamais une valeur.
pub fn refus_action(e: &Echange, url: &str, ecrire: bool, qui: &str, garde: Option<&str>) -> Option<(String, String)> {
    if ecrire || !matches!(e.methode.as_str(), "GET" | "HEAD") {
        return None;
    }
    let part = Echange { url: url.to_string(), ..e.clone() };
    let pourquoi = plage::lecture_sure(e).and_then(|()| plage::lecture_sure(&part)).err()?;
    let felix = "Félix, à son terminal : la même ligne avec --ecrire";
    Some((
        format!("{qui} : {pourquoi} — il peut modifier quelque chose sur le site (déconnexion, panier, suppression) ; rien n'est parti"),
        match garde {
            Some(n) => format!("une écriture se propose : `ecran api proposer {n} [--param NOM=VALEUR]…`, que Félix approuve au poste ({felix})"),
            None => format!(
                "une écriture se propose : garde l'appel (`ecran api garder NOM ID N`), puis `ecran api proposer NOM`, que \
                 Félix approuve au poste ({felix})"
            ),
        },
    ))
}

/// Un appel prêt à partir : adresse et corps (paramètres appliqués), en-têtes rejouables, origine de la page d'où
/// il doit partir.
#[derive(Clone, Debug)]
pub struct Appel {
    pub url: String,
    pub methode: String,
    pub entetes: Value,
    pub corps: Option<String>,
    pub origine: String,
    /// `manual` ou `follow` (`verdict::mode_redirection`, lot L1).
    pub redirection: &'static str,
}

/// `--param NOM=VALEUR` (répétable) → les paires. Un paramètre sans « = » ou sans nom : `Err` (usage) — sans valeur
/// dans le message (il n'y a pas de « = », donc pas de valeur).
pub fn lire_parametres(parametres: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut params = vec![];
    for p in parametres {
        match p.split_once('=') {
            Some((k, val)) if !k.trim().is_empty() => params.push((k.trim().to_string(), val.to_string())),
            Some(_) => return Err("--param attend NOM=VALEUR : le nom manque".into()),
            None => return Err(format!("--param attend NOM=VALEUR, pas « {} »", court(p, 40))),
        }
    }
    Ok(params)
}

/// `--param NOM=VALEUR` → l'appel. Un paramètre mal formé ou inconnu : `Err` (usage). Lot L2 : un secret passé en
/// argument, une connexion, un échange qui portait un secret retiré à la capture ou un envoi multipart non gardé ne
/// partent jamais, même avec `--ecrire` (`Err`, code 1) ; un en-tête caviardé à la capture n'est pas envoyé.
pub fn preparer_appel(e: &Echange, parametres: &[String]) -> Result<Appel, String> {
    let params = lire_parametres(parametres)?;
    caviardage::refus_parametres(e, &params).map_err(|r| format!("{r} — rien n'est parti"))?;
    if let Some(r) = caviardage::refus(e) {
        return Err(format!("{r} — rien n'est parti"));
    }
    let (url, corps) = appliquer(e, &params)?;
    // Une connexion se juge aussi sur l'adresse qui PARTIRA (un segment variable réécrit en `connexion`, `login`…).
    if caviardage::est_connexion(&Echange { url: url.clone(), ..e.clone() }) {
        return Err(format!(
            "la n° {} partirait vers une adresse de connexion : une connexion ne se rejoue jamais (une seule tentative) — rien n'est parti",
            e.numero
        ));
    }
    let entetes: Vec<(String, String)> = e.entetes.iter().filter(|(_, v)| v != caviardage::MARQUE).cloned().collect();
    Ok(Appel {
        url,
        methode: e.methode.clone(),
        entetes: entetes_a_rejouer(&entetes),
        corps,
        origine: origine_d_appel(e),
        redirection: verdict::mode_redirection(e),
    })
}

/// L'origine de la page d'où un échange doit être rejoué : celle de la page d'où il partait (à défaut, la sienne).
fn origine_d_appel(e: &Echange) -> String {
    if e.document.is_empty() {
        origine(&e.url)
    } else {
        origine(&e.document)
    }
}

fn entetes_a_rejouer(h: &[(String, String)]) -> Value {
    let mut o = serde_json::Map::new();
    for (k, v) in h {
        let kl = k.to_lowercase();
        if kl.starts_with(':') || kl.starts_with("sec-") || kl.starts_with("proxy-") || INTERDITS.contains(&kl.as_str()) {
            continue;
        }
        o.insert(k.clone(), json!(v));
    }
    Value::Object(o)
}

/// Exécuté dans la page : le `fetch` du navigateur, avec ses cookies et son origine. Rien d'autre n'est lu. Une
/// lecture dont la capture n'était pas une redirection part avec `redirect: 'manual'` (`d.r`, lot L1) : une
/// redirection vers la page de connexion n'est pas suivie (`opaque`) ; `pwd` : la réponse est une page HTML avec un
/// champ de mot de passe (lu dans le texte, la page n'est jamais rendue).
const REJOUER: &str = r#"async (d) => {
  const t0 = performance.now();
  const o = {method: d.m, headers: d.h, credentials: 'include', cache: 'no-store', redirect: d.r};
  if (d.b !== null && d.m !== 'GET' && d.m !== 'HEAD') o.body = d.b;
  let r;
  try { r = await fetch(d.u, o); }
  catch (e) { return {ok: false, erreur: String((e && e.message) || e)}; }
  const ct = r.headers.get('content-type') || '';
  const buf = new Uint8Array(await r.arrayBuffer());
  const part = buf.subarray(0, d.max);
  const texte = ct === '' || /^text\/|json|\+xml\b|^application\/(xml|javascript|x-javascript|x-www-form-urlencoded|graphql|csv)\b/i.test(ct); /* lot L3 : ancrée, « openxmlformats » (xlsx, docx, pptx) et « opendocument.text » (odt) sont binaires */
  let corps, b64 = false;
  if (texte) { corps = new TextDecoder().decode(part); }
  else {
    let s = '';
    for (let i = 0; i < part.length; i += 32768) s += String.fromCharCode.apply(null, part.subarray(i, i + 32768));
    corps = btoa(s); b64 = true;
  }
  const entetes = {};
  r.headers.forEach((v, k) => { entetes[k] = v; });
  const pwd = texte && /<input[^>]*type\s*=\s*["']?password/i.test(corps);
  return {ok: true, statut: r.status, texte: r.statusText, url: r.url, type: ct, taille: buf.length,
    tronque: buf.length > d.max, b64, corps, entetes, ms: Math.round(performance.now() - t0), redirige: r.redirected,
    opaque: r.type === 'opaqueredirect', pwd};
}"#;

/// L'expression de `Runtime.evaluate` (avec `awaitPromise` et `returnByValue`) qui rejoue l'appel.
pub fn expression_appel(a: &Appel) -> String {
    let entree = json!({"u": a.url, "m": a.methode, "h": a.entetes, "b": a.corps, "max": MAX_SORTIE, "r": a.redirection});
    format!("({REJOUER})({entree})")
}

/// Ce que la page a rendu.
#[derive(Clone, Debug, Default)]
pub struct Resultat {
    pub statut: u64,
    pub texte: String,
    pub type_: String,
    pub taille: u64,
    pub corps: String,
    pub base64: bool,
    pub tronque: bool,
    pub ms: u64,
    pub url: Value,
    pub redirige: Value,
    pub entetes: Value,
    /// Une lecture redirigée, non suivie (`redirect: 'manual'`) : la réponse attendue n'est pas venue.
    pub opaque: bool,
    /// Une page HTML avec un champ de mot de passe.
    pub pwd: bool,
}

/// La valeur rendue par l'expression : `Ok` si le site a répondu (quel que soit le statut), `Err(raison)` si le
/// `fetch` a échoué dans la page (réseau, CORS…).
pub fn lire_resultat(o: &Value) -> Result<Resultat, String> {
    if o["ok"].as_bool() != Some(true) {
        return Err(court(o["erreur"].as_str().unwrap_or("?"), 200));
    }
    Ok(Resultat {
        statut: o["statut"].as_u64().unwrap_or(0),
        texte: o["texte"].as_str().unwrap_or("").to_string(),
        type_: o["type"].as_str().unwrap_or("").to_string(),
        taille: o["taille"].as_u64().unwrap_or(0),
        corps: o["corps"].as_str().unwrap_or("").to_string(),
        base64: o["b64"].as_bool().unwrap_or(false),
        tronque: o["tronque"].as_bool().unwrap_or(false),
        ms: o["ms"].as_u64().unwrap_or(0),
        url: o["url"].clone(),
        redirige: o["redirige"].clone(),
        entetes: o["entetes"].clone(),
        opaque: o["opaque"].as_bool().unwrap_or(false),
        pwd: o["pwd"].as_bool().unwrap_or(false),
    })
}

impl Resultat {
    /// « 200 OK ».
    pub fn statut_texte(&self) -> String {
        format!("{} {}", self.statut, self.texte).trim().to_string()
    }

    /// La preuve : « réponse 200 OK, application/json, 3412 octets, 182 ms ».
    pub fn detail(&self) -> String {
        if self.opaque {
            return format!("réponse : une redirection, non suivie (une lecture ne va jamais à la page de connexion), {} ms", self.ms);
        }
        format!(
            "réponse {}, {}, {} octets{}, {} ms",
            self.statut_texte(),
            if self.type_.is_empty() { "type inconnu" } else { self.type_.as_str() },
            self.taille,
            if self.tronque { " (tronquée à 5 Mo)" } else { "" },
            self.ms
        )
    }

    /// Ce qui s'affiche en texte : la réponse, sans les jetons qu'une capture retire ([`caviardage::reponse_montrable`] ;
    /// relecture finale du 04/12, C16 : un rejeu imprimait les jetons que la capture venait de caviarder), coupée à
    /// 20 000 octets. `--brut` et `--vers` rendent la réponse entière, telle quelle.
    pub fn lu(&self) -> String {
        if self.base64 {
            return format!("(réponse binaire de {} octets : `--brut` l'écrit telle quelle sur la sortie)", self.taille);
        }
        let montre = caviardage::reponse_montrable(&self.corps);
        if montre.len() > LU_MAX {
            format!(
                "{}\n… ({} octets en tout : `--brut` pour tout, `--json` pour l'enveloppe complète)",
                tronquer(&montre, LU_MAX),
                self.corps.len()
            )
        } else {
            montre
        }
    }

    /// Les données de `--json` : la réponse, et le verdict (`verdict`, `verdict_raison`, `reessayer_s`, `manquants` ;
    /// lot L1). La suite vient du verdict (`verdict::juger`), jamais du statut seul. Les en-têtes de la réponse au nom
    /// de jeton portent la marque, comme dans une capture ; le corps reste entier (c'est une donnée).
    pub fn donnees(&self, m: &Meta, e: &Echange, onglet: Value, v: &verdict::Verdict) -> Value {
        let mut d = json!({
            "capture": m.id, "numero": e.numero, "methode": e.methode, "statut": self.statut, "type": self.type_,
            "taille": self.taille, "tronque": self.tronque, "base64": self.base64, "ms": self.ms, "url": self.url,
            "redirige": self.redirige, "entetes": caviardage::entetes_montrables(&self.entetes), "corps": self.corps, "onglet": onglet,
            "opaque": self.opaque,
        });
        if let (Some(o), Value::Object(x)) = (d.as_object_mut(), v.donnees()) {
            o.extend(x);
        }
        d
    }
}

/// « GET https://site/api/produits?q=… » (sans valeurs : c'est la première ligne de la réponse et du journal).
pub fn quoi(e: &Echange) -> String {
    format!("{} {}", e.methode, adresse_montrable(&e.url, false))
}

// ---------------------------------------------------------------------------------------------------------------
// Garder un appel sous un nom, le relancer quand on veut (03/12/2026).
//
// `ecran api garder NOM [ID] N [--param K=V]…` pose `appels/NOM.json` à côté des captures : le nom, la capture et le
// numéro de l'échange, l'adresse MODÈLE (sans valeur), l'origine de la page, et les paramètres par défaut. Le fichier
// ne recopie RIEN de l'échange (ni en-têtes, ni jetons, ni corps) : `relancer` relit l'échange dans sa capture, qui
// doit donc être encore là (sinon : refus, rien ne part). Les valeurs des paramètres gardés sont des données : elles
// ne s'affichent jamais et ne vont jamais au journal (leurs noms seulement). Hors GET/HEAD, `--ecrire` est exigé à
// CHAQUE relance : il n'est jamais gardé.

/// Le sous-dossier des appels gardés, dans le dossier des captures (un identifiant de capture commence toujours par
/// un chiffre : jamais confondu avec lui).
pub const APPELS: &str = "appels";

/// Noms qu'un fichier ne peut pas porter sous Windows (`con.json` désigne la console).
const RESERVES: &[&str] = &["con", "prn", "aux", "nul"];

/// Un appel gardé.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Garde {
    pub nom: String,
    /// L'identifiant EXACT de la capture d'où vient l'échange.
    pub capture: String,
    pub numero: usize,
    pub methode: String,
    /// L'adresse modèle, sans aucune valeur (`https://site/api/produits?q=…&page=…`).
    pub modele: String,
    /// L'origine de la page d'où l'appel doit partir (ses cookies, sa politique).
    pub origine: String,
    /// Les paramètres par défaut (nom, valeur) — des données : jamais affichées, jamais au journal.
    #[serde(default)]
    pub parametres: Vec<(String, String)>,
    #[serde(default)]
    pub par: String,
    /// L'heure locale de l'enregistrement (`AAAA-MM-JJTHH:MM:SS`).
    #[serde(default)]
    pub garde_le: String,
    /// Les chemins à extraire à chaque relance (`garder … --champ`, lot L3) : `relancer NOM` sans `--champ` les
    /// applique ; absent du fichier quand il n'y en a pas.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub champs: Vec<String>,
    /// Le profil du navigateur de la capture (`pilote`, `jetable`, un nom) : la session du site vit dans ce profil, une
    /// relance ne part que d'un navigateur de CE profil ([`profil_attendu`]). Vide : un appel gardé d'avant le
    /// 04/12/2026 (la capture le dit, si elle est encore là).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profil: String,
}

/// Le profil d'où un rejeu doit partir : celui de l'appel gardé, sinon celui de la capture ; `None` : inconnu (une
/// capture d'avant les profils), rien n'est exigé. Deux navigateurs d'agent connectés au même site (le profil
/// « pilote » et un profil jetable, ou celui d'un autre compte) : sans lui, la relance partirait du mauvais compte
/// avec un verdict conforme.
pub fn profil_attendu<'a>(garde: Option<&'a Garde>, m: &'a Meta) -> Option<&'a str> {
    garde.map(|g| g.profil.as_str()).filter(|p| !p.is_empty()).or(Some(m.profil.as_str()).filter(|p| !p.is_empty()))
}

/// Les mots du refus quand un navigateur d'agent est ouvert, mais aucun du profil attendu. Le tour des surveillances
/// les reconnaît (`surveillance::classer`) : seule CETTE surveillance attend, les autres partent.
pub const PROFIL_FERME: &str = "aucun navigateur d'agent de ce profil n'est ouvert";

/// Le refus d'un rejeu sans navigateur du profil attendu (`qui` : « appel gardé « NOM » », « n° N » ; `choisi` : le
/// navigateur nommé par `--navigateur`, s'il n'est pas de ce profil) : (résumé, suite). Rien n'est parti.
pub fn refus_profil(qui: &str, attendu: &str, origine: &str, choisi: Option<&str>) -> (String, String) {
    let resume = match choisi {
        Some(n) => format!(
            "{qui} vient du profil « {attendu} » : le {n} n'est pas de ce profil (une autre session du site, un autre compte) — rien n'est parti"
        ),
        None => format!(
            "{qui} vient du profil « {attendu} » : {PROFIL_FERME} (un autre profil serait une autre session du site, un autre compte) — rien n'est parti"
        ),
    };
    (resume, format!("`ecran navigateur ouvrir {origine}/ --profil {attendu}`, puis relance (ou `--navigateur {attendu}`)"))
}

impl Garde {
    /// Les NOMS des paramètres gardés (jamais leurs valeurs).
    pub fn noms(&self) -> Vec<String> {
        self.parametres.iter().map(|(k, _)| k.clone()).collect()
    }

    /// L'adresse où ouvrir un onglet quand aucun n'est ouvert sur le site : la RACINE de l'origine. Jamais la page
    /// d'où partait l'échange : son adresse peut porter des valeurs (`/clients?nom=…`) et la recharger peut refaire
    /// une action ; le `fetch` n'a besoin que d'une page de la même origine (cookies, politique du site).
    pub fn adresse_d_ouverture(&self) -> String {
        format!("{}/", self.origine)
    }
}

/// Un nom de capture ou d'appel gardé : lettres, chiffres, - et _ ; 40 au plus ; au moins une lettre.
pub fn nom_valide(n: &str) -> bool {
    !n.is_empty()
        && n.chars().count() <= 40
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && n.chars().any(|c| c.is_ascii_alphabetic())
}

/// Le message d'un nom refusé (le même partout).
pub const NOM_ILLISIBLE: &str = "lettres, chiffres, - et _ (40 au plus, au moins une lettre)";

/// Le fichier d'un appel gardé. Le nom est sans casse (`Stock` et `stock` sont le même appel : sous Windows, ce
/// serait le même fichier).
fn chemin_garde(racine: &Path, nom: &str) -> Result<PathBuf, String> {
    if !nom_valide(nom) {
        return Err(format!("nom d'appel « {} » : {NOM_ILLISIBLE}", court(nom, 40)));
    }
    let cle = nom.to_ascii_lowercase();
    let peripherique = (cle.starts_with("com") || cle.starts_with("lpt"))
        && cle.len() == 4
        && cle.ends_with(|c: char| c.is_ascii_digit());
    if RESERVES.contains(&cle.as_str()) || peripherique {
        return Err(format!("nom d'appel « {nom} » : réservé par Windows, choisis-en un autre"));
    }
    Ok(racine.join(APPELS).join(format!("{cle}.json")))
}

/// L'appel à garder : nom valide, échange d'une capture ÉCRITE, paramètres connus de l'échange (sinon `Err`, rien
/// n'est écrit). `local` : l'heure locale de la plateforme.
pub fn nouvelle_garde(
    nom: &str,
    m: &Meta,
    e: &Echange,
    parametres: &[String],
    par: &str,
    local: &str,
) -> Result<Garde, String> {
    chemin_garde(Path::new(""), nom)?;
    // `preparer_appel` refuse un paramètre mal formé ou inconnu, avec la liste de ce qu'on peut changer.
    let appel = preparer_appel(e, parametres)?;
    let mut params: Vec<(String, String)> = vec![];
    for (k, v) in lire_parametres(parametres)? {
        // Le même nom deux fois : la dernière valeur l'emporte (comme à l'appel).
        params.retain(|(x, _)| *x != k);
        params.push((k, v));
    }
    Ok(Garde {
        nom: nom.to_string(),
        capture: m.id.clone(),
        numero: e.numero,
        methode: e.methode.clone(),
        modele: adresse_montrable(&e.url, false),
        origine: appel.origine,
        parametres: params,
        par: par.to_string(),
        garde_le: local.to_string(),
        champs: vec![],
        profil: m.profil.clone(),
    })
}

/// Un appel qui ne s'écrit pas : refus d'usage (nom illisible ou déjà gardé : code 1), ou le disque (code 2).
#[derive(Clone, Debug, PartialEq)]
pub struct RefusGarde {
    pub usage: bool,
    pub raison: String,
}

/// Écrit l'appel gardé (`appels/NOM.json`, privé, écrit d'un coup). Un nom déjà gardé n'est écrasé qu'avec
/// `remplacer`. Rend le chemin, et s'il remplaçait un appel.
pub fn ecrire_garde(racine: &Path, g: &Garde, remplacer: bool) -> Result<(PathBuf, bool), RefusGarde> {
    let usage = |raison: String| RefusGarde { usage: true, raison };
    let disque = |raison: String| RefusGarde { usage: false, raison };
    let chemin = chemin_garde(racine, &g.nom).map_err(usage)?;
    let existait = chemin.exists();
    if existait && !remplacer {
        let ancien = lire_garde(racine, &g.nom).map(|a| format!(" ({} {})", a.methode, a.modele)).unwrap_or_default();
        return Err(usage(format!(
            "« {} » est déjà gardé{ancien} : rien n'est écrit — `--remplacer` pour l'écraser, ou un autre nom",
            g.nom
        )));
    }
    dossier_prive(racine).map_err(disque)?;
    dossier_prive(&racine.join(APPELS)).map_err(disque)?;
    let texte = serde_json::to_vec_pretty(g).map_err(|e| disque(e.to_string()))?;
    ecrire_prive(&chemin, &texte).map_err(disque)?;
    Ok((chemin, existait))
}

/// Relit un appel gardé.
pub fn lire_garde(racine: &Path, nom: &str) -> Result<Garde, String> {
    let chemin = chemin_garde(racine, nom)?;
    let octets = match std::fs::read(&chemin) {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("aucun appel gardé « {nom} »")),
        Err(e) => return Err(format!("appel gardé « {nom} » illisible ({e})")),
    };
    let g: Garde = serde_json::from_slice(&octets).map_err(|_| format!("appel gardé « {nom} » illisible ({})", chemin.display()))?;
    // Un fichier qui dit un autre nom que le sien est ignoré (jamais un nom lu dans un fichier).
    if !g.nom.eq_ignore_ascii_case(nom) {
        return Err(format!("appel gardé « {nom} » illisible (il se dit « {} »)", court(&g.nom, 40)));
    }
    Ok(g)
}

/// Efface un appel gardé ; rend ce qu'il était.
pub fn oublier(racine: &Path, nom: &str) -> Result<Garde, String> {
    let g = lire_garde(racine, nom)?;
    let chemin = chemin_garde(racine, nom)?;
    std::fs::remove_file(&chemin).map_err(|e| format!("{} : {e}", chemin.display()))?;
    Ok(g)
}

/// Les appels gardés, par nom.
pub fn gardes(racine: &Path) -> Vec<Garde> {
    let mut v: Vec<Garde> = std::fs::read_dir(racine.join(APPELS))
        .map(|it| {
            it.flatten()
                .filter_map(|d| {
                    let f = d.file_name().to_string_lossy().to_string();
                    let nom = f.strip_suffix(".json")?;
                    lire_garde(racine, nom).ok()
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|g| g.nom.to_lowercase());
    v
}

/// Les paramètres d'une relance, en `NOM=VALEUR` : ceux gardés, puis ceux donnés, qui priment (même nom : la valeur
/// donnée remplace la valeur gardée).
pub fn fusionner(gardes: &[(String, String)], donnes: &[String]) -> Result<Vec<String>, String> {
    let donnes = lire_parametres(donnes)?;
    let mut v: Vec<String> = gardes
        .iter()
        .filter(|(k, _)| !donnes.iter().any(|(x, _)| x == k))
        .map(|(k, val)| format!("{k}={val}"))
        .collect();
    v.extend(donnes.into_iter().map(|(k, val)| format!("{k}={val}")));
    Ok(v)
}

/// Pourquoi un appel gardé ne peut plus être relu dans sa capture.
#[derive(Clone, Debug, PartialEq)]
pub enum Perdu {
    /// La capture a été effacée.
    Efface,
    /// La capture est là, mais l'échange n'y est plus le même (ou elle est illisible).
    Change(String),
}

/// L'échange d'un appel gardé, relu dans sa capture (identifiant EXACT : jamais une capture voisine qui commence
/// pareil), et vérifié (même numéro, même méthode, même adresse modèle).
pub fn echange_garde(racine: &Path, g: &Garde) -> Result<(Meta, Echange), Perdu> {
    let liste = metas(racine);
    let m = liste.iter().find(|m| m.id == g.capture).ok_or(Perdu::Efface)?;
    let (m, ech, _) = lire_har(racine, m).map_err(Perdu::Change)?;
    let x = ech
        .into_iter()
        .find(|x| x.numero == g.numero)
        .ok_or_else(|| Perdu::Change(format!("la capture {} n'a plus d'échange n° {}", g.capture, g.numero)))?;
    if x.methode != g.methode || adresse_montrable(&x.url, false) != g.modele || origine_d_appel(&x) != g.origine {
        return Err(Perdu::Change(format!(
            "la n° {} de la capture {} n'est plus {} {}",
            g.numero, g.capture, g.methode, g.modele
        )));
    }
    Ok((m, x))
}

/// La capture d'un appel gardé est-elle encore là ?
pub fn capture_presente(captures: &[Meta], g: &Garde) -> bool {
    captures.iter().any(|m| m.id == g.capture)
}

/// Une ligne de `ecran api liste` pour un appel gardé (aucune valeur : les NOMS des paramètres gardés).
pub fn ligne_garde(g: &Garde, presente: bool) -> String {
    let noms = g.noms();
    format!(
        "  {} — {} {} · capture {} n° {}{} · paramètres gardés : {}",
        g.nom,
        g.methode,
        g.modele,
        g.capture,
        g.numero,
        if presente { "" } else { " (capture EFFACÉE : à refaire)" },
        if noms.is_empty() { "aucun".to_string() } else { noms.join(", ") }
    )
}

pub fn ligne_garde_json(g: &Garde, presente: bool) -> Value {
    json!({"nom": g.nom, "methode": g.methode, "modele": g.modele, "origine": g.origine, "capture": g.capture,
        "numero": g.numero, "capture_presente": presente, "parametres": g.noms(), "par": g.par, "garde_le": g.garde_le})
}

/// Le refus d'une relance hors lecture sans `--ecrire` (rien ne part) : résumé, suite.
pub fn refus_relance(g: &Garde, ecrire: bool) -> Option<(String, String)> {
    if est_lecture(&g.methode) || ecrire {
        return None;
    }
    Some((
        format!(
            "l'appel gardé « {} » est un {} : il peut modifier quelque chose sur le site (commande, envoi, suppression) — rien n'est parti",
            g.nom, g.methode
        ),
        format!(
            "si c'est voulu — jamais rien d'irréversible sans Félix — `ecran api relancer {} … --ecrire` (à CHAQUE relance : --ecrire ne se garde pas)",
            g.nom
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn echange(methode: &str, url: &str, corps: Option<&str>, ct: &str) -> Echange {
        Echange {
            numero: 1,
            genre: "fetch".into(),
            methode: methode.into(),
            url: url.into(),
            document: "https://www.exemple.fr/catalogue".into(),
            entetes: if ct.is_empty() { vec![] } else { vec![("Content-Type".into(), ct.into())] },
            corps: corps.map(String::from),
            ..Default::default()
        }
    }

    /// Relecture finale du 04/12 (C16) : ce qu'un rejeu AFFICHE (`lu`) n'a plus les jetons de la réponse ; les
    /// en-têtes de `--json` au nom de jeton portent la marque ; le corps de `--json` (et de `--brut`) reste entier.
    #[test]
    fn un_rejeu_n_affiche_pas_les_jetons_de_la_reponse() {
        let corps = r#"{"access_token": "AT-BANC", "utilisateur": "banc"}"#;
        let r = Resultat {
            statut: 200,
            corps: corps.into(),
            entetes: json!({"content-type": "application/json", "x-csrf-token": "ENTETE-BANC"}),
            ..Default::default()
        };
        let lu = r.lu();
        assert!(!lu.contains("AT-BANC") && lu.contains(caviardage::MARQUE) && lu.contains("banc"), "{lu}");
        let e = echange("GET", "https://www.exemple.fr/api/session", None, "");
        let h = politesse::Horloge { epoch: 1_800_000_000.0, local: "2027-01-15T09:00:00".into() };
        let d = r.donnees(&Meta::default(), &e, json!(1), &verdict::juger(&e, &r, &h));
        assert_eq!(d["entetes"], json!({"content-type": "application/json", "x-csrf-token": caviardage::MARQUE}));
        assert_eq!(d["corps"], json!(corps), "--json et --brut : la réponse entière");
        let long = Resultat { corps: format!("{{\"jeton\": \"J-1\", \"t\": \"{}\"}}", "x".repeat(LU_MAX)), ..Default::default() };
        assert!(!long.lu().contains("J-1") && long.lu().contains("octets en tout"));
    }

    /// Relecture finale du 04/12 (C18) : `--param chemin.N` ne change qu'un segment VARIABLE (celui que `voir`
    /// annonce), jamais un segment fixe — un appel gardé visait une autre adresse du même site (`/api/compte`, `/`
    /// par `..`, `/test/livrer` en surveillance, `/api/connexion` par un bon) ; ni `.`, ni `..`, ni vide ; et la
    /// connexion se juge aussi sur l'adresse qui partira.
    #[test]
    fn chemin_n_ne_change_qu_un_segment_variable() {
        let e = echange("GET", "https://www.exemple.fr/api/produits?q=a&page=1", None, "");
        for nom in ["chemin.2", "chemin.1"] {
            let err = appliquer(&e, &[(nom.into(), "compte".into())]).expect_err("segment fixe");
            assert!(err.contains(&format!("paramètre « {nom} » inconnu")) && err.contains("q, page"), "{err}");
            assert!(preparer_appel(&e, &[format!("{nom}=compte")]).is_err());
        }
        assert_eq!(plage::valeur_capturee(&e, "chemin.2"), None, "un segment fixe n'a pas de valeur à faire vivre");
        let e = echange("GET", "https://www.exemple.fr/api/produits/123", None, "");
        assert_eq!(appliquer(&e, &[("chemin.3".into(), "456".into())]).unwrap().0, "https://www.exemple.fr/api/produits/456");
        // Gardé puis donné : le même segment change deux fois (jugé sur l'adresse capturée).
        let deux = [("chemin.3".to_string(), "abc".to_string()), ("chemin.3".to_string(), "456".to_string())];
        assert_eq!(appliquer(&e, &deux).unwrap().0, "https://www.exemple.fr/api/produits/456");
        assert_eq!(plage::valeur_capturee(&e, "chemin.3").as_deref(), Some("123"));
        for v in ["..", ".", ""] {
            let err = appliquer(&e, &[("chemin.3".into(), v.into())]).expect_err("segment de navigation");
            assert!(err.contains("chemin.3") && err.contains("ni « .. »"), "{err}");
        }
        assert!(appliquer(&e, &[("chemin.2".into(), "x".into())]).is_err(), "le segment fixe d'à côté");
        // Une écriture dont l'adresse réécrite est celle d'une connexion ne part pas.
        let e = echange("POST", "https://www.exemple.fr/api/123", Some("{\"a\": 1}"), "application/json");
        let err = preparer_appel(&e, &["chemin.2=connexion".to_string()]).expect_err("connexion");
        assert!(err.contains("connexion") && err.contains("rien n'est parti"), "{err}");
        assert!(preparer_appel(&e, &["chemin.2=456".to_string()]).is_ok());
    }

    #[test]
    fn decoupe_une_adresse() {
        assert_eq!(
            decouper("https://www.exemple.fr:8443/api/x?q=1&p=2#frag"),
            ("https://www.exemple.fr:8443".into(), "/api/x".into(), "q=1&p=2".into())
        );
        assert_eq!(decouper("https://exemple.fr"), ("https://exemple.fr".into(), "/".into(), "".into()));
        assert_eq!(origine("HTTPS://Exemple.fr/a"), "https://exemple.fr");
        assert_eq!(hote("https://u:p@Api.Exemple.fr:8080/x"), "api.exemple.fr");
    }

    #[test]
    fn le_bruit_est_ecarte() {
        assert!(garder("Fetch", "https://www.exemple.fr/api/produits"));
        assert!(garder("Document", "http://127.0.0.1:8080/"));
        assert!(!garder("Image", "https://www.exemple.fr/logo.png"));
        assert!(!garder("Script", "https://www.exemple.fr/app.js"));
        assert!(!garder("XHR", "https://region1.google-analytics.com/g/collect?v=2"));
        assert!(!garder("Fetch", "https://www.googletagmanager.com/gtm.js"));
        assert!(!garder("Fetch", "data:application/json,{}"));
        // Un hôte qui finit pareil sans être un sous-domaine n'est pas du bruit.
        assert!(garder("Fetch", "https://monhotjar.com/api"));
    }

    #[test]
    fn modele_des_chemins() {
        assert_eq!(modele("/api/produits/3400930000000/stock"), "/api/produits/{chemin.3}/stock");
        assert_eq!(modele("/api/v2/commandes"), "/api/v2/commandes");
        assert_eq!(modele("/c/550e8400-e29b-41d4-a716-446655440000"), "/c/{chemin.2}");
        assert_eq!(modele("/"), "/");
    }

    #[test]
    fn secrets_masques_par_nom_et_par_allure() {
        for n in [
            "Authorization",
            "X-CSRF-Token",
            "x-xsrf-token",
            "access_token",
            "mot_de_passe",
            "password",
            "sessionId",
            "api-key",
            "code",
            "codeAcces",
            "codeConfidentiel",
        ] {
            assert!(nom_secret(n), "{n}");
        }
        for n in ["q", "page", "tri", "keyword", "passage", "nom", "Content-Type"] {
            assert!(!nom_secret(n), "{n}");
        }
        assert!(valeur_secrete("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc"));
        assert!(valeur_secrete("Bearer abc"));
        assert!(valeur_secrete("a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7"));
        assert!(!valeur_secrete("doliprane 1000"));
        assert_eq!(montrer("token", "abc"), "‹masqué, 3 car.›");
        assert_eq!(montrer("q", "doliprane"), "doliprane");
        let j = masquer_json(&json!({"nom": "X", "password": "p@ss", "liste": [1, 2, 3, 4, 5]}));
        assert_eq!(j["password"], "‹masqué, 4 car.›");
        assert_eq!(j["nom"], "X");
        assert_eq!(j["liste"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn forme_sans_valeurs() {
        let v = json!({"resultats": [{"cip": "3400", "prix": 2.18, "dispo": true}], "total": 1});
        assert_eq!(forme(&v, 0), "{resultats: [{cip: texte, dispo: booléen, prix: nombre}] ×1, total: nombre}");
    }

    /// Relecture finale du 04/12 (C7) : `voir` et `arreter` SANS `--valeurs` ne montrent aucune valeur. Un objet
    /// indexé par une valeur (un IBAN, un libellé, une adresse électronique) : ses clés deviennent une seule `‹clé›`,
    /// dans la carte, le détail, le corps envoyé. Un segment de chemin à l'allure d'une donnée (un nom en majuscules,
    /// une adresse électronique, un fichier au nom d'une personne) devient un paramètre `{chemin.N}` de l'adresse
    /// modèle ; un mot du site (camelCase, tirets, sigle d'une action) reste.
    /// Reprise de C7 : un sigle du site en majuscules n'est pas une donnée (`/API/v1/x` devenait `/{chemin.1}/v1/x`,
    /// un paramètre) ; un nom de famille à côté d'un mot d'action ou qui commence comme lui n'est plus laissé lisible.
    #[test]
    fn segments_en_majuscules_sigles_du_site_et_noms() {
        for fixe in ["/API/v1/x", "/PDF/doc", "/api/RSA/droits", "/rest/OAUTH2/x", "/api/GET_INFO/x", "/api/DELETE_USER/x"] {
            assert_eq!(modele(fixe), fixe, "un mot du site reste un segment fixe");
        }
        let e = echange("GET", "https://www.exemple.fr/API/v1/x", None, "");
        assert!(!segment_modifiable(&e, 1), "--param chemin.1 sur /API/ : inconnu");
        assert_eq!(modele("/DELETE/42"), "/DELETE/{chemin.2}", "un mot d'action seul reste lisible");
        for (chemin, attendu) in [
            ("/api/clients/MOREAU-Update/dossier", "/api/clients/{chemin.3}/dossier"),
            ("/docs/avis_SAVE_DUPONT.pdf", "/docs/{chemin.2}"),
            ("/clients/CANCELLIERI/x", "/clients/{chemin.2}/x"),
            ("/clients/SUPPRIN/x", "/clients/{chemin.2}/x"),
            ("/clients/DUPONT-Jean/x", "/clients/{chemin.2}/x"),
            ("/docs/releve_FOURNIER_2026-11.pdf", "/docs/{chemin.2}"),
        ] {
            assert_eq!(modele(chemin), attendu);
        }
    }

    #[test]
    fn sans_valeurs_ni_cles_ni_segments_de_donnees() {
        let iban = "FR7630001007941234567890185";
        let m = Meta { id: "20261204-130000-c7".into(), ..Default::default() };
        let mut e = echange("GET", "https://cfspart.impots.gouv.fr/api/clients/DUPONT-Jean/dossier", None, "");
        e.statut = Some(200);
        e.mime = "application/json".into();
        e.reponse = Some(format!(r#"{{"{iban}": {{"solde": 1234.56}}, "VAL-CLE-DUPONT Jean": 3}}"#));
        let mut p = echange(
            "POST",
            "https://cfspart.impots.gouv.fr/api/partages",
            Some(r#"{"partages": {"jean.dupont@exemple.fr": {"droit": "lecture"}}}"#),
            "application/json",
        );
        p.numero = 2;
        let carte = resume_texte(&m, &[e.clone(), p.clone()], None, false, false);
        let details = format!("{}\n{}", detail_texte(&m, &e, false), detail_texte(&m, &p, false));
        let json = format!("{} {}", json!(points_json(&[e.clone(), p.clone()])), detail_json(&m, &e));
        for dit in [&carte, &details, &json] {
            for valeur in [iban, "VAL-CLE", "DUPONT", "jean.dupont"] {
                assert!(!dit.contains(valeur), "{valeur} : {dit}");
            }
        }
        assert!(carte.contains("/api/clients/{chemin.3}/dossier") && carte.contains("{‹clé›: {solde: nombre}}"), "{carte}");
        assert!(details.contains("JSON {partages: {‹clé›: {droit: texte}}}"), "{details}");
        assert_eq!(forme(&json!({"a": {"3400935955838": 1, "3400934998331": 2}, "liste": [{"x": 1}, {"x": 2}]}), 0), "{a: {‹clé›: nombre}, liste: [{x: nombre}] ×2}");
        // Le segment devenu paramètre se change comme un identifiant.
        assert_eq!(parametres_de(&e), vec!["chemin.3"]);
        assert_eq!(appliquer(&e, &[("chemin.3".into(), "MARTIN-Luc".into())]).unwrap().0, "https://cfspart.impots.gouv.fr/api/clients/MARTIN-Luc/dossier");
        for (chemin, modele_attendu) in [
            ("/documents/releve_FOURNIER_2026-11.pdf", "/documents/{chemin.2}"),
            ("/telecharger/avis-NIF-0000000000000.pdf", "/telecharger/{chemin.2}"),
            ("/comptes/jean.dupont@exemple.fr/profil", "/comptes/{chemin.2}/profil"),
            ("/comptes/jean.dupont%40exemple.fr/profil", "/comptes/{chemin.2}/profil"),
            // Des mots du site : ils restent, et un mot d'action reste lisible (la lecture sûre se juge aussi sur lui).
            ("/api/panier/addToCart", "/api/panier/addToCart"),
            ("/api/v2/getUserInfo/mes-documents", "/api/v2/getUserInfo/mes-documents"),
            ("/Espace/MonCompte/7.pdf", "/Espace/MonCompte/7.pdf"),
            ("/api/DELETE/x", "/api/DELETE/x"),
            ("/session/LOGOUT", "/session/LOGOUT"),
        ] {
            assert_eq!(modele(chemin), modele_attendu);
        }
    }

    #[test]
    fn parametres_de_la_requete_du_chemin_et_du_corps() {
        let e = echange("GET", "https://www.exemple.fr/api/produits/123?q=doli&page=2", None, "");
        assert_eq!(parametres_de(&e), vec!["q", "page", "chemin.3"]);
        let (u, c) = appliquer(&e, &[("q".into(), "ibuprofène 400".into()), ("chemin.3".into(), "456".into())]).unwrap();
        assert_eq!(u, "https://www.exemple.fr/api/produits/456?q=ibuprof%C3%A8ne%20400&page=2");
        assert_eq!(c, None);
        let err = appliquer(&e, &[("inconnu".into(), "1".into())]).unwrap_err();
        assert!(err.contains("q, page, chemin.3"), "{err}");

        let j = echange(
            "POST",
            "https://www.exemple.fr/api/panier",
            Some(r#"{"cip":"3400","quantite":1,"options":{"urgent":false}}"#),
            "application/json",
        );
        assert_eq!(parametres_de(&j), vec!["cip", "options.urgent", "quantite"]);
        let (_, c) = appliquer(&j, &[("quantite".into(), "3".into()), ("options.urgent".into(), "oui".into())]).unwrap();
        let c: Value = serde_json::from_str(&c.unwrap()).unwrap();
        assert_eq!(c["quantite"], 3);
        assert_eq!(c["options"]["urgent"], true);
        assert_eq!(c["cip"], "3400");

        let f = echange(
            "POST",
            "https://www.exemple.fr/recherche",
            Some("nom=DUPONT&ville=Lille&ok=1"),
            "application/x-www-form-urlencoded",
        );
        let (_, c) = appliquer(&f, &[("ville".into(), "Saint-Omer".into())]).unwrap();
        assert_eq!(c.unwrap(), "nom=DUPONT&ville=Saint-Omer&ok=1");
    }

    #[test]
    fn preparer_un_appel() {
        let e = echange("GET", "https://www.exemple.fr/api/produits?q=doli", None, "");
        let a = preparer_appel(&e, &["q=ibu".into()]).unwrap();
        assert_eq!(a.url, "https://www.exemple.fr/api/produits?q=ibu");
        assert_eq!(a.origine, "https://www.exemple.fr");
        assert!(preparer_appel(&e, &["sans-egal".into()]).unwrap_err().contains("NOM=VALEUR"));
        let x = expression_appel(&a);
        assert!(x.starts_with("(async (d) =>") && x.contains("\"u\":\"https://www.exemple.fr/api/produits?q=ibu\""));
        // Lot L1 : une lecture ne suit pas une redirection ; la page dit `opaque` et `pwd`.
        assert!(x.contains("\"r\":\"manual\"") && x.contains("redirect: d.r") && x.contains("opaqueredirect"), "{x}");
        let r = lire_resultat(&json!({"ok": true, "statut": 0, "opaque": true, "pwd": false})).unwrap();
        assert!(r.opaque && !r.pwd);
        assert!(!lire_resultat(&json!({"ok": true, "statut": 200})).unwrap().opaque, "un service plus ancien : faux");
        let m = Meta { id: "ID".into(), ..Default::default() };
        let p = echange("POST", "https://www.exemple.fr/api/panier", Some("{}"), "application/json");
        assert!(refus_methode(&m, &p, false).is_some());
        assert!(refus_methode(&m, &p, true).is_none());
        assert!(refus_methode(&m, &e, false).is_none());
    }

    /// Relecture finale du 04/12 (C8) : un GET qui AGIT est une écriture — il ne part pas sans `--ecrire` (que la
    /// commande refuse à un agent : une écriture se propose). Jugé sur l'échange capturé et sur l'adresse qui partira,
    /// paramètres appliqués ; une lecture sûre passe ; le refus ne cite jamais une valeur.
    #[test]
    fn un_get_qui_agit_ne_part_pas_sans_ecrire() {
        let ajout = echange("GET", "https://www.exemple.fr/api/panier/addToCart?cip=3400935955838&qte=1", None, "");
        let (resume, suite) = refus_action(&ajout, &ajout.url, false, "l'appel gardé « ajout »", Some("ajout")).expect("refusé");
        assert!(resume.starts_with("l'appel gardé « ajout » : ce GET a l'allure d'une action (« add » dans l'adresse)"), "{resume}");
        assert!(resume.ends_with("rien n'est parti") && !resume.contains("3400935955838"), "{resume}");
        assert!(suite.contains("`ecran api proposer ajout") && suite.contains("--ecrire"), "{suite}");
        assert_eq!(refus_action(&ajout, &ajout.url, true, "l'appel gardé « ajout »", Some("ajout")), None, "avec --ecrire (Félix, ou un bon exécuté)");
        let sortie = echange("GET", "https://www.exemple.fr/api/profil/deconnexion", None, "");
        let (resume, suite) = refus_action(&sortie, &sortie.url, false, "la n° 8", None).expect("refusé");
        assert!(resume.contains("« deconnexion »") && suite.contains("ecran api garder NOM ID N") && suite.contains("ecran api proposer NOM"), "{resume} → {suite}");
        // Une lecture sûre passe ; un paramètre DONNÉ en fait une action : jugée sur l'adresse qui partira.
        let lecture = echange("GET", "https://www.exemple.fr/api/versements?mois=2026-11", None, "");
        assert_eq!(refus_action(&lecture, &lecture.url, false, "x", None), None);
        let (url, _) = appliquer(&lecture, &[("mois".into(), "supprimer".into())]).unwrap();
        let (resume, _) = refus_action(&lecture, &url, false, "l'appel gardé « versements »", Some("versements")).expect("refusé");
        assert!(resume.contains("la valeur du paramètre « mois »") && !resume.contains("supprimer"), "{resume}");
        // Hors GET et HEAD, c'est `refus_methode` qui juge (un POST sans --ecrire) ; OPTIONS reste une lecture.
        let post = echange("POST", "https://www.exemple.fr/api/panier/ajouter", Some("{}"), "application/json");
        assert_eq!(refus_action(&post, &post.url, false, "x", None), None);
        assert!(refus_methode(&Meta::default(), &post, false).is_some());
    }

    #[test]
    fn points_d_entree_groupes_et_api_d_abord() {
        let mut a = echange("GET", "https://www.exemple.fr/", None, "");
        a.genre = "document".into();
        a.statut = Some(200);
        let mut b = echange("GET", "https://www.exemple.fr/api/produits/1?q=a", None, "");
        b.numero = 2;
        b.statut = Some(200);
        b.reponse = Some("{}".into());
        let mut c = echange("GET", "https://www.exemple.fr/api/produits/2?q=b&page=2", None, "");
        c.numero = 3;
        c.statut = Some(404);
        let p = points(&[a, b, c]);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].modele, "/api/produits/{chemin.3}");
        assert_eq!(p[0].numeros, vec![2, 3]);
        assert_eq!(p[0].params, vec!["q", "page"]);
        assert_eq!(p[0].exemple, 1, "le dernier RÉUSSI sert d'exemple");
        assert_eq!(p[1].modele, "/");
    }

    #[test]
    fn har_aller_retour() {
        let mut e = echange("POST", "https://www.exemple.fr/api/x?a=1", Some("{\"b\":2}"), "application/json");
        e.statut = Some(201);
        e.statut_texte = "Created".into();
        e.reponse = Some("{\"id\":7}".into());
        e.mime = "application/json".into();
        e.debut = 1_764_798_300.5;
        e.duree_ms = Some(12.0);
        let m = Meta { id: "20261203-214500-essai".into(), ..Default::default() };
        let h = vers_har(&m, std::slice::from_ref(&e));
        assert_eq!(h["log"]["version"], "1.2");
        assert_eq!(h["log"]["entries"][0]["startedDateTime"], "2025-12-03T21:45:00.500Z");
        assert_eq!(h["log"]["entries"][0]["request"]["queryString"][0]["name"], "a");
        let r = depuis_har(&h);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].url, e.url);
        assert_eq!(r[0].corps, e.corps);
        assert_eq!(r[0].statut, Some(201));
        assert_eq!(r[0].reponse, e.reponse);
        assert_eq!(r[0].document, e.document);
    }

    #[test]
    fn iso_utc_connu() {
        assert_eq!(iso_utc(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(951_782_400.0), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_utc(1_796_256_000.25), "2026-12-03T00:00:00.250Z");
    }

    #[test]
    fn entetes_rejoues_sans_les_interdits() {
        let h = vec![
            ("Accept".to_string(), "application/json".to_string()),
            ("Cookie".to_string(), "sid=1".to_string()),
            ("User-Agent".to_string(), "x".to_string()),
            ("sec-ch-ua".to_string(), "x".to_string()),
            ("X-CSRF-Token".to_string(), "abc".to_string()),
            ("Referer".to_string(), "https://www.exemple.fr/".to_string()),
        ];
        let r = entetes_a_rejouer(&h);
        let cles: Vec<&String> = r.as_object().unwrap().keys().collect();
        assert_eq!(cles, vec!["Accept", "X-CSRF-Token"]);
    }

    #[test]
    fn adresse_montrable_sans_valeurs() {
        assert_eq!(
            adresse_montrable("https://www.exemple.fr/clients/123?nom=DUPONT&token=abc", false),
            "https://www.exemple.fr/clients/{chemin.2}?nom=…&token=…"
        );
        assert_eq!(
            adresse_montrable("https://www.exemple.fr/clients/123?nom=DUPONT&token=abc", true),
            "https://www.exemple.fr/clients/123?nom=DUPONT&token=‹masqué, 3 car.›"
        );
    }

    #[test]
    fn heure_locale_courte() {
        assert_eq!(heure("2026-12-03T21:45:07"), "03/12 21:45");
        assert_eq!(heure(""), "?");
    }

    /// Le relevé suit une vraie suite d'événements DevTools : page, image écartée, fetch avec corps demandé,
    /// redirection, échec, cookie jamais gardé.
    #[test]
    fn releve_des_evenements() {
        let mut r = Releve::nouveau(Meta { id: "x".into(), ..Default::default() });
        let ev = |m: &str, p: Value| json!({"method": m, "params": p});
        let envoi = |id: &str, genre: &str, url: &str, meth: &str| {
            json!({"requestId": id, "type": genre, "documentURL": "https://s.fr/", "timestamp": 10.0,
                "wallTime": 1_796_256_000.0,
                "request": {"url": url, "method": meth, "headers": {"Accept": "*/*", "Cookie": "sid=SECRET"}}})
        };
        assert_eq!(r.evenement("p1", &ev("Network.requestWillBeSent", envoi("1", "Document", "https://s.fr/", "GET")), 0.0), None);
        assert_eq!(r.evenement("p1", &ev("Network.requestWillBeSent", envoi("2", "Image", "https://s.fr/l.png", "GET")), 0.0), None);
        let mut post = envoi("3", "Fetch", "https://s.fr/api/x", "POST");
        post["request"]["hasPostData"] = json!(true);
        assert_eq!(
            r.evenement("p1", &ev("Network.requestWillBeSent", post), 0.0),
            Some(ALire::Envoi { page: "p1".into(), requete: "3".into(), i: 2 }),
            "le NUMÉRO de l'échange (l'image écartée n'en prend pas)"
        );
        r.envoi_lu(2, &json!({"postData": "{\"a\":1}"}));
        r.evenement(
            "p1",
            &ev("Network.responseReceived", json!({"requestId": "3", "response": {"status": 200, "statusText": "OK",
                "mimeType": "application/json", "headers": {"Set-Cookie": "sid=SECRET", "Content-Type": "application/json"}}})),
            0.0,
        );
        assert_eq!(
            r.evenement("p1", &ev("Network.loadingFinished", json!({"requestId": "3", "timestamp": 10.25, "encodedDataLength": 9})), 0.0),
            Some(ALire::Reponse { page: "p1".into(), requete: "3".into(), i: 2 })
        );
        r.reponse_lue(2, &json!({"body": "{\"ok\":1}", "base64Encoded": false}));
        // Redirection : la 1re requête « 4 » reçoit un 302, la seconde est un nouvel échange.
        r.evenement("p1", &ev("Network.requestWillBeSent", envoi("4", "Document", "https://s.fr/a", "GET")), 0.0);
        let mut suite = envoi("4", "Document", "https://s.fr/b", "GET");
        suite["redirectResponse"] = json!({"status": 302, "statusText": "Found", "headers": {"Location": "/b"}});
        r.evenement("p1", &ev("Network.requestWillBeSent", suite), 0.0);
        r.evenement("p1", &ev("Network.loadingFailed", json!({"requestId": "4", "errorText": "net::ERR_ABORTED", "canceled": true})), 0.0);
        assert_eq!(r.echanges.len(), 4);
        assert_eq!(r.meta.ecartees, 1);
        assert_eq!(r.echanges[1].corps.as_deref(), Some("{\"a\":1}"));
        assert_eq!(r.echanges[1].statut, Some(200));
        assert_eq!(r.echanges[1].reponse.as_deref(), Some("{\"ok\":1}"));
        assert_eq!(r.echanges[1].duree_ms, Some(250.0));
        assert_eq!(r.echanges[2].statut, Some(302));
        assert_eq!(r.echanges[3].url, "https://s.fr/b");
        assert_eq!(r.echanges[3].echec.as_deref(), Some("annulée (net::ERR_ABORTED)"));
        let har = serde_json::to_string(&vers_har(&r.meta, &r.echanges)).unwrap();
        assert!(!har.contains("SECRET"), "aucun cookie dans le HAR");
        r.clore(1.0, "2026-12-03T22:00:00", "demandé");
        assert_eq!(r.meta.echanges, 4);
        assert_eq!(r.meta.points, 4);
    }

    /// Lot L2 : une capture propre, de bout en bout dans le relevé. Une connexion (formulaire puis JSON), sa redirection
    /// porteuse de `code` et `state`, les jetons rendus, un PDF, un autre site, un site de santé (par son nom, puis par
    /// l'adresse jointe) : rien de secret dans le HAR, la connexion ne se rejoue pas, le compte rendu en nombres.
    #[test]
    fn releve_d_une_connexion_caviardee() {
        let mdp = "mdp-essai-ne-doit-jamais-fuiter-91";
        let meta = Meta { id: "20261204-100000-l2".into(), sites: vec!["https://s.fr".into()], ..Default::default() };
        let juge: caviardage::Juge = Arc::new(|u: &str, d: Option<SocketAddr>| {
            u.contains("sante.exemple") || d.is_some_and(|a| a.port() == 8039)
        });
        let mut r = Releve::nouveau(meta).avec_sante(juge);
        let ev = |m: &str, p: Value| json!({"method": m, "params": p});
        let req = |id: &str, genre: &str, url: &str, meth: &str, entetes: Value, corps: Option<&str>| {
            let mut x = json!({"requestId": id, "type": genre, "documentURL": "https://s.fr/connexion/formulaire",
                "timestamp": 10.0, "wallTime": 1_796_256_000.0, "request": {"url": url, "method": meth, "headers": entetes}});
            if let Some(c) = corps {
                x["request"]["postData"] = json!(c);
            }
            x
        };
        let rep = |id: &str, statut: u16, mime: &str, entetes: Value, ip: &str| {
            json!({"requestId": id, "response": {"status": statut, "mimeType": mime, "headers": entetes,
                "remoteIPAddress": ip, "remotePort": 443}})
        };
        let fin = |id: &str| json!({"requestId": id, "timestamp": 10.5, "encodedDataLength": 2048});
        let form = json!({"Content-Type": "application/x-www-form-urlencoded", "Referer": "https://s.fr/connexion/formulaire"});

        // 1. La page du formulaire : son champ caché anti-CSRF et le nom du champ de mot de passe.
        r.evenement("p", &ev("Network.requestWillBeSent", req("1", "Document", "https://s.fr/connexion/formulaire", "GET", json!({}), None)), 0.0);
        r.evenement("p", &ev("Network.responseReceived", rep("1", 200, "text/html", json!({}), "203.0.113.7")), 0.0);
        let a = r.evenement("p", &ev("Network.loadingFinished", fin("1")), 0.0);
        assert!(matches!(a, Some(ALire::Reponse { i: 1, .. })), "{a:?}");
        //    Les pièges de la relecture du 04/12 : une apostrophe dans un commentaire devant le formulaire (l'ancien
        //    balayage la suivait jusqu'au script : jetons, nom du champ et mot de passe restaient en clair), une
        //    comparaison et une apostrophe échappée dans un script. Le nom du champ n'est pas un nom fort : appris.
        let page = r#"<!doctype html><html><head><!-- Formulaire d'identification --><meta name="csrf-token" content="page-meta-8">
</head><body><form method="post" action="/espace/valider"><input type="hidden" name="csrf" value="page-csrf-7">
<input type="password" name="zoneSaisie"></form>
<script>for(var i=0;i<n;i++){} alert('Vous n\'êtes pas connecté')</script></body></html>"#;
        r.reponse_lue(1, &json!({"body": page}));
        // 2. POST /espace/valider (formulaire, le champ de mot de passe au nom appris, un chemin qui ne dit pas la
        //    connexion) → 302 vers un retour porteur de code et state, puis la page.
        let corps = format!("identifiant=dupont&zoneSaisie={mdp}&csrf=page-csrf-7");
        r.evenement("p", &ev("Network.requestWillBeSent", req("2", "Document", "https://s.fr/espace/valider", "POST", form.clone(), Some(&corps))), 0.0);
        let mut suite = req("2", "Document", "https://s.fr/connexion/retour?code=c0de-unique&state=et4t", "GET", json!({}), None);
        suite["redirectResponse"] = json!({"status": 302, "headers": {"Location": "/connexion/retour?code=c0de-unique&state=et4t"},
            "remoteIPAddress": "203.0.113.7", "remotePort": 443});
        r.evenement("p", &ev("Network.requestWillBeSent", suite), 0.0);
        // 3. fetch POST /api/connexion (JSON) → les jetons ; le corps arrive APRÈS l'événement.
        let mut j = req("3", "Fetch", "https://s.fr/api/connexion", "POST", json!({"Content-Type": "application/json"}), None);
        j["request"]["hasPostData"] = json!(true);
        let a = r.evenement("p", &ev("Network.requestWillBeSent", j), 0.0);
        assert!(matches!(a, Some(ALire::Envoi { i: 4, .. })), "{a:?}");
        r.envoi_lu(4, &json!({"postData": format!(r#"{{"email":"a@b.fr","password":"{mdp}"}}"#)}));
        r.evenement("p", &ev("Network.responseReceived", rep("3", 200, "application/json", json!({"X-Auth-Token": "jeton-entete-9"}), "203.0.113.7")), 0.0);
        r.evenement("p", &ev("Network.loadingFinished", fin("3")), 0.0);
        r.reponse_lue(4, &json!({"body": r#"{"access_token":"jeton-acces-1","refresh_token":"jeton-renouv-2","duree":3600}"#}));
        // 4. Un PDF : ni demandé, ni gardé.
        r.evenement("p", &ev("Network.requestWillBeSent", req("4", "Fetch", "https://s.fr/api/releve.pdf", "GET", json!({}), None)), 0.0);
        r.evenement("p", &ev("Network.responseReceived", rep("4", 200, "application/pdf", json!({}), "203.0.113.7")), 0.0);
        assert_eq!(r.evenement("p", &ev("Network.loadingFinished", fin("4")), 0.0), None, "un PDF n'est pas demandé");
        // 5. Un autre site, un site de santé par son nom, puis un nom public qui joint un port de santé.
        r.evenement("p", &ev("Network.requestWillBeSent", req("5", "Fetch", "https://autre.fr/api/x", "GET", json!({}), None)), 0.0);
        r.evenement("p", &ev("Network.requestWillBeSent", req("6", "Fetch", "https://pro.sante.exemple/api", "GET", json!({}), None)), 0.0);
        let mut nom_public = req("7", "Fetch", "https://s.fr/api/espion", "GET", json!({}), None);
        nom_public["request"]["postData"] = Value::Null;
        r.evenement("p", &ev("Network.requestWillBeSent", nom_public), 0.0);
        let mut joint = rep("7", 200, "application/json", json!({}), "127.0.0.1");
        joint["response"]["remotePort"] = json!(8039);
        r.evenement("p", &ev("Network.responseReceived", joint), 0.0);
        assert_eq!(r.evenement("p", &ev("Network.loadingFinished", fin("7")), 0.0), None, "retiré : plus rien à demander");
        r.clore(2.0, "2026-12-04T10:05:00", "demandé");

        let urls: Vec<&str> = r.echanges.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(r.echanges.iter().map(|e| e.numero).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5], "{urls:?}");
        assert_eq!((r.meta.hors_sites, r.meta.ecartes_sante), (1, 2));
        let connexion = &r.echanges[1];
        assert!(connexion.connexion, "le nom du champ appris malgré les pièges : une connexion");
        assert!(connexion.corps.as_deref().is_some_and(|c| c.contains("csrf=page-csrf-7") && !c.contains(mdp)), "le jeton de la REQUÊTE reste");
        assert!(r.echanges[3].connexion, "POST /api/connexion");
        assert_eq!(r.echanges[4].corps_omis.as_deref(), Some("application/pdf, 2048 octets"));
        assert_eq!(r.echanges[3].distante.as_deref(), Some("203.0.113.7:443"));
        let har = serde_json::to_string(&vers_har(&r.meta, &r.echanges)).unwrap();
        for secret in [mdp, r#"value=\"page-csrf-7"#, "page-meta-8", "c0de-unique", "et4t", "jeton-acces-1", "jeton-renouv-2", "jeton-entete-9"] {
            assert!(!har.contains(secret), "{secret} dans le HAR");
        }
        assert!(!har.contains("sante.exemple") && !har.contains("autre.fr") && !har.contains("espion"), "{har}");
        let meta_json = serde_json::to_string(&r.meta).unwrap();
        assert!(!meta_json.contains(mdp));
        let c = &r.meta.caviardage;
        assert_eq!((c.mots_de_passe, c.jetons_reponse, c.adresses, c.binaires), (2, 5, 4, 1), "{c:?}");
        assert_eq!(r.meta.caviardes, 11);
        let cr = caviardage::compte_rendu(&r.meta);
        assert_eq!(
            cr,
            "caviardé à l'écriture : 2 mots de passe, 5 jetons de réponse, 4 codes dans une adresse ; 1 corps binaire non gardé ; 1 échange hors des sites demandés ; 2 échanges de sites de santé écartés"
        );

        // Relu depuis le HAR : les nouveaux champs reviennent ; la connexion ne se rejoue pas, même avec --ecrire.
        let relus = depuis_har(&vers_har(&r.meta, &r.echanges));
        assert!(relus[1].connexion && relus[1].caviardes == 3 && relus[4].corps_omis.is_some(), "mot de passe, code et state");
        assert_eq!(relus[3].adresse_jointe(), "203.0.113.7:443".parse().ok());
        let err = preparer_appel(&relus[1], &[]).unwrap_err();
        assert_eq!(err, "la n° 2 est une connexion : elle ne se rejoue jamais (une seule tentative) — rien n'est parti");
        assert!(preparer_appel(&relus[2], &[]).unwrap_err().contains("portait un secret retiré à la capture"), "le retour à code");
        let m = Meta { id: "ID".into(), ..Default::default() };
        let d = detail_texte(&m, &relus[3], true);
        assert!(d.contains("CONNEXION : jamais rejouée") && d.contains("4 valeur(s) caviardée(s)") && d.contains("ne se rejoue pas"), "{d}");
        assert!(!d.contains("ecran api appeler") && !d.contains(mdp), "{d}");
        assert!(detail_texte(&m, &relus[4], false).contains("corps non gardé à la capture : application/pdf, 2048 octets"));
        // `voir --valeurs` de l'envoi du formulaire : connexion dite, ni le mot de passe ni le jeton de la page.
        let d = detail_texte(&m, &relus[1], true);
        assert!(d.contains("CONNEXION : jamais rejouée") && d.contains("zoneSaisie=‹caviardé›") && !d.contains(mdp), "{d}");
        let page = relus[0].reponse.as_deref().unwrap_or_default();
        assert!(page.contains("Formulaire d'identification") && !page.contains("page-meta-8") && !page.contains(r#"value="page-csrf-7""#), "{page}");
    }

    /// Relecture finale du 04/12 (C1) : une capture « tous les sites » (démarrée sur un onglet vide, sans `--site`)
    /// n'enregistre jamais le compte d'un tiers. Chaque échange est écarté à son arrivée : par son adresse, par la page
    /// d'où il part, par l'adresse jointe. Le compte rendu le dit en nombres ; un autre site reste gardé.
    #[test]
    fn releve_ecarte_le_compte_d_un_tiers() {
        let liste = sites::liste(Some("tiers.exemple.fr,203.0.113.9:443"));
        let juge: caviardage::Juge = Arc::new(move |u: &str, d: Option<SocketAddr>| caviardage::sante_selon(&liste, u, d));
        let meta = Meta { id: "20261204-110000-tiers".into(), ..Default::default() };
        assert!(meta.sites.is_empty(), "tous les sites");
        let mut r = Releve::nouveau(meta).avec_tiers(juge);
        let ev = |m: &str, p: Value| json!({"method": m, "params": p});
        let req = |id: &str, url: &str, page: &str| {
            json!({"requestId": id, "type": "Fetch", "documentURL": page, "timestamp": 10.0, "wallTime": 1_796_256_000.0,
                "request": {"url": url, "method": "GET", "headers": {}}})
        };
        let rep = |id: &str, ip: &str| {
            json!({"requestId": id, "response": {"status": 200, "mimeType": "application/json", "headers": {},
                "remoteIPAddress": ip, "remotePort": 443}})
        };
        let fin = |id: &str| json!({"requestId": id, "timestamp": 10.5, "encodedDataLength": 64});
        // 1. Par son adresse.
        assert_eq!(r.evenement("p", &ev("Network.requestWillBeSent", req("1", "https://www.tiers.exemple.fr/wps/api/x", "https://www.tiers.exemple.fr/wps/")), 0.0), None);
        // 2. Par la page d'où il part (une API d'un autre nom, appelée depuis la page du tiers).
        assert_eq!(r.evenement("p", &ev("Network.requestWillBeSent", req("2", "https://api.exemple.fr/x", "https://www.tiers.exemple.fr/wps/")), 0.0), None);
        // 3. Par l'adresse jointe : gardé à l'envoi, retiré à la réponse.
        r.evenement("p", &ev("Network.requestWillBeSent", req("3", "https://miroir.exemple.fr/x", "https://miroir.exemple.fr/")), 0.0);
        assert_eq!(r.echanges.len(), 1);
        r.evenement("p", &ev("Network.responseReceived", rep("3", "203.0.113.9")), 0.0);
        assert_eq!(r.evenement("p", &ev("Network.loadingFinished", fin("3")), 0.0), None, "retiré : plus rien à demander");
        // Témoin : un autre site reste gardé, avec sa réponse.
        r.evenement("p", &ev("Network.requestWillBeSent", req("4", "https://exemple.fr/api", "https://exemple.fr/")), 0.0);
        r.evenement("p", &ev("Network.responseReceived", rep("4", "203.0.113.7")), 0.0);
        let a = r.evenement("p", &ev("Network.loadingFinished", fin("4")), 0.0);
        assert!(matches!(a, Some(ALire::Reponse { .. })), "{a:?}");
        r.clore(2.0, "2026-12-04T11:05:00", "demandé");
        let urls: Vec<&str> = r.echanges.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(urls, vec!["https://exemple.fr/api"]);
        assert_eq!((r.meta.ecartes_tiers, r.meta.ecartes_sante, r.meta.hors_sites), (3, 0, 0));
        let har = serde_json::to_string(&vers_har(&r.meta, &r.echanges)).unwrap();
        assert!(!har.contains("tiers.exemple.fr") && !har.contains("miroir"), "{har}");
        assert_eq!(
            caviardage::compte_rendu(&r.meta),
            "rien à caviarder à l'écriture ; 3 échanges du compte d'un tiers écartés"
        );
        // Une capture d'avant (sans le compteur) se relit.
        let ancienne: Meta = serde_json::from_str(r#"{"id": "20261203-220000-x"}"#).unwrap();
        assert_eq!(ancienne.ecartes_tiers, 0);
    }

    /// Relecture finale du 04/12 (C4) : `voir --valeurs` promet « les secrets restent masqués ». Un mot de passe écrit
    /// dans le texte d'une requête GraphQL, un numéro de carte à côté de son cryptogramme, un `jeton` court, un corps
    /// texte ou XML, un JSON derrière un préfixe anti-XSSI : rien n'en sort, ni de la carte, ni du détail, ni de
    /// capture.har. Une connexion GraphQL écrite en ligne est une connexion. Les données restent visibles.
    #[test]
    fn voir_valeurs_ne_montre_aucun_secret() {
        let meta = Meta { id: "20261204-120000-c4".into(), sites: vec!["https://s.fr".into()], ..Default::default() };
        let mut r = Releve::nouveau(meta);
        let ev = |m: &str, p: Value| json!({"method": m, "params": p});
        let envoyer = |r: &mut Releve, id: &str, meth: &str, url: &str, corps: Option<&str>, mime: &str, reponse: &str| {
            let mut q = json!({"requestId": id, "type": "Fetch", "documentURL": "https://s.fr/", "timestamp": 10.0,
                "wallTime": 1_796_256_000.0,
                "request": {"url": url, "method": meth, "headers": {"Content-Type": "application/json"}}});
            if let Some(c) = corps {
                q["request"]["postData"] = json!(c);
            }
            r.evenement("p", &ev("Network.requestWillBeSent", q), 0.0);
            r.evenement("p", &ev("Network.responseReceived", json!({"requestId": id, "response": {"status": 200, "mimeType": mime, "headers": {}}})), 0.0);
            let a = r.evenement("p", &ev("Network.loadingFinished", json!({"requestId": id, "timestamp": 10.2, "encodedDataLength": 64})), 0.0);
            let Some(ALire::Reponse { i, .. }) = a else { panic!("{url} : {a:?}") };
            r.reponse_lue(i, &json!({"body": reponse}));
        };
        let changer = r#"{"query":"mutation { changer(motDePasse: \"SEC-A\") { ok } }","variables":{"carte":{"numero":"4970101234567890","cvv":"123"}}}"#;
        let connecter = r#"{"query":"mutation { connecter(identifiant: \"felix\", motDePasse: \"SEC-B\") { jeton } }"}"#;
        envoyer(&mut r, "1", "POST", "https://s.fr/graphql", Some(changer), "application/json", r#"{"data":{"changer":{"ok":true}}}"#);
        envoyer(&mut r, "2", "POST", "https://s.fr/graphql", Some(connecter), "application/json", r#"{"data":{"connecter":{"jeton":"SEC-H"}}}"#);
        envoyer(&mut r, "3", "GET", "https://s.fr/api/session", None, "application/json", r#"{"jeton":"SEC-C-COURT","carte":"4970 1000 0000 0154"}"#);
        envoyer(&mut r, "4", "GET", "https://s.fr/api/texte", None, "text/plain", "etat=ok token=SEC-D");
        envoyer(&mut r, "5", "GET", "https://s.fr/api/xml", None, "application/xml", "<reponse><password>SEC-E</password></reponse>");
        envoyer(&mut r, "6", "GET", "https://s.fr/api/xssi", None, "application/json", ")]}',\n{\"access_token\":\"SEC-F\",\"password\":\"SEC-G\"}");
        envoyer(&mut r, "7", "GET", "https://s.fr/api/produits?q=doliprane&code_postal=59000", None, "application/json", r#"{"nom":"DUPONT","cip":"3400935955838"}"#);
        r.clore(2.0, "2026-12-04T12:05:00", "demandé");
        assert_eq!(r.echanges.len(), 7);
        let har = serde_json::to_string(&vers_har(&r.meta, &r.echanges)).unwrap();
        let carte = resume_texte(&r.meta, &r.echanges, None, false, true);
        let details: Vec<String> = r.echanges.iter().map(|e| detail_texte(&r.meta, e, true)).collect();
        for secret in ["SEC-A", "SEC-B", "SEC-C", "SEC-D", "SEC-E", "SEC-F", "SEC-G", "SEC-H", "4970101234567890", "0154"] {
            assert!(!har.contains(secret), "{secret} dort dans capture.har : {har}");
            assert!(!carte.contains(secret), "{secret} dans la carte : {carte}");
            for d in &details {
                assert!(!d.contains(secret), "{secret} dans le détail : {d}");
            }
        }
        // Les deux requêtes GraphQL portaient un mot de passe : des connexions, jamais rejouées, rien de proposé.
        for (e, d) in r.echanges.iter().zip(&details).take(2) {
            assert!(e.connexion && caviardage::refus(e).is_some(), "{d}");
            assert!(d.contains("CONNEXION : jamais rejouée") && !d.contains("ecran api appeler"), "{d}");
            assert!(d.contains("mutation {") && d.contains("identifiant") == (e.numero == 2), "le texte de la requête reste lisible : {d}");
        }
        // Un corps texte ou XML n'est jamais montré (aucun masque ne sait le lire) : son type et sa taille.
        assert!(details[3].contains("text/plain") && details[3].contains("jamais montré") && !details[3].contains("etat=ok"), "{}", details[3]);
        assert!(details[4].contains("application/xml") && !details[4].contains("<reponse>"), "{}", details[4]);
        // Derrière le préfixe anti-XSSI, le JSON est lu : ses noms, ses valeurs retirées puis masquées.
        assert!(details[5].contains("access_token") && details[5].contains("‹masqué") && har.contains(caviardage::MARQUE), "{}", details[5]);
        // Les données restent : la recherche, un nom, un CIP ; `code_postal` reste rejouable.
        assert!(details[6].contains("q=doliprane") && details[6].contains("DUPONT") && details[6].contains("3400935955838"), "{}", details[6]);
        assert!(preparer_appel(&r.echanges[6], &["code_postal=75001".into()]).is_ok());
        // Le masque d'affichage, pour une capture d'avant (rien n'y est caviardé) : `jeton`, `cle`, un numéro de carte.
        let j = masquer_json(&json!({"jeton": "court", "cle": "abc", "numero": "4970 1000 0000 0154", "cip": "3400935955838",
            "query": "mutation { changer(motDePasse: \"en-clair\") { ok } }"}));
        assert!(j["jeton"].as_str().unwrap().starts_with("‹masqué") && j["cle"].as_str().unwrap().starts_with("‹masqué"), "{j}");
        assert!(j["numero"].as_str().unwrap().starts_with("‹masqué") && j["cip"] == "3400935955838", "{j}");
        assert!(!j["query"].as_str().unwrap().contains("en-clair") && j["query"].as_str().unwrap().contains("changer(motDePasse"), "{j}");
        let mut ancien = echange("GET", "https://s.fr/api/texte", None, "");
        ancien.statut = Some(200);
        ancien.mime = "text/plain".into();
        ancien.reponse = Some("token=en-clair".into());
        assert!(!detail_texte(&r.meta, &ancien, true).contains("en-clair"));
    }

    /// Reprise de C4 : les variantes d'à côté. Une carte écrite dans le texte GraphQL ; la requête GraphQL portée par
    /// un formulaire, par l'adresse, ou brute (`application/graphql`) ; un code écrit en nombre ; une carte en nombre
    /// JSON ; un envoi XML ; un JSON rangé dans une chaîne ; des noms composés ou accentués (`cleApi`, `clé`).
    #[test]
    fn voir_valeurs_ne_montre_aucun_secret_variantes() {
        let meta = Meta { id: "20261204-170000-c4".into(), sites: vec!["https://s.fr".into()], ..Default::default() };
        let mut r = Releve::nouveau(meta);
        let ev = |m: &str, p: Value| json!({"method": m, "params": p});
        let mut n = 0;
        let mut envoyer = |r: &mut Releve, meth: &str, url: &str, corps: Option<&str>, type_envoi: &str, mime: &str, reponse: &str| {
            n += 1;
            let id = n.to_string();
            let mut q = json!({"requestId": id, "type": "Fetch", "documentURL": "https://s.fr/", "timestamp": 10.0,
                "wallTime": 1_796_256_000.0, "request": {"url": url, "method": meth, "headers": {"Content-Type": type_envoi}}});
            if let Some(c) = corps {
                q["request"]["postData"] = json!(c);
            }
            r.evenement("p", &ev("Network.requestWillBeSent", q), 0.0);
            r.evenement("p", &ev("Network.responseReceived", json!({"requestId": id, "response": {"status": 200, "mimeType": mime, "headers": {}}})), 0.0);
            let a = r.evenement("p", &ev("Network.loadingFinished", json!({"requestId": id, "timestamp": 10.2, "encodedDataLength": 64})), 0.0);
            let Some(ALire::Reponse { i, .. }) = a else { panic!("{url} : {a:?}") };
            r.reponse_lue(i, &json!({"body": reponse}));
        };
        let (json_, ok) = ("application/json", r#"{"data":{"ok":true}}"#);
        // 1. La carte dans le texte GraphQL, à côté de son cryptogramme.
        envoyer(&mut r, "POST", "https://s.fr/graphql", Some(r#"{"query":"mutation { payer(numero: \"4970100000000154\", cvv: \"987\") { ok } }"}"#), json_, json_, ok);
        // 2. La requête GraphQL dans un formulaire.
        let formulaire = format!("query={}", encoder(r#"mutation { changer(motDePasse: "SEC-GQL-FORM") { ok } }"#));
        envoyer(&mut r, "POST", "https://s.fr/graphql", Some(&formulaire), "application/x-www-form-urlencoded", json_, ok);
        // 3. … dans l'adresse.
        let adresse = format!("https://s.fr/graphql?query={}", encoder(r#"query { verifier(motDePasse: "SEC-GQL-GET") { ok } }"#));
        envoyer(&mut r, "GET", &adresse, None, json_, json_, ok);
        // 4. Des codes écrits en nombres.
        envoyer(&mut r, "POST", "https://s.fr/graphql", Some(r#"{"query":"mutation { valider(otp: 48291377, pin: 90817263) { ok } }"}"#), json_, json_, ok);
        // 5. Une carte en NOMBRE JSON dans une réponse.
        envoyer(&mut r, "GET", "https://s.fr/api/carte", None, json_, json_, r#"{"carte":4970100000000154,"titulaire":"DUPONT"}"#);
        // 6. Un corps GraphQL brut.
        envoyer(&mut r, "POST", "https://s.fr/graphql", Some(r#"mutation { changer(motDePasse: "SEC-GQL-BRUT") { ok } }"#), "application/graphql", json_, ok);
        // 7. Un envoi XML.
        envoyer(&mut r, "POST", "https://s.fr/api/soap", Some("<req><password>SEC-XML-ENV</password><nom>DUPONT</nom></req>"), "application/xml", json_, ok);
        // 8. Un JSON rangé dans une chaîne, une clé accentuée, et `cle` : dans une réponse.
        envoyer(&mut r, "GET", "https://s.fr/api/double", None, json_, json_, r#"{"d":"{\"password\": \"SEC-REP-DOUBLE\", \"nom\": \"x\"}","clé":"SEC-REP-ACCENT","cle":"SEC-REP-CLE","nom":"DUPONT"}"#);
        // 9. Des noms composés dans un ENVOI : gardés pour le rejeu (comme un jeton), jamais affichés.
        envoyer(&mut r, "POST", "https://s.fr/api/prefs", Some(r#"{"cleApi":"SEC-ENV-CLE","jetonSession":"SEC-ENV-JETON","clé":"SEC-ENV-ACCENT","theme":"sombre"}"#), json_, json_, ok);
        r.clore(2.0, "2026-12-04T17:05:00", "demandé");
        assert_eq!(r.echanges.len(), 9);
        let har = serde_json::to_string(&vers_har(&r.meta, &r.echanges)).unwrap();
        let carte = resume_texte(&r.meta, &r.echanges, None, false, true);
        let details: Vec<String> = r.echanges.iter().map(|e| detail_texte(&r.meta, e, true)).collect();
        for secret in ["4970100000000154", "SEC-GQL-FORM", "SEC-GQL-GET", "48291377", "90817263", "SEC-GQL-BRUT", "SEC-XML-ENV",
            "SEC-REP-DOUBLE", "SEC-REP-ACCENT", "SEC-REP-CLE"]
        {
            assert!(!har.contains(secret), "{secret} dort dans capture.har : {har}");
            assert!(!carte.contains(secret), "{secret} dans la carte : {carte}");
        }
        for secret in ["4970100000000154", "SEC-GQL-FORM", "SEC-GQL-GET", "48291377", "90817263", "SEC-GQL-BRUT", "SEC-XML-ENV",
            "SEC-REP-DOUBLE", "SEC-REP-ACCENT", "SEC-REP-CLE", "SEC-ENV-CLE", "SEC-ENV-JETON", "SEC-ENV-ACCENT"]
        {
            for d in &details {
                assert!(!d.contains(secret), "{secret} dans le détail : {d}");
            }
            assert!(!carte.contains(secret), "{secret} dans la carte : {carte}");
        }
        // Un mot de passe ou un code envoyé : une connexion, jamais rejouée, rien de proposé — quel que soit le porteur.
        for i in [1, 3, 5, 6] {
            let (e, d) = (&r.echanges[i], &details[i]);
            assert!(e.connexion && caviardage::refus(e).is_some(), "n° {} : {d}", i + 1);
            assert!(d.contains("CONNEXION : jamais rejouée") && !d.contains("ecran api appeler"), "n° {} : {d}", i + 1);
        }
        // La lecture GraphQL dont l'adresse portait un mot de passe ne se rejoue pas non plus, et rien n'est proposé.
        assert!(caviardage::refus(&r.echanges[2]).is_some() && !details[2].contains("ecran api appeler"), "{}", details[2]);
        // Les données restent.
        assert!(details[4].contains("DUPONT") && details[7].contains("DUPONT") && details[8].contains("sombre"), "{details:?}");
        assert!(details[0].contains("payer(numero") && details[3].contains("valider(otp"), "le texte des requêtes reste lisible");
    }

    /// Une capture d'avant le lot L2 (sans les nouveaux champs) se relit ; sa connexion (mot de passe encore en clair)
    /// est reconnue et refusée au rejeu ; une lecture ordinaire se rejoue comme avant.
    #[test]
    fn ancienne_capture_relue() {
        let meta: Meta = serde_json::from_str(r#"{"id": "20261203-220000-x", "echanges": 2}"#).unwrap();
        assert!(meta.sites.is_empty() && meta.caviardes == 0 && meta.caviardage == caviardage::Bilan::default());
        let har = json!({"log": {"entries": [
            {"request": {"method": "POST", "url": "https://s.fr/api/session", "headers": [{"name": "Content-Type", "value": "application/json"}],
                "postData": {"text": "{\"login\":\"a\",\"password\":\"en-clair\"}"}}, "response": {"status": 200, "content": {}}},
            {"request": {"method": "GET", "url": "https://s.fr/api/produits?q=a", "headers": []}, "response": {"status": 200, "content": {}}}
        ]}});
        let e = depuis_har(&har);
        assert!(!e[0].connexion && e[0].distante.is_none() && e[0].caviardes == 0);
        assert!(preparer_appel(&e[0], &[]).unwrap_err().contains("est une connexion"));
        assert!(preparer_appel(&e[1], &["q=b".into()]).is_ok());
        let err = preparer_appel(&e[1], &["password=x-ne-sort-pas".into()]).unwrap_err();
        assert!(err.contains("un secret ne se passe jamais en argument") && !err.contains("x-ne-sort-pas"), "{err}");
    }

    #[test]
    fn ecrire_puis_relire() {
        let d = std::env::temp_dir().join(format!("ecran-api-essai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let m = Meta { id: "20261203-220000-x".into(), nom: "x".into(), debut: 2.0, ..Default::default() };
        let e = echange("GET", "https://s.fr/api?q=1", None, "");
        let har = ecrire(&d.join(&m.id), &m, std::slice::from_ref(&e)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&har).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(har.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let (mm, ech, chemin) = lire(&d, Some("x")).unwrap();
        assert_eq!(mm.id, m.id);
        assert_eq!(ech[0].url, e.url);
        assert_eq!(chemin, har);
        assert!(lire(&d, Some("y")).is_err());
        // Un meta.json qui ment sur son identifiant est ignoré.
        std::fs::create_dir_all(d.join("autre")).unwrap();
        std::fs::write(d.join("autre/meta.json"), r#"{"id": "../../etc"}"#).unwrap();
        assert_eq!(metas(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn capture_d_essai(d: &Path) -> (Meta, Echange) {
        let m = Meta { id: "20261203-220000-boutique".into(), nom: "boutique".into(), debut: 2.0, ..Default::default() };
        let mut e = echange("GET", "https://www.exemple.fr/api/produits/123?q=doli&page=1", None, "");
        e.numero = 4;
        ecrire(&d.join(&m.id), &m, std::slice::from_ref(&e)).unwrap();
        (m, e)
    }

    #[test]
    fn noms_d_appel() {
        for n in ["stock", "Stock-2", "a_1", "x"] {
            assert!(nom_valide(n), "{n}");
        }
        for n in ["", "a b", "123", "é", "a/b", "..", &"a".repeat(41)] {
            assert!(!nom_valide(n), "{n}");
        }
        for n in ["con", "NUL", "com1", "Lpt9"] {
            assert!(chemin_garde(Path::new("/r"), n).unwrap_err().contains("réservé"), "{n}");
        }
        assert_eq!(chemin_garde(Path::new("/r"), "Stock").unwrap(), Path::new("/r/appels/stock.json"));
        assert!(chemin_garde(Path::new("/r"), "../x").is_err());
    }

    #[test]
    fn garder_relire_relancer_oublier() {
        let d = std::env::temp_dir().join(format!("ecran-api-garde-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (m, e) = capture_d_essai(&d);

        // Refus avant toute écriture : nom illisible, paramètre inconnu ou mal formé.
        assert!(nouvelle_garde("a b", &m, &e, &[], "claude", "").is_err());
        assert!(nouvelle_garde("123", &m, &e, &[], "claude", "").is_err());
        assert!(nouvelle_garde("nul", &m, &e, &[], "claude", "").is_err());
        let err = nouvelle_garde("stock", &m, &e, &["inconnu=1".into()], "claude", "").unwrap_err();
        assert!(err.contains("q, page, chemin.3"), "{err}");
        let err = nouvelle_garde("stock", &m, &e, &["=secret-de-test".into()], "claude", "").unwrap_err();
        assert!(!err.contains("secret-de-test"), "jamais une valeur dans un refus : {err}");
        assert!(!d.join(APPELS).exists(), "rien n'est écrit");

        // Gardé : le même nom deux fois, la dernière valeur l'emporte ; l'adresse modèle n'a aucune valeur.
        let params = ["q=ibuprofene".to_string(), "page=2".into(), "q=doliprane".into()];
        let g = nouvelle_garde("Stock", &m, &e, &params, "claude", "2026-12-03T22:10:00").unwrap();
        assert_eq!(g.parametres, vec![("page".to_string(), "2".to_string()), ("q".into(), "doliprane".into())]);
        assert_eq!(g.modele, "https://www.exemple.fr/api/produits/{chemin.3}?q=…&page=…");
        assert_eq!((g.capture.as_str(), g.numero, g.methode.as_str()), (m.id.as_str(), 4, "GET"));
        assert_eq!(g.adresse_d_ouverture(), "https://www.exemple.fr/");
        let (chemin, remplace) = ecrire_garde(&d, &g, false).unwrap();
        assert!(!remplace);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&chemin).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(d.join(APPELS)).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert!(!d.join(APPELS).join("stock.tmp").exists(), "écrit d'un coup, sans reste");
        let texte = std::fs::read_to_string(&chemin).unwrap();
        assert!(!texte.contains("Content-Type") && !texte.contains("doli&"), "rien de l'échange recopié : {texte}");

        // Un nom déjà gardé (sans casse) n'est écrasé qu'avec --remplacer.
        let g2 = Garde { nom: "stock".into(), parametres: vec![("q".into(), "aspirine".into())], ..g.clone() };
        let err = ecrire_garde(&d, &g2, false).unwrap_err();
        assert!(err.usage && err.raison.contains("--remplacer") && err.raison.contains("déjà gardé"), "{err:?}");
        assert_eq!(lire_garde(&d, "stock").unwrap(), g, "le premier est intact");
        assert!(ecrire_garde(&d, &g2, true).unwrap().1);
        let lu = lire_garde(&d, "STOCK").unwrap();
        assert_eq!(lu, g2);
        assert!(lire_garde(&d, "autre").unwrap_err().contains("aucun appel gardé « autre »"));

        // La liste : l'appel gardé, sans valeur ; le dossier des appels n'est pas une capture.
        assert_eq!(gardes(&d), vec![g2.clone()]);
        assert_eq!(metas(&d).len(), 1);
        let l = ligne_garde(&lu, true);
        assert!(l.contains("stock — GET https://www.exemple.fr/api/produits/{chemin.3}?q=…&page=…"), "{l}");
        assert!(l.contains("paramètres gardés : q") && !l.contains("aspirine") && !l.contains("123"), "{l}");
        assert!(!ligne_garde_json(&lu, true).to_string().contains("aspirine"));

        // Relancer : l'échange relu dans SA capture, paramètres gardés puis donnés (qui priment).
        let (mm, x) = echange_garde(&d, &lu).unwrap();
        assert_eq!((mm.id.as_str(), x.numero), (m.id.as_str(), 4));
        let p = fusionner(&[("page".into(), "2".into()), ("q".into(), "doliprane".into())], &["q=aspirine".into()]).unwrap();
        assert_eq!(p, vec!["page=2", "q=aspirine"]);
        assert_eq!(preparer_appel(&x, &p).unwrap().url, "https://www.exemple.fr/api/produits/123?q=aspirine&page=2");
        assert_eq!(fusionner(&lu.parametres, &[]).unwrap(), vec!["q=aspirine"]);
        assert!(fusionner(&lu.parametres, &["sans-egal".into()]).is_err());
        // Un fichier dont l'origine ne serait plus celle de l'échange n'ouvre jamais un onglet ailleurs.
        let faux = Garde { origine: "https://ailleurs.example".into(), ..lu.clone() };
        assert!(matches!(echange_garde(&d, &faux), Err(Perdu::Change(_))));

        // La capture effacée (une voisine qui commence pareil ne la remplace pas) : refus.
        std::fs::remove_dir_all(d.join(&m.id)).unwrap();
        let voisine = Meta { id: format!("{}-2", m.id), debut: 3.0, ..Default::default() };
        ecrire(&d.join(&voisine.id), &voisine, std::slice::from_ref(&e)).unwrap();
        assert!(matches!(echange_garde(&d, &lu), Err(Perdu::Efface)));
        assert!(!capture_presente(&metas(&d), &lu));
        assert!(ligne_garde(&lu, false).contains("EFFACÉE"));
        // La capture remplacée par une autre du même identifiant, où la n° 4 n'est plus la même : refus.
        let mut autre = echange("POST", "https://www.exemple.fr/api/panier", Some("{}"), "application/json");
        autre.numero = 4;
        ecrire(&d.join(&m.id), &m, std::slice::from_ref(&autre)).unwrap();
        assert!(matches!(echange_garde(&d, &lu), Err(Perdu::Change(_))));

        // Oublier.
        assert_eq!(oublier(&d, "Stock").unwrap().nom, "stock");
        assert!(lire_garde(&d, "stock").is_err());
        assert!(oublier(&d, "stock").unwrap_err().contains("aucun appel gardé"));
        assert!(gardes(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn un_fichier_d_appel_qui_ment_est_ignore() {
        let d = std::env::temp_dir().join(format!("ecran-api-garde-faux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(APPELS)).unwrap();
        std::fs::write(d.join(APPELS).join("stock.json"), r#"{"nom": "autre", "capture": "../../x", "numero": 1, "methode": "GET", "modele": "", "origine": ""}"#).unwrap();
        std::fs::write(d.join(APPELS).join("illisible.json"), "{").unwrap();
        assert!(lire_garde(&d, "stock").is_err());
        assert!(gardes(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn relance_hors_lecture_sans_ecrire_refusee() {
        // Le profil exigé au rejeu (finition du 04/12, critique point 2) : celui de l'appel gardé, sinon de la capture.
        let m = Meta { profil: "pilote".into(), ..Default::default() };
        let gp = Garde { profil: "jetable".into(), ..Default::default() };
        assert_eq!(profil_attendu(Some(&gp), &m), Some("jetable"));
        assert_eq!(profil_attendu(Some(&Garde::default()), &m), Some("pilote"), "un appel gardé d'avant : la capture");
        assert_eq!(profil_attendu(None, &m), Some("pilote"));
        assert_eq!(profil_attendu(None, &Meta::default()), None, "inconnu : rien d'exigé");
        let (r, s) = refus_profil("appel gardé « stock »", "pilote", "https://boutique.exemple", Some("navigateur 9431 (profil jetable)"));
        assert!(r.contains("profil « pilote »") && r.contains("rien n'est parti") && s.contains("--profil pilote"), "{r} {s}");
        let g = Garde { nom: "panier".into(), methode: "POST".into(), ..Default::default() };
        let (resume, suite) = refus_relance(&g, false).expect("refus");
        assert!(resume.contains("rien n'est parti") && suite.contains("--ecrire"), "{resume} / {suite}");
        assert!(refus_relance(&g, true).is_none());
        assert!(refus_relance(&Garde { methode: "GET".into(), ..g }, false).is_none());
    }
}
