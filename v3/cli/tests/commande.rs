//! La commande `ecran` de bout en bout, SANS écran :
//! - plus aucune délégation à l'ancien outil (retirée le 12/11/2026 ; `ECRAN_ANCIEN` reste posé ici sur un faux outil
//!   pour prouver qu'il n'est jamais exécuté — voir aussi `delegation_zero.rs`) ;
//! - `cliquer` porté contre un FAUX service HTTP : texte sur stderr, JSON avec `--json`, code de sortie de l'enveloppe ;
//! - service injoignable, ligne mal formée refusée proprement.
//!
//! Toujours `PILOTE_ETAT` vers un dossier temporaire : jamais l'état réel.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const ECRAN: &str = env!("CARGO_BIN_EXE_ecran");

/// Un faux ancien outil : imprime en JSON ce qu'il a reçu, sort en 7.
const FAUX_ANCIEN: &str = r#"
import json, os, sys
entree = sys.stdin.read()
print(json.dumps({"args": sys.argv[1:], "stdin": entree, "agent": os.environ.get("PILOTE_AGENT"),
                  "marque": os.environ.get("MARQUE_ESSAI")}))
sys.exit(7)
"#;

struct Bac {
    _dir: tempfile::TempDir,
    etat: String,
    ancien: String,
}

fn bac() -> Bac {
    let dir = tempfile::tempdir().expect("dossier temporaire");
    let etat = dir.path().join("etat");
    std::fs::create_dir_all(&etat).expect("etat");
    let ancien = dir.path().join("faux_ancien.py");
    std::fs::write(&ancien, FAUX_ANCIEN).expect("faux ancien");
    Bac {
        etat: etat.to_string_lossy().to_string(),
        ancien: ancien.to_string_lossy().to_string(),
        _dir: dir,
    }
}

fn ecran(b: &Bac, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(ECRAN);
    c.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("PILOTE_ETAT", &b.etat)
        .env("PILOTE_AGENT", "essai")
        // Jamais le service du poste : un port fermé par défaut (port 1, rien n'y écoute) ; les tests qui veulent un
        // faux service le remplacent.
        .env("PILOTE_REGARD_PORT", "1")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut enfant = c.spawn().expect("lancer ecran");
    if let Some(s) = stdin {
        enfant
            .stdin
            .take()
            .expect("stdin")
            .write_all(s.as_bytes())
            .expect("écrire stdin");
    }
    enfant.wait_with_output().expect("attendre ecran")
}

