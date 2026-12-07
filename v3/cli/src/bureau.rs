//! Fenêtres et applis : `fenetre MOTIF | 0xID` (par le service, `POST /fenetre`) et `lancer CMD [ARGS…]`
//! (`etat` est dans `poste.rs`).

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use ecran_commun::Code;
use serde_json::{json, Value};

use crate::agir::{affichage_du_service, controler_service, enveloppe_refus, rendre};
use crate::pilote::{self, Etat};
use crate::{client, identite, regarder};

fn echec(code: i32, m: impl AsRef<str>) -> i32 {
    eprintln!("✗ {}", m.as_ref());
    code
}

/// Réserve l'écran (ou refuse) avant un geste, comme pour `/agir` ; rend le verrou à tenir pendant le geste.
fn reserver(etat: &Etat, agent: &str, port: u16, verbe: &str) -> Result<pilote::Verrou, i32> {
    // Le service visé doit tenir le même dossier d'état (et le même mode) que la commande, AVANT toute réservation.
    let affichage = match controler_service(port) {
        Ok(a) if etat.est_reel() => a,
        Ok(_) => None,
        Err(m) => return Err(echec(1, m)),
    };
    pilote::preparer_action(etat, agent, affichage.as_deref())
        .map_err(|r| rendre(&enveloppe_refus(verbe, r), false))
}

/// Active une fenêtre par le service : `Ok(réponse)` si elle est active (relu), `Err(code)` après avoir imprimé
/// l'échec.
fn activer(
    port: u16,
    agent: &str,
    motif: &str,
    dans: Option<&str>,
    agrandir: bool,
    bureau: bool,
) -> Result<Value, i32> {
    // `bureau` : la fenêtre vient d'être ouverte par `lancer` — le service la place sur le bureau du pilote (sauf
    // réservation prise avec `--ici`, et jamais une fenêtre de l'utilisateur).
    let corps = json!({"motif": motif, "lecteur": agent, "dans": dans, "agrandir": agrandir, "bureau": bureau,
                       "etat": identite::dossier_etat().to_string_lossy()});
    let r = client::poster(
        port,
        "/fenetre",
        corps.to_string().as_bytes(),
        Duration::from_secs(15),
    )
    .map_err(|m| echec(1, format!("{m} : rien n'est parti")))?;
    let v: Value = serde_json::from_slice(&r.corps).map_err(|_| {
        echec(
            1,
            format!(
                "réponse illisible du service (HTTP {}) : effet inconnu",
                r.code
            ),
        )
    })?;
    if r.code != 200 {
        let e = v.get("erreur").and_then(|x| x.as_str()).unwrap_or("refusé");
        return Err(echec(1, format!("fenetre : {e} (HTTP {})", r.code)));
    }
    if let Some(a) = v.get("avertissement").and_then(|x| x.as_str()) {
        eprintln!("⚠ {a}");
    }
    let code = v.get("code").and_then(|x| x.as_u64()).unwrap_or(1) as u8;
    if code != 0 {
        let mut env = ecran_commun::Enveloppe::usage(
            "fenetre",
            v.get("message")
                .and_then(|x| x.as_str())
                .unwrap_or("refusé"),
        );
        env.code_sortie = Code::depuis(code);
        env.suite = v.get("suite").and_then(|x| x.as_str()).map(String::from);
        return Err(rendre(&env, false));
    }
    Ok(v)
}

/// `ecran fenetre MOTIF | 0xID` : « ✓ fenêtre activée : TITRE (0xID) » sur stdout (contrat F5).
pub fn fenetre(motif: &str, dans: Option<&str>) -> i32 {
    let port = match identite::port_service() {
        Ok(p) => p,
        Err(m) => return echec(1, m),
    };
    let etat = Etat::depuis_env();
    let agent = identite::agent_courant();
    let verrou = match reserver(&etat, &agent, port, "fenetre") {
        Ok(v) => v,
        Err(c) => return c,
    };
    let r = activer(port, &agent, motif, dans, false, false);
    drop(verrou);
    match r {
        Ok(v) => {
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            println!("✓ fenêtre activée : {} ({})", s("titre"), s("id"));
            0
        }
        Err(c) => c,
    }
}

