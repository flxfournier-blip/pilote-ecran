//! L'œil de la veille (`veille.py:Oeil`), « l'anti-graphique » : Qwen vision (vLLM LOCAL du poste, jamais le cloud)
//! rend l'écran en SCÈNE structurée — type d'écran, éléments, événement en cours, alerte. Pas d'OCR, pas de
//! description pour un humain : des données pour un agent.
//!
//! - À la demande (`ecran veille --oeil`, `GET /oeil` du port de compatibilité) ; tout seul à chaque changement
//!   notable seulement si `ECRAN_VEILLE_OEIL=1` (éteint par défaut, comme depuis le 09/10).
//! - Dans SA tâche, avec SA propre échéance : jamais dans la boucle du lecteur AT-SPI, et jamais pendant une action
//!   (une action en cours → l'œil s'abstient ; § 2 bis point 2, relecture n° 19).
//! - Ce qu'il n'a pas le droit de lire lettre à lettre est masqué même s'il essaie : adresses, numéros.
//! - L'image reste en mémoire : rien n'est écrit sur disque, rien ne sort du poste (I9).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{couper, nettoyer, Veille};

/// Secondes au moins entre deux regards déclenchés par un changement ; nouveau regard sans changement quand
/// l'écran bouge ; attente avant de retenter un moteur indisponible.
const INTERVALLE: Duration = Duration::from_secs(5);
const RAFRAICHIR: Duration = Duration::from_secs(60);
const REESSAI: Duration = Duration::from_secs(300);
/// Côté max de l'image envoyée (2560 × 1440 → 1280 × 720).
const MAX_COTE: u32 = 1280;
const DELAI_MOTEUR: Duration = Duration::from_secs(60);

const CONSIGNE: &str = "Tu es l'ANTI-GRAPHIQUE d'un agent logiciel. La carte graphique a transformé des données en \
image pour un humain ; toi tu refais le chemin inverse : l'image redevient des données. Réponds UNIQUEMENT par un objet \
JSON, sans texte autour, avec ces clés :\n\
\"scene\" : une phrase factuelle (quelle application, quel écran, ce qui s'y passe) ;\n\
\"type\" : \"bureau\" | \"application\" | \"page web\" | \"jeu\" | \"video\" | \"dialogue\" | \"terminal\" | \"autre\" ;\n\
\"elements\" : au plus 12 éléments, les plus importants, chacun {\"type\": \"fenetre|bouton|champ|menu|onglet|liste|\
texte|image|personnage|objet|dialogue|alerte|indicateur|autre\", \"libelle\": \"nom ou contenu court\", \
\"zone\": \"haut-gauche|haut|haut-droite|gauche|centre|droite|bas-gauche|bas|bas-droite\", \
\"etat\": \"actif|inactif|selectionne|chargement|erreur|…\" ou null} ;\n\
\"evenement\" : ce qui est en train de se passer (chargement, erreur, attente d'une saisie, partie en cours…) ou null ;\n\
\"alerte\" : un message d'erreur ou une boîte qui attend une réponse, ou null ;\n\
\"texte_cle\" : au plus 5 textes importants (titre, montant, message), jamais une transcription.\n\
Ne décris pas l'esthétique. Ne lis pas tout le texte. N'invente rien qui ne soit pas visible.\n\
Tu ne transcris JAMAIS lettre à lettre un nom propre, une adresse, un identifiant, un numéro ou un code : \
écris leur nature entre crochets, par exemple [adresse mail], [identifiant], [numéro]. Les textes clés sont des \
titres ou des messages courts, clairement lisibles ; en cas de doute, ne les cite pas.\n\
Les FAITS CERTAINS fournis avec l'image viennent du système (fenêtre active, bureau, état) : ils priment sur ce \
que tu crois voir et tu ne les contredis jamais.";

/// Les changements qui valent un regard (`veille.py:Oeil.DECLENCHEURS`).
const DECLENCHEURS: [(&str, &str); 11] = [
    ("fenetre", "activee"),
    ("fenetre", "ouverte"),
    ("ecran", "etat"),
    ("ecran", "fige"),
    ("ecran", "reprise"),
    ("atspi", "alerte"),
    ("gpu", "plus"),
    ("gpu", "moins"),
    ("audio", "joue"),
    ("audio", "fin"),
    ("pilote", "stop"),
];

