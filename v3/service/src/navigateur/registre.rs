//! Le registre des navigateurs d'agent et le jugement de PROVENANCE (décision 1 du 12/11/2026).
//!
//! Un navigateur est **d'agent** s'il a été lancé par `ecran lancer` ou `ecran navigateur ouvrir` :
//! - son processus est inscrit au registre (`<dossier d'état>/navigateurs.json`, écrit par la commande) — même pid ET
//!   même date de naissance (un pid réattribué ne compte pas) ;
//! - ou il appartient à une unité systemd `pilote-app-*` : par son groupe de contrôle (`/proc/PID/cgroup`), ou — Chrome
//!   se range lui-même dans une portée `app-com.google.Chrome-PID.scope` après son démarrage (relevé sur le poste le
//!   12/11 : les Chrome 9222 et 9223) — parce que ses enfants (zygotes, moteurs de rendu) sont restés dans le groupe de
//!   l'unité `pilote-app-*` voisine.
//!
//! Tout autre navigateur (Firefox, un Chrome que l'utilisateur ouvre lui-même, QUEL QUE SOIT son port de débogage) est à
//! l'utilisateur : lu, jamais piloté. Dans le doute (processus illisible, provenance inconnue) : à l'utilisateur.
//!
//! En ESSAI seulement (banc), les Chrome de test que le lanceur du banc déclare au service par `REGARD_CDP_PORTS`
//! sont tenus pour des navigateurs d'agent (c'est le banc qui les a lancés) — sauf ceux que `ECRAN_PORTS_UTILISATEUR_ESSAI`
//! désigne pour SIMULER un navigateur de l'utilisateur. Sur le poste, le port ne prouve plus rien.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Nom du registre dans le dossier d'état.
pub const FICHIER: &str = "navigateurs.json";
/// Préfixe des unités systemd des applis lancées par `ecran lancer` / `ecran navigateur ouvrir`.
pub const PREFIXE_UNITE: &str = "pilote-app-";

/// Un navigateur lancé par `ecran navigateur ouvrir` (écrit par la commande, lu par le service).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entree {
    pub port: u16,
    pub pid: u32,
    /// Date de naissance du processus (champ 22 de `/proc/PID/stat`, en tics depuis le démarrage du noyau).
    #[serde(default)]
    pub debut: u64,
    /// `pilote`, `jetable` ou un nom.
    #[serde(default)]
    pub profil: String,
    /// Dossier du profil (`--user-data-dir`).
    #[serde(default)]
    pub dossier: String,
    /// Dossier de téléchargement de l'agent pour ce navigateur.
    #[serde(default)]
    pub telechargements: String,
    /// L'agent qui l'a lancé.
    #[serde(default)]
    pub par: String,
    #[serde(default)]
    pub ts: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unite: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Registre {
    #[serde(default)]
    pub navigateurs: Vec<Entree>,
}

/// Le registre du dossier d'état (absent ou illisible : vide — jamais une erreur, le doute profite à l'utilisateur).
pub fn lire(etat: &Path) -> Registre {
    std::fs::read(etat.join(FICHIER))
        .ok()
        .and_then(|o| serde_json::from_slice(&o).ok())
        .unwrap_or_default()
}

/// Les champs de `/proc/PID/stat` APRÈS le nom du processus (qui peut contenir des espaces et des parenthèses).
fn champs_stat(proc: &Path, pid: u32) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    let apres = &s[s.rfind(')')? + 1..];
    Some(apres.split_whitespace().map(String::from).collect())
}

/// Date de naissance d'un processus VIVANT (ni zombie ni mort).
pub fn debut_du_pid(proc: &Path, pid: u32) -> Option<u64> {
    let c = champs_stat(proc, pid)?;
    if matches!(c.first().map(String::as_str), Some("Z") | Some("X")) {
        return None;
    }
    // Après « ) » : état (3), ppid (4)… la naissance est le champ 22, donc l'indice 19.
    c.get(19)?.parse().ok()
}

pub fn parent_du_pid(proc: &Path, pid: u32) -> Option<u32> {
    champs_stat(proc, pid)?.get(1)?.parse().ok()
}

