//! Du JSON écrit comme le faisait l'ancienne veille (`json.dumps(…, ensure_ascii=False)` de Python) : `": "` après
//! une clé, `", "` entre deux valeurs, les caractères accentués tels quels. Un `grep '"src": "pilote"'` posé sur
//! `veille.jsonl` par un agent continue donc de trouver ses lignes ; pour un lecteur JSON, rien ne change.

use std::io;

use serde::Serialize;
use serde_json::ser::Formatter;

struct FormatPython;

impl Formatter for FormatPython {
    fn begin_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W, premier: bool) -> io::Result<()> {
        if premier {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + io::Write>(&mut self, w: &mut W, premier: bool) -> io::Result<()> {
        if premier {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

/// Une valeur en JSON « à la Python », sur une ligne.
pub fn dumps<T: Serialize + ?Sized>(v: &T) -> String {
    let mut sortie = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut sortie, FormatPython);
    if v.serialize(&mut ser).is_err() {
        return "null".into();
    }
    String::from_utf8(sortie).unwrap_or_else(|_| "null".into())
}

/// Un objet JSON dont l'ordre des clés est celui de l'écriture (serde_json trie les siennes) : une ligne
/// d'événement commence toujours par `ts`, `src`, `ev`, `msg`, comme dans l'ancien journal.
pub struct Objet {
    texte: String,
    vide: bool,
}

impl Objet {
    pub fn nouveau() -> Self {
        Objet {
            texte: String::from("{"),
            vide: true,
        }
    }

    /// Ajoute `"cle": <valeur sérialisée>`.
    pub fn champ<T: Serialize + ?Sized>(self, cle: &str, v: &T) -> Self {
        let json = dumps(v);
        self.brut(cle, &json)
    }

    /// Ajoute `"cle": <json déjà écrit>` (un sous-objet ordonné, par exemple).
    pub fn brut(mut self, cle: &str, json: &str) -> Self {
        if !self.vide {
            self.texte.push_str(", ");
        }
        self.vide = false;
        self.texte.push_str(&dumps(cle));
        self.texte.push_str(": ");
        self.texte.push_str(json);
        self
    }

    pub fn fin(mut self) -> String {
        self.texte.push('}');
        self.texte
    }
}

/// Un petit objet JSON qui garde l'ordre de ses clés (celui de l'ancien `etat.json` : `ts`, `src`, `msg`…).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ordonne(pub Vec<(&'static str, serde_json::Value)>);

impl Ordonne {
    pub fn get(&self, cle: &str) -> Option<&serde_json::Value> {
        self.0.iter().find(|(k, _)| *k == cle).map(|(_, v)| v)
    }

    /// Pose une valeur : à sa place si la clé existe, à la fin sinon.
    pub fn poser(&mut self, cle: &'static str, v: serde_json::Value) {
        match self.0.iter_mut().find(|(k, _)| *k == cle) {
            Some(p) => p.1 = v,
            None => self.0.push((cle, v)),
        }
    }
}

impl Serialize for Ordonne {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn meme_ecriture_que_json_dumps_de_python() {
        // python3 -c 'import json; print(json.dumps({"a": [1, 2.5, "é"], "b": {"c": None, "d": True}}, ensure_ascii=False))'
        assert_eq!(
            dumps(&json!({"a": [1, 2.5, "é"], "b": {"c": null, "d": true}})),
            r#"{"a": [1, 2.5, "é"], "b": {"c": null, "d": true}}"#
        );
        assert_eq!(dumps(&json!([])), "[]");
        assert_eq!(dumps(&json!({})), "{}");
        assert_eq!(dumps("a\"b\nc"), r#""a\"b\nc""#);
        assert_eq!(dumps(&json!(66.0)), "66.0");
    }

    #[test]
    fn objet_garde_l_ordre_d_ecriture() {
        let o = Objet::nouveau()
            .champ("ts", "2026-11-12 08:00:00")
            .champ("src", "gpu")
            .champ("a", &json!([1, 2]))
            .brut("z", &Objet::nouveau().champ("y", &1).champ("x", &2).fin())
            .fin();
        assert_eq!(
            o,
            r#"{"ts": "2026-11-12 08:00:00", "src": "gpu", "a": [1, 2], "z": {"y": 1, "x": 2}}"#
        );
        assert_eq!(Objet::nouveau().fin(), "{}");
        let mut ord = Ordonne(vec![("ts", json!("t")), ("src", json!("gpu"))]);
        ord.poser("msg", json!("m"));
        ord.poser("src", json!("ecran"));
        assert_eq!(dumps(&ord), r#"{"ts": "t", "src": "ecran", "msg": "m"}"#);
        assert_eq!(ord.get("msg"), Some(&json!("m")));
        let relu: serde_json::Value = serde_json::from_str(&o).expect("JSON valide");
        assert_eq!(relu["z"]["x"], 2);
    }
}