pub fn interesse(src: &str, ev: &str) -> bool {
    DECLENCHEURS.contains(&(src, ev))
}

fn est_mot(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Une adresse de courrier commençant en `i` ? Rend l'indice après elle (`[\w.+-]+@[\w-]+(\.[\w-]+)+`).
fn adresse(c: &[char], i: usize) -> Option<usize> {
    let local = |x: char| est_mot(x) || matches!(x, '.' | '+' | '-');
    let domaine = |x: char| est_mot(x) || x == '-';
    let mut j = i;
    while j < c.len() && local(c[j]) {
        j += 1;
    }
    if j == i || j >= c.len() || c[j] != '@' {
        return None;
    }
    j += 1;
    let debut = j;
    while j < c.len() && domaine(c[j]) {
        j += 1;
    }
    if j == debut {
        return None;
    }
    let mut fin = None;
    while j < c.len() && c[j] == '.' {
        let k = j + 1;
        let mut l = k;
        while l < c.len() && domaine(c[l]) {
            l += 1;
        }
        if l == k {
            break;
        }
        j = l;
        fin = Some(j);
    }
    fin
}

/// Un numéro commençant en `i` : au moins 5 chiffres, espaces simples admis entre deux chiffres ; 12,50 et 18:42
/// restent. Rend l'indice après lui.
fn numero(c: &[char], i: usize) -> Option<usize> {
    if !c[i].is_ascii_digit() || (i > 0 && c[i - 1].is_ascii_digit()) {
        return None;
    }
    let (mut j, mut chiffres) = (i + 1, 1);
    loop {
        if j < c.len() && c[j].is_ascii_digit() {
            j += 1;
            chiffres += 1;
        } else if j + 1 < c.len() && c[j] == ' ' && c[j + 1].is_ascii_digit() {
            j += 2;
            chiffres += 1;
        } else {
            break;
        }
    }
    (chiffres >= 5).then_some(j)
}

/// Ce que l'œil n'a pas le droit de lire lettre à lettre, même s'il essaie.
pub fn masquer(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    // Les adresses d'abord, les numéros ensuite (un numéro dans une adresse part avec elle).
    let mut sans_adresse: Vec<char> = Vec::with_capacity(c.len());
    let mut i = 0;
    while i < c.len() {
        let debut_de_mot = i == 0 || !(est_mot(c[i - 1]) || matches!(c[i - 1], '.' | '+' | '-'));
        match adresse(&c, i).filter(|_| debut_de_mot) {
            Some(j) => {
                sans_adresse.extend("[adresse mail]".chars());
                i = j;
            }
            None => {
                sans_adresse.push(c[i]);
                i += 1;
            }
        }
    }
    let c = sans_adresse;
    let mut sortie = String::with_capacity(c.len());
    let mut i = 0;
    while i < c.len() {
        match numero(&c, i) {
            Some(j) => {
                sortie.push_str("[numéro]");
                i = j;
            }
            None => {
                sortie.push(c[i]);
                i += 1;
            }
        }
    }
    sortie
}

/// Le modèle entoure parfois sa réponse de ```, d'un bloc `<think>` ou de texte : on prend le premier objet { … }
/// complet.
pub fn extraire_json(texte: &str) -> Option<Value> {
    let mut t = texte.to_string();
    while let (Some(a), Some(b)) = (t.find("<think>"), t.find("</think>")) {
        if b < a {
            break;
        }
        t.replace_range(a..b + "</think>".len(), "");
    }
    let mut t = t.trim();
    for prefixe in ["```json", "```"] {
        if let Some(r) = t.strip_prefix(prefixe) {
            t = r.trim_start();
            break;
        }
    }
    let t = t.strip_suffix("```").map(str::trim_end).unwrap_or(t);
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return Some(v);
    }
    let (i, j) = (t.find('{')?, t.rfind('}')?);
    if j > i {
        serde_json::from_str(&t[i..=j]).ok()
    } else {
        None
    }
}

