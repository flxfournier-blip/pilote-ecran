//! La veille : l'écran en ÉVÉNEMENTS, jamais en image — le port en Rust de `pilote-ecran/veille.py` (12/11/2026).
//!
//! Une ligne JSON par événement dans `<dossier d'état>/veille.jsonl` (`ts`, `src`, `ev`, `msg` puis les champs de
//! la source), l'état instantané dans `etat.json`, et un pont HTTP en lecture (`veille/pont.rs`). Tout est en
//! LECTURE : aucune entrée n'est envoyée, aucune image n'est écrite, aucune réservation n'est prise.
//!
//! Sources (une tâche ou un fil chacune, aucune dans la boucle du lecteur AT-SPI) :
//! - `fenetre`, `dessin`, `ecran` : une connexion X11 à part (`fenetres.rs`) — fenêtres activée, ouverte, fermée,
//!   titre, géométrie ; zones redessinées (X Damage) ; calme / activité / vidéo / FIGÉ ;
//! - `atspi` : une connexion au bus d'accessibilité à part (`atspi.rs`) — focus, texte modifié par champ (jamais le
//!   contenu d'un champ éditable, jamais un mot de passe), alertes et dialogues, pages chargées ;
//! - `proc` : processus nés et morts (`proc.rs`) ; `gpu` : nvidia-smi (`gpu.rs`) ; `audio`, `micro` : pactl
//!   (`audio.rs`) ; `pilote` : STOP et réservation (`pilote.rs`) ; `devtools` : pages, console, exceptions
//!   (`devtools.rs`) ; `annonce` : ce qu'une appli maison déclare ; `oeil` : la scène vue par Qwen (`oeil.rs`) ;
//! - `veille` : démarrage, accessibilité des boîtes à outils activée si elle ne l'était pas (`accessibilite.rs`),
//!   pont de compatibilité ouvert, arrêt.
//!
//! Écarts voulus avec l'ancienne veille (carte 03 § 2.7 et § 9.2) : plus d'événement `atspi/modifie` (il ne servait
//! qu'à l'ancienne carte Python, 9 % du journal) ; `dessin` porte l'application dans `app` et le titre dans `titre`
//! (ils étaient inversés) ; une fenêtre fermée quitte `etat.dessin` ; FIGÉ ne compte que ce qui se VOIT (fenêtres
//! affichées, non recouvertes) au-dessus d'un seuil, pour qu'une fenêtre cachée qui se redessine ne l'empêche plus.

pub mod accessibilite;
pub mod atspi;
pub mod audio;
pub mod devtools;
pub mod etat;
pub mod fenetres;
pub mod gpu;
pub mod json;
pub mod oeil;
pub mod pilote;
pub mod pont;
pub mod proc;
pub mod texte;

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use crate::milieu::Milieu;
use crate::Partage;

use json::{dumps, Objet};

pub const FICHIER: &str = "veille.jsonl";
pub const FICHIER_ETAT: &str = "etat.json";
/// Au-delà, le journal est réduit à ses [`GARDER`] dernières lignes (contrôlé toutes les 200 lignes).
pub const MAX_OCTETS: u64 = 4_000_000;
pub const GARDER: usize = 3000;
/// Port du pont de l'ancienne veille : ses anciens clients (un terminal de paiement simulé…) n'en connaissent pas d'autre.
pub const PORT_COMPAT: u16 = 8792;
/// En essai, le port de compatibilité est celui du service + 50.
pub const DECALAGE_COMPAT_ESSAI: u16 = 50;

/// `YYYY-MM-DD HH:MM:SS`, heure locale : l'horodatage de l'ancien journal.
pub fn horodatage() -> String {
    crate::agir::gardes::horodatage_local(SystemTime::now()).replace('T', " ")
}

/// Espaces repliés, bords ôtés, coupé à `n` caractères (`veille.py:_nettoyer`).
pub fn nettoyer(s: &str, n: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect()
}

