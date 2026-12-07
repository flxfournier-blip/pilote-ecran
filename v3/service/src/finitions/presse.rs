//! Le presse-papiers : `taper --coller`, `copier`, `presse-papiers`, et la purge après un secret.
//!
//! Porté de `ecran.py:presse_papiers` (qui confiait le presse-papiers à `xclip` dans l'unité
//! `pilote-ecran-presse-papiers`) : plus de `xclip`, plus de Python. Le détenteur du presse-papiers est CE binaire dans
//! un second rôle (`ecran-service --tenir-presse-papiers FICHIER`), parce qu'un presse-papiers X11 n'existe que tant
//! que son propriétaire vit et répond :
//! - sur le poste, il tourne dans l'unité transitoire **`pilote-ecran-presse-papiers`** (même nom qu'avant : la
//!   recette des impôts fait `systemctl --user stop pilote-ecran-presse-papiers` pour purger un mot de passe collé) ;
//! - dans un banc, c'est un processus fils détaché, suivi par `presse-papiers.pid` dans le dossier d'état.
//!
//! Le texte lui parvient par `coller.txt` (0600, dans le dossier d'état), effacé dès qu'il est lu — jamais en argument,
//! jamais au journal. Avant tout `ctrl+v`, le presse-papiers est RELU et doit rendre exactement le texte.
//!
//! Purger : le détenteur reçoit SIGTERM, REMPLACE d'abord le contenu par du vide (le gestionnaire de fenêtres garde
//! une copie du presse-papiers et la ressert quand le propriétaire meurt : sans cela le secret survivrait), puis
//! s'arrête. `vider` vérifie par relecture, et repasse un détenteur vide si le texte est encore là.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::milieu::Milieu;

/// Premier argument du binaire dans son rôle de détenteur.
pub const ARG_TENIR: &str = "--tenir-presse-papiers";
/// Second argument : un détenteur VIDE, qui remplace le contenu par rien puis s'arrête.
pub const ARG_VIDE: &str = "--vide";
/// L'unité du détenteur sur le poste (`ecran.py:PP_UNITE`, contrat de compatibilité § 5.3 n° 7).
pub const UNITE: &str = "pilote-ecran-presse-papiers";
/// Le texte à coller, 0600, effacé aussitôt lu (`ecran.py:presse_papiers`).
pub const FICHIER_TEXTE: &str = "coller.txt";
/// Le pid du détenteur dans un banc.
pub const FICHIER_PID: &str = "presse-papiers.pid";
/// Plus long texte accepté (celui de l'entrée standard de la commande).
pub const MAX_OCTETS: usize = 1 << 20;

// ---------------------------------------------------------------------------------------------------------------
// Le détenteur (rôle à part du binaire : aucun fil, aucun moteur asynchrone).

static ARRET: AtomicBool = AtomicBool::new(false);

extern "C" fn noter_arret(_signal: libc::c_int) {
    ARRET.store(true, Ordering::SeqCst);
}

struct Detenteur {
    conn: RustConnection,
    racine: Window,
    fenetre: Window,
    presse: Atom,
    cibles: Atom,
    texte_utf8: Atom,
    formes_texte: Vec<Atom>,
    contenu: Vec<u8>,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("X11 : {e}")
}

impl Detenteur {
    /// `display` : `None` = la variable DISPLAY du processus (le rôle normal du détenteur).
    fn ouvrir(contenu: Vec<u8>, display: Option<&str>) -> Result<Detenteur, String> {
        let (conn, ecran) = x11rb::connect(display).map_err(err)?;
        let racine = conn.setup().roots.get(ecran).map(|r| r.root).ok_or("X11 : écran introuvable")?;
        let atome = |nom: &[u8]| -> Result<Atom, String> {
            Ok(conn.intern_atom(false, nom).map_err(err)?.reply().map_err(err)?.atom)
        };
        let texte_utf8 = atome(b"UTF8_STRING")?;
        let formes_texte = vec![
            texte_utf8,
            atome(b"text/plain;charset=utf-8")?,
            atome(b"text/plain")?,
            atome(b"TEXT")?,
            AtomEnum::STRING.into(),
        ];
        let mut d = Detenteur {
            presse: atome(b"CLIPBOARD")?,
            cibles: atome(b"TARGETS")?,
            texte_utf8,
            formes_texte,
            contenu,
            racine,
            fenetre: 0,
            conn,
        };
        d.prendre()?;
        Ok(d)
    }

