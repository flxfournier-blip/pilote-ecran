//! L'état du pilote côté commande : verrou, réservation implicite, `actif`, cadre, journal — MÊMES fichiers et
//! mêmes formats que l'ancien outil (`ecran.py` : `verrou_exclusif`, `agir.__enter__`, `pilote_en_cours`,
//! `journaliser` ; `commun.py` : `ecrire`).
//!
//! Ordre avant une action (celui d'`agir.__enter__`) : verrou → STOP (code 3) → réservation d'un autre (code 4) →
//! réservation implicite si l'écran est libre → `actif` → cadre affiché ET vigie armée (`pret` frais, poste réel).
//! Le service refait STOP et réservation à l'instant du geste (`gardes.rs`, E8) : ce contrôle-ci évite seulement
//! de réserver pour rien.
//!
//! Le cadre et la vigie sont tenus par le SERVICE (`service/src/poste/`) dès qu'une réservation existe : la
//! commande n'a plus rien à lancer (ni unité systemd, ni Python) ; elle attend `pret`, que le service réécrit
//! chaque seconde tant que le cadre est affiché et qu'un capteur d'arrêt d'urgence marche. Pas de `pret` frais sur
//! le poste réel = aucune action. `prendre`, `rendre`, `stop`, `reprendre`, `etat` : `poste.rs`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ecran_commun::Code;
use serde_json::{json, Value};

/// 30 min d'inactivité : réservation expirée (`commun.EXPIRATION_PILOTE`), sauf sous STOP.
pub const EXPIRATION_PILOTE: f64 = 1800.0;
/// `pret` (cadre affiché, vigie armée) est réécrit chaque seconde par le service : plus vieux, il ne vaut plus rien
/// (`gardes::PRET_FRAIS`).
pub const PRET_FRAIS: f64 = 5.0;
/// Attente du cadre avant une action sur le poste réel (`ecran.py:cadre_demarrer` : 3 s).
pub const ATTENTE_CADRE: Duration = Duration::from_secs(3);

/// Un refus avant tout appel au service.
#[derive(Clone, Debug, PartialEq)]
pub struct Refus {
    pub code: Code,
    pub message: String,
    pub suite: Option<String>,
}

impl Refus {
    pub fn usage(m: impl Into<String>) -> Self {
        Refus {
            code: Code::Usage,
            message: m.into(),
            suite: None,
        }
    }
}

pub fn secondes(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Le dossier d'état et le dossier réel (pour le STOP réel et le journal).
#[derive(Clone, Debug)]
pub struct Etat {
    pub dossier: PathBuf,
    pub reel: PathBuf,
}

impl Etat {
    pub fn depuis_env() -> Self {
        Etat {
            dossier: crate::identite::dossier_etat(),
            reel: crate::identite::etat_reel(),
        }
    }

    pub fn chemin(&self, nom: &str) -> PathBuf {
        self.dossier.join(nom)
    }

    pub fn est_reel(&self) -> bool {
        match (
            std::fs::canonicalize(&self.dossier),
            std::fs::canonicalize(&self.reel),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => self.dossier == self.reel,
        }
    }

    /// Écriture atomique (`commun.ecrire` : fichier temporaire propre au processus, puis renommage).
    pub fn ecrire(&self, nom: &str, contenu: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dossier)?;
        let tmp = self.chemin(&format!("{nom}.tmp.{}", std::process::id()));
        std::fs::write(&tmp, contenu)?;
        std::fs::rename(&tmp, self.chemin(nom))
    }

    pub fn lire(&self, nom: &str) -> Option<String> {
        std::fs::read_to_string(self.chemin(nom))
            .ok()
            .map(|s| s.trim().to_string())
    }

    /// Le STOP en vigueur : dossier d'état, puis dossier RÉEL quand le dossier d'état est détourné
    /// (`ecran.py:stop_reel` : un `PILOTE_ETAT` détourné ne contourne jamais un arrêt posé par l'utilisateur).
    pub fn stop(&self) -> Option<(String, bool)> {
        if let Some(s) = self.lire("stop") {
            return Some((if s.is_empty() { "?".into() } else { s }, false));
        }
        if self.est_reel() {
            return None;
        }
        std::fs::read_to_string(self.reel.join("stop"))
            .ok()
            .map(|s| s.trim().to_string())
            .map(|s| (if s.is_empty() { "?".into() } else { s }, true))
    }

    /// Le journal des actions : `~/.local/state/pilote-ecran/journal.ndjson` sur le poste réel, sinon dans le dossier
    /// d'état (`ecran.py:journal_chemin`).
    pub fn journal(&self) -> PathBuf {
        if self.est_reel() {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".local/state/pilote-ecran/journal.ndjson")
        } else {
            self.chemin("journal.ndjson")
        }
    }
}

