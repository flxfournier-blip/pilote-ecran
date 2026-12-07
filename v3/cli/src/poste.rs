//! Le poste partagé côté commande : `prendre`, `rendre`, `stop`, `reprendre`, `etat` — portés de l'ancien outil
//! (`ecran.py:cmd_prendre`, `cmd_rendre`, `cmd_stop`, `cmd_reprendre`, `cmd_etat`), sans délégation.
//!
//! Mêmes fichiers d'état et mêmes formats (`pilote`, `actif`, `stop`, `souris`, `occupe`, `verrou`), mêmes
//! messages, mêmes garde-fous : tout se fait sous le verrou des commandes ; `stop` ne libère pas la réservation
//! d'un autre sans `--forcer` (journalisé, l'utilisateur prévenu) et ne lève JAMAIS un arrêt ; `reprendre` est le seul à le
//! lever, refusé si l'écran est à un autre, si un STOP est posé sur le vrai dossier d'état, ou si la souris bouge.
//!
//! Ce qui change avec le cadre en Rust : le service affiche le cadre dès qu'une réservation existe et le retire
//! quand elle disparaît. `prendre` attend donc que le cadre soit affiché (avant : réservé sans signal visible
//! jusqu'à la première action), `stop` attend qu'il soit retiré, `reprendre` attend qu'il soit réarmé (sinon le
//! STOP est reposé). Écart de code assumé : `prendre` et `rendre` refusés rendent 4 (« réservé par un autre »,
//! comme toute action), plus 1.
//!
//! Le bureau du pilote (01-conception § 2 ter, `service/src/poste/bureau.rs`) :
//! - `prendre` seul NE CHANGE PAS de bureau : les scripts qui pilotent une fenêtre déjà affichée juste après
//!   `prendre` (ceux d'un logiciel métier, par exemple) continuent de marcher. Le bureau du pilote sert à
//!   la première appli lancée (`ecran lancer` y passe, puis l'y ouvre, agrandie) ;
//! - `prendre --bureau` y passe tout de suite ; `prendre --ici` y renonce pour cette réservation (clé `bureau` =
//!   `ici` dans `pilote`, que le service lit) ;
//! - `stop` et `rendre` disent si l'utilisateur a été ramené sur son bureau (jamais sous STOP).

use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::pilote::{self, Etat};
use crate::{agir, client, identite, portees};

/// L'unité qui tient le presse-papiers d'un `taper --coller` (`ecran.py:PP_UNITE`) : `stop` la purge.
const PP_UNITE: &str = "pilote-ecran-presse-papiers";
const RESERVE: i32 = 4;
const ARRETE: i32 = 3;

/// Ce que `prendre` demande pour le bureau du pilote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bureau {
    /// Sans option : rien ne bouge maintenant ; les applis lancées s'ouvriront sur le bureau du pilote.
    #[default]
    Defaut,
    /// `--bureau` : passer tout de suite sur le bureau du pilote.
    Pilote,
    /// `--ici` : rester sur le bureau courant, applis lancées comprises.
    Ici,
}

/// Une ligne `prendre | rendre | stop | reprendre` analysée.
#[derive(Clone, Debug, PartialEq)]
pub enum Demande {
    /// `prendre [--ici | --bureau] [NOM]` : tous les autres mots forment le nom (`" ".join(args)`).
    Prendre { nom: Option<String>, bureau: Bureau },
    /// `rendre` : arguments ignorés, comme l'ancien outil.
    Rendre,
    /// `stop [--forcer]`.
    Stop { forcer: bool },
    /// `reprendre [--raison "…"]`.
    Reprendre { raison: Option<String> },
    /// Ligne refusée (option inconnue, valeur manquante) : le message de l'ancien outil, code 1.
    Refus(String),
}

/// `ecran.py:options_valides` : toute option `--x` hors de `connues` est refusée, au mot près.
fn options_valides(args: &[String], connues: &[&str], commande: &str) -> Result<(), String> {
    for a in args {
        if a.starts_with("--") && !connues.contains(&a.as_str()) {
            return Err(format!(
                "option inconnue pour `{commande}` : {a}\n  connues : {}",
                connues.join(" ")
            ));
        }
    }
    Ok(())
}

/// Analyse `prendre | rendre | stop | reprendre` (les règles exactes de l'ancien outil).
pub fn analyser(nom: &str, reste: &[String]) -> Demande {
    match nom {
        "prendre" => {
            if let Err(m) = options_valides(reste, &["--ici", "--bureau"], "prendre") {
                return Demande::Refus(m);
            }
            let ici = reste.iter().any(|a| a == "--ici");
            let pilote = reste.iter().any(|a| a == "--bureau");
            if ici && pilote {
                return Demande::Refus("--ici et --bureau sont exclusifs".into());
            }
            let n = reste
                .iter()
                .filter(|a| !a.starts_with("--"))
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string();
            Demande::Prendre {
                nom: (!n.is_empty()).then_some(n),
                bureau: if ici {
                    Bureau::Ici
                } else if pilote {
                    Bureau::Pilote
                } else {
                    Bureau::Defaut
                },
            }
        }
        "rendre" => Demande::Rendre,
        "stop" => match options_valides(reste, &["--forcer"], "stop") {
            Ok(()) => Demande::Stop {
                forcer: reste.iter().any(|a| a == "--forcer"),
            },
            Err(m) => Demande::Refus(m),
        },
        _ => {
            // `extraire_option(args, "--raison")` puis `options_valides(args, set(), "reprendre")`.
            let mut reste = reste.to_vec();
            let mut raison = None;
            if let Some(i) = reste.iter().position(|a| a == "--raison") {
                match reste.get(i + 1) {
                    Some(v) if !v.starts_with("--") => {
                        raison = Some(v.clone());
                        reste.drain(i..=i + 1);
                    }
                    _ => return Demande::Refus("--raison attend une valeur".into()),
                }
            }
            match options_valides(&reste, &[], "reprendre") {
                Ok(()) => Demande::Reprendre { raison },
                Err(m) => Demande::Refus(m),
            }
        }
    }
}

fn echec(code: i32, m: impl AsRef<str>) -> i32 {
    eprintln!("{}", m.as_ref());
    code
}

/// Une ligne libre au journal des actions (`ecran.py:journaliser(**champs)`) : `ts`, `agent`, puis les champs.
fn journaliser(e: &Etat, agent: &str, champs: Value) {
    let mut ligne = json!({"ts": pilote::horodatage_local(), "agent": agent});
    if let (Some(l), Some(c)) = (ligne.as_object_mut(), champs.as_object()) {
        for (k, v) in c {
            l.insert(k.clone(), v.clone());
        }
        l.insert("par".into(), json!("ecran"));
    }
    let p = e.journal();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{ligne}");
    }
}

/// Le titre de la fenêtre active, pour le journal (« ? » si le service ne répond pas en 1 s).
fn fenetre_active() -> String {
    let Ok(port) = identite::port_service() else {
        return "?".into();
    };
    client::obtenir(port, "/fenetres", Duration::from_secs(1))
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r.corps).ok())
        .and_then(|v| {
            v.get("fenetres")?
                .as_array()?
                .iter()
                .find(|f| f.get("active").and_then(|a| a.as_bool()) == Some(true))
                .and_then(|f| f.get("titre").and_then(|t| t.as_str()).map(String::from))
        })
        .unwrap_or_else(|| "?".into())
}

/// La ligne de journal d'une commande de réservation, au format des actions (`main` de l'ancien outil).
fn journaliser_commande(e: &Etat, agent: &str, commande: &str, args: &[String], sortie: i32) {
    pilote::journaliser(e, agent, commande, args, sortie, &fenetre_active());
}

