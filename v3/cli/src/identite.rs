//! Qui appelle, quel dossier d'état, quel service.

use std::path::{Path, PathBuf};

/// Port du service sur le poste.
pub const PORT_DEFAUT: u16 = 8793;

/// `PILOTE_AGENT`, sinon déduit du client (`ecran.py:agent_courant`) : Claude Code → `claude`, `CODEX_*` → `codex`,
/// Hermès → `charli`, sinon `inconnu`.
pub fn agent_courant() -> String {
    agent_depuis(
        |k| std::env::var(k).ok(),
        std::env::vars().map(|(k, _)| k).collect(),
    )
}

pub fn agent_depuis(var: impl Fn(&str) -> Option<String>, noms: Vec<String>) -> String {
    if let Some(n) = var("PILOTE_AGENT")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return n;
    }
    if var("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || var("CLAUDE_CODE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
    {
        return "claude".into();
    }
    if noms.iter().any(|k| k.starts_with("CODEX_")) {
        return "codex".into();
    }
    if noms.iter().any(|k| k.starts_with("HERMES_"))
        || var("VIRTUAL_ENV").is_some_and(|v| v.contains("hermes"))
    {
        return "charli".into();
    }
    "inconnu".into()
}

/// La SESSION de l'agent (relecture du 12/11 : toutes les sessions Claude portent le même nom, et le `stop` de l'une
/// libérait la réservation de l'autre) : `PILOTE_SESSION` s'il est posé, sinon le processus de son client — le plus
/// proche ancêtre qui est `claude`, `codex` ou Hermès (Charli) — sous la forme « client:pid:naissance ». `None` : aucun
/// client d'agent dans les ancêtres (un script, le TPE, un banc isolé) ; on compare alors les noms seuls, comme avant.
pub fn session_courante() -> Option<String> {
    if let Some(s) = std::env::var("PILOTE_SESSION").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return Some(s);
    }
    session_depuis(Path::new("/proc"), std::process::id())
}

fn champs_stat(proc: &Path, pid: u32) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    let apres = &s[s.rfind(')')? + 1..];
    Some(apres.split_whitespace().map(String::from).collect())
}

/// (parent, naissance) d'un processus vivant.
fn parent_et_naissance(proc: &Path, pid: u32) -> Option<(u32, u64)> {
    let c = champs_stat(proc, pid)?;
    if matches!(c.first().map(String::as_str), Some("Z") | Some("X")) {
        return None;
    }
    Some((c.get(1)?.parse().ok()?, c.get(19)?.parse().ok()?))
}

/// Le client d'agent qu'est ce processus, s'il en est un. Hermès se reconnaît d'abord à son NOM de processus : le
/// service du poste est un Python lancé par `-I -c "…"`, qu'Hermès renomme lui-même « hermes » — aucun de ses
/// arguments ne finit par `hermes` (relecture finale du 04/12, C19). Un argument qui cite seulement `~/.hermes` ou un
/// venv au nom voisin n'en fait pas un client.
fn client(proc: &Path, pid: u32) -> Option<&'static str> {
    let comm = std::fs::read_to_string(proc.join(pid.to_string()).join("comm")).unwrap_or_default();
    match comm.trim() {
        "claude" => return Some("claude"),
        "codex" => return Some("codex"),
        "hermes" => return Some("hermes"),
        _ => {}
    }
    let ligne = std::fs::read(proc.join(pid.to_string()).join("cmdline")).ok()?;
    let args: Vec<String> = ligne.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).to_string()).collect();
    let base = |a: &str| Path::new(a).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    match args.first().map(|a| base(a)).as_deref() {
        Some("claude") => Some("claude"),
        Some("codex") => Some("codex"),
        _ if args.iter().take(3).any(|a| base(a) == "hermes" || a.contains("/hermes/") || a.ends_with("/hermes")) => {
            Some("hermes")
        }
        _ => None,
    }
}

/// La session vue depuis le processus `depart` (ses ancêtres, 40 au plus).
pub fn session_depuis(proc: &Path, depart: u32) -> Option<String> {
    let (mut pid, _) = parent_et_naissance(proc, depart)?;
    for _ in 0..40 {
        if pid <= 1 {
            return None;
        }
        let (parent, naissance) = parent_et_naissance(proc, pid)?;
        if let Some(c) = client(proc, pid) {
            return Some(format!("{c}:{pid}:{naissance}"));
        }
        pid = parent;
    }
    None
}