/// Le détenteur de la réservation et son inactivité (`ecran.py:pilote_en_cours`) ; une réservation expirée (30 min
/// sans `actif`, hors STOP) est effacée, comme dans l'ancien outil.
pub fn pilote_en_cours(e: &Etat) -> Option<(String, f64)> {
    let p = e.lire("pilote")?;
    let v: Value = serde_json::from_str(&p).ok()?;
    let actif = std::fs::metadata(e.chemin("actif"))
        .and_then(|m| m.modified())
        .ok()?;
    let age = (secondes(SystemTime::now()) - secondes(actif)).max(0.0);
    if age > EXPIRATION_PILOTE && e.lire("stop").is_none() {
        let _ = std::fs::remove_file(e.chemin("pilote"));
        return None;
    }
    let nom = v.get("agent").and_then(|a| a.as_str()).unwrap_or("?").to_string();
    // Relecture du 12/11 : une AUTRE session vivante du même agent (deux sessions Claude) n'est pas « moi » — son nom
    // revient marqué, et toutes les comparaisons de nom la refusent (code 4 ; `stop` exige `--forcer`). Une session
    // morte (client fermé, reprise) n'empêche rien : sa réservation passe à la session qui reprend, comme avant.
    let stockee = v.get("session").and_then(|x| x.as_str()).filter(|x| !x.is_empty());
    let vu = nom_vu(nom, stockee, stockee.and_then(|_| crate::identite::session_courante()).as_deref(), |s| {
        crate::identite::session_vivante(std::path::Path::new("/proc"), s)
    });
    Some((vu, age))
}

/// Le nom du détenteur tel que le voit la session `moi` : marqué « (autre session) » si sa réservation porte une
/// AUTRE session encore vivante ; sinon son nom (sessions inconnues de part ou d'autre : les noms seuls, comme avant).
pub fn nom_vu(nom: String, stockee: Option<&str>, moi: Option<&str>, vivante: impl Fn(&str) -> bool) -> String {
    match (stockee, moi) {
        (Some(s), Some(m)) if s != m && vivante(s) => format!("{nom} (autre session)"),
        _ => nom,
    }
}

/// Une réservation à écrire, avec la session de l'agent quand elle est connue.
pub fn avec_session(mut v: Value) -> Value {
    if let (Some(o), Some(s)) = (v.as_object_mut(), crate::identite::session_courante()) {
        o.insert("session".into(), json!(s));
    }
    v
}

/// Le verrou partagé avec l'ancien outil (`flock` exclusif sur `verrou`, 10 s d'attente au plus). Libéré quand
/// la valeur est lâchée (ou à `exec` : le descripteur est ouvert avec `O_CLOEXEC`).
pub struct Verrou(#[allow(dead_code)] File);

pub fn verrouiller(e: &Etat, attente: Duration) -> Result<Verrou, Refus> {
    std::fs::create_dir_all(&e.dossier).map_err(|err| {
        Refus::usage(format!(
            "dossier d'état inutilisable ({}) : {err}",
            e.dossier.display()
        ))
    })?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(e.chemin("verrou"))
        .map_err(|err| Refus::usage(format!("verrou impossible à ouvrir : {err}")))?;
    let fin = Instant::now() + attente;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Verrou(f)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < fin => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Refus::usage(
                    "une autre commande `ecran` est en cours (verrou) — un seul pilote à la fois",
                ))
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(Refus::usage(format!("verrou impossible : {err}")))
            }
        }
    }
}

