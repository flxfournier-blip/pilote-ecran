//! L'analyse des options « à la main » de `ecran.py` (`entier`, `extraire_option`, `extraire_zone`,
//! `options_valides`), portée telle quelle : mêmes bornes, mêmes refus, mêmes messages (sans le « ✗ », ajouté par
//! [`super::Sortie::usage`]).

use super::Zone;

/// `ecran.py:entier` : un entier (décimal, ou `0x…`), borné.
pub fn entier(
    valeur: &str,
    nom: &str,
    mini: Option<i64>,
    maxi: Option<i64>,
) -> Result<i64, String> {
    let v = valeur.trim();
    let lu = if let Some(h) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()
    } else {
        v.parse::<i64>().ok()
    };
    let n = lu.ok_or_else(|| format!("{nom} : un entier est attendu, reçu « {valeur} »"))?;
    if let Some(m) = mini {
        if n < m {
            return Err(format!("{nom} : minimum {m}, reçu {n}"));
        }
    }
    if let Some(m) = maxi {
        if n > m {
            return Err(format!("{nom} : maximum {m}, reçu {n}"));
        }
    }
    Ok(n)
}

/// `ecran.py:options_valides` : toute option `--x` inconnue est refusée, avec la liste des connues.
pub fn options_valides(args: &[String], connues: &[&str], commande: &str) -> Result<(), String> {
    for a in args {
        if a.starts_with("--") && !connues.contains(&a.as_str()) {
            let mut triees: Vec<&str> = connues.to_vec();
            triees.sort_unstable();
            return Err(format!(
                "option inconnue pour `{commande}` : {a}\n  connues : {}",
                triees.join(" ")
            ));
        }
    }
    Ok(())
}

/// Retire un drapeau (toutes ses occurrences) ; vrai s'il était là.
pub fn retirer(args: &mut Vec<String>, drapeau: &str) -> bool {
    let avant = args.len();
    args.retain(|a| a != drapeau);
    args.len() != avant
}

/// `ecran.py:extraire_option` : retire `nom VALEUR` ; une valeur absente ou qui commence par `--` est refusée.
pub fn extraire_option(args: &mut Vec<String>, nom: &str) -> Result<Option<String>, String> {
    let Some(i) = args.iter().position(|a| a == nom) else {
        return Ok(None);
    };
    match args.get(i + 1) {
        Some(v) if !v.starts_with("--") => {
            let v = v.clone();
            args.drain(i..i + 2);
            Ok(Some(v))
        }
        _ => Err(format!("{nom} attend une valeur")),
    }
}

/// Les quatre entiers d'une zone, bornés à l'écran (`ecran.py:extraire_zone`, `cmd_voir`) ; rend la zone et
/// l'avertissement « zone rognée » s'il y a lieu.
pub fn zone_bornee(
    vals: &[String],
    largeur: i32,
    hauteur: i32,
) -> Result<(Zone, Option<String>), String> {
    if vals.len() != 4 || vals.iter().any(|v| v.starts_with("--")) {
        return Err("--zone attend 4 entiers : --zone X Y LARGEUR HAUTEUR".into());
    }
    let zx = entier(&vals[0], "--zone X", Some(0), Some(largeur as i64 - 1))? as i32;
    let zy = entier(&vals[1], "--zone Y", Some(0), Some(hauteur as i64 - 1))? as i32;
    let zw = entier(&vals[2], "--zone LARGEUR", Some(1), Some(largeur as i64))? as i32;
    let zh = entier(&vals[3], "--zone HAUTEUR", Some(1), Some(hauteur as i64))? as i32;
    let zone = (zx, zy, zw.min(largeur - zx), zh.min(hauteur - zy));
    let rognee = ((zw, zh) != (zone.2, zone.3))
        .then(|| format!("⚠ zone rognée à l'écran : {}×{}", zone.2, zone.3));
    Ok((zone, rognee))
}

/// `ecran.py:extraire_zone` : retire `--zone X Y L H` des arguments.
pub fn extraire_zone(
    args: &mut Vec<String>,
    largeur: i32,
    hauteur: i32,
) -> Result<(Option<Zone>, Option<String>), String> {
    let Some(i) = args.iter().position(|a| a == "--zone") else {
        return Ok((None, None));
    };
    let fin = (i + 5).min(args.len());
    let vals: Vec<String> = args[i + 1..fin].to_vec();
    let (zone, rognee) = zone_bornee(&vals, largeur, hauteur)?;
    args.drain(i..i + 5);
    Ok((Some(zone), rognee))
}

