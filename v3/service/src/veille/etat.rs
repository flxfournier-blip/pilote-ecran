//! L'état instantané : ce que l'écran EST maintenant, reconstruit depuis les événements (port de `veille.py:Etat`).
//! C'est la réponse de `ecran veille --etat`, de `GET /etat` et le contenu de `etat.json` : mêmes clés, même forme.

use serde_json::{json, Map, Value};

use super::json::{dumps, Objet, Ordonne};

/// Nombre d'extraits et d'alertes gardés (`texte_recent`), et de messages (`derniers`).
const TEXTES: usize = 10;
const DERNIERS: usize = 50;

#[derive(Default)]
pub struct Etat {
    fenetre_active: Option<Ordonne>,
    /// wid (hexadécimal) → {app, titre, pid, deduction?}, dans l'ordre d'ouverture.
    fenetres: Vec<(String, Ordonne)>,
    focus: Option<Ordonne>,
    pages: Vec<(String, Value)>,
    texte_recent: Vec<Ordonne>,
    gpu: Option<Gpu>,
    audio: Vec<(String, &'static str)>,
    micro: Vec<String>,
    stop: Value,
    agent: Value,
    ecran: Option<Ordonne>,
    scene: Option<Value>,
    dessin: Vec<(String, Ordonne)>,
    derniers: Vec<Ordonne>,
    /// Vrai depuis la dernière écriture de `etat.json`.
    pub sale: bool,
}

#[derive(Default)]
struct Gpu {
    bande: Value,
    util: Value,
    mem: Value,
    procs: Vec<(String, Value)>,
}

fn champ<'a>(e: &'a Map<String, Value>, cle: &str) -> &'a Value {
    e.get(cle).unwrap_or(&Value::Null)
}

fn texte<'a>(e: &'a Map<String, Value>, cle: &str) -> &'a str {
    e.get(cle).and_then(|v| v.as_str()).unwrap_or("")
}