fn texte(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// Finitions du 12/11/2026 : les formes anciennes de cible, `--coller`, `aide COMMANDE`, `journal` ne passent plus
/// par l'ancien outil (qui rendrait le code 7 ici) ; elles sont jugées par la commande elle-même.
#[test]
fn formes_anciennes_et_finitions_sans_l_ancien_outil() {
    let b = bac();
    let avec_ancien = [("ECRAN_ANCIEN", b.ancien.as_str())];
    let cas: &[(&[&str], i32, &str)] = &[
        // Les anciennes références partent au SERVICE (module image) : sans service, rien n'est parti.
        (&["cliquer", "12"], 1, "service injoignable"),
        (&["cliquer", "t3"], 1, "service injoignable"),
        (&["cliquer", "id:abc"], 1, "service injoignable"),
        (&["cliquer", "100", "200", "--img"], 1, "--img : pas d'image décrite (ecran.json)"),
        (&["cliquer", "e5", "--img"], 1, "--img ne s'utilise qu'avec des coordonnées X Y"),
        (&["aide", "cliqer"], 1, "commande inconnue « cliqer »"),
        (&["journal", "0"], 1, "N : minimum 1, reçu 0"),
        (&["commande-qui-n-existe-pas"], 1, "✗ commande inconnue : commande-qui-n-existe-pas"),
    ];
    for (args, code, message) in cas {
        let o = ecran(&b, args, None, &avec_ancien);
        assert_eq!(o.status.code(), Some(*code), "{args:?} : {}", texte(&o.stderr));
        assert!(texte(&o.stderr).contains(message), "{args:?} : {}", texte(&o.stderr));
        assert!(o.stdout.is_empty(), "{args:?} : rien de l'ancien outil sur stdout");
    }
    let o = ecran(&b, &["aide", "cliquer"], None, &avec_ancien);
    assert_eq!(o.status.code(), Some(0));
    assert!(texte(&o.stdout).starts_with("ecran cliquer eN | @\"texte\""), "{}", texte(&o.stdout));
    // Le journal d'un dossier vide : rien, code 0 ; puis ses lignes au format de l'ancien outil.
    let o = ecran(&b, &["journal"], None, &avec_ancien);
    assert_eq!((o.status.code(), texte(&o.stdout)), (Some(0), String::new()));
    std::fs::write(
        std::path::Path::new(&b.etat).join("journal.ndjson"),
        "{\"ts\": \"2026-11-12T08:00:00\", \"agent\": \"essai\", \"commande\": \"cliquer\", \"args\": [\"e5\"], \"sortie\": 0, \"fenetre\": \"Témoin\"}\n",
    )
    .expect("journal");
    let o = ecran(&b, &["journal", "5"], None, &avec_ancien);
    assert_eq!(
        texte(&o.stdout),
        "2026-11-12T08:00:00  essai    cliquer  {\"args\": [\"e5\"], \"sortie\": 0, \"fenetre\": \"Témoin\"}\n"
    );
    // `taper --coller` : porté — sans service, « rien n'est parti », et l'entrée standard n'est jamais recopiée.
    let o = ecran(&b, &["taper", "--stdin", "--coller"], Some("texte-fictif-a-coller"), &avec_ancien);
    assert_eq!(o.status.code(), Some(1), "{}", texte(&o.stderr));
    let sortie = format!("{}{}", texte(&o.stdout), texte(&o.stderr));
    assert!(sortie.contains("rien n'est parti") && !sortie.contains("texte-fictif-a-coller"), "{sortie}");
}

#[test]
fn verbe_nouveau_mal_forme_refuse_proprement() {
    let b = bac();
    let o = ecran(&b, &["survoler"], None, &[("ECRAN_ANCIEN", &b.ancien)]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        texte(&o.stderr).starts_with("✗ survoler : cible manquante"),
        "{}",
        texte(&o.stderr)
    );
}

/// Les anciennes références (`12`, `t3`, `id:…`) ne vont plus à l'ancien outil : elles partent au service, telles
/// quelles (`forme: ancienne`), qui les résout par la dernière vue du lecteur — y compris pour un verbe nouveau.
#[test]
fn anciennes_references_envoyees_au_service_jamais_a_l_ancien_outil() {
    let b = bac();
    for (args, brute) in [
        (vec!["cliquer", "12"], "12"),
        (vec!["cliquer", "t3", "--double"], "t3"),
        (vec!["cliquer", "id:e4"], "id:e4"),
        (vec!["survoler", "12"], "12"),
        (vec!["defiler", "bas", "3", "--a", "t4"], "t4"),
    ] {
        let (port, rx) = faux_service(ENVELOPPE_ECHEC.replace('\n', ""));
        let o = ecran(
            &b,
            &args,
            None,
            &[("PILOTE_REGARD_PORT", &port.to_string()), ("ECRAN_ANCIEN", &b.ancien)],
        );
        assert_eq!(o.status.code(), Some(2), "{args:?} : le code de l'enveloppe du service");
        let recu = rx.recv_timeout(Duration::from_secs(5)).expect("requête reçue par le service");
        assert!(recu.starts_with("POST /agir "), "{args:?} : {recu}");
        let corps = recu.split("\r\n\r\n").nth(1).expect("corps");
        let v: serde_json::Value = serde_json::from_str(corps).expect("JSON");
        assert_eq!(v["cible"]["forme"], "ancienne", "{args:?}");
        assert_eq!(v["cible"]["brute"], brute, "{args:?}");
    }
}

/// Les lectures par image partent au service (`POST /image/<sous-commande>`), arguments tels quels ; ce que le
/// service rend (sorties et code) est imprimé tel quel.
#[test]
fn lectures_par_image_acheminees_au_service() {
    let b = bac();
    for (args, route, transmis) in [
        (vec!["voir", "--sans-ocr", "--fenetre", "Logiciel métier V2"], "/image/voir", vec!["--sans-ocr", "--fenetre", "Logiciel métier V2"]),
        (vec!["texte", "--zone", "0", "0", "100", "100"], "/image/texte", vec!["--zone", "0", "0", "100", "100"]),
        (vec!["chercher", "Valider", "--exact"], "/image/chercher", vec!["Valider", "--exact"]),
        (vec!["lire", "t3"], "/image/lire", vec!["t3"]),
        (vec!["lire", "--zone", "1", "2", "3", "4"], "/image/lire", vec!["--zone", "1", "2", "3", "4"]),
        (vec!["diff", "--texte"], "/image/diff", vec!["--texte"]),
        (vec!["decrire", "--question", "Une erreur ?"], "/image/decrire", vec!["--question", "Une erreur ?"]),
        (vec!["captcha", "10", "20", "300", "80"], "/image/captcha", vec!["10", "20", "300", "80"]),
        (
            vec!["attendre", "--stable", "2", "--zone", "0", "0", "50", "50"],
            "/image/attendre",
            vec!["--stable", "2", "--zone", "0", "0", "50", "50"],
        ),
    ] {
        let reponse = r#"{"code":2,"stdout":"ETAT ok\n« Valider » : INTROUVABLE à l'écran\n","stderr":"⚠ zone rognée à l'écran : 60×40\n"}"#;
        let (port, rx) = faux_service(reponse.to_string());
        let o = ecran(
            &b,
            &args,
            None,
            &[("PILOTE_REGARD_PORT", &port.to_string()), ("ECRAN_ANCIEN", &b.ancien)],
        );
        assert_eq!(o.status.code(), Some(2), "{args:?} : {}", texte(&o.stderr));
        assert_eq!(texte(&o.stdout), "ETAT ok\n« Valider » : INTROUVABLE à l'écran\n", "{args:?}");
        assert_eq!(texte(&o.stderr), "⚠ zone rognée à l'écran : 60×40\n", "{args:?}");
        let recu = rx.recv_timeout(Duration::from_secs(5)).expect("requête reçue");
        assert!(recu.starts_with(&format!("POST {route} ")), "{args:?} : {recu}");
        let corps = recu.split("\r\n\r\n").nth(1).expect("corps");
        let v: serde_json::Value = serde_json::from_str(corps).expect("JSON");
        assert_eq!(v["args"], serde_json::json!(transmis), "{args:?}");
        assert_eq!(v["lecteur"], "essai");
        assert_eq!(v["etat"], b.etat.as_str());
    }
    // Sans service : une erreur claire, code 1, jamais l'ancien outil.
    let o = ecran(&b, &["voir"], None, &[("ECRAN_ANCIEN", &b.ancien)]);
    assert_eq!(o.status.code(), Some(1));
    assert!(texte(&o.stderr).starts_with("✗ voir : service injoignable"), "{}", texte(&o.stderr));
}

/// `cliquer X Y --img` : converti par le descripteur de la dernière image (`ecran.json` du dossier d'état), puis
/// envoyé comme un point écran ; sans image décrite, ou avec autre chose que X Y, refus avant tout appel.
#[test]
fn img_converti_par_le_descripteur_de_la_derniere_image() {
    let b = bac();
    let o = ecran(&b, &["cliquer", "100", "50", "--img"], None, &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(texte(&o.stderr).contains("--img : pas d'image décrite (ecran.json)"), "{}", texte(&o.stderr));
    let o = ecran(&b, &["cliquer", "e5", "--img"], None, &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(texte(&o.stderr).contains("--img ne s'utilise qu'avec des coordonnées X Y"), "{}", texte(&o.stderr));
    let maintenant = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("horloge")
        .as_secs_f64();
    std::fs::write(
        std::path::Path::new(&b.etat).join("ecran.json"),
        format!(r#"{{"ts": {maintenant}, "origine": [874, 418], "echelle": 0.5, "taille": [406, 302], "mode": "fenetre"}}"#),
    )
    .expect("ecran.json");
    let (port, rx) = faux_service(ENVELOPPE_ECHEC.replace('\n', ""));
    let o = ecran(&b, &["cliquer", "100", "50", "--img"], None, &[("PILOTE_REGARD_PORT", &port.to_string())]);
    assert_eq!(o.status.code(), Some(2));
    let recu = rx.recv_timeout(Duration::from_secs(5)).expect("requête reçue");
    let corps = recu.split("\r\n\r\n").nth(1).expect("corps");
    let v: serde_json::Value = serde_json::from_str(corps).expect("JSON");
    assert_eq!(v["cible"], serde_json::json!({"forme": "point", "x": 1074, "y": 518}));
}

/// En essai, la commande ne parle JAMAIS au service du poste (8793, 8792), même sans `PILOTE_REGARD_PORT` : refus
/// avant toute réservation.
#[test]
fn en_essai_jamais_le_service_du_poste() {
    let b = bac();
    for args in [
        vec!["cliquer", "e1"],
        vec!["regard"],
        vec!["fenetres"],
        vec!["lire", "e3"],
        vec!["attendre", "--texte", "x", "--max", "1"],
    ] {
        for port in ["8793", "8792", ""] {
            let o = ecran(&b, &args, None, &[("PILOTE_REGARD_PORT", port)]);
            assert_eq!(o.status.code(), Some(1), "{args:?} port {port:?}");
            assert!(
                texte(&o.stderr).contains("jamais appelé depuis un essai"),
                "{args:?} : {}",
                texte(&o.stderr)
            );
        }
    }
    assert!(
        !std::path::Path::new(&b.etat).join("pilote").exists(),
        "aucune réservation écrite"
    );
}

/// Un faux service : une seule requête, rend `reponse` ; transmet la requête reçue.
fn faux_service(reponse: String) -> (u16, mpsc::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("port libre");
    let port = l.local_addr().expect("adresse").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut lu = vec![];
            let mut buf = [0u8; 4096];
            // En-têtes puis corps (Content-Length).
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                lu.extend_from_slice(&buf[..n]);
                let t = String::from_utf8_lossy(&lu).to_string();
                if let Some(fin) = t.find("\r\n\r\n") {
                    let longueur = t
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().to_string())
                        })
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if lu.len() >= fin + 4 + longueur {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&lu).to_string());
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                reponse.len(),
                reponse
            );
        }
    });
    (port, rx)
}