/// L'unité `pilote-app-*` d'un contenu de `/proc/PID/cgroup` (lignes `0::/chemin`, ou `N:contrôleurs:/chemin`).
pub fn unite_pilote_app(cgroup: &str) -> Option<String> {
    for ligne in cgroup.lines() {
        let chemin = ligne.splitn(3, ':').nth(2).unwrap_or("");
        for segment in chemin.split('/') {
            if segment.starts_with(PREFIXE_UNITE)
                && (segment.ends_with(".service") || segment.ends_with(".scope"))
            {
                return Some(segment.to_string());
            }
        }
    }
    None
}

/// Le chemin de groupe de contrôle (hiérarchie unifiée d'abord) d'un contenu de `/proc/PID/cgroup`.
fn chemin_cgroup(cgroup: &str) -> Option<String> {
    let mut autre = None;
    for ligne in cgroup.lines() {
        let mut m = ligne.splitn(3, ':');
        let (n, _, chemin) = (m.next()?, m.next()?, m.next()?);
        if n == "0" {
            return Some(chemin.to_string());
        }
        autre.get_or_insert_with(|| chemin.to_string());
    }
    autre
}

/// Les mots d'une ligne `/proc/PID/cmdline`. Les arguments y sont séparés par NUL — sauf pour Chrome, qui réécrit
/// son titre de processus en UNE chaîne séparée par des espaces (relevé au banc le 12/11 : sans cela, le port d'un
/// vrai Chrome n'était jamais lu). On coupe donc sur les deux : seuls des mots sans espace nous intéressent.
fn arguments(cmdline: &[u8]) -> Vec<String> {
    cmdline
        .split(|b| *b == 0 || b.is_ascii_whitespace())
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).to_string())
        .collect()
}

/// Le port de `--remote-debugging-port` d'une ligne de commande (arguments séparés par NUL).
pub fn port_de_debogage(cmdline: &[u8]) -> Option<u16> {
    let args = arguments(cmdline);
    for (i, a) in args.iter().enumerate() {
        if let Some(v) = a.strip_prefix("--remote-debugging-port=") {
            return v.trim().parse().ok();
        }
        if a == "--remote-debugging-port" {
            return args.get(i + 1).and_then(|v| v.trim().parse().ok());
        }
    }
    None
}

/// Cette fenêtre est-elle celle d'un navigateur (Chrome, Chromium et dérivés ; Firefox a sa propre règle) ?
/// Par sa classe, son titre, ou la ligne de commande de son processus (port de débogage : Chrome ou Electron).
pub fn est_navigateur(titre: &str, classe: &str, cmdline: Option<&[u8]>) -> bool {
    let c = classe.trim().to_lowercase();
    const CLASSES: &[&str] = &[
        "google-chrome",
        "chromium",
        "chrome",
        "brave",
        "microsoft-edge",
        "vivaldi",
        "opera",
    ];
    if CLASSES.iter().any(|k| c.contains(k)) {
        return true;
    }
    let t = titre.trim_end();
    if t.ends_with("Google Chrome") || t.ends_with("Chromium") {
        return true;
    }
    cmdline.is_some_and(|l| port_de_debogage(l).is_some())
}

/// D'où vient un navigateur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// Lancé par un agent (la raison dit comment on le sait) : pilotable sous réservation.
    Agent(String),
    /// Ouvert par l'utilisateur, ou provenance inconnue : lecture seule.
    Utilisateur(String),
}

impl Provenance {
    pub fn est_agent(&self) -> bool {
        matches!(self, Provenance::Agent(_))
    }

    pub fn raison(&self) -> &str {
        match self {
            Provenance::Agent(r) | Provenance::Utilisateur(r) => r,
        }
    }
}

/// Le juge : tout ce qu'il lit est sur disque (`/proc`, `/sys/fs/cgroup`, le registre), relu à chaque jugement.
#[derive(Clone, Debug)]
pub struct Juge {
    pub essai: bool,
    /// Essai seulement : ports des Chrome de test déclarés par le lanceur du banc (`REGARD_CDP_PORTS`).
    pub ports_declares: Vec<u16>,
    /// Essai seulement : ports qui SIMULENT un navigateur de l'utilisateur (`ECRAN_PORTS_UTILISATEUR_ESSAI`).
    pub ports_utilisateur: Vec<u16>,
    pub etat: PathBuf,
    pub proc: PathBuf,
    pub cgroup: PathBuf,
}

