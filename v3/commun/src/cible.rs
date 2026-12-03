//! Les cibles : une seule sorte enseignée à l'agent (`eN`, `@"texte"`, `X Y`), plus les formes anciennes
//! acceptées par compatibilité et jamais enseignées (`12`, `tN`, `id:…`).

use serde::{Deserialize, Serialize};

/// Une zone de l'écran, en pixels écran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zone {
    pub x: i32,
    pub y: i32,
    pub l: i32,
    pub h: i32,
}

/// Sur quoi porte un geste.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "forme", rename_all = "snake_case")]
pub enum Cible {
    /// `eN` : référence lue dans `ecran regard`, stable tant que l'objet vit (et tant que le service vit).
    Ref { id: String },
    /// `@"texte"` : un libellé visible, cherché dans les données, puis sur l'image, puis par Qwen.
    /// `n` : rang de l'occurrence voulue (1 = la première), `zone` : où chercher.
    Texte {
        motif: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        n: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<Zone>,
    },
    /// `X Y` : un point écran, en dernier recours.
    Point { x: i32, y: i32 },
    /// Forme ancienne (`12` numéro de `voir`, `t3` ligne OCR, `id:…`) : confiée à l'ancien outil tant qu'elle
    /// n'est pas portée ; le service la refuse (code 1).
    Ancienne { brute: String },
}

/// `e` suivi d'au moins un chiffre.
pub fn est_ref(s: &str) -> bool {
    s.len() >= 2 && s.starts_with('e') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

impl Cible {
    /// Une cible écrite en un seul mot : `e12`, `@texte` (le shell a déjà ôté les guillemets de `@"texte"`),
    /// `id:e12`, `12`, `t3`. `None` si le mot n'est pas une cible (les deux mots de `X Y` se lisent ailleurs).
    pub fn depuis_mot(s: &str) -> Option<Cible> {
        if est_ref(s) {
            return Some(Cible::Ref { id: s.to_string() });
        }
        if let Some(m) = s.strip_prefix('@') {
            // `@"texte"` passé sans shell (subprocess Python) garde ses guillemets : on les ôte.
            let m = m
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .unwrap_or(m);
            if m.trim().is_empty() {
                return None;
            }
            return Some(Cible::Texte {
                motif: m.to_string(),
                n: None,
                zone: None,
            });
        }
        let ancienne_t =
            s.len() >= 2 && s.starts_with('t') && s[1..].bytes().all(|b| b.is_ascii_digit());
        let numero = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if s.starts_with("id:") && s.len() > 3 || ancienne_t || numero {
            return Some(Cible::Ancienne {
                brute: s.to_string(),
            });
        }
        None
    }

    /// Ce qu'on écrit pour la désigner dans un message (« e12 », « @"OK" », « (100, 200) »).
    pub fn decrire(&self) -> String {
        match self {
            Cible::Ref { id } => id.clone(),
            Cible::Texte { motif, n, .. } => match n {
                Some(k) => format!("@\"{motif}\" (n° {k})"),
                None => format!("@\"{motif}\""),
            },
            Cible::Point { x, y } => format!("({x}, {y})"),
            Cible::Ancienne { brute } => brute.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formes_d_un_mot() {
        assert_eq!(
            Cible::depuis_mot("e12"),
            Some(Cible::Ref { id: "e12".into() })
        );
        assert_eq!(
            Cible::depuis_mot("@Nouveau passage"),
            Some(Cible::Texte {
                motif: "Nouveau passage".into(),
                n: None,
                zone: None
            })
        );
        assert_eq!(
            Cible::depuis_mot("@\"OK\""),
            Some(Cible::Texte {
                motif: "OK".into(),
                n: None,
                zone: None
            })
        );
        assert_eq!(Cible::depuis_mot("@"), None);
        assert_eq!(Cible::depuis_mot("@  "), None);
        for ancienne in ["12", "t3", "id:e5", "id:abc"] {
            assert_eq!(
                Cible::depuis_mot(ancienne),
                Some(Cible::Ancienne {
                    brute: ancienne.into()
                }),
                "{ancienne}"
            );
        }
        for rien in ["e", "eX", "id:", "t", "bouton", "-3", "1.5"] {
            assert_eq!(Cible::depuis_mot(rien), None, "{rien}");
        }
    }

    #[test]
    fn json_de_la_cible() {
        let c = Cible::Texte {
            motif: "Valider".into(),
            n: Some(2),
            zone: None,
        };
        let s = serde_json::to_string(&c).expect("sérialisable");
        assert_eq!(s, r#"{"forme":"texte","motif":"Valider","n":2}"#);
        let p: Cible = serde_json::from_str(r#"{"forme":"point","x":10,"y":20}"#).expect("point");
        assert_eq!(p, Cible::Point { x: 10, y: 20 });
        assert_eq!(p.decrire(), "(10, 20)");
    }
}