const ENVELOPPE_ECHEC: &str = r#"{"ok":false,"geste":"cliquer","resume":"cliquer « Valider » (e12) : non fait, rien n'est parti",
"cible":{"ref":"e12","nom":"Valider","role":"bouton","source":"atspi"},"livraison":"non_envoye","effet":"sans_effet_probable",
"rejouable":true,"chemin":[{"barreau":"a1_atspi","resultat":"non_envoye","raison":"pas encore écrit"},
{"barreau":"a3_physique","resultat":"non_envoye","raison":"pas encore écrit"},
{"barreau":"a6_humain","resultat":"humain","raison":"non prévenu"}],"preuves":[],"apparus":[],
"suite":"rien n'est parti : relis l'écran","capture":null,"code_sortie":2,"duree_ms":3}"#;

#[test]
fn cliquer_porte_appelle_agir_et_rend_l_enveloppe() {
    let b = bac();
    let (port, recu) = faux_service(ENVELOPPE_ECHEC.replace('\n', ""));
    let o = ecran(
        &b,
        &["cliquer", "e12"],
        None,
        &[("PILOTE_REGARD_PORT", &port.to_string())],
    );
    assert_eq!(o.status.code(), Some(2), "code de l'enveloppe");
    let err = texte(&o.stderr);
    assert!(
        err.starts_with("✗ cliquer « Valider » (e12) : non fait, rien n'est parti — chemin : atspi : pas encore écrit · souris : pas encore écrit"),
        "{err}"
    );
    assert!(o.stdout.is_empty(), "un échec part sur stderr");
    let requete = recu
        .recv_timeout(Duration::from_secs(5))
        .expect("requête reçue");
    assert!(requete.starts_with("POST /agir HTTP/1.1\r\n"), "{requete}");
    assert!(
        requete.contains(&format!("Host: 127.0.0.1:{port}")),
        "{requete}"
    );
    assert!(requete.contains("Content-Type: application/json"));
    let corps = &requete[requete.find("\r\n\r\n").expect("corps") + 4..];
    let v: serde_json::Value = serde_json::from_str(corps).expect("corps JSON");
    assert_eq!(v["lecteur"], "essai");
    assert_eq!(v["geste"]["verbe"], "cliquer");
    assert_eq!(v["cible"], serde_json::json!({"forme": "ref", "id": "e12"}));
    assert_eq!(v["etat"], b.etat.as_str());
}

