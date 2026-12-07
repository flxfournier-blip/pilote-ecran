//! DÉLÉGATION ZÉRO (12/11/2026) : plus aucune sous-commande d'`ecran` ne passe par l'ancien outil Python
//! (`ecran.py`, `cadre.py`, `vigie.py`, `veille.py`). Ces tests gardent la règle :
//!
//! 1. le code du PRODUIT (commande, service, protocole) ne contient plus le chemin de délégation : ni la variable
//!    `ECRAN_ANCIEN`, ni un remplacement du processus, ni le lancement d'un interpréteur Python ;
//! 2. la commande, même avec `ECRAN_ANCIEN` posé sur un faux outil qui laisse une trace, ne l'exécute JAMAIS, pour
//!    aucune sous-commande de la table et pour aucune ligne inconnue ou mal formée.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ECRAN: &str = env!("CARGO_BIN_EXE_ecran");

fn sources(dossier: &Path, dans: &mut Vec<PathBuf>) {
    let Ok(lu) = std::fs::read_dir(dossier) else {
        return;
    };
    for e in lu.flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, dans);
        } else if p.extension().is_some_and(|x| x == "rs") {
            dans.push(p);
        }
    }
}

/// Le code d'un fichier sans ses commentaires de ligne ni ses blocs de tests (`#[cfg(test)]` jusqu'à la fin : les
/// modules de tests sont toujours en fin de fichier dans ce dépôt). Les commentaires gardent le droit de CITER
/// l'ancien outil (« comme `ecran.py:cmd_journal` ») : c'est de la documentation de comportement, pas un appel.
fn code_du_produit(texte: &str) -> String {
    let avant_tests = texte.split("#[cfg(test)]").next().unwrap_or("");
    avant_tests
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn le_produit_ne_contient_plus_le_chemin_de_delegation() {
    let racine = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut fichiers = vec![];
    for d in ["cli/src", "service/src", "commun/src"] {
        sources(&racine.join(d), &mut fichiers);
    }
    assert!(fichiers.len() > 40, "sources lues : {}", fichiers.len());
    assert!(
        !racine.join("cli/src/deleguer.rs").exists(),
        "cli/src/deleguer.rs est revenu : la délégation à l'ancien outil est retirée du produit"
    );
    // Ce qui ferait repartir une sous-commande vers l'ancien outil, ou lancerait du Python depuis le produit.
    let interdits = [
        "ECRAN_ANCIEN",
        "execvp",
        // Remplacer le processus (`CommandExt::exec`) : `CommandExt` reste permis pour détacher un lancement.
        "CommandExt::exec",
        ".exec(",
        "python3",
        "ecran.py",
        "cadre.py",
        "vigie.py",
        "veille.py",
        "pilote-ecran/ecran",
        "archives/pilote-ecran",
        "Decision::Deleguer",
    ];
    // Seule exception : le nom de l'interpréteur MONTRÉ dans la documentation que génère `ecran api` (« python3
    // client.py NOM … », lot L6, `Plateforme::python`) — un texte, jamais lancé par le produit.
    let documente = |mot: &str, ligne: &str| mot == "python3" && ligne.contains("python: \"python3\"");
    let mut constats = vec![];
    for f in &fichiers {
        let texte = std::fs::read_to_string(f).expect("source lisible");
        let code = code_du_produit(&texte);
        for (n, ligne) in code.lines().enumerate() {
            for mot in interdits {
                if ligne.contains(mot) && !documente(mot, ligne) {
                    constats.push(format!("{} : « {mot} » dans : {}", f.display(), ligne.trim()));
                }
            }
            let _ = n;
        }
    }
    assert!(constats.is_empty(), "chemin de délégation ou ancien outil dans le produit :\n{}", constats.join("\n"));
}

/// Un faux ancien outil qui laisse une trace s'il est exécuté.
fn faux_ancien(dossier: &Path) -> (PathBuf, PathBuf) {
    let trace = dossier.join("ancien-execute");
    let outil = dossier.join("faux_ancien.py");
    std::fs::write(
        &outil,
        format!("import sys\nopen({:?}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\nsys.exit(7)\n", trace.to_string_lossy()),
    )
    .expect("faux ancien outil");
    (outil, trace)
}

#[test]
fn aucune_sous_commande_n_execute_l_ancien_outil() {
    let dir = tempfile::tempdir().expect("dossier temporaire");
    let etat = dir.path().join("etat");
    std::fs::create_dir_all(&etat).expect("etat");
    let (outil, trace) = faux_ancien(dir.path());
    // Chaque sous-commande de la table, dans une forme que l'ancien outil acceptait, plus des lignes inconnues ou
    // mal formées (celles qui partaient autrefois « telles quelles » à l'ancien outil).
    let lignes: &[&[&str]] = &[
        &["prendre"], &["rendre"], &["stop"], &["reprendre"], &["etat"], &["journal"], &["aide"], &["aide", "voir"],
        &["voir", "--sans-ocr"], &["texte", "--fenetre-active"], &["chercher", "OK"], &["diff"], &["decrire"],
        &["captcha", "1", "2", "3", "4"], &["veille", "--etat"], &["veille", "5"],
        &["cliquer", "12"], &["cliquer", "t3", "--double"], &["cliquer", "id:abc"], &["cliquer", "10", "20", "--img"],
        &["cliquer", "e5", "--attendre", "1"], &["cliquer", "e5", "--voir"], &["cliquer", "e5", "--profil"],
        &["souris", "t3"], &["defiler", "bas", "3", "--a", "t4"], &["taper", "x", "--coller"],
        &["touche", "Return", "--attendre", "1"], &["lire", "t3"], &["lire", "12"], &["lire", "--zone", "0", "0", "9", "9"],
        &["attendre", "--stable", "1", "--zone", "0", "0", "9", "9", "--max", "1"],
        &["fenetre", "Témoin", "--deplacer", "10", "0"], &["fenetres"], &["regard"], &["champs"], &["selection"],
        &["copier"], &["coller"], &["presse-papiers"], &["navigateur", "liste"], &["onglets"], &["page"],
        &["commande-inconnue"], &["cliquer", "e5", "--option-inconnue"], &["stop", "--force"], &["veille", "--zoom"],
        &["voir", "--option-inconnue"], &["remplir"], &[],
    ];
    for args in lignes {
        let o = Command::new(ECRAN)
            .args(*args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("PILOTE_ETAT", &etat)
            .env("PILOTE_AGENT", "essai")
            // Rien n'écoute sur le port 1 : jamais le service du poste.
            .env("PILOTE_REGARD_PORT", "1")
            .env("ECRAN_ANCIEN", &outil)
            .stdin(Stdio::null())
            .output()
            .expect("lancer ecran");
        assert_ne!(o.status.code(), Some(7), "{args:?} : code de l'ancien outil");
        assert!(!trace.exists(), "{args:?} a exécuté l'ancien outil : {}", std::fs::read_to_string(&trace).unwrap_or_default());
    }
}
