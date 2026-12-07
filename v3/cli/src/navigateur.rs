//! Le navigateur de l'agent (vague 2, `docs/conception/01-conception.md` § 2 quater) : plus besoin de Playwright ni
//! d'un script DevTools à part. Une fenêtre VISIBLE, lancée et tenue par `ecran`.
//!
//! ```text
//! ecran navigateur ouvrir [URL] [--profil pilote|jetable|NOM] [--port N]   lance (ou réutilise) le Chrome de l'agent
//! ecran navigateur liste | fermer [PORT|PROFIL]
//! ecran aller URL [--onglet nouveau]          ecran retour | avancer | recharger
//! ecran onglets                               ecran onglet N|MOTIF | nouveau [URL] | fermer [N|MOTIF]
//! ecran envoyer eN FICHIER…                   ecran telecharger eN|@"texte"|URL [--vers DOSSIER]
//! ecran dialogue accepter|refuser [texte]     ecran page
//! ecran attendre --url MOTIF | --chargement | --onglet MOTIF [--max S]
//! ```
//!
//! Tout passe par `POST /navigateur` du service (garde-fous, relecture, enveloppe) ; seul le LANCEMENT est fait ici,
//! comme `ecran lancer` : unité `pilote-app-google-chrome-<epoch>` sur le poste (`systemd-run --user`), processus
//! détaché dans un banc, puis inscription au registre des navigateurs (`<dossier d'état>/navigateurs.json`) — c'est
//! cette provenance, plus le port, qui fait d'un Chrome un navigateur d'AGENT (décision 1 du 12/11/2026).
//!
//! Aucun camouflage : pas d'agent utilisateur maquillé, pas d'option qui cache l'automatisation.

use std::io::{IsTerminal, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use ecran_commun::{Cible, Code, Enveloppe};
use serde_json::{json, Value};

use crate::agir::{controler_service, enveloppe_refus, rendre};
use crate::pilote::{self, Etat};
use crate::{client, identite};

/// Les sous-commandes du navigateur (toutes nouvelles : l'ancien outil n'en connaît aucune).
pub const VERBES: &[&str] = &[
    "navigateur",
    "aller",
    "onglets",
    "onglet",
    "retour",
    "avancer",
    "recharger",
    "envoyer",
    "telecharger",
    "dialogue",
    "page",
    "api",
];

/// Nom du registre dans le dossier d'état (lu par le service : `service/src/navigateur/registre.rs`).
pub const REGISTRE: &str = "navigateurs.json";
/// Échéance par défaut d'un verbe (le service a la même), et marge de lecture de la réponse.
const DELAI_DEFAUT: f64 = 20.0;
const MARGE: Duration = Duration::from_secs(10);
/// Plage des ports de débogage des navigateurs d'agent sur le poste (hors essai).
const PLAGE_POSTE: (u16, u16) = (9225, 9229);

/// Une ligne `ecran <verbe du navigateur> …` analysée.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Demande {
    pub verbe: String,
    /// `navigateur` : ouvrir | liste | fermer ; `onglet` : activer | nouveau | fermer ; `attendre` : url |
    /// chargement | onglet.
    pub quoi: Option<String>,
    pub url: Option<String>,
    pub navigateur: Option<String>,
    pub onglet: Option<String>,
    pub nouveau: bool,
    pub cible: Option<Cible>,
    pub fichiers: Vec<String>,
    pub accepter: Option<bool>,
    pub texte: Option<String>,
    /// `dialogue accepter --stdin` : le texte de la boîte de saisie vient de l'entrée standard (jamais affiché).
    pub texte_stdin: bool,
    pub vers: Option<String>,
    pub motif: Option<String>,
    pub delai_s: Option<f64>,
    pub json: bool,
    pub profil: Option<String>,
    pub port: Option<u16>,
    /// `api capturer [NOM]` ; `api garder|relancer|oublier NOM` : le nom de l'appel gardé.
    pub nom: Option<String>,
    /// `api voir|appeler|garder [ID]` : la capture (identifiant, son début, son nom ; rien = la dernière).
    pub capture: Option<String>,
    /// `api voir ID N`, `api appeler [ID] N`, `api garder NOM [ID] N` : le numéro d'un échange.
    pub numero: Option<usize>,
    /// `api appeler|garder|relancer … --param NOM=VALEUR` (répétable).
    pub parametres: Vec<String>,
    /// `api appeler|relancer … --ecrire` : un appel qui n'est pas une lecture est voulu (jamais gardé).
    pub ecrire: bool,
    /// `api voir … --valeurs`.
    pub valeurs: bool,
    /// `api appeler|relancer … --brut` : seulement la réponse du site sur la sortie (pour `| jq`).
    pub brut: bool,
    /// `api garder … --remplacer` : écrase un appel déjà gardé sous ce nom.
    pub remplacer: bool,
    // Les options d'`ecran api` posées d'avance (échafaudage du 03/12/2026, lot L0a) : `analyser` en lit la forme,
    // `crate::api::valider` refuse celles qu'aucun lot ne sert encore. `--vers` (plus haut) sert aussi à `api`. Un champ
    // qui manque à un lot s'ajoute en FIN de struct.
    /// `--site MOTIF` (répétable, 5 au plus ; « a,b » permis) : hôte, `hôte:port` ou `https://origine`, en minuscules.
    pub sites: Vec<String>,
    /// `--champ CHEMIN` (répétable, 10 au plus ; `''` permis).
    pub champs: Vec<String>,
    /// `--csv SPEC`.
    pub csv: Option<String>,
    /// `--pour PARAM=PLAGE`.
    pub pour: Option<String>,
    /// `--toutes-pages`.
    pub toutes_pages: bool,
    /// `--max-pages N` (1 à 100).
    pub max_pages: Option<u32>,
    /// `--pause S` (1 à 60 secondes).
    pub pause_s: Option<f64>,
    /// `--liste CHEMIN`.
    pub liste: Option<String>,
    /// `--comparer`.
    pub comparer: bool,
    /// `api appeler|relancer --rendre` : la réservation implicite prise par cette commande est rendue après l'appel.
    pub rendre: bool,
    /// `--reprendre`.
    pub reprendre: bool,
    /// `api surveiller|surveillances|connexion` : leurs options propres (lot L5).
    pub surveillance: Option<ecran_commun::api::surveillance::Options>,
    /// `api bon voir BON`, `api executer BON` : l'identifiant d'un bon d'écriture (lot L8).
    pub bon: Option<String>,
    /// `api effacer|compacter --avant Nj` : l'âge des captures visées, en jours (lot L9).
    pub avant_jours: Option<u32>,
    /// `api effacer … --avec-appels` : les appels gardés de la capture sont oubliés d'abord (lot L9).
    pub avec_appels: bool,
    /// Les sites dont les valeurs ne vont pas au lecteur de cette ligne, envoyés au service (relecture du lot L9) : posés
    /// par [`executer`] (`crate::api::sans_valeurs`), jamais par l'analyse de la ligne.
    pub sans_valeurs: Vec<String>,
}

/// `ecran attendre …` relève-t-il du navigateur (`--url`, `--chargement`, `--onglet`) ?
pub fn attente_de_navigateur(args: &[String]) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--url" | "--chargement" | "--onglet"))
}

fn valeur<'a>(args: &'a [String], i: usize, opt: &str) -> Result<&'a String, String> {
    match args.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok(v),
        _ => Err(format!("{opt} attend une valeur")),
    }
}

fn secondes(v: &str, opt: &str, max: f64) -> Result<f64, String> {
    v.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && *x > 0.0 && *x <= max)
        .ok_or_else(|| format!("{opt} : un nombre de secondes entre 0 et {max:.0}, pas « {v} »"))
}