/// La notification à l'utilisateur (`ecran.py:notifier_utilisateur` : chaque `reprendre` et chaque `stop --forcer`), priorité
/// basse. Rend la commande à lancer, ou rien : JAMAIS en essai (dossier d'état non réel), ni sans sujet lisible.
/// Le texte ne porte que des noms d'agents et la raison d'arrêt écrite par un garde-fou.
pub fn notification(e: &Etat, titre: &str, texte: &str, sujet: Option<String>) -> Option<(Command, String)> {
    if !e.est_reel() {
        return None;
    }
    let sujet = sujet.map(|s| s.trim().to_string()).filter(|s| ecran_commun::ntfy::sujet_valide(s))?;
    let texte: String = texte.chars().filter(|c| !c.is_control()).take(400).collect();
    let titre: String = titre.chars().filter(|c| c.is_ascii() && !c.is_control()).collect();
    // Le sujet n'est jamais en argument (lisible dans /proc) : `curl --config -`, la configuration sur l'entrée.
    let config = ecran_commun::ntfy::configuration(
        &sujet,
        &[&format!("Title: {titre}"), "Priority: low", "Tags: robot"],
        ecran_commun::ntfy::Corps::Texte(&texte),
        8,
    );
    let mut c = Command::new("curl");
    c.args(ecran_commun::ntfy::ARGUMENTS);
    Some((c, config))
}

fn notifier_utilisateur(e: &Etat, titre: &str, texte: &str) {
    let maison = std::env::var("HOME").unwrap_or_default();
    let sujet = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic")).ok();
    if let Some((mut c, config)) = notification(e, titre, texte, sujet) {
        use std::io::Write as _;
        let enfant = c
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut enfant) = enfant {
            if let Some(mut entree) = enfant.stdin.take() {
                let _ = entree.write_all(config.as_bytes());
            }
            let fin = Instant::now() + Duration::from_secs(10);
            while Instant::now() < fin && matches!(enfant.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if matches!(enfant.try_wait(), Ok(None)) {
                let _ = enfant.kill();
                let _ = enfant.wait();
            }
        }
    }
}

fn effacer(e: &Etat, noms: &[&str]) {
    for n in noms {
        let _ = std::fs::remove_file(e.chemin(n));
    }
}

fn ecrire(e: &Etat, nom: &str, contenu: &str) -> Result<(), i32> {
    e.ecrire(nom, contenu)
        .map_err(|err| echec(1, format!("✗ `{nom}` impossible à écrire : {err}")))
}

/// Le service de ce dossier d'état répond-il ? `Ok(port)`, ou la raison (injoignable, autre dossier, autre mode).
fn service() -> Result<u16, String> {
    let port = identite::port_service()?;
    agir::controler_service(port)?;
    Ok(port)
}

/// Le numéro d'un bureau tel qu'on le dit à l'utilisateur et aux agents : à partir de 1, comme « Espace de travail 1 » de
/// GNOME (dans les fichiers et les réponses JSON : à partir de 0, comme `_NET_CURRENT_DESKTOP`).
pub fn numero(bureau: u64) -> u64 {
    bureau + 1
}

/// La réservation en cours demande-t-elle de rester sur le bureau courant (`"bureau": "ici"` dans `pilote`) ?
pub fn reservation_ici(e: &Etat) -> bool {
    e.lire("pilote")
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("bureau").and_then(|b| b.as_str()).map(|b| b == "ici"))
        .unwrap_or(false)
}

/// `bureau.json` : ce que le service retient du bureau du pilote (lecture seule côté commande).
fn memoire_bureau(e: &Etat) -> Value {
    e.lire("bureau.json")
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null)
}

/// Ce que dit `prendre --bureau` de la réponse du service (`POST /bureau`).
pub fn ligne_bascule(v: &Value) -> String {
    let n = |k: &str| v.get(k).and_then(|x| x.as_u64());
    let Some(p) = n("pilote") else {
        return "  ⚠ bureau du pilote : réponse illisible du service".into();
    };
    let cree = if v.get("cree").and_then(|x| x.as_bool()) == Some(true) {
        ", créé"
    } else {
        ""
    };
    match (v.get("bascule").and_then(|x| x.as_bool()), n("origine")) {
        (Some(true), Some(o)) => format!(
            "  bureau du pilote : {}{cree} — tu y es ; l'utilisateur était sur le {}, `ecran stop` l'y ramène",
            numero(p),
            numero(o)
        ),
        (_, Some(o)) => format!(
            "  bureau du pilote : {}{cree} — tu y es déjà ; l'utilisateur était sur le {}, `ecran stop` l'y ramène",
            numero(p),
            numero(o)
        ),
        _ => format!("  bureau du pilote : {}{cree} — tu y es déjà (rien à rendre)", numero(p)),
    }
}

/// Demande au service de passer sur le bureau du pilote (`POST /bureau`) ; rend sa réponse (`pilote`, `origine`,
/// `bascule`, `cree`), ou la raison du refus. `prendre --bureau` et `lancer` s'en servent.
pub fn demander_bureau(e: &Etat, agent: &str) -> Result<Value, String> {
    let port = identite::port_service()?;
    let corps = json!({"lecteur": agent, "etat": e.dossier.to_string_lossy()});
    let r = client::poster(port, "/bureau", corps.to_string().as_bytes(), Duration::from_secs(20))?;
    let v: Value = serde_json::from_slice(&r.corps)
        .map_err(|_| format!("réponse illisible du service (HTTP {})", r.code))?;
    if r.code != 200 {
        return Err(v
            .get("erreur")
            .and_then(|x| x.as_str())
            .unwrap_or("refusé")
            .to_string());
    }
    if v.get("code").and_then(|x| x.as_u64()) != Some(0) {
        return Err(v
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or("refusé")
            .to_string());
    }
    Ok(v)
}