/// La scène bornée et masquée : jamais plus de 12 éléments ni de 5 textes clés, chaque texte coupé.
pub fn normaliser(s: &Value) -> Map<String, Value> {
    let m = |v: &Value, n: usize| masquer(&nettoyer(v.as_str().unwrap_or(""), n));
    let ou_nul = |t: String| if t.is_empty() { Value::Null } else { json!(t) };
    let elements: Vec<Value> = s["elements"]
        .as_array()
        .map(|a| {
            a.iter()
                .take(12)
                .filter(|e| e.is_object())
                .map(|e| {
                    json!({
                        "type": couper(e["type"].as_str().filter(|t| !t.is_empty()).unwrap_or("autre"), 20),
                        "libelle": m(&e["libelle"], 80),
                        "zone": couper(e["zone"].as_str().filter(|t| !t.is_empty()).unwrap_or("?"), 12),
                        "etat": ou_nul(nettoyer(e["etat"].as_str().unwrap_or(""), 30)),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let textes: Vec<Value> = s["texte_cle"]
        .as_array()
        .map(|a| a.iter().take(5).filter(|t| t.is_string()).map(|t| json!(m(t, 80))).collect())
        .unwrap_or_default();
    let scene = m(&s["scene"], 200);
    let mut o = Map::new();
    o.insert("scene".into(), json!(if scene.is_empty() { "?".to_string() } else { scene }));
    o.insert("type".into(), json!(couper(s["type"].as_str().filter(|t| !t.is_empty()).unwrap_or("autre"), 16)));
    o.insert("elements".into(), json!(elements));
    o.insert("evenement".into(), ou_nul(m(&s["evenement"], 160)));
    o.insert("alerte".into(), ou_nul(m(&s["alerte"], 160)));
    o.insert("texte_cle".into(), json!(textes));
    o
}

/// L'adresse du moteur : `REGARD_QWEN_URL` (défaut `http://127.0.0.1:8000`), le modèle : `REGARD_QWEN_MODELE`.
fn moteur() -> Result<(String, u16, String), String> {
    let u = std::env::var("REGARD_QWEN_URL").unwrap_or_else(|_| "http://127.0.0.1:8000".into());
    let (hote, port) = moteur_local(&u)?;
    Ok((hote, port, std::env::var("REGARD_QWEN_MODELE").unwrap_or_else(|_| "modele-local".into())))
}

/// L'image de l'écran ne part QUE vers un moteur de ce poste (invariant I9 : rien ne sort) : une adresse qui n'est
/// pas la boucle locale est refusée, quoi que dise la configuration. Rend (hôte, port).
pub fn moteur_local(url: &str) -> Result<(String, u16), String> {
    let sans = url.trim().trim_start_matches("http://").trim_end_matches('/').trim_end_matches("/v1");
    let (hote, port) = match sans.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => (h, p.parse::<u16>().map_err(|_| format!("port illisible dans « {url} »"))?),
        _ => (sans, 80),
    };
    if !matches!(hote, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(format!("moteur de vision non local refusé (« {hote} ») : l'image de l'écran ne quitte pas le poste"));
    }
    // Sans les crochets d'une adresse IPv6 : c'est la forme qu'attend la connexion.
    Ok((hote.trim_start_matches('[').trim_end_matches(']').to_string(), port))
}

/// Un POST JSON vers le moteur LOCAL, borné ; rend le corps JSON de la réponse.
async fn poster(hote: &str, port: u16, chemin: &str, corps: &str, delai: Duration) -> Result<Value, String> {
    let travail = async {
        let mut s = TcpStream::connect((hote, port)).await.map_err(|e| format!("connexion : {e}"))?;
        let tete = format!(
            "POST {chemin} HTTP/1.1\r\nHost: {hote}:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            corps.len()
        );
        s.write_all(tete.as_bytes()).await.map_err(|e| e.to_string())?;
        s.write_all(corps.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut brut = Vec::new();
        s.read_to_end(&mut brut).await.map_err(|e| e.to_string())?;
        let fin = brut.windows(4).position(|w| w == b"\r\n\r\n").ok_or("réponse sans en-tête")?;
        let tete = String::from_utf8_lossy(&brut[..fin]).to_lowercase();
        if !tete.lines().next().unwrap_or("").contains(" 200") {
            return Err(format!("réponse {}", tete.lines().next().unwrap_or("?")));
        }
        let mut corps = brut[fin + 4..].to_vec();
        if tete.contains("transfer-encoding: chunked") {
            corps = dechunker(&corps)?;
        }
        serde_json::from_slice::<Value>(&corps).map_err(|e| format!("réponse illisible : {e}"))
    };
    tokio::time::timeout(delai, travail)
        .await
        .map_err(|_| format!("pas de réponse en {} s", delai.as_secs()))?
}

fn dechunker(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut sortie = vec![];
    loop {
        let fin = b.windows(2).position(|w| w == b"\r\n").ok_or("morceau mal formé")?;
        let taille = usize::from_str_radix(String::from_utf8_lossy(&b[..fin]).split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| "taille de morceau invalide")?;
        b = &b[fin + 2..];
        if taille == 0 {
            return Ok(sortie);
        }
        sortie.extend_from_slice(b.get(..taille).ok_or("morceau tronqué")?);
        b = b.get(taille + 2..).unwrap_or(&[]);
    }
}

/// L'état de l'œil : un seul regard à la fois, la demande en attente, le moteur indisponible.
pub struct Oeil {
    en_cours: AtomicBool,
    demande: Mutex<Option<String>>,
    dernier: Mutex<Option<Instant>>,
    indisponible: Mutex<Option<Instant>>,
}

/// Rend la main de l'œil à la fin d'un regard, quoi qu'il arrive.
struct Regard<'a>(&'a Oeil);

impl Drop for Regard<'_> {
    fn drop(&mut self) {
        *self.0.dernier.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.0.en_cours.store(false, Ordering::SeqCst);
    }
}

impl Oeil {
    pub fn nouveau() -> Self {
        Oeil {
            en_cours: AtomicBool::new(false),
            demande: Mutex::new(None),
            dernier: Mutex::new(None),
            indisponible: Mutex::new(None),
        }
    }

    /// Un événement vient d'être publié : vaut-il un regard ? (Un bureau simplement immobile n'en vaut pas.)
    pub fn sur_evenement(&self, e: &Map<String, Value>) {
        let t = |k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let (src, ev) = (t("src"), t("ev"));
        if ev == "fige" && !e.get("suspect").and_then(|v| v.as_bool()).unwrap_or(false) {
            return;
        }
        if interesse(src, ev) {
            let raison = if t("msg").is_empty() { format!("{src}:{ev}") } else { t("msg").to_string() };
            *self.demande.lock().unwrap_or_else(|p| p.into_inner()) = Some(raison);
        }
    }

    fn prendre(&self) -> Option<Regard<'_>> {
        self.en_cours
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Regard(self))
    }

    /// La raison du prochain regard automatique, s'il est temps.
    fn raison_auto(&self, ecran_bouge: bool) -> Option<String> {
        if self.en_cours.load(Ordering::SeqCst) {
            return None;
        }
        let depuis = |m: &Mutex<Option<Instant>>| m.lock().unwrap_or_else(|p| p.into_inner()).map(|t| t.elapsed());
        if depuis(&self.indisponible).map(|d| d < REESSAI).unwrap_or(false) {
            return None;
        }
        let dernier = depuis(&self.dernier);
        let mut demande = self.demande.lock().unwrap_or_else(|p| p.into_inner());
        if demande.is_some() && dernier.map(|d| d >= INTERVALLE).unwrap_or(true) {
            return demande.take();
        }
        (ecran_bouge && dernier.map(|d| d >= RAFRAICHIR).unwrap_or(false))
            .then(|| "rafraîchissement : l'écran bouge".to_string())
    }
}

/// Un regard à la demande : `(code HTTP, réponse)`. 409 si un regard ou une action est en cours, 503 si l'œil est
/// coupé (`REGARD_QWEN=0`) ; une scène, ou `{"erreur": …}` (moteur injoignable, réponse non structurée) en 200,
/// comme l'ancien pont.
pub async fn regarder_maintenant(v: &Veille, raison: &str) -> (u16, Value) {
    if !crate::qwen::actif() {
        return (503, json!({"erreur": "œil indisponible (Qwen coupé : REGARD_QWEN=0)"}));
    }
    if crate::agir::action_en_cours() {
        return (409, json!({"erreur": "une action est en cours : l'œil attend sa fin, réessaie dans un instant"}));
    }
    let Some(_regard) = v.oeil.prendre() else {
        return (409, json!({"erreur": "un regard est déjà en cours, réessaie dans quelques secondes"}));
    };
    (200, regarder(v, raison).await)
}

/// Capture l'écran (en mémoire), le réduit, le montre au moteur local avec les faits sûrs du bus, publie la scène.
async fn regarder(v: &Veille, raison: &str) -> Value {
    let t0 = Instant::now();
    let (hote, port, modele) = match moteur() {
        Ok(m) => m,
        Err(e) => return json!({"erreur": e}),
    };
    let erreur_moteur = |quoi: String| -> Value {
        let premiere = {
            let mut i = v.oeil.indisponible.lock().unwrap_or_else(|p| p.into_inner());
            let premiere = i.is_none();
            *i = Some(Instant::now());
            premiere
        };
        if premiere {
            v.emettre(
                "oeil",
                "erreur",
                &format!(
                    "œil : moteur Qwen injoignable (http://{hote}:{port}) : {quoi} — nouvel essai dans {} min",
                    REESSAI.as_secs() / 60
                ),
                json!({"url": format!("http://{hote}:{port}")}),
            );
        }
        json!({"erreur": format!("moteur injoignable : {quoi}")})
    };
    let (largeur, hauteur) = {
        let b = v.partage.read().await;
        (b.largeur, b.hauteur)
    };
    if largeur <= 0 || hauteur <= 0 {
        return json!({"erreur": "taille de l'écran inconnue (X11 indisponible)"});
    }
    let echeance = tokio::time::Instant::now() + Duration::from_secs(5);
    let capture = match crate::pixels::capturer_ecran(v.lieu.display.clone(), (0, 0, largeur, hauteur), echeance).await
    {
        Ok(c) => c,
        Err(e) => return json!({"erreur": format!("capture impossible : {e}")}),
    };
    let (petite, _) = crate::pixels::reduire(&capture.img, MAX_COTE);
    let png = match crate::pixels::png(&petite) {
        Ok(p) => p,
        Err(e) => return json!({"erreur": format!("image impossible : {e}")}),
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let faits = {
        let heure = super::horodatage();
        v.bus.etat.lock().unwrap_or_else(|p| p.into_inner()).faits(heure.get(11..16).unwrap_or(""))
    };
    let corps = json!({
        "model": modele, "temperature": 0, "max_tokens": 1500,
        // Qwen3 : pas de bloc de réflexion avant le JSON.
        "chat_template_kwargs": {"enable_thinking": false},
        "messages": [
            {"role": "system", "content": CONSIGNE},
            {"role": "user", "content": [
                {"type": "text", "text": format!(
                    "Image de {}×{} pixels. Raison du regard : {raison}.\nFAITS CERTAINS (ils priment sur l'image, ne \
                     les contredis pas) :\n{faits}\nRéponds par le JSON seul.", petite.w, petite.h)},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}},
            ]},
        ],
    })
    .to_string();
    let reponse = match poster(&hote, port, "/v1/chat/completions", &corps, DELAI_MOTEUR).await {
        Ok(r) => r,
        Err(e) => return erreur_moteur(e),
    };
    *v.oeil.indisponible.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let texte = reponse["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
    let Some(brute) = extraire_json(&texte).filter(|s| s.is_object()) else {
        v.emettre("oeil", "erreur", "œil : réponse non structurée du modèle", json!({"brut": masquer(&couper(&texte, 200))}));
        return json!({"erreur": "réponse non structurée", "brut": masquer(&couper(&texte, 200))});
    };
    let mut scene = normaliser(&brute);
    scene.insert("raison".into(), json!(nettoyer(raison, 120)));
    scene.insert("duree_ms".into(), json!(t0.elapsed().as_millis() as u64));
    let t = |k: &str| scene.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mut msg = format!("œil : {}", t("scene"));
    if !t("evenement").is_empty() {
        msg.push_str(&format!(" — {}", t("evenement")));
    }
    if !t("alerte").is_empty() {
        msg.push_str(&format!(" — ALERTE : {}", t("alerte")));
    }
    msg.push_str(&format!(
        " ({} éléments, {} ms)",
        scene.get("elements").and_then(|e| e.as_array()).map(Vec::len).unwrap_or(0),
        scene.get("duree_ms").and_then(|d| d.as_u64()).unwrap_or(0)
    ));
    let scene = Value::Object(scene);
    v.emettre("oeil", "scene", &msg, json!({"scene": scene}));
    scene
}

/// L'œil automatique (`ECRAN_VEILLE_OEIL=1`) : un regard à chaque changement notable, au plus un toutes les 5 s ;
/// jamais pendant une action ; un moteur injoignable est retenté après 5 min.
pub async fn boucle(v: Arc<Veille>) {
    let mut tic = tokio::time::interval(Duration::from_secs(1));
    loop {
        tic.tick().await;
        if !crate::qwen::actif() || crate::agir::action_en_cours() {
            continue;
        }
        let bouge = matches!(
            v.bus.etat.lock().unwrap_or_else(|p| p.into_inner()).etat_ecran().as_deref(),
            Some("activité" | "vidéo")
        );
        let Some(raison) = v.oeil.raison_auto(bouge) else { continue };
        let Some(regard) = v.oeil.prendre() else { continue };
        regarder(&v, &raison).await;
        drop(regard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port de `test_veille.py:OeilTest.test_masquer`.
    #[test]
    fn masquer_adresses_et_numeros() {
        assert_eq!(
            masquer("mail a.b+c\u{40}x-y.fr, code 2233551054, prix 12,50 € à 18:42, 185 600 tokens"),
            "mail [adresse mail], code [numéro], prix 12,50 € à 18:42, [numéro] tokens"
        );
        assert_eq!(masquer("rien à cacher : 1234 et a@b"), "rien à cacher : 1234 et a@b");
        assert_eq!(masquer("01 99 00 12 34"), "[numéro]");
        assert_eq!(masquer(""), "");
    }

    /// Port de `test_veille.py:OeilTest.test_extraire_json`.
    #[test]
    fn extraire_le_json_de_la_reponse() {
        assert_eq!(extraire_json("```json\n{\"a\": 1}\n```"), Some(json!({"a": 1})));
        assert_eq!(extraire_json("Voici : {\"a\": {\"b\": 2}} fin"), Some(json!({"a": {"b": 2}})));
        assert_eq!(extraire_json("<think>\nje {réfléchis}\n</think>\n{\"a\": 3}"), Some(json!({"a": 3})));
        assert_eq!(extraire_json("rien"), None);
    }

    /// Port de `test_veille.py:OeilTest.test_declencheurs` et de la règle « immobile ≠ figé ».
    #[test]
    fn declencheurs() {
        assert!(interesse("ecran", "fige"));
        assert!(!interesse("atspi", "texte"));
        let o = Oeil::nouveau();
        let ev = |src: &str, ev: &str, msg: &str, plus: Value| {
            let mut m = Map::new();
            for (k, v) in [("src", json!(src)), ("ev", json!(ev)), ("msg", json!(msg))] {
                m.insert(k.into(), v);
            }
            if let Value::Object(p) = plus {
                m.extend(p);
            }
            m
        };
        o.sur_evenement(&ev("fenetre", "activee", "…", json!({})));
        o.sur_evenement(&ev("ecran", "fige", "écran : immobile depuis 30 s", json!({"suspect": false})));
        let demande = || o.demande.lock().expect("verrou").clone();
        assert_eq!(demande().as_deref(), Some("…"), "l'immobilité d'un bureau ne déclenche rien");
        o.sur_evenement(&ev("ecran", "fige", "écran : FIGÉ depuis 30 s", json!({"suspect": true})));
        assert_eq!(demande().as_deref(), Some("écran : FIGÉ depuis 30 s"));
        // Premier regard : tout de suite ; un seul à la fois.
        assert_eq!(o.raison_auto(false).as_deref(), Some("écran : FIGÉ depuis 30 s"));
        assert_eq!(o.raison_auto(false), None, "la demande est consommée");
        let r = o.prendre().expect("œil libre");
        assert!(o.prendre().is_none(), "un seul regard à la fois");
        o.sur_evenement(&ev("atspi", "alerte", "dialogue : « Enregistrer ? »", json!({})));
        assert_eq!(o.raison_auto(true), None, "regard en cours : rien de plus");
        drop(r);
        assert_eq!(o.raison_auto(true), None, "moins de 5 s après le dernier regard");
        assert!(o.prendre().is_some());
    }

    /// Port de la partie « scène » de `test_veille.py:OeilTest.test_regard_publie_une_scene_structuree…`.
    #[test]
    fn scene_bornee_et_masquee() {
        let reponse = "```json\n{\"scene\": \"Un terminal affiche le résultat de tests\", \"type\": \"terminal\", \
                       \"elements\": [{\"type\": \"texte\", \"libelle\": \"Ran 16 tests\", \"zone\": \"bas\", \"etat\": null}, \
                       \"pas un dict\", {\"type\": \"champ\", \"libelle\": \"Email: jean.dupont@exemple.fr, code 2233551054\", \
                       \"zone\": \"centre\"}], \"evenement\": \"tests terminés\", \"alerte\": null, \
                       \"texte_cle\": [\"OK\", 12, \"prix 12,50 € à 18:42\"]}\n```";
        let s = normaliser(&extraire_json(reponse).expect("objet"));
        assert_eq!(s["scene"], "Un terminal affiche le résultat de tests");
        assert_eq!(
            s["elements"],
            json!([{"type": "texte", "libelle": "Ran 16 tests", "zone": "bas", "etat": null},
                   {"type": "champ", "libelle": "Email: [adresse mail], code [numéro]", "zone": "centre", "etat": null}])
        );
        assert_eq!(s["texte_cle"], json!(["OK", "prix 12,50 € à 18:42"]));
        assert_eq!(s["evenement"], "tests terminés");
        assert!(s["alerte"].is_null());
        let vide = normaliser(&json!({}));
        assert_eq!((vide["scene"].as_str(), vide["type"].as_str()), (Some("?"), Some("autre")));
        assert!(CONSIGNE.contains("JAMAIS lettre à lettre"));
    }

    /// I9 : l'image de l'écran ne part que vers un moteur de ce poste.
    #[test]
    fn le_moteur_de_vision_est_local_ou_refuse() {
        assert_eq!(moteur_local("http://127.0.0.1:8000"), Ok(("127.0.0.1".to_string(), 8000)));
        assert_eq!(moteur_local("http://127.0.0.1:8000/v1/"), Ok(("127.0.0.1".to_string(), 8000)));
        assert_eq!(moteur_local("localhost:9414"), Ok(("localhost".to_string(), 9414)));
        assert_eq!(moteur_local("http://[::1]:8000"), Ok(("::1".to_string(), 8000)));
        assert!(moteur_local("http://api.exemple.invalid:443").is_err(), "un service distant");
        assert!(moteur_local("http://10.0.0.10:8000").is_err(), "une autre machine du réseau");
        assert!(moteur_local("http://127.0.0.1.exemple.invalid:8000").is_err());
        assert!(moteur_local("http://127.0.0.1:port").is_err());
    }

    #[test]
    fn morceaux_http() {
        assert_eq!(dechunker(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), Ok(b"abcde".to_vec()));
        assert!(dechunker(b"zz\r\nabc").is_err());
    }
}
