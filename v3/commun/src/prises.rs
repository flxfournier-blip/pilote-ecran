//! Qui écoute sur un port TCP local ? (relecture du 12/11 : la provenance d'un navigateur ne se juge plus sur le
//! port écrit dans une ligne de commande ou dans le registre, mais sur le PROCESSUS qui tient la prise d'écoute.)
//!
//! `/proc/net/tcp` et `/proc/net/tcp6` donnent les prises à l'écoute (état `0A`) et leur inode ; `/proc/PID/fd/*`
//! pointent sur `socket:[INODE]` pour les prises qu'un processus tient. Un Chrome lancé avec le port de débogage d'un
//! autre navigateur déjà ouvert ne peut pas ouvrir ce port (il reste vivant, sans serveur DevTools) : il ne tient
//! aucune prise d'écoute sur ce port, et ne peut donc pas en hériter la provenance.

use std::path::Path;

/// Les inodes des prises TCP à l'écoute sur `port` (toute adresse locale), lus dans `<proc>/net/tcp` et `tcp6`.
pub fn inodes_a_l_ecoute(proc: &Path, port: u16) -> Vec<u64> {
    let mut v = vec![];
    for f in ["tcp", "tcp6"] {
        let Ok(s) = std::fs::read_to_string(proc.join("net").join(f)) else {
            continue;
        };
        v.extend(s.lines().skip(1).filter_map(|l| inode_a_l_ecoute(l, port)));
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// Une ligne de `/proc/net/tcp` : `sl local rem st tx:rx tr:tm retr uid timeout inode …`.
fn inode_a_l_ecoute(ligne: &str, port: u16) -> Option<u64> {
    let c: Vec<&str> = ligne.split_whitespace().collect();
    let locale = c.get(1)?;
    let p = u16::from_str_radix(locale.rsplit(':').next()?, 16).ok()?;
    if p != port || *c.get(3)? != "0A" {
        return None;
    }
    c.get(9)?.parse().ok().filter(|i| *i != 0)
}

/// Le processus `pid` tient-il l'une de ces prises ? (Descripteurs illisibles : non.)
pub fn tient_une_prise(proc: &Path, pid: u32, inodes: &[u64]) -> bool {
    if inodes.is_empty() {
        return false;
    }
    let Ok(fds) = std::fs::read_dir(proc.join(pid.to_string()).join("fd")) else {
        return false;
    };
    fds.flatten().take(65536).any(|e| {
        std::fs::read_link(e.path())
            .ok()
            .and_then(|l| {
                l.to_string_lossy()
                    .strip_prefix("socket:[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .is_some_and(|i| inodes.contains(&i))
    })
}

/// Le processus `pid` écoute-t-il sur `port` ?
pub fn ecoute_sur(proc: &Path, pid: u32, port: u16) -> bool {
    tient_une_prise(proc, pid, &inodes_a_l_ecoute(proc, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_prise_d_ecoute_et_son_processus() {
        let t = std::env::temp_dir().join(format!("ecran-prises-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("net")).expect("net");
        // 127.0.0.1:9440 (0x24E0) à l'écoute, inode 777 ; une connexion établie sur le même port, inode 778.
        std::fs::write(
            t.join("net/tcp"),
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:24E0 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 777 1 0\n\
             1: 0100007F:24E0 0100007F:D000 01 00000000:00000000 00:00000000 00000000  1000        0 778 1 0\n",
        )
        .expect("tcp");
        assert_eq!(inodes_a_l_ecoute(&t, 9440), vec![777]);
        assert!(inodes_a_l_ecoute(&t, 9441).is_empty());
        for (pid, cible) in [(10u32, "socket:[777]"), (11, "socket:[778]"), (12, "/dev/null")] {
            let d = t.join(pid.to_string()).join("fd");
            std::fs::create_dir_all(&d).expect("fd");
            std::os::unix::fs::symlink(cible, d.join("3")).expect("lien");
        }
        assert!(ecoute_sur(&t, 10, 9440), "le navigateur qui a ouvert le port");
        assert!(!ecoute_sur(&t, 11, 9440), "une connexion n'est pas l'écoute");
        assert!(!ecoute_sur(&t, 12, 9440));
        assert!(!ecoute_sur(&t, 13, 9440), "processus inconnu");
        let _ = std::fs::remove_dir_all(&t);
    }
}
