//! `ecran veille` — l'écran en ÉVÉNEMENTS, sans image (port de `ecran.py:cmd_veille` et de ses aides).
//!
//! ```text
//! ecran veille [N] [--src a,b] [--suivre [S]] [--json]     les N derniers événements (30), puis le suivi
//! ecran veille --etat [--json]                             l'état instantané (etat.json)
//! ecran veille --texte [--tout] [--json]                   la fenêtre active (ou tout l'écran) en lignes
//! ecran veille --carte [--fenetre MOTIF] [--suivre [S]] [--json]   ce qu'il y a sur l'écran et où ; puis les deltas
//! ecran veille --oeil [--json]                             la scène vue par Qwen (vLLM local)
//! ```
//!
//! Lecture seule : ni réservation ni cadre, permise sous STOP. Le journal (`veille.jsonl`) et l'état (`etat.json`)
//! sont lus dans le dossier d'état, comme avant ; `--texte`, `--carte` et `--oeil` interrogent le service. Les
//! sorties sont celles de l'ancien outil, ligne pour ligne. Deux élargissements : `--suivre` accepte jusqu'à 86 400 s
//! (l'ancien plafond de 600 refusait le `--suivre 3600` de plateau.sh) et `--src` retient aussi un type d'événement
//! (`focus`, `atspi/focus`), pas seulement une source.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::{client, identite};

const CONNUES: &str = "--carte --etat --fenetre --json --oeil --src --suivre --texte --tout";
/// `--suivre S` : l'ancien outil plafonnait à 600 ; une journée ici.
const SUIVRE_MAX: i64 = 86_400;

/// Une ligne sur la sortie standard. Un tube fermé (`ecran veille --etat | head -12`) n'est pas un échec : on
/// s'arrête sans bruit, comme l'ancien outil (SIGPIPE par défaut).
fn dire(s: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{s}").is_err() {
        std::process::exit(0);
    }
}

fn echec(m: impl AsRef<str>) -> i32 {
    eprintln!("✗ {}", m.as_ref());
    1
}

// ---------------------------------------------------------------------------------------------------------------
// Arguments

/// `ecran veille …` analysé (`ecran.py:cmd_veille`).
#[derive(Clone, Debug, PartialEq)]
pub struct Demande {
    pub n: usize,
    pub srcs: Option<Vec<String>>,
    pub suivre: Option<u64>,
    pub json: bool,
    pub motif: String,
    pub mode: Mode,
    pub tout: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Evenements,
    Carte,
    Etat,
    Texte,
    Oeil,
}

/// Un entier borné, messages de `ecran.py:entier`.
fn entier(v: &str, nom: &str, mini: i64, maxi: i64) -> Result<i64, String> {
    let t = v.trim();
    let n = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16),
        None => t.parse::<i64>(),
    }
    .map_err(|_| format!("{nom} : un entier est attendu, reçu « {v} »"))?;
    if n < mini {
        return Err(format!("{nom} : minimum {mini}, reçu {n}"));
    }
    if n > maxi {
        return Err(format!("{nom} : maximum {maxi}, reçu {n}"));
    }
    Ok(n)
}

/// Analyse les arguments comme l'ancien outil ; `Err` = son message d'erreur (sans le `✗`), code 1.
pub fn analyser(args: &[String]) -> Result<Demande, String> {
    let (mut n, mut srcs, mut suivre, mut motif) = (30usize, None, None, String::new());
    let mut libres: Vec<&String> = vec![];
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--src" && i + 1 < args.len() {
            srcs = Some(args[i + 1].split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect());
            i += 2;
            continue;
        }
        if a == "--fenetre" && i + 1 < args.len() {
            motif = args[i + 1].clone();
            i += 2;
            continue;
        }
        if a == "--suivre" {
            suivre = Some(60);
            if let Some(s) = args.get(i + 1).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())) {
                suivre = Some(entier(s, "S", 1, SUIVRE_MAX)? as u64);
                i += 1;
            }
        } else if !matches!(a, "--json" | "--etat" | "--texte" | "--tout" | "--oeil" | "--carte") {
            if a.starts_with("--") {
                return Err(format!("option inconnue pour `veille` : {a}\n  connues : {CONNUES}"));
            }
            libres.push(&args[i]);
        }
        i += 1;
    }
    if let Some(l) = libres.first() {
        n = entier(l, "N", 1, 5000)? as usize;
    }
    let a = |o: &str| args.iter().any(|x| x == o);
    // L'ordre de l'ancien outil quand plusieurs modes sont donnés : carte, état, texte, œil.
    let mode = if a("--carte") {
        Mode::Carte
    } else if a("--etat") {
        Mode::Etat
    } else if a("--texte") {
        Mode::Texte
    } else if a("--oeil") {
        Mode::Oeil
    } else {
        Mode::Evenements
    };
    Ok(Demande { n, srcs, suivre, json: a("--json"), motif, mode, tout: a("--tout") })
}

/// `ecran veille …` : rend le code de sortie.
pub fn executer(args: &[String]) -> i32 {
    let d = match analyser(args) {
        Ok(d) => d,
        Err(m) => return echec(m),
    };
    match d.mode {
        Mode::Carte => carte(&d),
        Mode::Etat => etat(d.json),
        Mode::Texte => texte(d.json, d.tout),
        Mode::Oeil => oeil(d.json),
        Mode::Evenements => evenements(&d),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Aides de mise en forme (ce que Python écrivait avec `str()` et `json.dumps`)

/// `str(v)` de Python pour une valeur JSON : `None`, `True`, le nombre, la chaîne telle quelle.
fn py(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(Value::String(s)) => s.clone(),
        Some(autre) => dumps(autre),
    }
}

/// `v or ''` puis la chaîne : vide pour `null`, une chaîne vide ou une valeur absente.
fn ou_vide(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(autre) => dumps(autre),
    }
}

/// `v or '?'`.
fn ou(v: Option<&Value>, defaut: &str) -> String {
    let s = ou_vide(v);
    if s.is_empty() {
        defaut.to_string()
    } else {
        s
    }
}

