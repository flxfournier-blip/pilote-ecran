//! Les surveillances sous Windows (lot L5) — le pendant de `cli/src/api/surveillance.rs` : `ecran api surveiller
//! NOM …`, `surveiller NOM --pause|--reprendre|--arreter`, `surveillances [--tour]`, `connexion NOM`, et le crochet de
//! `relancer NOM --comparer [--valeurs]`, de `oublier` et de `garder --remplacer`. Le même stockage
//! (`%LOCALAPPDATA%\pilote-ecran\api\surveillances.json`, `releves\`), la même logique (`ecran_commun::api::
//! surveillance` et `comparer`).
//!
//! Ce qui diffère de Linux, parce que la réservation et le STOP vivent dans le service : ils se lisent à la relance
//! (code 3 : le tour est gelé ; code 4 : reporté), et chaque relance rend la réservation qu'elle a prise (`--rendre`).
//! Pas d'état de l'écran : l'utilisateur est « actif » si sa dernière entrée clavier ou souris a moins de 2 minutes
//! (`GetLastInputInfo`, qui compte aussi les gestes d'`ecran` ; `ECRAN_SANS_ENTREE_ESSAI` l'impose aux essais, hors
//! du dossier réel) — le tour est alors reporté. Le journal de chaque relance est celui du service. Une
//! notification part seulement si `%LOCALAPPDATA%\pilote-ecran\ntfy_topic` existe (curl, le sujet sur son entrée
//! standard) ; hors du dossier réel (`PILOTE_ETAT`), une ligne dans `notifications.ndjson`, jamais envoyée.
//! Planification documentée, jamais posée par l'outil :
//! `schtasks /Create /TN "ecran surveillances" /SC MINUTE /MO 15 /TR "<chemin>\ecran.exe api surveillances --tour"`.
//!
//! Portable (deux appels Win32 seulement : l'heure locale et la dernière entrée) : compilé et éprouvé aussi sous
//! Linux (`cargo test`, et `bout_en_bout_surveillances` au banc).
#![cfg_attr(not(windows), allow(dead_code))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ecran_commun::api::politesse::Horloge;
use ecran_commun::api::surveillance::{self as sv, Communes, Moyens, Notification, Surveillance};
use ecran_commun::api::{court, dossier, plage};
use ecran_commun::{forme, Code, Effet, Enveloppe, Livraison, Preuve};
use serde_json::{json, Value};

use crate::api_local;
use crate::client::Api;
use crate::trafic::Sortie;
use crate::{devtools, etat, navigateur};

/// La variable de l'horloge d'essai (hors du dossier réel seulement).
const HORLOGE_ESSAI: &str = "ECRAN_SURVEILLANCES_HORLOGE";

/// Une option commune donnée sur la ligne, que ces sous-verbes ne prennent pas.
fn autre(a: &Api) -> Option<&'static str> {
    [
        ("--brut", a.brut),
        ("--valeurs", a.valeurs),
        ("--remplacer", a.remplacer),
        ("--navigateur", a.navigateur.is_some()),
        ("--delai", a.delai_s.is_some()),
        ("--site", !a.sites.is_empty()),
        ("--csv", a.csv.is_some()),
        ("--vers", a.vers.is_some()),
        ("--pour", a.pour.is_some()),
        ("--toutes-pages", a.toutes_pages),
        ("--max-pages", a.max_pages.is_some()),
        ("--pause", a.pause_s.is_some()),
        ("--liste", a.liste.is_some()),
        ("--comparer", a.comparer),
        ("--rendre", a.rendre),
    ]
    .into_iter()
    .find_map(|(o, donnee)| donnee.then_some(o))
}

fn communes(a: &Api) -> Communes<'_> {
    Communes {
        champs: &a.champs,
        parametres: &a.parametres,
        reprendre: a.reprendre,
        ecrire: a.ecrire,
        autre: autre(a),
    }
}

/// `api surveiller|surveillances|connexion …` (`api_local::SOUS_VERBES`).
pub fn analyser(quoi: &str, reste: &[String], a: &mut Api) -> Option<Result<(), String>> {
    if !matches!(quoi, "surveiller" | "surveillances" | "connexion") {
        return None;
    }
    let r = sv::lire_ligne(quoi, reste, &communes(a));
    Some(r.map(|(nom, o)| {
        a.nom = nom;
        a.surveillance = Some(o);
    }))
}

/// `relancer --comparer` : une lecture comparée au relevé gardé ; `--reprendre` : avec `politesse` et `surveiller`.
pub fn valider(a: &Api) -> Result<(), String> {
    if a.reprendre && !matches!(a.quoi.as_str(), "politesse" | "surveiller") {
        return Err("--reprendre va avec `api politesse SITE` et `api surveiller NOM`".into());
    }
    if !a.comparer {
        return Ok(());
    }
    if a.quoi != "relancer" {
        return Err("--comparer va avec `api relancer`".into());
    }
    let refus = [
        ("--brut", a.brut),
        ("--csv", a.csv.is_some()),
        ("--vers", a.vers.is_some()),
        ("--pour", a.pour.is_some()),
        ("--toutes-pages", a.toutes_pages),
        ("--ecrire", a.ecrire),
    ];
    match refus.into_iter().find(|(_, donnee)| *donnee) {
        Some((o, _)) => Err(format!("--comparer ne va pas avec {o} : une lecture, comparée au relevé gardé")),
        None => Ok(()),
    }
}

/// Les sous-verbes de ce lot, entièrement ici (`api_local::LOCAUX`).
pub fn executer_local(a: &Api) -> Option<i32> {
    if !matches!(a.quoi.as_str(), "surveiller" | "surveillances" | "connexion") {
        return None;
    }
    let o = a.surveillance.clone().unwrap_or_default();
    let racine = api_local::racine();
    let s = match a.quoi.as_str() {
        "surveillances" if o.tour => tour(&racine, &mut Poste::new(racine.clone())),
        "surveillances" => liste(&racine),
        "connexion" => connexion(&racine, a),
        _ if o.pause || a.reprendre || o.arreter => geste(&racine, a, &o),
        _ => surveiller(&racine, a, &o, &mut Poste::new(racine.clone())),
    };
    Some(imprimer(&s, a.json))
}

fn imprimer(s: &Sortie, json: bool) -> i32 {
    if json {
        println!("{}", s.en_json());
    } else {
        let t = forme::texte(&s.env);
        if forme::vers_stderr(&s.env) {
            eprintln!("{t}");
        } else {
            println!("{t}");
        }
    }
    i32::from(s.env.code_sortie.valeur())
}