/// `ecran prendre [--ici | --bureau] [NOM]` : réserve l'écran pour cet agent jusqu'à `ecran stop`.
fn prendre(nom: Option<String>, bureau: Bureau) -> i32 {
    let e = Etat::depuis_env();
    let agent = identite::agent_courant();
    let nom = nom.unwrap_or_else(|| agent.clone());
    let mut args: Vec<String> = if nom == agent { vec![] } else { vec![nom.clone()] };
    match bureau {
        Bureau::Ici => args.push("--ici".into()),
        Bureau::Pilote => args.push("--bureau".into()),
        Bureau::Defaut => {}
    }
    // Sur le poste réel, pas de réservation sans le service qui tient le cadre (rien ne partirait de toute façon).
    let service = service();
    if e.est_reel() {
        if let Err(m) = &service {
            journaliser_commande(&e, &agent, "prendre", &args, 1);
            return echec(1, format!("✗ {m} — écran NON réservé"));
        }
    }
    let verrou = match pilote::verrouiller(&e, Duration::from_secs(10)) {
        Ok(v) => v,
        Err(r) => return echec(1, format!("✗ {}", r.message)),
    };
    let avant = pilote::pilote_en_cours(&e);
    if let Some((autre, age)) = &avant {
        if *autre != nom && *autre != agent {
            drop(verrou);
            journaliser_commande(&e, &agent, "prendre", &args, RESERVE);
            return echec(
                RESERVE,
                format!("⛔ « {autre} » pilote déjà depuis {} s", *age as i64),
            );
        }
    }
    let maintenant = pilote::secondes(SystemTime::now());
    let mut reservation = pilote::avec_session(json!({"agent": nom, "pid": std::process::id(), "ts": maintenant}));
    // Le bureau : `--ici` l'écrit ; sans option, une réservation déjà prise avec `--ici` le reste (un sous-script
    // qui refait `prendre` ne change pas le choix) ; `--bureau` l'efface.
    let ici = match bureau {
        Bureau::Ici => true,
        Bureau::Pilote => false,
        Bureau::Defaut => avant.is_some() && reservation_ici(&e),
    };
    if ici {
        reservation["bureau"] = json!("ici");
    }
    if let Err(c) = ecrire(&e, "pilote", &reservation.to_string())
        .and_then(|()| ecrire(&e, "actif", &format!("{maintenant}")))
    {
        return c;
    }
    drop(verrou);
    // Le cadre : affiché par le service dès que la réservation existe. Exigé sur le poste réel.
    if service.is_ok() {
        let delai = if e.est_reel() {
            pilote::ATTENTE_CADRE
        } else {
            Duration::from_millis(1500)
        };
        if let Err(pourquoi) = pilote::attendre_cadre(&e, delai) {
            if e.est_reel() {
                // Pas de réservation sans signal visible : celle qu'on vient de créer est retirée.
                if avant.is_none() {
                    if let Ok(v) = pilote::verrouiller(&e, Duration::from_secs(2)) {
                        effacer(&e, &["pilote"]);
                        drop(v);
                    }
                }
                journaliser_commande(&e, &agent, "prendre", &args, 1);
                return echec(
                    1,
                    format!("✗ cadre non affiché : garde-fou indisponible ({pourquoi}) — écran NON réservé"),
                );
            }
            eprintln!("ℹ essai : cadre non confirmé ({pourquoi})");
        }
    }
    println!("✓ écran réservé par « {nom} » — libère-le avec `ecran stop`");
    if nom != agent {
        println!("  (exporte PILOTE_AGENT={nom} pour que tes commandes soient reconnues)");
    }
    match bureau {
        Bureau::Ici => println!("  bureau : sur place (--ici) — tes applis s'ouvrent ici, la vue ne change jamais"),
        // Sous STOP on ne change plus de bureau : la ligne d'arrêt, plus bas, le dit.
        Bureau::Pilote if e.stop().is_none() => match demander_bureau(&e, &nom) {
            Ok(v) => println!("{}", ligne_bascule(&v)),
            Err(m) => eprintln!("⚠ bureau du pilote indisponible ({m}) : tu restes sur le bureau courant"),
        },
        _ => {}
    }
    if e.stop().is_some() {
        println!(
            "⛔ un arrêt souris reste en vigueur : la prochaine action sera refusée jusqu'à `ecran reprendre`"
        );
    }
    journaliser_commande(&e, &agent, "prendre", &args, 0);
    0
}

/// Ce que `stop`, `rendre` et `ecran api … --rendre` attendent au plus du service pour dire où est l'utilisateur : la bascule
/// de bureau, la pose de 350 ms laissée au gestionnaire de fenêtres, puis le focus rendu et relu (1,2 s au plus).
pub const ATTENTE_RETOUR: Duration = Duration::from_millis(4000);