/// Vrai au sens de Python (`if v:`).
fn vrai(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(true),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Les `n` premiers caractères (`s[:n]`) ; les `n` derniers (`s[-n:]`).
fn debut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn fin(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    c[c.len().saturating_sub(n)..].iter().collect()
}

struct FormatPython;

impl serde_json::ser::Formatter for FormatPython {
    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, premier: bool) -> std::io::Result<()> {
        if premier {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, premier: bool) -> std::io::Result<()> {
        if premier {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        w.write_all(b": ")
    }
}

/// `json.dumps(v, ensure_ascii=False)`.
fn dumps(v: &Value) -> String {
    use serde::Serialize;
    let mut sortie = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut sortie, FormatPython);
    if v.serialize(&mut ser).is_err() {
        return "null".into();
    }
    String::from_utf8(sortie).unwrap_or_else(|_| "null".into())
}

/// Les entrées d'un objet JSON DANS L'ORDRE du texte (serde_json trie les siennes) : les fenêtres dans l'ordre
/// d'ouverture, comme `dict.values()` le rendait.
#[derive(Debug, Default)]
struct Paires(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Paires {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Paires;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("un objet JSON ou null")
            }

            fn visit_unit<E>(self) -> Result<Paires, E> {
                Ok(Paires::default())
            }

            fn visit_none<E>(self) -> Result<Paires, E> {
                Ok(Paires::default())
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Paires, A::Error> {
                let mut v = vec![];
                while let Some((k, val)) = m.next_entry::<String, Value>()? {
                    v.push((k, val));
                }
                Ok(Paires(v))
            }
        }
        d.deserialize_any(V)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// --etat

#[derive(Debug, Default, Deserialize)]
struct Gpu {
    #[serde(default)]
    bande: Value,
    #[serde(default)]
    util: Value,
    #[serde(default)]
    mem: Value,
    #[serde(default)]
    procs: Paires,
}

#[derive(Debug, Default, Deserialize)]
struct EtatVeille {
    #[serde(default)]
    ts: Value,
    #[serde(default)]
    fenetre_active: Value,
    #[serde(default)]
    fenetres: Paires,
    #[serde(default)]
    focus: Value,
    #[serde(default)]
    ecran: Value,
    #[serde(default)]
    dessin: Paires,
    #[serde(default)]
    gpu: Option<Gpu>,
    #[serde(default)]
    audio: Paires,
    #[serde(default)]
    micro: Value,
    #[serde(default)]
    pilote: Value,
    #[serde(default)]
    pages: Paires,
    #[serde(default)]
    texte_recent: Value,
    #[serde(default)]
    scene: Value,
    #[serde(default)]
    derniers: Value,
}

/// `ecran veille --etat` : l'état instantané écrit par le service (`etat.json`), en quelques millisecondes.
fn etat(brut: bool) -> i32 {
    let chemin = identite::dossier_etat().join("etat.json");
    let contenu = match std::fs::read_to_string(&chemin) {
        Ok(c) => c,
        Err(e) => {
            return echec(format!(
                "pas d'état instantané ({} : {e}) — le service pilote-écran l'écrit : `ecran etat`",
                chemin.display()
            ))
        }
    };
    let d: EtatVeille = match serde_json::from_str(&contenu) {
        Ok(d) => d,
        Err(e) => {
            return echec(format!(
                "pas d'état instantané ({} illisible : {e}) — le service pilote-écran l'écrit : `ecran etat`",
                chemin.display()
            ))
        }
    };
    if brut {
        dire(contenu.trim_end());
        return 0;
    }
    for l in lignes_etat(&d) {
        dire(&l);
    }
    0
}

/// Les lignes de `ecran veille --etat` (`ecran.py:veille_etat`), une par élément du vecteur.
fn lignes_etat(d: &EtatVeille) -> Vec<String> {
    let mut l = vec![format!("état à {}", fin(&ou_vide(Some(&d.ts)), 8))];
    let fa = &d.fenetre_active;
    l.push(format!(
        "fenêtre active : {}",
        if vrai(Some(fa)) {
            format!(
                "{} « {} »{}",
                ou(fa.get("app"), "?"),
                ou_vide(fa.get("titre")),
                if vrai(fa.get("pid")) { format!(" (pid {})", py(fa.get("pid"))) } else { String::new() }
            )
        } else {
            "aucune".to_string()
        }
    ));
    if !d.fenetres.0.is_empty() {
        l.push(format!("fenêtres ouvertes : {}", d.fenetres.0.len()));
        for (_, v) in d.fenetres.0.iter().take(14) {
            l.push(format!(
                "  - {} « {} »{}",
                ou(v.get("app"), "?"),
                debut(&ou_vide(v.get("titre")), 50),
                if vrai(v.get("deduction")) { format!(" : {}", py(v.get("deduction"))) } else { String::new() }
            ));
        }
    }
    let f = &d.focus;
    if vrai(Some(f)) {
        l.push(format!(
            "focus : {} « {} » ({}) à {}",
            py(f.get("role")),
            py(f.get("nom")),
            py(f.get("app")),
            fin(&ou_vide(f.get("ts")), 8)
        ));
    }
    let e = &d.ecran;
    if vrai(Some(e)) {
        let fige = if vrai(e.get("fige_depuis_s")) {
            if vrai(e.get("suspect")) {
                format!(" — FIGÉ depuis {} s", py(e.get("fige_depuis_s")))
            } else {
                format!(" — immobile depuis {} s, rien ne se passe", py(e.get("fige_depuis_s")))
            }
        } else {
            String::new()
        };
        l.push(format!("écran : {} ({} %){fige}", py(e.get("etat")), py(e.get("pct"))));
    }
    if !d.dessin.0.is_empty() {
        let morceaux: Vec<String> = d
            .dessin
            .0
            .iter()
            .map(|(_, v)| {
                format!(
                    "{} « {} » {}",
                    ou(v.get("app"), "?"),
                    debut(&ou_vide(v.get("titre")), 30),
                    if v.get("etat").and_then(|x| x.as_str()) == Some("continu") {
                        format!("en continu {}/s", py(v.get("taux")))
                    } else {
                        "actif".to_string()
                    }
                )
            })
            .collect();
        l.push(format!("dessin : {}", morceaux.join(" ; ")));
    }
    if let Some(g) = &d.gpu {
        let procs: Vec<String> = g.procs.0.iter().map(|(_, v)| py(Some(v))).collect();
        l.push(format!(
            "GPU : {} {} %, {} Mo{}",
            py(Some(&g.bande)),
            py(Some(&g.util)),
            py(Some(&g.mem)),
            if procs.is_empty() {
                String::new()
            } else {
                format!(
                    " ; {} processus : {}",
                    procs.len(),
                    procs.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
                )
            }
        ));
    }
    let audio: Vec<String> = d.audio.0.iter().map(|(k, v)| format!("{k} {}", py(Some(v)))).collect();
    let micro: Vec<String> =
        d.micro.as_array().map(|a| a.iter().map(|x| py(Some(x))).collect()).unwrap_or_default();
    l.push(format!(
        "audio : {}{}",
        if audio.is_empty() { "silence".to_string() } else { audio.join(", ") },
        if micro.is_empty() { String::new() } else { format!(" ; micro : {}", micro.join(", ")) }
    ));
    let p = &d.pilote;
    l.push(format!(
        "pilote : {}{}",
        if vrai(p.get("stop")) { format!("STOP ({})", py(p.get("stop"))) } else { "pas de STOP".to_string() },
        if vrai(p.get("agent")) { format!(" ; réservé par {}", py(p.get("agent"))) } else { " ; écran libre".to_string() }
    ));
    if !d.pages.0.is_empty() {
        let pages: Vec<String> =
            d.pages.0.iter().map(|(k, v)| format!("{k} « {} »", debut(&ou_vide(Some(v)), 50))).collect();
        l.push(format!("pages : {}", pages.join(" ; ")));
    }
    let derniers = |v: &Value, n: usize| -> Vec<Value> {
        let a = v.as_array().cloned().unwrap_or_default();
        a[a.len().saturating_sub(n)..].to_vec()
    };
    for t in derniers(&d.texte_recent, 5) {
        let cite = if vrai(t.get("extrait")) { ou_vide(t.get("extrait")) } else { ou_vide(t.get("alerte")) };
        l.push(format!("  {} {} : « {} »", fin(&ou_vide(t.get("ts")), 8), py(t.get("app")), debut(&cite, 100)));
    }
    if vrai(Some(&d.scene)) {
        l.extend(lignes_scene(&d.scene, &format!("œil à {}", fin(&ou_vide(d.scene.get("ts")), 8))));
    }
    for ev in derniers(&d.derniers, 8) {
        l.push(format!(
            "  {}  {:<8} {}",
            fin(&ou_vide(ev.get("ts")), 8),
            ou_vide(ev.get("src")),
            ou_vide(ev.get("msg"))
        ));
    }
    l
}

/// `ecran.py:afficher_scene`.
fn lignes_scene(s: &Value, titre: &str) -> Vec<String> {
    let mut l = vec![format!(
        "{titre} ({}, {} ms, raison : {}) : {}",
        py(s.get("type")),
        py(s.get("duree_ms")),
        py(s.get("raison")),
        py(s.get("scene"))
    )];
    if vrai(s.get("evenement")) {
        l.push(format!("  évènement : {}", py(s.get("evenement"))));
    }
    if vrai(s.get("alerte")) {
        l.push(format!("  ALERTE : {}", py(s.get("alerte"))));
    }
    for e in s.get("elements").and_then(|x| x.as_array()).into_iter().flatten() {
        l.push(format!(
            "  - {} « {} » ({}){}",
            py(e.get("type")),
            py(e.get("libelle")),
            py(e.get("zone")),
            if vrai(e.get("etat")) { format!(" [{}]", py(e.get("etat"))) } else { String::new() }
        ));
    }
    if let Some(t) = s.get("texte_cle").and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
        l.push(format!("  textes clés : {}", t.iter().map(|x| py(Some(x))).collect::<Vec<_>>().join(" | ")));
    }
    l
}

// ---------------------------------------------------------------------------------------------------------------
// Les événements : le journal, puis le suivi

/// Une entrée de `--src` retient un événement par sa source, son type, ou `source/type`.
fn retenu(d: &Value, srcs: &Option<Vec<String>>) -> bool {
    let Some(srcs) = srcs.as_ref().filter(|s| !s.is_empty()) else {
        return true;
    };
    let t = |k: &str| d.get(k).and_then(|x| x.as_str()).unwrap_or("");
    let (src, ev) = (t("src"), t("ev"));
    srcs.iter().any(|f| {
        f == src || f == ev || f.split_once('/').map(|(s, e)| s == src && e == ev).unwrap_or(false)
    })
}

/// Une ligne du journal telle qu'elle s'affiche : `HH:MM:SS  source   message` (ou la ligne brute avec `--json`).
fn ligne_evenement(ligne: &str, srcs: &Option<Vec<String>>, brut: bool) -> Option<String> {
    let d: Value = serde_json::from_str(ligne).ok()?;
    if !retenu(&d, srcs) {
        return None;
    }
    Some(if brut {
        ligne.to_string()
    } else {
        format!("{}  {:<8} {}", fin(&ou_vide(d.get("ts")), 8), ou_vide(d.get("src")), ou_vide(d.get("msg")))
    })
}

/// Le service répond-il ? (L'ancien outil demandait à systemd l'état de `pilote-ecran-veille`.)
fn etat_du_service() -> &'static str {
    match identite::port_service() {
        Ok(p) => match client::obtenir(p, "/sante", Duration::from_secs(1)) {
            Ok(r) if r.code == 200 => "active",
            _ => "inactive",
        },
        Err(_) => "?",
    }
}