    /// Devient propriétaire du presse-papiers avec une fenêtre NEUVE (un changement de propriétaire, que les
    /// gestionnaires de presse-papiers voient), et le vérifie.
    fn prendre(&mut self) -> Result<(), String> {
        let w = self.conn.generate_id().map_err(err)?;
        self.conn
            .create_window(0, w, self.racine, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())
            .map_err(err)?;
        self.conn.set_selection_owner(w, self.presse, x11rb::CURRENT_TIME).map_err(err)?;
        self.conn.flush().map_err(err)?;
        let proprietaire = self.conn.get_selection_owner(self.presse).map_err(err)?.reply().map_err(err)?.owner;
        if proprietaire != w {
            return Err("le presse-papiers n'a pas pu être pris (un autre propriétaire le garde)".into());
        }
        if self.fenetre != 0 {
            let _ = self.conn.destroy_window(self.fenetre);
        }
        self.fenetre = w;
        Ok(())
    }

    fn repondre(&self, e: &SelectionRequestEvent) -> Result<(), String> {
        let propriete = if e.property == x11rb::NONE { e.target } else { e.property };
        let mut rendu = propriete;
        if e.selection != self.presse {
            rendu = x11rb::NONE;
        } else if e.target == self.cibles {
            let mut liste = vec![self.cibles];
            liste.extend(&self.formes_texte);
            self.conn
                .change_property32(PropMode::REPLACE, e.requestor, propriete, AtomEnum::ATOM, &liste)
                .map_err(err)?;
        } else if self.formes_texte.contains(&e.target) {
            // « TEXT » : le propriétaire choisit l'encodage ; les autres formes rendent leur propre type.
            let type_ = if e.target == self.formes_texte[3] { self.texte_utf8 } else { e.target };
            self.conn
                .change_property8(PropMode::REPLACE, e.requestor, propriete, type_, &self.contenu)
                .map_err(err)?;
        } else {
            rendu = x11rb::NONE;
        }
        let avis = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: rendu,
        };
        self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, avis).map_err(err)?;
        self.conn.flush().map_err(err)
    }

    /// Sert les demandes jusqu'à `fin` (ou sans fin), jusqu'à perdre le presse-papiers (une autre application a
    /// copié), ou jusqu'à un signal d'arrêt. Rend vrai si on est toujours propriétaire.
    fn servir(&self, fin: Option<Instant>) -> Result<bool, String> {
        loop {
            match self.conn.poll_for_event().map_err(err)? {
                Some(Event::SelectionRequest(e)) => self.repondre(&e)?,
                Some(Event::SelectionClear(e)) if e.selection == self.presse && e.owner == self.fenetre => {
                    return Ok(false)
                }
                Some(_) => {}
                None => {
                    if ARRET.load(Ordering::SeqCst) || fin.is_some_and(|f| Instant::now() >= f) {
                        return Ok(true);
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
        }
    }
}

/// Le rôle « détenteur » : `--tenir-presse-papiers FICHIER` (le texte du fichier, effacé aussitôt lu) ou
/// `--tenir-presse-papiers --vide`. Rend le code de sortie : 0 fini proprement, 1 erreur, 2 usage.
pub fn tenir(arg: Option<&str>) -> i32 {
    tenir_sur(arg, None)
}

fn tenir_sur(arg: Option<&str>, display: Option<&str>) -> i32 {
    let (contenu, vide) = match arg {
        Some(ARG_VIDE) => (vec![], true),
        Some(f) => {
            let lu = std::fs::read(f);
            let _ = std::fs::remove_file(f);
            match lu {
                Ok(c) => (c, false),
                Err(e) => {
                    eprintln!("✗ presse-papiers : texte illisible ({e})");
                    return 1;
                }
            }
        }
        None => {
            eprintln!("✗ usage : ecran-service {ARG_TENIR} FICHIER | {ARG_VIDE}");
            return 2;
        }
    };
    // SIGTERM (`systemctl stop`, purge) et SIGINT : noter, puis purger proprement dans la boucle.
    // SAFETY : le gestionnaire ne fait qu'écrire un booléen atomique (sûr dans un gestionnaire de signal).
    unsafe {
        libc::signal(libc::SIGTERM, noter_arret as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, noter_arret as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let mut d = match Detenteur::ouvrir(contenu, display) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("✗ presse-papiers : {e}");
            return 1;
        }
    };
    let duree_du_vide = Duration::from_millis(500);
    let resultat = (|| -> Result<(), String> {
        let toujours = d.servir(vide.then(|| Instant::now() + duree_du_vide))?;
        if toujours && !vide {
            // Arrêt demandé : le contenu est remplacé par du vide (nouveau propriétaire, que le gestionnaire de
            // presse-papiers relit), servi un instant, puis on s'en va — plus rien à coller, même ressorti d'une copie.
            d.contenu.clear();
            d.prendre()?;
            ARRET.store(false, Ordering::SeqCst);
            d.servir(Some(Instant::now() + duree_du_vide))?;
        }
        Ok(())
    })();
    // Effacer le texte de la mémoire avant de partir (au mieux : le système peut en garder des copies).
    d.contenu.iter_mut().for_each(|o| *o = 0);
    match resultat {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("✗ presse-papiers : {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Côté service : charger, relire, vider.

/// Lance un sous-processus et attend sa fin au plus `delai` (sinon il est tué).
fn executer_borne(c: &mut Command, delai: Duration) -> Result<std::process::Output, String> {
    let mut enfant = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("lancement impossible : {e}"))?;
    let fin = Instant::now() + delai;
    loop {
        match enfant.try_wait() {
            Ok(Some(_)) => return enfant.wait_with_output().map_err(|e| format!("sortie illisible : {e}")),
            Ok(None) if Instant::now() < fin => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = enfant.kill();
                let _ = enfant.wait();
                return Err(format!("sans réponse en {:.0} s : arrêté", delai.as_secs_f64()));
            }
            Err(e) => return Err(format!("attente impossible : {e}")),
        }
    }
}

/// `XAUTHORITY` pour l'unité du détenteur (`ecran.py:XAUTH`).
fn xauthority() -> String {
    super::affichage::xauthority(
        std::env::var("XAUTHORITY").ok().as_deref(),
        Path::new(&format!("/run/user/{}/gdm/Xauthority", crate::agir::gardes::uid())),
        &std::env::var("HOME").unwrap_or_default(),
    )
}

/// Le pid du détenteur d'un banc, s'il vit encore ET s'il est bien un détenteur (jamais un autre processus qui
/// aurait repris ce numéro).
fn detenteur_du_banc(m: &Milieu) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(m.dossiers.chemin(FICHIER_PID)).ok()?.trim().parse().ok()?;
    let ligne = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    (pid > 1 && ligne.split(|o| *o == 0).any(|a| a == ARG_TENIR.as_bytes())).then_some(pid)
}

/// Arrête le détenteur en place (il purge en partant) : l'unité sur le poste, le processus du banc en essai.
fn arreter_detenteur(m: &Milieu) {
    if m.essai {
        if let Some(pid) = detenteur_du_banc(m) {
            // SAFETY : `kill` sur un pid vérifié à l'instant (ligne de commande du détenteur) ; SIGTERM seulement.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let fin = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < fin && Path::new(&format!("/proc/{pid}")).exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_file(m.dossiers.chemin(FICHIER_PID));
    } else {
        let sc = |args: &[&str]| {
            let _ = executer_borne(Command::new("systemctl").arg("--user").args(args), Duration::from_secs(5));
        };
        sc(&["stop", UNITE]);
        sc(&["reset-failed", UNITE]);
    }
}

/// Lance un détenteur : `Some(fichier)` avec le texte, `None` pour un détenteur vide (qui s'arrête seul).
fn lancer_detenteur(m: &Milieu, display: &str, fichier: Option<&Path>) -> Result<(), String> {
    let binaire = std::env::current_exe().map_err(|e| format!("binaire du service introuvable ({e})"))?;
    let second: std::ffi::OsString = match fichier {
        Some(f) => f.as_os_str().to_owned(),
        None => ARG_VIDE.into(),
    };
    if m.essai {
        // Banc : un fils détaché (nouveau groupe), dans l'environnement du banc ; une unité systemd le sortirait du
        // banc (bus et affichage du poste).
        let enfant = Command::new(&binaire)
            .arg(ARG_TENIR)
            .arg(&second)
            .env("DISPLAY", display)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("détenteur du presse-papiers impossible à lancer ({e})"))?;
        if fichier.is_some() {
            let _ = std::fs::write(m.dossiers.chemin(FICHIER_PID), enfant.id().to_string());
        }
        // Récolté par un fil à part : pas de processus fantôme quand il s'arrête.
        std::thread::spawn(move || {
            let mut enfant = enfant;
            let _ = enfant.wait();
        });
        return Ok(());
    }
    let unite = if fichier.is_some() { UNITE.to_string() } else { format!("{UNITE}-vide") };
    let o = executer_borne(
        Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect"])
            .arg(format!("--unit={unite}"))
            .arg(format!("--setenv=DISPLAY={display}"))
            .arg(format!("--setenv=XAUTHORITY={}", xauthority()))
            .arg("--")
            .arg(&binaire)
            .arg(ARG_TENIR)
            .arg(&second),
        Duration::from_secs(10),
    )?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!("systemd-run : {}", String::from_utf8_lossy(&o.stderr).trim()))
    }
}