impl Juge {
    pub fn nouveau(etat: PathBuf, essai: bool, ports_declares: Vec<u16>, ports_utilisateur: Vec<u16>) -> Self {
        Juge {
            essai,
            ports_declares,
            ports_utilisateur,
            etat,
            proc: PathBuf::from("/proc"),
            cgroup: PathBuf::from("/sys/fs/cgroup"),
        }
    }

    pub fn du_milieu(m: &crate::milieu::Milieu) -> Self {
        Juge::nouveau(
            m.dossiers.etat.clone(),
            m.essai,
            if m.essai { m.ports_cdp.clone() } else { vec![] },
            if m.essai { m.ports_utilisateur.clone() } else { vec![] },
        )
    }

    fn cmdline(&self, pid: u32) -> Option<Vec<u8>> {
        std::fs::read(self.proc.join(pid.to_string()).join("cmdline")).ok()
    }

    /// Le processus `pid` est-il `ancetre`, ou l'un de ses descendants proches (4 générations) ?
    fn descend_de(&self, mut pid: u32, ancetre: u32) -> bool {
        for _ in 0..5 {
            if pid == ancetre {
                return true;
            }
            match parent_du_pid(&self.proc, pid) {
                Some(p) if p > 1 => pid = p,
                _ => return false,
            }
        }
        false
    }

    /// Chrome sorti dans sa propre portée : une unité `pilote-app-*` VOISINE (même tranche) garde ses enfants.
    fn unite_par_les_enfants(&self, pid: u32, cgroup: &str) -> Option<String> {
        let chemin = chemin_cgroup(cgroup)?;
        let dossier = self.cgroup.join(chemin.trim_start_matches('/'));
        let tranche = dossier.parent()?;
        for e in std::fs::read_dir(tranche).ok()?.flatten().take(4096) {
            let nom = e.file_name().to_string_lossy().to_string();
            if !nom.starts_with(PREFIXE_UNITE) {
                continue;
            }
            let Ok(procs) = std::fs::read_to_string(e.path().join("cgroup.procs")) else {
                continue;
            };
            for p in procs.lines().filter_map(|l| l.trim().parse::<u32>().ok()).take(512) {
                if self.descend_de(p, pid) {
                    return Some(nom);
                }
            }
        }
        None
    }

    /// La provenance du processus d'un navigateur.
    pub fn juger_pid(&self, pid: u32) -> Provenance {
        let Some(debut) = debut_du_pid(&self.proc, pid) else {
            return Provenance::Utilisateur(format!(
                "processus {pid} illisible : provenance inconnue, tenu pour un navigateur de l'utilisateur"
            ));
        };
        if let Some(e) = lire(&self.etat)
            .navigateurs
            .iter()
            .find(|e| e.pid == pid && e.debut == debut)
        {
            return Provenance::Agent(format!(
                "inscrit au registre des navigateurs (profil {}, port {}, lancé par {})",
                if e.profil.is_empty() { "?" } else { &e.profil },
                e.port,
                if e.par.is_empty() { "?" } else { &e.par }
            ));
        }
        let cgroup = std::fs::read_to_string(self.proc.join(pid.to_string()).join("cgroup")).unwrap_or_default();
        if let Some(u) = unite_pilote_app(&cgroup) {
            return Provenance::Agent(format!("lancé par `ecran` (unité systemd {u})"));
        }
        if let Some(u) = self.unite_par_les_enfants(pid, &cgroup) {
            return Provenance::Agent(format!(
                "lancé par `ecran` (unité systemd {u}, qui garde ses processus enfants)"
            ));
        }
        let port = self.cmdline(pid).and_then(|l| port_de_debogage(&l));
        if self.essai {
            if let Some(p) = port.filter(|p| self.ports_declares.contains(p) && !self.ports_utilisateur.contains(p)) {
                return Provenance::Agent(format!(
                    "Chrome de test déclaré au service d'essai (port {p}, REGARD_CDP_PORTS)"
                ));
            }
        }
        Provenance::Utilisateur(match port {
            Some(p) => format!(
                "port de débogage {p}, mais aucune trace d'un lancement par `ecran` (ni unité pilote-app-*, ni registre)"
            ),
            None => "aucune trace d'un lancement par `ecran` (ni unité pilote-app-*, ni registre)".to_string(),
        })
    }

