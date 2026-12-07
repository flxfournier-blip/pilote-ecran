//! Les surveillances côté commande Linux (lot L5) : `ecran api surveiller NOM …`, `surveiller NOM --pause|--reprendre|
//! --arreter`, `surveillances [--tour]`, `connexion NOM`, et le crochet de `relancer NOM --comparer [--valeurs]`, de
//! `oublier` et de `garder --remplacer`.
//!
//! La logique (stockage, options, `--quand`, calendrier, transitions, tour, comparaison) est dans
//! `ecran_commun::api::surveillance` et `comparer`, partagée avec Windows. Ici, les moyens du poste ([`Poste`]) :
//! - chaque relance est un `appel_interne` (`relancer NOM --champ ''`) : réservation implicite (l'agent de
//!   l'environnement : `surveillance` pour la minuterie), cadre, STOP, politesse, verdict, journal et historique,
//!   exactement comme une relance tapée ; la réservation prise par la commande est rendue à la fin, une fois ;
//! - un tour est REPORTÉ si l'état de l'écran (`etat.json`, écrit par la veille du service) n'est pas « calme » : le
//!   cadre poserait un STOP au premier mouvement de souris de l'utilisateur ; « calme » et immobile depuis 30 s (figé, suspect
//!   ou non) est le bureau au repos — l'utilisateur absent, la nuit — et le tour passe ([`actif_selon`]). Aussi reporté si
//!   l'écran est réservé par un autre agent ; si une capture est en cours (elle enregistrerait la relance) ;
//! - les sites jamais en surveillance sont ceux du poste ([`crate::api::SITES_MANUELS_DEFAUT`]) plus
//!   `ECRAN_API_SITES_MANUELS`, relus à chaque tour ;
//! - le navigateur d'agent se lit (`navigateur liste`) avant de relancer : fermé, rien n'est lancé ;
//! - l'onglet ouvert par une relance est refermé (`onglet fermer N --navigateur PORT`), sauf le dernier d'un
//!   navigateur (il partirait avec lui) ;
//! - une notification part par `poste::notification` (ntfy, le sujet sur l'entrée standard de curl) sur le poste
//!   réel ; dans un banc, une ligne dans `<dossier d'état>/notifications.ndjson`, jamais envoyée ; `ECRAN_NTFY=0`
//!   coupe tout ;
//! - `ECRAN_SURVEILLANCES_HORLOGE=AAAA-MM-JJTHH:MM:SS` impose l'heure d'un tour (bancs seulement : refusée sur le poste
//!   réel), pour éprouver le calendrier sans attendre.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use ecran_commun::api::politesse::Horloge;
use ecran_commun::api::surveillance::{self as sv, Communes, Moyens, Notification, Options, Surveillance};
use ecran_commun::api::{court, dossier, plage};
use ecran_commun::{Code, Effet, Enveloppe, Livraison, Preuve};
use serde_json::{json, Value};

use crate::identite;
use crate::navigateur::{analyser as analyser_ligne, Demande};
use crate::pilote::{self, Etat};

/// L'usage des sous-verbes (ajouté au message d'usage d'`ecran api`).
pub const USAGE: &str = sv::USAGE;
/// Les sous-verbes de ce lot.
const SOUS_VERBES: &[&str] = &["surveiller", "surveillances", "connexion"];
/// La variable de l'horloge d'essai.
const HORLOGE_ESSAI: &str = "ECRAN_SURVEILLANCES_HORLOGE";

/// Une option commune d'`ecran api` donnée sur la ligne, que ces sous-verbes ne prennent pas.
fn autre(d: &Demande) -> Option<&'static str> {
    [
        ("--brut", d.brut),
        ("--valeurs", d.valeurs),
        ("--remplacer", d.remplacer),
        ("--navigateur", d.navigateur.is_some()),
        ("--delai", d.delai_s.is_some()),
        ("--site", !d.sites.is_empty()),
        ("--csv", d.csv.is_some()),
        ("--vers", d.vers.is_some()),
        ("--pour", d.pour.is_some()),
        ("--toutes-pages", d.toutes_pages),
        ("--max-pages", d.max_pages.is_some()),
        ("--pause", d.pause_s.is_some()),
        ("--liste", d.liste.is_some()),
        ("--comparer", d.comparer),
        ("--rendre", d.rendre),
    ]
    .into_iter()
    .find_map(|(o, donnee)| donnee.then_some(o))
}

fn communes(d: &Demande) -> Communes<'_> {
    Communes {
        champs: &d.champs,
        parametres: &d.parametres,
        reprendre: d.reprendre,
        ecrire: d.ecrire,
        autre: autre(d),
    }
}

/// `api surveiller|surveillances|connexion …` : `None` si ce n'est pas l'un d'eux.
pub fn analyser(quoi: &str, reste: &[String], d: &mut Demande) -> Option<Result<(), String>> {
    if !SOUS_VERBES.contains(&quoi) {
        return None;
    }
    let r = sv::lire_ligne(quoi, reste, &communes(d));
    Some(r.map(|(nom, o)| {
        d.nom = nom;
        d.surveillance = Some(o);
    }))
}

/// `relancer NOM --comparer` : une lecture comparée au relevé gardé, ni fichier ni série ni écriture.
pub fn valider(d: &Demande) -> Result<(), String> {
    if d.verbe != "api" || !d.comparer {
        return Ok(());
    }
    let refus = [
        ("--brut", d.brut),
        ("--csv", d.csv.is_some()),
        ("--vers", d.vers.is_some()),
        ("--pour", d.pour.is_some()),
        ("--toutes-pages", d.toutes_pages),
        ("--ecrire", d.ecrire),
    ];
    match refus.into_iter().find(|(_, donnee)| *donnee) {
        Some((o, _)) => Err(format!("--comparer ne va pas avec {o} : une lecture, comparée au relevé gardé")),
        None => Ok(()),
    }
}