/// Vrai pour ce que Python tient pour « vide » dans `e.get("titre") or e.get("app")`.
fn vide(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

fn poser<V>(liste: &mut Vec<(String, V)>, cle: &str, v: V) {
    match liste.iter_mut().find(|(k, _)| k == cle) {
        Some(p) => p.1 = v,
        None => liste.push((cle.to_string(), v)),
    }
}

fn retirer<V>(liste: &mut Vec<(String, V)>, cle: &str) {
    liste.retain(|(k, _)| k != cle);
}

fn garder_les_derniers<T>(v: &mut Vec<T>, n: usize) {
    if v.len() > n {
        let trop = v.len() - n;
        v.drain(..trop);
    }
}

impl Etat {
    /// Applique un événement (`{ts, src, ev, msg, …}`) à l'état.
    pub fn maj(&mut self, e: &Map<String, Value>) {
        let (src, ev) = (texte(e, "src"), texte(e, "ev"));
        match src {
            "fenetre" => self.maj_fenetre(ev, e),
            "atspi" => match ev {
                "focus" => {
                    self.focus = Some(copie(e, &["app", "role", "nom", "ts"]));
                }
                "page" => {
                    let app = match texte(e, "app") {
                        "" => "?",
                        a => a,
                    };
                    poser(&mut self.pages, app, champ(e, "nom").clone());
                }
                "texte" if !vide(champ(e, "extrait")) => {
                    self.texte_recent.push(copie(e, &["ts", "app", "extrait"]));
                    garder_les_derniers(&mut self.texte_recent, TEXTES);
                }
                "alerte" => {
                    let mut a = copie(e, &["ts", "app"]);
                    a.poser("alerte", champ(e, "texte").clone());
                    self.texte_recent.push(a);
                    garder_les_derniers(&mut self.texte_recent, TEXTES);
                }
                _ => {}
            },
            "gpu" => {
                let g = self.gpu.get_or_insert_with(Gpu::default);
                match ev {
                    "initial" | "charge" => {
                        g.bande = champ(e, "bande").clone();
                        g.util = champ(e, "util").clone();
                        g.mem = champ(e, "mem").clone();
                    }
                    "memoire" => g.mem = champ(e, "mem").clone(),
                    "plus" => poser(&mut g.procs, &cle_de(champ(e, "pid")), champ(e, "comm").clone()),
                    "moins" => retirer(&mut g.procs, &cle_de(champ(e, "pid"))),
                    _ => {}
                }
            }
            "audio" => {
                let app = texte(e, "app");
                match ev {
                    "joue" | "reprise" => poser(&mut self.audio, app, "joue"),
                    "pret" | "pause" => poser(&mut self.audio, app, "pause"),
                    "fin" => retirer(&mut self.audio, app),
                    _ => {}
                }
            }
            "micro" => {
                let app = texte(e, "app").to_string();
                match ev {
                    "joue" | "reprise" => {
                        if !self.micro.contains(&app) {
                            self.micro.push(app);
                        }
                    }
                    "fin" | "pause" => self.micro.retain(|a| *a != app),
                    _ => {}
                }
            }
            "pilote" => match ev {
                "stop" | "reprise" => self.stop = champ(e, "stop").clone(),
                "reserve" | "libre" => self.agent = champ(e, "agent").clone(),
                _ => {}
            },
            "ecran" => match ev {
                "etat" => {
                    let mut m = copie(e, &["etat", "pct"]);
                    m.poser("fige_depuis_s", Value::Null);
                    self.ecran = Some(m);
                }
                "fige" => {
                    let mut m = self
                        .ecran
                        .take()
                        .unwrap_or_else(|| Ordonne(vec![("etat", json!("calme")), ("pct", json!(0))]));
                    m.poser("fige_depuis_s", champ(e, "depuis").clone());
                    m.poser("suspect", json!(champ(e, "suspect").as_bool().unwrap_or(false)));
                    self.ecran = Some(m);
                }
                "reprise" => {
                    if let Some(m) = self.ecran.as_mut() {
                        m.poser("fige_depuis_s", Value::Null);
                    }
                }
                _ => {}
            },
            "oeil" if ev == "scene" => {
                let mut s = champ(e, "scene").as_object().cloned().unwrap_or_default();
                s.insert("ts".into(), champ(e, "ts").clone());
                self.scene = Some(Value::Object(s));
            }
            "dessin" if !vide(champ(e, "wid")) => {
                let wid = texte(e, "wid");
                match ev {
                    "debut" | "zone" | "continu" | "repete" => {
                        let mut d = copie(e, &["app", "titre"]);
                        d.poser("etat", json!(if ev == "continu" { "continu" } else { "actif" }));
                        d.poser("taux", champ(e, "taux").clone());
                        d.poser("ts", champ(e, "ts").clone());
                        poser(&mut self.dessin, wid, d);
                    }
                    "arret" => retirer(&mut self.dessin, wid),
                    _ => {}
                }
            }
            _ => {}
        }
        if src != "veille" && !texte(e, "msg").is_empty() {
            self.derniers.push(copie(e, &["ts", "src", "msg"]));
            garder_les_derniers(&mut self.derniers, DERNIERS);
        }
        self.sale = true;
    }

    fn maj_fenetre(&mut self, ev: &str, e: &Map<String, Value>) {
        let wid = champ(e, "wid");
        let cle = wid.as_str().unwrap_or("").to_string();
        match ev {
            "activee" => {
                let avant = self.fenetre_active.as_ref().and_then(|f| f.get("wid")).cloned();
                if avant.unwrap_or(Value::Null) != *wid {
                    self.focus = None;
                }
                self.fenetre_active = (!vide(champ(e, "titre")) || !vide(champ(e, "app")))
                    .then(|| copie(e, &["app", "titre", "pid", "wid"]));
            }
            "ouverte" => poser(&mut self.fenetres, &cle, copie(e, &["app", "titre", "pid"])),
            "fermee" => {
                retirer(&mut self.fenetres, &cle);
                // Une fenêtre fermée en plein redessin restait dans `dessin` pour toujours (carte 03 § 2.7).
                retirer(&mut self.dessin, &cle);
            }
            "titre" => {
                if let Some(f) = self.fenetre_active.as_mut() {
                    if f.get("wid") == Some(wid) {
                        f.poser("titre", champ(e, "titre").clone());
                    }
                }
                if let Some((_, f)) = self.fenetres.iter_mut().find(|(k, _)| *k == cle) {
                    f.poser("titre", champ(e, "titre").clone());
                }
            }
            _ => {}
        }
    }

    /// Ce qu'une application maison déclare afficher (`POST /annonce`) : noté sur ses fenêtres, par leur titre.
    pub fn deduction(&mut self, titre: &str, texte: &str) {
        if titre.is_empty() {
            return;
        }
        for (_, f) in self.fenetres.iter_mut() {
            if f.get("titre").and_then(|t| t.as_str()) == Some(titre) {
                f.poser("deduction", json!(texte));
                self.sale = true;
            }
        }
    }

    /// La bande de la carte graphique (« fort », « saturé »…) et « un flux audio est ouvert » : les indices qui
    /// distinguent un écran FIGÉ d'un bureau simplement immobile.
    pub fn indices_jeu(&self) -> bool {
        let bande = self.gpu.as_ref().and_then(|g| g.bande.as_str()).unwrap_or("");
        matches!(bande, "fort" | "saturé") || !self.audio.is_empty()
    }

    /// L'état de l'écran (« calme », « activité », « vidéo »), pour l'œil.
    pub fn etat_ecran(&self) -> Option<String> {
        self.ecran
            .as_ref()
            .and_then(|m| m.get("etat"))
            .and_then(|v| v.as_str())
            .map(String::from)
    }

    /// Les faits sûrs écrits pour le modèle de vision (`veille.py:Oeil.faits`) : ils priment sur l'image.
    pub fn faits(&self, heure: &str) -> String {
        let mut lignes = vec![
            "système : Ubuntu 24.04, bureau GNOME sur X11 (ce n'est ni Windows ni macOS)".to_string(),
            format!("heure : {heure}"),
        ];
        let t = |v: Option<&Value>| v.and_then(|x| x.as_str()).unwrap_or("").to_string();
        if let Some(fa) = &self.fenetre_active {
            lignes.push(format!(
                "fenêtre active (X11) : application « {} », titre « {} »",
                t(fa.get("app")),
                t(fa.get("titre"))
            ));
        }
        if let Some(e) = &self.ecran {
            let fige = e
                .get("fige_depuis_s")
                .and_then(|v| v.as_i64())
                .filter(|s| *s > 0)
                .map(|s| format!(", immobile depuis {s} s"))
                .unwrap_or_default();
            lignes.push(format!("écran : {}{fige}", t(e.get("etat"))));
        }
        if let Some(g) = &self.gpu {
            lignes.push(format!(
                "carte graphique : {} ({} %)",
                g.bande.as_str().unwrap_or("?"),
                g.util
            ));
        }
        if !self.audio.is_empty() {
            let a: Vec<String> = self.audio.iter().map(|(k, v)| format!("{k} {v}")).collect();
            lignes.push(format!("audio : {}", a.join(", ")));
        }
        if !self.micro.is_empty() {
            lignes.push(format!("micro utilisé par : {}", self.micro.join(", ")));
        }
        if let Some(f) = &self.focus {
            lignes.push(format!(
                "focus (AT-SPI) : {} « {} » dans {}",
                t(f.get("role")),
                t(f.get("nom")),
                t(f.get("app"))
            ));
        }
        lignes.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
    }

    /// L'état en JSON, clés dans l'ordre de l'ancien `etat.json`, `ts` en dernier.
    pub fn instantane(&self, ts: &str) -> String {
        let dict = |paires: &mut dyn Iterator<Item = (&str, String)>| -> String {
            let mut o = Objet::nouveau();
            for (k, v) in paires {
                o = o.brut(k, &v);
            }
            o.fin()
        };
        let nul = || "null".to_string();
        let fenetres = dict(&mut self.fenetres.iter().map(|(k, m)| (k.as_str(), dumps(m))));
        let pages = dict(&mut self.pages.iter().map(|(k, v)| (k.as_str(), dumps(v))));
        let audio = dict(&mut self.audio.iter().map(|(k, v)| (k.as_str(), dumps(v))));
        let dessin = dict(&mut self.dessin.iter().map(|(k, v)| (k.as_str(), dumps(v))));
        let gpu = match &self.gpu {
            None => nul(),
            Some(g) => Objet::nouveau()
                .champ("bande", &g.bande)
                .champ("util", &g.util)
                .champ("mem", &g.mem)
                .brut("procs", &dict(&mut g.procs.iter().map(|(k, v)| (k.as_str(), dumps(v)))))
                .fin(),
        };
        let ecran = match &self.ecran {
            None => nul(),
            Some(m) => dumps(m),
        };
        Objet::nouveau()
            .champ("fenetre_active", &self.fenetre_active)
            .brut("fenetres", &fenetres)
            .champ("focus", &self.focus)
            .brut("pages", &pages)
            .champ("texte_recent", &self.texte_recent)
            .brut("gpu", &gpu)
            .brut("audio", &audio)
            .champ("micro", &self.micro)
            .brut("pilote", &Objet::nouveau().champ("stop", &self.stop).champ("agent", &self.agent).fin())
            .brut("ecran", &ecran)
            .champ("scene", &self.scene)
            .brut("dessin", &dessin)
            .champ("derniers", &self.derniers)
            .champ("ts", ts)
            .fin()
    }
}

/// Les champs d'un événement recopiés dans l'ordre demandé (absent = `null`, comme `e.get(k)` en Python).
fn copie(e: &Map<String, Value>, cles: &[&'static str]) -> Ordonne {
    Ordonne(cles.iter().map(|k| (*k, champ(e, k).clone())).collect())
}

/// `str(e.get("pid"))` de Python : la clé d'un processus GPU.
fn cle_de(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        autre => autre.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(src: &str, ev: &str, champs: Value) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("ts".into(), json!("2026-11-12 08:00:00"));
        m.insert("src".into(), json!(src));
        m.insert("ev".into(), json!(ev));
        m.insert("msg".into(), json!("…"));
        if let Value::Object(c) = champs {
            m.extend(c);
        }
        m
    }

    fn lu(e: &Etat) -> Value {
        serde_json::from_str(&e.instantane("2026-11-12 08:00:01")).expect("état en JSON valide")
    }

    /// Port de `tests/test_veille.py:EtatTest` : l'état se reconstruit depuis les événements, forme comprise.
    #[test]
    fn reconstruit_l_etat_depuis_les_evenements() {
        let mut e = Etat::default();
        for (s, v, c) in [
            ("fenetre", "ouverte", json!({"app": "firefox", "titre": "GIE", "pid": 12, "wid": "0x1"})),
            ("fenetre", "activee", json!({"app": "firefox", "titre": "GIE", "pid": 12, "wid": "0x1"})),
            ("fenetre", "titre", json!({"app": "firefox", "titre": "GIE — connecté", "wid": "0x1"})),
            ("gpu", "initial", json!({"util": 93, "mem": 9000, "bande": "saturé"})),
            ("gpu", "plus", json!({"pid": 5, "comm": "jeu-exemple"})),
            ("gpu", "memoire", json!({"mem": 2000})),
            ("audio", "joue", json!({"app": "Firefox", "flux": 1})),
            ("micro", "joue", json!({"app": "Zoom", "flux": 1})),
            ("pilote", "stop", json!({"stop": "[vigie] clic"})),
            ("ecran", "etat", json!({"etat": "vidéo", "pct": 66.0})),
            ("ecran", "fige", json!({"depuis": 30})),
        ] {
            e.maj(&ev(s, v, c));
        }
        let d = lu(&e);
        assert_eq!(d["fenetre_active"]["titre"], "GIE — connecté");
        assert_eq!(d["fenetres"]["0x1"]["titre"], "GIE — connecté");
        assert_eq!(
            d["gpu"],
            json!({"bande": "saturé", "util": 93, "mem": 2000, "procs": {"5": "jeu-exemple"}})
        );
        assert_eq!(d["audio"], json!({"Firefox": "joue"}));
        assert_eq!(d["micro"], json!(["Zoom"]));
        assert_eq!(d["pilote"], json!({"stop": "[vigie] clic", "agent": null}));
        assert_eq!(
            d["ecran"],
            json!({"etat": "vidéo", "pct": 66.0, "fige_depuis_s": 30, "suspect": false})
        );
        assert!(e.indices_jeu(), "carte saturée et audio en cours");
        for (s, v, c) in [
            ("ecran", "reprise", json!({"pct": 5.0})),
            ("audio", "fin", json!({"app": "Firefox"})),
            ("pilote", "reprise", json!({})),
            ("fenetre", "fermee", json!({"wid": "0x1"})),
        ] {
            e.maj(&ev(s, v, c));
        }
        let d = lu(&e);
        assert!(d["ecran"]["fige_depuis_s"].is_null());
        assert_eq!(d["audio"], json!({}));
        assert!(d["pilote"]["stop"].is_null());
        assert_eq!(d["fenetres"], json!({}));
        assert_eq!(d["derniers"].as_array().map(Vec::len), Some(15));
        assert_eq!(d["derniers"][14]["src"], "fenetre");
        assert_eq!(d["ts"], "2026-11-12 08:00:01");
    }

    /// Les clés de l'ancien `etat.json`, dans son ordre (carte 05 § 5.2-5), même quand rien n'est encore arrivé.
    #[test]
    fn memes_cles_que_l_ancien_etat_json() {
        let s = Etat::default().instantane("t");
        let ordre: Vec<usize> = [
            "fenetre_active", "fenetres", "focus", "pages", "texte_recent", "gpu", "audio", "micro", "pilote",
            "ecran", "scene", "dessin", "derniers", "ts",
        ]
        .iter()
        .map(|k| s.find(&format!("\"{k}\": ")).unwrap_or_else(|| panic!("clé {k} absente de {s}")))
        .collect();
        assert!(ordre.windows(2).all(|p| p[0] < p[1]), "ordre des clés : {s}");
        assert!(s.contains(r#""pilote": {"stop": null, "agent": null}"#), "{s}");
    }

    #[test]
    fn dessin_suit_la_fenetre_et_ne_garde_pas_d_orphelin() {
        let mut e = Etat::default();
        e.maj(&ev("dessin", "continu", json!({"app": "firefox", "titre": "vidéo", "wid": "0x9", "taux": 60})));
        e.maj(&ev("dessin", "zone", json!({"app": "charli.py", "titre": "Charli", "wid": "0x7"})));
        assert_eq!(lu(&e)["dessin"]["0x9"]["etat"], "continu");
        assert_eq!(lu(&e)["dessin"]["0x7"]["etat"], "actif");
        e.maj(&ev("dessin", "arret", json!({"wid": "0x9", "duree": 5, "etait": "continu"})));
        // Défaut de l'ancienne veille (35 entrées orphelines sur 39) : la fermeture retire aussi le dessin.
        e.maj(&ev("fenetre", "fermee", json!({"wid": "0x7"})));
        assert_eq!(lu(&e)["dessin"], json!({}));
    }

    #[test]
    fn extraits_alertes_focus_pages_et_annonce() {
        let mut e = Etat::default();
        e.maj(&ev("fenetre", "ouverte", json!({"app": "Tk", "titre": "TPE simulé", "pid": 7, "wid": "0x5"})));
        e.maj(&ev("fenetre", "activee", json!({"app": "Tk", "titre": "TPE simulé", "pid": 7, "wid": "0x5"})));
        e.maj(&ev("atspi", "focus", json!({"app": "gedit", "role": "entry", "nom": "Nom"})));
        e.maj(&ev("atspi", "texte", json!({"app": "gedit", "ins": 3, "sup": 0, "editable": true})));
        e.maj(&ev("atspi", "texte", json!({"app": "term", "ins": 3, "sup": 0, "extrait": "OK"})));
        e.maj(&ev("atspi", "alerte", json!({"app": "zenity", "role": "dialog", "texte": "Enregistrer ?"})));
        e.maj(&ev("atspi", "page", json!({"app": "Firefox", "nom": "GIE"})));
        e.deduction("TPE simulé", "déclare : 12,50 EUR");
        let d = lu(&e);
        assert_eq!(d["focus"]["nom"], "Nom");
        assert_eq!(
            d["texte_recent"],
            json!([{"ts": "2026-11-12 08:00:00", "app": "term", "extrait": "OK"},
                   {"ts": "2026-11-12 08:00:00", "app": "zenity", "alerte": "Enregistrer ?"}]),
            "un champ éditable n'a pas d'extrait : rien à retenir"
        );
        assert_eq!(d["pages"], json!({"Firefox": "GIE"}));
        assert_eq!(d["fenetres"]["0x5"]["deduction"], "déclare : 12,50 EUR");
        // Changer de fenêtre active efface le focus (il appartenait à l'autre fenêtre).
        e.maj(&ev("fenetre", "activee", json!({"app": "x", "titre": "Autre", "wid": "0x6"})));
        assert!(lu(&e)["focus"].is_null());
        // « fenêtre active : aucune » : ni titre ni appli.
        e.maj(&ev("fenetre", "activee", json!({})));
        assert!(lu(&e)["fenetre_active"].is_null());
        let faits = e.faits("08:00");
        assert!(faits.contains("GNOME") && faits.contains("- heure : 08:00"), "{faits}");
    }
}