/// TOUS les clients d'agent au-dessus du processus `depart` (« client:pid:naissance », du plus proche au plus
/// lointain), pas seulement le plus proche comme [`session_depuis`] : Claude Code ou Codex qui fait parler Charli
/// (`charli -q …`) a Hermès entre lui et la commande, et Hermès ne passe pas l'environnement de son lanceur à ses
/// serveurs MCP. `None` : la chaîne n'a pas pu être remontée jusqu'à l'init du système — un ancêtre illisible ou
/// disparu en route, plus de 4 096 niveaux, ou un espace de pid isolé (le bac à sable de Claude Code :
/// `bwrap --unshare-pid`, dont le pid 1 n'est pas l'init) qui cache ce qu'il y a au-dessus.
pub fn clients_depuis(proc: &Path, depart: u32) -> Option<Vec<String>> {
    let (mut pid, _) = parent_et_naissance(proc, depart)?;
    let mut vus = vec![];
    for _ in 0..4096 {
        if pid <= 1 {
            let init = std::fs::read_to_string(proc.join("1").join("comm")).ok()?;
            return matches!(init.trim(), "systemd" | "init").then_some(vus);
        }
        let (parent, naissance) = parent_et_naissance(proc, pid)?;
        if let Some(c) = client(proc, pid) {
            vus.push(format!("{c}:{pid}:{naissance}"));
        }
        pid = parent;
    }
    None
}

/// Une session « client:pid:naissance » dont le processus vit encore (même naissance). Une forme libre
/// (`PILOTE_SESSION`) est tenue pour vivante.
pub fn session_vivante(proc: &Path, session: &str) -> bool {
    let mut m = session.split(':');
    match (m.next(), m.next().and_then(|p| p.parse::<u32>().ok()), m.next().and_then(|n| n.parse::<u64>().ok())) {
        (Some(_), Some(pid), Some(naissance)) => parent_et_naissance(proc, pid).is_some_and(|(_, n)| n == naissance),
        _ => true,
    }
}

pub fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(1000)
}

pub fn etat_reel() -> PathBuf {
    PathBuf::from(format!("/run/user/{}/pilote-ecran", uid()))
}