/// Les sous-verbes de ce lot, entièrement ici.
pub fn executer_local(d: &Demande) -> Option<i32> {
    if d.verbe != "api" || !SOUS_VERBES.contains(&d.quoi.as_deref()?) {
        return None;
    }
    let o = d.surveillance.clone().unwrap_or_default();
    let (e, donnees) = match d.quoi.as_deref() {
        Some("surveillances") if o.tour => tour(),
        Some("surveillances") => liste(),
        Some("connexion") => connexion(d),
        _ if o.pause || d.reprendre || o.arreter => geste(d, &o),
        _ => surveiller(d, &o),
    };
    Some(imprimer(&e, donnees, d.json))
}

/// Le texte de l'enveloppe ; `--json` : l'enveloppe et ses données.
fn imprimer(e: &Enveloppe, donnees: Option<Value>, json: bool) -> i32 {
    if !json {
        return crate::agir::rendre(e, false);
    }
    let mut v = serde_json::to_value(e).unwrap_or_else(|_| json!({"ok": false, "code_sortie": 1}));
    if let (Some(o), Some(d)) = (v.as_object_mut(), donnees) {
        o.insert("donnees".into(), d);
    }
    println!("{v}");
    i32::from(e.code_sortie.valeur())
}

/// Une enveloppe de refus (rien n'est parti) : code, résumé, suite.
fn refus(code: Code, resume: impl Into<String>, suite: Option<&str>) -> (Enveloppe, Option<Value>) {
    let mut e = Enveloppe::usage("api", resume);
    e.code_sortie = code;
    e.effet = if code == Code::Usage { Effet::Refuse } else { Effet::SansEffetProbable };
    e.suite = suite.map(String::from);
    (e, None)
}

/// Une enveloppe réussie, vérifiée sur le disque.
fn fait(resume: impl Into<String>) -> Enveloppe {
    let mut e = Enveloppe::pour("api");
    e.resume = resume.into();
    e.code_sortie = Code::Succes;
    e.effet = Effet::Verifie;
    e.livraison = Livraison::NonEnvoye;
    e
}

// ---------------------------------------------------------------------------------------------------------------
// Les moyens du poste.

/// Les moyens Linux d'une commande de surveillance (une par commande).
struct Poste {
    etat: Etat,
    agent: String,
    racine: PathBuf,
    /// La réservation était-elle libre avant la commande, et depuis quand (`--rendre`).
    libre_avant: bool,
    depuis: f64,
    /// Le sous-verbe (journal de `rendre`).
    quoi: &'static str,
    /// Ce qui a été fait en route (onglets refermés, réservation rendue).
    preuves: Vec<Preuve>,
}

/// L'heure réelle du poste.
fn heure_reelle() -> Horloge {
    Horloge {
        epoch: pilote::secondes(SystemTime::now()),
        local: pilote::horodatage_local(),
    }
}

/// L'heure de la commande : l'horloge d'essai (hors du poste réel), sinon l'heure réelle.
fn horloge(etat: &Etat) -> Result<Horloge, String> {
    let reel = heure_reelle();
    match std::env::var(HORLOGE_ESSAI).ok().filter(|v| !v.trim().is_empty()) {
        None => Ok(reel),
        Some(_) if etat.est_reel() => Err(format!("{HORLOGE_ESSAI} : jamais sur le poste réel (bancs seulement)")),
        Some(v) => sv::horloge_d_essai(&v, &reel).ok_or_else(|| format!("{HORLOGE_ESSAI} : AAAA-MM-JJTHH:MM:SS attendu")),
    }
}

impl Poste {
    fn new(quoi: &'static str) -> Result<Poste, String> {
        let etat = Etat::depuis_env();
        horloge(&etat)?;
        Ok(Poste {
            libre_avant: pilote::pilote_en_cours(&etat).is_none(),
            depuis: pilote::secondes(SystemTime::now()),
            agent: identite::agent_courant(),
            racine: crate::api::racine(),
            quoi,
            etat,
            preuves: vec![],
        })
    }

    /// Un appel complet, sans rien imprimer.
    fn appel(verbe: &str, args: &[String]) -> (Enveloppe, Option<Value>, i32) {
        match analyser_ligne(verbe, args) {
            Ok(d) => crate::api::appel_interne(d),
            Err(m) => (Enveloppe::usage(verbe, m), None, 1),
        }
    }

    /// Les ports des navigateurs d'agent ouverts (`navigateur liste`) ; `None` : on ne sait pas.
    fn ports_d_agent() -> Option<Vec<u64>> {
        let (_, corps, code) = Poste::appel("navigateur", &["liste".into()]);
        if code != 0 {
            return None;
        }
        let navs = corps?.get("donnees")?.get("navigateurs")?.as_array()?.clone();
        Some(navs.iter().filter(|n| n["d_agent"].as_bool() == Some(true)).filter_map(|n| n["port"].as_u64()).collect())
    }
}

/// Les sites jamais en surveillance : la liste du poste ([`crate::api::SITES_MANUELS_DEFAUT`] : portails à une seule
/// tentative, banques, allocations) TOUJOURS, plus `ECRAN_API_SITES_MANUELS` — la règle de [`crate::api::sites_manuels`],
/// partout depuis la finition du 04/12 (MCP et séries compris).
fn manuels_du_poste() -> Vec<String> {
    crate::api::sites_manuels()
}