/// Les `n` premiers caractères (les `[:n]` de l'ancien code, sans couper un caractère en deux).
pub fn couper(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Libellé court d'un rôle AT-SPI dans un message (`veille.py:LIBELLES`) ; un rôle inconnu reste tel quel.
pub fn libelle(role: &str) -> &str {
    match role {
        "push button" | "toggle button" | "button" => "bouton",
        // « text box », « checkbox », « combobox », « radio », « tab » : les noms de rôle de GTK 4.
        "text" | "entry" | "text box" => "champ",
        "terminal" => "terminal",
        "link" => "lien",
        "menu item" | "menu" => "menu",
        "page tab" | "tab" => "onglet",
        "list item" | "tree item" => "élément",
        "combo box" | "combobox" => "liste",
        "check box" | "checkbox" => "case",
        "radio button" | "radio" => "radio",
        "table cell" => "cellule",
        "password text" => "mot de passe",
        "dialog" => "dialogue",
        "alert" | "alert dialog" => "alerte",
        "notification" => "notification",
        "document web" => "page",
        "heading" => "titre",
        "label" | "static" => "texte",
        "search box" => "recherche",
        "spin button" => "compteur",
        "" => "?",
        autre => autre,
    }
}

/// Une valeur que l'ancien bus n'écrivait pas (`v not in (None, "", [], {})`).
fn vide(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Un filtre `--src a,b` / `?src=a,b` : une entrée retient un événement par sa source (`gpu`), par son type
/// (`focus`) ou par les deux (`atspi/focus`). L'ancien filtre ne connaissait que la source : `--src focus`
/// (plateau.sh) ne retenait rien.
pub fn retenu(src: &str, ev: &str, filtre: &[String]) -> bool {
    filtre.is_empty()
        || filtre.iter().any(|f| {
            f == src
                || f == ev
                || f.split_once('/').map(|(s, e)| s == src && e == ev).unwrap_or(false)
        })
}

/// Le filtre d'une requête (`a,b`), vides ôtés.
pub fn filtre_depuis(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

struct Journal {
    n: u64,
    /// Vrai une fois `veille/arret` écrit : plus rien n'entre au journal, à l'état ni au flux (recette release du
    /// 04/12 : un guetteur, le fil des processus, écrivait encore une ligne après « veille arrêtée », et le journal ne
    /// finissait plus sur elle).
    ferme: bool,
}

/// Le bus : une ligne par événement dans le journal, l'état instantané tenu à jour, les abonnés du flux servis.
pub struct Bus {
    pub fichier: PathBuf,
    journal: Mutex<Journal>,
    pub etat: Mutex<etat::Etat>,
    diffusion: broadcast::Sender<Arc<str>>,
    max_octets: u64,
    garder: usize,
}

/// Les lignes UTF-8 valides d'un journal lu en octets (une ligne abîmée est sautée, jamais la lecture entière).
fn lignes_lisibles(contenu: &[u8]) -> impl Iterator<Item = &str> {
    contenu
        .split(|b| *b == b'\n')
        .filter_map(|l| std::str::from_utf8(l).ok())
        .filter(|l| !l.trim().is_empty())
}

impl Bus {
    pub fn nouveau(fichier: PathBuf) -> Self {
        Bus::avec_rotation(fichier, MAX_OCTETS, GARDER)
    }

    pub fn avec_rotation(fichier: PathBuf, max_octets: u64, garder: usize) -> Self {
        Bus {
            fichier,
            journal: Mutex::new(Journal { n: 0, ferme: false }),
            etat: Mutex::new(etat::Etat::default()),
            // 500 lignes d'avance par abonné, comme la file de l'ancien pont ; au-delà, l'abonné lent perd des lignes.
            diffusion: broadcast::channel(500).0,
            max_octets,
            garder,
        }
    }

    pub fn abonner(&self) -> broadcast::Receiver<Arc<str>> {
        self.diffusion.subscribe()
    }

    /// Publie un événement : `{ts, src, ev, msg, …champs}` (champs vides omis). Rend l'événement.
    pub fn emettre(&self, src: &str, ev: &str, msg: &str, champs: Value) -> Map<String, Value> {
        let ts = horodatage();
        let mut d = Map::new();
        let mut ligne = Objet::nouveau()
            .champ("ts", &ts)
            .champ("src", src)
            .champ("ev", ev)
            .champ("msg", msg);
        for (k, v) in [("ts", json!(ts)), ("src", json!(src)), ("ev", json!(ev)), ("msg", json!(msg))] {
            d.insert(k.into(), v);
        }
        if let Value::Object(c) = champs {
            for (k, v) in c {
                if vide(&v) || d.contains_key(&k) {
                    continue;
                }
                ligne = ligne.champ(&k, &v);
                d.insert(k, v);
            }
        }
        let ligne = ligne.fin();
        {
            let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
            if j.ferme {
                return d;
            }
            j.ferme = src == "veille" && ev == "arret";
            // Le journal ne doit jamais empêcher un événement d'atteindre l'état et le flux : erreurs avalées.
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.fichier) {
                let _ = f.write_all(format!("{ligne}\n").as_bytes());
            }
            j.n += 1;
            if j.n.is_multiple_of(200) {
                self.tourner();
            }
            self.etat.lock().unwrap_or_else(|e| e.into_inner()).maj(&d);
        }
        let _ = self.diffusion.send(Arc::from(ligne));
        d
    }

    /// Réduit le journal à ses dernières lignes s'il dépasse la taille permise. Rend vrai s'il a tourné.
    pub fn tourner(&self) -> bool {
        let taille = std::fs::metadata(&self.fichier).map(|m| m.len()).unwrap_or(0);
        if taille < self.max_octets {
            return false;
        }
        // En OCTETS (relecture du 12/11) : un seul octet non UTF-8 (écriture coupée, fichier hérité) faisait échouer
        // la lecture entière — plus aucune rotation, un fichier qui grossit sans fin sur le tmpfs. Les lignes illisibles
        // sont retirées à la rotation.
        let Ok(contenu) = std::fs::read(&self.fichier) else {
            return false;
        };
        let lignes: Vec<&str> = lignes_lisibles(&contenu).collect();
        let debut = lignes.len().saturating_sub(self.garder);
        let tmp = self.fichier.with_extension(format!("jsonl.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, format!("{}\n", lignes[debut..].join("\n"))).is_err() {
            return false;
        }
        std::fs::rename(&tmp, &self.fichier).is_ok()
    }

    /// Les `n` derniers événements retenus par le filtre, du plus ancien au plus récent (`GET /evenements`).
    pub fn evenements(&self, n: usize, filtre: &[String]) -> Vec<Value> {
        let Ok(contenu) = std::fs::read(&self.fichier) else {
            return vec![];
        };
        let mut sortie = vec![];
        let lignes: Vec<&str> = lignes_lisibles(&contenu).collect();
        for l in lignes.into_iter().rev() {
            let Ok(d) = serde_json::from_str::<Value>(l) else {
                continue;
            };
            let (src, ev) = (
                d.get("src").and_then(|v| v.as_str()).unwrap_or(""),
                d.get("ev").and_then(|v| v.as_str()).unwrap_or(""),
            );
            if retenu(src, ev, filtre) {
                sortie.push(d);
                if sortie.len() >= n {
                    break;
                }
            }
        }
        sortie.reverse();
        sortie
    }

    /// L'état instantané, en JSON.
    pub fn instantane(&self) -> String {
        self.etat.lock().unwrap_or_else(|e| e.into_inner()).instantane(&horodatage())
    }
}

/// Les réglages de la veille, lus UNE fois dans l'environnement.
#[derive(Clone, Debug, PartialEq)]
pub struct Reglages {
    /// `ECRAN_VEILLE=0` éteint toute la veille (ni journal, ni état, ni port de compatibilité) : pour essayer le
    /// service À CÔTÉ de l'ancienne veille sans écrire à deux dans `veille.jsonl` et `etat.json`.
    pub active: bool,
    /// Port de compatibilité (l'ancien pont 8792) ; `None` = pas d'écoute.
    pub port_compat: Option<u16>,
    /// Pourquoi le port de compatibilité n'est pas ouvert, quand il ne l'est pas.
    pub compat_refuse: Option<String>,
    /// La commande `nvidia-smi` (ou sa doublure d'essai) ; `None` = source GPU coupée.
    pub nvidia_smi: Option<String>,
    /// La commande `pactl` (ou sa doublure d'essai) ; `None` = sources audio et micro coupées.
    pub pactl: Option<String>,
    /// Secondes sans rien qui change à l'écran avant « figé ».
    pub fige_apres: f64,
    /// L'œil regarde tout seul à chaque changement notable (éteint par défaut, comme depuis le 09/10).
    pub oeil_auto: bool,
}

impl Reglages {
    pub fn depuis_env(essai: bool, port: u16) -> Self {
        Reglages::depuis(|k| std::env::var(k).ok(), essai, port)
    }

    /// `var` rend la valeur d'une variable d'environnement (injectée pour les tests).
    pub fn depuis(var: impl Fn(&str) -> Option<String>, essai: bool, port: u16) -> Self {
        let lue = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let coupe = |k: &str| matches!(lue(k).as_deref(), Some("0" | "non" | "off"));
        // Port de compatibilité : ECRAN_PORT_VEILLE ; défaut 8792 sur le poste, port + 50 en essai ; jamais un port
        // du poste en essai (règle S2), jamais le port du service lui-même.
        let (mut port_compat, mut compat_refuse) = (None, None);
        match lue("ECRAN_PORT_VEILLE").as_deref() {
            Some("0" | "non" | "off") => compat_refuse = Some("coupé par ECRAN_PORT_VEILLE".to_string()),
            Some(v) => match v.parse::<u16>().ok().filter(|p| *p > 0) {
                Some(p) => port_compat = Some(p),
                None => compat_refuse = Some(format!("ECRAN_PORT_VEILLE={v} : port invalide")),
            },
            None if essai => match port.checked_add(DECALAGE_COMPAT_ESSAI) {
                Some(p) => port_compat = Some(p),
                None => compat_refuse = Some(format!("port {port} + {DECALAGE_COMPAT_ESSAI} hors plage")),
            },
            None => port_compat = Some(PORT_COMPAT),
        }
        if let Some(p) = port_compat {
            if essai && crate::milieu::PORTS_DU_POSTE.contains(&p) {
                port_compat = None;
                compat_refuse = Some(format!("essai : le port {p} est celui d'un service du poste"));
            } else if p == port {
                port_compat = None;
                compat_refuse = Some(format!("le port {p} est déjà celui du service"));
            }
        }
        // Sources matérielles : facultatives ; en essai, seulement sur une doublure donnée explicitement (jamais le
        // micro ni la carte du poste depuis un banc).
        let commande = |cle_cmd: &str, cle_coupe: &str, defaut: &str| -> Option<String> {
            if coupe(cle_coupe) {
                return None;
            }
            lue(cle_cmd).or_else(|| (!essai).then(|| defaut.to_string()))
        };
        // Le délai « figé » ne se raccourcit qu'en essai (le simuler sans attendre 30 s).
        let fige_apres = lue("ECRAN_VEILLE_FIGE_S")
            .filter(|_| essai)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 2.0)
            .unwrap_or(fenetres::FIGE_APRES);
        Reglages {
            active: !coupe("ECRAN_VEILLE"),
            port_compat,
            compat_refuse,
            nvidia_smi: commande("ECRAN_VEILLE_NVIDIA_SMI", "ECRAN_VEILLE_GPU", "nvidia-smi"),
            pactl: commande("ECRAN_VEILLE_PACTL", "ECRAN_VEILLE_AUDIO", "pactl"),
            fige_apres,
            oeil_auto: matches!(lue("ECRAN_VEILLE_OEIL").as_deref(), Some("1"))
                || matches!(lue("PILOTE_VEILLE_IMAGES").as_deref(), Some("1")),
        }
    }
}

/// Ce que la veille retient du milieu du service : son dossier d'état, son affichage, son port.
#[derive(Clone, Debug)]
pub struct Lieu {
    pub dossiers: crate::agir::gardes::Dossiers,
    /// `DISPLAY` tel que reçu par le service (jamais remplacé).
    pub display: Option<String>,
    pub port: u16,
}

impl Lieu {
    pub fn depuis(m: &Milieu) -> Self {
        Lieu { dossiers: m.dossiers.clone(), display: m.display.clone(), port: m.port }
    }
}

pub struct Veille {
    pub bus: Bus,
    pub partage: Partage,
    pub lieu: Lieu,
    pub reglages: Reglages,
    pub oeil: oeil::Oeil,
    /// Ce que les applis maison déclarent afficher (`POST /annonce`), par titre ou par appli : pour ne publier
    /// un événement que si le contenu change.
    annonces: Mutex<HashMap<String, Value>>,
}

static VEILLE: OnceLock<Arc<Veille>> = OnceLock::new();

/// La veille du service (`None` tant qu'elle n'est pas démarrée, et dans les tests unitaires).
pub fn get() -> Option<&'static Arc<Veille>> {
    VEILLE.get()
}

impl Veille {
    pub fn nouvelle(lieu: Lieu, reglages: Reglages, partage: Partage) -> Self {
        let _ = std::fs::create_dir_all(&lieu.dossiers.etat);
        Veille {
            bus: Bus::nouveau(lieu.dossiers.chemin(FICHIER)),
            partage,
            lieu,
            reglages,
            oeil: oeil::Oeil::nouveau(),
            annonces: Mutex::new(HashMap::new()),
        }
    }

    /// Publie un événement (et prévient l'œil, qui regarde à chaque changement notable quand il est allumé).
    pub fn emettre(&self, src: &str, ev: &str, msg: &str, champs: Value) -> Map<String, Value> {
        let d = self.bus.emettre(src, ev, msg, champs);
        self.oeil.sur_evenement(&d);
        d
    }

    /// Une appli maison déclare ce qu'elle affiche (corps déjà borné par `pont::borner_annonce`) : un événement
    /// `annonce/affiche` si le contenu change, et la déduction notée sur ses fenêtres. Rend vrai si ça a changé.
    pub fn annoncer(&self, annonce: &Value) -> bool {
        let t = |k: &str| annonce.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let (app, titre) = (nettoyer(&t("app"), 60), nettoyer(&t("titre"), 100));
        let lignes: Vec<String> = annonce
            .get("lignes")
            .and_then(|l| l.as_array())
            .map(|l| l.iter().filter_map(|x| x.as_str()).map(|s| nettoyer(s, 160)).take(40).collect())
            .unwrap_or_default();
        let etat = annonce.get("etat").filter(|e| e.is_object()).cloned().unwrap_or_else(|| json!({}));
        let contenu = json!({"lignes": lignes, "etat": etat});
        let cle = if titre.is_empty() { app.clone() } else { titre.clone() };
        if cle.is_empty() {
            return false;
        }
        {
            let mut a = self.annonces.lock().unwrap_or_else(|e| e.into_inner());
            if a.get(&cle) == Some(&contenu) {
                return false;
            }
            for k in [&app, &titre] {
                if !k.is_empty() {
                    a.insert(k.clone(), contenu.clone());
                }
            }
            if a.len() > 200 {
                a.clear();
            }
        }
        let resume = couper(&lignes.iter().filter(|l| !l.is_empty()).cloned().collect::<Vec<_>>().join(" / "), 160);
        let qui = if app.is_empty() { titre.as_str() } else { app.as_str() };
        let mut msg = format!("{qui} affiche : {resume}");
        if etat.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            msg.push_str(&format!(" — {}", couper(&dumps(&etat), 80)));
        }
        self.emettre("annonce", "affiche", &msg, json!({"app": app, "titre": titre, "lignes": lignes, "etat": etat}));
        self.bus
            .etat
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .deduction(&titre, &format!("déclare : {resume}"));
        true
    }

    /// Écrit `etat.json` (atomiquement) si l'état a changé depuis la dernière écriture.
    pub fn ecrire_etat(&self) {
        let contenu = {
            let mut e = self.bus.etat.lock().unwrap_or_else(|e| e.into_inner());
            if !e.sale {
                return;
            }
            e.sale = false;
            e.instantane(&horodatage())
        };
        let _ = crate::agir::gardes::ecrire_atomique(&self.lieu.dossiers, FICHIER_ETAT, &contenu);
    }

    /// La fin du service : l'événement `veille/arret`, puis le dernier état sur disque.
    pub fn arreter(&self) {
        self.emettre("veille", "arret", "veille arrêtée", json!({}));
        self.ecrire_etat();
    }
}

