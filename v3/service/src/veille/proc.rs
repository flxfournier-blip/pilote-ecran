//! La source `proc` de la veille (`veille.py:Processus`) : processus nés et morts, lus dans `/proc` toutes les 2 s.
//! Une naissance n'est annoncée qu'au 2e relevé où le processus vit encore (≥ 2 s) ; une mort, pour tout processus
//! vu au moins deux fois ; les fils du noyau et une centaine d'utilitaires de shell sont ignorés ; plus de six d'un
//! coup = une ligne résumée.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::Veille;

pub const PERIODE: u64 = 2;

/// Utilitaires de shell jamais annoncés (`veille.py:IGNORER_PROC`).
const IGNORER: &str = "sh bash dash zsh grep egrep fgrep sed awk gawk mawk cat ls sleep cut head tail tr sort uniq wc \
date stat du df find xargs env dirname basename readlink mkdir rm mv cp touch tee ps pgrep pkill id whoami hostname uname \
git timeout flock nice ionice nvidia-smi xprop xdotool xwininfo xdpyinfo systemctl journalctl gsettings pactl tesseract \
lsof ss ip tput stty less more file which column sha256sum md5sum gzip tar zstd xz curl wget ping getent dbus-send gio \
gdbus realpath printf echo true false test expr seq sync cmp diff maim import convert";

fn ignore(comm: &str) -> bool {
    IGNORER.split_whitespace().any(|x| x == comm)
}

/// Un relevé : pid → (nom, pid du parent).
pub type Releve = HashMap<u32, (String, u32)>;

/// Lit `/proc/*/stat` (le nom est entre parenthèses et peut contenir des espaces ; le parent est le 2e champ après).
pub fn lire_proc() -> Releve {
    let mut d = Releve::new();
    let Ok(dossier) = std::fs::read_dir("/proc") else {
        return d;
    };
    for entree in dossier.flatten() {
        let Some(pid) = entree.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entree.path().join("stat")) else {
            continue;
        };
        if let Some(p) = analyser_stat(&stat) {
            d.insert(pid, p);
        }
    }
    d
}

fn analyser_stat(stat: &str) -> Option<(String, u32)> {
    let (i, j) = (stat.find('(')?, stat.rfind(')')?);
    let comm = stat.get(i + 1..j)?.to_string();
    let ppid = stat.get(j + 2..)?.split_whitespace().nth(1)?.parse().ok()?;
    Some((comm, ppid))
}

/// Une naissance (pid, nom, nom du parent) ; une mort (pid, nom, durée de vie en s — `None` = présent au démarrage).
pub type Naissance = (u32, String, String);
pub type Mort = (u32, String, Option<u64>);

pub struct Processus {
    periode: u64,
    age: HashMap<u32, u64>,
    infos: Releve,
    /// Présents au démarrage : leur durée de vie est inconnue.
    initiaux: HashSet<u32>,
}

impl Processus {
    pub fn nouveau(initial: Releve, periode: u64) -> Self {
        Processus {
            periode,
            // Déjà là au démarrage : stables, jamais « nés ».
            age: initial.keys().map(|p| (*p, 2)).collect(),
            initiaux: initial.keys().copied().collect(),
            infos: initial,
        }
    }

    /// Compare un relevé au précédent.
    pub fn pas(&mut self, now: &Releve) -> (Vec<Naissance>, Vec<Mort>) {
        let (mut naissances, mut morts) = (vec![], vec![]);
        let mut pids: Vec<&u32> = now.keys().collect();
        pids.sort();
        for pid in pids {
            let (comm, ppid) = &now[pid];
            self.infos.insert(*pid, (comm.clone(), *ppid));
            let a = self.age.entry(*pid).or_insert(0);
            *a += 1;
            if *a == 2 && *ppid != 2 && *pid != 2 && !ignore(comm) {
                let parent = now
                    .get(ppid)
                    .or_else(|| self.infos.get(ppid))
                    .map(|p| p.0.clone())
                    .unwrap_or_else(|| "?".into());
                naissances.push((*pid, comm.clone(), parent));
            }
        }
        let mut partis: Vec<u32> = self.age.keys().filter(|p| !now.contains_key(p)).copied().collect();
        partis.sort();
        for pid in partis {
            let a = self.age.remove(&pid).unwrap_or(0);
            let (comm, ppid) = self.infos.remove(&pid).unwrap_or_else(|| ("?".into(), 0));
            let initial = self.initiaux.remove(&pid);
            if a >= 2 && ppid != 2 && pid != 2 && !ignore(&comm) {
                morts.push((pid, comm, if initial { None } else { Some(a * self.periode) }));
            }
        }
        (naissances, morts)
    }
}