/// Le contenu du presse-papiers, lu à l'instant (`None` : vide ou sans propriétaire).
pub fn lire(display: &str, delai: Duration) -> Result<Option<String>, String> {
    crate::pont::bureau::selection(Some(display), "CLIPBOARD", delai).map(|t| t.filter(|s| !s.is_empty()))
}

// Les secrets chargés par le service (`taper --coller --secret`) : seulement une EMPREINTE (clé tirée au hasard au
// démarrage du service), jamais le texte. Tant que le presse-papiers les contient encore (un collage interrompu par
// un STOP ne les a pas purgés, l'utilisateur n'a rien copié depuis), `GET /presse-papiers` rend « secret, N caractères ».

fn empreinte(texte: &str) -> u64 {
    use std::hash::BuildHasher;
    static CLE: std::sync::OnceLock<std::collections::hash_map::RandomState> = std::sync::OnceLock::new();
    CLE.get_or_init(std::collections::hash_map::RandomState::new).hash_one(texte)
}

fn secrets_charges() -> &'static std::sync::Mutex<Vec<u64>> {
    static S: std::sync::OnceLock<std::sync::Mutex<Vec<u64>>> = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(vec![]))
}

/// Retient qu'un secret est chargé dans le presse-papiers (son empreinte seulement ; les 16 derniers).
pub fn noter_secret(texte: &str) {
    let mut v = secrets_charges().lock().unwrap_or_else(|e| e.into_inner());
    let e = empreinte(texte);
    v.retain(|x| *x != e);
    v.push(e);
    let trop = v.len().saturating_sub(16);
    v.drain(..trop);
}

