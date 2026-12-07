//! Les lectures portées : `regard`, `lire eN`, `champs`, `selection`, `attendre`, `fenetres`. Aucune réservation,
//! aucun cadre, permises sous STOP (comme dans l'ancien outil). Les sorties reprennent celles de l'ancien outil
//! (contrat F6, F8, F12 de la carte 05 § 3), mot pour mot là où un programme les lit.

use std::time::Duration;

use serde_json::{json, Value};

use crate::analyse::{Attente, Regard};
use crate::{client, identite};

/// Sortie d'erreur et code.
fn echec(code: i32, m: impl AsRef<str>) -> i32 {
    eprintln!("✗ {}", m.as_ref());
    code
}

fn port_ou_echec() -> Result<u16, i32> {
    identite::port_service().map_err(|m| echec(1, m))
}

/// `GET` → JSON, ou le message d'erreur (service injoignable, code HTTP et son champ `erreur`).
fn obtenir_json(port: u16, chemin: &str, delai: Duration) -> Result<(u16, Value), String> {
    let r = client::obtenir(port, chemin, delai)?;
    let v = if r.corps.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(&r.corps)
            .map_err(|e| format!("réponse illisible du service (HTTP {}) : {e}", r.code))?
    };
    Ok((r.code, v))
}

fn poster_json(
    port: u16,
    chemin: &str,
    corps: &Value,
    delai: Duration,
) -> Result<(u16, Value), String> {
    let r = client::poster(port, chemin, corps.to_string().as_bytes(), delai)?;
    let v = serde_json::from_slice(&r.corps)
        .map_err(|e| format!("réponse illisible du service (HTTP {}) : {e}", r.code))?;
    Ok((r.code, v))
}

fn erreur_de(v: &Value, code: u16) -> String {
    v.get("erreur")
        .and_then(|e| e.as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("HTTP {code}"))
}

// ---------------------------------------------------------------------------------------------------------------
// regard

/// `ecran regard …` : la page du service recopiée telle quelle (`ecran.py:cmd_regard`).
pub fn regard(r: Regard) -> i32 {
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let lecteur = r.lecteur.clone().unwrap_or_else(identite::agent_courant);
    if r.oeil {
        let chemin = client::requete("/oeil", &[("fenetre", r.fenetre.as_deref().unwrap_or(""))]);
        match poster_json(port, &chemin, &json!({}), Duration::from_secs(75)) {
            Ok((200, d)) => println!(
                "œil sur « {} » en {:.1} s : {} lignes lues, {} éléments vus — {}",
                d.get("titre").and_then(|x| x.as_str()).unwrap_or(""),
                d.get("duree_ms").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0,
                d.get("lignes_ocr")
                    .map(|x| x.to_string())
                    .unwrap_or_else(|| "?".into()),
                d.get("elements_oeil")
                    .map(|x| x.to_string())
                    .unwrap_or_else(|| "?".into()),
                d.get("scene").and_then(|x| x.as_str()).unwrap_or("")
            ),
            Ok((code, d)) => return echec(1, format!("œil : {}", erreur_de(&d, code))),
            Err(m) => return echec(1, format!("regard inaccessible (127.0.0.1:{port}) : {m}")),
        }
    }
    if r.attendre.is_some() || r.disparu.is_some() {
        return regard_attendre(port, &r, &lecteur);
    }
    // `--zone barre|dock` : les éléments de la barre du haut ou du dock (lecture seule), pour les viser exprès.
    if let Some(z) = r.zone {
        let mut q = vec![("zone", z.mot())];
        if !r.json {
            q.push(("texte", "1"));
        }
        return match client::obtenir(port, &client::requete("/zones", &q), Duration::from_secs(15)) {
            Ok(rep) if rep.code == 200 => {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&rep.corps);
                if r.json {
                    let _ = out.write_all(b"\n");
                }
                0
            }
            Ok(rep) => {
                let v: Value = serde_json::from_slice(&rep.corps).unwrap_or(Value::Null);
                echec(1, format!("regard --zone {} : {}", z.mot(), erreur_de(&v, rep.code)))
            }
            Err(m) => echec(1, format!("regard inaccessible (127.0.0.1:{port}) : {m}")),
        };
    }
    let mut q: Vec<(&str, String)> = vec![("lecteur", lecteur)];
    for (k, v) in [("fenetre", &r.fenetre), ("element", &r.element)] {
        if let Some(v) = v {
            q.push((k, v.clone()));
        }
    }
    if let Some(n) = r.lignes {
        q.push(("lignes", n.to_string()));
    }
    if r.tout {
        q.push(("tout", "1".into()));
    }
    if r.sans_memoire {
        q.push(("memoriser", "0".into()));
    }
    let base = if r.json { "/regard.json" } else { "/regard" };
    let params: Vec<(&str, &str)> = q.iter().map(|(k, v)| (*k, v.as_str())).collect();
    match client::obtenir(
        port,
        &client::requete(base, &params),
        Duration::from_secs(15),
    ) {
        Ok(rep) if rep.code == 200 => {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(&rep.corps);
            if !r.json {
                let _ = out.write_all(b"\n");
            }
            0
        }
        Ok(rep) => echec(
            1,
            format!(
                "regard inaccessible (127.0.0.1:{port}, service pilote-ecran-regard) : HTTP {}",
                rep.code
            ),
        ),
        Err(m) => echec(
            1,
            format!("regard inaccessible (127.0.0.1:{port}, service pilote-ecran-regard) : {m}"),
        ),
    }
}

