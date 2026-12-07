//! La mémoire résidente du service (défaut 4 de l'essai réel du 11/11/2026 : 293 Mo au repos, contre 40 Mo pour
//! l'ancien regard).
//!
//! MESURÉ au banc le 12/11 (`tests/banc/mesure-memoire.sh`, build release) : 20 Mo au démarrage ; ni les lectures, ni
//! les clics AT-SPI, ni les pages DevTools ne la font monter (22 à 26 Mo) ; **trois lectures de texte sur une capture
//! (P3 : capture, agrandissement ×2, quatre passes de tesseract) la portent à 175 Mo, et elle n'en redescend pas**.
//! Rien n'est gardé pour autant (les relevés sont de petites structures) : c'est de la mémoire LIBÉRÉE que glibc ne
//! rend pas au système — après la première grosse image libérée, son seuil dynamique fait servir les suivantes par
//! le tas au lieu de `mmap`, et le haut du tas n'est plus rogné. Avec les réglages de l'ancienne unité `regard`
//! (`MALLOC_ARENA_MAX=2`, `MALLOC_TRIM_THRESHOLD_=262144`), la même charge laisse 19 Mo.
//!
//! Le remède ne retire rien : le service pose ces réglages LUI-MÊME au démarrage ([`regler_malloc`], avant tout fil),
//! pour ne plus dépendre de la façon dont il est lancé (l'essai réel passait par `systemd-run`, sans variables), et
//! rend les pages libres au système quand il est au repos ([`entretenir`]). `/sante` donne la mesure ([`mesurer`]).

use std::time::Duration;

use serde::Serialize;

/// Seuil au-delà duquel une allocation passe par `mmap` (rendue au système dès qu'elle est libérée), et taille de tas
/// libre au-delà de laquelle le haut du tas est rogné : 256 Kio, comme l'ancienne unité.
const SEUIL: libc::c_int = 256 * 1024;
/// Deux arènes suffisent (les instantanés DOM et les captures fragmentent une arène par fil).
const ARENES: libc::c_int = 2;
/// Période de l'entretien.
const PERIODE: Duration = Duration::from_secs(20);

/// Règle l'allocateur de glibc. À appeler en tête de `main`, avant tout fil d'exécution. Poser explicitement un de
/// ces seuils coupe aussi leur ajustement dynamique (la cause de la mémoire jamais rendue).
pub fn regler_malloc() -> bool {
    // SAFETY : `mallopt` ne fait que régler des paramètres de l'allocateur ; appelé avant tout autre fil.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, ARENES) == 1
            && libc::mallopt(libc::M_TRIM_THRESHOLD, SEUIL) == 1
            && libc::mallopt(libc::M_MMAP_THRESHOLD, SEUIL) == 1
    }
}

/// Rend au système les pages libres du tas (`malloc_trim`). Vrai si de la mémoire a été rendue.
pub fn rendre() -> bool {
    // SAFETY : `malloc_trim` est sûre à tout instant (elle prend les verrous de l'allocateur).
    unsafe { libc::malloc_trim(0) == 1 }
}

/// La mémoire du processus, en Mo (lue dans `/proc/self/status`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Memoire {
    /// Mémoire résidente totale (VmRSS).
    pub residente_mo: f64,
    /// Dont anonyme (tas, piles) : ce que le service alloue lui-même.
    pub anonyme_mo: f64,
    /// Dont fichiers (le binaire et les bibliothèques, partagés).
    pub fichiers_mo: f64,
    /// Pic de mémoire résidente depuis le démarrage (VmHWM).
    pub pic_mo: f64,
    pub fils: u32,
}

/// Analyse le texte de `/proc/<pid>/status`.
pub fn analyser(status: &str) -> Memoire {
    let ko = |cle: &str| -> f64 {
        status
            .lines()
            .find_map(|l| l.strip_prefix(cle).and_then(|r| r.strip_prefix(':')))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    let mo = |cle: &str| (ko(cle) / 1024.0 * 10.0).round() / 10.0;
    Memoire {
        residente_mo: mo("VmRSS"),
        anonyme_mo: mo("RssAnon"),
        fichiers_mo: mo("RssFile"),
        pic_mo: mo("VmHWM"),
        fils: ko("Threads") as u32,
    }
}

/// La mémoire du service à l'instant.
pub fn mesurer() -> Memoire {
    analyser(&std::fs::read_to_string("/proc/self/status").unwrap_or_default())
}

/// L'entretien : toutes les 20 s, hors action en cours, rend au système ce que l'allocateur garde libre (les trous
/// laissés dans le tas par une capture ou un instantané DOM, que le seul rognage du haut du tas ne rend pas).
pub async fn entretenir() {
    let mut tic = tokio::time::interval(PERIODE);
    tic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tic.tick().await;
        if crate::agir::action_en_cours() {
            continue;
        }
        let _ = tokio::task::spawn_blocking(rendre).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lecture_de_proc_status() {
        let s = "Name:\tecran-service\nVmHWM:\t  179200 kB\nVmRSS:\t  20480 kB\nRssAnon:\t   10240 kB\n\
                 RssFile:\t    9984 kB\nThreads:\t34\n";
        let m = analyser(s);
        assert_eq!(
            m,
            Memoire { residente_mo: 20.0, anonyme_mo: 10.0, fichiers_mo: 9.8, pic_mo: 175.0, fils: 34 }
        );
        assert_eq!(analyser(""), Memoire::default());
    }

    #[test]
    fn la_mesure_du_processus_est_plausible() {
        let m = mesurer();
        assert!(m.residente_mo > 1.0 && m.residente_mo < 4096.0, "{m:?}");
        assert!(m.fils >= 1);
    }

    /// Les réglages sont acceptés par glibc et l'entretien ne casse rien (la preuve du remède est la mesure au banc :
    /// `tests/banc/mesure-memoire.sh`, avant et après).
    #[test]
    fn reglages_acceptes_par_glibc() {
        assert!(regler_malloc(), "mallopt refuse un réglage");
        let v = vec![1u8; 4 << 20];
        drop(std::hint::black_box(v));
        let _ = rendre();
        assert!(mesurer().residente_mo > 0.0);
    }
}