/// Les événements d'un pas : (type, message, champs).
pub fn annoncer(naissances: &[Naissance], morts: &[Mort]) -> Vec<(&'static str, String, Value)> {
    let mut sortie = vec![];
    // Plus de six d'un coup : une ligne, les noms les plus fréquents d'abord (8 au plus).
    let resume = |noms: Vec<&String>| -> String {
        let mut c: Vec<(&String, usize)> = vec![];
        for n in noms {
            match c.iter_mut().find(|(k, _)| *k == n) {
                Some(x) => x.1 += 1,
                None => c.push((n, 1)),
            }
        }
        c.sort_by_key(|a| std::cmp::Reverse(a.1));
        c.iter()
            .take(8)
            .map(|(k, n)| if *n > 1 { format!("{k} ×{n}") } else { k.to_string() })
            .collect::<Vec<_>>()
            .join(", ")
    };
    if naissances.len() > 6 {
        let n = naissances.len();
        sortie.push((
            "plus",
            format!("processus : + {n} ({})", resume(naissances.iter().map(|x| &x.1).collect())),
            json!({"n": n}),
        ));
    } else {
        for (pid, comm, parent) in naissances {
            sortie.push((
                "plus",
                format!("processus : + {comm} (pid {pid}, lancé par {parent})"),
                json!({"pid": pid, "comm": comm, "parent": parent}),
            ));
        }
    }
    if morts.len() > 6 {
        let n = morts.len();
        sortie.push((
            "moins",
            format!("processus : − {n} ({})", resume(morts.iter().map(|x| &x.1).collect())),
            json!({"n": n}),
        ));
    } else {
        for (pid, comm, duree) in morts {
            let vie = match duree {
                None => "présent au démarrage".to_string(),
                Some(s) => format!("vécu ≈ {s} s"),
            };
            sortie.push((
                "moins",
                format!("processus : − {comm} (pid {pid}, {vie})"),
                json!({"pid": pid, "comm": comm, "duree": duree}),
            ));
        }
    }
    sortie
}

/// La tâche de la source : un relevé toutes les 2 s, dans un fil bloquant (des centaines de petits fichiers).
pub async fn boucle(v: Arc<Veille>) {
    let Ok(initial) = tokio::task::spawn_blocking(lire_proc).await else {
        return;
    };
    let mut p = Processus::nouveau(initial, PERIODE);
    let mut tic = tokio::time::interval(Duration::from_secs(PERIODE));
    tic.tick().await;
    loop {
        tic.tick().await;
        let Ok(now) = tokio::task::spawn_blocking(lire_proc).await else {
            continue;
        };
        let (n, m) = p.pas(&now);
        for (ev, msg, champs) in annoncer(&n, &m) {
            v.emettre("proc", ev, &msg, champs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn releve(l: &[(u32, &str, u32)]) -> Releve {
        l.iter().map(|(p, c, pp)| (*p, (c.to_string(), *pp))).collect()
    }

    /// Port de `test_veille.py:ProcessusTest.test_naissance_au_second_releve_mort_avec_duree`.
    #[test]
    fn naissance_au_second_releve_mort_avec_duree() {
        let mut p = Processus::nouveau(releve(&[(1, "systemd", 0), (500, "steam", 1)]), 2);
        let now = releve(&[
            (1, "systemd", 0),
            (500, "steam", 1),
            (600, "jeu-exemple", 500),
            (601, "grep", 500),       // utilitaire : jamais annoncé
            (602, "kworker/0:1", 2),  // fil du noyau : jamais annoncé
        ]);
        assert_eq!(p.pas(&now), (vec![], vec![]), "1er relevé : candidat seulement");
        let (n, m) = p.pas(&now);
        assert_eq!(n, vec![(600, "jeu-exemple".to_string(), "steam".to_string())]);
        assert!(m.is_empty());
        let apres = releve(&[(1, "systemd", 0), (500, "steam", 1), (602, "kworker/0:1", 2)]);
        assert_eq!(p.pas(&apres), (vec![], vec![(600, "jeu-exemple".to_string(), Some(4))]));
    }

    /// Port de `test_veille.py:ProcessusTest.test_mort_d_un_processus_present_au_demarrage`.
    #[test]
    fn mort_d_un_processus_present_au_demarrage() {
        let mut p = Processus::nouveau(releve(&[(1, "systemd", 0), (500, "steam", 1)]), 2);
        let (n, m) = p.pas(&releve(&[(1, "systemd", 0)]));
        assert_eq!((n.clone(), m.clone()), (vec![], vec![(500, "steam".to_string(), None)]));
        let a = annoncer(&n, &m);
        assert_eq!(a[0].1, "processus : − steam (pid 500, présent au démarrage)");
        assert_eq!(a[0].0, "moins");
    }

    /// Port de `test_veille.py:ProcessusTest.test_annonce_resume_au_dela_de_six`.
    #[test]
    fn annonce_resume_au_dela_de_six() {
        let n: Vec<Naissance> = (0..9).map(|i| (i, "node".to_string(), "code".to_string())).collect();
        let a = annoncer(&n, &[]);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].1, "processus : + 9 (node ×9)");
        assert_eq!(a[0].2["n"], 9);
        let un = annoncer(&[(42, "firefox".into(), "gnome-shell".into())], &[(43, "vlc".into(), Some(6))]);
        assert_eq!(un[0].1, "processus : + firefox (pid 42, lancé par gnome-shell)");
        assert_eq!(un[1].1, "processus : − vlc (pid 43, vécu ≈ 6 s)");
    }

    #[test]
    fn stat_avec_un_nom_a_espaces_et_a_parentheses() {
        assert_eq!(analyser_stat("4242 (Web Content) S 4000 4242 1"), Some(("Web Content".to_string(), 4000)));
        assert_eq!(analyser_stat("7 (a (b) c) R 1 7 7"), Some(("a (b) c".to_string(), 1)));
        assert_eq!(analyser_stat("illisible"), None);
        let ici = lire_proc();
        assert!(ici.contains_key(&std::process::id()), "le relevé voit au moins ce processus");
    }
}