#[test]
fn cliquer_json_et_texte_et_point() {
    let b = bac();
    let (port, recu) = faux_service(ENVELOPPE_ECHEC.replace('\n', ""));
    let o = ecran(
        &b,
        &["cliquer", "@Valider", "--json"],
        None,
        &[("PILOTE_REGARD_PORT", &port.to_string())],
    );
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("JSON sur stdout");
    assert_eq!(v["ok"], false);
    assert_eq!(v["rejouable"], true);
    assert_eq!(v["livraison"], "non_envoye");
    let requete = recu.recv_timeout(Duration::from_secs(5)).expect("requête");
    assert!(
        requete.contains(r#""cible":{"forme":"texte","motif":"Valider"}"#),
        "{requete}"
    );
    let (port, recu) = faux_service(ENVELOPPE_ECHEC.replace('\n', ""));
    let _ = ecran(
        &b,
        &["cliquer", "1400", "900", "--droit"],
        None,
        &[("PILOTE_REGARD_PORT", &port.to_string())],
    );
    let requete = recu.recv_timeout(Duration::from_secs(5)).expect("requête");
    assert!(
        requete.contains(r#""cible":{"forme":"point","x":1400,"y":900}"#),
        "{requete}"
    );
    assert!(requete.contains(r#""bouton":"droit""#), "{requete}");
}

#[test]
fn succes_sur_stdout_sans_signe_d_arret() {
    let b = bac();
    let ok =
        r#"{"geste":"cliquer","resume":"cliqué « OK » (e3)","livraison":"envoye","effet":"verifie",
"chemin":[{"barreau":"a1_atspi","resultat":"reussi","raison":"action « click »"}],
"preuves":[{"quoi":"relu","detail":"boîte « Fini » apparue"}],"code_sortie":0}"#
            .replace('\n', "");
    let (port, _r) = faux_service(ok);
    let o = ecran(
        &b,
        &["cliquer", "e3"],
        None,
        &[("PILOTE_REGARD_PORT", &port.to_string())],
    );
    assert_eq!(o.status.code(), Some(0));
    let out = texte(&o.stdout);
    assert_eq!(
        out.trim_end(),
        "✓ cliqué « OK » (e3) — chemin : atspi (action « click ») — vérifié : boîte « Fini » apparue"
    );
    assert!(!out.contains('⛔') && !texte(&o.stderr).contains('⛔'));
}

#[test]
fn service_injoignable_code_1() {
    let b = bac();
    // Un port fermé : on le prend puis on le rend.
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("port")
        .local_addr()
        .expect("adresse")
        .port();
    let o = ecran(
        &b,
        &["cliquer", "e1"],
        None,
        &[("PILOTE_REGARD_PORT", &port.to_string())],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        texte(&o.stderr).contains("service injoignable"),
        "{}",
        texte(&o.stderr)
    );
}

/// `ecran aide | head -1` : un tube fermé par le lecteur ne doit jamais ressembler à un plantage (finitions du
/// 12/11 : la commande Rust paniquait « failed printing to stdout: Broken pipe », code 101 ; l'ancien outil
/// rétablissait SIGPIPE). Vingt essais : le lecteur (`true`) ferme le tube avant ou après l'écriture.
#[test]
fn tube_ferme_par_le_lecteur_sans_panique() {
    let b = bac();
    for _ in 0..20 {
        let o = Command::new("/bin/bash")
            .args(["-c", "\"$0\" aide | true; exit ${PIPESTATUS[0]}", ECRAN])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("PILOTE_ETAT", &b.etat)
            .env("PILOTE_REGARD_PORT", "1")
            .stdin(Stdio::null())
            .output()
            .expect("bash");
        let code = o.status.code();
        assert!(
            code == Some(0) || code == Some(141),
            "code {code:?} (0 : tout écrit ; 141 : arrêté par SIGPIPE) — {}",
            texte(&o.stderr)
        );
        assert!(!texte(&o.stderr).contains("panicked"), "{}", texte(&o.stderr));
    }
}