    /// Le processus du navigateur qui tient ce port de débogage : celui qui tient la PRISE D'ÉCOUTE de
    /// 127.0.0.1:PORT (`/proc/net/tcp` et ses descripteurs). Le registre et les lignes de commande ne désignent que
    /// des CANDIDATS : un Chrome lancé avec le port d'un navigateur déjà ouvert (celui de l'utilisateur) n'ouvre pas ce port,
    /// reste vivant, et se faisait inscrire avec lui (relecture du 12/11) — il ne tient pas la prise, il n'est pas
    /// rendu. Personne ne la tient parmi les candidats : `None` (provenance inconnue, donc à l'utilisateur).
    pub fn pid_du_port(&self, port: u16) -> Option<u32> {
        let inodes = ecran_commun::prises::inodes_a_l_ecoute(&self.proc, port);
        if inodes.is_empty() {
            return None;
        }
        let tient = |pid: u32| ecran_commun::prises::tient_une_prise(&self.proc, pid, &inodes);
        if let Some(e) = lire(&self.etat)
            .navigateurs
            .iter()
            .find(|e| e.port == port && debut_du_pid(&self.proc, e.pid) == Some(e.debut) && tient(e.pid))
        {
            return Some(e.pid);
        }
        for e in std::fs::read_dir(&self.proc).ok()?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let Some(l) = self.cmdline(pid) else { continue };
            if port_de_debogage(&l) == Some(port)
                && !arguments(&l).iter().any(|a| a.starts_with("--type="))
                && tient(pid)
            {
                return Some(pid);
            }
        }
        None
    }

    /// La provenance du navigateur qui sert ce port DevTools (une clé `devtools|PORT|…` sans fenêtre connue).
    pub fn juger_port(&self, port: u16) -> Provenance {
        match self.pid_du_port(port) {
            Some(pid) => self.juger_pid(pid),
            None => Provenance::Utilisateur(format!(
                "aucun processus connu pour le port de débogage {port} : provenance inconnue"
            )),
        }
    }

    /// Les ports des navigateurs du registre dont le processus vit encore (à scruter en plus des ports déclarés).
    pub fn ports_du_registre(&self) -> Vec<u16> {
        let mut v: Vec<u16> = lire(&self.etat)
            .navigateurs
            .iter()
            .filter(|e| debut_du_pid(&self.proc, e.pid) == Some(e.debut))
            .map(|e| e.port)
            .collect();
        // (Scruter un port ne donne aucun droit : la provenance se juge par la prise, `pid_du_port`.)
        v.sort_unstable();
        v.dedup();
        v
    }

    /// L'entrée vivante du registre pour ce port — seulement si son processus tient la prise d'écoute du port.
    pub fn entree_du_port(&self, port: u16) -> Option<Entree> {
        let inodes = ecran_commun::prises::inodes_a_l_ecoute(&self.proc, port);
        lire(&self.etat).navigateurs.into_iter().find(|e| {
            e.port == port
                && debut_du_pid(&self.proc, e.pid) == Some(e.debut)
                && ecran_commun::prises::tient_une_prise(&self.proc, e.pid, &inodes)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un faux `/proc` et un faux `/sys/fs/cgroup` dans un dossier temporaire.
    struct Faux {
        _t: tempfile::TempDir,
        juge: Juge,
    }

    impl Faux {
        fn nouveau(essai: bool) -> Self {
            let t = tempfile::tempdir().expect("tmp");
            let (proc, cgroup, etat) = (t.path().join("proc"), t.path().join("cgroup"), t.path().join("etat"));
            for d in [&proc, &cgroup, &etat] {
                std::fs::create_dir_all(d).expect("dossier");
            }
            let mut juge = Juge::nouveau(etat, essai, vec![], vec![]);
            juge.proc = proc;
            juge.cgroup = cgroup;
            Faux { _t: t, juge }
        }

        /// Un processus : ligne de commande, parent, naissance, groupe de contrôle.
        fn processus(&self, pid: u32, args: &[&str], ppid: u32, debut: u64, cgroup: &str) {
            let d = self.juge.proc.join(pid.to_string());
            std::fs::create_dir_all(&d).expect("pid");
            let mut l = vec![];
            for a in args {
                l.extend_from_slice(a.as_bytes());
                l.push(0);
            }
            std::fs::write(d.join("cmdline"), l).expect("cmdline");
            // Le nom contient un espace et une parenthèse, comme « (Web Content) » : le découpage doit y résister.
            let reste = format!("S {ppid} 1 1 0 -1 4194560 1 0 0 0 1 1 0 0 20 0 1 0 {debut} 1 1");
            std::fs::write(d.join("stat"), format!("{pid} (chrome (x) y) {reste}")).expect("stat");
            std::fs::write(d.join("cgroup"), format!("0::{cgroup}\n")).expect("cgroup");
            let g = self.juge.cgroup.join(cgroup.trim_start_matches('/'));
            std::fs::create_dir_all(&g).expect("groupe");
            let f = g.join("cgroup.procs");
            let mut p = std::fs::read_to_string(&f).unwrap_or_default();
            p.push_str(&format!("{pid}\n"));
            std::fs::write(f, p).expect("procs");
        }

        /// Le processus `pid` tient la prise d'écoute de 127.0.0.1:`port` (inode `inode`).
        fn ecoute(&self, pid: u32, port: u16, inode: u64) {
            let net = self.juge.proc.join("net");
            std::fs::create_dir_all(&net).expect("net");
            let f = net.join("tcp");
            let mut t = std::fs::read_to_string(&f)
                .unwrap_or_else(|_| "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n".into());
            t.push_str(&format!(
                "   9: 0100007F:{port:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 {inode} 1 0\n"
            ));
            std::fs::write(&f, t).expect("tcp");
            let fd = self.juge.proc.join(pid.to_string()).join("fd");
            std::fs::create_dir_all(&fd).expect("fd");
            std::os::unix::fs::symlink(format!("socket:[{inode}]"), fd.join(format!("{inode}"))).expect("prise");
        }

        fn inscrire(&self, e: Entree) {
            let mut r = lire(&self.juge.etat);
            r.navigateurs.push(e);
            std::fs::write(self.juge.etat.join(FICHIER), serde_json::to_vec(&r).expect("json")).expect("registre");
        }
    }

    const APP: &str = "/user.slice/user-1000.slice/user\u{40}1000.service/app.slice";

    #[test]
    fn unite_lue_dans_le_groupe_de_controle() {
        // Relevé sur le poste (12/11) : les unités de `ecran lancer` sont des services transitoires de app.slice.
        assert_eq!(
            unite_pilote_app(&format!("0::{APP}/pilote-app-gnome-calculator-1794300001.service\n")),
            Some("pilote-app-gnome-calculator-1794300001.service".into())
        );
        // Hiérarchie v1 (plusieurs lignes) et portée.
        assert_eq!(
            unite_pilote_app("12:pids:/user.slice/x\n1:name=systemd:/user.slice/pilote-app-chromium-5.scope\n"),
            Some("pilote-app-chromium-5.scope".into())
        );
        // Le Chrome que l'utilisateur ouvre depuis le dock ; un terminal ; un nom qui ressemble sans être une unité.
        for c in [
            format!("0::{APP}/app-com.google.Chrome-3430302.scope\n"),
            format!("0::{APP}/snap.code.code-b26379c7.scope\n"),
            "0::/user.slice/pilote-app-faux/dossier\n".to_string(),
            String::new(),
        ] {
            assert_eq!(unite_pilote_app(&c), None, "{c}");
        }
    }

    #[test]
    fn port_et_navigateur_reconnus() {
        assert_eq!(
            port_de_debogage(b"/opt/google/chrome/chrome\0--remote-debugging-port=9223\0--user-data-dir=x\0"),
            Some(9223)
        );
        assert_eq!(port_de_debogage(b"chrome\0--remote-debugging-port\09222\0"), Some(9222));
        assert_eq!(port_de_debogage(b"python3\0temoin.py\0"), None);
        // Un VRAI Chrome : son titre de processus est une seule chaîne, séparée par des espaces.
        assert_eq!(
            port_de_debogage(b"/opt/google/chrome/chrome --user-data-dir=/h/.local/share/pilote-chrome --remote-debugging-port=9222 --no-first-run"),
            Some(9222)
        );
        assert_eq!(port_de_debogage(b"chrome --remote-debugging-port 9416 x"), Some(9416));
        assert_eq!(port_de_debogage(b"chrome --autre--remote-debugging-port=1"), None);
        assert!(est_navigateur("Impôts - Google Chrome", "Google-chrome", None));
        assert!(est_navigateur("Sans titre", "chromium-browser", None));
        assert!(est_navigateur("Catalogue - Google Chrome", "temoin_gtk3.py", None), "par son titre");
        assert!(est_navigateur("Appli", "electron", Some(b"appli\0--remote-debugging-port=9230\0")));
        assert!(!est_navigateur("Calculatrice", "gnome-calculator", Some(b"gnome-calculator\0")));
        assert!(!est_navigateur("main.rs - Visual Studio Code", "Code", None), "VS Code a sa propre règle");
    }

    /// Les deux Chrome d'agent du poste (9222 pilote, 9223 Catalogue), tels que relevés le 12/11 : le processus du
    /// navigateur est dans SA portée `app-com.google.Chrome-PID.scope`, ses enfants dans l'unité `pilote-app-*`.
    #[test]
    fn chrome_lance_par_ecran_reconnu_par_son_unite_meme_sorti_dans_sa_portee() {
        let f = Faux::nouveau(false);
        let unite = format!("{APP}/pilote-app-google-chrome-1794300422.service");
        f.processus(
            3430302,
            &["/opt/google/chrome/chrome", "--user-data-dir=/maison/x/.local/share/pilote-chrome", "--remote-debugging-port=9222"],
            6661,
            141934164,
            &format!("{APP}/app-com.google.Chrome-3430302.scope"),
        );
        f.processus(3430307, &["/opt/google/chrome/chrome", "--type=zygote"], 3430302, 141934170, &unite);
        f.processus(3430349, &["/opt/google/chrome/chrome", "--type=renderer"], 3430307, 141934300, &unite);
        f.ecoute(3430302, 9222, 5001);
        let p = f.juge.juger_pid(3430302);
        assert!(p.est_agent(), "{p:?}");
        assert!(p.raison().contains("pilote-app-google-chrome-1794300422.service"), "{p:?}");
        // Une appli qui reste dans son unité (cas simple).
        f.processus(500, &["gnome-calculator"], 6661, 9, &format!("{APP}/pilote-app-gnome-calculator-1.service"));
        assert!(f.juge.juger_pid(500).est_agent());
        assert_eq!(f.juge.pid_du_port(9222), Some(3430302), "le processus principal, pas un --type=");
        // Les enfants de Chrome portent aussi le port dans leur titre (une seule chaîne) : jamais pris pour le principal.
        f.processus(3430400, &["/opt/google/chrome/chrome --type=renderer --remote-debugging-port=9222 --lang=fr"], 3430307, 141934400, &unite);
        assert_eq!(f.juge.pid_du_port(9222), Some(3430302));
        assert!(f.juge.juger_port(9222).est_agent(), "9222 n'est plus « à l'utilisateur » par son numéro");
    }

    /// Un Chrome que l'utilisateur ouvre lui-même : lecture seule, QUEL QUE SOIT son port — y compris un port de la plage
    /// des agents, y compris à côté d'un Chrome d'agent.
    #[test]
    fn chrome_ouvert_par_l_utilisateur_reste_a_lui_quel_que_soit_le_port() {
        let f = Faux::nouveau(false);
        // Le Chrome d'agent voisin (son unité ne doit pas déteindre sur celui de l'utilisateur).
        let unite = format!("{APP}/pilote-app-google-chrome-1794300422.service");
        f.processus(100, &["chrome", "--remote-debugging-port=9222"], 1, 5, &format!("{APP}/app-com.google.Chrome-100.scope"));
        f.processus(101, &["chrome", "--type=zygote"], 100, 6, &unite);
        // L'utilisateur, depuis le dock, sans port ; puis avec un port de la plage des agents ; puis 9224.
        f.processus(200, &["/opt/google/chrome/chrome"], 1, 7, &format!("{APP}/app-com.google.Chrome-200.scope"));
        f.processus(201, &["/opt/google/chrome/chrome", "--type=zygote"], 200, 8, &format!("{APP}/app-com.google.Chrome-200.scope"));
        f.processus(300, &["chrome", "--remote-debugging-port=9226"], 1, 9, &format!("{APP}/app-gnome-google\\x2dchrome-300.scope"));
        f.processus(400, &["chrome", "--remote-debugging-port=9224"], 1, 10, "/user.slice/user-1000.slice/session-2.scope");
        f.ecoute(300, 9226, 5002);
        for pid in [200, 300, 400] {
            let p = f.juge.juger_pid(pid);
            assert!(!p.est_agent(), "{pid} : {p:?}");
        }
        assert!(f.juge.juger_pid(300).raison().contains("9226"));
        assert!(f.juge.juger_pid(100).est_agent());
        assert!(!f.juge.juger_port(9226).est_agent());
        // Dans le doute : un processus disparu, un port que personne ne tient.
        assert!(!f.juge.juger_pid(99999).est_agent());
        assert!(!f.juge.juger_port(9300).est_agent());
    }

    /// Sur le POSTE, en lecture seule (`/proc`, `/sys/fs/cgroup` ; aucun fichier d'état réel lu, rien d'écrit) : les
    /// processus donnés par `ECRAN_TEST_PID_AGENT` (liste à virgules) doivent être jugés d'agent, ceux de
    /// `ECRAN_TEST_PID_UTILISATEUR` de l'utilisateur. Ignoré par défaut : il dépend de ce qui tourne sur la machine.
    #[test]
    #[ignore = "lit les processus réels du poste : ECRAN_TEST_PID_AGENT=… ECRAN_TEST_PID_UTILISATEUR=… cargo test -- --ignored"]
    fn provenance_des_processus_reels_du_poste() {
        let t = tempfile::tempdir().expect("tmp");
        let juge = Juge::nouveau(t.path().to_path_buf(), false, vec![], vec![]);
        let pids = |var: &str| -> Vec<u32> {
            std::env::var(var)
                .unwrap_or_default()
                .split(',')
                .filter_map(|p| p.trim().parse().ok())
                .collect()
        };
        let (agents, utilisateur) = (pids("ECRAN_TEST_PID_AGENT"), pids("ECRAN_TEST_PID_UTILISATEUR"));
        assert!(!agents.is_empty() || !utilisateur.is_empty(), "donne au moins un pid");
        for pid in agents {
            let p = juge.juger_pid(pid);
            println!("{pid} → {p:?}");
            assert!(p.est_agent(), "{pid} devrait être d'agent : {p:?}");
        }
        for pid in utilisateur {
            let p = juge.juger_pid(pid);
            println!("{pid} → {p:?}");
            assert!(!p.est_agent(), "{pid} devrait être à l'utilisateur : {p:?}");
        }
    }

    #[test]
    fn registre_meme_pid_et_meme_naissance_seulement() {
        let f = Faux::nouveau(true);
        f.processus(700, &["chrome", "--remote-debugging-port=9415", "--user-data-dir=/b/etat/p"], 1, 4242, "/banc");
        f.inscrire(Entree { port: 9415, pid: 700, debut: 4242, profil: "jetable".into(), par: "claude".into(), ..Default::default() });
        f.ecoute(700, 9415, 5003);
        let p = f.juge.juger_pid(700);
        assert!(p.est_agent() && p.raison().contains("registre"), "{p:?}");
        assert_eq!(f.juge.ports_du_registre(), vec![9415]);
        assert_eq!(f.juge.entree_du_port(9415).map(|e| e.profil), Some("jetable".into()));
        // Le même pid repris par un AUTRE processus (naissance différente) : l'inscription ne vaut plus.
        f.processus(701, &["chrome", "--remote-debugging-port=9416"], 1, 5000, "/banc");
        f.inscrire(Entree { port: 9416, pid: 701, debut: 1, ..Default::default() });
        assert!(!f.juge.juger_pid(701).est_agent(), "pid réattribué");
        assert_eq!(f.juge.ports_du_registre(), vec![9415], "une entrée morte n'est plus scrutée");
        // Registre illisible : vide, sans erreur.
        std::fs::write(f.juge.etat.join(FICHIER), b"{pas du json").expect("écriture");
        assert!(!f.juge.juger_pid(700).est_agent());
    }

    /// Relecture du 12/11 (provenance trompée) : un Chrome « de l'utilisateur » tient le port 9440 ; l'agent lance un autre
    /// Chrome avec `--remote-debugging-port=9440`, qui ne peut pas ouvrir ce port mais reste vivant, et se fait
    /// inscrire au registre avec ce port. Le port reste jugé sur le processus qui TIENT la prise d'écoute : celui de
    /// l'utilisateur — jamais le nouveau, ni par le registre, ni par sa ligne de commande.
    #[test]
    fn un_port_tenu_par_l_utilisateur_ne_change_pas_de_main_par_le_registre() {
        let f = Faux::nouveau(false);
        f.processus(800, &["chrome", "--remote-debugging-port=9440", "--user-data-dir=/maison/x/utilisateur"], 1, 10, "/user.slice/session-2.scope");
        f.ecoute(800, 9440, 6001);
        let unite = format!("{APP}/pilote-app-google-chrome-9.service");
        f.processus(900, &["chrome", "--remote-debugging-port=9440", "--user-data-dir=/tmp/autre"], 1, 20, &unite);
        f.inscrire(Entree { port: 9440, pid: 900, debut: 20, profil: "lancer".into(), par: "claude".into(), ..Default::default() });
        assert!(f.juge.juger_pid(900).est_agent(), "le nouveau processus est bien d'agent (registre, unité)…");
        assert_eq!(f.juge.pid_du_port(9440), Some(800), "… mais la prise est tenue par celui de l'utilisateur");
        let p = f.juge.juger_port(9440);
        assert!(!p.est_agent(), "{p:?}");
        assert_eq!(f.juge.entree_du_port(9440), None, "l'entrée du registre ne vaut pas pour ce port");
        // Personne ne tient le port : provenance inconnue, à l'utilisateur (jamais le registre seul).
        f.inscrire(Entree { port: 9441, pid: 900, debut: 20, ..Default::default() });
        assert_eq!(f.juge.pid_du_port(9441), None);
        assert!(!f.juge.juger_port(9441).est_agent());
    }

    /// Banc : les Chrome de test déclarés par le lanceur sont d'agent ; un port « de l'utilisateur » simulé ne l'est pas ;
    /// un Chrome lancé HORS `ecran` et non déclaré non plus. Sur le poste, la déclaration ne compte pas.
    #[test]
    fn essai_les_chrome_declares_par_le_banc_et_la_simulation_de_l_utilisateur() {
        let mut f = Faux::nouveau(true);
        f.juge.ports_declares = vec![9370, 9371];
        f.juge.ports_utilisateur = vec![9371];
        f.processus(10, &["chrome", "--remote-debugging-port=9370"], 1, 1, "/banc");
        f.processus(11, &["python3", "temoin.py", "--remote-debugging-port=9371"], 1, 2, "/banc");
        f.processus(12, &["chrome", "--remote-debugging-port=9416"], 1, 3, "/banc");
        f.processus(13, &["chrome"], 1, 4, "/banc");
        assert!(f.juge.juger_pid(10).est_agent());
        for pid in [11, 12, 13] {
            assert!(!f.juge.juger_pid(pid).est_agent(), "{pid}");
        }
        f.juge.essai = false;
        assert!(!f.juge.juger_pid(10).est_agent(), "sur le poste, un port déclaré ne prouve rien");
    }
}