/// Ce que `lancer` dit du changement de bureau fait AVANT le lancement (`POST /bureau`) : la vue est passée sur le
/// bureau du pilote, ou il est indisponible. Rien si elle y était déjà.
pub fn lignes_bascule(bascule: Option<&Value>, sans_bureau: Option<&str>) -> Vec<String> {
    if let Some(m) = sans_bureau {
        return vec![format!(
            "  ⚠ bureau du pilote indisponible ({m}) : l'appli s'ouvre sur le bureau courant"
        )];
    }
    let Some(b) = bascule else {
        return vec![];
    };
    let n = |k: &str| b.get(k).and_then(|x| x.as_u64());
    match (b.get("bascule").and_then(|x| x.as_bool()), n("pilote"), n("origine")) {
        (Some(true), Some(p), Some(o)) => vec![format!(
            "  la vue est passée sur le bureau du pilote ({}{}) ; l'utilisateur était sur le {}, `ecran stop` l'y ramène",
            crate::poste::numero(p),
            if b.get("cree").and_then(|x| x.as_bool()) == Some(true) { ", créé" } else { "" },
            crate::poste::numero(o)
        )],
        _ => vec![],
    }
}

/// Ce que `lancer` dit de la fenêtre d'après la réponse de `/fenetre` : la fin de la ligne « fenêtre activée… »
/// (le bureau où elle est retenue), et un avertissement si elle n'a pas pu y être amenée. `attendu` : le bureau du
/// pilote était en jeu (pas `prendre --ici`). Rien pour une fenêtre de l'utilisateur ou sous `--ici`.
pub fn suite_bureau(b: Option<&Value>, attendu: bool) -> (String, Option<String>) {
    let Some(b) = b.filter(|b| b.is_object()) else {
        return (String::new(), None);
    };
    if let Some(e) = b.get("erreur").and_then(|x| x.as_str()) {
        return (
            String::new(),
            attendu.then(|| format!("  ⚠ la fenêtre n'a pas pu être retenue sur le bureau du pilote ({e})")),
        );
    }
    match b.get("pilote").and_then(|x| x.as_u64()) {
        Some(p) => (
            format!(" — sur le bureau du pilote ({})", crate::poste::numero(p)),
            None,
        ),
        None => (String::new(), None),
    }
}

fn nom_unite(cmd: &str, maintenant: SystemTime) -> String {
    let base: String = std::path::Path::new(cmd)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| cmd.to_string())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    format!("pilote-app-{base}-{}", pilote::secondes(maintenant) as u64)
}

/// `ecran lancer CMD [ARGS…]` : arguments TELS QUELS, processus détaché qui survit à `ecran` et à `ecran stop`.
/// - poste réel : unité transitoire `systemd-run --user --unit=pilote-app-<nom>-<epoch>` (`ecran.py:cmd_lancer`),
///   avec l'affichage DU SERVICE ;
/// - essai (banc) : processus détaché (nouveau groupe), environnement du banc hérité — un `systemd-run --user` le
///   sortirait du banc (bus et affichage du poste, arrêt hors de `banc.sh demonter`).
///
/// Le BUREAU DU PILOTE (01-conception § 2 ter ; pas avec `prendre --ici`) : la vue y passe AVANT le lancement, pour
/// que la fenêtre y naisse (une fenêtre n'est jamais déplacée pendant son animation d'ouverture : mutter la laisse
/// alors à moitié affichée et sourde aux clics, mesuré au banc). Sans bureau libre : dit, et l'appli s'ouvre ici.
///
/// Puis : nouvelle(s) fenêtre(s) attendue(s) 4 s (`GET /fenetres`), la première fenêtre d'appli retenue sur le
/// bureau du pilote (jamais une fenêtre de l'utilisateur), activée et agrandie (`--sans-agrandir` avant CMD pour la laisser
/// telle).
/// Un Chrome (ou Chromium) lancé SANS son propre profil (`--user-data-dir=`) : le lanceur passerait l'adresse au
/// Chrome déjà ouvert au profil par défaut — celui de l'utilisateur, avec ses sessions — puis s'arrêterait (relecture du
/// 12/11 : « ✓ lancé », ou « s'est arrêté aussitôt » qui faisait relancer et rouvrir la page une deuxième fois).
pub fn chrome_sans_profil(args: &[String]) -> bool {
    let Some(prog) = args.first() else {
        return false;
    };
    let nom = std::path::Path::new(prog)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let chrome = matches!(
        nom.as_str(),
        "google-chrome" | "google-chrome-stable" | "google-chrome-beta" | "chrome" | "chromium" | "chromium-browser"
    );
    chrome && !args.iter().any(|a| a.starts_with("--user-data-dir="))
}