/// Le refus STOP, au mot près de l'ancien outil (`verifier_stop`).
pub fn refus_stop(raison: &str, reel: bool) -> Refus {
    Refus {
        code: Code::Stop,
        message: format!(
            "ARRÊTÉ : {raison}{} — rien n'est exécuté tant que `ecran reprendre` n'a pas été lancé",
            if reel { " (dossier d'état réel)" } else { "" }
        ),
        suite: Some(
            "attends le GO de l'utilisateur : seul `ecran reprendre` lève l'arrêt ; `ecran regard` reste permis".into(),
        ),
    }
}

/// Le refus « réservé par un autre » (`verifier_pilote`).
pub fn refus_reserve(autre: &str, age: f64) -> Refus {
    Refus {
        code: Code::Reserve,
        message: format!("« {autre} » pilote l'écran depuis {} s — rien n'est exécuté", age as i64),
        suite: Some(
            "attends qu'il fasse `ecran stop`, ou demande à l'utilisateur d'arbitrer (`ecran etat` pour voir)".into(),
        ),
    }
}

/// Ce que fait la commande avant une action : le verrou rendu reste tenu jusqu'à la fin de l'action.
pub fn preparer_action(e: &Etat, agent: &str, affichage: Option<&str>) -> Result<Verrou, Refus> {
    if agent.trim().is_empty() {
        return Err(Refus {
            code: Code::Usage,
            message: "aucune action pour un agent sans nom".into(),
            suite: Some("exporte PILOTE_AGENT=<ton nom> (claude, codex, charli…)".into()),
        });
    }
    let verrou = verrouiller(e, Duration::from_secs(10))?;
    if let Some((raison, reel)) = e.stop() {
        return Err(refus_stop(&raison, reel));
    }
    match pilote_en_cours(e) {
        Some((autre, age)) if autre != agent => return Err(refus_reserve(&autre, age)),
        Some(_) => {}
        None => {
            // Réservation IMPLICITE à la première action (décision de l'utilisateur, `ecran.py:agir.__enter__`).
            let v = avec_session(json!({"agent": agent, "pid": std::process::id(), "ts": secondes(SystemTime::now()),
                           "implicite": true}));
            e.ecrire("pilote", &v.to_string())
                .map_err(|err| Refus::usage(format!("réservation impossible à écrire : {err}")))?;
        }
    }
    e.ecrire("actif", &format!("{}", secondes(SystemTime::now())))
        .map_err(|err| Refus::usage(format!("`actif` impossible à écrire : {err}")))?;
    // Le cadre : exigé sur le poste réel ; dans un banc, attendu sans être exigé (le service d'essai n'exige pas
    // `pret`), et seulement si le service y tient le poste (sinon rien à attendre).
    let _ = affichage;
    if e.est_reel() {
        attendre_cadre(e, ATTENTE_CADRE).map_err(cadre_indisponible)?;
    } else if poste_frais(e).is_some() {
        let _ = attendre_cadre(e, Duration::from_millis(1500));
    }
    Ok(verrou)
}