fn refus(code: Code, resume: impl Into<String>, suite: Option<&str>) -> Sortie {
    let mut e = Enveloppe::usage("api", resume);
    e.code_sortie = code;
    e.effet = if code == Code::Usage { Effet::Refuse } else { Effet::SansEffetProbable };
    e.suite = suite.map(String::from);
    e.into()
}

fn fait(resume: impl Into<String>) -> Enveloppe {
    let mut e = Enveloppe::pour("api");
    e.resume = resume.into();
    e.code_sortie = Code::Succes;
    e.effet = Effet::Verifie;
    e.livraison = Livraison::NonEnvoye;
    e
}

// ---------------------------------------------------------------------------------------------------------------
// Les moyens du poste Windows.

/// Les sites jamais en surveillance : `ECRAN_API_SITES_MANUELS` (pas de liste par défaut sous Windows), relue à chaque
/// tour et à chaque `garder --remplacer`.
fn manuels() -> Vec<String> {
    ecran_commun::api::sites::liste(std::env::var("ECRAN_API_SITES_MANUELS").ok().as_deref())
}

/// Le navigateur d'agent où la relance de `g` partira — celui de sa capture s'il est encore ouvert, sinon celui que le
/// rejeu choisirait (le seul ouvert, ou le dernier ouvert par `lecteur`), comme `trafic::rejouer` : c'est sa session
/// que `connexion` fait reprendre. Jamais un lancement.
pub(crate) async fn navigateur_de_la_relance(
    dossier: &Path,
    racine: &Path,
    g: &ecran_commun::api::Garde,
    lecteur: &str,
) -> Result<navigateur::Entree, navigateur::Refus> {
    let port_capture = ecran_commun::api::metas(racine).into_iter().find(|m| m.id == g.capture).map(|m| m.port.to_string());
    match navigateur::choisir(dossier, port_capture.as_deref(), lecteur).await {
        Err(r) if port_capture.is_some() && r.0 == Code::Introuvable => navigateur::choisir(dossier, None, lecteur).await,
        r => r,
    }
}

/// Le dossier d'état est-il le dossier réel (`PILOTE_ETAT` absent) ?
fn dossier_reel() -> bool {
    std::env::var("PILOTE_ETAT").map_or(true, |v| v.trim().is_empty())
}

/// `AAAA-MM-JJTHH:MM:SS`, heure locale (UTC hors Windows : les essais seulement).
fn horodatage() -> String {
    #[cfg(windows)]
    {
        // SAFETY : `GetLocalTime` n'a aucun argument et rend une structure par valeur.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        ecran_commun::api::iso_utc(etat::maintenant()).chars().take(19).collect()
    }
}

/// L'heure : l'horloge d'essai (hors du dossier réel), sinon celle du poste.
fn horloge() -> Result<Horloge, String> {
    let reelle = Horloge { epoch: etat::maintenant(), local: horodatage() };
    match std::env::var(HORLOGE_ESSAI).ok().filter(|v| !v.trim().is_empty()) {
        None => Ok(reelle),
        Some(_) if dossier_reel() => Err(format!("{HORLOGE_ESSAI} : jamais sur le poste réel (essais seulement)")),
        Some(v) => sv::horloge_d_essai(&v, &reelle).ok_or_else(|| format!("{HORLOGE_ESSAI} : AAAA-MM-JJTHH:MM:SS attendu")),
    }
}

/// Une tâche asynchrone (DevTools, registre des navigateurs) depuis la commande, qui n'en a pas.
pub(crate) fn bloquer<F: std::future::Future>(f: F) -> Option<F::Output> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().ok().map(|rt| rt.block_on(f))
}

/// Une notification : une ligne dans `notifications.ndjson` hors du dossier réel ; sinon ntfy si
/// `ntfy_topic` existe (rien sinon : l'état reste dans `ecran.exe api surveillances`). Titre et texte seulement.
pub(crate) fn notifier(dossier: &Path, reel: bool, n: &Notification) -> Result<(), String> {
    if std::env::var("ECRAN_NTFY").is_ok_and(|v| v.trim() == "0") {
        return Ok(());
    }
    if !reel {
        let chemin = dossier.join(sv::NOTIFICATIONS);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&chemin)
            .map_err(|e| format!("{} : {e}", chemin.display()))?;
        return writeln!(f, "{}", json!({"ts": n.ts, "titre": n.titre, "texte": n.texte})).map_err(|e| e.to_string());
    }
    let Some(sujet) = std::fs::read_to_string(dossier.join("ntfy_topic")).ok().map(|s| s.trim().to_string()) else {
        return Ok(());
    };
    if !ecran_commun::ntfy::sujet_valide(&sujet) {
        return Err("ntfy_topic illisible".into());
    }
    let titre: String = n.titre.chars().filter(|c| c.is_ascii() && !c.is_control()).collect();
    let texte: String = n.texte.chars().filter(|c| !c.is_control()).take(400).collect();
    let config = ecran_commun::ntfy::configuration(
        &sujet,
        &[&format!("Title: {titre}"), "Priority: low", "Tags: robot"],
        ecran_commun::ntfy::Corps::Texte(&texte),
        8,
    );
    let mut enfant = std::process::Command::new("curl.exe")
        .args(ecran_commun::ntfy::ARGUMENTS)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("curl.exe : {e}"))?;
    if let Some(mut entree) = enfant.stdin.take() {
        let _ = entree.write_all(config.as_bytes());
    }
    let fin = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < fin && matches!(enfant.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    match enfant.try_wait() {
        Ok(Some(s)) if s.success() => Ok(()),
        Ok(Some(s)) => Err(format!("curl.exe : code {}", s.code().unwrap_or(-1))),
        _ => {
            let _ = enfant.kill();
            let _ = enfant.wait();
            Err("curl.exe : délai dépassé".into())
        }
    }
}