/// Analyse `ecran <verbe> [args…]` pour un verbe du navigateur (ou `attendre --url|--chargement|--onglet`).
pub fn analyser(verbe: &str, args: &[String]) -> Result<Demande, String> {
    let mut d = Demande {
        verbe: verbe.to_string(),
        ..Default::default()
    };
    let mut mots: Vec<String> = vec![];
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut pris = 0;
        match (verbe, a) {
            (_, "--json") => d.json = true,
            (_, "--delai") | ("attendre", "--max") => {
                d.delai_s = Some(secondes(valeur(args, i, a)?, a, 600.0)?);
                pris = 1;
            }
            (_, "--navigateur") => {
                d.navigateur = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("attendre", "--url") => {
                d.quoi = Some("url".into());
                d.motif = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("attendre", "--chargement") => d.quoi = Some("chargement".into()),
            ("attendre", "--onglet") if d.quoi.is_none() => {
                d.quoi = Some("onglet".into());
                d.motif = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("attendre", "--texte" | "--disparu" | "--stable" | "--zone") => {
                return Err("attendre : une seule condition à la fois (`--url`, `--chargement`, `--onglet`, `--texte`, `--disparu` ou `--stable`)".into())
            }
            ("aller", "--onglet") => {
                let v = valeur(args, i, a)?;
                if v == "nouveau" {
                    d.nouveau = true;
                } else {
                    d.onglet = Some(v.clone());
                }
                pris = 1;
            }
            ("retour" | "avancer" | "recharger" | "page" | "dialogue" | "telecharger" | "attendre", "--onglet") => {
                d.onglet = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("navigateur", "--profil") => {
                d.profil = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("navigateur", "--port") => {
                d.port = Some(
                    valeur(args, i, a)?
                        .trim()
                        .parse::<u16>()
                        .ok()
                        .filter(|p| *p >= 1024)
                        .ok_or("--port : un port entre 1024 et 65535")?,
                );
                pris = 1;
            }
            ("telecharger", "--vers") => {
                d.vers = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            ("dialogue", "--stdin") => d.texte_stdin = true,
            ("api", "--param") => {
                let p = valeur(args, i, a)?;
                // Mal formé : refusé sans jamais répéter une valeur.
                ecran_commun::api::lire_parametres(std::slice::from_ref(p))?;
                d.parametres.push(p.clone());
                pris = 1;
            }
            ("api", "--ecrire") => d.ecrire = true,
            ("api", "--valeurs") => d.valeurs = true,
            ("api", "--brut") => d.brut = true,
            ("api", "--remplacer") => d.remplacer = true,
            // Les options posées par L0a : leur forme seulement (`crate::api::valider` juge le sous-verbe).
            ("api", "--site") => {
                let motifs = ecran_commun::api::sites::liste(Some(valeur(args, i, a)?));
                if motifs.is_empty() {
                    return Err("--site attend un site (hôte, hôte:port ou https://origine)".into());
                }
                if let Some(m) = motifs.iter().find(|m| !ecran_commun::api::sites::motif_valide(m)) {
                    return Err(format!("--site : « {m} » n'est pas un site (hôte, hôte:port ou https://origine)"));
                }
                d.sites.extend(motifs);
                if d.sites.len() > 5 {
                    return Err("--site : 5 au plus".into());
                }
                pris = 1;
            }
            ("api", "--champ") => {
                // `''` est permis (la réponse entière) : `valeur` ne refuse qu'une option ou rien.
                let v = valeur(args, i, a)?;
                if d.champs.len() == 10 {
                    return Err("--champ : 10 au plus".into());
                }
                d.champs.push(v.clone());
                pris = 1;
            }
            ("api", "--csv" | "--vers" | "--pour" | "--liste") => {
                let v = valeur(args, i, a)?.clone();
                let place = match a {
                    "--csv" => &mut d.csv,
                    "--vers" => &mut d.vers,
                    "--pour" => &mut d.pour,
                    _ => &mut d.liste,
                };
                if place.is_some() {
                    return Err(format!("{a} : une seule fois"));
                }
                *place = Some(v);
                pris = 1;
            }
            ("api", "--max-pages") => {
                let v = valeur(args, i, a)?;
                if d.max_pages.is_some() {
                    return Err("--max-pages : une seule fois".into());
                }
                d.max_pages = Some(
                    v.trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| format!("--max-pages : un nombre de pages entre 1 et 100, pas « {v} »"))?,
                );
                pris = 1;
            }
            // lot L5 : `surveiller NOM --pause` est un drapeau, lu par le sous-verbe.
            ("api", "--pause") if mots.first().map(String::as_str) == Some("surveiller") => mots.push(a.to_string()),
            ("api", "--pause") => {
                let v = valeur(args, i, a)?;
                if d.pause_s.is_some() {
                    return Err("--pause : une seule fois".into());
                }
                d.pause_s = Some(
                    v.trim()
                        .replace(',', ".")
                        .parse::<f64>()
                        .ok()
                        .filter(|x| x.is_finite() && (1.0..=60.0).contains(x))
                        .ok_or_else(|| format!("--pause : un nombre de secondes entre 1 et 60, pas « {v} »"))?,
                );
                pris = 1;
            }
            ("api", "--toutes-pages") => d.toutes_pages = true,
            ("api", "--comparer") => d.comparer = true,
            ("api", "--rendre") => d.rendre = true,
            ("api", "--reprendre") => d.reprendre = true,
            // Une autre option : à `analyser_api`, qui la refuse pour ses sous-verbes ou la confie, avec le reste de
            // la ligne, au sous-verbe d'un lot (`crate::api::analyser`).
            ("api", x) if x.starts_with("--") => mots.push(x.to_string()),
            (_, x) if x.starts_with("--") => return Err(format!("option non reconnue pour {verbe} : {x}")),
            _ => mots.push(a.to_string()),
        }
        i += 1 + pris;
    }
    let refuser_si = |cond: bool, m: &str| if cond { Err(m.to_string()) } else { Ok(()) };
    match verbe {
        "navigateur" => {
            let quoi = mots.first().map(String::as_str).unwrap_or("");
            match quoi {
                "ouvrir" => {
                    refuser_si(mots.len() > 2, "navigateur ouvrir [URL] : une seule adresse")?;
                    d.url = mots.get(1).cloned();
                    if let Some(p) = &d.profil {
                        refuser_si(
                            p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                            "--profil : pilote, jetable, ou un nom (lettres, chiffres, - et _)",
                        )?;
                    }
                }
                "liste" => refuser_si(mots.len() > 1, "navigateur liste : aucun argument")?,
                "fermer" => {
                    refuser_si(mots.len() > 2, "navigateur fermer [PORT|PROFIL]")?;
                    if let Some(n) = mots.get(1) {
                        d.navigateur = Some(n.clone());
                    }
                }
                _ => return Err("usage : ecran navigateur ouvrir [URL] [--profil pilote|jetable|NOM] | liste | fermer [PORT|PROFIL]".into()),
            }
            refuser_si(quoi != "ouvrir" && (d.profil.is_some() || d.port.is_some()), "--profil et --port vont avec `navigateur ouvrir`")?;
            d.quoi = Some(quoi.to_string());
        }
        "aller" => {
            refuser_si(mots.len() != 1, "usage : ecran aller URL [--onglet nouveau]")?;
            d.url = Some(mots[0].clone());
        }
        "onglets" | "page" | "retour" | "avancer" | "recharger" => {
            refuser_si(!mots.is_empty(), &format!("{verbe} : aucun argument (options : --navigateur, --onglet, --delai, --json)"))?;
        }
        "onglet" => match mots.first().map(String::as_str) {
            Some("nouveau") => {
                refuser_si(mots.len() > 2, "onglet nouveau [URL]")?;
                d.quoi = Some("nouveau".into());
                d.url = mots.get(1).cloned();
            }
            Some("fermer") => {
                d.quoi = Some("fermer".into());
                if mots.len() > 1 {
                    d.onglet = Some(mots[1..].join(" "));
                }
            }
            Some(_) => {
                d.quoi = Some("activer".into());
                d.onglet = Some(mots.join(" "));
            }
            None => return Err("usage : ecran onglet N|MOTIF | nouveau [URL] | fermer [N|MOTIF]".into()),
        },
        "envoyer" => {
            refuser_si(mots.len() < 2, "usage : ecran envoyer eN FICHIER… (la référence du champ de fichier, puis le ou les fichiers)")?;
            let cible = Cible::depuis_mot(&mots[0]).ok_or_else(|| format!("cible illisible : « {} »", mots[0]))?;
            refuser_si(
                !matches!(cible, Cible::Ref { .. } | Cible::Texte { .. }),
                "envoyer : la cible est une référence eN ou un @\"texte\" de la page",
            )?;
            d.cible = Some(cible);
            d.fichiers = mots[1..].to_vec();
        }
        "telecharger" => {
            refuser_si(mots.len() != 1, "usage : ecran telecharger eN|@\"texte\"|URL [--vers DOSSIER]")?;
            let m = &mots[0];
            match Cible::depuis_mot(m) {
                Some(c @ (Cible::Ref { .. } | Cible::Texte { .. })) => d.cible = Some(c),
                _ => d.url = Some(m.clone()),
            }
        }
        "dialogue" => {
            d.accepter = Some(match mots.first().map(String::as_str) {
                Some("accepter") => true,
                Some("refuser") => false,
                _ => return Err("usage : ecran dialogue accepter|refuser [texte] [--stdin]".into()),
            });
            if mots.len() > 1 {
                d.texte = Some(mots[1..].join(" "));
            }
            refuser_si(d.texte.is_some() && d.texte_stdin, "texte en argument ET --stdin")?;
            refuser_si(
                d.accepter == Some(false) && (d.texte.is_some() || d.texte_stdin),
                "dialogue refuser : pas de texte",
            )?;
        }
        "attendre" => {
            refuser_si(d.quoi.is_none(), "attendre : --url MOTIF, --chargement ou --onglet MOTIF")?;
            refuser_si(!mots.is_empty(), "attendre : la durée maximale se donne par --max S")?;
            if d.delai_s.is_none() {
                d.delai_s = Some(60.0);
            }
        }
        "api" => analyser_api(&mut d, &mots)?,
        v => return Err(format!("verbe du navigateur non traduit : {v}")),
    }
    Ok(d)
}

/// Un numéro d'échange (`3`) ; un identifiant de capture a toujours un tiret, un nom au moins une lettre.
fn numero(m: &str) -> Option<usize> {
    m.parse::<usize>().ok().filter(|n| *n >= 1)
}

/// `ecran api capturer [NOM] | arreter | liste | voir [ID] [N] [--valeurs] | appeler [ID] N [--param K=V]… [--ecrire]
/// [--brut] | garder NOM [ID] N [--param K=V]… [--remplacer] | relancer NOM [--param K=V]… [--ecrire] [--brut] |
/// oublier NOM`.
fn analyser_api(d: &mut Demande, mots: &[String]) -> Result<(), String> {
    const USAGE: &str = "usage : ecran api capturer [NOM] [--site SITE]… | arreter | liste | voir [ID] [N] [--valeurs] | \
                         appeler [ID] N [--param NOM=VALEUR]… [--champ CHEMIN]… [--csv SPEC] [--vers CHEMIN] \
                         [--pour PARAM=PLAGE | --toutes-pages] [--ecrire] [--brut] [--rendre] | \
                         garder NOM [ID] N [--param NOM=VALEUR]… [--champ CHEMIN]… [--remplacer] | \
                         relancer NOM [les options d'appeler] [--comparer [--valeurs]] | oublier NOM | dossier [ID] | mcp";
    if let Some(x) = mots.first().filter(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    let quoi = match mots.first().map(String::as_str) {
        Some("arrêter") => "arreter",
        Some(q @ ("capturer" | "arreter" | "liste" | "voir" | "appeler" | "garder" | "relancer" | "oublier")) => q,
        // Le sous-verbe d'un lot (`surveiller`, `mcp`…) : à lui de lire le reste, options inconnues comprises.
        Some(autre) => {
            d.quoi = Some(autre.to_string());
            return match crate::api::analyser(autre, &mots[1..], d) {
                Some(r) => r.and_then(|()| crate::api::valider(d)),
                None => Err(format!("{USAGE}{} — `ecran aide api`", crate::api::usage_en_plus())),
            };
        }
        None => return Err(format!("{USAGE}{} — `ecran aide api`", crate::api::usage_en_plus())),
    };
    let reste = &mots[1..];
    if let Some(x) = reste.iter().find(|m| m.starts_with("--")) {
        return Err(format!("option non reconnue pour api : {x}"));
    }
    // Un nom de capture ou d'appel gardé.
    let nom = |n: &String, quoi: &str| {
        if ecran_commun::api::nom_valide(n) {
            Ok(Some(n.clone()))
        } else {
            Err(format!("api {quoi} NOM : {}", ecran_commun::api::NOM_ILLISIBLE))
        }
    };
    match quoi {
        "capturer" => {
            if reste.len() > 1 {
                return Err("api capturer [NOM] : un seul nom".into());
            }
            if let Some(n) = reste.first() {
                d.nom = nom(n, quoi)?;
            }
        }
        "garder" => match reste {
            [n, x] => {
                d.nom = nom(n, quoi)?;
                d.numero = Some(numero(x).ok_or_else(|| format!("api garder NOM N : « {x} » n'est pas un numéro d'échange"))?);
            }
            [n, c, x] => {
                d.nom = nom(n, quoi)?;
                d.capture = Some(c.clone());
                d.numero = Some(numero(x).ok_or_else(|| format!("api garder NOM ID N : « {x} » n'est pas un numéro d'échange"))?);
            }
            _ => {
                return Err("api garder NOM [ID] N [--param NOM=VALEUR]… [--remplacer] : le numéro vient de `ecran api voir`".into())
            }
        },
        "relancer" | "oublier" => match reste {
            [n] => d.nom = nom(n, quoi)?,
            _ => return Err(format!("api {quoi} NOM : un seul nom, celui de l'appel gardé (`ecran api liste`)")),
        },
        "arreter" | "liste" => {
            if !reste.is_empty() {
                return Err(format!("api {quoi} : aucun argument"));
            }
        }
        "voir" => match reste {
            [] => {}
            [a] => match numero(a) {
                Some(n) => d.numero = Some(n),
                None => d.capture = Some(a.clone()),
            },
            [a, b] => {
                d.capture = Some(a.clone());
                d.numero = Some(numero(b).ok_or_else(|| format!("api voir ID N : « {b} » n'est pas un numéro d'échange"))?);
            }
            _ => return Err("api voir [ID] [N]".into()),
        },
        _ => match reste {
            [a] => d.numero = Some(numero(a).ok_or_else(|| format!("api appeler [ID] N : « {a} » n'est pas un numéro d'échange"))?),
            [a, b] => {
                d.capture = Some(a.clone());
                d.numero = Some(numero(b).ok_or_else(|| format!("api appeler ID N : « {b} » n'est pas un numéro d'échange"))?);
            }
            _ => return Err("api appeler [ID] N [--param NOM=VALEUR]… [--ecrire] [--brut] : le numéro vient de `ecran api voir`".into()),
        },
    }
    let rejoue = matches!(quoi, "appeler" | "relancer");
    if !rejoue && quoi != "garder" && !d.parametres.is_empty() {
        return Err("--param va avec `api appeler`, `api garder` et `api relancer`".into());
    }
    if !rejoue && (d.ecrire || d.brut) {
        return Err("--ecrire et --brut vont avec `api appeler` et `api relancer` (--ecrire ne se garde pas)".into());
    }
    if quoi != "voir" && d.valeurs && !(quoi == "relancer" && d.comparer) {
        return Err("--valeurs va avec `api voir` (et `api relancer NOM --comparer`)".into());
    }
    if quoi != "garder" && d.remplacer {
        return Err("--remplacer va avec `api garder`".into());
    }
    if d.brut && d.json {
        return Err("--brut ou --json, pas les deux".into());
    }
    d.quoi = Some(quoi.to_string());
    crate::api::valider(d)
}

/// Ce verbe agit-il (réservation, cadre) ? Les lectures ne réservent rien.
pub fn agit(d: &Demande) -> bool {
    match d.verbe.as_str() {
        "page" | "onglets" | "attendre" => false,
        "navigateur" => d.quoi.as_deref() != Some("liste"),
        // Capturer, arrêter, lister, voir, garder, oublier : rien n'est envoyé au site ni à l'écran ; `appeler` et
        // `relancer` envoient une requête (et `relancer` peut ouvrir un onglet).
        "api" => matches!(d.quoi.as_deref(), Some("appeler" | "relancer")),
        _ => true,
    }
}

/// Le corps de `POST /navigateur` (le verbe du service : `navigateur liste` → `navigateurs`, `fermer` → `fermer`).
pub fn corps(d: &Demande, agent: &str, etat: &Path) -> Value {
    let verbe = match (d.verbe.as_str(), d.quoi.as_deref()) {
        ("navigateur", Some("liste")) => "navigateurs",
        ("navigateur", Some("fermer")) => "fermer",
        (v, _) => v,
    };
    let absolu = |f: &String| {
        let p = Path::new(f);
        if p.is_absolute() {
            f.clone()
        } else {
            std::env::current_dir()
                .map(|c| c.join(p).to_string_lossy().to_string())
                .unwrap_or_else(|_| f.clone())
        }
    };
    json!({
        "verbe": verbe, "lecteur": agent, "etat": etat.to_string_lossy(), "delai_s": d.delai_s,
        "navigateur": d.navigateur, "onglet": d.onglet, "url": d.url, "nouveau": d.nouveau, "cible": d.cible,
        "fichiers": d.fichiers.iter().map(absolu).collect::<Vec<_>>(), "accepter": d.accepter, "texte": d.texte,
        "vers": d.vers.as_ref().map(absolu), "quoi": d.quoi, "motif": d.motif,
        "nom": d.nom, "capture": d.capture, "numero": d.numero, "parametres": d.parametres, "ecrire": d.ecrire,
        "valeurs": d.valeurs, "remplacer": d.remplacer,
        "sites": d.sites, "champs": d.champs, "csv": d.csv, "pour": d.pour, "toutes_pages": d.toutes_pages,
        "max_pages": d.max_pages, "pause_s": d.pause_s, "liste": d.liste, "comparer": d.comparer, "rendre": d.rendre,
        "reprendre": d.reprendre, "sans_valeurs": d.sans_valeurs,
    })
}

/// Appelle `POST /navigateur` : l'enveloppe, et le corps brut (pour `--json` : il porte aussi `donnees`).
fn appeler(port: u16, corps: &Value, delai_s: Option<f64>, verbe: &str) -> (Enveloppe, Option<Value>) {
    let delai = Duration::from_secs_f64(delai_s.unwrap_or(DELAI_DEFAUT).clamp(0.1, 600.0)) + MARGE;
    let r = match client::poster(port, "/navigateur", corps.to_string().as_bytes(), delai) {
        Ok(r) => r,
        Err(m) => {
            let parti = !(m.starts_with("service injoignable") || m.starts_with("envoi au service impossible"));
            let mut e = Enveloppe::usage(
                verbe,
                if parti {
                    format!("{m} : effet inconnu")
                } else {
                    format!("{m} : rien n'est parti")
                },
            );
            if parti {
                e.livraison = ecran_commun::Livraison::PeutEtreEnvoye;
                e.effet = ecran_commun::Effet::EnvoyeNonVerifie;
                e.code_sortie = Code::Introuvable;
            }
            e.suite = Some(format!(
                "le service ecran écoute-t-il sur 127.0.0.1:{port} ? (PILOTE_REGARD_PORT pour un autre port)"
            ));
            return (e, None);
        }
    };
    let brut: Option<Value> = serde_json::from_slice(&r.corps).ok();
    match serde_json::from_slice::<Enveloppe>(&r.corps) {
        Ok(e) if !e.geste.is_empty() => (e, brut),
        _ if r.code == 404 => {
            let mut e = Enveloppe::usage(
                verbe,
                format!("le service sur le port {port} ne connaît pas /navigateur (service plus ancien ?) : rien n'est parti"),
            );
            e.suite = Some("PILOTE_REGARD_PORT doit viser ecran-service".into());
            (e, None)
        }
        _ => (crate::agir::reponse_illisible(verbe, r.code), None),
    }
}

/// Imprime : le texte de l'enveloppe, ou en `--json` le corps du service tel quel (enveloppe + `donnees`).
fn imprimer(e: &Enveloppe, brut: Option<&Value>, json: bool) -> i32 {
    match (json, brut) {
        (true, Some(v)) => {
            println!("{v}");
            i32::from(e.code_sortie.valeur())
        }
        _ => rendre(e, json),
    }
}

fn lire_stdin() -> Result<String, String> {
    let entree = std::io::stdin();
    if entree.is_terminal() {
        return Err("--stdin attend le texte sur l'entrée standard (tube), pas un terminal".into());
    }
    let mut s = String::new();
    entree
        .lock()
        .take(4097)
        .read_to_string(&mut s)
        .map_err(|e| format!("entrée standard illisible ({e})"))?;
    if s.len() > 4096 {
        return Err("texte de dialogue trop long (4 096 octets au plus)".into());
    }
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    Ok(s)
}

/// Réserve l'écran (ou refuse) avant un verbe qui agit ; rend le verrou à tenir pendant le geste, ou l'enveloppe du
/// refus (rien n'est imprimé ici). Comme dans le service, un refus est rendu sous la forme de sa réponse complète,
/// aussitôt rendue : la taille de l'enveloppe ne pèse pas.
#[allow(clippy::result_large_err)]
fn reserver(etat: &Etat, agent: &str, port: u16, verbe: &str) -> Result<pilote::Verrou, Enveloppe> {
    let affichage = match controler_service(port) {
        Ok(a) if etat.est_reel() => a,
        Ok(_) => None,
        Err(m) => {
            let mut e = Enveloppe::usage(verbe, m);
            e.suite = Some("le service ecran tourne-t-il ? pour un banc : PILOTE_ETAT vers le dossier du banc".into());
            return Err(e);
        }
    };
    pilote::preparer_action(etat, agent, affichage.as_deref()).map_err(|r| enveloppe_refus(verbe, r))
}

/// Le port du service, et le texte de `dialogue accepter --stdin` lu ; sinon l'enveloppe du refus.
#[allow(clippy::result_large_err)]
fn preparer(d: &mut Demande) -> Result<u16, Enveloppe> {
    let port = identite::port_service().map_err(|m| Enveloppe::usage(&d.verbe, m))?;
    if d.texte_stdin {
        d.texte = Some(lire_stdin().map_err(|m| Enveloppe::usage(&d.verbe, m))?);
    }
    Ok(port)
}

/// Le tout : un sous-verbe local d'`ecran api` (`crate::api::executer_local`), `navigateur ouvrir` (qui imprime
/// lui-même), sinon [`executer_sans_imprimer`] puis l'impression (`--brut` : la réponse du site seule sur la sortie).
pub fn executer(mut d: Demande) -> i32 {
    // Relecture du lot L9 : un agent en ligne ne reçoit pas les valeurs des sites personnels (le service refuse, et
    // l'astuce propose `--vers`). Posé ici, sur la ligne tapée — une série la passe à chacun de ses appels ; les
    // relances internes (surveillances, MCP, `proposer`) ont leurs propres règles.
    d.sans_valeurs = crate::api::sans_valeurs(&d);
    if d.verbe == "api" {
        if let Some(code) = crate::api::executer_local(&d) {
            return code;
        }
        // Une écriture tapée par un agent ne part pas : elle se propose (`ecran api proposer`).
        if let Some(e) = crate::api::refus_d_ecriture(&d) {
            return rendre(&e, d.json);
        }
    }
    let json = d.json;
    if d.verbe == "navigateur" && d.quoi.as_deref() == Some("ouvrir") {
        let port = match preparer(&mut d) {
            Ok(p) => p,
            Err(e) => return rendre(&e, json),
        };
        let (etat, agent) = (Etat::depuis_env(), identite::agent_courant());
        let verrou = match reserver(&etat, &agent, port, &d.verbe) {
            Ok(v) => v,
            Err(e) => return rendre(&e, json),
        };
        let code = ouvrir(&d, &etat, &agent, port);
        drop(verrou);
        return code;
    }
    let brut_seul = d.brut;
    let (e, brut, code) = executer_sans_imprimer(d);
    let imprime = if let Some(s) = crate::api::sortie::seule(brut.as_ref()) {
        crate::api::sortie::imprimer(&e, s) // lot L3 : valeurs ou CSV seuls sur la sortie, compte rendu sur l'erreur
    } else if brut_seul {
        imprimer_brut(&e, brut.as_ref())
    } else {
        imprimer(&e, brut.as_ref(), json)
    };
    // L'impression rend le code de l'enveloppe, sauf si elle a échoué (réponse binaire illisible, sortie fermée).
    if imprime == i32::from(e.code_sortie.valeur()) {
        code
    } else {
        imprime
    }
}

/// Une commande du navigateur (hors `navigateur ouvrir`) SANS rien imprimer : réservation si elle agit,
/// `POST /navigateur`, puis pour `api` les crochets `apres` des lots et `--rendre`. Rend l'enveloppe, le corps du
/// service (`--json` : il porte aussi `donnees`) et le code de sortie (celui d'un crochet, sinon celui de
/// l'enveloppe). Les lots s'en servent par `crate::api::appel_interne`.
pub fn executer_sans_imprimer(mut d: Demande) -> (Enveloppe, Option<Value>, i32) {
    let fin = |e: Enveloppe, brut: Option<Value>, code: Option<i32>| {
        let c = code.unwrap_or_else(|| i32::from(e.code_sortie.valeur()));
        (e, brut, c)
    };
    let port = match preparer(&mut d) {
        Ok(p) => p,
        Err(e) => return fin(e, None, None),
    };
    let verbe = d.verbe.clone();
    let etat = Etat::depuis_env();
    let agent = identite::agent_courant();
    if !agit(&d) {
        let (mut e, mut brut) = appeler(port, &corps(&d, &agent, &identite::dossier_etat()), d.delai_s, &verbe);
        // `arreter`, `garder`, `oublier`… n'agissent pas, mais un lot peut avoir à faire après eux (dossier lisible).
        let code = if verbe == "api" {
            crate::api::apres(&d, &mut e, &mut brut)
        } else {
            None
        };
        return fin(e, brut, code);
    }
    // `--rendre` : la réservation était-elle libre AVANT la commande ? Relevé avant de réserver.
    let libre_avant = d.rendre && pilote::pilote_en_cours(&etat).is_none();
    let depuis = pilote::secondes(SystemTime::now());
    let mut code = None;
    let (mut e, mut brut, verrou) = match reserver(&etat, &agent, port, &verbe) {
        Ok(v) => {
            let (mut e, mut brut) = appeler(port, &corps(&d, &agent, &identite::dossier_etat()), d.delai_s, &verbe);
            if verbe == "navigateur" && e.ok() {
                apres_fermeture(&etat, brut.as_ref());
            }
            if verbe == "api" {
                code = crate::api::apres(&d, &mut e, &mut brut);
            }
            (e, brut, Some(v))
        }
        // Refusé : une réservation implicite a pu être posée avant le refus (cadre indisponible) ; `--rendre` la rend
        // aussi, sous le verrou.
        Err(e) => {
            let verrou = if libre_avant {
                pilote::verrouiller(&etat, Duration::from_secs(2)).ok()
            } else {
                None
            };
            (e, None, verrou)
        }
    };
    // `--rendre` : l'onglet qu'une relance a ouvert est refermé AVANT de rendre l'écran (verrou tenu, au nom de l'agent
    // qui tient la réservation), quel que soit le verdict, comme le MCP (une session perdue : `api connexion`).
    if verrou.is_some() {
        let dossier = identite::dossier_etat();
        let fermer = |v: &str, a: &[String]| match analyser(v, a) {
            Ok(x) => appeler(port, &corps(&x, &agent, &dossier), None, v),
            Err(m) => (Enveloppe::usage(v, m), None),
        };
        if let Some(p) = crate::api::refermer_onglet_ouvert(&d, brut.as_ref(), fermer) {
            if let Some(a) = brut.as_mut().and_then(|b| b.get_mut("preuves")).and_then(Value::as_array_mut) {
                a.extend(serde_json::to_value(&p).ok());
            }
            e.preuves.push(p);
        }
    }
    let rendu = match (&verrou, d.rendre) {
        (Some(_), true) => Some(crate::api::rendre(&etat, &agent, libre_avant, depuis, &d)),
        _ => None,
    };
    drop(verrou);
    if let Some(r) = rendu {
        crate::api::dire_rendu(&etat, r, &mut e, &mut brut);
    }
    fin(e, brut, code)
}

/// `api appeler|relancer --brut` : sur la sortie, la réponse du site et rien d'autre (une réponse binaire est
/// décodée) ; le compte rendu (statut, durée, refus) part sur l'erreur. Le code de sortie reste celui de l'enveloppe.
/// Un verdict autre que conforme (lot L1 : une page de connexion, une forme changée…) : RIEN sur la sortie (un
/// `| jq` ne lit jamais une page de connexion), le compte rendu sur l'erreur, code 2.
fn imprimer_brut(e: &Enveloppe, brut: Option<&Value>) -> i32 {
    use std::io::Write;
    let texte = ecran_commun::forme::texte(&Enveloppe { lu: None, ..e.clone() });
    eprintln!("{texte}");
    let d = brut.and_then(|v| v.get("donnees"));
    let conforme = d.and_then(|d| d["verdict"].as_str()).is_none_or(|v| v == "conforme");
    if !conforme {
        return i32::from(e.code_sortie.valeur()).max(2);
    }
    if let Some(corps) = d.and_then(|d| d["corps"].as_str()) {
        let octets = if d.and_then(|d| d["base64"].as_bool()) == Some(true) {
            match base64_decoder(corps) {
                Some(b) => b,
                None => {
                    eprintln!("✗ réponse binaire illisible (base64)");
                    return 1;
                }
            }
        } else {
            corps.as_bytes().to_vec()
        };
        let mut sortie = std::io::stdout().lock();
        if sortie.write_all(&octets).and_then(|_| sortie.flush()).is_err() {
            return 1;
        }
    }
    i32::from(e.code_sortie.valeur())
}

fn base64_decoder(s: &str) -> Option<Vec<u8>> {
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
    let propre: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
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

// ---------------------------------------------------------------------------------------------------------------
// Le registre (écrit ici, lu par le service).

/// Date de naissance d'un processus vivant (champ 22 de `/proc/PID/stat`).
fn naissance(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let c: Vec<&str> = s[s.rfind(')')? + 1..].split_whitespace().collect();
    if matches!(c.first(), Some(&"Z") | Some(&"X")) {
        return None;
    }
    c.get(19)?.parse().ok()
}

fn lire_registre(etat: &Etat) -> Vec<Value> {
    std::fs::read(etat.chemin(REGISTRE))
        .ok()
        .and_then(|o| serde_json::from_slice::<Value>(&o).ok())
        .and_then(|v| v["navigateurs"].as_array().cloned())
        .unwrap_or_default()
}

/// Une entrée vit-elle encore (même pid, même naissance) ?
fn entree_vivante(e: &Value) -> bool {
    match (e["pid"].as_u64(), e["debut"].as_u64()) {
        (Some(pid), Some(debut)) => naissance(pid as u32) == Some(debut),
        _ => false,
    }
}

/// Réécrit le registre (entrées mortes retirées), de façon atomique, lisible par son seul propriétaire.
fn ecrire_registre(etat: &Etat, mut entrees: Vec<Value>) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    entrees.retain(entree_vivante);
    let fin = etat.chemin(REGISTRE);
    let tmp = etat.chemin(&format!("{REGISTRE}.{}.tmp", std::process::id()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(json!({"navigateurs": entrees}).to_string().as_bytes())?;
    }
    std::fs::rename(&tmp, &fin)
}

/// `ecran lancer <navigateur> … --user-data-dir=DOSSIER --remote-debugging-port=N` (la forme de la recette des
/// impôts et de `outils/README.md`) : le navigateur que `lancer` vient d'ouvrir est inscrit au registre, comme celui de
/// `navigateur ouvrir` — il est D'AGENT par sa provenance (décision 1 du 12/11), dans un banc comme sur le poste, sans
/// dépendre de la seule unité systemd. `None` : la ligne ne lance pas un navigateur à port de débogage et profil.
///
/// Garde : seul un processus NÉ APRÈS le début de cette commande est inscrit. Si le lanceur a passé la main à un
/// navigateur déjà ouvert sur ce profil (celui de l'utilisateur, peut-être), rien n'est inscrit : sa provenance reste jugée
/// telle qu'elle était.
///
/// Garde (relecture du 12/11, « provenance trompée ») : si le port répondait DÉJÀ avant le lancement
/// (`port_deja_tenu`, relevé par l'appelant), rien n'est inscrit — un navigateur déjà ouvert (celui de l'utilisateur) le
/// tient, et le nouveau ne peut pas l'ouvrir ; et le processus inscrit doit TENIR la prise d'écoute de ce port.
pub fn inscrire_lance(
    etat: &Etat,
    agent: &str,
    args: &[String],
    unite: Option<&str>,
    attente: Duration,
    port_deja_tenu: bool,
) -> Option<Result<u16, String>> {
    let port = port_demande(args)?;
    let dossier = args.iter().find_map(|a| a.strip_prefix("--user-data-dir=")).map(PathBuf::from)?;
    if port_deja_tenu {
        return Some(Err(format!(
            "le port de débogage {port} était déjà tenu avant le lancement (un navigateur déjà ouvert) : ce navigateur \
             n'est pas inscrit au registre, sa provenance reste jugée telle qu'elle était — `ecran navigateur liste`"
        )));
    }
    let moi = naissance(std::process::id()).unwrap_or(u64::MAX);
    let fin = Instant::now() + attente;
    let pid = loop {
        if let Some(p) = pid_du_profil(&dossier).filter(|p| port_du_pid(*p) == Some(port)) {
            if ecran_commun::prises::ecoute_sur(Path::new("/proc"), p, port) {
                break p;
            }
        }
        if Instant::now() >= fin {
            return Some(Err(format!(
                "navigateur lancé, mais aucun processus de son profil ({}) n'écoute sur le port {port} : non inscrit au registre",
                dossier.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let debut = naissance(pid).unwrap_or(0);
    if debut < moi {
        return Some(Err(format!(
            "le profil {} était déjà ouvert (processus {pid}) : ce navigateur n'est pas inscrit au registre",
            dossier.display()
        )));
    }
    let telechargements = if etat.est_reel() {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join("Téléchargements/pilote-ecran")
    } else {
        etat.chemin("telechargements")
    };
    let mut entrees = lire_registre(etat);
    entrees.retain(|e| e["port"].as_u64() != Some(u64::from(port)));
    entrees.push(json!({
        "port": port, "pid": pid, "debut": debut, "profil": "lancer",
        "dossier": dossier.to_string_lossy(), "telechargements": telechargements.to_string_lossy(), "par": agent,
        "ts": pilote::secondes(SystemTime::now()), "unite": unite.map(|u| json!(u)).unwrap_or(Value::Null),
    }));
    match ecrire_registre(etat, entrees) {
        Ok(()) => Some(Ok(port)),
        Err(err) => Some(Err(format!("registre des navigateurs impossible à écrire ({err})"))),
    }
}

/// La fenêtre d'un navigateur qui vient de s'ouvrir est d'abord lue par AT-SPI (elle vient de naître), puis par
/// DevTools dès que le service a rattaché sa page ; et tant que le modèle n'a pas relu la fenêtre APRÈS son
/// agrandissement, le contenu de la page y figure deux fois (les éléments AT-SPI, à leur ancienne place, et ceux de
/// DevTools). Un `eN` lu à ce moment-là mourait une seconde plus tard (« e26 introuvable », tâche d'agent du 12/11).
/// On attend donc, borné, que la page soit lue par DevTools ET qu'aucun élément AT-SPI ne double un élément DevTools
/// (même rôle, même nom) : le premier `ecran regard` de l'agent donne alors des références qui durent. Faux = pas vu
/// dans le délai (l'ouverture reste un succès : la page est lue).
pub fn attendre_lecture_devtools(port_service: u16, titre: &str, delai: Duration) -> bool {
    if titre.trim().is_empty() {
        return false;
    }
    let chemin = client::requete("/carte", &[("fenetre", titre)]);
    let fin = Instant::now() + delai;
    loop {
        let carte = client::obtenir(port_service, &chemin, Duration::from_secs(2))
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r.corps).ok())
            .unwrap_or(Value::Null);
        if carte["fenetres"].as_array().is_some_and(|f| f.iter().any(page_lue_sans_doublon)) {
            return true;
        }
        if Instant::now() >= fin {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Une fenêtre de la carte : lue par DevTools, et sans élément AT-SPI qui double un élément DevTools nommé.
pub fn page_lue_sans_doublon(fenetre: &Value) -> bool {
    let Some(els) = fenetre["elements"].as_array() else {
        return false;
    };
    let cle = |e: &Value| e["cle_source"].as_str().unwrap_or("").to_string();
    let nomme = |e: &Value| {
        let nom = e["nom"].as_str().unwrap_or("").trim().to_string();
        (!nom.is_empty()).then(|| (e["role"].as_str().unwrap_or("").to_string(), nom))
    };
    let de_devtools: std::collections::HashSet<(String, String)> =
        els.iter().filter(|e| cle(e).starts_with("devtools")).filter_map(nomme).collect();
    els.iter().any(|e| cle(e).starts_with("devtools"))
        && !els.iter().any(|e| cle(e).starts_with(':') && nomme(e).is_some_and(|k| de_devtools.contains(&k)))
}

/// Après `navigateur fermer` : l'entrée quitte le registre ; un profil JETABLE créé par nous est effacé.
fn apres_fermeture(etat: &Etat, brut: Option<&Value>) {
    let Some(d) = brut.and_then(|v| v.get("donnees")) else {
        return;
    };
    let port = d["port"].as_u64();
    let restants: Vec<Value> = lire_registre(etat)
        .into_iter()
        .filter(|e| e["port"].as_u64() != port)
        .collect();
    let _ = ecrire_registre(etat, restants);
    if d["profil"].as_str() == Some("jetable") {
        if let Some(dossier) = d["dossier"].as_str().map(PathBuf::from) {
            // Seulement un dossier que `ouvrir` a créé : `…/navigateurs/jetable-<epoch>` sous notre racine.
            let racine = racine_profils(etat);
            let nom = dossier.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if dossier.parent() == Some(racine.as_path()) && nom.starts_with("jetable-") {
                let _ = std::fs::remove_dir_all(&dossier);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ouvrir.

/// Où vivent les profils que `ecran` crée : sous le dossier d'état en essai (le banc l'efface), sinon dans le cache
/// de l'utilisateur (jamais en mémoire vive : un profil pèse des dizaines de Mo).
fn racine_profils(etat: &Etat) -> PathBuf {
    if etat.est_reel() {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".cache/pilote-ecran/navigateurs")
    } else {
        etat.chemin("navigateurs")
    }
}

/// Le dossier d'un profil. `pilote` sur le poste : le profil historique du Chrome pilote
/// (`~/.local/share/pilote-chrome`, où l'utilisateur fait travailler les agents) ; jamais lui dans un banc.
pub fn dossier_profil(profil: &str, reel: bool, racine: &Path, home: &str, epoch: u64) -> PathBuf {
    match profil {
        "jetable" => racine.join(format!("jetable-{epoch}")),
        "pilote" if reel => PathBuf::from(home).join(".local/share/pilote-chrome"),
        nom if reel => PathBuf::from(home).join(format!(".local/share/pilote-chrome-{nom}")),
        nom => racine.join(nom),
    }
}

/// La plage de ports où lancer : `ECRAN_PORTS_NAVIGATEUR=A-B` (ou une liste à virgules) ; sur le poste, à défaut,
/// 9225-9229 ; en essai elle doit être donnée, et jamais 9222-9229 (les navigateurs du poste).
pub fn plage_de_ports(var: Option<&str>, essai: bool) -> Result<Vec<u16>, String> {
    let mut v: Vec<u16> = vec![];
    match var.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            for morceau in s.split(',') {
                let m = morceau.trim();
                let (a, b) = match m.split_once('-') {
                    Some((a, b)) => (a.trim().parse::<u16>(), b.trim().parse::<u16>()),
                    None => (m.parse::<u16>(), m.parse::<u16>()),
                };
                match (a, b) {
                    (Ok(a), Ok(b)) if a >= 1024 && a <= b && b - a < 200 => v.extend(a..=b),
                    _ => return Err(format!("ECRAN_PORTS_NAVIGATEUR illisible : « {s} » (ex. 9415-9419)")),
                }
            }
        }
        None if essai => {
            return Err("essai : donne la plage de ports du navigateur (ECRAN_PORTS_NAVIGATEUR=9415-9419) ; jamais 9222-9229".into())
        }
        None => v.extend(PLAGE_POSTE.0..=PLAGE_POSTE.1),
    }
    if essai && v.iter().any(|p| (9222..=9229).contains(p)) {
        return Err("essai : les ports 9222-9229 sont ceux des navigateurs du poste — rien n'est lancé".into());
    }
    Ok(v)
}

/// Le port de `--remote-debugging-port=N` d'une ligne de lancement.
pub fn port_demande(args: &[String]) -> Option<u16> {
    args.iter()
        .find_map(|a| a.strip_prefix("--remote-debugging-port=").and_then(|v| v.parse::<u16>().ok()))
}

pub fn port_libre(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(300),
    )
    .is_err()
}

/// Le processus principal du navigateur d'un profil : le lien `SingletonLock` du profil dit « hôte-PID ».
fn pid_du_profil(dossier: &Path) -> Option<u32> {
    let cible = std::fs::read_link(dossier.join("SingletonLock")).ok()?;
    let pid: u32 = cible.to_string_lossy().rsplit('-').next()?.parse().ok()?;
    naissance(pid).map(|_| pid)
}

/// Le port de débogage dans la ligne de commande d'un processus.
fn port_du_pid(pid: u32) -> Option<u16> {
    port_de_la_ligne(&std::fs::read(format!("/proc/{pid}/cmdline")).ok()?)
}

/// Le port de `--remote-debugging-port=N` dans une ligne `/proc/PID/cmdline` : arguments séparés par NUL, ou — Chrome
/// réécrit son titre de processus — par des espaces.
pub fn port_de_la_ligne(ligne: &[u8]) -> Option<u16> {
    ligne
        .split(|b| *b == 0 || b.is_ascii_whitespace())
        .find_map(|a| {
            String::from_utf8_lossy(a)
                .strip_prefix("--remote-debugging-port=")
                .and_then(|v| v.trim().parse().ok())
        })
}

/// Les arguments de Chrome pour le navigateur de l'agent. Fenêtre VISIBLE (jamais `--headless`), accessibilité
/// forcée (lecture en aveugle), port de débogage lié à la boucle locale ; rien qui maquille l'automatisation.
pub fn arguments_chrome(dossier: &Path, port: u16, url: Option<&str>, essai: bool) -> Vec<String> {
    let mut a = vec![
        format!("--user-data-dir={}", dossier.display()),
        format!("--remote-debugging-port={port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        "--force-renderer-accessibility".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--new-window".to_string(),
    ];
    if essai {
        // Un banc n'a ni carte graphique ni trousseau, et ne doit rien demander au réseau.
        for x in [
            "--disable-gpu",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--password-store=basic",
            "--window-position=40,40",
            "--window-size=1500,1300",
        ] {
            a.push(x.to_string());
        }
    }
    a.push(url.unwrap_or("about:blank").to_string());
    a
}

fn chrome() -> Result<String, String> {
    if let Some(c) = std::env::var("ECRAN_CHROME").ok().filter(|s| !s.trim().is_empty()) {
        return Ok(c);
    }
    for c in ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"] {
        if Path::new(c).exists() {
            return Ok(c.to_string());
        }
    }
    Err("ni google-chrome ni chromium trouvés (ECRAN_CHROME pour un autre chemin)".into())
}

fn echec(d: &Demande, etat: &Etat, agent: &str, code: Code, m: impl Into<String>, suite: Option<&str>) -> i32 {
    let mut e = Enveloppe::usage("navigateur", m);
    e.code_sortie = code;
    if code != Code::Usage {
        e.effet = ecran_commun::Effet::SansEffetProbable;
    }
    e.suite = suite.map(String::from);
    pilote::journaliser(etat, agent, "navigateur", &args_journal(d), i32::from(code.valeur()), "");
    rendre(&e, d.json)
}

fn args_journal(d: &Demande) -> Vec<String> {
    let mut a = vec![d.quoi.clone().unwrap_or_default()];
    a.extend(d.url.clone());
    a.extend(d.profil.as_ref().map(|p| format!("--profil={p}")));
    a
}

/// `ecran navigateur ouvrir [URL] [--profil …]` : réutilise le navigateur d'agent de ce profil s'il tourne, sinon le
/// lance (fenêtre visible), l'inscrit au registre, attend que le service lise sa page, et rend l'enveloppe.
fn ouvrir(d: &Demande, etat: &Etat, agent: &str, port_service: u16) -> i32 {
    let essai = !etat.est_reel();
    let profil = d.profil.clone().unwrap_or_else(|| if essai { "jetable".into() } else { "pilote".into() });
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let racine = racine_profils(etat);
    let epoch = pilote::secondes(SystemTime::now()) as u64;
    let dossier = dossier_profil(&profil, !essai, &racine, &home, epoch);
    let delai = d.delai_s.unwrap_or(30.0).clamp(5.0, 120.0);
    let etat_dossier = identite::dossier_etat();
    let au_service = |verbe: &str, quoi: Option<&str>, navigateur: u16, url: Option<&str>, delai_s: f64| {
        appeler(
            port_service,
            &json!({"verbe": verbe, "lecteur": agent, "etat": etat_dossier.to_string_lossy(), "delai_s": delai_s,
                    "navigateur": navigateur.to_string(), "quoi": quoi, "url": url, "sans_valeurs": d.sans_valeurs}),
            Some(delai_s),
            "navigateur",
        )
    };

    // 1. Ce profil est-il déjà ouvert ? On le réutilise s'il est d'agent ; jamais deux Chrome sur un même profil.
    if let Some(pid) = pid_du_profil(&dossier) {
        let Some(port) = port_du_pid(pid) else {
            return echec(d, etat, agent, Code::Introuvable,
                format!("le profil « {profil} » est déjà ouvert par un Chrome SANS port de débogage (processus {pid}) : il ne peut pas être piloté, et un second Chrome sur le même profil lui passerait la main — rien n'est lancé"),
                Some("ferme ce Chrome, ou choisis un autre profil (`--profil jetable`)"));
        };
        let (liste, brut) = au_service("navigateurs", None, port, None, 10.0);
        let d_agent = brut
            .as_ref()
            .and_then(|v| v["donnees"]["navigateurs"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .find(|n| n["port"].as_u64() == Some(u64::from(port)))
            .map(|n| n["d_agent"] == json!(true));
        match d_agent {
            Some(true) => {}
            Some(false) => {
                return echec(d, etat, agent, Code::Usage,
                    format!("le profil « {profil} » est ouvert dans un navigateur de l'utilisateur (port {port}, processus {pid}) : lecture seule — rien n'est lancé ni envoyé (règle 4)"),
                    Some("`--profil jetable` pour un navigateur à toi"))
            }
            None => {
                return echec(d, etat, agent, Code::Introuvable,
                    format!("le profil « {profil} » est déjà ouvert (port {port}, processus {pid}) mais le service ne le lit pas ({}) — rien n'est lancé", liste.resume),
                    Some("`ecran navigateur liste` ; le port est-il dans la plage scrutée (REGARD_CDP_PORTS) ?"))
            }
        }
        // Réutilisé : l'adresse demandée s'ouvre dans un nouvel onglet (on n'écrase pas le travail en cours).
        let (mut e, brut) = match &d.url {
            Some(u) => au_service("onglet", Some("nouveau"), port, Some(u), delai),
            None => au_service("page", None, port, None, 10.0),
        };
        e.geste = "navigateur".into();
        if e.ok() {
            e.resume = format!("navigateur déjà ouvert, réutilisé (profil {profil}, port {port}) — {}", e.resume);
        }
        pilote::journaliser(etat, agent, "navigateur", &args_journal(d), i32::from(e.code_sortie.valeur()), "");
        return imprimer(&e, brut.as_ref(), d.json);
    }

    // 2. Le lancer. Port : `--port`, sinon le premier libre de la plage (le profil pilote garde 9222 s'il est libre).
    let binaire = match chrome() {
        Ok(b) => b,
        Err(m) => return echec(d, etat, agent, Code::Usage, m, None),
    };
    let mut plage = match plage_de_ports(std::env::var("ECRAN_PORTS_NAVIGATEUR").ok().as_deref(), essai) {
        Ok(p) => p,
        Err(m) => return echec(d, etat, agent, Code::Usage, m, None),
    };
    if !essai && profil == "pilote" && std::env::var("ECRAN_PORTS_NAVIGATEUR").is_err() {
        plage.insert(0, 9222);
    }
    let registre = lire_registre(etat);
    let pris_au_registre =
        |p: u16| registre.iter().any(|e| e["port"].as_u64() == Some(u64::from(p)) && entree_vivante(e));
    let port = match d.port {
        Some(p) if essai && !plage.contains(&p) => {
            return echec(d, etat, agent, Code::Usage, format!("essai : le port {p} n'est pas dans la plage attribuée (ECRAN_PORTS_NAVIGATEUR)"), None)
        }
        Some(p) if !port_libre(p) || pris_au_registre(p) => {
            return echec(d, etat, agent, Code::Introuvable, format!("le port {p} est déjà pris — rien n'est lancé"), Some("`ecran navigateur liste`, ou laisse `ecran` choisir le port"))
        }
        Some(p) => p,
        None => match plage.iter().copied().find(|p| port_libre(*p) && !pris_au_registre(*p)) {
            Some(p) => p,
            None => {
                return echec(d, etat, agent, Code::Introuvable,
                    format!("aucun port libre dans la plage {}-{} — rien n'est lancé", plage.first().copied().unwrap_or(0), plage.last().copied().unwrap_or(0)),
                    Some("`ecran navigateur liste` puis `ecran navigateur fermer PORT` pour en libérer un"))
            }
        },
    };
    let telechargements = if essai {
        etat.chemin("telechargements")
    } else {
        PathBuf::from(&home).join("Téléchargements/pilote-ecran")
    };
    for dir in [&dossier, &telechargements] {
        if let Err(err) = std::fs::create_dir_all(dir) {
            return echec(d, etat, agent, Code::Usage, format!("dossier {} impossible à créer ({err})", dir.display()), None);
        }
    }
    let Some(affichage) = crate::agir::affichage_du_service(port_service) else {
        return echec(d, etat, agent, Code::Usage, "affichage du service inconnu (`/sante`) : rien n'est lancé", None);
    };
    let args = arguments_chrome(&dossier, port, d.url.as_deref(), essai);
    let unite = format!("pilote-app-google-chrome-{epoch}");
    let mut enfant = None;
    let par;
    if !essai {
        par = format!("unité systemd {unite}");
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--quiet", "--collect", &format!("--unit={unite}")])
            .arg(format!("--setenv=DISPLAY={affichage}"))
            .arg(format!("--setenv=XAUTHORITY={}", pilote::xauthority()))
            .arg("--")
            .arg(&binaire)
            .args(&args);
        match pilote::executer_borne(&mut c, Duration::from_secs(15)) {
            Ok(o) if o.status.success() => {}
            Ok(o) => return echec(d, etat, agent, Code::Usage, format!("lancement : {}", String::from_utf8_lossy(&o.stderr).trim()), None),
            Err(m) => return echec(d, etat, agent, Code::Usage, format!("lancement : {m}"), None),
        }
    } else {
        // Essai : sur l'affichage DU BANC (celui du service), jamais l'écran réel ni le bus de session du poste.
        par = "processus détaché (banc)".to_string();
        let numero = affichage.strip_prefix(':').and_then(|r| r.split('.').next()).and_then(|n| n.parse::<u32>().ok());
        if !numero.is_some_and(|n| n >= 90) {
            return echec(d, etat, agent, Code::Usage, format!("essai : le service est sur l'affichage {affichage}, pas un banc (:90 à :999) — rien n'est lancé"), None);
        }
        if let Ok(disp) = std::env::var("DISPLAY") {
            if !disp.is_empty() && disp != affichage {
                return echec(d, etat, agent, Code::Usage, format!("essai : DISPLAY={disp} ≠ l'affichage du service {affichage} — rien n'est lancé (lance la commande DANS le banc)"), None);
            }
        }
        let bus_reel = format!("unix:path=/run/user/{}/bus", identite::uid());
        if std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|b| b.starts_with(&bus_reel)) {
            return echec(d, etat, agent, Code::Usage, "essai : bus de session du POSTE hérité — rien n'est lancé (lance la commande DANS le banc)", None);
        }
        let sortie = std::fs::File::create(etat.chemin(&format!("{unite}.log")));
        let (o, e2) = match sortie.and_then(|f| f.try_clone().map(|g| (f, g))) {
            Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
            Err(_) => (Stdio::null(), Stdio::null()),
        };
        match Command::new(&binaire)
            .args(&args)
            .env("DISPLAY", &affichage)
            .stdin(Stdio::null())
            .stdout(o)
            .stderr(e2)
            .process_group(0)
            .spawn()
        {
            Ok(c) => enfant = Some(c),
            Err(err) => return echec(d, etat, agent, Code::Usage, format!("lancement : {err}"), None),
        }
    }

    // 3. Le port de débogage doit répondre, et le processus du profil être celui qui le tient.
    let fin = Instant::now() + Duration::from_secs_f64(delai);
    let mut pid = None;
    while Instant::now() < fin {
        if let Some(c) = enfant.as_mut() {
            if let Ok(Some(st)) = c.try_wait() {
                if !st.success() {
                    return echec(d, etat, agent, Code::Introuvable, format!("Chrome s'est arrêté aussitôt ({st}) : voir {}", etat.chemin(&format!("{unite}.log")).display()), None);
                }
            }
        }
        // Le port écoute (Chrome garde ses connexions HTTP ouvertes : on ne lit pas de réponse ici, le service le fera).
        if !port_libre(port) {
            // Le processus du profil, et c'est LUI qui tient la prise d'écoute du port (relecture du 12/11).
            pid = pid_du_profil(&dossier)
                .filter(|p| port_du_pid(*p) == Some(port) && ecran_commun::prises::ecoute_sur(Path::new("/proc"), *p, port));
            if pid.is_some() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let Some(pid) = pid else {
        return echec(d, etat, agent, Code::Introuvable,
            format!("Chrome lancé ({par}) mais son port de débogage {port} ne répond pas en {delai:.0} s"),
            Some("`ecran fenetres` : la fenêtre est-elle là ? `ecran navigateur liste`"));
    };
    let mut entrees = registre;
    entrees.retain(|e| e["port"].as_u64() != Some(u64::from(port)));
    entrees.push(json!({
        "port": port, "pid": pid, "debut": naissance(pid).unwrap_or(0), "profil": profil,
        "dossier": dossier.to_string_lossy(), "telechargements": telechargements.to_string_lossy(), "par": agent,
        "ts": pilote::secondes(SystemTime::now()), "unite": if essai { Value::Null } else { json!(unite) },
    }));
    if let Err(err) = ecrire_registre(etat, entrees) {
        return echec(d, etat, agent, Code::Introuvable,
            format!("Chrome lancé (port {port}) mais le registre des navigateurs n'a pas pu être écrit ({err}) : il serait pris pour un navigateur de l'utilisateur"),
            Some("vérifie le dossier d'état, puis `ecran navigateur ouvrir` de nouveau (il sera réutilisé)"));
    }

    // 4. Le service doit lire sa page (chargée) ; l'enveloppe rend l'adresse et le titre RELUS.
    let reste = fin.saturating_duration_since(Instant::now()).as_secs_f64().max(5.0);
    let (attente, _) = au_service("attendre", Some("chargement"), port, None, reste);
    let (page, brut) = au_service("page", None, port, None, 10.0);
    let mut e = Enveloppe::pour("navigateur");
    let donnees = brut.as_ref().map(|v| v["donnees"].clone()).unwrap_or(Value::Null);
    let (titre, url) = (
        donnees["titre"].as_str().unwrap_or("").to_string(),
        donnees["url"].as_str().unwrap_or("").to_string(),
    );
    e.livraison = ecran_commun::Livraison::Envoye;
    e.chemin = vec![ecran_commun::EtapeChemin {
        barreau: ecran_commun::Barreau::A2Devtools,
        resultat: ecran_commun::ResultatEtape::Reussi,
        raison: format!("lancé par ecran : {par} ; page lue par DevTools"),
        livraison: Some(ecran_commun::Livraison::Envoye),
        effet: None,
    }];
    if attente.ok() && page.ok() {
        e.resume = format!("navigateur ouvert (profil {profil}, port {port}) « {titre} » — {url}");
        e.effet = ecran_commun::Effet::Verifie;
        e.code_sortie = Code::Succes;
        e.preuves.push(ecran_commun::Preuve::new(
            "relu",
            format!("fenêtre visible, page lue et chargée ; inscrit au registre des navigateurs (processus {pid})"),
        ));
        if donnees["d_agent"] != json!(true) {
            // Ne devrait jamais arriver : on vient de l'inscrire. Le dire plutôt que laisser un navigateur inutilisable.
            e.preuves.push(ecran_commun::Preuve::new("provenance", "le service ne le tient PAS pour un navigateur d'agent : `ecran navigateur liste`"));
        }
        e.suite = Some("`ecran regard` pour lire la page ; `ecran aller URL`, `ecran onglets`, `ecran page` ensuite".into());
        // Lot L9 : un appel gardé part de ce site ? L'astuce (rien n'est rejoué). Réutilisé, c'est le service qui la dit
        // (`onglet nouveau URL`).
        if d.url.is_some() {
            use ecran_commun::api::dossier;
            if let Some(a) = dossier::astuce(dossier::LINUX, &crate::api::racine(), &url, &d.sans_valeurs) {
                e.suite = Some(dossier::suite_avec_astuce(e.suite.take(), a));
            }
        }
    } else {
        e.resume = format!(
            "navigateur lancé (profil {profil}, port {port}, {par}) mais sa page n'est pas lue chargée : {}",
            if attente.ok() { &page.resume } else { &attente.resume }
        );
        e.effet = ecran_commun::Effet::Partiel;
        e.code_sortie = Code::Introuvable;
        e.suite = Some("`ecran page --navigateur PORT` dans un instant ; `ecran navigateur liste`".into());
    }
    // La fenêtre au premier plan, agrandie (comme `ecran lancer`) : sans effet sur le résultat si elle échoue.
    if e.ok() && !titre.is_empty() {
        let corps = json!({"motif": titre, "lecteur": agent, "agrandir": true, "etat": etat_dossier.to_string_lossy()});
        let _ = client::poster(port_service, "/fenetre", corps.to_string().as_bytes(), Duration::from_secs(10));
        // Les références de la page ne durent qu'une fois la fenêtre lue par DevTools : attendu ici, 4 s au plus.
        if !attendre_lecture_devtools(port_service, &titre, Duration::from_secs(4)) {
            e.preuves.push(ecran_commun::Preuve::new(
                "lecture",
                "la fenêtre n'est pas encore lue par DevTools : relis (`ecran regard`) avant d'utiliser un eN",
            ));
        }
    }
    pilote::journaliser(etat, agent, "navigateur", &args_journal(d), i32::from(e.code_sortie.valeur()), &titre);
    let sortie = json!({"port": port, "profil": profil, "pid": pid, "dossier": dossier.to_string_lossy(),
                        "telechargements": telechargements.to_string_lossy(), "titre": titre, "url": url});
    if d.json {
        let mut v = serde_json::to_value(&e).unwrap_or_else(|_| json!({}));
        if let Some(o) = v.as_object_mut() {
            o.insert("donnees".into(), sortie);
        }
        println!("{v}");
        i32::from(e.code_sortie.valeur())
    } else {
        rendre(&e, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser(&v[0], &v[1..])
    }

    #[test]
    fn lignes_du_mode_d_emploi() {
        let d = a(&["navigateur", "ouvrir", "http://127.0.0.1:8034/", "--profil", "jetable"]).expect("ouvrir");
        assert_eq!((d.quoi.as_deref(), d.url.as_deref(), d.profil.as_deref()), (Some("ouvrir"), Some("http://127.0.0.1:8034/"), Some("jetable")));
        assert_eq!(a(&["navigateur", "ouvrir"]).expect("sans adresse").url, None);
        assert_eq!(a(&["navigateur", "liste"]).expect("liste").quoi.as_deref(), Some("liste"));
        assert_eq!(a(&["navigateur", "fermer", "9415"]).expect("fermer").navigateur.as_deref(), Some("9415"));
        let d = a(&["aller", "impots.gouv.fr", "--onglet", "nouveau", "--delai", "40"]).expect("aller");
        assert!(d.nouveau && d.url.as_deref() == Some("impots.gouv.fr") && d.delai_s == Some(40.0));
        assert_eq!(a(&["aller", "x", "--onglet", "3"]).expect("aller dans l'onglet 3").onglet.as_deref(), Some("3"));
        assert_eq!(a(&["onglet", "3"]).expect("activer").onglet.as_deref(), Some("3"));
        let d = a(&["onglet", "Page", "deux"]).expect("motif");
        assert_eq!((d.quoi.as_deref(), d.onglet.as_deref()), (Some("activer"), Some("Page deux")));
        let d = a(&["onglet", "nouveau", "http://x/"]).expect("nouveau");
        assert_eq!((d.quoi.as_deref(), d.url.as_deref()), (Some("nouveau"), Some("http://x/")));
        assert_eq!(a(&["onglet", "fermer"]).expect("fermer").quoi.as_deref(), Some("fermer"));
        assert_eq!(a(&["onglet", "fermer", "4"]).expect("fermer 4").onglet.as_deref(), Some("4"));
        for v in ["retour", "avancer", "recharger", "page", "onglets"] {
            assert_eq!(a(&[v]).expect(v).verbe, v);
        }
        let d = a(&["envoyer", "e12", "/tmp/a.pdf", "/tmp/b.pdf"]).expect("envoyer");
        assert_eq!(d.cible, Some(Cible::Ref { id: "e12".into() }));
        assert_eq!(d.fichiers, vec!["/tmp/a.pdf", "/tmp/b.pdf"]);
        let d = a(&["telecharger", "e7", "--vers", "/tmp/dl"]).expect("telecharger eN");
        assert_eq!((d.cible.clone(), d.url.clone(), d.vers.as_deref()), (Some(Cible::Ref { id: "e7".into() }), None, Some("/tmp/dl")));
        let d = a(&["telecharger", "http://127.0.0.1:1/f.pdf"]).expect("telecharger URL");
        assert_eq!((d.cible.clone(), d.url.as_deref()), (None, Some("http://127.0.0.1:1/f.pdf")));
        let d = a(&["telecharger", "@Télécharger le rapport"]).expect("telecharger @texte");
        assert!(matches!(d.cible, Some(Cible::Texte { .. })));
        let d = a(&["dialogue", "accepter", "DUPONT", "Jean"]).expect("dialogue");
        assert_eq!((d.accepter, d.texte.as_deref()), (Some(true), Some("DUPONT Jean")));
        assert_eq!(a(&["dialogue", "refuser"]).expect("refuser").accepter, Some(false));
        assert!(a(&["dialogue", "accepter", "--stdin"]).expect("stdin").texte_stdin);
        let d = a(&["attendre", "--url", "/compte", "--max", "30"]).expect("attendre --url");
        assert_eq!((d.quoi.as_deref(), d.motif.as_deref(), d.delai_s), (Some("url"), Some("/compte"), Some(30.0)));
        assert_eq!(a(&["attendre", "--chargement"]).expect("chargement").delai_s, Some(60.0));
        assert_eq!(a(&["attendre", "--onglet", "Courrier"]).expect("onglet").quoi.as_deref(), Some("onglet"));
    }

    #[test]
    fn lignes_refusees() {
        for s in [
            vec!["navigateur"],
            vec!["navigateur", "detruire"],
            vec!["navigateur", "ouvrir", "a", "b"],
            vec!["navigateur", "ouvrir", "--profil", "../x"],
            vec!["navigateur", "liste", "--profil", "x"],
            vec!["navigateur", "ouvrir", "--port", "80"],
            vec!["aller"],
            vec!["aller", "a", "b"],
            vec!["aller", "x", "--inconnue"],
            vec!["onglet"],
            vec!["onglets", "x"],
            vec!["retour", "2"],
            vec!["envoyer", "e12"],
            vec!["envoyer", "12", "/tmp/a"],
            vec!["envoyer", "100", "200", "/tmp/a"],
            vec!["telecharger"],
            vec!["telecharger", "a", "b"],
            vec!["dialogue"],
            vec!["dialogue", "peut-etre"],
            vec!["dialogue", "refuser", "texte"],
            vec!["dialogue", "accepter", "x", "--stdin"],
            vec!["attendre", "--url"],
            vec!["attendre", "--url", "x", "--texte", "y"],
            vec!["attendre", "--chargement", "5"],
            vec!["page", "--delai", "-1"],
        ] {
            assert!(a(&s).is_err(), "{s:?} devrait être refusé");
        }
    }

    #[test]
    fn qui_agit_et_corps_envoye() {
        assert!(!agit(&a(&["page"]).expect("page")));
        assert!(!agit(&a(&["onglets"]).expect("onglets")));
        assert!(!agit(&a(&["attendre", "--chargement"]).expect("attendre")));
        assert!(!agit(&a(&["navigateur", "liste"]).expect("liste")));
        for s in [vec!["aller", "x"], vec!["retour"], vec!["onglet", "2"], vec!["dialogue", "accepter"], vec!["navigateur", "ouvrir"], vec!["navigateur", "fermer"], vec!["envoyer", "e1", "/f"], vec!["telecharger", "e1"]] {
            assert!(agit(&a(&s).expect("ligne")), "{s:?}");
        }
        let c = corps(&a(&["navigateur", "liste"]).expect("liste"), "claude", Path::new("/e"));
        assert_eq!((c["verbe"].as_str(), c["lecteur"].as_str(), c["etat"].as_str()), (Some("navigateurs"), Some("claude"), Some("/e")));
        assert_eq!(corps(&a(&["navigateur", "fermer", "9415"]).expect("fermer"), "c", Path::new("/e"))["verbe"], "fermer");
        let c = corps(&a(&["envoyer", "e3", "/tmp/a.pdf"]).expect("envoyer"), "c", Path::new("/e"));
        assert_eq!(
            serde_json::from_value::<Cible>(c["cible"].clone()).ok(),
            Some(Cible::Ref { id: "e3".into() }),
            "la cible part dans la forme du protocole"
        );
        assert_eq!(c["fichiers"], json!(["/tmp/a.pdf"]));
        // Un chemin relatif part absolu (le service ne connaît pas le dossier courant de la commande).
        let c = corps(&a(&["envoyer", "e3", "a.pdf"]).expect("relatif"), "c", Path::new("/e"));
        assert!(c["fichiers"][0].as_str().is_some_and(|p| p.starts_with('/') && p.ends_with("/a.pdf")), "{c}");
    }

    /// Garder un appel, le relancer, l'oublier : les formes valides, ce qui agit, ce qui part au service.
    #[test]
    fn api_garder_relancer_oublier() {
        let d = a(&["api", "garder", "stock", "3", "--param", "q=ibuprofene"]).expect("garder NOM N");
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref(), d.capture.as_deref(), d.numero), (Some("garder"), Some("stock"), None, Some(3)));
        assert_eq!(d.parametres, vec!["q=ibuprofene"]);
        assert!(!agit(&d), "garder n'envoie rien au site");
        let d = a(&["api", "garder", "stock", "20261203-214500", "3", "--remplacer"]).expect("garder NOM ID N");
        assert_eq!((d.capture.as_deref(), d.numero, d.remplacer), (Some("20261203-214500"), Some(3), true));
        assert_eq!(corps(&d, "c", Path::new("/e"))["remplacer"], true);
        let d = a(&["api", "relancer", "stock", "--param", "q=aspirine", "--ecrire", "--brut", "--navigateur", "9226", "--delai", "30"])
            .expect("relancer");
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref(), d.ecrire, d.brut), (Some("relancer"), Some("stock"), true, true));
        assert_eq!((d.navigateur.as_deref(), d.delai_s), (Some("9226"), Some(30.0)));
        assert!(agit(&d), "relancer est une action (réservation)");
        let c = corps(&d, "claude", Path::new("/e"));
        assert_eq!((c["verbe"].as_str(), c["quoi"].as_str(), c["nom"].as_str()), (Some("api"), Some("relancer"), Some("stock")));
        assert_eq!(c["parametres"], json!(["q=aspirine"]));
        assert!(a(&["api", "relancer", "stock", "--json"]).expect("--json").json);
        let d = a(&["api", "oublier", "stock"]).expect("oublier");
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref()), (Some("oublier"), Some("stock")));
        assert!(!agit(&d));
        for s in [
            vec!["api", "garder"],
            vec!["api", "garder", "stock"],
            vec!["api", "garder", "3"],
            vec!["api", "garder", "a b", "3"],
            vec!["api", "garder", "123", "3"],
            vec!["api", "garder", "stock", "x", "y"],
            vec!["api", "garder", "stock", "id", "3", "4"],
            vec!["api", "garder", "stock", "3", "--ecrire"],
            vec!["api", "garder", "stock", "3", "--brut"],
            vec!["api", "garder", "stock", "3", "--param", "sans-egal"],
            vec!["api", "garder", "stock", "3", "--param", "=sans-nom"],
            vec!["api", "relancer"],
            vec!["api", "relancer", "a", "b"],
            vec!["api", "relancer", "stock", "--remplacer"],
            vec!["api", "relancer", "stock", "--valeurs"],
            vec!["api", "relancer", "stock", "--brut", "--json"],
            vec!["api", "oublier"],
            vec!["api", "oublier", "stock", "--param", "q=1"],
            vec!["api", "oublier", "stock", "--ecrire"],
            vec!["api", "appeler", "3", "--remplacer"],
            vec!["api", "liste", "--param", "q=1"],
        ] {
            assert!(a(&s).is_err(), "{s:?} devrait être refusé");
        }
        // Un refus ne répète jamais la valeur d'un paramètre.
        let e = a(&["api", "garder", "stock", "3", "--param", "=valeur-de-test"]).expect_err("sans nom");
        assert!(!e.contains("valeur-de-test"), "{e}");
    }

    #[test]
    fn attente_reconnue() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(attente_de_navigateur(&v(&["--url", "x"])));
        assert!(attente_de_navigateur(&v(&["--chargement"])));
        assert!(attente_de_navigateur(&v(&["--onglet", "x", "--max", "3"])));
        assert!(!attente_de_navigateur(&v(&["--texte", "x"])));
        assert!(!attente_de_navigateur(&v(&["6"])));
    }

    #[test]
    fn profils_et_ports() {
        let racine = Path::new("/etat/navigateurs");
        // Poste : le profil pilote historique ; un nom ; un jetable dans le cache.
        assert_eq!(dossier_profil("pilote", true, Path::new("/h/.cache/pilote-ecran/navigateurs"), "/h", 7), Path::new("/h/.local/share/pilote-chrome"));
        assert_eq!(dossier_profil("releve", true, racine, "/h", 7), Path::new("/h/.local/share/pilote-chrome-releve"));
        assert_eq!(dossier_profil("jetable", true, Path::new("/h/.cache/x"), "/h", 7), Path::new("/h/.cache/x/jetable-7"));
        // Banc : JAMAIS le profil réel, tout sous le dossier d'état.
        assert_eq!(dossier_profil("pilote", false, racine, "/h", 7), Path::new("/etat/navigateurs/pilote"));
        assert_eq!(dossier_profil("jetable", false, racine, "/h", 7), Path::new("/etat/navigateurs/jetable-7"));
        assert_eq!(plage_de_ports(None, false), Ok((9225..=9229).collect()));
        assert_eq!(plage_de_ports(Some("9415-9419"), true), Ok((9415..=9419).collect()));
        assert_eq!(plage_de_ports(Some("9415, 9417"), true), Ok(vec![9415, 9417]));
        assert!(plage_de_ports(None, true).is_err(), "en essai la plage est donnée");
        assert!(plage_de_ports(Some("9222-9224"), true).is_err(), "jamais les navigateurs du poste en essai");
        assert!(plage_de_ports(Some("9228-9300"), true).is_err());
        assert!(plage_de_ports(Some("80"), false).is_err());
        assert!(plage_de_ports(Some("abc"), false).is_err());
    }

    #[test]
    fn chrome_visible_et_sans_camouflage() {
        let a = arguments_chrome(Path::new("/p"), 9415, Some("http://127.0.0.1:1/"), true);
        assert!(a.contains(&"--user-data-dir=/p".to_string()));
        assert!(a.contains(&"--remote-debugging-port=9415".to_string()));
        assert!(a.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(a.contains(&"--force-renderer-accessibility".to_string()));
        assert_eq!(a.last().map(String::as_str), Some("http://127.0.0.1:1/"));
        let poste = arguments_chrome(Path::new("/p"), 9225, None, false);
        assert_eq!(poste.last().map(String::as_str), Some("about:blank"));
        for args in [&a, &poste] {
            for interdit in ["headless", "AutomationControlled", "user-agent", "disable-blink-features", "no-sandbox"] {
                assert!(!args.iter().any(|x| x.contains(interdit)), "{interdit} dans {args:?}");
            }
        }
    }

    #[test]
    fn port_lu_dans_la_ligne_d_un_vrai_chrome() {
        // NUL entre les arguments (cas général) ; une seule chaîne à espaces (Chrome, relevé au banc le 12/11).
        assert_eq!(port_de_la_ligne(b"chrome\0--remote-debugging-port=9415\0--x\0"), Some(9415));
        assert_eq!(
            port_de_la_ligne(b"/opt/google/chrome/chrome --user-data-dir=/e/navigateurs/essai --remote-debugging-port=9416 --no-first-run"),
            Some(9416)
        );
        assert_eq!(port_de_la_ligne(b"/opt/google/chrome/chrome --user-data-dir=/e"), None);
    }

    /// `ecran lancer` n'inscrit qu'un navigateur lancé avec SON profil ET son port de débogage ; une autre appli,
    /// ou un navigateur sans l'un des deux, n'est pas une affaire de registre (`None`, rien n'est attendu ni écrit).
    #[test]
    fn lancer_n_inscrit_qu_un_navigateur_a_profil_et_port() {
        let t = tempfile::tempdir().expect("tmp");
        let etat = Etat { dossier: t.path().to_path_buf(), reel: t.path().join("reel") };
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<String>>();
        let court = Duration::from_millis(50);
        assert!(inscrire_lance(&etat, "claude", &v(&["gnome-calculator"]), None, court, false).is_none());
        assert!(inscrire_lance(&etat, "claude", &v(&["google-chrome", "--remote-debugging-port=9431"]), None, court, false).is_none());
        assert!(inscrire_lance(&etat, "claude", &v(&["google-chrome", "--user-data-dir=/x"]), None, court, false).is_none());
        // Profil et port donnés, mais aucun processus ne tient ce profil : dit, et rien n'est inscrit.
        let profil = format!("--user-data-dir={}", t.path().join("profil").display());
        let r = inscrire_lance(&etat, "claude", &v(&["google-chrome", &profil, "--remote-debugging-port=9431"]), None, court, false);
        assert!(matches!(r, Some(Err(ref m)) if m.contains("non inscrit")), "{r:?}");
        assert!(lire_registre(&etat).is_empty());
        // Relecture du 12/11 : le port répondait déjà AVANT le lancement (le navigateur de l'utilisateur le tient) — rien
        // n'est inscrit, sans même attendre.
        let t0 = Instant::now();
        let r = inscrire_lance(&etat, "claude", &v(&["google-chrome", &profil, "--remote-debugging-port=9431"]), None, Duration::from_secs(5), true);
        assert!(matches!(r, Some(Err(ref m)) if m.contains("déjà tenu avant le lancement")), "{r:?}");
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(lire_registre(&etat).is_empty());
    }

    /// La carte d'une fenêtre de navigateur : pas encore lue par DevTools ; lue, mais le champ y est en double
    /// (AT-SPI et DevTools) ; lue et sans doublon (le chrome du navigateur, lui, reste lu par AT-SPI).
    #[test]
    fn page_lue_par_devtools_sans_doublon() {
        let el = |cle: &str, role: &str, nom: &str| json!({"cle_source": cle, "role": role, "nom": nom});
        let f = |els: Vec<Value>| json!({"elements": els});
        assert!(!page_lue_sans_doublon(&f(vec![el(":1.9/a/1", "champ", "Nom")])), "AT-SPI seul");
        assert!(!page_lue_sans_doublon(&f(vec![
            el(":1.9/a/1", "bouton", "Recharger"),
            el(":1.9/a/7", "champ", "Nom"),
            el("devtools|9435|x", "champ", "Nom"),
        ])), "champ en double");
        assert!(page_lue_sans_doublon(&f(vec![
            el(":1.9/a/1", "bouton", "Recharger"),
            el("devtools|9435|x", "champ", "Nom"),
            el("devtools|9435|y", "texte", ""),
        ])));
        assert!(!page_lue_sans_doublon(&json!({})), "fenêtre sans éléments");
    }

    #[test]
    fn registre_ecrit_sans_les_morts() {
        let t = tempfile::tempdir().expect("tmp");
        let etat = Etat {
            dossier: t.path().to_path_buf(),
            reel: t.path().join("reel"),
        };
        let moi = std::process::id();
        let vivant = json!({"port": 9415, "pid": moi, "debut": naissance(moi).expect("naissance"), "profil": "jetable"});
        let mort = json!({"port": 9416, "pid": moi, "debut": 1, "profil": "x"});
        ecrire_registre(&etat, vec![vivant.clone(), mort]).expect("écriture");
        assert_eq!(lire_registre(&etat), vec![vivant]);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(etat.chemin(REGISTRE)).expect("fichier").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