/// Le cadre est-il affiché et la vigie armée ? `pret` = `pid ts` du service, pid vivant ET fichier frais (réécrit
/// chaque seconde par le fil du poste : un service figé ne garde pas le garde-fou « prêt »).
pub fn cadre_pret(e: &Etat) -> bool {
    let vivant = e
        .lire("pret")
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|p| p.parse::<u32>().ok())
        })
        .is_some_and(|pid| pid > 0 && Path::new(&format!("/proc/{pid}")).exists());
    vivant
        && std::fs::metadata(e.chemin("pret"))
            .and_then(|m| m.modified())
            .map(|t| (secondes(SystemTime::now()) - secondes(t)).abs() <= PRET_FRAIS)
            .unwrap_or(false)
}

/// `poste.json` (l'état du cadre et de la vigie écrit par le service) s'il est frais, sinon rien.
pub fn poste_frais(e: &Etat) -> Option<Value> {
    let v: Value = serde_json::from_str(&e.lire("poste.json")?).ok()?;
    let ts = v.get("ts").and_then(|t| t.as_f64())?;
    ((secondes(SystemTime::now()) - ts).abs() <= PRET_FRAIS).then_some(v)
}

/// Pourquoi le cadre n'est pas là, d'après `poste.json` (ou son absence).
pub fn pourquoi_sans_cadre(e: &Etat) -> String {
    let Some(v) = poste_frais(e) else {
        return "le service ecran ne tient pas le cadre : tourne-t-il ? (`systemctl --user status pilote-ecran`)"
            .into();
    };
    let texte = |chemin: &[&str]| -> Option<String> {
        let mut x = &v;
        for c in chemin {
            x = x.get(c)?;
        }
        x.as_str().map(String::from)
    };
    if let Some(m) = texte(&["cadre", "erreur"]) {
        return m;
    }
    if v.pointer("/vigie/absente").and_then(|a| a.as_bool()) == Some(true)
        || v.pointer("/vigie/pointeur").and_then(|a| a.as_bool()) == Some(false)
    {
        return "vigie absente : aucun capteur d'arrêt d'urgence".into();
    }
    "cadre pas encore affiché".into()
}

