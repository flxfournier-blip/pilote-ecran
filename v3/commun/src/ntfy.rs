//! La configuration de `curl` pour une notification ntfy, lue sur son ENTRÉE STANDARD (`curl --config -`) : le sujet
//! — seule clé du canal : qui le connaît lit les captures et peut écrire à Félix — n'est jamais dans la ligne de
//! commande d'un processus (lisible par tout programme du poste dans `/proc/*/cmdline` ou `ps`). Relecture du 12/11 :
//! cinq envois le passaient en argument.

use std::path::Path;

/// Le corps d'une notification.
pub enum Corps<'a> {
    /// Un texte (`data`).
    Texte(&'a str),
    /// Un fichier envoyé tel quel (`upload-file`), la capture d'un captcha par exemple.
    Fichier(&'a Path),
}

/// Le sujet ntfy est-il de la forme attendue (lettres, chiffres, tiret, souligné) ?
pub fn sujet_valide(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

fn ligne(c: &mut String, k: &str, v: &str) {
    c.push_str(&format!("{k} = \"{}\"\n", v.replace('\\', "\\\\").replace('"', "\\\"")));
}

/// La configuration complète : adresse, durée maximale, en-têtes (`Nom: valeur`, à donner en ASCII), corps.
pub fn configuration(sujet: &str, entetes: &[&str], corps: Corps<'_>, max_s: u32) -> String {
    let mut c = String::new();
    ligne(&mut c, "url", &format!("https://ntfy.sh/{sujet}"));
    // `fail` : un refus HTTP de ntfy (429, 5xx) est un échec de curl (code 22), pas un envoi (relecture finale du
    // 04/12, C22 : il sortait en code 0 et passait pour parti).
    c.push_str(&format!("silent\nfail\nmax-time = {max_s}\n"));
    ligne(&mut c, "output", "/dev/null");
    for h in entetes {
        // Une valeur d'en-tête ne porte jamais de saut de ligne.
        let h: String = h.chars().filter(|x| !x.is_control()).collect();
        ligne(&mut c, "header", &h);
    }
    match corps {
        Corps::Texte(t) => ligne(&mut c, "data", t),
        Corps::Fichier(p) => ligne(&mut c, "upload-file", &p.to_string_lossy()),
    }
    c
}

/// Les arguments de `curl` : rien que `--config -` (le reste arrive sur l'entrée standard).
pub const ARGUMENTS: [&str; 2] = ["--config", "-"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_sujet_n_est_que_dans_la_configuration() {
        let c = configuration("sujet-fictif", &["Title: Pilote ecran : ARRET", "Priority: low"], Corps::Texte("a \"b\"\nc"), 8);
        assert!(c.contains("url = \"https://ntfy.sh/sujet-fictif\""), "{c}");
        assert!(c.contains("header = \"Title: Pilote ecran : ARRET\""));
        assert!(c.contains("data = \"a \\\"b\\\"\nc\""), "{c}");
        assert!(c.contains("max-time = 8"));
        // Relecture finale du 04/12 (C22) : un 429 ou un 5xx de ntfy est un ÉCHEC de curl (code 22), pas un envoi.
        assert!(c.lines().any(|l| l == "fail"), "{c}");
        assert!(!ARGUMENTS.iter().any(|a| a.contains("ntfy")), "jamais en argument");
        let f = configuration("s", &["Filename: captcha.png"], Corps::Fichier(Path::new("/x/captcha.png")), 15);
        assert!(f.contains("upload-file = \"/x/captcha.png\""), "{f}");
        assert!(sujet_valide("abc-12_x") && !sujet_valide("a/b?c") && !sujet_valide(""));
    }
}