pub fn lancer(args: &[String], agrandir: bool) -> i32 {
    if chrome_sans_profil(args) {
        return echec(
            1,
            "un Chrome sans son propre profil (--user-data-dir=…) ouvrirait la page dans le Chrome déjà ouvert — celui de \
             l'utilisateur, avec ses sessions : rien n'est lancé\n  → `ecran navigateur ouvrir URL` (ton navigateur, visible, à toi)",
        );
    }
    let port = match identite::port_service() {
        Ok(p) => p,
        Err(m) => return echec(1, m),
    };
    let etat = Etat::depuis_env();
    let agent = identite::agent_courant();
    let journal = |sortie: i32, fenetre: &str| {
        pilote::journaliser(&etat, &agent, "lancer", args, sortie, fenetre);
    };
    let avant: Vec<String> = match regarder::lister_fenetres(port) {
        Ok(l) => l
            .iter()
            .filter_map(|f| f.get("id").and_then(|x| x.as_str()).map(String::from))
            .collect(),
        Err(m) => {
            return echec(
                1,
                format!("fenêtres illisibles (127.0.0.1:{port}) : {m} — rien n'est lancé"),
            )
        }
    };
    let verrou = match reserver(&etat, &agent, port, "lancer") {
        Ok(v) => v,
        Err(c) => return c,
    };
    // Le bureau du pilote d'abord : l'appli s'ouvrira directement dessus.
    let (mut bascule, mut sans_bureau): (Option<Value>, Option<String>) = (None, None);
    if !crate::poste::reservation_ici(&etat) {
        match crate::poste::demander_bureau(&etat, &agent) {
            Ok(v) => bascule = Some(v),
            Err(m) => sans_bureau = Some(m),
        }
    }
    let unite = nom_unite(&args[0], SystemTime::now());
    // Le port de débogage demandé répond-il DÉJÀ (un navigateur ouvert, peut-être celui de l'utilisateur) ? Relevé AVANT le
    // lancement : un tel navigateur ne sera pas inscrit au registre (relecture du 12/11, « provenance trompée »).
    let port_deja_tenu = crate::navigateur::port_demande(args).is_some_and(|p| !crate::navigateur::port_libre(p));
    let mut enfant = None;
    if etat.est_reel() {
        let Some(affichage) = affichage_du_service(port) else {
            journal(1, "");
            return echec(
                1,
                "affichage du service inconnu (`/sante`) : rien n'est lancé",
            );
        };
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--quiet", "--collect", &format!("--unit={unite}")])
            .arg(format!("--setenv=DISPLAY={affichage}"));
        c.arg(format!("--setenv=XAUTHORITY={}", pilote::xauthority()));
        c.arg("--").args(args);
        match pilote::executer_borne(&mut c, Duration::from_secs(15)) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                journal(1, "");
                return echec(
                    1,
                    format!("lancement : {}", String::from_utf8_lossy(&o.stderr).trim()),
                );
            }
            Err(m) => {
                journal(1, "");
                return echec(1, format!("lancement : {m}"));
            }
        }
    } else {
        // Essai : l'appli doit s'ouvrir sur l'affichage DU BANC (celui du service), jamais sur l'écran réel par un
        // DISPLAY hérité du terminal (relecture du 11/11) ; ni sur le bus de session du poste.
        let aff = match affichage_du_service(port) {
            Some(a) => a,
            None => {
                journal(1, "");
                return echec(1, "affichage du service inconnu (`/sante`) : rien n'est lancé");
            }
        };
        let numero = aff
            .strip_prefix(':')
            .and_then(|r| r.split('.').next())
            .and_then(|n| n.parse::<u32>().ok());
        if !numero.is_some_and(|n| n >= 90) {
            journal(1, "");
            return echec(
                1,
                format!("essai : le service est sur l'affichage {aff}, pas un banc (:90 à :999) — rien n'est lancé"),
            );
        }
        if let Ok(d) = std::env::var("DISPLAY") {
            if !d.is_empty() && d != aff {
                journal(1, "");
                return echec(
                    1,
                    format!("essai : DISPLAY={d} ≠ l'affichage du service {aff} — rien n'est lancé (lance la commande DANS le banc)"),
                );
            }
        }
        let bus_reel = format!("unix:path=/run/user/{}/bus", identite::uid());
        if std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|b| b.starts_with(&bus_reel)) {
            journal(1, "");
            return echec(
                1,
                "essai : bus de session du POSTE hérité — rien n'est lancé (lance la commande DANS le banc)",
            );
        }
        let sortie = std::fs::File::create(etat.chemin(&format!("{unite}.log")));
        let (o, e) = match sortie.and_then(|f| f.try_clone().map(|g| (f, g))) {
            Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
            Err(_) => (Stdio::null(), Stdio::null()),
        };
        match Command::new(&args[0])
            .args(&args[1..])
            .env("DISPLAY", &aff)
            .stdin(Stdio::null())
            .stdout(o)
            .stderr(e)
            .process_group(0)
            .spawn()
        {
            Ok(c) => enfant = Some(c),
            Err(err) => {
                journal(1, "");
                return echec(1, format!("lancement : {err}"));
            }
        }
    }
    // Une fenêtre GTK met du temps : 4 s au plus.
    let fin = Instant::now() + Duration::from_secs(4);
    let mut nouvelles: Vec<Value> = vec![];
    while Instant::now() < fin {
        if let Ok(l) = regarder::lister_fenetres(port) {
            nouvelles = l
                .into_iter()
                .filter(|f| {
                    f.get("id")
                        .and_then(|x| x.as_str())
                        .is_some_and(|id| !avant.iter().any(|a| a == id))
                })
                .collect();
            if !nouvelles.is_empty() {
                break;
            }
        }
        if let Some(c) = enfant.as_mut() {
            // Un lanceur qui passe la main à une instance déjà ouverte s'arrête aussitôt : ce n'est un échec que
            // s'il rend un code d'erreur (sinon on attend la fenêtre nouvelle jusqu'au bout des 4 s).
            if let Ok(Some(st)) = c.try_wait().map(|r| r.filter(|st| !st.success())) {
                drop(verrou);
                journal(1, "");
                let trace = std::fs::read_to_string(etat.chemin(&format!("{unite}.log")))
                    .unwrap_or_default();
                let fin_trace: Vec<&str> = trace.lines().rev().take(5).collect();
                return echec(
                    1,
                    format!(
                        "« {} » s'est arrêté aussitôt ({st}){}",
                        args.join(" "),
                        if fin_trace.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "\n{}",
                                fin_trace.into_iter().rev().collect::<Vec<_>>().join("\n")
                            )
                        }
                    ),
                );
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if etat.est_reel() && nouvelles.is_empty() {
        // `systemd-run` rend 0 dès que le job est accepté : une appli morte aussitôt donnait « ✓ lancé ». Une fenêtre
        // nouvelle suffit en revanche (le lanceur a pu passer la main à une instance déjà ouverte, puis s'arrêter :
        // `--new-window` d'un profil Chrome ouvert) — le dire en échec ferait relancer l'agent, et ouvrir deux fois.
        let actif = pilote::executer_borne(
            Command::new("systemctl").args(["--user", "is-active", &unite]),
            Duration::from_secs(5),
        )
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
        if actif != "active" && actif != "activating" {
            drop(verrou);
            journal(1, "");
            let j = pilote::executer_borne(
                Command::new("journalctl").args([
                    "--user",
                    "-u",
                    &unite,
                    "-n",
                    "5",
                    "--no-pager",
                    "-o",
                    "cat",
                ]),
                Duration::from_secs(5),
            )
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
            return echec(
                1,
                format!(
                    "« {} » s'est arrêté aussitôt ({actif}){}",
                    args.join(" "),
                    if j.is_empty() {
                        String::new()
                    } else {
                        format!("\n{j}")
                    }
                ),
            );
        }
    }
    // Un navigateur lancé avec son profil et son port de débogage (la forme de la recette des impôts) : inscrit au
    // registre des navigateurs AVANT d'activer sa fenêtre — sa provenance en fait un navigateur d'agent (décision 1
    // du 12/11), dans un banc comme sur le poste ; sans cela sa fenêtre serait tenue pour celle de l'utilisateur.
    let inscription = crate::navigateur::inscrire_lance(
        &etat,
        &agent,
        args,
        etat.est_reel().then_some(unite.as_str()),
        Duration::from_secs(6),
        port_deja_tenu,
    );
    let ou = match &enfant {
        Some(c) => format!("processus {}", c.id()),
        None => format!("unité {unite}"),
    };
    // Le processus détaché vit sans nous : on ne l'attend pas (il est rattaché à init à notre sortie).
    drop(enfant);
    let titre = |f: &Value| {
        f.get("titre")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut lignes = vec![format!("✓ lancé : {}  [{ou}]", args.join(" "))];
    lignes.extend(lignes_bascule(bascule.as_ref(), sans_bureau.as_deref()));
    match &inscription {
        Some(Ok(p)) => lignes.push(format!(
            "  navigateur inscrit au registre (port de débogage {p}) : il est à toi, `ecran aller`, `ecran onglets`… le pilotent"
        )),
        Some(Err(m)) => lignes.push(format!("  ⚠ {m}")),
        None => {}
    }
    let mut fenetre_journal = String::new();
    let mut arret: Option<i32> = None;
    if nouvelles.is_empty() {
        lignes
            .push("  ⚠ aucune fenêtre nouvelle après 4 s — `ecran fenetres` pour vérifier".into());
    } else {
        lignes.push(format!(
            "  nouvelle(s) fenêtre(s) : {}",
            nouvelles
                .iter()
                .map(|f| format!("« {} »", titre(f)))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        let appli = nouvelles
            .iter()
            .find(|f| f.get("normale").and_then(|x| x.as_bool()).unwrap_or(false))
            .or(nouvelles.first());
        if let Some(f) = appli {
            let id = f
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            match activer(port, &agent, &id, None, agrandir, true) {
                Ok(v) => {
                    fenetre_journal = titre(f);
                    let agrandie = v.get("agrandie").and_then(|x| x.as_bool());
                    let (ou_bureau, avert) = suite_bureau(v.get("bureau"), bascule.is_some());
                    lignes.push(format!(
                        "  fenêtre activée{} : « {} » ({id}){ou_bureau}",
                        match agrandie {
                            Some(true) => " et agrandie",
                            Some(false) => " (agrandissement non confirmé)",
                            None => "",
                        },
                        titre(f)
                    ));
                    lignes.extend(avert);
                }
                // STOP (3) ou réservé par un autre (4) à l'activation : l'appli reste ouverte, mais rien d'autre
                // n'est fait et le code le dit (succès = code 0 sans ⛔, contrat F7).
                Err(c @ (3 | 4)) => {
                    lignes.push("  ⛔ activation arrêtée (STOP ou écran réservé) : rien d'autre n'est fait".into());
                    arret = Some(c);
                }
                Err(_) => lignes.push(
                    "  → `ecran fenetre <titre>` avant d'agir (le focus n'est pas garanti)".into(),
                ),
            }
        }
    }
    drop(verrou);
    if let Some(c) = arret {
        journal(c, &fenetre_journal);
        lignes[0] = format!("⛔ lancé, mais arrêté : {}  [{ou}]", args.join(" "));
        eprintln!("{}", lignes.join("\n"));
        return c;
    }
    journal(0, &fenetre_journal);
    println!("{}", lignes.join("\n"));
    0
}

#[cfg(test)]
mod tests {

    /// Relecture du 12/11 : `ecran lancer google-chrome URL` (que le README proposait) ouvrait la page dans le Chrome
    /// de l'utilisateur. Un Chrome sans `--user-data-dir=` est refusé ; avec son profil, il passe (recette des impôts).
    #[test]
    fn chrome_sans_son_profil_refuse() {
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<String>>();
        assert!(chrome_sans_profil(&v(&["google-chrome", "https://exemple.invalid"])));
        assert!(chrome_sans_profil(&v(&["/opt/google/chrome/chrome", "--new-window"])));
        assert!(chrome_sans_profil(&v(&["chromium-browser"])));
        assert!(!chrome_sans_profil(&v(&["google-chrome", "--user-data-dir=/maison/x/.local/share/pilote-chrome", "--remote-debugging-port=9222"])));
        assert!(!chrome_sans_profil(&v(&["gnome-calculator"])));
        assert!(!chrome_sans_profil(&v(&["firefox", "https://exemple.invalid"])));
        assert!(!chrome_sans_profil(&[]));
    }

    use super::*;

    #[test]
    fn lancer_dit_ou_la_fenetre_s_est_ouverte() {
        // Pas de bureau du pilote en jeu (`prendre --ici`, fenêtre de l'utilisateur) : les lignes de toujours.
        assert!(lignes_bascule(None, None).is_empty());
        assert_eq!(suite_bureau(None, false), (String::new(), None));
        assert_eq!(suite_bureau(Some(&Value::Null), true), (String::new(), None));
        // La vue est passée sur le bureau du pilote avant le lancement.
        assert_eq!(
            lignes_bascule(Some(&json!({"pilote": 3, "origine": 0, "bascule": true, "cree": false})), None),
            vec!["  la vue est passée sur le bureau du pilote (4) ; l'utilisateur était sur le 1, `ecran stop` l'y ramène"]
        );
        assert_eq!(
            lignes_bascule(Some(&json!({"pilote": 1, "origine": 0, "bascule": true, "cree": true})), None),
            vec!["  la vue est passée sur le bureau du pilote (2, créé) ; l'utilisateur était sur le 1, `ecran stop` l'y ramène"]
        );
        // Elle y était déjà : rien à dire.
        assert!(lignes_bascule(Some(&json!({"pilote": 3, "origine": 0, "bascule": false, "cree": false})), None).is_empty());
        // Indisponible : dit, l'appli s'ouvre sur place.
        let l = lignes_bascule(None, Some("pas de bureau libre"));
        assert_eq!(l.len(), 1);
        assert!(l[0].contains("bureau du pilote indisponible (pas de bureau libre)"), "{l:?}");
        // La fenêtre retenue : la ligne dit sur quel bureau.
        let (ou, plus) = suite_bureau(Some(&json!({"pilote": 3, "origine": 0, "bascule": false, "cree": false, "fenetre": 77})), true);
        assert_eq!(ou, " — sur le bureau du pilote (4)");
        assert_eq!(plus, None);
        let (ou, plus) = suite_bureau(Some(&json!({"erreur": "fenêtre 0x4d toujours pas sur le bureau 3"})), true);
        assert_eq!(ou, "");
        assert!(plus.expect("avertissement").contains("n'a pas pu être retenue sur le bureau du pilote"));
    }

    #[test]
    fn unite_au_format_de_l_ancien_outil() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_762_890_000);
        assert_eq!(
            nom_unite("/usr/bin/google-chrome", t),
            "pilote-app-google-chrome-1762890000"
        );
        assert_eq!(nom_unite("mon appli", t), "pilote-app-mon_appli-1762890000");
        let long = "a".repeat(50);
        assert_eq!(
            nom_unite(&long, t).len(),
            "pilote-app--1762890000".len() + 32
        );
    }
}