/// Referme l'onglet qu'une relance de l'appel `nom` a ouvert : l'onglet de son origine dans le navigateur dit par le
/// service, s'il est seul de cette origine et pas le dernier du navigateur (il partirait avec lui).
pub(crate) async fn fermer_onglet_de(racine: &Path, nom: &str, donnees: &Value) -> String {
    let Some(port) = donnees["navigateur"].as_u64().and_then(|p| u16::try_from(p).ok()) else {
        return "onglet ouvert par la relance laissé (son navigateur n'est pas dit)".into();
    };
    let Ok(g) = ecran_commun::api::lire_garde(racine, nom) else {
        return "onglet ouvert par la relance laissé (appel gardé illisible)".into();
    };
    let pages: Vec<devtools::Cible> = devtools::cibles(port).await.unwrap_or_default().into_iter().filter(|c| c.genre == "page").collect();
    let siens: Vec<&devtools::Cible> = pages.iter().filter(|c| ecran_commun::api::origine(&c.url) == g.origine).collect();
    match siens.as_slice() {
        [c] if pages.len() >= 2 => match devtools::http(port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await {
            Ok((200, _)) => "onglet ouvert par la relance, refermé".into(),
            Ok((code, _)) => format!("onglet ouvert par la relance non refermé (HTTP {code})"),
            Err(m) => format!("onglet ouvert par la relance non refermé : {}", court(&m, 100)),
        },
        [_] => format!("onglet laissé ouvert : c'est le dernier du navigateur {port}"),
        _ => "onglet ouvert par la relance laissé (introuvable, ou plusieurs du même site)".into(),
    }
}

/// Une entrée clavier ou souris plus récente que ce délai : l'utilisateur est à son poste.
const SANS_ENTREE_S: f64 = 120.0;

/// Les secondes depuis la dernière entrée clavier ou souris de la session (`GetLastInputInfo`) ; `None` : hors de
/// Windows, ou illisible.
fn secondes_sans_entree() -> Option<f64> {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut l = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY : `l` est une structure valide, `cbSize` posé.
        if !unsafe { GetLastInputInfo(&mut l) }.as_bool() {
            return None;
        }
        // SAFETY : sans argument.
        Some(f64::from(unsafe { GetTickCount() }.wrapping_sub(l.dwTime)) / 1000.0)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// La variable de la dernière entrée d'essai, en secondes (hors du dossier réel seulement).
const SANS_ENTREE_ESSAI: &str = "ECRAN_SANS_ENTREE_ESSAI";

/// Les secondes sans entrée retenues : celles de l'essai, hors du dossier réel seulement (comme l'horloge d'essai),
/// sinon celles qui ont été lues. `GetLastInputInfo` compte aussi les entrées injectées (SendInput) : les gestes
/// d'un essai de bout en bout y passent pour l'utilisateur, et reportaient ses propres tours et sa session MCP
/// (relecture finale du 04/12, C13). Sur le poste réel, ou illisible, la valeur d'essai est sans effet.
fn sans_entree_retenue(essai: Option<&str>, dossier_reel: bool, lue: Option<f64>) -> Option<f64> {
    match essai.and_then(|v| v.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 0.0) {
        Some(s) if !dossier_reel => Some(s),
        _ => lue,
    }
}

/// L'utilisateur est-il à son poste ? Windows n'a pas l'état de l'écran de la veille Linux : sa dernière entrée
/// clavier ou souris, il y a moins de 2 minutes, le dit (une surveillance ou une question MCP attend). Illisible :
/// rien n'est dit (la réservation, le STOP et le garde-fou souris tiennent toujours). Les relances, elles, ne
/// produisent aucune entrée (DevTools seulement) : elles ne se reportent pas elles-mêmes — mais un geste d'`ecran`
/// (clic, frappe : SendInput) et la question que l'utilisateur vient de taper dans son client MCP en sont une.
pub(crate) fn utilisateur_actif() -> Option<String> {
    let essai = std::env::var(SANS_ENTREE_ESSAI).ok();
    actif_selon(sans_entree_retenue(essai.as_deref(), dossier_reel(), secondes_sans_entree()))
}

fn actif_selon(sans_entree: Option<f64>) -> Option<String> {
    let s = sans_entree?;
    (s < SANS_ENTREE_S).then(|| format!("une entrée clavier ou souris il y a {} s", s.round() as i64))
}

/// Les moyens Windows d'une commande de surveillance.
struct Poste {
    racine: PathBuf,
    preuves: Vec<Preuve>,
}

impl Poste {
    fn new(racine: PathBuf) -> Poste {
        Poste { racine, preuves: vec![] }
    }
}

impl Moyens for Poste {
    fn horloge(&mut self) -> Horloge {
        horloge().unwrap_or_else(|_| Horloge { epoch: etat::maintenant(), local: horodatage() })
    }

    fn alea(&mut self) -> f64 {
        use std::hash::{BuildHasher, Hasher};
        (std::collections::hash_map::RandomState::new().build_hasher().finish() % 10_001) as f64 / 10_000.0
    }

    /// Le service tient le STOP : la relance le dira (code 3).
    fn stop(&mut self) -> Option<String> {
        None
    }

    /// Le service tient la réservation : la relance le dira (code 4).
    fn reserve_par(&mut self) -> Option<String> {
        None
    }

    /// Pas d'état de l'écran sous Windows : la dernière entrée clavier ou souris ([`utilisateur_actif`]).
    fn felix_actif(&mut self) -> Option<String> {
        utilisateur_actif()
    }

    fn capture_en_cours(&mut self) -> Result<bool, String> {
        let (env, corps, _) = api_local::appel_interne(Api { quoi: "liste".into(), ..Default::default() });
        plage::en_cours_selon(&env, corps.as_ref()).map(|v| !v.is_empty()).map_err(|(_, m, _)| m)
    }

    fn navigateur_d_agent(&mut self) -> Option<bool> {
        bloquer(navigateur::vivants(&etat::dossier())).map(|v| !v.is_empty())
    }

    fn sites_manuels(&mut self) -> Vec<String> {
        manuels()
    }

    fn relancer(&mut self, s: &Surveillance) -> (Enveloppe, Option<Value>, i32) {
        let a = Api {
            quoi: "relancer".into(),
            nom: Some(s.nom.clone()),
            parametres: s.params.iter().map(|(k, v)| format!("{k}={v}")).collect(),
            champs: vec![String::new()],
            rendre: true,
            ..Default::default()
        };
        api_local::appel_interne(a)
    }

    fn fermer_onglet(&mut self, donnees: &Value) -> Option<String> {
        let nom = donnees["appel"].as_str()?.to_string();
        let t = bloquer(fermer_onglet_de(&self.racine, &nom, donnees))?;
        self.preuves.push(Preuve::new("onglet", t.clone()));
        Some(t)
    }

    fn notifier(&mut self, n: &Notification) -> Result<(), String> {
        notifier(&etat::dossier(), dossier_reel(), n)
    }

    /// Le journal de chaque relance est celui du service.
    fn journal(&mut self, _commande: &str, _args: &[String], _code: i32) {}

    /// Chaque relance a rendu sa réservation (`--rendre`).
    fn rendre(&mut self) {}

    fn attendre(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les sous-verbes.

/// `surveillances --tour`.
pub(crate) fn tour(racine: &Path, m: &mut dyn Moyens) -> Sortie {
    if let Err(r) = horloge() {
        return refus(Code::Usage, r, None);
    }
    match sv::tour(racine, m) {
        Ok(b) => {
            let mut e = fait(format!("surveillances : {}", b.issue));
            if !b.lignes.is_empty() {
                e.lu = Some(b.lignes.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"));
            }
            if b.notifiees > 0 {
                e.preuves.push(Preuve::new("notifications", format!("{} envoyée(s), sans valeur", b.notifiees)));
            }
            let donnees = json!({"issue": b.issue, "lignes": b.lignes, "notifiees": b.notifiees, "reporte": b.reporte});
            let mut s = Sortie { env: e, donnees: Some(donnees) };
            // La rétention tourne avec la tâche planifiée (sinon, sans nouvelle capture, jamais).
            crate::api_retention::selon_l_age(racine, &mut s);
            s
        }
        Err(r) => refus(Code::Usage, format!("surveillances : {r}"), None),
    }
}

/// `surveillances`.
fn liste(racine: &Path) -> Sortie {
    let h = match horloge() {
        Ok(h) => h,
        Err(r) => return refus(Code::Usage, r, None),
    };
    let f = match sv::lire(racine) {
        Ok(f) => f,
        Err(r) => return refus(Code::Introuvable, r, None),
    };
    let (resume, l) = sv::liste_texte(&f, &h);
    let mut e = fait(resume);
    if !l.is_empty() {
        e.lu = Some(l.join("\n"));
    }
    if f.surveillances.is_empty() {
        e.suite = Some("`ecran.exe api surveiller NOM --toutes 1h` (NOM : un appel gardé en lecture, `ecran.exe api liste`)".into());
    }
    Sortie { env: e, donnees: Some(sv::json(&f, &h)) }
}

/// `surveiller NOM …` : posée (ou remplacée), sa référence prise.
pub(crate) fn surveiller(racine: &Path, a: &Api, o: &sv::Options, m: &mut dyn Moyens) -> Sortie {
    let h = match horloge() {
        Ok(h) => h,
        Err(r) => return refus(Code::Usage, r, None),
    };
    let nom = a.nom.clone().unwrap_or_default();
    let f = match sv::lire(racine) {
        Ok(f) => f,
        Err(r) => return refus(Code::Introuvable, r, None),
    };
    let rang = f.trouver(&nom).map(|s| s.rang).unwrap_or_else(|| f.rang_libre());
    let manuels = m.sites_manuels();
    let par = crate::client::agent_courant();
    let mut s = match sv::nouvelle(racine, &nom, o, &communes(a), &manuels, &par, &h.local, rang) {
        Ok(s) => s,
        Err(r) => return refus(Code::Usage, r, Some("`ecran.exe api liste` pour les appels gardés")),
    };
    let r = sv::prendre_reference(racine, &mut s, m);
    if let Some(code) = r.empechee {
        return refus(code, format!("rien n'est posé : {}", r.raison), None);
    }
    let (h, alea) = (m.horloge(), m.alea());
    let (s, resume) = match sv::poser(racine, s, &r, &h, alea) {
        Ok(x) => x,
        Err(e) => return refus(Code::Introuvable, e, None),
    };
    let _ = dossier::refaire(racine, dossier::WINDOWS, &manuels, Some(&s.capture));
    let mut e = fait(resume);
    if r.conforme {
        e.suite = Some("`ecran.exe api surveillances` pour l'état ; planifie `ecran.exe api surveillances --tour` (schtasks, toutes les 15 min)".into());
    } else {
        e.code_sortie = Code::Introuvable;
        e.effet = Effet::Partiel;
        e.suite = Some(format!("si la session est perdue : `ecran.exe api connexion {}`, connecte-toi, puis attends le prochain tour", s.nom));
    }
    let donnees = json!({"surveillance": s.nom, "calendrier": s.calendrier(), "titre": s.titre(), "reference": r.conforme,
        "volatils": s.volatils, "condition_remplie": r.condition, "avis": r.avis});
    Sortie { env: e, donnees: Some(donnees) }
}

/// `surveiller NOM --pause|--reprendre|--arreter`.
fn geste(racine: &Path, a: &Api, o: &sv::Options) -> Sortie {
    let nom = a.nom.clone().unwrap_or_default();
    let g = if o.arreter {
        sv::Geste::Arreter
    } else if o.pause {
        sv::Geste::Pause
    } else {
        sv::Geste::Reprendre
    };
    match sv::geste(racine, &nom, g) {
        Ok((resume, capture)) => {
            if g == sv::Geste::Arreter {
                let manuels = manuels();
                let _ = dossier::refaire(racine, dossier::WINDOWS, &manuels, Some(&capture));
            }
            Sortie { env: fait(resume), donnees: Some(json!({"surveillance": nom, "geste": g.option()})) }
        }
        Err((introuvable, r)) => refus(Code::Introuvable, r, introuvable.then_some("`ecran.exe api surveillances`")),
    }
}

/// `connexion NOM` : la racine de l'origine dans un onglet du navigateur d'agent où la relance partira
/// ([`navigateur_de_la_relance`]) — `navigateur ouvrir URL` du service, ce navigateur-là désigné (jamais un lancement)
/// et `rendre` : la réservation que l'ouverture a prise est rendue aussitôt (une réservation tenue pendant que Félix se
/// connecte à la souris le mettrait en STOP). Ni attente ni sonde.
fn connexion(racine: &Path, a: &Api) -> Sortie {
    let nom = a.nom.clone().unwrap_or_default();
    let g = match ecran_commun::api::lire_garde(racine, &nom) {
        Ok(g) => g,
        Err(r) => return refus(Code::Introuvable, format!("{r} — rien n'est ouvert"), Some("`ecran.exe api liste` pour les appels gardés")),
    };
    let url = g.adresse_d_ouverture();
    let lecteur = crate::client::agent_courant();
    let nav = match bloquer(navigateur_de_la_relance(&etat::dossier(), racine, &g, &lecteur)) {
        Some(Ok(n)) => n,
        // Plusieurs navigateurs d'agent et aucun de cet agent, un port qui n'est pas d'un agent : dit tel quel.
        Some(Err((code, m, suite))) if !m.starts_with("aucun navigateur") => {
            return refus(code, format!("{m} — rien n'est ouvert pour « {} »", g.nom), suite.as_deref());
        }
        _ => {
            return refus(
                Code::Introuvable,
                format!("aucun navigateur d'agent n'est ouvert : rien n'est ouvert pour « {} »", g.nom),
                Some(&format!("`ecran.exe navigateur ouvrir {url}`, connecte-toi, puis `ecran.exe api relancer {}`", g.nom)),
            );
        }
    };
    let corps = json!({"lecteur": lecteur, "quoi": "ouvrir", "url": url, "profil": null, "navigateur": nav.port.to_string(),
        "rendre": true});
    let (mut s, _) = crate::client::poster_navigateur(&corps);
    if s.env.ok() {
        s.env.resume = format!(
            "{} — connecte-toi dans l'onglet ouvert du navigateur de l'agent, puis `ecran.exe api relancer {}` (ou laisse la surveillance reprendre)",
            s.env.resume, g.nom
        );
    }
    s
}

// ---------------------------------------------------------------------------------------------------------------
// Le crochet (`api_local::CROCHETS`).

fn prouver(s: &mut Sortie, p: Preuve) {
    s.env.preuves.push(p);
}

/// Après la réponse du service : `relancer --comparer` (la comparaison remplace la réponse affichée), `oublier`,
/// `garder --remplacer`. Le code de sortie reste celui de l'appel.
pub fn apres(a: &Api, s: &mut Sortie) -> Option<i32> {
    apres_dans(&api_local::racine(), a, s)
}

pub(crate) fn apres_dans(racine: &Path, a: &Api, s: &mut Sortie) -> Option<i32> {
    let nom = a.nom.as_deref()?;
    let r = match a.quoi.as_str() {
        "relancer" if a.comparer => {
            comparer(racine, a, nom, s);
            return None;
        }
        "oublier" if s.env.ok() => sv::oublier(racine, nom),
        "garder" if s.env.ok() && a.remplacer => sv::remplace(racine, nom, &manuels()),
        _ => return None,
    };
    match r {
        Ok(Some(t)) => prouver(s, Preuve::new("surveillance", t)),
        Ok(None) => {}
        Err(m) => prouver(s, Preuve::new("surveillance", format!("⚠ {m}"))),
    }
    None
}

fn comparer(racine: &Path, a: &Api, nom: &str, s: &mut Sortie) {
    let Some(donnees) = s.donnees.clone() else {
        return;
    };
    let local = horloge().map(|h| h.local).unwrap_or_else(|_| horodatage());
    match sv::comparer_relance(racine, nom, &donnees, &a.champs, &local) {
        Ok(c) => {
            let mut lu = c.resume.clone();
            if a.valeurs && !c.valeurs.is_empty() {
                lu.push('\n');
                lu.push_str(&c.valeurs.join("\n"));
            }
            s.env.lu = Some(lu);
            if let Some(o) = s.donnees.as_mut().and_then(Value::as_object_mut) {
                o.remove("sortie");
                let valeurs = if a.valeurs { c.valeurs.clone() } else { vec![] };
                o.insert("comparaison".into(), json!({"resume": c.resume, "chemins": c.chemins, "valeurs": valeurs}));
            }
            prouver(s, Preuve::new("comparé", "au relevé gardé, puis gardé comme nouveau relevé"));
        }
        Err(m) => prouver(s, Preuve::new("comparé", m)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'utilisateur à son poste : une entrée il y a moins de 2 minutes ; illisible (hors de Windows) : rien.
    #[test]
    fn utilisateur_actif_selon_la_derniere_entree() {
        assert!(actif_selon(Some(3.4)).is_some_and(|r| r.contains("il y a 3 s")));
        assert!(actif_selon(Some(119.0)).is_some());
        assert_eq!(actif_selon(Some(120.0)), None);
        assert_eq!(actif_selon(None), None);
        if !cfg!(windows) {
            assert_eq!(utilisateur_actif(), None);
        }
    }

    /// La dernière entrée d'essai (`ECRAN_SANS_ENTREE_ESSAI`, en secondes) remplace la lecture hors du dossier réel
    /// seulement — les gestes d'un essai de bout en bout (SendInput) comptent comme des entrées de l'utilisateur, et
    /// reportaient les tours et les questions MCP de l'essai lui-même (relecture finale du 04/12, C13). Sur le poste
    /// réel elle est sans effet : la garde tient toujours.
    #[test]
    fn derniere_entree_d_essai_hors_du_dossier_reel_seulement() {
        assert_eq!(sans_entree_retenue(Some("600"), false, Some(3.0)), Some(600.0));
        assert_eq!(actif_selon(sans_entree_retenue(Some("600"), false, Some(3.0))), None, "l'essai n'est plus reporté");
        assert!(
            actif_selon(sans_entree_retenue(Some("3"), false, None)).is_some_and(|r| r.contains("il y a 3 s")),
            "le contre-essai : une entrée d'essai récente reporte, même là où la lecture ne dit rien"
        );
        assert_eq!(sans_entree_retenue(Some("600"), true, Some(3.0)), Some(3.0), "jamais sur le poste réel");
        assert_eq!(sans_entree_retenue(Some("600"), true, None), None);
        assert_eq!(sans_entree_retenue(None, false, Some(3.0)), Some(3.0), "sans la variable : la lecture");
        for illisible in ["", "  ", "bientôt", "-5", "NaN", "inf"] {
            assert_eq!(sans_entree_retenue(Some(illisible), false, Some(3.0)), Some(3.0), "{illisible:?}");
        }
    }
    use crate::client::analyser_api;

    fn v(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    /// Les lignes des sous-verbes, lues comme sous Linux ; refusées sans jamais citer une valeur.
    #[test]
    fn lignes_des_surveillances() {
        let a = analyser_api(&v(&["surveiller", "colis", "--toutes", "1h", "--quand", "evenements.0.code == LIV", "--etiquette",
            "colis", "--champ", "evenements.0.code", "--param", "suivi=XY123"]))
        .expect("surveiller");
        let o = a.surveillance.clone().expect("options");
        assert_eq!((a.quoi.as_str(), a.nom.as_deref(), o.toutes.as_deref()), ("surveiller", Some("colis"), Some("1h")));
        assert!(analyser_api(&v(&["surveiller", "colis", "--pause"])).expect("pause").surveillance.unwrap().pause);
        assert!(analyser_api(&v(&["surveiller", "colis", "--reprendre"])).expect("reprendre").reprendre);
        assert!(analyser_api(&v(&["surveillances", "--tour"])).expect("tour").surveillance.unwrap().tour);
        assert_eq!(analyser_api(&v(&["connexion", "colis"])).expect("connexion").nom.as_deref(), Some("colis"));
        for (ligne, attendu) in [
            (&["surveiller", "colis"][..], "le rythme manque"),
            (&["surveiller", "colis", "--toutes", "5min"], "15 min au moins"),
            (&["surveiller", "colis", "--toutes", "1h", "--ecrire"], "jamais d'écriture automatique"),
            (&["surveiller", "colis", "--toutes", "1h", "--brut"], "--brut ne va pas avec `api surveiller`"),
            (&["surveillances", "--reprendre"], "--reprendre va avec `api surveiller NOM`"),
            (&["relancer", "stock", "--reprendre"], "--reprendre va avec"),
            (&["relancer", "stock", "--comparer", "--brut"], "--comparer ne va pas avec --brut"),
            (&["appeler", "3", "--comparer"], "--comparer va avec `api relancer`"),
            (&["relancer", "stock", "--valeurs"], "--valeurs va avec"),
        ] {
            let e = analyser_api(&v(ligne)).expect_err(attendu);
            assert!(e.contains(attendu), "{ligne:?} : {e}");
            assert!(!e.contains("XY123"), "{e}");
        }
        let a = analyser_api(&v(&["relancer", "stock", "--comparer", "--valeurs"])).expect("comparer --valeurs");
        assert!(a.comparer && a.valeurs);
        assert_eq!(analyser_api(&v(&["relancer", "x", "--pour", "p=1..2", "--pause", "2"])).expect("série").pause_s, Some(2.0));
    }

    /// Les notifications hors du dossier réel : une ligne, titre et texte seulement.
    #[test]
    fn notification_d_essai() {
        let d = std::env::temp_dir().join(format!("ecran-surveillances-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let n = Notification { titre: "Surveillance colis".into(), texte: sv::TEXTE_NOUVEAU.into(), ts: "2026-12-07T09:00:00".into(), nom: "suivi-colis".into(), essais: 0 };
        notifier(&d, false, &n).unwrap();
        let t = std::fs::read_to_string(d.join(sv::NOTIFICATIONS)).unwrap();
        assert_eq!(t.trim(), r#"{"texte":"du nouveau","titre":"Surveillance colis","ts":"2026-12-07T09:00:00"}"#);
        assert!(!t.contains("suivi-colis"), "jamais le nom de l'appel");
        // Le dossier réel sans ntfy_topic : rien n'est envoyé, sans erreur.
        assert_eq!(notifier(&d, true, &n), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Le crochet de `relancer --comparer` : la comparaison remplace la réponse affichée.
    #[test]
    fn crochet_comparer_et_oublier() {
        let r = std::env::temp_dir().join(format!("ecran-surveillances-win-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        let a = Api { quoi: "relancer".into(), nom: Some("versements".into()), comparer: true, ..Default::default() };
        let d = |corps: &str| json!({"corps": corps, "verdict": "conforme", "capture": "c", "numero": 2, "type": "application/json"});
        let mut s = Sortie { env: fait("relancé"), donnees: Some(d("{\"l\":[{\"id\":1}]}")) };
        apres_dans(&r, &a, &mut s);
        assert!(s.env.lu.as_deref().unwrap().starts_with("référence prise"));
        let mut s = Sortie { env: fait("relancé"), donnees: Some(d("{\"l\":[{\"id\":2},{\"id\":1}]}")) };
        apres_dans(&r, &a, &mut s);
        assert!(s.env.lu.as_deref().unwrap().contains("✚ 1 élément (l.0)"), "{:?}", s.env.lu);
        assert_eq!(s.donnees.as_ref().unwrap()["comparaison"]["chemins"]["ajouts"], json!(["l.0"]));
        let o = Api { quoi: "oublier".into(), nom: Some("versements".into()), ..Default::default() };
        let mut s = Sortie { env: fait("oublié"), donnees: None };
        apres_dans(&r, &o, &mut s);
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("relevé effacé")), "{:?}", s.env.preuves);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Les moyens d'essai du bout en bout : les relances par `trafic` (les garde-fous du poste sont ceux de l'essai),
    /// l'heure d'essai donnée, la fermeture d'onglet et les notifications de ce module.
    #[cfg(unix)]
    struct EssaiWin {
        ctx: std::sync::Arc<crate::trafic::Contexte>,
        rt: tokio::runtime::Handle,
        racine: PathBuf,
        heure: String,
        fermes: Vec<String>,
        manuels: Vec<String>,
    }

    #[cfg(unix)]
    impl Moyens for EssaiWin {
        fn horloge(&mut self) -> Horloge {
            let reelle = Horloge { epoch: etat::maintenant(), local: horodatage() };
            sv::horloge_d_essai(&self.heure, &reelle).expect("heure d'essai")
        }
        fn alea(&mut self) -> f64 {
            0.5
        }
        fn stop(&mut self) -> Option<String> {
            None
        }
        fn reserve_par(&mut self) -> Option<String> {
            None
        }
        fn felix_actif(&mut self) -> Option<String> {
            None
        }
        fn capture_en_cours(&mut self) -> Result<bool, String> {
            let ctx = self.ctx.clone();
            let s = self.rt.block_on(async move { crate::trafic::liste(&ctx).await });
            plage::en_cours_selon(&s.env, Some(&s.en_json())).map(|v| !v.is_empty()).map_err(|(_, m, _)| m)
        }
        fn navigateur_d_agent(&mut self) -> Option<bool> {
            let d = self.ctx.dossier.clone();
            Some(!self.rt.block_on(async move { navigateur::vivants(&d).await }).is_empty())
        }
        fn sites_manuels(&mut self) -> Vec<String> {
            self.manuels.clone()
        }
        fn relancer(&mut self, s: &Surveillance) -> (Enveloppe, Option<Value>, i32) {
            let (ctx, nom) = (self.ctx.clone(), s.nom.clone());
            let params: Vec<String> = s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let r = self.rt.block_on(async move {
                let d = crate::trafic::DemandeRelance {
                    nom: Some(&nom),
                    parametres: &params,
                    ecrire: false,
                    navigateur: None,
                    delai: Duration::from_secs(20),
                };
                crate::trafic::relancer(&ctx, &d).await
            });
            let code = i32::from(r.env.code_sortie.valeur());
            let corps = r.en_json();
            (r.env, Some(corps), code)
        }
        fn fermer_onglet(&mut self, donnees: &Value) -> Option<String> {
            let (racine, nom, d) = (self.racine.clone(), donnees["appel"].as_str()?.to_string(), donnees.clone());
            let t = self.rt.block_on(async move { fermer_onglet_de(&racine, &nom, &d).await });
            self.fermes.push(t.clone());
            Some(t)
        }
        fn notifier(&mut self, n: &Notification) -> Result<(), String> {
            notifier(&self.ctx.dossier, false, n)
        }
        fn journal(&mut self, _c: &str, _a: &[String], _k: i32) {}
        fn rendre(&mut self) {}
        fn attendre(&mut self, d: Duration) {
            std::thread::sleep(d.min(Duration::from_millis(1500)));
        }
    }

    /// De bout en bout contre un VRAI Chrome et la boutique du banc (routes de `boutique_surveillances.py`) : capture de
    /// `/surveillance`, un POST refusé, la référence et ses volatils, un tour sans changement puis « du nouveau » sans
    /// valeur, l'onglet ouvert par une relance refermé, `oublier`. Lancé par `tests/banc/scenarios-api-windows.sh` ;
    /// ignoré sinon. Tout ce qui est créé ici est retiré à la fin (les autres essais partagent le dossier d'état).
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn bout_en_bout_surveillances() {
        use crate::trafic::{self, Contexte, DemandeGarde};
        use std::sync::Arc;
        fn local() -> String {
            horodatage()
        }
        let dossier = PathBuf::from(std::env::var("ECRAN_ESSAI_DOSSIER").expect("ECRAN_ESSAI_DOSSIER"));
        let boutique = std::env::var("ECRAN_ESSAI_BOUTIQUE").expect("ECRAN_ESSAI_BOUTIQUE");
        let journal = PathBuf::from(std::env::var("ECRAN_ESSAI_JOURNAL").expect("ECRAN_ESSAI_JOURNAL"));
        let recu = |route: &str| -> usize {
            std::fs::read_to_string(&journal)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| v["route"] == route)
                .count()
        };
        let port_boutique: u16 = boutique.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port de la boutique");
        let regler = |chemin: &'static str| devtools::http(port_boutique, "GET", chemin, Duration::from_secs(3));
        let ctx = Arc::new(Contexte { dossier: dossier.clone(), lecteur: "surveillance".into(), local, controle: Arc::new(|| Ok(())), sans_valeurs: vec![] });
        let racine = trafic::racine(&dossier);

        // La page /surveillance dans le navigateur d'agent, puis une capture de son chargement.
        let nav = navigateur::choisir(&dossier, None, "claude").await.expect("navigateur d'agent");
        devtools::nouvel_onglet(nav.port, &format!("{boutique}/surveillance")).await.expect("onglet /surveillance");
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/suivi/note") == 0 && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let s = trafic::capturer(&ctx, Some("surveillances-win"), None, std::slice::from_ref(&boutique)).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "capturer : {}", s.env.resume);
        let page = devtools::cibles(nav.port).await.unwrap().into_iter().find(|c| c.url.ends_with("/surveillance")).expect("onglet");
        let (sess, _e) = devtools::Session::ouvrir(&page.ws).await.unwrap();
        let avant = recu("/api/suivi/note");
        sess.appeler("Page.reload", json!({}), Duration::from_secs(5)).await.unwrap();
        let fin = std::time::Instant::now() + Duration::from_secs(10);
        while recu("/api/suivi/note") == avant && std::time::Instant::now() < fin {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let s = trafic::arreter(&ctx).await;
        assert_eq!(s.env.code_sortie, Code::Succes, "arreter : {}", s.env.resume);
        let (m, ech, _) = ecran_commun::api::lire(&racine, Some("surveillances-win")).expect("capture écrite");
        let num = |methode: &str, chemin: &str| {
            ech.iter().rev().find(|x| x.methode == methode && x.url.contains(chemin)).map(|x| x.numero).expect(chemin)
        };
        for (nom, n) in [("versements-win", num("GET", "/api/versements2")), ("note-win", num("POST", "/api/suivi/note"))] {
            let d = DemandeGarde { nom: Some(nom), capture: Some(&m.id), numero: Some(n), parametres: &[], remplacer: true, champs: &[] };
            assert_eq!(trafic::garder(&ctx, &d).await.env.code_sortie, Code::Succes, "garder {nom}");
        }
        let _ = std::fs::remove_file(dossier.join(sv::NOTIFICATIONS));
        let _ = std::fs::remove_file(racine.join(sv::FICHIER));

        let rt = tokio::runtime::Handle::current();
        let mut essai =
            EssaiWin { ctx: ctx.clone(), rt, racine: racine.clone(), heure: "2026-12-07T09:00:00".into(), fermes: vec![], manuels: vec![] };
        let api = |nom: &str| Api { quoi: "surveiller".into(), nom: Some(nom.into()), ..Default::default() };
        let o = sv::Options { toutes: Some("15min".into()), ..Default::default() };

        // Un POST : jamais en surveillance, rien n'est parti.
        let avant = recu("/api/suivi/note");
        let s = tokio::task::block_in_place(|| surveiller(&racine, &api("note-win"), &o, &mut essai));
        assert_eq!(s.env.code_sortie, Code::Usage, "{}", s.env.resume);
        assert!(s.env.resume.contains("pas une lecture sûre") && recu("/api/suivi/note") == avant, "{}", s.env.resume);

        // La référence : deux relances, genere_a et requestId volatils.
        let avant = recu("/api/versements2");
        let s = tokio::task::block_in_place(|| surveiller(&racine, &api("versements-win"), &o, &mut essai));
        assert_eq!(s.env.code_sortie, Code::Succes, "{}", s.env.resume);
        assert!(s.env.resume.contains("ignorés : genere_a, requestId") && recu("/api/versements2") == avant + 2, "{}", s.env.resume);

        // Un tour sans changement, puis un versement : UNE « du nouveau », sans valeur.
        let jouer = |heure: &str, essai: &mut EssaiWin| {
            essai.heure = heure.into();
            tokio::task::block_in_place(|| tour(&racine, essai))
        };
        let s = jouer("2026-12-07T09:20:00", &mut essai);
        assert!(s.env.resume.contains("1 relancée(s)"), "{}", s.env.resume);
        assert!(!dossier.join(sv::NOTIFICATIONS).exists(), "aucune notification");
        assert_eq!(regler("/test/verser").await.expect("verser").0, 200);
        let s = jouer("2026-12-07T09:40:00", &mut essai);
        let n = std::fs::read_to_string(dossier.join(sv::NOTIFICATIONS)).unwrap_or_default();
        assert_eq!(n.lines().count(), 1, "{} — {n}", s.env.resume);
        assert!(n.contains("\"titre\":\"Surveillance 1\"") && n.contains("\"texte\":\"du nouveau\""), "{n}");
        for x in ["3400930000123", "MARTIN BANC", "12 rue du Banc", "27.9", "Remboursement"] {
            assert!(!n.contains(x) && !s.env.lu.as_deref().unwrap_or("").contains(x), "jamais une valeur : {x}");
        }
        assert!(!n.contains("versements"), "jamais le nom de l'appel dans une notification : {n}");
        assert!(s.env.lu.as_deref().unwrap_or("").contains("✚ 1 élément (versements.0)"), "{:?}", s.env.lu);

        // `connexion` ouvrira son onglet là où la relance part : le navigateur de la capture.
        let g = ecran_commun::api::lire_garde(&racine, "versements-win").expect("appel gardé");
        let vise = navigateur_de_la_relance(&dossier, &racine, &g, "surveillance").await.expect("navigateur de la relance");
        assert_eq!(vise.port, nav.port, "le navigateur de la capture");

        // `garder --remplacer` vers le POST de la note : le crochet suspend la surveillance ; reprise à la main, le tour
        // REJUGE l'appel gardé : rien ne part, suspendue de nouveau.
        let remplacer = Api { quoi: "garder".into(), nom: Some("versements-win".into()), remplacer: true, ..Default::default() };
        let d = DemandeGarde {
            nom: Some("versements-win"),
            capture: Some(&m.id),
            numero: Some(num("POST", "/api/suivi/note")),
            parametres: &[],
            remplacer: true,
            champs: &[],
        };
        let mut s = trafic::garder(&ctx, &d).await;
        apres_dans(&racine, &remplacer, &mut s);
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("SUSPENDUE")), "{:?}", s.env.preuves);
        sv::geste(&racine, "versements-win", sv::Geste::Reprendre).expect("reprendre");
        let (avant_note, avant_vers) = (recu("/api/suivi/note"), recu("/api/versements2"));
        let s = jouer("2026-12-07T09:45:00", &mut essai);
        assert!(s.env.lu.as_deref().unwrap_or("").contains("rien n'est parti, surveillance suspendue"), "{:?}", s.env.lu);
        assert_eq!((recu("/api/suivi/note"), recu("/api/versements2")), (avant_note, avant_vers), "rien n'est parti");
        assert!(sv::lire(&racine).unwrap().trouver("versements-win").is_some_and(|x| x.etat.suspendue));
        // Revenu à une lecture, mais son site est « à la main » sur le poste : rien ne part non plus.
        let d = DemandeGarde { numero: Some(num("GET", "/api/versements2")), ..d };
        let mut s = trafic::garder(&ctx, &d).await;
        apres_dans(&racine, &remplacer, &mut s);
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("reprendra sa référence")), "{:?}", s.env.preuves);
        sv::geste(&racine, "versements-win", sv::Geste::Reprendre).expect("reprendre");
        essai.manuels = vec![boutique.trim_start_matches("http://").to_string()];
        let s = jouer("2026-12-07T09:50:00", &mut essai);
        assert!(s.env.lu.as_deref().unwrap_or("").contains("à relancer à la main"), "{:?}", s.env.lu);
        assert_eq!(recu("/api/versements2"), avant_vers, "rien n'est parti");
        essai.manuels.clear();
        sv::geste(&racine, "versements-win", sv::Geste::Reprendre).expect("reprendre");

        // L'onglet ouvert par une relance est refermé : plus aucun onglet de la boutique, la relance en ouvre un.
        let vide = devtools::nouvel_onglet(nav.port, "about:blank").await.expect("onglet vide");
        for c in devtools::cibles(nav.port).await.unwrap().into_iter().filter(|c| c.url.starts_with(&boutique)) {
            let _ = devtools::http(nav.port, "GET", &format!("/json/close/{}", c.id), Duration::from_secs(3)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let s = jouer("2026-12-07T10:00:00", &mut essai);
        assert!(s.env.resume.contains("1 relancée(s)"), "{}", s.env.resume);
        assert_eq!(essai.fermes, vec!["onglet ouvert par la relance, refermé".to_string()]);
        let restants = devtools::cibles(nav.port).await.unwrap();
        assert!(!restants.iter().any(|c| c.genre == "page" && c.url.starts_with(&boutique)), "{restants:?}");

        // oublier : la surveillance et son relevé effacés.
        let mut s = trafic::oublier(&ctx, Some("versements-win")).await;
        apres_dans(&racine, &Api { quoi: "oublier".into(), nom: Some("versements-win".into()), ..Default::default() }, &mut s);
        assert!(s.env.preuves.iter().any(|p| p.detail.contains("surveillance et son relevé effacés")), "{:?}", s.env.preuves);
        assert!(sv::lire(&racine).unwrap().surveillances.is_empty());

        // Rangé : un onglet de la boutique rouvert (les autres essais le cherchent), l'onglet vide fermé, la capture,
        // l'appel gardé et les notifications effacés.
        devtools::nouvel_onglet(nav.port, &format!("{boutique}/")).await.expect("onglet de la boutique");
        let _ = devtools::http(nav.port, "GET", &format!("/json/close/{}", vide.id), Duration::from_secs(3)).await;
        let _ = trafic::oublier(&ctx, Some("note-win")).await;
        let _ = std::fs::remove_dir_all(racine.join(&m.id));
        let _ = std::fs::remove_file(dossier.join(sv::NOTIFICATIONS));
        let _ = std::fs::remove_file(racine.join(sv::FICHIER));
        assert_eq!(regler("/test/remettre").await.expect("remettre").0, 200);
    }
}
