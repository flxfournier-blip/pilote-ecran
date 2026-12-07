//! La source `gpu` de la veille (`veille.py:Gpu`) : charge de la carte par bandes, mémoire par pas de 1 Go,
//! processus apparus et disparus. L'ancienne veille lisait NVML par Python ; ici deux appels courts à `nvidia-smi`
//! toutes les 5 s (20 à 30 ms chacun, mesurés le 12/11), bornés à 4 s. La source est FACULTATIVE : sans la commande,
//! une ligne `gpu/erreur` et elle s'arrête ; en essai elle ne tourne que sur une doublure donnée explicitement.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::{couper, Veille};

pub const PERIODE: u64 = 5;
const DELAI: Duration = Duration::from_secs(4);

pub fn bande_gpu(util: u32) -> &'static str {
    match util {
        90.. => "saturé",
        60.. => "fort",
        10.. => "actif",
        _ => "repos",
    }
}

/// Un relevé : charge (%), mémoire (Mo), processus (pid → (nom, Mo)).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesure {
    pub util: u32,
    pub mem: u64,
    pub procs: BTreeMap<u32, (String, u64)>,
}

/// `nvidia-smi --query-gpu=utilization.gpu,memory.used --format=csv,noheader,nounits` : « 37, 28838 ».
pub fn analyser_charge(sortie: &str) -> Option<(u32, u64)> {
    let ligne = sortie.lines().find(|l| !l.trim().is_empty())?;
    let mut champs = ligne.split(',').map(str::trim);
    let util = champs.next()?.parse().ok()?;
    let mem = champs.next()?.parse().ok()?;
    Some((util, mem))
}

/// `nvidia-smi pmon -c 1 -s m` : une ligne par processus, `gpu pid type fb ccpm commande` ; `-` = rien.
pub fn analyser_processus(sortie: &str) -> BTreeMap<u32, (String, u64)> {
    let mut procs = BTreeMap::new();
    for l in sortie.lines() {
        if l.trim_start().starts_with('#') {
            continue;
        }
        let c: Vec<&str> = l.split_whitespace().collect();
        if c.len() < 4 {
            continue;
        }
        let Ok(pid) = c[1].parse::<u32>() else {
            continue;
        };
        let mem = c[3].parse::<u64>().unwrap_or(0);
        // Le nom du noyau (`/proc/PID/comm`), comme l'ancienne veille ; à défaut, celui que donne nvidia-smi.
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| c.get(5).map(|s| s.to_string()).unwrap_or_else(|| "?".into()));
        procs.insert(pid, (comm, mem));
    }
    procs
}