fn evenements(d: &Demande) -> i32 {
    let fichier = identite::dossier_etat().join("veille.jsonl");
    let service = etat_du_service();
    let Ok(contenu) = std::fs::read_to_string(&fichier) else {
        return echec(format!(
            "pas de veille ({} absent) ; service : {service} — le service pilote-écran écrit ce journal : `ecran etat`",
            fichier.display()
        ));
    };
    let lignes: Vec<&str> = contenu.lines().collect();
    let retenues: Vec<String> = lignes.iter().filter_map(|l| ligne_evenement(l, &d.srcs, d.json)).collect();
    dire(&format!(
        "service : {service} · {} événements{} · {}",
        lignes.len(),
        if d.srcs.is_some() { format!(" ({} retenus)", retenues.len()) } else { String::new() },
        fichier.display()
    ));
    for l in &retenues[retenues.len().saturating_sub(d.n)..] {
        dire(l);
    }
    let Some(duree) = d.suivre else {
        return 0;
    };
    dire(&format!("… suivi pendant {duree} s"));
    suivre_journal(&fichier, contenu.len() as u64, Duration::from_secs(duree), |l| {
        if let Some(l) = ligne_evenement(l, &d.srcs, d.json) {
            dire(&l);
        }
    });
    0
}

/// Suit le journal par sa taille, toutes les 0,5 s ; une rotation (le fichier a rétréci) repart du début.
fn suivre_journal(fichier: &Path, depart: u64, duree: Duration, mut montrer: impl FnMut(&str)) {
    let mut pos = depart;
    let debut = Instant::now();
    let mut reste = String::new();
    while debut.elapsed() < duree {
        std::thread::sleep(Duration::from_millis(500).min(duree.saturating_sub(debut.elapsed())));
        let Ok(taille) = std::fs::metadata(fichier).map(|m| m.len()) else {
            continue;
        };
        if taille < pos {
            pos = 0;
            reste.clear();
        }
        if taille <= pos {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(fichier) else {
            continue;
        };
        use std::io::Seek;
        if f.seek(std::io::SeekFrom::Start(pos)).is_err() {
            continue;
        }
        let mut nouveau = vec![];
        if f.read_to_end(&mut nouveau).is_err() {
            continue;
        }
        pos += nouveau.len() as u64;
        reste.push_str(&String::from_utf8_lossy(&nouveau));
        // Seulement les lignes complètes : une ligne en cours d'écriture attend le prochain tour.
        while let Some(i) = reste.find('\n') {
            let ligne: String = reste.drain(..=i).collect();
            montrer(ligne.trim_end());
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// --texte, --oeil

fn port() -> Result<u16, i32> {
    identite::port_service().map_err(echec)
}

fn injoignable(port: u16, m: &str) -> i32 {
    echec(format!("pont veille injoignable (127.0.0.1:{port}) : {m}"))
}

/// La réponse JSON d'une route du service (le corps brut pour `--json`, la valeur pour l'affichage).
fn lire_json(r: Result<client::Reponse, String>, port: u16) -> Result<(u16, String, Value), i32> {
    let r = r.map_err(|m| injoignable(port, &m))?;
    let corps = String::from_utf8_lossy(&r.corps).to_string();
    let v = serde_json::from_str(&corps)
        .map_err(|e| injoignable(port, &format!("réponse illisible (HTTP {}) : {e}", r.code)))?;
    Ok((r.code, corps, v))
}

/// `ecran veille --texte [--tout]` : la fenêtre active (ou tout l'écran) en lignes, lue dans le service.
fn texte(brut: bool, tout: bool) -> i32 {
    let port = match port() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let chemin = if tout { "/veille/texte?tout=1" } else { "/veille/texte" };
    let (_, corps, d) = match lire_json(client::obtenir(port, chemin, Duration::from_secs(20)), port) {
        Ok(x) => x,
        Err(c) => return c,
    };
    if brut {
        dire(corps.trim_end());
        return 0;
    }
    if vrai(d.get("erreur")) {
        return echec(py(d.get("erreur")));
    }
    let numerotees = |l: Option<&Value>| {
        for (i, ligne) in l.and_then(|x| x.as_array()).into_iter().flatten().enumerate() {
            dire(&format!("{:>3} {}", i + 1, py(Some(ligne))));
        }
    };
    if tout {
        dire(&format!(
            "écran en mode texte à {} — fenêtre active « {} »",
            fin(&ou_vide(d.get("ts")), 8),
            py(d.get("fenetre_active"))
        ));
        for f in d.get("fenetres").and_then(|x| x.as_array()).into_iter().flatten() {
            dire(&format!(
                "\n== {} « {} »{} : {} éléments{}",
                py(f.get("app")),
                py(f.get("titre")),
                if vrai(f.get("active")) { " (active)" } else { "" },
                py(f.get("elements")),
                if vrai(f.get("elements")) { "" } else { " — pas d'arbre" }
            ));
            numerotees(f.get("lignes"));
        }
        return 0;
    }
    dire(&format!(
        "fenêtre « {} » (pid {}) : {} éléments AT-SPI{}",
        py(d.get("fenetre")),
        py(d.get("pid")),
        py(d.get("elements")),
        if vrai(d.get("elements")) {
            ""
        } else {
            " — pas d'arbre : `ecran regard` lit aussi une fenêtre muette (texte lu sur l'image)"
        }
    ));
    numerotees(d.get("lignes"));
    0
}

/// `ecran veille --oeil` : l'anti-graphique, à la demande — Qwen vision (vLLM local) rend l'écran en scène.
fn oeil(brut: bool) -> i32 {
    let port = match port() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let chemin = client::requete("/veille/oeil", &[("raison", "demande ecran veille")]);
    let (_, corps, d) = match lire_json(client::poster(port, &chemin, b"{}", Duration::from_secs(90)), port) {
        Ok(x) => x,
        Err(c) => return c,
    };
    if brut {
        dire(corps.trim_end());
        return 0;
    }
    if vrai(d.get("erreur")) {
        let e = py(d.get("erreur"));
        let suite = if e.contains("injoignable") { " — moteur : `systemctl --user start vllm.service`" } else { "" };
        return echec(format!("{e}{suite}"));
    }
    for l in lignes_scene(&d, "œil") {
        dire(&l);
    }
    0
}

// ---------------------------------------------------------------------------------------------------------------
// --carte

/// Le décalage de l'heure locale, en secondes (`date +%z`, une fois : la commande n'a ni libc ni base de fuseaux).
fn decalage_local() -> i64 {
    let s = std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let signe = if s.starts_with('-') { -1 } else { 1 };
    let h: i64 = s.get(1..3).and_then(|x| x.parse().ok()).unwrap_or(0);
    let m: i64 = s.get(3..5).and_then(|x| x.parse().ok()).unwrap_or(0);
    signe * (h * 3600 + m * 60)
}

/// L'instantané porte une heure texte, les deltas un horodatage Unix (`ecran.py:heure_carte`).
fn heure_carte(ts: Option<&Value>, decalage: i64) -> String {
    match ts.and_then(|t| t.as_f64()) {
        Some(t) if t.is_finite() => {
            let s = (t as i64 + decalage).rem_euclid(86_400);
            format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
        }
        _ => fin(&ou_vide(ts), 8),
    }
}

/// `ecran.py:ligne_element_carte`.
fn ligne_element_carte(e: &Value) -> String {
    let mut l = String::new();
    if vrai(e.get("id")) {
        l.push_str(&format!("id:{} ", py(e.get("id"))));
    }
    l.push_str(&format!(
        "[{},{} {}×{}] {}",
        py(e.get("x")),
        py(e.get("y")),
        py(e.get("w")),
        py(e.get("h")),
        py(e.get("role"))
    ));
    if vrai(e.get("nom")) {
        l.push_str(&format!(" « {} »", py(e.get("nom"))));
    }
    if vrai(e.get("texte")) {
        l.push_str(&format!(" = {}", py(e.get("texte"))));
    }
    if let Some(etats) = e.get("etats").and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
        l.push_str(&format!(" [{}]", etats.iter().map(|x| py(Some(x))).collect::<Vec<_>>().join(", ")));
    }
    if e.get("identite").and_then(|x| x.as_str()) == Some("estimee") {
        l.push_str(" [identité estimée]");
    }
    l
}

/// `ecran.py:qualite_carte`.
fn qualite_carte(f: &Value) -> String {
    let libelle = |e: &str| -> String {
        match e {
            "observe" => "observée",
            "perime" => "périmée",
            "a_relire" => "à relire",
            "indisponible" => "indisponible",
            "partielle" => "partielle",
            "declaration" => "déclaration",
            autre => autre,
        }
        .to_string()
    };
    let (fraicheur, couverture) = (f.get("fraicheur"), f.get("couverture"));
    let etat = if vrai(f.get("perime")) {
        Some("perime".to_string())
    } else {
        fraicheur.and_then(|x| x.get("etat")).filter(|e| vrai(Some(e))).map(|e| py(Some(e)))
    };
    let mut parties = vec![];
    if let Some(e) = etat {
        let mut t = format!("fraîcheur : {}", libelle(&e));
        if f.get("age_ms").map(|a| !a.is_null()).unwrap_or(false) {
            t.push_str(&format!(" (âge {} ms)", py(f.get("age_ms"))));
        }
        parties.push(t);
    }
    if let Some(c) = couverture.filter(|c| vrai(Some(c))) {
        let e = c.get("etat").map(|e| py(Some(e))).unwrap_or_else(|| "inconnue".to_string());
        let mut t = format!("couverture : {}", libelle(&e));
        if vrai(c.get("raison")) {
            t.push_str(&format!(" — {}", py(c.get("raison"))));
        }
        if vrai(c.get("tronquee")) {
            t.push_str(" (tronquée)");
        }
        parties.push(t);
    }
    parties.join(" ; ")
}

/// `ecran.py:afficher_carte` : les lignes de l'instantané.
fn lignes_carte(d: &Value, lecture_ms: Option<u128>, decalage: i64) -> Vec<String> {
    let vide = vec![];
    let fen = d.get("fenetres").and_then(|x| x.as_array()).unwrap_or(&vide);
    let mut tete = format!(
        "carte à {} — {} fenêtre{}",
        heure_carte(d.get("ts"), decalage),
        fen.len(),
        if fen.len() > 1 { "s" } else { "" }
    );
    if let Some(ms) = lecture_ms {
        tete.push_str(&format!(", lue en {ms} ms"));
    }
    if d.get("revision").is_some() {
        tete.push_str(&format!(" — révision {}", py(d.get("revision"))));
    }
    if vrai(d.get("resynchronise")) {
        tete.push_str(" — resynchronisée");
    }
    if vrai(d.get("a_rafraichir")) {
        tete.push_str(&format!(" ({} en attente de relecture)", py(d.get("a_rafraichir"))));
    }
    let mut l = vec![tete];
    for f in fen {
        let pos = if vrai(f.get("l")) {
            format!("[{},{} {}×{}]", py(f.get("x")), py(f.get("y")), py(f.get("l")), py(f.get("h")))
        } else {
            "[position inconnue]".to_string()
        };
        l.push(format!(
            "\n== {} « {} » {pos}{} — {} — relue {} en {} ms{}",
            ou(f.get("app"), "?"),
            py(f.get("titre")),
            if vrai(f.get("active")) { " (active)" } else { "" },
            ou_vide(f.get("deduction").and_then(|x| x.get("resume"))),
            py(f.get("ts")),
            py(f.get("lecture_ms")),
            if vrai(f.get("source")) { format!(" par {}", py(f.get("source"))) } else { String::new() }
        ));
        let q = qualite_carte(f);
        if !q.is_empty() {
            l.push(format!("  {q}"));
        }
        if let Some(a) = f.get("annonce").filter(|a| vrai(Some(a))) {
            let lignes: Vec<String> = a
                .get("lignes")
                .and_then(|x| x.as_array())
                .map(|x| x.iter().filter(|s| vrai(Some(s))).map(|s| py(Some(s))).collect())
                .unwrap_or_default();
            // Le service date l'annonce par `recue_a` (horodatage Unix) ; l'ancienne veille par `ts` (texte).
            let quand = match a.get("ts").filter(|t| vrai(Some(t))) {
                Some(t) => py(Some(t)),
                None => heure_carte(a.get("recue_a"), decalage),
            };
            l.push(format!(
                "  déclare ({quand}) : {}{}",
                lignes.join(" | "),
                if vrai(a.get("etat")) {
                    format!("  — état : {}", a.get("etat").map(dumps).unwrap_or_default())
                } else {
                    String::new()
                }
            ));
        }
        for e in f.get("elements").and_then(|x| x.as_array()).into_iter().flatten() {
            l.push(format!("  {}", ligne_element_carte(e)));
        }
    }
    l
}

/// `ecran.py:afficher_changement_carte` : les lignes d'un delta.
fn lignes_changement(d: &Value, decalage: i64) -> Vec<String> {
    let prefixe = format!("{} révision {}", heure_carte(d.get("ts"), decalage), py(d.get("revision")));
    match d.get("type").and_then(|x| x.as_str()) {
        Some("fermeture") => vec![format!("{prefixe} — fenêtre {} fermée", py(d.get("wid")))],
        Some("contexte") => vec![format!(
            "{prefixe} — contexte : {}",
            d.get("contexte").map(dumps).unwrap_or_else(|| "{}".into())
        )],
        _ => {
            let nul = Value::Null;
            let f = d.get("fenetre").unwrap_or(&nul);
            let mut l = vec![format!("{prefixe} — fenêtre {} « {} »", py(d.get("wid")), ou_vide(f.get("titre")))];
            let q = qualite_carte(f);
            if !q.is_empty() {
                l.push(format!("  {q}"));
            }
            for (cle, marque) in [("ajoutes", "+"), ("modifies", "~")] {
                for e in d.get(cle).and_then(|x| x.as_array()).into_iter().flatten() {
                    l.push(format!("  {marque} {}", ligne_element_carte(e)));
                }
            }
            for id in d.get("retires").and_then(|x| x.as_array()).into_iter().flatten() {
                l.push(format!("  − id:{}", py(Some(id))));
            }
            l
        }
    }
}

/// `ecran veille --carte [--fenetre MOTIF] [--suivre [S]]`.
fn carte(d: &Demande) -> i32 {
    let port = match port() {
        Ok(p) => p,
        Err(c) => return c,
    };
    if let Some(duree) = d.suivre {
        return suivre_carte(port, d.json, &d.motif, duree);
    }
    let t0 = Instant::now();
    let chemin = client::requete("/carte", &[("fenetre", d.motif.as_str())]);
    let (_, corps, v) = match lire_json(client::obtenir(port, &chemin, Duration::from_secs(8)), port) {
        Ok(x) => x,
        Err(c) => return c,
    };
    if d.json {
        dire(corps.trim_end());
        return 0;
    }
    for l in lignes_carte(&v, Some(t0.elapsed().as_millis()), decalage_local()) {
        dire(&l);
    }
    0
}

/// Un événement SSE complet : (nom, données).
type Sse = (String, String);

/// Découpe un flux SSE en événements au fil des lignes ; une ligne vide clôt l'événement.
#[derive(Default)]
struct LecteurSse {
    evenement: String,
    donnees: Vec<String>,
}

impl LecteurSse {
    fn ligne(&mut self, ligne: &str) -> Option<Sse> {
        let ligne = ligne.trim_end_matches(['\r', '\n']);
        if ligne.is_empty() {
            let nom = std::mem::take(&mut self.evenement);
            let donnees = std::mem::take(&mut self.donnees);
            if donnees.is_empty() {
                return None;
            }
            return Some((if nom.is_empty() { "message".into() } else { nom }, donnees.join("\n")));
        }
        if let Some(v) = ligne.strip_prefix("event:") {
            self.evenement = v.trim_start_matches(' ').to_string();
        } else if let Some(v) = ligne.strip_prefix("data:") {
            self.donnees.push(v.trim_start_matches(' ').to_string());
        }
        None
    }
}

/// Lit le corps d'une réponse HTTP au fil de l'eau (découpage « chunked » compris) et rend ses lignes une à une.
fn lire_flux(port: u16, chemin: &str, delai_lecture: Duration, mut sur_ligne: impl FnMut(&str)) -> Result<(), String> {
    let adresse = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut flux = TcpStream::connect_timeout(&adresse, Duration::from_secs(1))
        .map_err(|e| format!("service injoignable sur 127.0.0.1:{port} ({e})"))?;
    flux.set_read_timeout(Some(delai_lecture)).map_err(|e| e.to_string())?;
    flux.set_write_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    let tete = format!(
        "GET {chemin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\nConnection: close\r\n\
         User-Agent: ecran\r\n\r\n"
    );
    flux.write_all(tete.as_bytes()).map_err(|e| format!("envoi au service impossible ({e})"))?;
    let mut lecteur = BufReader::new(flux);
    let mut ligne = String::new();
    lecteur.read_line(&mut ligne).map_err(|e| e.to_string())?;
    let code = ligne.split_whitespace().nth(1).and_then(|c| c.parse::<u16>().ok()).unwrap_or(0);
    let mut decoupe = false;
    loop {
        ligne.clear();
        if lecteur.read_line(&mut ligne).map_err(|e| e.to_string())? == 0 {
            return Err("réponse HTTP sans corps".into());
        }
        let l = ligne.trim_end().to_ascii_lowercase();
        if l.is_empty() {
            break;
        }
        if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            decoupe = true;
        }
    }
    if code != 200 {
        return Err(format!("HTTP {code}"));
    }
    let mut reste = String::new();
    let mut donner = |octets: &[u8]| {
        reste.push_str(&String::from_utf8_lossy(octets));
        while let Some(i) = reste.find('\n') {
            let l: String = reste.drain(..=i).collect();
            sur_ligne(&l);
        }
    };
    if !decoupe {
        let mut tampon = [0u8; 8192];
        loop {
            match lecteur.read(&mut tampon) {
                Ok(0) => return Ok(()),
                Ok(n) => donner(&tampon[..n]),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    loop {
        ligne.clear();
        if lecteur.read_line(&mut ligne).map_err(|e| e.to_string())? == 0 {
            return Ok(());
        }
        let taille_txt = ligne.trim().split(';').next().unwrap_or("").to_string();
        if taille_txt.is_empty() {
            continue;
        }
        let taille = usize::from_str_radix(&taille_txt, 16)
            .map_err(|_| format!("taille de morceau illisible : « {taille_txt} »"))?;
        if taille == 0 {
            return Ok(());
        }
        let mut morceau = vec![0u8; taille];
        lecteur.read_exact(&mut morceau).map_err(|e| e.to_string())?;
        donner(&morceau);
    }
}

/// `ecran veille --carte --suivre S` : l'instantané, puis les deltas ; `--json` = un événement par ligne.
fn suivre_carte(port: u16, brut: bool, motif: &str, duree: u64) -> i32 {
    let duree_s = duree.to_string();
    let chemin = client::requete("/carte/flux", &[("fenetre", motif), ("duree", duree_s.as_str())]);
    let decalage = decalage_local();
    let mut sse = LecteurSse::default();
    let mut erreur: Option<String> = None;
    let r = lire_flux(port, &chemin, Duration::from_secs(8), |ligne| {
        let Some((nom, donnees)) = sse.ligne(ligne) else { return };
        if nom != "instantane" && nom != "changement" {
            return;
        }
        match serde_json::from_str::<Value>(&donnees) {
            Ok(Value::Object(mut d)) => {
                if brut {
                    // `{"evenement": …, **d}` : l'événement d'abord, puis les champs du service.
                    d.insert("evenement".into(), Value::String(nom));
                    dire(&dumps(&Value::Object(d)));
                } else {
                    let d = Value::Object(d);
                    let lignes = if nom == "instantane" {
                        lignes_carte(&d, None, decalage)
                    } else {
                        lignes_changement(&d, decalage)
                    };
                    for l in lignes {
                        dire(&l);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => erreur = Some(e.to_string()),
        }
    });
    match r.err().or(erreur) {
        None => 0,
        Some(e) => echec(format!(
            "flux de la carte interrompu : {e} — relance --carte --suivre pour te resynchroniser"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn a(s: &[&str]) -> Result<Demande, String> {
        analyser(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn arguments_comme_l_ancien_outil() {
        let d = a(&[]).expect("sans argument");
        assert_eq!((d.n, d.mode, d.suivre, d.json), (30, Mode::Evenements, None, false));
        let d = a(&["12", "--src", "gpu, ecran,", "--json"]).expect("N et sources");
        assert_eq!((d.n, d.srcs, d.json), (12, Some(vec!["gpu".to_string(), "ecran".to_string()]), true));
        assert_eq!(a(&["--suivre"]).expect("suivre").suivre, Some(60));
        assert_eq!(a(&["--suivre", "5"]).expect("suivre 5").suivre, Some(5));
        // `--suivre N` où N n'est pas un nombre : N est le compte d'événements (comme avant).
        assert!(a(&["--suivre", "douze"]).is_err());
        // plateau.sh : `--suivre 3600`, refusé par l'ancien outil (maximum 600).
        let p = a(&["--suivre", "3600", "--src", "fenetre,focus,pilote,proc"]).expect("plateau.sh");
        assert_eq!(p.suivre, Some(3600));
        assert_eq!(a(&["--etat"]).expect("etat").mode, Mode::Etat);
        assert_eq!(a(&["--texte", "--tout"]).map(|d| (d.mode, d.tout)), Ok((Mode::Texte, true)));
        assert_eq!(a(&["--oeil"]).expect("oeil").mode, Mode::Oeil);
        let c = a(&["--carte", "--fenetre", "Témoin", "--suivre", "30", "--json"]).expect("carte");
        assert_eq!((c.mode, c.motif.as_str(), c.suivre, c.json), (Mode::Carte, "Témoin", Some(30), true));
        // Plusieurs modes : la carte l'emporte, puis l'état, comme dans l'ancien outil.
        assert_eq!(a(&["--etat", "--carte"]).expect("deux modes").mode, Mode::Carte);
        // Les messages d'erreur de l'ancien outil, mot pour mot.
        assert_eq!(
            a(&["--zoom"]),
            Err("option inconnue pour `veille` : --zoom\n  connues : --carte --etat --fenetre --json --oeil --src --suivre --texte --tout".into())
        );
        assert_eq!(a(&["--src"]).map(|_| ()), Err(format!("option inconnue pour `veille` : --src\n  connues : {CONNUES}")));
        assert_eq!(a(&["0"]), Err("N : minimum 1, reçu 0".into()));
        assert_eq!(a(&["9000"]), Err("N : maximum 5000, reçu 9000".into()));
        assert_eq!(a(&["trente"]), Err("N : un entier est attendu, reçu « trente »".into()));
        assert_eq!(a(&["--suivre", "0"]), Err("S : minimum 1, reçu 0".into()));
        assert_eq!(a(&["--suivre", "99999"]), Err("S : maximum 86400, reçu 99999".into()));
    }

    #[test]
    fn ligne_d_evenement_et_filtre() {
        let l = r#"{"ts": "2026-11-12 08:01:34", "src": "ecran", "ev": "etat", "msg": "écran : calme (0 % de la surface change)", "pct": 0.0}"#;
        assert_eq!(
            ligne_evenement(l, &None, false).as_deref(),
            Some("08:01:34  ecran    écran : calme (0 % de la surface change)")
        );
        assert_eq!(ligne_evenement(l, &None, true).as_deref(), Some(l), "--json : la ligne du journal, intacte");
        let f = |s: &str| Some(s.split(',').map(String::from).collect::<Vec<_>>());
        assert!(ligne_evenement(l, &f("gpu,ecran"), false).is_some());
        assert!(ligne_evenement(l, &f("gpu"), false).is_none());
        assert!(ligne_evenement(l, &f("etat"), false).is_some(), "par type d'événement");
        assert!(ligne_evenement(l, &f("ecran/etat"), false).is_some());
        assert!(ligne_evenement(l, &f("ecran/fige"), false).is_none());
        assert!(ligne_evenement("pas du json", &None, false).is_none());
        // Une source longue ne casse pas la colonne.
        let l = r#"{"ts": "2026-11-12 08:01:34", "src": "devtools", "ev": "page", "msg": "m"}"#;
        assert_eq!(ligne_evenement(l, &None, false).as_deref(), Some("08:01:34  devtools m"));
    }

    /// La sortie de `ecran veille --etat` (contrat F10) : les lignes attendues sont celles que l'ancien
    /// `ecran.py:veille_etat` (recopié tel quel dans `tests/banc/outils/reference_veille.py`) a rendues le 12/11 pour
    /// ces mêmes JSON ; les scénarios de banc refont la comparaison à l'octet près sur un état vivant.
    #[test]
    fn etat_comme_l_ancien_outil() {
        let json = r#"{"fenetre_active": {"app": "firefox", "titre": "GIE — connecté", "pid": 12, "wid": "0x1"},
            "fenetres": {"0x9": {"app": "Tk", "titre": "TPE simulé", "pid": 7, "deduction": "déclare : 12,50 EUR"},
                         "0x1": {"app": "firefox", "titre": "GIE — connecté", "pid": 12}},
            "focus": {"app": "Firefox", "role": "entry", "nom": "Rechercher", "ts": "2026-11-12 08:00:03"},
            "pages": {"Firefox": "Portail professionnel"},
            "texte_recent": [{"ts": "2026-11-12 08:00:04", "app": "Terminal", "extrait": "Ran 131 tests"},
                             {"ts": "2026-11-12 08:00:05", "app": "zenity", "alerte": "Enregistrer ?"}],
            "gpu": {"bande": "saturé", "util": 93, "mem": 2000, "procs": {"5": "jeu-exemple", "3": "Xorg"}},
            "audio": {"Firefox": "joue"}, "micro": ["Zoom"],
            "pilote": {"stop": "[vigie] clic", "agent": "claude"},
            "ecran": {"etat": "vidéo", "pct": 66.0, "fige_depuis_s": 30, "suspect": true},
            "scene": null,
            "dessin": {"0x1": {"app": "firefox", "titre": "GIE — connecté", "etat": "continu", "taux": 60, "ts": "t"},
                       "0x9": {"app": "Tk", "titre": "TPE simulé", "etat": "actif", "taux": null, "ts": "t"}},
            "derniers": [{"ts": "2026-11-12 08:00:06", "src": "gpu", "msg": "GPU : saturé (93 %, 2000 Mo)"},
                         {"ts": "2026-11-12 08:00:07", "src": "fenetre", "msg": "titre : firefox « GIE — connecté »"}],
            "ts": "2026-11-12 08:00:08"}"#;
        let d: EtatVeille = serde_json::from_str(json).expect("etat.json");
        assert_eq!(
            lignes_etat(&d),
            vec![
                "état à 08:00:08",
                "fenêtre active : firefox « GIE — connecté » (pid 12)",
                "fenêtres ouvertes : 2",
                "  - Tk « TPE simulé » : déclare : 12,50 EUR",
                "  - firefox « GIE — connecté »",
                "focus : entry « Rechercher » (Firefox) à 08:00:03",
                "écran : vidéo (66.0 %) — FIGÉ depuis 30 s",
                "dessin : firefox « GIE — connecté » en continu 60/s ; Tk « TPE simulé » actif",
                "GPU : saturé 93 %, 2000 Mo ; 2 processus : jeu-exemple, Xorg",
                "audio : Firefox joue ; micro : Zoom",
                "pilote : STOP ([vigie] clic) ; réservé par claude",
                "pages : Firefox « Portail professionnel »",
                "  08:00:04 Terminal : « Ran 131 tests »",
                "  08:00:05 zenity : « Enregistrer ? »",
                "  08:00:06  gpu      GPU : saturé (93 %, 2000 Mo)",
                "  08:00:07  fenetre  titre : firefox « GIE — connecté »",
            ]
        );
        // Un état presque vide (le service vient de démarrer).
        let vide: EtatVeille = serde_json::from_str(
            r#"{"fenetre_active": null, "fenetres": {}, "focus": null, "pages": {}, "texte_recent": [], "gpu": null,
                "audio": {}, "micro": [], "pilote": {"stop": null, "agent": null}, "ecran": null, "scene": null,
                "dessin": {}, "derniers": [], "ts": "2026-11-12 08:01:33"}"#,
        )
        .expect("état vide");
        assert_eq!(
            lignes_etat(&vide),
            vec!["état à 08:01:33", "fenêtre active : aucune", "audio : silence", "pilote : pas de STOP ; écran libre"]
        );
        let immobile: EtatVeille =
            serde_json::from_str(r#"{"ecran": {"etat": "calme", "pct": 0.0, "fige_depuis_s": 31, "suspect": false}}"#)
                .expect("immobile");
        assert!(lignes_etat(&immobile).contains(&"écran : calme (0.0 %) — immobile depuis 31 s, rien ne se passe".to_string()));
    }

    /// Lignes attendues relevées de la même façon (`reference_veille.py scene`, 12/11).
    #[test]
    fn scene_de_l_oeil() {
        let s = json!({"scene": "Un terminal affiche des tests", "type": "terminal", "duree_ms": 2100, "raison": "demande",
                       "elements": [{"type": "texte", "libelle": "Ran 16 tests", "zone": "bas", "etat": null},
                                    {"type": "bouton", "libelle": "OK", "zone": "centre", "etat": "actif"}],
                       "evenement": "tests terminés", "alerte": null, "texte_cle": ["OK"]});
        assert_eq!(
            lignes_scene(&s, "œil"),
            vec![
                "œil (terminal, 2100 ms, raison : demande) : Un terminal affiche des tests",
                "  évènement : tests terminés",
                "  - texte « Ran 16 tests » (bas)",
                "  - bouton « OK » (centre) [actif]",
                "  textes clés : OK",
            ]
        );
    }

    /// Lignes attendues relevées de la même façon (`reference_veille.py carte | changement`, 12/11).
    #[test]
    fn carte_et_deltas_comme_l_ancien_outil() {
        let d = json!({"ts": 1794470400.0, "revision": 42, "a_rafraichir": 0, "fenetres": [
            {"app": "temoin.py", "titre": "Témoin 103", "x": 200, "y": 150, "l": 640, "h": 320, "active": true,
             "deduction": {"resume": "application, 2 éléments, boutons : Valider"}, "ts": "08:00:00", "lecture_ms": 12,
             "source": "atspi", "perime": false, "fraicheur": {"etat": "observe"}, "age_ms": 250,
             "couverture": {"etat": "partielle", "raison": "éléments exposés", "tronquee": false},
             "elements": [{"id": "e5", "x": 216, "y": 200, "w": 608, "h": 34, "role": "champ", "nom": "Nom",
                           "texte": "DUPONT", "etats": ["focus", "éditable"], "identite": "native"},
                          {"id": "e6", "x": 216, "y": 300, "w": 608, "h": 34, "role": "bouton", "nom": "Valider",
                           "etats": [], "identite": "estimee"}]},
            {"app": "Tk", "titre": "TPE", "x": null, "y": null, "l": null, "h": null, "active": false,
             "deduction": {"resume": "application maison"}, "ts": null, "lecture_ms": 0,
             "annonce": {"lignes": ["12,50 EUR", "", "Insérez la carte"], "etat": {"etape": "attente"}, "ts": "08:00:01"},
             "elements": []}]});
        let l = lignes_carte(&d, Some(3), 3600);
        assert_eq!(l[0], format!("carte à {} — 2 fenêtres, lue en 3 ms — révision 42", heure_carte(d.get("ts"), 3600)));
        assert_eq!(
            l[1],
            "\n== temoin.py « Témoin 103 » [200,150 640×320] (active) — application, 2 éléments, boutons : Valider — \
             relue 08:00:00 en 12 ms par atspi"
        );
        assert_eq!(l[2], "  fraîcheur : observée (âge 250 ms) ; couverture : partielle — éléments exposés");
        assert_eq!(l[3], "  id:e5 [216,200 608×34] champ « Nom » = DUPONT [focus, éditable]");
        assert_eq!(l[4], "  id:e6 [216,300 608×34] bouton « Valider » [identité estimée]");
        assert_eq!(l[5], "\n== Tk « TPE » [position inconnue] — application maison — relue None en 0 ms");
        assert_eq!(l[6], "  déclare (08:00:01) : 12,50 EUR | Insérez la carte  — état : {\"etape\": \"attente\"}");
        assert_eq!(heure_carte(Some(&json!(3661.0)), 0), "01:01:01");
        assert_eq!(heure_carte(Some(&json!("2026-11-12 08:00:00")), 0), "08:00:00");
        // Les deltas du flux.
        let ferme = json!({"type": "fermeture", "ts": 3661.0, "revision": 43, "wid": "0x7"});
        assert_eq!(lignes_changement(&ferme, 0), vec!["01:01:01 révision 43 — fenêtre 0x7 fermée"]);
        let contexte = json!({"type": "contexte", "ts": 3661.0, "revision": 44, "contexte": {"fenetre_active": "0x7"}});
        assert_eq!(
            lignes_changement(&contexte, 0),
            vec!["01:01:01 révision 44 — contexte : {\"fenetre_active\": \"0x7\"}"]
        );
        let delta = json!({"type": "fenetre", "ts": 3661.0, "revision": 45, "wid": "0x7", "fenetre": {"titre": "Témoin"},
                           "ajoutes": [{"id": "e9", "x": 1, "y": 2, "w": 3, "h": 4, "role": "texte", "nom": "ok"}],
                           "modifies": [], "retires": ["e5"]});
        assert_eq!(
            lignes_changement(&delta, 0),
            vec!["01:01:01 révision 45 — fenêtre 0x7 « Témoin »", "  + id:e9 [1,2 3×4] texte « ok »", "  − id:e5"]
        );
    }

    #[test]
    fn flux_sse_decoupe_en_evenements() {
        let mut s = LecteurSse::default();
        assert_eq!(s.ligne(": ping\n"), None);
        assert_eq!(s.ligne("\n"), None, "un commentaire seul n'est pas un événement");
        assert_eq!(s.ligne("event: instantane\r\n"), None);
        assert_eq!(s.ligne("data: {\"a\": 1}\n"), None);
        assert_eq!(s.ligne("\n"), Some(("instantane".to_string(), "{\"a\": 1}".to_string())));
        assert_eq!(s.ligne("data: x\n"), None);
        assert_eq!(s.ligne("data: y\n"), None);
        assert_eq!(s.ligne("\n"), Some(("message".to_string(), "x\ny".to_string())));
    }

    #[test]
    fn suivi_du_journal_et_rotation() {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let f = d.path().join("veille.jsonl");
        std::fs::write(&f, "ancienne\n").expect("journal");
        let ecrivain = {
            let f = f.clone();
            std::thread::spawn(move || {
                use std::io::Write;
                std::thread::sleep(Duration::from_millis(200));
                let mut o = std::fs::OpenOptions::new().append(true).open(&f).expect("ajout");
                o.write_all(b"un\ndeux\nincompl").expect("deux lignes et demie");
                std::thread::sleep(Duration::from_millis(700));
                o.write_all(b"ete\n").expect("fin de ligne");
                std::thread::sleep(Duration::from_millis(600));
                // Rotation : le fichier rétrécit, on repart de son début.
                std::fs::write(&f, "apres\n").expect("rotation");
            })
        };
        let mut vues = vec![];
        suivre_journal(&f, 9, Duration::from_millis(3600), |l| vues.push(l.to_string()));
        ecrivain.join().expect("écrivain");
        assert_eq!(vues, ["un", "deux", "incomplete", "apres"]);
    }

    #[test]
    fn valeurs_comme_python() {
        assert_eq!(py(Some(&json!(null))), "None");
        assert_eq!(py(Some(&json!(true))), "True");
        assert_eq!(py(Some(&json!(66.0))), "66.0");
        assert_eq!(py(Some(&json!(12))), "12");
        assert_eq!(py(None), "None");
        assert_eq!(ou(Some(&json!("")), "?"), "?");
        assert_eq!((debut("héllo", 2), fin("héllo", 3)), ("hé".to_string(), "llo".to_string()));
        assert_eq!(dumps(&json!({"a": [1, "é"], "b": null})), r#"{"a": [1, "é"], "b": null}"#);
        let p: Paires = serde_json::from_str(r#"{"z": 1, "a": 2}"#).expect("objet");
        assert_eq!(p.0.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["z", "a"], "l'ordre du texte");
        assert!(serde_json::from_str::<Paires>("null").expect("null").0.is_empty());
    }
}