/// Les mots libres (ceux qui ne commencent pas par `--`).
pub fn libres(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect()
}

/// `tN` : une ligne de texte lue.
pub fn est_ligne(s: &str) -> bool {
    s.len() >= 2 && s.starts_with('t') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

/// Un numéro de `voir`.
pub fn est_numero(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `LxH` (« 1200x300 ») → (largeur, hauteur).
pub fn taille(s: &str) -> Option<(i32, i32)> {
    let (l, h) = s
        .to_lowercase()
        .split_once('x')
        .map(|(a, b)| (a.to_string(), b.to_string()))?;
    let est = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    if !est(&l) || !est(&h) {
        return None;
    }
    Some((l.parse().ok()?, h.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn entier_borne_avec_les_messages_de_l_ancien_outil() {
        assert_eq!(entier("12", "--n", Some(1), Some(99)), Ok(12));
        assert_eq!(entier("0x10", "X", None, None), Ok(16));
        assert_eq!(
            entier("douze", "--conf", Some(0), Some(100)),
            Err("--conf : un entier est attendu, reçu « douze »".into())
        );
        assert_eq!(
            entier("0", "--n", Some(1), Some(99)),
            Err("--n : minimum 1, reçu 0".into())
        );
        assert_eq!(
            entier("101", "--conf", Some(0), Some(100)),
            Err("--conf : maximum 100, reçu 101".into())
        );
    }

    #[test]
    fn zone_extraite_bornee_et_rognee() {
        let mut a = v(&["Valider", "--zone", "10", "20", "300", "200", "--exact"]);
        let (z, r) = extraire_zone(&mut a, 2560, 1440).expect("zone");
        assert_eq!((z, r), (Some((10, 20, 300, 200)), None));
        assert_eq!(a, v(&["Valider", "--exact"]));
        // Une zone qui dépasse l'écran est rognée, et on le dit.
        let mut a = v(&["--zone", "2500", "1400", "200", "100"]);
        let (z, r) = extraire_zone(&mut a, 2560, 1440).expect("zone");
        assert_eq!(z, Some((2500, 1400, 60, 40)));
        assert_eq!(r.as_deref(), Some("⚠ zone rognée à l'écran : 60×40"));
        // Trois valeurs, ou une option au milieu : refus.
        let mut a = v(&["--zone", "1", "2", "3"]);
        assert_eq!(
            extraire_zone(&mut a, 2560, 1440),
            Err("--zone attend 4 entiers : --zone X Y LARGEUR HAUTEUR".into())
        );
        let mut a = v(&["--zone", "1", "2", "--json", "4"]);
        assert!(extraire_zone(&mut a, 2560, 1440).is_err());
        let mut a = v(&["--zone", "2560", "0", "10", "10"]);
        assert_eq!(
            extraire_zone(&mut a, 2560, 1440),
            Err("--zone X : maximum 2559, reçu 2560".into())
        );
    }

    #[test]
    fn option_a_valeur_et_options_inconnues() {
        let mut a = v(&["--conf", "70", "--json"]);
        assert_eq!(extraire_option(&mut a, "--conf"), Ok(Some("70".into())));
        assert_eq!(a, v(&["--json"]));
        let mut a = v(&["--question", "--json"]);
        assert_eq!(
            extraire_option(&mut a, "--question"),
            Err("--question attend une valeur".into())
        );
        assert_eq!(
            options_valides(
                &v(&["--json", "--bidon"]),
                &["--json", "--exact"],
                "chercher"
            ),
            Err("option inconnue pour `chercher` : --bidon\n  connues : --exact --json".into())
        );
        assert!(
            options_valides(&v(&["mot", "--exact"]), &["--json", "--exact"], "chercher").is_ok()
        );
    }

    #[test]
    fn formes_de_references() {
        assert!(est_ligne("t12") && !est_ligne("t") && !est_ligne("texte") && !est_ligne("12"));
        assert!(est_numero("12") && !est_numero("") && !est_numero("e12") && !est_numero("-3"));
        assert_eq!(taille("1200x300"), Some((1200, 300)));
        assert_eq!(taille("1200X300"), Some((1200, 300)));
        assert_eq!(taille("1200"), None);
        assert_eq!(taille("ax3"), None);
    }
}