/// Demande une attente au service (flux de deltas) ; le délai de lecture couvre l'attente.
fn attendre_service(port: u16, corps: Value, max: f64) -> Result<Value, String> {
    let delai = Duration::from_secs_f64(max.clamp(1.0, 3600.0)) + Duration::from_secs(10);
    match poster_json(port, "/attendre", &corps, delai)? {
        (200, v) => Ok(v),
        (code, v) => Err(erreur_de(&v, code)),
    }
}

/// `regard --attendre "…" | --disparu "…"` : mêmes phrases que `ecran.py:regard_attendre`.
fn regard_attendre(port: u16, r: &Regard, lecteur: &str) -> i32 {
    let (motif, disparu) = match (&r.attendre, &r.disparu) {
        (Some(m), _) => (m.clone(), false),
        (None, Some(m)) => (m.clone(), true),
        _ => return echec(1, "regard : --attendre ou --disparu"),
    };
    let corps = json!({"texte": motif, "disparu": disparu, "max_s": r.max, "fenetre": r.fenetre,
                       "lecteur": lecteur});
    let v = match attendre_service(port, corps, r.max) {
        Ok(v) => v,
        Err(m) => return echec(1, format!("regard inaccessible (127.0.0.1:{port}) : {m}")),
    };
    let duree = v.get("duree_ms").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0;
    let revision = v.get("revision").and_then(|x| x.as_u64()).unwrap_or(0);
    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    let t = v.get("trouve").cloned().unwrap_or(Value::Null);
    let champ = |k: &str| t.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    match (ok, disparu) {
        (true, false) => {
            println!(
                "✓ « {motif} » présent après {duree:.1} s : {} « {} » {} dans « {} » (révision {revision})",
                champ("role"),
                champ("nom"),
                champ("id"),
                champ("fenetre")
            );
            0
        }
        (true, true) => {
            println!("✓ « {motif} » absent après {duree:.1} s (révision {revision})");
            0
        }
        (false, d) => echec(
            2,
            format!(
                "« {motif} » {} après {:.0} s (révision {revision})",
                if d {
                    "toujours présent"
                } else {
                    "toujours absent"
                },
                r.max
            ),
        ),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// lire eN

/// `ecran lire eN` : première ligne d'en-tête, puis le texte brut (contrat F12 : `head -c 6000`).
pub fn lire(id: &str) -> i32 {
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let (code, d) = match obtenir_json(
        port,
        &client::requete("/texte", &[("id", id)]),
        Duration::from_secs(20),
    ) {
        Ok(x) => x,
        Err(m) => {
            return echec(
                1,
                format!(
                    "regard inaccessible (127.0.0.1:{port}, service pilote-ecran-regard) : {m}"
                ),
            )
        }
    };
    let vide = d.as_object().is_none_or(|o| o.is_empty());
    if code == 204 || (code == 200 && vide) {
        println!("{id} : aucun texte exposé par l'application (ni interface Texte ni contenu DOM)");
        return 0;
    }
    if code != 200 {
        return echec(1, format!("lire {id} : {}", erreur_de(&d, code)));
    }
    let s = |k: &str| d.get(k).and_then(|x| x.as_str()).unwrap_or("");
    let mut tete = format!(
        "{} « {} » {id} — {} caractères (source {})",
        if s("role").is_empty() { "?" } else { s("role") },
        s("nom"),
        d.get("longueur").and_then(|x| x.as_u64()).unwrap_or(0),
        if s("source").is_empty() {
            "?"
        } else {
            s("source")
        }
    );
    if d.get("tronque").and_then(|x| x.as_bool()).unwrap_or(false) {
        tete.push_str(" — TRONQUÉ");
    }
    if !s("note").is_empty() {
        tete.push_str(&format!(" — {}", s("note")));
    }
    println!("{tete}");
    println!("{}", s("texte"));
    0
}

// ---------------------------------------------------------------------------------------------------------------
// champs (`ecran.py:cmd_champs` et ses aides, portés à l'identique)

const ROLES_CHAMPS: &[&str] = &[
    "champ",
    "liste",
    "case",
    "radio",
    "interrupteur",
    "curseur",
    "compteur",
];
const ROLES_ACTIONS: &[&str] = &["bouton", "lien", "onglet", "menu"];
const ROLES_COCHABLES: &[&str] = &["case", "radio", "interrupteur"];
const PUCES: &[char] = &['•', '●', '*', '∙', '·'];

fn s<'a>(e: &'a Value, k: &str) -> &'a str {
    e.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn n(e: &Value, k: &str) -> f64 {
    e.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn etats(e: &Value) -> Vec<String> {
    e.get("etats")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// `texte` (valeur web ou interface Texte), sinon `valeur` (interface Value).
pub fn valeur_element(e: &Value) -> String {
    match e.get("texte") {
        Some(Value::String(t)) if !t.is_empty() => t.clone(),
        _ => match e.get("valeur") {
            Some(Value::String(v)) => v.clone(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        },
    }
}

fn est_masque(t: &str) -> bool {
    !t.is_empty() && t.chars().all(|c| PUCES.contains(&c))
}

pub fn est_secret(e: &Value) -> bool {
    s(e, "role_atspi") == "password text" || est_masque(&valeur_element(e))
}

pub fn abrege(t: &str, max: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max {
        t
    } else {
        let mut c: String = t.chars().take(max - 1).collect();
        c.push('…');
        c
    }
}

/// Un champ sans nom : le texte le plus proche à gauche sur la même ligne, sinon juste au-dessus.
fn libelle_deduit(e: &Value, elements: &[Value]) -> String {
    let (x, y, w, h) = (n(e, "x"), n(e, "y"), n(e, "w"), n(e, "h"));
    let mut meilleur: Option<(f64, String)> = None;
    for t in elements {
        let libelle = {
            let nom = s(t, "nom").trim();
            if nom.is_empty() {
                s(t, "texte").trim().to_string()
            } else {
                nom.to_string()
            }
        };
        if std::ptr::eq(t, e) || !["texte", "titre"].contains(&s(t, "role")) || libelle.is_empty() {
            continue;
        }
        let (tx, ty, tw, th) = (n(t, "x"), n(t, "y"), n(t, "w"), n(t, "h"));
        let d = if tx + tw <= x + 4.0
            && x - (tx + tw) <= 400.0
            && ((ty + th / 2.0) - (y + h / 2.0)).abs() <= h.max(th) / 2.0
        {
            x - (tx + tw)
        } else if ty + th <= y + 4.0 && y - (ty + th) <= 60.0 && tx < x + w && tx + tw > x {
            1000.0 + y - (ty + th)
        } else {
            continue;
        };
        if meilleur.as_ref().is_none_or(|(m, _)| d < *m) {
            meilleur = Some((d, libelle));
        }
    }
    meilleur.map(|m| m.1).unwrap_or_default()
}

fn nom_champ(e: &Value, elements: &[Value]) -> String {
    let nom = s(e, "nom").trim();
    if !nom.is_empty() {
        return nom.to_string();
    }
    let d = libelle_deduit(e, elements);
    if d.is_empty() {
        String::new()
    } else {
        format!("~{d}")
    }
}

/// La valeur affichable : jamais un secret (longueur seulement), jamais plus de 60 caractères.
fn contenu_champ(e: &Value) -> String {
    let v = valeur_element(e);
    if ROLES_COCHABLES.contains(&s(e, "role")) {
        return if etats(e).iter().any(|x| x == "coché") {
            "coché".into()
        } else {
            "non coché".into()
        };
    }
    if v.is_empty() {
        return "vide".into();
    }
    if est_secret(e) {
        return format!("•••• ({} car., masqué)", v.chars().count());
    }
    format!("« {} »", abrege(&v, 60))
}

pub fn ligne_champ(e: &Value, elements: &[Value]) -> String {
    let et: Vec<String> = etats(e).into_iter().filter(|x| x != "coché").collect();
    let id = if s(e, "id").is_empty() {
        "?"
    } else {
        s(e, "id")
    };
    let role = if s(e, "role").is_empty() {
        "?"
    } else {
        s(e, "role")
    };
    let mut l = format!("{id:<5} {role} « {} »", abrege(&nom_champ(e, elements), 60));
    if ROLES_CHAMPS.contains(&role) {
        l.push_str(&format!(" = {}", contenu_champ(e)));
    }
    if !et.is_empty() {
        l.push_str(&format!(" ({})", et.join(", ")));
    }
    if e.get("hors_vue").and_then(|x| x.as_bool()).unwrap_or(false) {
        l.push_str(&format!(" — hors vue : ecran montrer {id}"));
    }
    l
}

fn meme_wid(a: &Value, b: &Value) -> bool {
    let lire = |v: &Value| -> Option<u64> {
        match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => {
                let s = s.trim();
                if let Some(h) = s.strip_prefix("0x") {
                    u64::from_str_radix(h, 16).ok()
                } else {
                    s.parse().ok()
                }
            }
            _ => None,
        }
    };
    matches!((lire(a), lire(b)), (Some(x), Some(y)) if x == y)
}

/// La fenêtre active de la carte, ou la première dont le titre ou l'appli contient MOTIF.
pub fn fenetre_carte<'a>(carte: &'a Value, motif: Option<&str>) -> Option<&'a Value> {
    let fenetres = carte.get("fenetres").and_then(|f| f.as_array())?;
    if let Some(m) = motif {
        let m = m.to_lowercase();
        return fenetres.iter().find(|f| {
            s(f, "titre").to_lowercase().contains(&m) || s(f, "app").to_lowercase().contains(&m)
        });
    }
    let active = carte
        .get("contexte")
        .and_then(|c| c.get("fenetre_active"))
        .cloned();
    fenetres.iter().find(|f| {
        f.get("active").and_then(|x| x.as_bool()).unwrap_or(false)
            || active
                .as_ref()
                .is_some_and(|a| f.get("wid").is_some_and(|w| meme_wid(w, a)))
    })
}

/// Les contrôles retenus, triés de haut en bas puis de gauche à droite.
pub fn controles(f: &Value, tout: bool) -> Vec<Value> {
    let elements = f
        .get("elements")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut v: Vec<Value> = elements
        .into_iter()
        .filter(|e| {
            let r = s(e, "role");
            (ROLES_CHAMPS.contains(&r) || (tout && ROLES_ACTIONS.contains(&r)))
                && s(e, "identite") != "estimee"
                && !(r == "liste" && s(e, "role_atspi") == "list")
        })
        .collect();
    v.sort_by(|a, b| {
        (n(a, "y"), n(a, "x"))
            .partial_cmp(&(n(b, "y"), n(b, "x")))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    v
}

/// `ecran champs [--fenetre MOTIF] [--tout] [--json]`.
pub fn champs(fenetre: Option<String>, tout: bool, json_: bool) -> i32 {
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let carte = match obtenir_json(port, "/carte", Duration::from_secs(8)) {
        Ok((200, v)) => v,
        Ok((code, v)) => return echec(1, format!("regard : {}", erreur_de(&v, code))),
        Err(m) => {
            return echec(
                1,
                format!(
                    "regard inaccessible (127.0.0.1:{port}, service pilote-ecran-regard) : {m}"
                ),
            )
        }
    };
    let Some(f) = fenetre_carte(&carte, fenetre.as_deref()) else {
        return echec(
            2,
            format!(
                "fenêtre introuvable dans la carte{}",
                match &fenetre {
                    Some(m) => format!(" : « {m} »"),
                    None => " (aucune fenêtre active)".into(),
                }
            ),
        );
    };
    let elements = f
        .get("elements")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let retenus = controles(f, tout);
    if json_ {
        let champs: Vec<Value> = retenus
            .iter()
            .map(|e| {
                let secret = est_secret(e);
                let v = valeur_element(e);
                json!({"id": e.get("id"), "role": e.get("role"), "nom": nom_champ(e, &elements),
                       "valeur": if secret { Value::Null } else { json!(v) }, "secret": secret,
                       "longueur": v.chars().count(), "etats": etats(e),
                       "hors_vue": e.get("hors_vue").and_then(|x| x.as_bool()).unwrap_or(false),
                       "x": e.get("x"), "y": e.get("y"), "w": e.get("w"), "h": e.get("h")})
            })
            .collect();
        println!(
            "{}",
            json!({"fenetre": {"titre": f.get("titre"), "app": f.get("app"), "wid": f.get("wid"),
                               "source": f.get("source")}, "champs": champs})
        );
        return 0;
    }
    let k = retenus.len();
    println!(
        "Fenêtre : « {} » ({}) — source {} — {k} contrôle{}",
        abrege(s(f, "titre"), 80),
        if s(f, "app").is_empty() {
            "?"
        } else {
            s(f, "app")
        },
        if s(f, "source").is_empty() {
            "aucune"
        } else {
            s(f, "source")
        },
        if k > 1 { "s" } else { "" }
    );
    if elements.is_empty() {
        println!(
            "   fenêtre muette : rien d'exposé (ecran regard --oeil, ou ecran voir pour une image)"
        );
    } else if retenus.is_empty() {
        println!(
            "   aucun contrôle de saisie exposé{}",
            if tout {
                ""
            } else {
                " (--tout ajoute boutons, liens, onglets, menus)"
            }
        );
    }
    for e in &retenus {
        println!("{}", ligne_champ(e, &elements));
    }
    0
}

// ---------------------------------------------------------------------------------------------------------------
// selection, fenetres, attendre

/// `ecran selection` : le texte surligné (sélection primaire), sans rien modifier.
pub fn selection() -> i32 {
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    match obtenir_json(port, "/selection", Duration::from_secs(6)) {
        Ok((200, v)) => match v
            .get("texte")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
        {
            Some(t) => {
                println!("sélection — {} caractères", t.chars().count());
                println!("{t}");
                0
            }
            None => echec(
                2,
                "aucune sélection (rien de surligné, ou l'appli ne publie pas sa sélection)",
            ),
        },
        Ok((code, v)) => echec(1, format!("sélection illisible : {}", erreur_de(&v, code))),
        Err(m) => echec(1, format!("service injoignable (127.0.0.1:{port}) : {m}")),
    }
}

/// Une ligne de `ecran fenetres` (contrat F6, `ecran.py:cmd_fenetres`) : `▶ 0x0b600003  TITRE (au-dessus)`.
pub fn ligne_fenetre(f: &Value) -> String {
    let actif = if f.get("active").and_then(|x| x.as_bool()).unwrap_or(false) {
        "▶"
    } else {
        " "
    };
    let reduite = f.get("reduite").and_then(|x| x.as_bool()).unwrap_or(false);
    let dessus = f.get("dessus").and_then(|x| x.as_bool()).unwrap_or(false) && !reduite;
    format!(
        "{actif} {}  {}{}{}",
        s(f, "id"),
        s(f, "titre"),
        if dessus { " (au-dessus)" } else { "" },
        if reduite { " (réduite)" } else { "" }
    )
}

/// La liste des fenêtres du service (`GET /fenetres`).
pub fn lister_fenetres(port: u16) -> Result<Vec<Value>, String> {
    match obtenir_json(port, "/fenetres", Duration::from_secs(8))? {
        (200, v) => Ok(v
            .get("fenetres")
            .and_then(|f| f.as_array())
            .cloned()
            .unwrap_or_default()),
        (code, v) => Err(erreur_de(&v, code)),
    }
}

pub fn fenetres() -> i32 {
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    match lister_fenetres(port) {
        Ok(l) => {
            for f in &l {
                println!("{}", ligne_fenetre(f));
            }
            0
        }
        Err(m) => echec(1, format!("fenêtres illisibles (127.0.0.1:{port}) : {m}")),
    }
}

/// `ecran attendre S | --texte | --disparu | --stable` (lecture : ni réservation ni cadre, permise sous STOP).
pub fn attendre(a: Attente) -> i32 {
    if let Some(s) = a.duree {
        std::thread::sleep(Duration::from_secs_f64(s));
        println!("✓ attendu {s} s");
        return 0;
    }
    let port = match port_ou_echec() {
        Ok(p) => p,
        Err(c) => return c,
    };
    let lecteur = identite::agent_courant();
    let corps = match (&a.texte, &a.disparu, a.stable) {
        (Some(t), _, _) => {
            json!({"texte": t, "disparu": false, "max_s": a.max, "lecteur": lecteur})
        }
        (_, Some(t), _) => json!({"texte": t, "disparu": true, "max_s": a.max, "lecteur": lecteur}),
        (_, _, Some(s)) => json!({"stable_s": s, "max_s": a.max, "lecteur": lecteur}),
        _ => return echec(1, "attendre : une durée, --texte, --disparu ou --stable"),
    };
    let v = match attendre_service(port, corps, a.max) {
        Ok(v) => v,
        Err(m) => return echec(1, format!("service injoignable (127.0.0.1:{port}) : {m}")),
    };
    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    let duree = v.get("duree_ms").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0;
    let t = v.get("trouve").cloned().unwrap_or(Value::Null);
    if ok {
        let quoi = match (&a.texte, &a.disparu, a.stable) {
            (Some(m), _, _) => format!(
                "« {m} » vu : {} « {} » {} dans « {} »",
                s(&t, "role"),
                s(&t, "nom"),
                s(&t, "id"),
                s(&t, "fenetre")
            ),
            (_, Some(m), _) => format!("« {m} » disparu"),
            (_, _, Some(st)) => format!("écran immobile depuis {st} s (aucun changement lu)"),
            _ => String::new(),
        };
        println!("✓ {quoi} — après {duree:.1} s");
        return 0;
    }
    let pourquoi = match (&a.texte, &a.disparu) {
        (Some(m), _) => format!(" : « {m} » pas vu"),
        (_, Some(m)) => format!(" : « {m} » toujours là"),
        _ => " : l'écran bouge encore".into(),
    };
    echec(2, format!("condition non remplie en {} s{pourquoi}", a.max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenetres_au_format_f6() {
        let f = json!({"id": "0x0b600003", "titre": "Témoin 95 — banc", "active": true, "dessus": true,
                       "reduite": false});
        assert_eq!(
            ligne_fenetre(&f),
            "▶ 0x0b600003  Témoin 95 — banc (au-dessus)"
        );
        let f = json!({"id": "0x00c00001", "titre": "Calculatrice", "active": false, "dessus": false,
                       "reduite": true});
        assert_eq!(ligne_fenetre(&f), "  0x00c00001  Calculatrice (réduite)");
    }

    #[test]
    fn champs_comme_l_ancien_outil_et_jamais_un_secret() {
        let f = json!({"titre": "Témoin", "app": "python3", "elements": [
            {"id": "e3", "role": "texte", "nom": "Nom du client fictif :", "x": 10, "y": 100, "w": 150, "h": 20},
            {"id": "e4", "role": "champ", "role_atspi": "text", "nom": "", "texte": "DUPONT", "x": 170, "y": 98,
             "w": 200, "h": 24, "etats": ["focus", "éditable"]},
            {"id": "e5", "role": "champ", "role_atspi": "password text", "nom": "Mot de passe",
             "texte": "motdepasse-essai", "x": 170, "y": 140, "w": 200, "h": 24, "etats": []},
            {"id": "e6", "role": "case", "nom": "Tiers payant", "x": 10, "y": 180, "w": 100, "h": 20,
             "etats": ["coché"]},
            {"id": "e7", "role": "bouton", "nom": "Valider", "x": 10, "y": 220, "w": 80, "h": 30, "etats": []},
            {"id": "e8", "role": "liste", "role_atspi": "list", "nom": "puces", "x": 0, "y": 300, "w": 1, "h": 1},
            {"id": "e9", "role": "champ", "nom": "Hors", "x": 0, "y": 2000, "w": 10, "h": 10, "hors_vue": true}
        ]});
        let els = f["elements"].as_array().expect("éléments").clone();
        let c = controles(&f, false);
        let ids: Vec<&str> = c.iter().map(|e| s(e, "id")).collect();
        assert_eq!(
            ids,
            vec!["e4", "e5", "e6", "e9"],
            "liste statique et bouton écartés, tri par y"
        );
        assert_eq!(
            ligne_champ(&c[0], &els),
            "e4    champ « ~Nom du client fictif : » = « DUPONT » (focus, éditable)"
        );
        let secret = ligne_champ(&c[1], &els);
        assert_eq!(
            secret,
            "e5    champ « Mot de passe » = •••• (16 car., masqué)"
        );
        assert!(!secret.contains("motdepasse"));
        assert_eq!(
            ligne_champ(&c[2], &els),
            "e6    case « Tiers payant » = coché"
        );
        assert!(ligne_champ(&c[3], &els).ends_with(" — hors vue : ecran montrer e9"));
        assert_eq!(controles(&f, true).len(), 5, "--tout ajoute le bouton");
        let carte = json!({"fenetres": [f], "contexte": {"fenetre_active": "0x10"}});
        assert!(fenetre_carte(&carte, Some("témoin")).is_some());
        assert!(fenetre_carte(&carte, Some("absente")).is_none());
        assert!(
            fenetre_carte(&carte, None).is_none(),
            "aucune fenêtre active"
        );
        assert_eq!(abrege("un  deux\ttrois", 60), "un deux trois");
        assert_eq!(abrege("abcdef", 4), "abc…");
    }
}