/// `POST /annonce` reçu par le pont : la veille en fait un événement (sans effet si elle n'est pas démarrée).
pub fn annoncer(annonce: &Value) {
    if let Some(v) = get() {
        v.annoncer(annonce);
    }
}

/// Démarre la veille dans le service : le bus, puis chaque source dans sa tâche (ou son fil). À appeler une fois,
/// AVANT le pont HTTP (ses routes lisent [`get`]). Rend `None` si elle est éteinte (`ECRAN_VEILLE=0`) : rien n'est
/// alors écrit ni écouté, ses routes répondent 503.
pub fn demarrer(
    milieu: &'static Milieu,
    partage: Partage,
    devtools: Arc<crate::devtools::Devtools>,
) -> Option<Arc<Veille>> {
    let reglages = Reglages::depuis_env(milieu.essai, milieu.port);
    if !reglages.active {
        eprintln!("veille éteinte (ECRAN_VEILLE=0) : ni veille.jsonl, ni etat.json, ni port de compatibilité");
        return None;
    }
    let v = Arc::new(Veille::nouvelle(Lieu::depuis(milieu), reglages, partage));
    if VEILLE.set(v.clone()).is_err() {
        return VEILLE.get().cloned();
    }
    let r = &v.reglages;
    let liste = |quoi: &[(&str, bool)]| -> String {
        quoi.iter().filter(|(_, ok)| *ok).map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
    };
    v.emettre(
        "veille",
        "demarrage",
        &format!(
            "veille démarrée (pid {}) : {}",
            std::process::id(),
            liste(&[
                ("fenêtres", true),
                ("AT-SPI", true),
                ("processus", true),
                ("GPU", r.nvidia_smi.is_some()),
                ("audio", r.pactl.is_some()),
                ("pilote", true),
                ("écran", true),
                ("DevTools", !devtools.ports.is_empty()),
                ("œil", r.oeil_auto),
            ])
        ),
        json!({}),
    );
    // Fenêtres, redessins, activité de l'écran : un fil bloquant, sa propre connexion X11.
    {
        let v = v.clone();
        let _ = std::thread::Builder::new()
            .name("veille-x11".into())
            .spawn(move || fenetres::fil(v));
    }
    tokio::spawn(accessibilite::activer(v.clone()));
    tokio::spawn(atspi::boucle(v.clone()));
    tokio::spawn(proc::boucle(v.clone()));
    tokio::spawn(pilote::boucle(v.clone()));
    tokio::spawn(devtools::boucle(v.clone(), devtools));
    if let Some(cmd) = r.nvidia_smi.clone() {
        tokio::spawn(gpu::boucle(v.clone(), cmd));
    }
    if let Some(cmd) = r.pactl.clone() {
        tokio::spawn(audio::boucle(v.clone(), cmd));
    }
    if r.oeil_auto {
        tokio::spawn(oeil::boucle(v.clone()));
    }
    // L'état instantané sur disque : au plus une écriture par seconde, seulement s'il a changé.
    {
        let v = v.clone();
        tokio::spawn(async move {
            let mut tic = tokio::time::interval(Duration::from_secs(1));
            loop {
                tic.tick().await;
                v.ecrire_etat();
            }
        });
    }
    // L'arrêt demandé (systemd, `banc.sh demonter`) est guetté par le service (`main.rs`, `guetter_l_arret`), qui
    // appelle [`Veille::arreter`] : `veille/arret`, puis le dernier état.
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une veille sans service : son dossier d'état est un dossier temporaire, jamais celui du poste.
    fn veille() -> (tempfile::TempDir, Veille) {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let lieu = Lieu {
            dossiers: crate::agir::gardes::Dossiers {
                etat: d.path().to_path_buf(),
                reel: d.path().join("jamais-le-dossier-reel"),
            },
            display: None,
            port: 8903,
        };
        let partage = Arc::new(tokio::sync::RwLock::new(crate::modele::Bureau::nouveau()));
        let v = Veille::nouvelle(lieu, Reglages::depuis(|_| None, true, 8903), partage);
        (d, v)
    }

    fn journal(v: &Veille) -> Vec<Value> {
        std::fs::read_to_string(&v.bus.fichier)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// `POST /annonce` (le TPE simulé) : un événement seulement quand le contenu change, la déduction sur la fenêtre.
    #[test]
    fn annonce_publiee_seulement_si_elle_change() {
        let (_d, v) = veille();
        v.emettre("fenetre", "ouverte", "…", json!({"app": "Tk", "titre": "TPE simulé", "pid": 7, "wid": "0x5"}));
        let annonce = json!({"app": "tpe_simule", "titre": "TPE simulé", "lignes": ["12,50 EUR", "", "Insérez la carte"],
                             "etat": {"etape": "attente", "montant_cts": 1250}});
        assert!(v.annoncer(&annonce), "première annonce");
        assert!(!v.annoncer(&annonce), "la même : rien de nouveau");
        let j = journal(&v);
        let affiches: Vec<&Value> = j.iter().filter(|e| e["src"] == "annonce").collect();
        assert_eq!(affiches.len(), 1);
        assert_eq!(
            affiches[0]["msg"],
            "tpe_simule affiche : 12,50 EUR / Insérez la carte — {\"etape\": \"attente\", \"montant_cts\": 1250}"
        );
        assert_eq!(affiches[0]["ev"], "affiche");
        assert_eq!(affiches[0]["lignes"], json!(["12,50 EUR", "", "Insérez la carte"]));
        assert_eq!(affiches[0]["etat"]["etape"], "attente");
        let etat: Value = serde_json::from_str(&v.bus.instantane()).expect("état");
        assert_eq!(etat["fenetres"]["0x5"]["deduction"], "déclare : 12,50 EUR / Insérez la carte");
        let mut autre = annonce.clone();
        autre["lignes"] = json!(["PAIEMENT ACCEPTÉ"]);
        assert!(v.annoncer(&autre), "le contenu a changé");
        assert!(!v.annoncer(&json!({"lignes": ["sans app ni titre"]})), "ni appli ni titre : rien");
        // Bornes de l'ancien pont : 40 lignes de 160 caractères au plus.
        let longue = json!({"app": "x", "lignes": (0..60).map(|_| "y".repeat(400)).collect::<Vec<_>>()});
        assert!(v.annoncer(&longue));
        let j = journal(&v);
        let derniere = j.last().expect("un événement");
        assert_eq!(derniere["lignes"].as_array().map(Vec::len), Some(40));
        assert_eq!(derniere["lignes"][0].as_str().map(|s| s.len()), Some(160));
    }

    /// `etat.json` : écrit atomiquement, seulement quand l'état a changé ; `arreter` laisse la trace de l'arrêt.
    #[test]
    fn etat_json_ecrit_seulement_s_il_change() {
        let (d, v) = veille();
        let fichier = d.path().join(FICHIER_ETAT);
        v.ecrire_etat();
        assert!(!fichier.exists(), "rien n'est arrivé : rien à écrire");
        v.emettre("pilote", "stop", "pilote : STOP posé ([vigie] clic)", json!({"stop": "[vigie] clic"}));
        v.ecrire_etat();
        let lu: Value = serde_json::from_str(&std::fs::read_to_string(&fichier).expect("etat.json")).expect("JSON");
        assert_eq!(lu["pilote"]["stop"], "[vigie] clic");
        assert_eq!(lu["derniers"][0]["msg"], "pilote : STOP posé ([vigie] clic)");
        std::fs::remove_file(&fichier).expect("retrait");
        v.ecrire_etat();
        assert!(!fichier.exists(), "état inchangé : pas de réécriture");
        v.arreter();
        assert!(fichier.exists(), "l'arrêt écrit le dernier état");
        let j = journal(&v);
        assert_eq!(j.last().map(|e| (e["src"].clone(), e["ev"].clone())), Some((json!("veille"), json!("arret"))));
        assert!(d.path().read_dir().expect("dossier").flatten().all(|f| !f.file_name().to_string_lossy().contains(".tmp.")));
    }

    fn bus() -> (tempfile::TempDir, Bus) {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let b = Bus::nouveau(d.path().join("veille.jsonl"));
        (d, b)
    }

    /// Port de `test_veille.py:Bus.test_ligne_json_et_champs_vides_omis`.
    #[test]
    fn ligne_json_et_champs_vides_omis() {
        let (_d, b) = bus();
        let d = b.emettre("gpu", "charge", "GPU : fort (70 %)", json!({"util": 70, "vide": "", "rien": null, "liste": []}));
        let brut = std::fs::read_to_string(&b.fichier).expect("journal");
        let derniere = brut.lines().last().expect("une ligne");
        let ligne: Value = serde_json::from_str(derniere).expect("JSON");
        assert_eq!(ligne["msg"], "GPU : fort (70 %)");
        assert_eq!(ligne["util"], 70);
        assert!(ligne.get("vide").is_none() && ligne.get("rien").is_none() && ligne.get("liste").is_none());
        let ts = ligne["ts"].as_str().expect("ts");
        assert_eq!(ts.len(), 19, "{ts}");
        assert!(ts.as_bytes()[10] == b' ' && ts.as_bytes()[4] == b'-' && ts.as_bytes()[13] == b':', "{ts}");
        assert_eq!(d["src"], "gpu");
        // La forme de l'ancien journal, pour qui le lit au `grep` : ts, src, ev, msg d'abord, `": "` et `", "`.
        assert!(
            derniere.starts_with(&format!(r#"{{"ts": "{ts}", "src": "gpu", "ev": "charge", "msg": "GPU : fort (70 %)""#)),
            "{derniere}"
        );
        assert!(derniere.ends_with(r#", "util": 70}"#), "{derniere}");
    }

    /// Relecture du 12/11 : un octet non UTF-8 au milieu du journal ne vide plus `/evenements` et ne bloque plus la
    /// rotation (la ligne abîmée est sautée, puis retirée à la rotation).
    #[test]
    fn un_octet_illisible_ne_vide_ni_ne_bloque_le_journal() {
        use std::io::Write;
        let d = tempfile::tempdir().expect("dossier temporaire");
        let b = Bus::avec_rotation(d.path().join("veille.jsonl"), 2000, 5);
        b.emettre("proc", "plus", "processus : + avant", json!({}));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&b.fichier)
            .and_then(|mut f| f.write_all(b"{\"ts\": \"x\", \"msg\": \"coup\xc3\"}\n\xff\n"))
            .expect("octets abîmés");
        b.emettre("proc", "plus", "processus : + apres", json!({}));
        let ev = b.evenements(10, &[]);
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev.last().map(|e| e["msg"].clone()), Some(json!("processus : + apres")));
        for i in 0..60 {
            b.emettre("proc", "plus", &format!("processus : + x{i}"), json!({}));
        }
        assert!(b.tourner(), "la rotation se fait malgré l'octet invalide");
        let brut = std::fs::read(&b.fichier).expect("journal");
        assert!(std::str::from_utf8(&brut).is_ok(), "les lignes abîmées sont retirées");
        assert_eq!(b.evenements(10, &[]).len(), 5);
    }

    /// Recette release du 04/12 (C42) : après « veille arrêtée », un guetteur encore vivant n'écrit plus rien.
    #[test]
    fn le_journal_finit_sur_veille_arretee() {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let b = Bus::avec_rotation(d.path().join("veille.jsonl"), 2000, 5);
        b.emettre("proc", "plus", "processus : + avant", json!({}));
        b.emettre("veille", "arret", "veille arrêtée", json!({}));
        b.emettre("proc", "moins", "processus : − python3", json!({}));
        let ev = b.evenements(10, &[]);
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev.last().map(|e| e["msg"].clone()), Some(json!("veille arrêtée")));
    }

    /// Port de `test_veille.py:Bus.test_rotation_garde_les_dernieres_lignes`.
    #[test]
    fn rotation_garde_les_dernieres_lignes() {
        let d = tempfile::tempdir().expect("dossier temporaire");
        let b = Bus::avec_rotation(d.path().join("veille.jsonl"), 2000, 5);
        for i in 0..60 {
            b.emettre("proc", "plus", &format!("processus : + x{i}"), json!({}));
        }
        assert!(b.tourner());
        let brut = std::fs::read_to_string(&b.fichier).expect("journal");
        let lignes: Vec<&str> = brut.lines().collect();
        assert_eq!(lignes.len(), 5);
        assert!(lignes[4].contains("x59"), "{}", lignes[4]);
        assert!(!b.tourner(), "sous la taille permise : rien à faire");
    }

    #[test]
    fn evenements_filtres_et_flux() {
        let (_d, b) = bus();
        let mut abonne = b.abonner();
        b.emettre("gpu", "charge", "GPU : fort", json!({"util": 70, "bande": "fort", "mem": 1}));
        b.emettre("ecran", "etat", "écran : calme", json!({"etat": "calme", "pct": 0.0}));
        b.emettre("atspi", "focus", "focus : champ « Nom » (gedit)", json!({"app": "gedit"}));
        let evs = b.evenements(5, &filtre_depuis("ecran"));
        assert_eq!(evs.iter().map(|e| e["ev"].as_str().unwrap_or("")).collect::<Vec<_>>(), ["etat"]);
        assert_eq!(b.evenements(2, &[]).len(), 2);
        assert_eq!(b.evenements(2, &[])[1]["src"], "atspi", "du plus ancien au plus récent");
        // Le filtre par type d'événement (`--src fenetre,focus,pilote,proc` de plateau.sh).
        assert_eq!(b.evenements(9, &filtre_depuis("focus, pilote")).len(), 1);
        assert_eq!(b.evenements(9, &filtre_depuis("atspi/focus")).len(), 1);
        assert_eq!(b.evenements(9, &filtre_depuis("atspi/texte")).len(), 0);
        let premiere = abonne.try_recv().expect("le flux reçoit chaque ligne");
        assert!(premiere.contains(r#""src": "gpu""#), "{premiere}");
        let etat: Value = serde_json::from_str(&b.instantane()).expect("état");
        assert_eq!(etat["gpu"]["bande"], "fort");
    }

    #[test]
    fn reglages_du_poste_et_de_l_essai() {
        let rien = |_: &str| None::<String>;
        // Sur le poste : le port de l'ancienne veille, nvidia-smi et pactl.
        let poste = Reglages::depuis(rien, false, 8793);
        assert!(poste.active);
        assert_eq!(poste.port_compat, Some(8792));
        assert_eq!(poste.nvidia_smi.as_deref(), Some("nvidia-smi"));
        assert_eq!(poste.pactl.as_deref(), Some("pactl"));
        assert_eq!(poste.fige_apres, 30.0);
        assert!(!poste.oeil_auto);
        // En essai : port + 50, ni carte graphique ni audio du poste, jamais un port du poste.
        let essai = Reglages::depuis(rien, true, 8903);
        assert_eq!(essai.port_compat, Some(8953));
        assert_eq!((essai.nvidia_smi, essai.pactl), (None, None));
        let force = Reglages::depuis(
            |k| match k {
                "ECRAN_PORT_VEILLE" => Some("8792".into()),
                "ECRAN_VEILLE_NVIDIA_SMI" => Some("/tmp/doublure".into()),
                "ECRAN_VEILLE_FIGE_S" => Some("6".into()),
                _ => None,
            },
            true,
            8903,
        );
        assert_eq!(force.port_compat, None, "8792 refusé en essai");
        assert!(force.compat_refuse.is_some());
        assert_eq!(force.nvidia_smi.as_deref(), Some("/tmp/doublure"));
        assert_eq!(force.fige_apres, 6.0);
        // Sur le poste, le délai « figé » ne se raccourcit pas ; les sources se coupent une à une.
        let coupe = Reglages::depuis(
            |k| match k {
                "ECRAN_VEILLE_FIGE_S" => Some("6".into()),
                "ECRAN_VEILLE_GPU" | "ECRAN_PORT_VEILLE" => Some("0".into()),
                _ => None,
            },
            false,
            8793,
        );
        assert!(!Reglages::depuis(|k| (k == "ECRAN_VEILLE").then(|| "0".to_string()), false, 8793).active);
        assert_eq!(coupe.fige_apres, 30.0);
        assert_eq!(coupe.nvidia_smi, None);
        assert_eq!(coupe.port_compat, None);
        assert_eq!(coupe.pactl.as_deref(), Some("pactl"));
    }

    #[test]
    fn nettoyer_libelle_et_filtre() {
        assert_eq!(nettoyer("  a\n\n b\tc  ", 3), "a b");
        assert_eq!(libelle("push button"), "bouton");
        assert_eq!((libelle("text box"), libelle("entry")), ("champ", "champ"), "GTK 4 et GTK 3");
        assert_eq!(libelle("terminal"), "terminal");
        assert_eq!(libelle("rôle-inconnu"), "rôle-inconnu");
        assert_eq!(libelle(""), "?");
        assert!(retenu("gpu", "charge", &[]));
        assert!(!retenu("gpu", "charge", &filtre_depuis("ecran,audio")));
    }
}