/// « L'utilisateur actif » selon l'état de l'écran écrit par la veille du service (`etat.json`, clé `ecran`) : `None` s'il
/// est « calme » (décision du 03/12/2026 : reporté si l'état n'est pas « calme »), FIGÉ COMPRIS — immobile depuis
/// 30 s, c'est le bureau au repos (la nuit, l'utilisateur parti), le moment même des surveillances. Le `suspect` d'un figé
/// n'y change rien : il dit que la dernière agitation était une « vidéo » (une page rechargée dans un navigateur
/// plein écran suffit, et il reste jusqu'à la prochaine « activité »), ou que la carte graphique (vLLM) ou le son
/// travaillent — pas que l'utilisateur est là ; un écran immobile l'est autant pour un jeu en pause que pour une page lue.
/// Reporté sur activité, vidéo, ou état inconnu.
pub(super) fn actif_selon(etat: Option<&Value>) -> Option<String> {
    let Some(v) = etat else {
        return Some("état de l'écran inconnu : etat.json absent (la veille du service tourne-t-elle ?)".into());
    };
    match v["ecran"]["etat"].as_str() {
        Some("calme") => None,
        Some(x) => Some(format!("écran : {}", court(x, 20))),
        None => Some("état de l'écran inconnu".into()),
    }
}

/// Ce qu'un tour attend au plus, entre deux surveillances dues, que l'écran agité par la relance d'avant se calme.
const ATTENTE_CALME: Duration = Duration::from_secs(20);

