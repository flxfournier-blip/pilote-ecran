//! `prendre`, `rendre`, `stop`, `reprendre`, `etat` de bout en bout, SANS écran et SANS service : le protocole de
//! fichiers du dossier d'état (formats de l'ancien outil), les messages et les codes. Jamais déléguées à l'ancien
//! outil (aucun `ECRAN_ANCIEN` ici : une délégation échouerait en essai).
//!
//! Toujours `PILOTE_ETAT` vers un dossier temporaire et un port fermé : ni l'état réel, ni un service du poste.
//! Le cadre lui-même (tenu par le service) est éprouvé au banc : `tests/banc/scenarios-poste.sh`.

use std::process::{Command, Output, Stdio};

const ECRAN: &str = env!("CARGO_BIN_EXE_ecran");

struct Bac {
    _dir: tempfile::TempDir,
    etat: std::path::PathBuf,
}

fn bac() -> Bac {
    let dir = tempfile::tempdir().expect("dossier temporaire");
    let etat = dir.path().join("etat");
    std::fs::create_dir_all(&etat).expect("etat");
    Bac { etat, _dir: dir }
}

fn ecran(b: &Bac, agent: &str, args: &[&str]) -> Output {
    Command::new(ECRAN)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("PILOTE_ETAT", &b.etat)
        .env("PILOTE_AGENT", agent)
        // Un port fermé : aucun service (ni d'essai, ni du poste).
        .env("PILOTE_REGARD_PORT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("lancer ecran")
}

fn sortie(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn erreur(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn pilote(b: &Bac) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(b.etat.join("pilote")).expect("pilote")).expect("json")
}

fn journal(b: &Bac) -> Vec<serde_json::Value> {
    std::fs::read_to_string(b.etat.join("journal.ndjson"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("ligne de journal"))
        .collect()
}

#[test]
fn prendre_reserve_au_format_de_l_ancien_outil_et_refuse_un_second_agent_en_code_4() {
    let b = bac();
    let o = ecran(&b, "claude", &["prendre"]);
    assert_eq!(o.status.code(), Some(0), "{}", erreur(&o));
    assert_eq!(
        sortie(&o).lines().next(),
        Some("✓ écran réservé par « claude » — libère-le avec `ecran stop`")
    );
    assert!(!sortie(&o).contains('⛔') && !erreur(&o).contains('⛔'));
    let p = pilote(&b);
    assert_eq!(p["agent"], "claude");
    assert!(p["pid"].is_u64() && p["ts"].is_f64());
    assert!(p.get("implicite").is_none(), "prendre explicite : pas d'« implicite »");
    assert!(b.etat.join("actif").exists());
    // Un second agent : code 4, le message de l'ancien outil, la réservation intacte.
    let o = ecran(&b, "codex", &["prendre"]);
    assert_eq!(o.status.code(), Some(4));
    let e = erreur(&o);
    assert!(e.starts_with("⛔ « claude » pilote déjà depuis ") && e.trim_end().ends_with(" s"), "{e}");
    assert_eq!(pilote(&b)["agent"], "claude");
    // Le même agent peut reprendre ; `prendre NOM` réserve pour un autre nom et le dit.
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    let o = ecran(&b, "claude", &["prendre", "charli"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(sortie(&o).contains("(exporte PILOTE_AGENT=charli pour que tes commandes soient reconnues)"));
    assert_eq!(pilote(&b)["agent"], "charli");
}

#[test]
fn rendre_et_stop_ne_liberent_que_sa_propre_reservation() {
    let b = bac();
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    // Un autre : rendre et stop refusés (code 4), rien n'est libéré.
    let o = ecran(&b, "codex", &["rendre"]);
    assert_eq!(o.status.code(), Some(4));
    assert_eq!(erreur(&o).trim_end(), "⛔ l'écran est à « claude », pas à toi");
    let o = ecran(&b, "codex", &["stop"]);
    assert_eq!(o.status.code(), Some(4));
    assert!(
        erreur(&o).starts_with(
            "⛔ l'écran est réservé par « claude » : `stop` ne libère pas la réservation d'un autre agent"
        ),
        "{}",
        erreur(&o)
    );
    assert!(erreur(&o).contains("`ecran stop --forcer` (journalisé, l'utilisateur prévenu)"));
    assert_eq!(pilote(&b)["agent"], "claude");
    // Le détenteur : rendre efface la réservation seule.
    let o = ecran(&b, "claude", &["rendre"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(sortie(&o).trim_end(), "✓ écran rendu");
    assert!(!b.etat.join("pilote").exists());
    // stop : tout est libéré, au mot près.
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    std::fs::write(b.etat.join("souris"), "10 20").expect("souris");
    std::fs::write(b.etat.join("occupe"), "999999999").expect("occupe");
    let o = ecran(&b, "claude", &["stop"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(sortie(&o).trim_end(), "✓ pilotage terminé, cadre retiré");
    for f in ["pilote", "actif", "souris", "occupe"] {
        assert!(!b.etat.join(f).exists(), "{f} devait être effacé");
    }
}

#[test]
fn stop_forcer_libere_l_ecran_d_un_autre_et_le_journalise() {
    let b = bac();
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    let o = ecran(&b, "codex", &["stop", "--forcer"]);
    assert_eq!(o.status.code(), Some(0), "{}", erreur(&o));
    assert_eq!(sortie(&o).trim_end(), "✓ pilotage terminé, cadre retiré");
    assert!(!b.etat.join("pilote").exists());
    let j = journal(&b);
    let force = j
        .iter()
        .find(|l| l["commande"] == "stop --forcer")
        .expect("ligne stop --forcer");
    assert_eq!(force["pilote_evince"], "claude");
    assert_eq!(force["agent"], "codex");
    // Option inconnue : refus propre de la commande elle-même (jamais l'ancien outil), rien n'est touché.
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    let o = ecran(&b, "claude", &["stop", "--force"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        erreur(&o).trim_end(),
        "✗ option inconnue pour `stop` : --force\n  connues : --forcer"
    );
    assert!(b.etat.join("pilote").exists());
}

#[test]
fn stop_ne_leve_jamais_un_arret() {
    let b = bac();
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    std::fs::write(b.etat.join("stop"), "[vigie] clic de l'utilisateur à 18:06:03").expect("stop");
    let o = ecran(&b, "claude", &["stop"]);
    assert_eq!(o.status.code(), Some(0));
    let s = sortie(&o);
    assert!(s.starts_with("✓ pilotage terminé, cadre retiré\n"), "{s}");
    assert!(
        s.contains("⛔ un arrêt souris reste en vigueur : la prochaine action sera refusée jusqu'à `ecran reprendre`"),
        "{s}"
    );
    assert_eq!(
        std::fs::read_to_string(b.etat.join("stop")).expect("stop toujours là"),
        "[vigie] clic de l'utilisateur à 18:06:03"
    );
    // Une action est toujours refusée (code 3), sans réservation prise.
    let o = ecran(&b, "claude", &["cliquer", "e1"]);
    assert_eq!(o.status.code(), Some(3), "{}", erreur(&o));
    assert!(!b.etat.join("pilote").exists());
}

#[test]
fn reprendre_sans_service_ne_leve_rien() {
    let b = bac();
    std::fs::write(b.etat.join("stop"), "[cadre] souris bougée par l'utilisateur (1,2 → 300,400) à 18:06:15").expect("stop");
    // Un autre agent tient l'écran : code 4.
    std::fs::write(b.etat.join("pilote"), r#"{"agent":"codex","pid":1,"ts":0}"#).expect("pilote");
    std::fs::write(b.etat.join("actif"), "x").expect("actif");
    let o = ecran(&b, "claude", &["reprendre"]);
    assert_eq!(o.status.code(), Some(4));
    assert_eq!(
        erreur(&o).trim_end(),
        "⛔ l'écran est réservé par « codex » : ce n'est pas à toi de lever son arrêt."
    );
    // Le détenteur, mais sans service pour réarmer le cadre et la vigie : rien n'est levé (code 1).
    let o = ecran(&b, "codex", &["reprendre", "--raison", "GO de l'utilisateur"]);
    assert_eq!(o.status.code(), Some(1), "{}", erreur(&o));
    assert!(erreur(&o).contains("STOP maintenu"), "{}", erreur(&o));
    assert!(b.etat.join("stop").exists(), "le STOP reste posé");
    // Lignes mal formées : refus propre.
    let o = ecran(&b, "codex", &["reprendre", "--raison"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(erreur(&o).trim_end(), "✗ --raison attend une valeur");
    assert!(b.etat.join("stop").exists());
}

#[test]
fn etat_sans_service_dit_la_reservation_le_stop_et_l_absence_de_cadre() {
    let b = bac();
    let o = ecran(&b, "claude", &["etat"]);
    assert_eq!(o.status.code(), Some(0));
    let s = sortie(&o);
    assert!(s.starts_with("ecran v3 : service injoignable (127.0.0.1:1)\n"), "{s}");
    assert!(s.contains("\n  en Rust : ") && s.contains("prendre, rendre, stop, reprendre, etat"), "{s}");
    assert!(s.contains("\ncadre : absent\n"), "{s}");
    assert!(s.contains("\ndernière vue : aucune\n"), "{s}");
    assert!(!s.contains("écran réservé par"), "{s}");
    // Réservé et arrêté : dit, et l'absence de cadre aussi (aucune action ne partirait).
    assert_eq!(ecran(&b, "claude", &["prendre"]).status.code(), Some(0));
    std::fs::write(b.etat.join("stop"), "[vigie] molette de l'utilisateur à 09:00:00").expect("stop");
    let s = sortie(&ecran(&b, "codex", &["etat"]));
    assert!(s.contains("\ncadre : absent — écran réservé SANS cadre : aucune action ne partira ("), "{s}");
    assert!(s.contains("\nécran réservé par : « claude » (inactif depuis "), "{s}");
    assert!(s.contains("  ← PAS toi\n"), "{s}");
    assert!(
        s.contains("\n⛔ STOP : [vigie] molette de l'utilisateur à 09:00:00\n   (seul `ecran reprendre`, après le GO de l'utilisateur, le lève)\n"),
        "{s}"
    );
}

#[test]
fn le_journal_garde_la_trace_des_reservations() {
    let b = bac();
    for (agent, args) in [
        ("claude", vec!["prendre"]),
        ("codex", vec!["prendre"]),
        ("claude", vec!["rendre"]),
        ("claude", vec!["stop"]),
    ] {
        let _ = ecran(&b, agent, &args);
    }
    let j = journal(&b);
    let vus: Vec<(String, String, i64)> = j
        .iter()
        .map(|l| {
            (
                l["agent"].as_str().unwrap_or("").to_string(),
                l["commande"].as_str().unwrap_or("").to_string(),
                l["sortie"].as_i64().unwrap_or(-1),
            )
        })
        .collect();
    assert_eq!(
        vus,
        vec![
            ("claude".to_string(), "prendre".to_string(), 0),
            ("codex".to_string(), "prendre".to_string(), 4),
            ("claude".to_string(), "rendre".to_string(), 0),
            ("claude".to_string(), "stop".to_string(), 0),
        ]
    );
    for l in &j {
        for k in ["ts", "agent", "commande", "args", "sortie", "fenetre"] {
            assert!(l.get(k).is_some(), "{k} manquant : {l}");
        }
    }
}