/// Ce qui change d'un relevé à l'autre, en événements.
#[derive(Default)]
pub struct Suivi {
    bande: Option<&'static str>,
    candidat: (Option<&'static str>, u32),
    mem: u64,
    procs: BTreeMap<u32, (String, u64)>,
}

/// Un événement : (type, message, champs).
pub type Publication = (&'static str, String, Value);

impl Suivi {
    /// Premier relevé : `initial` et les processus déjà là (rendus à part : ils vont à l'état, pas au journal).
    /// Ensuite : `charge` (bande confirmée par deux relevés), `memoire` (pas de 1 Go), `plus`, `moins`.
    pub fn observer(&mut self, m: Mesure) -> (Vec<Publication>, Vec<(u32, String)>) {
        let b = bande_gpu(m.util);
        let mut sortie = vec![];
        if self.bande.is_none() {
            self.bande = Some(b);
            self.mem = m.mem;
            let mut gros: Vec<&(String, u64)> = m.procs.values().collect();
            gros.sort_by_key(|a| std::cmp::Reverse(a.1));
            let detail: Vec<String> = gros.iter().take(4).map(|(c, mo)| format!("{c} {mo} Mo")).collect();
            sortie.push((
                "initial",
                format!("GPU : {b} ({} %), {} Mo, {} processus ({})", m.util, m.mem, m.procs.len(), detail.join(", ")),
                json!({"util": m.util, "mem": m.mem, "bande": b}),
            ));
            let deja_la = m.procs.iter().map(|(p, (c, _))| (*p, c.clone())).collect();
            self.procs = m.procs;
            return (sortie, deja_la);
        }
        if Some(b) != self.bande {
            self.candidat = if self.candidat.0 == Some(b) { (Some(b), self.candidat.1 + 1) } else { (Some(b), 1) };
            // Deux relevés d'affilée (10 s) avant de changer de bande.
            if self.candidat.1 >= 2 {
                self.bande = Some(b);
                self.candidat = (None, 0);
                sortie.push((
                    "charge",
                    format!("GPU : {b} ({} %, {} Mo)", m.util, m.mem),
                    json!({"util": m.util, "mem": m.mem, "bande": b}),
                ));
            }
        } else {
            self.candidat = (None, 0);
        }
        if m.mem.abs_diff(self.mem) >= 1024 {
            let signe = if m.mem > self.mem { '+' } else { '−' };
            sortie.push((
                "memoire",
                format!("GPU : mémoire {} Mo ({signe}{} Mo)", m.mem, m.mem.abs_diff(self.mem)),
                json!({"mem": m.mem}),
            ));
            self.mem = m.mem;
        }
        for (pid, (c, mo)) in &m.procs {
            if !self.procs.contains_key(pid) {
                sortie.push((
                    "plus",
                    format!("GPU : + {c} (pid {pid}, {mo} Mo)"),
                    json!({"pid": pid, "comm": c, "mem": mo}),
                ));
            }
        }
        for (pid, (c, _)) in &self.procs {
            if !m.procs.contains_key(pid) {
                sortie.push(("moins", format!("GPU : − {c} (pid {pid})"), json!({"pid": pid, "comm": c})));
            }
        }
        self.procs = m.procs;
        (sortie, vec![])
    }
}

/// Lance la commande, bornée ; rend sa sortie standard.
async fn lancer(cmd: &str, args: &[&str]) -> Result<String, String> {
    let enfant = tokio::process::Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{cmd} : {e}"))?;
    match tokio::time::timeout(DELAI, enfant.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
        Ok(Ok(o)) => Err(format!("{cmd} : code {}", o.status.code().unwrap_or(-1))),
        Ok(Err(e)) => Err(format!("{cmd} : {e}")),
        Err(_) => Err(format!("{cmd} : pas de réponse en {} s", DELAI.as_secs())),
    }
}

async fn mesurer(cmd: &str) -> Result<Mesure, String> {
    let charge = lancer(
        cmd,
        &["--query-gpu=utilization.gpu,memory.used", "--format=csv,noheader,nounits", "-i", "0"],
    )
    .await?;
    let (util, mem) = analyser_charge(&charge).ok_or_else(|| format!("{cmd} : réponse illisible"))?;
    // La liste des processus est un plus : son échec ne retire pas la charge.
    let procs = lancer(cmd, &["pmon", "-c", "1", "-s", "m", "-i", "0"])
        .await
        .map(|s| analyser_processus(&s))
        .unwrap_or_default();
    Ok(Mesure { util, mem, procs })
}

/// La tâche de la source. Une carte absente au premier relevé arrête la source (comme l'ancienne) ; ensuite, un
/// relevé manqué est simplement sauté.
pub async fn boucle(v: Arc<Veille>, cmd: String) {
    let mut suivi = Suivi::default();
    let mut tic = tokio::time::interval(Duration::from_secs(PERIODE));
    loop {
        tic.tick().await;
        let m = match mesurer(&cmd).await {
            Ok(m) => m,
            Err(e) if suivi.bande.is_none() => {
                v.emettre("gpu", "erreur", &couper(&format!("GPU : nvidia-smi indisponible ({e})"), 160), json!({}));
                return;
            }
            Err(_) => continue,
        };
        let (publications, deja_la) = suivi.observer(m);
        for (ev, msg, champs) in publications {
            v.emettre("gpu", ev, &msg, champs);
        }
        if !deja_la.is_empty() {
            let mut etat = v.bus.etat.lock().unwrap_or_else(|e| e.into_inner());
            for (pid, comm) in deja_la {
                let mut e = serde_json::Map::new();
                for (k, val) in [("src", json!("gpu")), ("ev", json!("plus")), ("pid", json!(pid)), ("comm", json!(comm)), ("msg", json!(""))] {
                    e.insert(k.into(), val);
                }
                etat.maj(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port de `test_veille.py:GpuTest.test_bandes`.
    #[test]
    fn bandes() {
        assert_eq!(
            [0, 9, 10, 59, 60, 89, 90, 100].map(bande_gpu),
            ["repos", "repos", "actif", "actif", "fort", "fort", "saturé", "saturé"]
        );
    }

    #[test]
    fn sorties_de_nvidia_smi() {
        assert_eq!(analyser_charge("10, 30668\n"), Some((10, 30668)));
        assert_eq!(analyser_charge("\n 93 ,  9000 \n"), Some((93, 9000)));
        assert_eq!(analyser_charge("[N/A], 12"), None);
        assert_eq!(analyser_charge(""), None);
        // Sortie réelle du 12/11 (pid fictifs : le nom vient alors de la colonne de nvidia-smi).
        let pmon = "# gpu         pid   type     fb   ccpm    command \n# Idx           #    C/G     MB     MB    name \n    \
                    0 4000000001     C    866      0    python3        \n    0 4000000002     G    199      0    firefox        \n    \
                    0          -     -      -      -    -              \n    0 4000000003     G      -      0    Xorg\n";
        let p = analyser_processus(pmon);
        assert_eq!(p.len(), 3);
        assert_eq!(p[&4000000001], ("python3".to_string(), 866));
        assert_eq!(p[&4000000002], ("firefox".to_string(), 199));
        assert_eq!(p[&4000000003], ("Xorg".to_string(), 0), "mémoire illisible : 0");
    }

    #[test]
    fn bande_confirmee_par_deux_releves_memoire_par_giga_processus() {
        let m = |util, mem, procs: &[(u32, &str, u64)]| Mesure {
            util,
            mem,
            procs: procs.iter().map(|(p, c, mo)| (*p, (c.to_string(), *mo))).collect(),
        };
        let mut s = Suivi::default();
        let (p, deja) = s.observer(m(5, 9000, &[(1, "Xorg", 300), (2, "vllm", 28000)]));
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].0, "initial");
        assert_eq!(p[0].1, "GPU : repos (5 %), 9000 Mo, 2 processus (vllm 28000 Mo, Xorg 300 Mo)");
        assert_eq!(deja, vec![(1, "Xorg".to_string()), (2, "vllm".to_string())]);
        // Un seul relevé « fort » : candidat, rien n'est dit.
        let (p, _) = s.observer(m(70, 9100, &[(1, "Xorg", 300), (2, "vllm", 28000)]));
        assert!(p.is_empty(), "{p:?}");
        // Confirmé au second ; la mémoire a bougé de plus de 1 Go ; un processus est né, un autre est mort.
        let (p, _) = s.observer(m(75, 10100, &[(2, "vllm", 28000), (3, "jeu-exemple", 6000)]));
        assert_eq!(
            p.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
            [
                "GPU : fort (75 %, 10100 Mo)",
                "GPU : mémoire 10100 Mo (+1100 Mo)",
                "GPU : + jeu-exemple (pid 3, 6000 Mo)",
                "GPU : − Xorg (pid 1)",
            ]
        );
        assert_eq!(p.iter().map(|x| x.0).collect::<Vec<_>>(), ["charge", "memoire", "plus", "moins"]);
        // Un pic isolé ne change pas la bande.
        let (p, _) = s.observer(m(95, 10100, &[(2, "vllm", 28000), (3, "jeu-exemple", 6000)]));
        assert!(p.is_empty());
        let (p, _) = s.observer(m(72, 8000, &[(2, "vllm", 28000), (3, "jeu-exemple", 6000)]));
        assert_eq!(p[0].1, "GPU : mémoire 8000 Mo (−2100 Mo)");
    }
}