/// Après la fin d'une réservation : ce que le service a fait de la vue (`bureau.json`, champ `retour`), s'il avait
/// un bureau à rendre à l'utilisateur. Attend au plus `delai` que le service l'ait écrit. `None` : rien à dire.
pub fn ligne_retour(e: &Etat, avait_origine: Option<u64>, delai: Duration) -> Option<String> {
    let origine = avait_origine?;
    let fin = Instant::now() + delai;
    let v = loop {
        let v = memoire_bureau(e);
        if v.get("origine").is_none_or(|o| o.is_null()) || Instant::now() >= fin {
            break v;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    if v.get("origine").is_some_and(|o| !o.is_null()) {
        return Some(format!(
            "  ⚠ L'utilisateur n'a pas été ramené sur son bureau ({}) : le service ecran répond-il ? (`ecran etat`)",
            numero(origine)
        ));
    }
    let retour = v.get("retour")?;
    match (
        retour.get("vers").and_then(|x| x.as_u64()),
        retour.get("raison").and_then(|x| x.as_str()).unwrap_or(""),
    ) {
        (Some(b), _) => {
            let mut l = format!("  ↩ L'utilisateur retrouve son bureau ({})", numero(b));
            if let Some(f) = retour.get("focus").and_then(ligne_focus) {
                l.push('\n');
                l.push_str(&f);
            }
            Some(l)
        }
        (None, "stop") => Some(format!(
            "  (arrêt en vigueur : la vue ne bouge plus, pas de retour au bureau {})",
            numero(origine)
        )),
        // L'utilisateur avait déjà changé de bureau lui-même : rien n'a bougé, rien à dire.
        (None, "ailleurs") => None,
        (None, autre) => Some(format!(
            "  ⚠ pas de retour au bureau {} : {autre}",
            numero(origine)
        )),
    }
}

/// Ce qu'est devenu le focus après le retour (`retour.focus` de `bureau.json`, écrit par le service après l'avoir
/// RELU). `None` : rien à dire (la vue a rechangé de bureau).
fn ligne_focus(f: &Value) -> Option<String> {
    let id = |k: &str| format!("0x{:08x}", f.get(k).and_then(|x| x.as_u64()).unwrap_or(0));
    match f.get("issue").and_then(|x| x.as_str())? {
        "rendu" | "deja" => Some(format!("  ↩ sa fenêtre d'avant ({}) a le focus", id("fenetre"))),
        "laisse" => Some(format!(
            "  (le focus reste à la fenêtre active de son bureau ({}), pas à celle d'avant ({}) : il a pu la choisir, on ne la lui reprend pas)",
            id("active"),
            id("fenetre")
        )),
        "fermee" => Some(
            "  (sa fenêtre d'avant est fermée : le focus reste où le gestionnaire de fenêtres l'a mis)".into(),
        ),
        "ailleurs" => Some("  (sa fenêtre d'avant n'est plus sur ce bureau : focus non touché)".into()),
        "stop" => Some("  (arrêt en vigueur : focus non touché)".into()),
        "reprise" => Some("  (une réservation a recommencé : focus non touché)".into()),
        "echec" => Some(format!(
            "  ⚠ sa fenêtre d'avant ({}) n'a pas repris le focus : {}",
            id("fenetre"),
            f.get("detail").and_then(|x| x.as_str()).unwrap_or("raison inconnue")
        )),
        _ => None,
    }
}

/// Le bureau à rendre à l'utilisateur, noté par le service à la première bascule de cette réservation (`rendre`, et
/// `ecran api … --rendre`).
pub fn origine_notee(e: &Etat) -> Option<u64> {
    memoire_bureau(e).get("origine").and_then(|o| o.as_u64())
}

/// `ecran rendre` : efface la réservation (le cadre, tenu par elle, disparaît).
fn rendre() -> i32 {
    let e = Etat::depuis_env();
    let agent = identite::agent_courant();
    let verrou = match pilote::verrouiller(&e, Duration::from_secs(10)) {
        Ok(v) => v,
        Err(r) => return echec(1, format!("✗ {}", r.message)),
    };
    if let Some((autre, _)) = pilote::pilote_en_cours(&e) {
        if autre != agent {
            drop(verrou);
            journaliser_commande(&e, &agent, "rendre", &[], RESERVE);
            return echec(RESERVE, format!("⛔ l'écran est à « {autre} », pas à toi"));
        }
    }
    let origine = origine_notee(&e);
    effacer(&e, &["pilote"]);
    drop(verrou);
    let action = attendre_fin_action(identite::port_service().ok(), Duration::from_secs(6));
    println!("✓ écran rendu");
    if let Some(l) = action {
        println!("{l}");
    }
    if let Some(l) = ligne_retour(&e, origine, ATTENTE_RETOUR) {
        println!("{l}");
    }
    journaliser_commande(&e, &agent, "rendre", &[], 0);
    0
}

/// Attend que le service ait retiré le cadre (`pret` disparu ou périmé), au plus `delai`.
fn attendre_sans_cadre(e: &Etat, delai: Duration) -> bool {
    let fin = Instant::now() + delai;
    loop {
        if !e.chemin("pret").exists() || !pilote::cadre_pret(e) {
            return true;
        }
        if Instant::now() >= fin {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// L'action qui tient le tour du service (`/sante` → `action_en_cours`), s'il en a une qui n'est pas une lecture.
pub fn action_du_service(port: u16) -> Option<Value> {
    let r = client::obtenir(port, "/sante", Duration::from_secs(2)).ok()?;
    let v: Value = serde_json::from_slice(&r.corps).ok()?;
    let a = v.get("action_en_cours")?.clone();
    (a.is_object() && a.get("lecture").and_then(|l| l.as_bool()) != Some(true)).then_some(a)
}

/// « cliquer (520, 362), par « claude » ».
pub fn decrire_action(a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let (verbe, cible) = (s("verbe"), s("cible"));
    let geste = if cible.is_empty() { verbe } else { format!("{verbe} {cible}") };
    format!("{geste}, par « {} »", s("agent"))
}

/// Après `stop` ou `rendre` (réservation effacée) : une action détachée encore en cours — la commande qui l'avait
/// lancée a été tuée — s'arrête à son pas suivant (le service relit la réservation entre deux pas). On attend sa
/// fin, bornée, pour le DIRE : rien ne doit partir en silence après « pilotage terminé » (relecture du 12/11).
fn attendre_fin_action(port: Option<u16>, delai: Duration) -> Option<String> {
    let port = port?;
    let a = action_du_service(port)?;
    let quoi = decrire_action(&a);
    let fin = Instant::now() + delai;
    while Instant::now() < fin {
        std::thread::sleep(Duration::from_millis(100));
        if action_du_service(port).is_none() {
            return Some(format!(
                "  action en cours ({quoi}) : arrêtée à son pas suivant — rien de plus n'est parti ; `ecran journal` pour ce qui l'avait été"
            ));
        }
    }
    Some(format!(
        "  ⚠ une action ({quoi}) est encore en cours après {} s : elle s'arrête à son prochain pas, le cadre reste jusque-là — relis l'écran (`ecran regard`)",
        delai.as_secs()
    ))
}

/// `ecran stop [--forcer]` : fin du pilotage. Libère la réservation, retire le cadre ; ne lève JAMAIS un STOP.
fn stop(forcer: bool) -> i32 {
    let e = Etat::depuis_env();
    let agent = identite::agent_courant();
    let args: Vec<String> = if forcer { vec!["--forcer".into()] } else { vec![] };
    // Sous verrou : sans lui, `stop` retirait le cadre pendant qu'une autre commande injectait encore (L013).
    let verrou = match pilote::verrouiller(&e, Duration::from_secs(10)) {
        Ok(v) => v,
        Err(r) => return echec(1, format!("✗ {}", r.message)),
    };
    if let Some((autre, _)) = pilote::pilote_en_cours(&e) {
        if autre != agent {
            if !forcer {
                drop(verrou);
                journaliser_commande(&e, &agent, "stop", &args, RESERVE);
                return echec(
                    RESERVE,
                    format!(
                        "⛔ l'écran est réservé par « {autre} » : `stop` ne libère pas la réservation d'un autre agent \
                         (audit bugs-07). Si c'est voulu et justifié : `ecran stop --forcer` (journalisé, l'utilisateur prévenu)."
                    ),
                );
            }
            journaliser(
                &e,
                &agent,
                json!({"commande": "stop --forcer", "pilote_evince": autre}),
            );
            notifier_utilisateur(
                &e,
                "Pilote ecran : stop force",
                &format!("{agent} a libéré de force l'écran réservé par {autre}."),
            );
        }
    }
    let origine = origine_notee(&e);
    effacer(&e, &["occupe", "actif", "pilote", "souris"]);
    if e.est_reel() {
        // Un secret collé (`taper --coller`) ne reste pas dans le presse-papiers. Jamais depuis un essai : l'unité
        // porte un nom global, celui du poste. Marche même si le service est arrêté.
        let _ = pilote::executer_borne(
            Command::new("systemctl").args(["--user", "stop", PP_UNITE]),
            Duration::from_secs(5),
        );
    } else if let Ok(port) = identite::port_service() {
        // Dans un banc, le détenteur est un processus du service d'essai : c'est lui qui l'arrête (il purge en
        // partant). Sans service, rien à purger.
        let corps = json!({"lecteur": agent, "purger": true, "etat": identite::dossier_etat().to_string_lossy()});
        let _ = crate::client::poster(port, "/presse-papiers", corps.to_string().as_bytes(), Duration::from_secs(7));
    }
    drop(verrou);
    let action = attendre_fin_action(identite::port_service().ok(), Duration::from_secs(6));
    // Le service retire le cadre dès que la réservation a disparu (au plus un dixième de seconde) et qu'aucun geste
    // n'est plus en cours.
    if attendre_sans_cadre(&e, Duration::from_secs(2)) {
        println!("✓ pilotage terminé, cadre retiré");
    } else {
        println!("✓ pilotage terminé");
        eprintln!("⚠ le cadre est encore affiché après 2 s : le service ecran répond-il ? (`ecran etat`)");
    }
    if let Some(l) = action {
        println!("{l}");
    }
    if let Some(l) = ligne_retour(&e, origine, ATTENTE_RETOUR) {
        println!("{l}");
    }
    if e.chemin("stop").exists() {
        println!(
            "⛔ un arrêt souris reste en vigueur : la prochaine action sera refusée jusqu'à `ecran reprendre`"
        );
    }
    journaliser_commande(&e, &agent, "stop", &args, 0);
    0
}

/// Le pointeur relu à l'instant par le service (`GET /poste`).
fn pointeur(port: u16) -> Option<(i64, i64)> {
    let r = client::obtenir(port, "/poste", Duration::from_secs(3)).ok()?;
    let v: Value = serde_json::from_slice(&r.corps).ok()?;
    let p = v.get("pointeur")?.as_array()?;
    Some((p.first()?.as_i64()?, p.get(1)?.as_i64()?))
}

/// Le garde-fou est-il réarmé ? Cadre affiché hors du mode « arrêt », vigie armée, `pret` frais.
pub fn rearme(e: &Etat) -> bool {
    let Some(v) = pilote::poste_frais(e) else {
        return false;
    };
    let b = |chemin: &str| v.pointer(chemin).and_then(|x| x.as_bool()) == Some(true);
    let mode = v.pointer("/cadre/mode").and_then(|m| m.as_str()).unwrap_or("");
    b("/cadre/affiche") && b("/vigie/armee") && mode != "arret" && !mode.is_empty() && pilote::cadre_pret(e)
}

/// `ecran reprendre [--raison "…"]` : lève un STOP — SEULEMENT après le GO de l'utilisateur. Ordre sûr (`cmd_reprendre`,
/// audit securite-reprendre) : réservation d'autrui refusée ; STOP du vrai dossier jamais contourné ; pointeur
/// immobile 0,5 s ; réservation et `actif` écrits ; `stop` effacé ; cadre réarmé (sinon le STOP est reposé) ;
/// trace au journal ; l'utilisateur prévenu.
fn reprendre(raison: Option<String>) -> i32 {
    let e = Etat::depuis_env();
    let agent = identite::agent_courant();
    let mut args = vec![];
    if raison.is_some() {
        args.push("--raison".to_string());
    }
    let refuser = |code: i32, m: String| -> i32 {
        journaliser_commande(&e, &agent, "reprendre", &args, code);
        echec(code, m)
    };
    if agent.trim().is_empty() {
        return refuser(1, "✗ aucune action pour un agent sans nom (exporte PILOTE_AGENT)".into());
    }
    let verrou = match pilote::verrouiller(&e, Duration::from_secs(10)) {
        Ok(v) => v,
        Err(r) => return echec(1, format!("✗ {}", r.message)),
    };
    let reservation = pilote::pilote_en_cours(&e);
    if let Some((autre, _)) = &reservation {
        if *autre != agent {
            return refuser(
                RESERVE,
                format!("⛔ l'écran est réservé par « {autre} » : ce n'est pas à toi de lever son arrêt."),
            );
        }
    }
    let ancien = e.lire("stop").unwrap_or_default();
    let ancien = if ancien.is_empty() && e.chemin("stop").exists() {
        "?".to_string()
    } else {
        ancien
    };
    if !e.est_reel() && e.reel.join("stop").exists() {
        return refuser(
            ARRETE,
            "⛔ un STOP est posé sur le vrai dossier d'état : `reprendre` doit s'y faire, pas dans PILOTE_ETAT.".into(),
        );
    }
    // Le service doit être là : c'est lui qui relit le pointeur et qui réarme le cadre et la vigie.
    let port = match service() {
        Ok(p) => p,
        Err(m) => return refuser(1, format!("✗ {m} — STOP maintenu, rien n'est levé")),
    };
    let a = pointeur(port);
    std::thread::sleep(Duration::from_millis(500));
    let b = pointeur(port);
    match (a, b) {
        (Some(a), Some(b)) if (a.0 - b.0).abs() <= 3 && (a.1 - b.1).abs() <= 3 => {}
        (Some(_), Some(_)) => {
            return refuser(
                ARRETE,
                "⛔ la souris bouge en ce moment (l'utilisateur l'utilise ?) : STOP maintenu, réessaie quand elle est immobile."
                    .into(),
            )
        }
        _ => {
            return refuser(
                1,
                "✗ pointeur illisible (X11 injoignable par le service) : STOP maintenu, rien n'est levé".into(),
            )
        }
    }
    // Réserver (comme la première action : implicite) et dater AVANT de lever : le cadre revient pour cet agent.
    let maintenant = pilote::secondes(SystemTime::now());
    if reservation.is_none() {
        let v = pilote::avec_session(json!({"agent": agent, "pid": std::process::id(), "ts": maintenant, "implicite": true}));
        if let Err(c) = ecrire(&e, "pilote", &v.to_string()) {
            return c;
        }
    }
    if let Err(c) = ecrire(&e, "actif", &format!("{maintenant}")) {
        return c;
    }
    effacer(&e, &["stop", "souris", "occupe"]);
    // Le verrou reste tenu jusqu'au réarmement : aucune commande n'agit entre la levée et le retour du garde-fou.
    let fin = Instant::now() + pilote::ATTENTE_CADRE;
    while !rearme(&e) && Instant::now() < fin {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !rearme(&e) {
        let _ = e.ecrire("stop", "[ecran] cadre non démarré après `reprendre` : STOP reposé");
        drop(verrou);
        return refuser(
            1,
            format!(
                "✗ cadre non affiché : garde-fou indisponible, rien n'est exécuté ({}) — STOP reposé",
                pilote::pourquoi_sans_cadre(&e)
            ),
        );
    }
    drop(verrou);
    journaliser(
        &e,
        &agent,
        json!({"commande": "reprendre", "stop_leve": ancien, "raison": raison.clone().unwrap_or_default()}),
    );
    if !ancien.is_empty() {
        let heure = pilote::horodatage_local();
        let heure = heure.get(11..16).unwrap_or(&heure).to_string();
        let leve: String = ancien.chars().take(160).collect();
        notifier_utilisateur(
            &e,
            "Pilote ecran : STOP leve",
            &format!(
                "{agent} a repris la main à {heure}{}. Arrêt levé : {leve}",
                raison.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
            ),
        );
    }
    println!(
        "✓ garde-fou réarmé, cadre affiché{}",
        if ancien.is_empty() {
            String::new()
        } else {
            format!(" — STOP levé : {ancien}")
        }
    );
    0
}

pub fn executer(d: Demande) -> i32 {
    match d {
        Demande::Prendre { nom, bureau } => prendre(nom, bureau),
        Demande::Rendre => rendre(),
        Demande::Stop { forcer } => stop(forcer),
        Demande::Reprendre { raison } => reprendre(raison),
        Demande::Refus(m) => echec(1, format!("✗ {m}")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// `ecran etat`.

/// La ligne « vigie » d'`etat` (`ecran.py:etat_vigie`, au mot près pour les deux cas de l'ancien outil) :
/// - des périphériques physiques sont lus : « active (N périphérique(s) : … ) » ;
/// - aucun (evdev indisponible, ou banc) : « ABSENTE — seuls les déplacements de la souris arrêtent … » (le
///   capteur du pointeur reste) ;
/// - aucun capteur : « ABSENTE — aucun arrêt d'urgence : toute action est refusée ».
pub fn ligne_vigie(e: &Etat, maintenant: f64) -> String {
    let poste = pilote::poste_frais(e);
    let b = |chemin: &str| {
        poste
            .as_ref()
            .and_then(|v| v.pointer(chemin))
            .and_then(|x| x.as_bool())
    };
    if b("/vigie/pointeur") == Some(false) {
        return "ABSENTE — aucun arrêt d'urgence : toute action est refusée".into();
    }
    let battement = e.lire("vigie").and_then(|s| {
        let mut m = s.split_whitespace();
        let pid = m.next()?.parse::<u32>().ok()?;
        let ts = m.next()?.parse::<f64>().ok()?;
        let n = m.next()?.parse::<u32>().ok()?;
        (maintenant - ts < 5.0 && std::path::Path::new(&format!("/proc/{pid}")).exists()).then_some(n)
    });
    match battement {
        Some(n) if n > 0 => format!(
            "active ({n} périphérique(s) : clics, molette, et clavier pendant une frappe d'agent)"
        ),
        _ => format!(
            "ABSENTE — seuls les déplacements de la souris arrêtent (clics, molette, clavier non surveillés){}",
            if b("/essai") == Some(true) {
                " [essai : les périphériques physiques ne sont jamais lus]"
            } else {
                ""
            }
        ),
    }
}

/// La ligne « bureau » d'`etat`, pendant une réservation : `--ici`, ou le bureau du pilote et celui à rendre à
/// l'utilisateur (`bureau.json`, tenu par le service). `None` : rien n'est encore connu (aucune appli lancée).
pub fn ligne_bureau(e: &Etat) -> Option<String> {
    if reservation_ici(e) {
        return Some("bureau : sur place (--ici) — les applis lancées s'ouvrent ici".into());
    }
    let m = memoire_bureau(e);
    let pilote = m.get("pilote").and_then(|p| p.as_u64())?;
    Some(match m.get("origine").and_then(|o| o.as_u64()) {
        Some(o) => format!(
            "bureau du pilote : {} — l'utilisateur était sur le {}, `ecran stop` l'y ramène",
            numero(pilote),
            numero(o)
        ),
        None => format!(
            "bureau du pilote : {} (les applis lancées s'y ouvrent, agrandies)",
            numero(pilote)
        ),
    })
}

/// Les lignes d'état lues dans le dossier d'état (sans le service) : cadre et vigie, réservation, STOP, action en
/// cours, dernière vue — le format de `ecran.py:cmd_etat`.
pub fn lignes_etat(e: &Etat, agent: &str, maintenant: f64) -> Vec<String> {
    let mut l = vec![];
    let reservation = pilote::pilote_en_cours(e);
    if pilote::cadre_pret(e) {
        l.push(format!("cadre : actif · vigie : {}", ligne_vigie(e, maintenant)));
    } else if reservation.is_some() {
        l.push(format!(
            "cadre : absent — écran réservé SANS cadre : aucune action ne partira ({})",
            pilote::pourquoi_sans_cadre(e)
        ));
    } else {
        l.push("cadre : absent".into());
    }
    if let Some((a, age)) = &reservation {
        l.push(format!(
            "écran réservé par : « {a} » (inactif depuis {} s){}",
            *age as i64,
            if a == agent {
                "  ← c'est toi"
            } else {
                "  ← PAS toi"
            }
        ));
    }
    if reservation.is_some() {
        if let Some(b) = ligne_bureau(e) {
            l.push(b);
        }
    }
    if let Some((raison, reel)) = e.stop() {
        l.push(format!(
            "⛔ STOP : {raison}{}\n   (seul `ecran reprendre`, après le GO de l'utilisateur, le lève)",
            if reel { " (dossier d'état réel)" } else { "" }
        ));
    }
    if let Some(o) = e.lire("occupe") {
        let vivant = o
            .split_whitespace()
            .next()
            .and_then(|p| p.parse::<u32>().ok())
            .is_some_and(|p| p > 0 && std::path::Path::new(&format!("/proc/{p}")).exists());
        let recent = std::fs::metadata(e.chemin("occupe"))
            .and_then(|m| m.modified())
            .map(|t| maintenant - pilote::secondes(t) <= 30.0)
            .unwrap_or(false);
        l.push(format!(
            "action en cours : {}",
            if vivant && recent {
                "oui"
            } else {
                "non (fichier orphelin)"
            }
        ));
    }
    let vue = e
        .lire("elements.json")
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|d| {
            Some(format!(
                "dernière vue : « {} », {} éléments, il y a {} s",
                d.get("fenetre")?.as_str()?,
                d.get("elements")?.as_array()?.len(),
                (maintenant - d.get("ts")?.as_f64()?) as i64
            ))
        });
    l.push(vue.unwrap_or_else(|| "dernière vue : aucune".into()));
    l
}

/// `ecran etat` : la ligne d'ecran v3 (service, portage), puis l'état au format de l'ancien outil.
pub fn etat() -> i32 {
    let port = identite::port_service();
    let service = match &port {
        Ok(p) => match client::obtenir(*p, "/sante", Duration::from_secs(2)) {
            Ok(r) if r.code == 200 => {
                let v: Value = serde_json::from_slice(&r.corps).unwrap_or(Value::Null);
                format!(
                    "service ok (127.0.0.1:{p}, affichage {}{})",
                    v.get("affichage").and_then(|x| x.as_str()).unwrap_or("?"),
                    if v.get("essai").and_then(|x| x.as_bool()).unwrap_or(false) {
                        ", essai"
                    } else {
                        ""
                    }
                )
            }
            Ok(r) => format!("service injoignable (127.0.0.1:{p} : HTTP {})", r.code),
            Err(_) => format!("service injoignable (127.0.0.1:{p})"),
        },
        Err(m) => format!("service injoignable ({m})"),
    };
    // Tout l'état en une écriture, erreurs ignorées : `ecran etat | head -3` ferme le tube avant la fin, ce qui ne
    // doit ni paniquer ni ressembler à un échec (l'ancien outil remettait SIGPIPE à son défaut).
    let mut sortie = vec![format!("ecran v3 : {service}")];
    // Délégation zéro (12/11/2026) : tout est en Rust, plus rien ne passe par l'ancien outil.
    sortie.push(format!("  en Rust : {}", portees::en_rust().join(", ")));
    let e = Etat::depuis_env();
    let agent = identite::agent_courant();
    sortie.extend(lignes_etat(&e, &agent, pilote::secondes(SystemTime::now())));
    if let Some(a) = port.as_ref().ok().and_then(|p| action_du_service(*p)) {
        sortie.push(format!(
            "action en cours : {} depuis {} s — un autre geste est refusé jusqu'à sa fin (`ecran journal`)",
            decrire_action(&a),
            a.get("depuis_s").and_then(|x| x.as_f64()).unwrap_or(0.0).round()
        ));
    }
    // La fenêtre active et la souris, lues par le service (l'ancien outil interrogeait xdotool).
    let actif = port.as_ref().ok().and_then(|p| {
        let r = client::obtenir(*p, "/fenetres", Duration::from_secs(2)).ok()?;
        let v: Value = serde_json::from_slice(&r.corps).ok()?;
        let titre = v
            .get("fenetres")?
            .as_array()?
            .iter()
            .find(|f| f.get("active").and_then(|a| a.as_bool()) == Some(true))
            .and_then(|f| f.get("titre").and_then(|t| t.as_str()).map(String::from))
            .unwrap_or_else(|| "aucune".into());
        Some((titre, pointeur(*p)))
    });
    sortie.push(match actif {
        Some((titre, Some((x, y)))) => format!("fenêtre active : « {titre} » — souris {x},{y}"),
        Some((titre, None)) => format!("fenêtre active : « {titre} » — souris ?"),
        None => format!("fenêtre active : ? ({service})"),
    });
    let mut texte = sortie.join("\n");
    texte.push('\n');
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(texte.as_bytes());
    let _ = stdout.flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bac() -> (tempfile::TempDir, Etat) {
        let t = tempfile::tempdir().expect("temporaire");
        let e = Etat {
            dossier: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        std::fs::create_dir_all(&e.dossier).expect("etat");
        std::fs::create_dir_all(&e.reel).expect("reel");
        (t, e)
    }

    fn a(s: &[&str]) -> Demande {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser(&v[0], &v[1..])
    }

    #[test]
    fn lignes_analysees_comme_l_ancien_outil() {
        assert_eq!(a(&["prendre"]), Demande::Prendre { nom: None, bureau: Bureau::Defaut });
        assert_eq!(
            a(&["prendre", "codex"]),
            Demande::Prendre {
                nom: Some("codex".into()),
                bureau: Bureau::Defaut
            }
        );
        // `" ".join(args)` : tous les mots forment le nom.
        assert_eq!(
            a(&["prendre", "claude", "f97b"]),
            Demande::Prendre {
                nom: Some("claude f97b".into()),
                bureau: Bureau::Defaut
            }
        );
        // Le bureau du pilote : `--ici` (rester), `--bureau` (y passer tout de suite), avec ou sans nom.
        assert_eq!(a(&["prendre", "--ici"]), Demande::Prendre { nom: None, bureau: Bureau::Ici });
        assert_eq!(
            a(&["prendre", "codex", "--bureau"]),
            Demande::Prendre {
                nom: Some("codex".into()),
                bureau: Bureau::Pilote
            }
        );
        assert_eq!(
            a(&["prendre", "--ici", "--bureau"]),
            Demande::Refus("--ici et --bureau sont exclusifs".into())
        );
        assert_eq!(
            a(&["prendre", "--la"]),
            Demande::Refus("option inconnue pour `prendre` : --la\n  connues : --ici --bureau".into())
        );
        assert_eq!(a(&["rendre", "--x", "y"]), Demande::Rendre);
        assert_eq!(a(&["stop"]), Demande::Stop { forcer: false });
        assert_eq!(a(&["stop", "--forcer"]), Demande::Stop { forcer: true });
        assert_eq!(
            a(&["stop", "--force"]),
            Demande::Refus("option inconnue pour `stop` : --force\n  connues : --forcer".into())
        );
        assert_eq!(a(&["reprendre"]), Demande::Reprendre { raison: None });
        assert_eq!(
            a(&["reprendre", "--raison", "GO de l'utilisateur"]),
            Demande::Reprendre {
                raison: Some("GO de l'utilisateur".into())
            }
        );
        assert_eq!(
            a(&["reprendre", "--raison"]),
            Demande::Refus("--raison attend une valeur".into())
        );
        assert_eq!(
            a(&["reprendre", "--raison", "--x"]),
            Demande::Refus("--raison attend une valeur".into())
        );
        assert_eq!(
            a(&["reprendre", "--vite"]),
            Demande::Refus("option inconnue pour `reprendre` : --vite\n  connues : ".into())
        );
    }

    #[test]
    fn bureau_du_pilote_dit_a_l_agent() {
        let (_t, e) = bac();
        // Les numéros dits commencent à 1 (« Espace de travail 1 »), ceux des fichiers à 0.
        assert_eq!(numero(0), 1);
        assert_eq!(
            ligne_bascule(&json!({"pilote": 3, "origine": 0, "bascule": true, "cree": false})),
            "  bureau du pilote : 4 — tu y es ; l'utilisateur était sur le 1, `ecran stop` l'y ramène"
        );
        assert_eq!(
            ligne_bascule(&json!({"pilote": 1, "origine": 0, "bascule": true, "cree": true})),
            "  bureau du pilote : 2, créé — tu y es ; l'utilisateur était sur le 1, `ecran stop` l'y ramène"
        );
        assert_eq!(
            ligne_bascule(&json!({"pilote": 3, "origine": null, "bascule": false, "cree": false})),
            "  bureau du pilote : 4 — tu y es déjà (rien à rendre)"
        );
        assert!(ligne_bascule(&json!({})).contains("réponse illisible"));
        // `etat` : rien tant que rien n'est connu ; puis le bureau du pilote et celui à rendre.
        std::fs::write(e.chemin("pilote"), r#"{"agent":"claude","pid":1,"ts":0}"#).expect("pilote");
        assert_eq!(ligne_bureau(&e), None);
        assert!(!reservation_ici(&e));
        std::fs::write(e.chemin("bureau.json"), r#"{"pilote": 3, "origine": 0}"#).expect("bureau");
        assert_eq!(
            ligne_bureau(&e).as_deref(),
            Some("bureau du pilote : 4 — l'utilisateur était sur le 1, `ecran stop` l'y ramène")
        );
        std::fs::write(e.chemin("bureau.json"), r#"{"pilote": 3, "origine": null}"#).expect("bureau");
        assert_eq!(
            ligne_bureau(&e).as_deref(),
            Some("bureau du pilote : 4 (les applis lancées s'y ouvrent, agrandies)")
        );
        // `prendre --ici` : la réservation le porte, `etat` le dit.
        std::fs::write(e.chemin("pilote"), r#"{"agent":"claude","pid":1,"ts":0,"bureau":"ici"}"#).expect("pilote");
        assert!(reservation_ici(&e));
        assert_eq!(
            ligne_bureau(&e).as_deref(),
            Some("bureau : sur place (--ici) — les applis lancées s'ouvrent ici")
        );
    }

    #[test]
    fn stop_dit_ce_que_la_vue_est_devenue() {
        let (_t, e) = bac();
        let court = Duration::from_millis(60);
        // Rien à rendre : rien à dire.
        assert_eq!(ligne_retour(&e, None, court), None);
        // Le service a ramené l'utilisateur.
        std::fs::write(
            e.chemin("bureau.json"),
            r#"{"pilote": 3, "origine": null, "retour": {"ts": 1.0, "vers": 0, "raison": "retour"}}"#,
        )
        .expect("bureau");
        assert_eq!(ligne_retour(&e, Some(0), court).as_deref(), Some("  ↩ L'utilisateur retrouve son bureau (1)"));
        // … et le focus rendu à sa fenêtre d'avant (relu par le service) : une seconde ligne, la première inchangée.
        let avec_focus = |focus: &str| {
            std::fs::write(
                e.chemin("bureau.json"),
                format!(r#"{{"pilote": 3, "origine": null, "retour": {{"ts": 1.0, "vers": 0, "raison": "retour", "focus": {focus}}}}}"#),
            )
            .expect("bureau");
            ligne_retour(&e, Some(0), court).expect("ligne")
        };
        assert_eq!(
            avec_focus(r#"{"issue": "rendu", "fenetre": 16777219, "active": 16777219}"#),
            "  ↩ L'utilisateur retrouve son bureau (1)\n  ↩ sa fenêtre d'avant (0x01000003) a le focus"
        );
        assert!(avec_focus(r#"{"issue": "deja", "fenetre": 16777219, "active": 16777219}"#).ends_with("a le focus"));
        let l = avec_focus(r#"{"issue": "laisse", "fenetre": 16777219, "active": 18874372}"#);
        assert!(l.contains("reste à la fenêtre active de son bureau (0x01200004)"), "{l}");
        assert!(l.contains("on ne la lui reprend pas"), "{l}");
        let l = avec_focus(r#"{"issue": "echec", "fenetre": 16777219, "active": 14680067, "detail": "toujours pas active"}"#);
        assert!(l.ends_with("⚠ sa fenêtre d'avant (0x01000003) n'a pas repris le focus : toujours pas active"), "{l}");
        // La vue a rechangé de bureau entre-temps : rien de plus à dire.
        assert_eq!(
            avec_focus(r#"{"issue": "vue", "fenetre": 16777219, "active": 0}"#),
            "  ↩ L'utilisateur retrouve son bureau (1)"
        );
        // Sous STOP : on ne change plus de bureau, et on le dit.
        std::fs::write(
            e.chemin("bureau.json"),
            r#"{"pilote": 3, "origine": null, "retour": {"ts": 1.0, "vers": null, "raison": "stop"}}"#,
        )
        .expect("bureau");
        assert_eq!(
            ligne_retour(&e, Some(0), court).as_deref(),
            Some("  (arrêt en vigueur : la vue ne bouge plus, pas de retour au bureau 1)")
        );
        // L'utilisateur avait déjà changé de bureau : silence.
        std::fs::write(
            e.chemin("bureau.json"),
            r#"{"pilote": 3, "origine": null, "retour": {"ts": 1.0, "vers": null, "raison": "ailleurs"}}"#,
        )
        .expect("bureau");
        assert_eq!(ligne_retour(&e, Some(0), court), None);
        // Le service n'a rien fait dans le délai (arrêté ?) : averti.
        std::fs::write(e.chemin("bureau.json"), r#"{"pilote": 3, "origine": 0}"#).expect("bureau");
        let l = ligne_retour(&e, Some(0), court).expect("avertissement");
        assert!(l.contains("n'a pas été ramené sur son bureau (1)"), "{l}");
    }

    #[test]
    fn jamais_de_notification_depuis_un_essai() {
        let (_t, e) = bac();
        assert!(!e.est_reel());
        assert!(notification(&e, "Pilote ecran : stop force", "x a libéré y", Some("sujet-fictif".into())).is_none());
        // Le « poste réel » simulé (dossier d'état = dossier réel) : la commande est construite, jamais lancée ici.
        let reel = Etat {
            dossier: e.reel.clone(),
            reel: e.reel.clone(),
        };
        let (c, config) = notification(&reel, "Pilote écran : STOP levé", "a\nb", Some(" sujet-fictif \n".into()))
            .expect("commande");
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(c.get_program(), "curl");
        // Relecture du 12/11 : le sujet n'est JAMAIS en argument (lisible dans /proc) — seulement sur l'entrée standard.
        assert_eq!(args, vec!["--config", "-"], "{args:?}");
        assert!(config.contains("url = \"https://ntfy.sh/sujet-fictif\""), "{config}");
        assert!(config.contains("header = \"Title: Pilote cran : STOP lev\""), "titre ASCII : {config}");
        assert!(config.contains("data = \"ab\""), "caractères de contrôle ôtés : {config}");
        assert!(config.contains("header = \"Priority: low\""));
        // Sujet absent ou douteux : rien.
        assert!(notification(&reel, "t", "x", None).is_none());
        assert!(notification(&reel, "t", "x", Some("a/b?c".into())).is_none());
    }

    fn ecrire_poste(e: &Etat, v: Value) {
        let mut v = v;
        v["ts"] = json!(pilote::secondes(SystemTime::now()));
        std::fs::write(e.chemin("poste.json"), v.to_string()).expect("poste.json");
    }

    #[test]
    fn etat_au_format_de_l_ancien_outil() {
        let (_t, e) = bac();
        let t = pilote::secondes(SystemTime::now());
        // Rien : cadre absent, aucune vue (et pas de ligne de réservation, comme l'ancien outil).
        assert_eq!(lignes_etat(&e, "claude", t), vec!["cadre : absent", "dernière vue : aucune"]);
        // Réservé, cadre affiché, vigie avec 6 périphériques.
        std::fs::write(e.chemin("pilote"), r#"{"agent":"claude","pid":1,"ts":0}"#).expect("pilote");
        std::fs::write(e.chemin("actif"), "x").expect("actif");
        std::fs::write(e.chemin("pret"), format!("{} {t}", std::process::id())).expect("pret");
        std::fs::write(e.chemin("vigie"), format!("{} {t:.0} 6", std::process::id())).expect("vigie");
        ecrire_poste(&e, json!({"essai": false, "cadre": {"affiche": true, "mode": "pilote"},
                                "vigie": {"armee": true, "pointeur": true, "peripheriques": 6}}));
        let l = lignes_etat(&e, "claude", t);
        assert_eq!(
            l[0],
            "cadre : actif · vigie : active (6 périphérique(s) : clics, molette, et clavier pendant une frappe d'agent)"
        );
        assert_eq!(l[1], "écran réservé par : « claude » (inactif depuis 0 s)  ← c'est toi");
        assert_eq!(lignes_etat(&e, "codex", t)[1], "écran réservé par : « claude » (inactif depuis 0 s)  ← PAS toi");
        // Aucun périphérique physique lu : le texte « ABSENTE » de l'ancien outil (le pointeur reste surveillé).
        std::fs::write(e.chemin("vigie"), format!("{} {t:.0} 0", std::process::id())).expect("vigie");
        assert_eq!(
            lignes_etat(&e, "claude", t)[0],
            "cadre : actif · vigie : ABSENTE — seuls les déplacements de la souris arrêtent (clics, molette, clavier non surveillés)"
        );
        ecrire_poste(&e, json!({"essai": true, "cadre": {"affiche": true, "mode": "pilote"},
                                "vigie": {"armee": true, "pointeur": true, "peripheriques": 0}}));
        assert!(lignes_etat(&e, "claude", t)[0].ends_with("[essai : les périphériques physiques ne sont jamais lus]"));
        // STOP, action en cours, dernière vue.
        std::fs::write(e.chemin("stop"), "[vigie] clic de l'utilisateur à 18:06:03\n").expect("stop");
        std::fs::write(e.chemin("occupe"), std::process::id().to_string()).expect("occupe");
        std::fs::write(
            e.chemin("elements.json"),
            // 12,5 s : l'âge est tronqué (comme `int()` de l'ancien outil) ; 12,0 tomberait parfois à 11,99….
            json!({"ts": t - 12.5, "fenetre": "Calculatrice", "elements": [1, 2, 3]}).to_string(),
        )
        .expect("elements");
        let l = lignes_etat(&e, "claude", t);
        assert_eq!(
            l[2],
            "⛔ STOP : [vigie] clic de l'utilisateur à 18:06:03\n   (seul `ecran reprendre`, après le GO de l'utilisateur, le lève)"
        );
        assert_eq!(l[3], "action en cours : oui");
        assert_eq!(l[4], "dernière vue : « Calculatrice », 3 éléments, il y a 12 s");
        std::fs::write(e.chemin("occupe"), "999999999").expect("occupe");
        assert_eq!(lignes_etat(&e, "claude", t)[3], "action en cours : non (fichier orphelin)");
    }

    #[test]
    fn etat_dit_une_reservation_sans_cadre_et_une_vigie_sans_capteur() {
        let (_t, e) = bac();
        let t = pilote::secondes(SystemTime::now());
        std::fs::write(e.chemin("pilote"), r#"{"agent":"claude","pid":1,"ts":0}"#).expect("pilote");
        std::fs::write(e.chemin("actif"), "x").expect("actif");
        // Pas de `pret`, pas de `poste.json` : le service ne tient pas le cadre.
        let l = lignes_etat(&e, "claude", t);
        assert!(l[0].starts_with("cadre : absent — écran réservé SANS cadre : aucune action ne partira"), "{}", l[0]);
        assert!(l[0].contains("le service ecran ne tient pas le cadre"), "{}", l[0]);
        // Le service dit pourquoi.
        ecrire_poste(&e, json!({"cadre": {"affiche": false, "erreur": "X11 :1 injoignable"},
                                "vigie": {"armee": false, "pointeur": false}}));
        assert!(lignes_etat(&e, "claude", t)[0].contains("X11 :1 injoignable"));
        // Un `pret` périmé (service figé) ne vaut pas un cadre.
        std::fs::write(e.chemin("pret"), format!("{} {t}", std::process::id())).expect("pret");
        let f = std::fs::File::options().write(true).open(e.chemin("pret")).expect("pret");
        f.set_modified(SystemTime::now() - Duration::from_secs(30)).expect("date");
        assert!(!pilote::cadre_pret(&e), "pret de 30 s : périmé");
        // Cadre affiché mais aucun capteur : dit en clair.
        std::fs::write(e.chemin("pret"), format!("{} {t}", std::process::id())).expect("pret");
        ecrire_poste(&e, json!({"cadre": {"affiche": true, "mode": "pilote"}, "vigie": {"armee": false, "pointeur": false}}));
        assert_eq!(
            lignes_etat(&e, "claude", t)[0],
            "cadre : actif · vigie : ABSENTE — aucun arrêt d'urgence : toute action est refusée"
        );
    }

    #[test]
    fn rearme_seulement_cadre_orange_vigie_armee_et_pret_frais() {
        let (_t, e) = bac();
        let t = pilote::secondes(SystemTime::now());
        assert!(!rearme(&e), "rien");
        std::fs::write(e.chemin("pret"), format!("{} {t}", std::process::id())).expect("pret");
        ecrire_poste(&e, json!({"cadre": {"affiche": true, "mode": "arret"}, "vigie": {"armee": false, "pointeur": true}}));
        assert!(!rearme(&e), "encore rouge");
        ecrire_poste(&e, json!({"cadre": {"affiche": true, "mode": "pilote"}, "vigie": {"armee": false, "pointeur": true}}));
        assert!(!rearme(&e), "vigie pas encore armée");
        ecrire_poste(&e, json!({"cadre": {"affiche": true, "mode": "pilote"}, "vigie": {"armee": true, "pointeur": true}}));
        assert!(rearme(&e));
        std::fs::remove_file(e.chemin("pret")).expect("rm");
        assert!(!rearme(&e), "sans pret");
    }
}