/// `PILOTE_ETAT` (non vide), sinon `/run/user/<uid>/pilote-ecran`.
pub fn dossier_etat() -> PathBuf {
    std::env::var("PILOTE_ETAT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(etat_reel)
}

pub fn meme(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Le dossier d'état est-il celui du poste réel ?
pub fn etat_est_reel() -> bool {
    meme(&dossier_etat(), &etat_reel())
}

/// Les ports des services du POSTE (regard 8793, veille 8792) : jamais appelés depuis un essai.
pub const PORTS_DU_POSTE: [u16; 2] = [8792, 8793];

/// `PILOTE_REGARD_PORT`, sinon 8793 ; un port illisible est une erreur d'usage (l'ancien `int(…)` plantait).
/// En ESSAI (`PILOTE_ETAT` détourné), les ports du poste sont refusés : une commande d'essai ne parle jamais au
/// service de l'utilisateur, même par oubli de `PILOTE_REGARD_PORT` (symétrique de la règle S2 du service).
pub fn port_service() -> Result<u16, String> {
    port_pour(
        std::env::var("PILOTE_REGARD_PORT").ok().as_deref(),
        !etat_est_reel(),
    )
}

pub fn port_pour(variable: Option<&str>, essai: bool) -> Result<u16, String> {
    let port = match variable.map(str::trim).filter(|s| !s.is_empty()) {
        None => PORT_DEFAUT,
        Some(v) => v
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| format!("PILOTE_REGARD_PORT={v} : port invalide"))?,
    };
    if essai && PORTS_DU_POSTE.contains(&port) {
        return Err(format!(
            "essai (PILOTE_ETAT détourné) : le port {port} est celui d'un service du poste, jamais appelé depuis un essai ; \
             pose PILOTE_REGARD_PORT vers le service d'essai"
        ));
    }
    Ok(port)
}

/// Un faux processus dans un faux `/proc` (essais) : `comm`, `cmdline` et `stat` (parent, naissance).
#[cfg(test)]
pub(crate) fn faux_processus(proc: &Path, pid: u32, comm: &str, args: &[&str], ppid: u32, debut: u64) {
    let d = proc.join(pid.to_string());
    std::fs::create_dir_all(&d).expect("pid");
    std::fs::write(d.join("comm"), format!("{comm}\n")).expect("comm");
    let mut l = vec![];
    for a in args {
        l.extend_from_slice(a.as_bytes());
        l.push(0);
    }
    std::fs::write(d.join("cmdline"), l).expect("cmdline");
    std::fs::write(d.join("stat"), format!("{pid} ({comm}) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {debut} 1 1")).expect("stat");
}

#[cfg(test)]
mod tests {

    /// Relecture du 12/11 : la session d'un agent est le processus de son client (claude, codex, hermes) le plus
    /// proche ; un script hors de tout client n'en a pas.
    #[test]
    fn la_session_est_le_processus_du_client() {
        let t = tempfile::tempdir().expect("tmp");
        let proc = t.path();
        let p = |pid: u32, comm: &str, args: &[&str], ppid: u32, debut: u64| faux_processus(proc, pid, comm, args, ppid, debut);
        p(50, "claude", &["/maison/x/.vscode/extensions/claude-code/claude", "--x"], 1, 777);
        p(60, "bash", &["/bin/bash", "-c", "ecran cliquer e1"], 50, 800);
        p(70, "ecran", &["ecran", "cliquer", "e1"], 60, 801);
        p(90, "python3", &["/usr/bin/python3", "/maison/x/.hermes/hermes-agent/venv/bin/hermes", "chat"], 1, 900);
        p(91, "ecran", &["ecran", "regard"], 90, 901);
        p(95, "bash", &["/bin/bash", "plateau.sh"], 1, 950);
        p(96, "ecran", &["ecran", "veille"], 95, 951);
        assert_eq!(session_depuis(proc, 70).as_deref(), Some("claude:50:777"));
        assert_eq!(session_depuis(proc, 91).as_deref(), Some("hermes:90:900"));
        assert_eq!(session_depuis(proc, 96), None, "un script hors de tout client : pas de session");
        assert!(session_vivante(proc, "claude:50:777"));
        assert!(!session_vivante(proc, "claude:50:778"), "pid réattribué");
        assert!(!session_vivante(proc, "claude:51:777"), "client mort");
        assert!(session_vivante(proc, "ma-session"), "forme libre (PILOTE_SESSION)");
    }

    /// Relecture du lot L7 (04/12) : TOUS les clients de la chaîne, jusqu'à l'init — Claude Code qui fait parler
    /// Charli (`charli -q …` → `hermes chat` → le serveur MCP) n'est vu qu'au-dessus d'Hermès ; une chaîne qu'on ne
    /// remonte pas jusqu'à l'init (ancêtre disparu, espace de pid isolé) est inconnue.
    #[test]
    fn tous_les_clients_jusqu_a_l_init() {
        let t = tempfile::tempdir().expect("tmp");
        let proc = t.path();
        let p = |pid: u32, comm: &str, args: &[&str], ppid: u32, debut: u64| faux_processus(proc, pid, comm, args, ppid, debut);
        p(1, "systemd", &["/sbin/init", "splash"], 0, 1);
        p(10, "systemd", &["/usr/lib/systemd/systemd", "--user"], 1, 5);
        p(50, "claude", &["/maison/x/.vscode/extensions/claude-code/claude", "--x"], 10, 777);
        p(60, "bash", &["/bin/bash", "-c", "charli texte -q 'le virement est arrivé ?'"], 50, 800);
        p(61, "python3", &["/maison/x/hermes-023/.venv/bin/python3", "/maison/x/hermes-023/.venv/bin/hermes", "chat"], 60, 801);
        p(62, "ecran-api.sh", &["/bin/bash", "/maison/x/.hermes/mcp-wrappers/ecran-api.sh"], 61, 802);
        p(63, "ecran", &["ecran", "api", "mcp"], 62, 803);
        assert_eq!(session_depuis(proc, 63).as_deref(), Some("hermes:61:801"), "la session : le plus proche seulement");
        assert_eq!(
            clients_depuis(proc, 63),
            Some(vec!["hermes:61:801".to_string(), "claude:50:777".to_string()]),
            "la chaîne : Claude au-dessus d'Hermès"
        );
        p(70, "codex", &["codex", "exec"], 10, 900);
        p(71, "python3", &["/usr/bin/python3", "/maison/x/hermes-023/.venv/bin/hermes", "chat"], 70, 901);
        p(72, "ecran", &["ecran", "api", "mcp"], 71, 902);
        assert_eq!(clients_depuis(proc, 72), Some(vec!["hermes:71:901".to_string(), "codex:70:900".to_string()]));
        p(80, "python3", &["/usr/bin/python3", "/maison/x/hermes-023/.venv/bin/hermes", "gateway"], 10, 950);
        p(81, "ecran", &["ecran", "api", "mcp"], 80, 951);
        assert_eq!(clients_depuis(proc, 81), Some(vec!["hermes:80:950".to_string()]), "Hermès seul (le service)");
        // Relecture finale du 04/12 (C19) : la ligne RÉELLE du service d'Hermès sur le poste — un Python lancé par
        // `-I -c "…"`, renommé « hermes » par Hermès lui-même (prctl) ; aucun argument ne finit par `hermes`.
        let amorce = "import os, sys, runpy; os.environ.pop('PYTHONHOME', None); sys.path.insert(0, '/maison/x/hermes-023'); \
                      os.environ['HERMES_HOME'] = os.environ.get('HERMES_HOME') or '/maison/x/.hermes/profiles/maison'; \
                      import hermes_bootstrap; runpy.run_module('hermes_cli.main', run_name='__main__', alter_sys=True)";
        p(85, "hermes", &["/maison/x/hermes-023/.venv/bin/python", "-I", "-c", amorce, "--profile", "maison", "gateway", "run"], 10, 955);
        p(86, "ecran", &["ecran", "api", "relancer", "panier", "--ecrire"], 85, 956);
        assert_eq!(clients_depuis(proc, 86), Some(vec!["hermes:85:955".to_string()]), "le vrai service d'Hermès");
        assert_eq!(session_depuis(proc, 86).as_deref(), Some("hermes:85:955"), "et sa session");
        // Ce qui n'est PAS Hermès : un script qui cite son dossier, un service qui tourne sous un venv voisin.
        p(87, "bash", &["/bin/bash", "-c", "tail ~/.hermes/logs/x ; ecran api executer b0123abcd"], 10, 957);
        p(88, "ecran", &["ecran", "api", "executer", "b0123abcd"], 87, 958);
        assert_eq!(clients_depuis(proc, 88), Some(vec![]), "un script qui cite ~/.hermes n'est pas un client");
        p(89, "python", &["/maison/x/hermes-venv/bin/python", "/maison/x/outils/media/serveur.py"], 10, 959);
        p(92, "ecran", &["ecran", "regard"], 89, 960);
        assert_eq!(clients_depuis(proc, 92), Some(vec![]), "un venv au nom voisin n'est pas un client");
        p(90, "bash", &["/bin/bash", "plateau.sh"], 1, 960);
        p(91, "ecran", &["ecran", "veille"], 90, 961);
        assert_eq!(clients_depuis(proc, 91), Some(vec![]), "aucun client");
        p(95, "ecran", &["ecran", "api", "mcp"], 94, 970);
        assert_eq!(clients_depuis(proc, 95), None, "un ancêtre disparu : la chaîne est inconnue");
        assert_eq!(clients_depuis(proc, 4242), None, "un départ inconnu");
        // Le bac à sable de Claude Code (`bwrap --unshare-pid --proc /proc`) : vu du dedans, le pid 1 est bwrap et
        // Claude n'apparaît pas — inconnu, jamais « aucun client ».
        p(1, "bwrap", &["bwrap", "--unshare-pid", "--proc", "/proc"], 0, 1);
        assert_eq!(clients_depuis(proc, 81), None, "espace de pid isolé");
        std::fs::remove_dir_all(proc.join("1")).expect("pid 1");
        assert_eq!(clients_depuis(proc, 81), None, "pid 1 illisible");
    }

    use super::*;
    use std::collections::HashMap;

    fn agent(env: &[(&str, &str)]) -> String {
        let m: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let noms = m.keys().cloned().collect();
        agent_depuis(|k| m.get(k).cloned(), noms)
    }

    #[test]
    fn identite_comme_l_ancien_outil() {
        assert_eq!(agent(&[("PILOTE_AGENT", " claude-f97b ")]), "claude-f97b");
        assert_eq!(
            agent(&[("PILOTE_AGENT", ""), ("CLAUDECODE", "1")]),
            "claude"
        );
        assert_eq!(agent(&[("CODEX_SANDBOX", "x")]), "codex");
        assert_eq!(agent(&[("HERMES_HOME", "x")]), "charli");
        assert_eq!(agent(&[("VIRTUAL_ENV", "/maison/f/.hermes/venv")]), "charli");
        assert_eq!(agent(&[]), "inconnu");
    }

    #[test]
    fn jamais_le_service_du_poste_depuis_un_essai() {
        assert_eq!(port_pour(None, false), Ok(8793));
        assert!(
            port_pour(None, true).is_err(),
            "défaut 8793 refusé en essai"
        );
        assert!(port_pour(Some("8792"), true).is_err());
        assert_eq!(port_pour(Some(" 8895 "), true), Ok(8895));
        assert!(port_pour(Some("abc"), false).is_err());
        assert!(port_pour(Some("0"), false).is_err());
    }
}