/// Attend que le service ait affiché le cadre et armé la vigie (`pret` frais), au plus `delai`.
pub fn attendre_cadre(e: &Etat, delai: Duration) -> Result<(), String> {
    let fin = Instant::now() + delai;
    loop {
        if cadre_pret(e) {
            return Ok(());
        }
        if Instant::now() >= fin {
            return Err(format!(
                "{} — pas de `pret` après {:.1} s",
                pourquoi_sans_cadre(e),
                delai.as_secs_f64()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Le refus « pas de cadre, pas d'action » (`ecran.py:cadre_demarrer`).
pub fn cadre_indisponible(pourquoi: String) -> Refus {
    Refus {
        code: Code::Usage,
        message: format!(
            "cadre non affiché : garde-fou indisponible, rien n'est exécuté ({pourquoi})"
        ),
        suite: Some(
            "pas de pilotage sans signal visible ni arrêt d'urgence ; `ecran etat` dit ce qui manque".into(),
        ),
    }
}

/// `XAUTHORITY`, sinon celui de GDM, sinon `~/.Xauthority` (`ecran.py:XAUTH`) — pour `lancer`.
pub fn xauthority() -> String {
    if let Some(x) = std::env::var("XAUTHORITY").ok().filter(|s| !s.is_empty()) {
        return x;
    }
    let gdm = format!("/run/user/{}/gdm/Xauthority", crate::identite::uid());
    if Path::new(&gdm).exists() {
        return gdm;
    }
    format!("{}/.Xauthority", std::env::var("HOME").unwrap_or_default())
}

/// Une ligne du journal des actions, au format de l'ancien outil : `{ts, agent, commande, args, sortie, fenetre}`.
/// JAMAIS une valeur saisie : l'appelant ne passe que des arguments sans secret (les saisies passent par `/agir`,
/// que le service journalise lui-même, longueur seulement).
pub fn journaliser(
    e: &Etat,
    agent: &str,
    commande: &str,
    args: &[String],
    sortie: i32,
    fenetre: &str,
) {
    let p = e.journal();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let ligne = json!({"ts": horodatage_local(), "agent": agent, "commande": commande, "args": args,
                       "sortie": sortie, "fenetre": fenetre, "par": "ecran"});
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{ligne}");
    }
}

/// `AAAA-MM-JJTHH:MM:SS` en heure locale, sans libc : `date` une fois (format du journal de l'ancien outil).
pub fn horodatage_local() -> String {
    executer_borne(
        Command::new("date").arg("+%Y-%m-%dT%H:%M:%S"),
        Duration::from_secs(2),
    )
    .ok()
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    .filter(|s| s.len() == 19)
    .unwrap_or_else(|| format!("@{}", secondes(SystemTime::now()) as u64))
}

/// Lance un sous-processus et attend sa fin au plus `delai` (sinon il est tué) : aucun appel externe sans borne.
pub fn executer_borne(c: &mut Command, delai: Duration) -> Result<std::process::Output, String> {
    let mut enfant = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("lancement impossible : {e}"))?;
    let fin = Instant::now() + delai;
    loop {
        match enfant.try_wait() {
            Ok(Some(_)) => {
                return enfant
                    .wait_with_output()
                    .map_err(|e| format!("sortie illisible : {e}"))
            }
            Ok(None) if Instant::now() < fin => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = enfant.kill();
                let _ = enfant.wait();
                return Err(format!(
                    "sans réponse en {:.0} s : arrêté",
                    delai.as_secs_f64()
                ));
            }
            Err(e) => return Err(format!("attente impossible : {e}")),
        }
    }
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

    /// Relecture du 12/11 : deux sessions VIVANTES du même agent (deux sessions Claude) ne se confondent plus ; une
    /// session morte (client fermé, `claude --resume`) laisse la place, comme avant ; sans session connue, les noms.
    #[test]
    fn deux_sessions_vivantes_du_meme_agent_ne_se_confondent_pas() {
        let vivante = |s: &str| s != "claude:12:1";
        assert_eq!(nom_vu("claude".into(), Some("claude:10:1"), Some("claude:11:1"), vivante), "claude (autre session)");
        assert_eq!(nom_vu("claude".into(), Some("claude:11:1"), Some("claude:11:1"), vivante), "claude", "ma session");
        assert_eq!(nom_vu("claude".into(), Some("claude:12:1"), Some("claude:11:1"), vivante), "claude", "session morte");
        assert_eq!(nom_vu("claude".into(), None, Some("claude:11:1"), vivante), "claude", "ancien outil : pas de session");
        assert_eq!(nom_vu("claude".into(), Some("claude:10:1"), None, vivante), "claude", "script sans session");
        // Le refus suit : le nom marqué n'est pas celui de l'agent.
        let (_t, e) = bac();
        std::fs::write(e.chemin("pilote"), r#"{"agent": "claude", "pid": 1, "ts": 0, "session": "claude:1:0"}"#).expect("pilote");
        std::fs::write(e.chemin("actif"), "0").expect("actif");
        let vu = pilote_en_cours(&e).expect("réservé").0;
        assert!(vu == "claude" || vu == "claude (autre session)", "{vu}");
    }

    #[test]
    fn reservation_implicite_au_format_de_l_ancien_outil() {
        let (_t, e) = bac();
        let v = preparer_action(&e, "claude-banc", None).expect("libre");
        drop(v);
        let p: Value =
            serde_json::from_str(&std::fs::read_to_string(e.chemin("pilote")).expect("pilote"))
                .expect("json");
        assert_eq!(p["agent"], "claude-banc");
        assert_eq!(p["implicite"], true);
        assert!(p["pid"].as_u64().is_some() && p["ts"].as_f64().is_some());
        assert!(e.chemin("actif").exists());
        assert_eq!(pilote_en_cours(&e).map(|p| p.0), Some("claude-banc".into()));
        // Le même agent repasse ; un autre est refusé en code 4.
        assert!(preparer_action(&e, "claude-banc", None).is_ok());
        let r = preparer_action(&e, "codex", None).err().expect("réservé");
        assert_eq!(r.code, Code::Reserve);
        assert!(
            r.message
                .starts_with("« claude-banc » pilote l'écran depuis"),
            "{}",
            r.message
        );
    }

    #[test]
    fn stop_refuse_avant_toute_reservation_meme_celui_du_dossier_reel() {
        let (_t, e) = bac();
        std::fs::write(e.reel.join("stop"), "[cadre] souris bougée par l'utilisateur").expect("stop réel");
        let r = preparer_action(&e, "claude", None)
            .err()
            .expect("STOP réel");
        assert_eq!(r.code, Code::Stop);
        assert!(r.message.contains("dossier d'état réel"));
        assert!(!e.chemin("pilote").exists(), "aucune réservation sous STOP");
        std::fs::remove_file(e.reel.join("stop")).expect("rm");
        std::fs::write(e.chemin("stop"), "[vigie] clic physique").expect("stop");
        let r = preparer_action(&e, "claude", None).err().expect("STOP");
        assert_eq!(r.code, Code::Stop);
        assert!(
            r.message.starts_with("ARRÊTÉ : [vigie] clic physique"),
            "{}",
            r.message
        );
    }

    #[test]
    fn expiration_apres_30_min_sauf_sous_stop() {
        let (_t, e) = bac();
        std::fs::write(e.chemin("pilote"), r#"{"agent":"codex","pid":1,"ts":0}"#).expect("pilote");
        std::fs::write(e.chemin("actif"), "0").expect("actif");
        let f = File::options()
            .write(true)
            .open(e.chemin("actif"))
            .expect("actif");
        f.set_modified(SystemTime::now() - Duration::from_secs(1900))
            .expect("date");
        std::fs::write(e.chemin("stop"), "[cadre] x").expect("stop");
        assert!(pilote_en_cours(&e).is_some(), "gelée sous STOP");
        std::fs::remove_file(e.chemin("stop")).expect("rm");
        assert!(pilote_en_cours(&e).is_none(), "expirée");
        assert!(
            !e.chemin("pilote").exists(),
            "effacée comme dans l'ancien outil"
        );
    }

    #[test]
    fn agent_sans_nom_refuse_et_verrou_exclusif() {
        let (_t, e) = bac();
        assert_eq!(
            preparer_action(&e, " ", None).err().map(|r| r.code),
            Some(Code::Usage)
        );
        let tenu = verrouiller(&e, Duration::from_millis(10)).expect("premier");
        let r = verrouiller(&e, Duration::from_millis(200))
            .err()
            .expect("pris");
        assert!(r
            .message
            .contains("une autre commande `ecran` est en cours"));
        drop(tenu);
        assert!(verrouiller(&e, Duration::from_millis(10)).is_ok());
    }

    #[test]
    fn journal_d_essai_dans_le_dossier_d_etat() {
        let (_t, e) = bac();
        journaliser(&e, "claude", "lancer", &["python3".into()], 0, "Témoin");
        let s = std::fs::read_to_string(e.chemin("journal.ndjson")).expect("journal");
        let v: Value = serde_json::from_str(s.trim()).expect("json");
        for k in ["ts", "agent", "commande", "args", "sortie", "fenetre"] {
            assert!(v.get(k).is_some(), "{k} manquant : {s}");
        }
        assert_eq!(v["ts"].as_str().map(str::len), Some(19));
    }

    #[test]
    fn sous_processus_borne() {
        let r = executer_borne(Command::new("sleep").arg("5"), Duration::from_millis(200));
        assert!(r.expect_err("tué").contains("sans réponse"));
        let o = executer_borne(&mut Command::new("true"), Duration::from_secs(2)).expect("true");
        assert!(o.status.success());
    }
}