impl Poste {
    /// « L'utilisateur actif », relu toutes les 500 ms jusqu'au calme, `delai` au plus ; un STOP arrête l'attente. Rend ce
    /// que le dernier relevé dit (`None` : calme).
    fn attendre_le_calme(&mut self, delai: Duration) -> Option<String> {
        let fin = Instant::now() + delai;
        loop {
            let r = self.felix_actif();
            if r.is_none() || self.etat.stop().is_some() || Instant::now() >= fin {
                return r;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

impl Moyens for Poste {
    fn horloge(&mut self) -> Horloge {
        horloge(&self.etat).unwrap_or_else(|_| heure_reelle())
    }

    fn alea(&mut self) -> f64 {
        use std::hash::{BuildHasher, Hasher};
        (std::collections::hash_map::RandomState::new().build_hasher().finish() % 10_001) as f64 / 10_000.0
    }

    fn stop(&mut self) -> Option<String> {
        self.etat.stop().map(|(r, _)| r)
    }

    fn reserve_par(&mut self) -> Option<String> {
        pilote::pilote_en_cours(&self.etat).map(|(a, _)| a).filter(|a| *a != self.agent)
    }

    /// L'état de l'écran écrit par la veille du service (`etat.json`) : « calme », même immobile depuis longtemps
    /// — c'est le bureau de l'utilisateur absent, le moment des surveillances ([`actif_selon`]). Inconnu (pas
    /// de veille, fichier illisible) : reporté aussi — une réservation pendant que l'utilisateur se sert de sa souris le
    /// mettrait en STOP.
    fn felix_actif(&mut self) -> Option<String> {
        let v: Option<Value> = std::fs::read(self.etat.chemin("etat.json")).ok().and_then(|o| serde_json::from_slice(&o).ok());
        actif_selon(v.as_ref())
    }

    /// Entre deux surveillances dues : la relance d'avant a agité l'écran elle-même (l'onglet ouvert puis refermé, le
    /// cadre) ; la veille le redit « calme » en 4 à 6 s (deux relevés de 2 s). Attendu 20 s au plus, STOP relu ;
    /// toujours agité : l'utilisateur est là, la suite du tour est reportée.
    fn felix_actif_entre(&mut self) -> Option<String> {
        self.attendre_le_calme(ATTENTE_CALME)
    }

    fn capture_en_cours(&mut self) -> Result<bool, String> {
        let (env, corps, _) = Poste::appel("api", &["liste".into()]);
        plage::en_cours_selon(&env, corps.as_ref()).map(|v| !v.is_empty()).map_err(|(_, m, _)| m)
    }

    fn navigateur_d_agent(&mut self) -> Option<bool> {
        Poste::ports_d_agent().map(|p| !p.is_empty())
    }

    fn sites_manuels(&mut self) -> Vec<String> {
        manuels_du_poste()
    }

    fn relancer(&mut self, s: &Surveillance) -> (Enveloppe, Option<Value>, i32) {
        // `--champ ''` : la réponse entière (ni extraits ni fichier de L3) ; la surveillance compare elle-même.
        let mut args = vec!["relancer".to_string(), s.nom.clone(), "--champ".into(), String::new()];
        for (k, v) in &s.params {
            args.push("--param".into());
            args.push(format!("{k}={v}"));
        }
        Poste::appel("api", &args)
    }

    fn fermer_onglet(&mut self, donnees: &Value) -> Option<String> {
        let (Some(port), Some(n)) = (donnees["navigateur"].as_u64(), donnees["onglet"].as_u64()) else {
            return Some("onglet ouvert par la relance laissé (son navigateur n'est pas dit)".into());
        };
        // Le dernier onglet d'un navigateur ne se ferme pas : le navigateur partirait avec lui.
        let (_, corps, _) = Poste::appel("onglets", &[]);
        let siens = corps
            .as_ref()
            .and_then(|c| c["donnees"]["onglets"].as_array())
            .map(|a| a.iter().filter(|o| o["port"].as_u64() == Some(port)).count())
            .unwrap_or(0);
        let t = if siens < 2 {
            format!("onglet {n} laissé ouvert : c'est le dernier du navigateur {port}")
        } else {
            let (env, _, code) = Poste::appel("onglet", &["fermer".into(), n.to_string(), "--navigateur".into(), port.to_string()]);
            if code == 0 {
                format!("onglet {n} ouvert par la relance, refermé")
            } else {
                format!("onglet {n} non refermé : {}", court(&env.resume, 120))
            }
        };
        self.preuves.push(Preuve::new("onglet", t.clone()));
        Some(t)
    }

    fn notifier(&mut self, n: &Notification) -> Result<(), String> {
        if std::env::var("ECRAN_NTFY").is_ok_and(|v| v.trim() == "0") {
            return Ok(());
        }
        if !self.etat.est_reel() {
            // Hors du poste réel : une ligne, jamais envoyée (ni le nom de l'appel : rien que le titre et le texte).
            let ligne = json!({"ts": n.ts, "titre": n.titre, "texte": n.texte});
            let chemin = self.etat.chemin(sv::NOTIFICATIONS);
            let mut o = std::fs::OpenOptions::new();
            o.append(true).create(true);
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&chemin).map_err(|e| format!("{} : {e}", chemin.display()))?;
            return writeln!(f, "{ligne}").map_err(|e| e.to_string());
        }
        let maison = std::env::var("HOME").unwrap_or_default();
        let sujet = std::fs::read_to_string(format!("{maison}/.config/pilote-ecran/ntfy_topic")).ok();
        let Some((mut c, config)) = crate::poste::notification(&self.etat, &n.titre, &n.texte, sujet) else {
            return Err("aucun sujet ntfy lisible".into());
        };
        let mut enfant = c
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("curl : {e}"))?;
        if let Some(mut entree) = enfant.stdin.take() {
            let _ = entree.write_all(config.as_bytes());
        }
        let fin = Instant::now() + Duration::from_secs(10);
        while Instant::now() < fin && matches!(enfant.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        match enfant.try_wait() {
            Ok(Some(s)) if s.success() => Ok(()),
            Ok(Some(s)) => Err(format!("curl : code {}", s.code().unwrap_or(-1))),
            _ => {
                let _ = enfant.kill();
                let _ = enfant.wait();
                Err("curl : délai dépassé".into())
            }
        }
    }

    fn journal(&mut self, commande: &str, args: &[String], code: i32) {
        pilote::journaliser(&self.etat, &self.agent, commande, args, code, "");
    }

    fn rendre(&mut self) {
        let verrou = pilote::verrouiller(&self.etat, Duration::from_secs(2)).ok();
        let d = Demande {
            verbe: "api".into(),
            quoi: Some(self.quoi.into()),
            ..Default::default()
        };
        let r = verrou.as_ref().map(|_| crate::api::rendre(&self.etat, &self.agent, self.libre_avant, self.depuis, &d));
        drop(verrou);
        if let Some(r) = r {
            let mut e = Enveloppe::pour("api");
            crate::api::dire_rendu(&self.etat, r, &mut e, &mut None);
            self.preuves.extend(e.preuves);
        }
    }

    fn attendre(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les sous-verbes.

/// `surveillances --tour` : les surveillances dues, une à une. Code 0, sauf erreur interne.
fn tour() -> (Enveloppe, Option<Value>) {
    let mut p = match Poste::new("surveillances") {
        Ok(p) => p,
        Err(m) => return refus(Code::Usage, m, None),
    };
    let racine = p.racine.clone();
    match sv::tour(&racine, &mut p) {
        Ok(mut b) => {
            // Relecture finale du 04/12 (C5) : un tour lancé par un agent en ligne ne lui dit pas l'état (ni les
            // écarts) d'une surveillance d'un site personnel ; la minuterie (systemd) n'est pas concernée.
            let retenus = crate::api::personnels_retenus();
            for l in b.lignes.iter_mut() {
                if let Some(nom) = l.split_once(" : ").map(|(n, _)| n.to_string()).filter(|n| surveillance_retenue(&racine, n, &retenus)) {
                    *l = format!("{nom} : relancée — {}", sv::Etat::Retenu.texte());
                }
            }
            let mut e = fait(format!("surveillances : {}", b.issue));
            if !b.lignes.is_empty() {
                e.lu = Some(b.lignes.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"));
            }
            if b.notifiees > 0 {
                e.preuves.push(Preuve::new("notifications", format!("{} envoyée(s), sans valeur", b.notifiees)));
            }
            e.preuves.extend(p.preuves);
            // La rétention tourne avec la minuterie (critique point 9 : sinon, sans nouvelle capture, jamais).
            e.preuves.extend(super::retention::selon_l_age());
            let donnees = json!({"issue": b.issue, "lignes": b.lignes, "notifiees": b.notifiees, "reporte": b.reporte});
            (e, Some(donnees))
        }
        Err(m) => refus(Code::Usage, format!("surveillances : {m}"), None),
    }
}

/// L'appel gardé `g` est-il sur un site dont les valeurs ne vont pas à ce lecteur (`retenus` : les sites personnels,
/// quand le lecteur est en ligne) ? Jugé sur l'origine de la page et sur l'adresse appelée, comme le refus d'une relance.
fn garde_retenue(g: &ecran_commun::api::Garde, retenus: &[String]) -> bool {
    crate::api::retenue(&[&format!("{}/", g.origine), &g.modele], retenus)
}

/// La surveillance de l'appel gardé `nom` est-elle retenue pour ce lecteur ? Un appel gardé qui ne se relit plus :
/// retenue, dans le doute.
fn surveillance_retenue(racine: &Path, nom: &str, retenus: &[String]) -> bool {
    !retenus.is_empty() && ecran_commun::api::lire_garde(racine, nom).map_or(true, |g| garde_retenue(&g, retenus))
}

/// `surveillances` : l'état de chacune, et le dernier tour.
fn liste() -> (Enveloppe, Option<Value>) {
    let h = match horloge(&Etat::depuis_env()) {
        Ok(h) => h,
        Err(m) => return refus(Code::Usage, m, None),
    };
    let racine = crate::api::racine();
    let mut f = match sv::lire(&racine) {
        Ok(f) => f,
        Err(m) => return refus(Code::Introuvable, m, None),
    };
    // Relecture finale du 04/12 (C5) : « condition remplie », « du nouveau », « calme » d'un site personnel ne se
    // disent pas à un agent en ligne.
    let retenus = crate::api::personnels_retenus();
    sv::retenir(&mut f, |s| surveillance_retenue(&racine, &s.nom, &retenus));
    let (resume, l) = sv::liste_texte(&f, &h);
    let mut e = fait(resume);
    if !l.is_empty() {
        e.lu = Some(l.join("\n"));
    }
    if f.surveillances.is_empty() {
        e.suite = Some("`ecran api surveiller NOM --toutes 1h` (NOM : un appel gardé en lecture, `ecran api liste`)".into());
    }
    (e, Some(sv::json(&f, &h)))
}

/// `surveiller NOM …` : la surveillance posée (ou remplacée), sa référence prise.
fn surveiller(d: &Demande, o: &Options) -> (Enveloppe, Option<Value>) {
    let mut p = match Poste::new("surveiller") {
        Ok(p) => p,
        Err(m) => return refus(Code::Usage, m, None),
    };
    let racine = p.racine.clone();
    let nom = d.nom.clone().unwrap_or_default();
    // Relecture finale du 04/12 (C5) : poser une surveillance relance l'appel, puis dit si la condition — choisie par
    // qui la pose — est remplie : un oracle sur la réponse. Sur un site personnel, jamais pour un agent en ligne ; rien
    // n'est relancé, rien n'est posé, et la réponse ne dépend pas de la condition.
    let retenus = crate::api::personnels_retenus();
    if let Some(g) = ecran_commun::api::lire_garde(&racine, &nom).ok().filter(|g| garde_retenue(g, &retenus)) {
        p.journal("api surveiller refusé", &[format!("nom={}", g.nom), "site personnel".into()], 1);
        return refus(
            Code::Usage,
            format!(
                "l'appel gardé « {} » est sur un site de données personnelles ({}) : une surveillance dit ce que vaut sa \
                 réponse (« condition remplie », « du nouveau ») — elle ne se pose pas par un agent en ligne (décision du \
                 03/12/2026) ; rien n'est parti, rien n'est posé",
                g.nom, g.origine
            ),
            Some("c'est le geste de l'utilisateur, à son terminal : dis-lui la commande à taper"),
        );
    }
    let h = p.horloge();
    let f = match sv::lire(&racine) {
        Ok(f) => f,
        Err(m) => return refus(Code::Introuvable, m, None),
    };
    let rang = f.trouver(&nom).map(|s| s.rang).unwrap_or_else(|| f.rang_libre());
    let manuels = manuels_du_poste();
    let mut s = match sv::nouvelle(&racine, &nom, o, &communes(d), &manuels, &p.agent, &h.local, rang) {
        Ok(s) => s,
        Err(m) => return refus(Code::Usage, m, Some("`ecran api liste` pour les appels gardés")),
    };
    let r = sv::prendre_reference(&racine, &mut s, &mut p);
    p.rendre();
    if let Some(code) = r.empechee {
        let (mut e, _) = refus(code, format!("rien n'est posé : {}", r.raison), None);
        e.preuves = p.preuves;
        return (e, None);
    }
    let (h, alea) = (p.horloge(), p.alea());
    let (s, resume) = match sv::poser(&racine, s, &r, &h, alea) {
        Ok(x) => x,
        Err(m) => return refus(Code::Introuvable, m, None),
    };
    // Le dossier lisible de la capture dit sa surveillance.
    let _ = dossier::refaire(&racine, dossier::LINUX, &manuels, Some(&s.capture));
    let mut e = fait(resume);
    if r.conforme {
        e.suite = Some("`ecran api surveillances` pour l'état ; la minuterie pilote-ecran-surveillances.timer la relance (posée à la bascule)".into());
    } else {
        e.code_sortie = Code::Introuvable;
        e.effet = Effet::Partiel;
        e.suite = Some(format!("si la session est perdue : `ecran api connexion {}`, connecte-toi, puis attends le prochain tour", s.nom));
    }
    e.preuves.append(&mut p.preuves);
    let mut args = vec![format!("nom={}", s.nom), s.calendrier()];
    if s.quand.is_some() {
        args.push("condition".into());
    }
    if let Some(x) = &s.etiquette {
        args.push(format!("étiquette {x}"));
    }
    args.extend(s.noms().into_iter().map(|k| format!("param {}", court(&k, 40))));
    args.push(if r.conforme { "référence prise".into() } else { "référence non prise".into() });
    p.journal("api surveiller", &args, i32::from(e.code_sortie.valeur()));
    let donnees = json!({"surveillance": s.nom, "calendrier": s.calendrier(), "titre": s.titre(), "reference": r.conforme,
        "volatils": s.volatils, "condition_remplie": r.condition, "avis": r.avis});
    (e, Some(donnees))
}

/// `surveiller NOM --pause|--reprendre|--arreter`.
fn geste(d: &Demande, o: &Options) -> (Enveloppe, Option<Value>) {
    let racine = crate::api::racine();
    let nom = d.nom.clone().unwrap_or_default();
    let g = if o.arreter {
        sv::Geste::Arreter
    } else if o.pause {
        sv::Geste::Pause
    } else {
        sv::Geste::Reprendre
    };
    let (resume, capture) = match sv::geste(&racine, &nom, g) {
        Ok(x) => x,
        Err((introuvable, m)) => {
            return refus(Code::Introuvable, m, introuvable.then_some("`ecran api surveillances`"));
        }
    };
    if g == sv::Geste::Arreter {
        let _ = dossier::refaire(&racine, dossier::LINUX, &crate::api::sites_manuels(), Some(&capture));
    }
    let args = [format!("nom={nom}"), g.option().into()];
    pilote::journaliser(&Etat::depuis_env(), &identite::agent_courant(), "api surveiller", &args, 0, "");
    (fait(resume), Some(json!({"surveillance": nom, "geste": g.option()})))
}

/// `connexion NOM` : la RACINE de l'origine de l'appel dans un nouvel onglet du navigateur d'agent, la réservation
/// rendue ; ni attente ni sonde (une réservation tenue pendant que l'utilisateur se connecte le mettrait en STOP).
fn connexion(d: &Demande) -> (Enveloppe, Option<Value>) {
    let racine = crate::api::racine();
    let nom = d.nom.clone().unwrap_or_default();
    let g = match ecran_commun::api::lire_garde(&racine, &nom) {
        Ok(g) => g,
        Err(m) => return refus(Code::Introuvable, format!("{m} — rien n'est ouvert"), Some("`ecran api liste` pour les appels gardés")),
    };
    let url = g.adresse_d_ouverture();
    let mut p = match Poste::new("connexion") {
        Ok(p) => p,
        Err(m) => return refus(Code::Usage, m, None),
    };
    let ports = Poste::ports_d_agent();
    if ports.as_ref().is_some_and(Vec::is_empty) {
        return refus(
            Code::Introuvable,
            format!("aucun navigateur d'agent n'est ouvert : rien n'est ouvert pour « {} »", g.nom),
            Some(&format!("`ecran navigateur ouvrir {url}` (le profil « pilote » garde la session), connecte-toi, puis `ecran api relancer {}`", g.nom)),
        );
    }
    // L'onglet va où la relance partira : le navigateur de la capture s'il est encore ouvert (c'est sa session qu'il
    // faut reprendre), sinon celui que le service choisit — jamais un navigateur lancé.
    let mut args = vec!["nouveau".to_string(), url.clone()];
    let port_capture = ecran_commun::api::metas(&racine).into_iter().find(|m| m.id == g.capture).map(|m| u64::from(m.port));
    if let Some(port) = port_capture.filter(|x| ports.as_ref().is_some_and(|v| v.contains(x))) {
        args.extend(["--navigateur".to_string(), port.to_string()]);
    }
    let (mut e, _, code) = Poste::appel("onglet", &args);
    p.rendre();
    if code == 0 {
        e.resume = format!(
            "{} — connecte-toi dans cet onglet du navigateur de l'agent, puis `ecran api relancer {}` (ou laisse la surveillance reprendre)",
            e.resume, g.nom
        );
    }
    e.preuves.append(&mut p.preuves);
    p.journal("api connexion", &[format!("nom={}", g.nom)], code);
    (e, Some(json!({"appel": g.nom, "adresse": url})))
}

// ---------------------------------------------------------------------------------------------------------------
// Le crochet d'après réponse : `relancer --comparer`, `oublier`, `garder --remplacer`.

/// Une preuve, dans l'enveloppe et dans le corps du service (`--json`).
fn prouver(e: &mut Enveloppe, brut: &mut Option<Value>, p: Preuve) {
    let dans_le_corps = brut.as_mut().and_then(|b| b.get_mut("preuves")).and_then(Value::as_array_mut);
    if let (Some(a), Ok(v)) = (dans_le_corps, serde_json::to_value(&p)) {
        a.push(v);
    }
    e.preuves.push(p);
}

/// Après la réponse du service. `relancer --comparer` : ce qui a changé depuis le relevé gardé (la réponse n'est pas
/// imprimée : la comparaison l'est) ; `oublier` : la surveillance et le relevé effacés ; `garder --remplacer` : la
/// référence reprise. Le code de sortie reste celui de l'appel.
pub fn apres(d: &Demande, e: &mut Enveloppe, brut: &mut Option<Value>) -> Option<i32> {
    if d.verbe != "api" {
        return None;
    }
    let racine = crate::api::racine();
    let nom = d.nom.as_deref()?;
    let r = match d.quoi.as_deref()? {
        "relancer" if d.comparer => {
            comparer(d, nom, e, brut);
            return None;
        }
        "oublier" if e.ok() => sv::oublier(&racine, nom),
        "garder" if e.ok() && d.remplacer => sv::remplace(&racine, nom, &manuels_du_poste()),
        _ => return None,
    };
    let p = match r {
        Ok(Some(t)) => Preuve::new("surveillance", t),
        Ok(None) => return None,
        Err(m) => Preuve::new("surveillance", format!("⚠ {m}")),
    };
    prouver(e, brut, p);
    None
}

fn comparer(d: &Demande, nom: &str, e: &mut Enveloppe, brut: &mut Option<Value>) {
    let racine = crate::api::racine();
    let Some(donnees) = brut.as_ref().and_then(|b| b.get("donnees")).cloned() else {
        return;
    };
    let local = horloge(&Etat::depuis_env()).unwrap_or_else(|_| heure_reelle()).local;
    match sv::comparer_relance(&racine, nom, &donnees, &d.champs, &local) {
        Ok(c) => {
            let mut lu = c.resume.clone();
            if d.valeurs && !c.valeurs.is_empty() {
                lu.push('\n');
                lu.push_str(&c.valeurs.join("\n"));
            }
            e.lu = Some(lu);
            let compte = |k: &str| c.chemins[k].as_array().map(Vec::len).unwrap_or(0);
            let args = vec![
                format!("nom={nom}"),
                format!("{} ajout(s), {} changement(s), {} retrait(s)", compte("ajouts"), compte("changes"), compte("retraits")),
            ];
            pilote::journaliser(&Etat::depuis_env(), &identite::agent_courant(), "api comparé", &args, 0, "");
            if let Some(o) = brut.as_mut().and_then(|b| b.get_mut("donnees")).and_then(Value::as_object_mut) {
                // La sortie seule de `--champ` n'est pas imprimée : le compte rendu porte la comparaison.
                o.remove("sortie");
                let valeurs = if d.valeurs { c.valeurs.clone() } else { vec![] };
                o.insert("comparaison".into(), json!({"resume": c.resume, "chemins": c.chemins, "valeurs": valeurs}));
            }
            prouver(e, brut, Preuve::new("comparé", "au relevé gardé, puis gardé comme nouveau relevé"));
        }
        Err(m) => prouver(e, brut, Preuve::new("comparé", m)),
    }
    // `--json` imprime le corps du service : l'enveloppe changée y est reportée.
    if let (Some(o), Ok(Value::Object(v))) = (brut.as_mut().and_then(Value::as_object_mut), serde_json::to_value(&*e)) {
        o.extend(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Result<Demande, String> {
        let v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        analyser_ligne(&v[0], &v[1..])
    }

    /// Relecture finale du 04/12 (C5) : la surveillance d'un appel gardé d'un site personnel est RETENUE pour un agent
    /// en ligne (ni pose, ni état) — jugée sur l'origine de la page et sur l'adresse appelée ; un appel gardé illisible :
    /// retenue, dans le doute ; un lecteur local (aucun site retenu) ou un site ordinaire : rien.
    #[test]
    fn surveillance_d_un_site_personnel_retenue() {
        use ecran_commun::api::{self as commun, Garde};
        let t = tempfile::tempdir().expect("temporaire");
        let garde = |nom: &str, origine: &str, modele: &str| Garde {
            nom: nom.into(),
            capture: "20261204-101500-x".into(),
            numero: 3,
            methode: "GET".into(),
            modele: modele.into(),
            origine: origine.into(),
            ..Default::default()
        };
        let impots = garde("impots", "https://cfspart.impots.gouv.fr", "https://cfspart.impots.gouv.fr/api/documents?annee=…");
        let ailleurs = garde("releves", "https://portail.exemple.fr", "https://api.ameliconnect.ameli.fr/releves");
        let colis = garde("colis", "https://suivi.exemple", "https://suivi.exemple/api/suivi?numero=…");
        for g in [&impots, &ailleurs, &colis] {
            commun::ecrire_garde(t.path(), g, false).expect("gardé");
        }
        let en_ligne = crate::api::sites_personnels();
        assert!(garde_retenue(&impots, &en_ligne), "l'origine de la page");
        assert!(garde_retenue(&ailleurs, &en_ligne), "l'adresse appelée");
        assert!(!garde_retenue(&colis, &en_ligne));
        assert!(surveillance_retenue(t.path(), "impots", &en_ligne) && !surveillance_retenue(t.path(), "colis", &en_ligne));
        assert!(surveillance_retenue(t.path(), "disparu", &en_ligne), "illisible : retenue");
        assert!(!surveillance_retenue(t.path(), "impots", &[]) && !garde_retenue(&impots, &[]), "L'utilisateur, Charli : rien de retenu");
        // La ligne d'un agent : `surveiller NOM --quand …` est bien une pose (pas un geste), jugée par `surveiller()`.
        let d = a(&["api", "surveiller", "impots", "--toutes", "1j", "--quand", "total >= 1"]).expect("ligne");
        let o = d.surveillance.clone().expect("options");
        assert!(!(o.pause || d.reprendre || o.arreter || o.tour) && o.quand.is_some());
    }

    /// Les lignes des sous-verbes : lues, refusées sans jamais citer une valeur, et sans réservation.
    #[test]
    fn lignes_des_surveillances() {
        let d = a(&["api", "surveiller", "colis", "--toutes", "1h", "--heures", "8-20", "--quand", "evenements.0.code == LIV",
            "--etiquette", "colis", "--champ", "evenements.0.code", "--param", "suivi=XY123", "--volatil", "genere_a"])
        .expect("surveiller");
        let o = d.surveillance.clone().expect("options");
        assert_eq!((d.quoi.as_deref(), d.nom.as_deref()), (Some("surveiller"), Some("colis")));
        assert_eq!((o.toutes.as_deref(), o.heures.as_deref(), o.etiquette.as_deref()), (Some("1h"), Some("8-20"), Some("colis")));
        assert_eq!((d.champs.len(), d.parametres.len(), o.volatils.len()), (1, 1, 1));
        assert!(!crate::navigateur::agit(&d), "local : pas de réservation à l'analyse");
        assert!(a(&["api", "surveiller", "colis", "--pause"]).expect("pause").surveillance.unwrap().pause, "--pause : un drapeau ici");
        assert!(a(&["api", "surveiller", "colis", "--reprendre"]).expect("reprendre").reprendre);
        assert!(a(&["api", "surveiller", "colis", "--arreter"]).expect("arreter").surveillance.unwrap().arreter);
        assert!(a(&["api", "surveillances", "--tour", "--json"]).expect("tour").surveillance.unwrap().tour);
        assert_eq!(a(&["api", "connexion", "colis"]).expect("connexion").nom.as_deref(), Some("colis"));
        for (ligne, attendu) in [
            (&["api", "surveiller", "colis"][..], "le rythme manque"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--ecrire"], "jamais d'écriture automatique"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--brut"], "--brut ne va pas avec `api surveiller`"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--comparer"], "--comparer ne va pas"),
            (&["api", "surveiller", "colis", "--pause", "--param", "a=1"], "--champ et --param ne vont pas"),
            (&["api", "surveillances", "--reprendre"], "--reprendre va avec `api surveiller NOM`"),
            (&["api", "surveillances", "--champ", "a"], "--champ et --param ne vont pas"),
            (&["api", "connexion"], "un seul nom"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--param", "suivi"], "NOM=VALEUR"),
        ] {
            let e = a(ligne).expect_err(attendu);
            assert!(e.contains(attendu), "{ligne:?} : {e}");
            assert!(!e.contains("XY123"), "{e}");
        }
        // `--pause S` reste l'option des séries ailleurs.
        assert_eq!(a(&["api", "relancer", "x", "--pour", "p=1..2", "--pause", "2"]).expect("série").pause_s, Some(2.0));
    }

    /// `relancer --comparer [--valeurs]` : lu, et ce qui ne va pas avec lui refusé.
    #[test]
    fn relancer_comparer() {
        let d = a(&["api", "relancer", "versements", "--comparer", "--valeurs"]).expect("comparer");
        assert!(d.comparer && d.valeurs);
        assert!(a(&["api", "relancer", "versements", "--valeurs"]).unwrap_err().contains("--valeurs va avec"));
        assert!(a(&["api", "relancer", "versements", "--comparer", "--brut"]).unwrap_err().contains("--comparer ne va pas avec --brut"));
        assert!(a(&["api", "relancer", "versements", "--comparer", "--ecrire"]).unwrap_err().contains("--ecrire"));
        assert!(a(&["api", "appeler", "3", "--comparer"]).unwrap_err().contains("--comparer va avec `api relancer`"));
        assert!(a(&["api", "relancer", "versements", "--comparer", "--champ", "paiements.0"]).is_ok());
    }

    /// « L'utilisateur actif » : calme passe, immobile depuis 30 s aussi (figé, suspect ou non : le bureau au repos, la nuit) ;
    /// activité, vidéo et état inconnu reportent le tour.
    #[test]
    fn utilisateur_actif_selon_l_ecran() {
        let e = |ecran: Value| Some(json!({"ecran": ecran}));
        assert_eq!(actif_selon(e(json!({"etat": "calme", "pct": 0})).as_ref()), None);
        let repos = json!({"etat": "calme", "pct": 0, "fige_depuis_s": 31, "suspect": false});
        assert_eq!(actif_selon(e(repos).as_ref()), None, "bureau immobile : l'utilisateur absent, le tour passe");
        // Le banc l'a montré : un bureau au repos est « suspect » dès que la dernière agitation était une « vidéo ».
        let apres_video = json!({"etat": "calme", "pct": 0, "fige_depuis_s": 30, "suspect": true});
        assert_eq!(actif_selon(e(apres_video).as_ref()), None, "immobile après une grande agitation : le tour passe aussi");
        assert!(actif_selon(e(json!({"etat": "activité", "pct": 3.2})).as_ref()).is_some_and(|r| r.contains("activité")));
        assert!(actif_selon(e(json!({"etat": "vidéo", "pct": 55.0})).as_ref()).is_some());
        assert!(actif_selon(e(json!({})).as_ref()).is_some_and(|r| r.contains("inconnu")));
        assert!(actif_selon(None).is_some_and(|r| r.contains("etat.json absent")));
    }

    /// Relecture finale du 04/12 (C57) : entre deux surveillances dues, l'écran agité par la relance d'avant est
    /// ATTENDU calme (la veille le redit en 4 à 6 s), 20 s au plus ; un STOP arrête l'attente ; toujours agité au bout
    /// du délai : l'utilisateur est là, la suite est reportée. Seule l'implémentation par défaut du tour (un seul relevé)
    /// avait un essai : remplacer la boucle par un relevé ne faisait rien tomber.
    #[test]
    fn utilisateur_actif_entre_attend_que_l_ecran_se_calme() {
        let t = tempfile::tempdir().expect("temporaire");
        let etat = |t: &tempfile::TempDir| Etat { dossier: t.path().join("etat"), reel: t.path().join("reel") };
        let dire = |e: &Etat, ecran: &str| e.ecrire("etat.json", &json!({"ecran": {"etat": ecran}}).to_string()).expect("etat.json");
        std::fs::create_dir_all(t.path().join("reel")).expect("reel");
        let mut p = Poste {
            etat: etat(&t),
            agent: "surveillance".into(),
            racine: t.path().join("api"),
            libre_avant: true,
            depuis: 0.0,
            quoi: "surveillances",
            preuves: vec![],
        };
        // La relance d'avant a agité l'écran ; la veille le redit calme 1,2 s plus tard : attendu, le tour continue.
        dire(&p.etat, "activité");
        assert!(p.felix_actif().is_some_and(|r| r.contains("activité")), "un seul relevé : actif");
        let veille = etat(&t);
        let fil = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            dire(&veille, "calme");
        });
        let debut = Instant::now();
        assert_eq!(p.felix_actif_entre(), None, "le calme est attendu");
        assert!((Duration::from_secs(1)..Duration::from_secs(10)).contains(&debut.elapsed()), "{:?}", debut.elapsed());
        fil.join().expect("fil");
        // Toujours agité au bout du délai : l'utilisateur est là.
        dire(&p.etat, "vidéo");
        let debut = Instant::now();
        assert!(p.attendre_le_calme(Duration::from_millis(700)).is_some_and(|r| r.contains("vidéo")));
        assert!(debut.elapsed() >= Duration::from_millis(700), "tout le délai : {:?}", debut.elapsed());
        assert_eq!(ATTENTE_CALME, Duration::from_secs(20));
        // Un STOP arrête l'attente aussitôt (le tour gèlera).
        p.etat.ecrire("stop", "[cadre] souris bougée par l'utilisateur").expect("stop");
        let debut = Instant::now();
        assert!(p.felix_actif_entre().is_some());
        assert!(debut.elapsed() < Duration::from_secs(2), "{:?}", debut.elapsed());
    }

    /// Les sites jamais en surveillance : la liste du poste toujours (banques comprises), quoi que dise
    /// `ECRAN_API_SITES_MANUELS` (qui ne fait qu'ajouter ici).
    #[test]
    fn manuels_du_poste_gardent_les_banques() {
        let m = manuels_du_poste();
        for site in ["banque.example", "neobanque.example", "banque-en-ligne.example", "portail-pro.example"] {
            assert!(m.iter().any(|x| x == site), "{site} : {m:?}");
        }
    }

    /// L'horloge d'essai : l'heure donnée, son instant au décalage du poste ; illisible : refusée.
    #[test]
    fn horloge_d_essai() {
        let r = heure_reelle();
        let h = sv::horloge_d_essai("2026-12-04T10:00:00", &r).expect("essai");
        assert_eq!(h.local, "2026-12-04T10:00:00");
        assert_eq!(h.local_de(h.epoch), "2026-12-04T10:00:00", "même décalage que le poste");
        assert!(sv::horloge_d_essai("demain", &r).is_none());
    }
}