/// Ce texte est-il un secret que le service a chargé ?
pub fn est_secret(texte: &str) -> bool {
    let e = empreinte(texte);
    secrets_charges().lock().unwrap_or_else(|e| e.into_inner()).contains(&e)
}

/// La réponse de `GET /presse-papiers` pour ce contenu : un secret chargé par le service n'est jamais rendu.
pub fn reponse_lue(t: Option<String>) -> serde_json::Value {
    match t {
        Some(s) if est_secret(&s) => serde_json::json!({"longueur": s.chars().count(), "texte": null, "secret": true}),
        t => serde_json::json!({"longueur": t.as_ref().map(|s| s.chars().count()), "texte": t}),
    }
}

/// Charge le presse-papiers avec `texte` et le RELIT : `Ok` seulement s'il rend exactement ce texte (2 s au plus).
/// Bloquant (à appeler dans une tâche bloquante). Remplace le presse-papiers de l'utilisateur.
pub fn charger(m: &Milieu, texte: &str) -> Result<(), String> {
    let display = m.display.clone().ok_or("pas d'affichage X11 : presse-papiers indisponible")?;
    if texte.is_empty() {
        return Err("rien à mettre dans le presse-papiers".into());
    }
    if texte.len() > MAX_OCTETS {
        return Err(format!("texte de {} octets : trop long pour le presse-papiers (1 Mo au plus)", texte.len()));
    }
    let fichier: PathBuf = m.dossiers.chemin(FICHIER_TEXTE);
    let ecrire = || -> std::io::Result<()> {
        std::fs::create_dir_all(&m.dossiers.etat)?;
        let _ = std::fs::remove_file(&fichier);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&fichier)?;
        f.write_all(texte.as_bytes())
    };
    ecrire().map_err(|e| format!("texte à coller impossible à écrire ({e})"))?;
    arreter_detenteur(m);
    let resultat = lancer_detenteur(m, &display, Some(&fichier)).and_then(|()| {
        let fin = Instant::now() + Duration::from_secs(2);
        loop {
            if lire(&display, Duration::from_millis(500)).ok().flatten().as_deref() == Some(texte) {
                return Ok(());
            }
            if Instant::now() >= fin {
                return Err("presse-papiers non chargé (relu différent du texte)".to_string());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    // Quoi qu'il arrive, le texte ne reste pas sur le disque ; et un chargement raté ne laisse pas de détenteur.
    let _ = std::fs::remove_file(&fichier);
    if resultat.is_err() {
        arreter_detenteur(m);
    }
    resultat
}

/// Ce que la purge a constaté.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Vidage {
    /// Le presse-papiers est vide à la relecture.
    pub vide: bool,
    /// Sinon, la longueur de ce qu'il contient encore (jamais le contenu).
    pub reste: Option<usize>,
    /// Laissé tel quel parce qu'il ne contenait plus NOTRE texte (une autre application a copié depuis).
    pub laisse: bool,
}

/// Purge le presse-papiers. `seulement_si` : ne remplace le contenu que s'il est encore ce texte (après un secret
/// collé : ce que l'utilisateur a copié depuis n'est pas effacé) ; `None` : vide dans tous les cas. Bloquant.
pub fn vider(m: &Milieu, seulement_si: Option<&str>) -> Result<Vidage, String> {
    let display = m.display.clone().ok_or("pas d'affichage X11 : presse-papiers indisponible")?;
    arreter_detenteur(m);
    let relire = || lire(&display, Duration::from_millis(500)).ok().flatten();
    let mut contenu = relire();
    if let (Some(c), Some(s)) = (&contenu, seulement_si) {
        if c != s {
            return Ok(Vidage { vide: false, reste: Some(c.chars().count()), laisse: true });
        }
    }
    if contenu.is_some() {
        // Encore là (ressorti par le gestionnaire de presse-papiers, ou tenu par une autre application) : un
        // détenteur vide prend la place un instant.
        lancer_detenteur(m, &display, None)?;
        let fin = Instant::now() + Duration::from_millis(2000);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            contenu = relire();
            if contenu.is_none() || Instant::now() >= fin {
                break;
            }
        }
    }
    Ok(Vidage { vide: contenu.is_none(), reste: contenu.map(|c| c.chars().count()), laisse: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relecture du 12/11 : un secret chargé par le service et resté dans le presse-papiers n'est jamais rendu par
    /// `GET /presse-papiers` (donc ni par `ecran presse-papiers`, ni par `ecran copier`) — seulement sa longueur.
    #[test]
    fn un_secret_charge_n_est_jamais_rendu() {
        let faux = "faux-secret-de-test-123";
        assert_eq!(reponse_lue(Some(faux.into()))["texte"], faux, "pas encore noté : rendu");
        noter_secret(faux);
        let r = reponse_lue(Some(faux.into()));
        assert_eq!(r["texte"], serde_json::Value::Null, "{r}");
        assert_eq!(r["secret"], true);
        assert_eq!(r["longueur"], 23);
        assert!(!r.to_string().contains(faux));
        assert_eq!(reponse_lue(Some("copié par l'utilisateur".into()))["texte"], "copié par l'utilisateur");
        assert_eq!(reponse_lue(None)["texte"], serde_json::Value::Null);
    }

    #[test]
    fn noms_du_contrat() {
        // La recette des impôts arrête cette unité par son nom pour purger un mot de passe collé (carte 05).
        assert_eq!(UNITE, "pilote-ecran-presse-papiers");
        assert_eq!(FICHIER_TEXTE, "coller.txt");
        assert_eq!(ARG_TENIR, "--tenir-presse-papiers");
    }

    #[test]
    fn le_detenteur_sans_argument_est_une_erreur_d_usage_et_un_fichier_absent_une_erreur() {
        assert_eq!(tenir(None), 2);
        assert_eq!(tenir(Some("/nonexistant/coller.txt")), 1);
    }

    /// Le texte à coller est effacé du disque dès que le détenteur l'a lu, même s'il ne peut pas ouvrir d'affichage.
    #[test]
    fn le_fichier_du_texte_est_efface_des_la_lecture() {
        let t = tempfile::tempdir().expect("tmp");
        let f = t.path().join("coller.txt");
        std::fs::write(&f, "texte fictif").expect("écrit");
        // Sur un affichage qui n'existe pas, le détenteur échoue (code 1) — après avoir effacé le fichier.
        let code = tenir_sur(f.to_str(), Some(":999999"));
        assert_eq!(code, 1);
        assert!(!f.exists(), "le texte ne reste pas sur le disque");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les routes du pont : `GET /presse-papiers` (lecture), `POST /presse-papiers` (charger ou vider : exige le jeton).

/// Le corps de `POST /presse-papiers`.
#[derive(serde::Deserialize)]
pub struct Demande {
    #[serde(default)]
    lecteur: String,
    /// Dossier d'état de la commande : doit être celui du service.
    #[serde(default)]
    etat: Option<String>,
    /// Le texte à mettre dans le presse-papiers (absent avec `vider`).
    #[serde(default)]
    texte: Option<String>,
    #[serde(default)]
    vider: bool,
    /// `ecran stop` : arrête le détenteur de l'agent (il purge en partant, s'il tient encore le presse-papiers) ;
    /// ce qu'une autre application a copié depuis n'est pas touché. Toujours permis, comme `vider`.
    #[serde(default)]
    purger: bool,
}

impl std::fmt::Debug for Demande {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Jamais le texte : seulement sa longueur.
        write!(
            f,
            "Demande {{ lecteur: {:?}, vider: {}, texte: <{} caractère(s)> }}",
            self.lecteur,
            self.vider,
            self.texte.as_ref().map(|t| t.chars().count()).unwrap_or(0)
        )
    }
}

fn reponse(code: axum::http::StatusCode, v: serde_json::Value) -> axum::response::Response {
    use axum::response::IntoResponse;
    (code, axum::Json(v)).into_response()
}

/// `GET /presse-papiers` : le contenu du presse-papiers, lu à l'instant (lecture seule, comme `/selection`).
pub async fn route_lire(axum::extract::State(e): axum::extract::State<crate::pont::Etat>) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(display) = e.milieu.display.clone() else {
        return reponse(StatusCode::CONFLICT, serde_json::json!({"erreur": "pas d'affichage X11"}));
    };
    match crate::pont::bureau::borne(Duration::from_secs(4), move || lire(&display, Duration::from_secs(2))).await {
        Ok(t) => reponse(StatusCode::OK, reponse_lue(t)),
        Err(m) => reponse(StatusCode::CONFLICT, serde_json::json!({"erreur": m})),
    }
}

/// `POST /presse-papiers` : charge le presse-papiers (réservé au détenteur de l'écran, jamais sous STOP : celui de
/// l'utilisateur est remplacé) ou le vide (toujours permis : purger un secret ne se refuse pas). Rien n'est journalisé du
/// texte, seulement sa longueur.
pub async fn route_ecrire(
    axum::extract::State(e): axum::extract::State<crate::pont::Etat>,
    corps: axum::body::Bytes,
) -> axum::response::Response {
    use crate::agir::gardes;
    use axum::http::StatusCode;
    use serde_json::json;
    let d: Demande = match serde_json::from_slice(&corps) {
        Ok(d) => d,
        // Le message ne recopie jamais le corps (il porte le texte).
        Err(_) => return reponse(StatusCode::BAD_REQUEST, json!({"erreur": "requête illisible (JSON attendu)"})),
    };
    let refus = |code: ecran_commun::Code, message: String, suite: Option<String>| {
        reponse(StatusCode::OK, json!({"ok": false, "code": code.valeur(), "message": message, "suite": suite}))
    };
    let dossiers = &e.milieu.dossiers;
    if let Some(p) = d.etat.as_deref() {
        if !gardes::meme_dossier(Path::new(p), &dossiers.etat) {
            return refus(
                ecran_commun::Code::Usage,
                format!("dossier d'état de la commande ≠ celui du service ({}) : rien n'est fait", dossiers.etat.display()),
                Some("vérifie PILOTE_ETAT et PILOTE_REGARD_PORT".into()),
            );
        }
    }
    let journal = |commande: &str, args: Vec<String>, sortie: u8| {
        gardes::journaliser(
            dossiers,
            &json!({"ts": gardes::horodatage_local(std::time::SystemTime::now()), "agent": d.lecteur,
                    "commande": commande, "args": args, "sortie": sortie, "fenetre": "", "par": "ecran-service"}),
        );
    };
    let m = e.milieu;
    if d.purger && !d.vider {
        let fait = crate::pont::bureau::borne(Duration::from_secs(6), move || {
            arreter_detenteur(m);
            Ok(())
        })
        .await;
        journal("presse-papiers", vec!["--purger".into()], if fait.is_ok() { 0 } else { 2 });
        return match fait {
            Ok(()) => reponse(StatusCode::OK, json!({"ok": true, "code": 0})),
            Err(msg) => refus(ecran_commun::Code::Introuvable, msg, None),
        };
    }
    if d.vider {
        return match crate::pont::bureau::borne(Duration::from_secs(8), move || vider(m, None)).await {
            Ok(v) => {
                journal("presse-papiers", vec!["--vider".into()], if v.vide { 0 } else { 2 });
                reponse(StatusCode::OK, json!({"ok": v.vide, "code": if v.vide { 0 } else { 2 }, "vide": v.vide, "reste": v.reste}))
            }
            Err(msg) => refus(ecran_commun::Code::Introuvable, msg, None),
        };
    }
    let Some(texte) = d.texte.clone().filter(|t| !t.is_empty()) else {
        return reponse(StatusCode::BAD_REQUEST, json!({"erreur": "texte, vider ou purger requis"}));
    };
    // Charger remplace le presse-papiers de l'utilisateur : mêmes garde-fous qu'une action (STOP, réservation du détenteur).
    let etat_pilote = gardes::lire(dossiers);
    let exiger_cadre = gardes::GardesFichiers::nouveau(dossiers.clone()).exiger_cadre;
    if let Err(r) = gardes::controler(&etat_pilote, &d.lecteur, exiger_cadre)
        .and_then(|_| gardes::exiger_detenteur(&etat_pilote, &d.lecteur))
    {
        journal("copier", vec![format!("<{} caractère(s)>", texte.chars().count())], r.code.valeur());
        return refus(r.code, r.message, r.suite);
    }
    let n = texte.chars().count();
    match crate::pont::bureau::borne(Duration::from_secs(8), move || charger(m, &texte)).await {
        Ok(()) => {
            journal("copier", vec![format!("<{n} caractère(s)>")], 0);
            reponse(StatusCode::OK, json!({"ok": true, "code": 0, "longueur": n}))
        }
        Err(msg) => {
            journal("copier", vec![format!("<{n} caractère(s)>")], 2);
            refus(ecran_commun::Code::Introuvable, msg, None)
        }
    }
}
