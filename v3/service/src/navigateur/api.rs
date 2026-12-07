//! `ecran api` sous Linux : un site sans API devient une API (03/12/2026).
//!
//! La partie commune à Linux et Windows (relevé des échanges, HAR, carte des points d'entrée, masquage, rejeu) est
//! dans `ecran_commun::api` ; ici, la glue avec la prise DevTools du service : écouter `Network.*` sur les pages du
//! navigateur DE L'AGENT (celui de l'utilisateur est refusé par `choisir_navigateur`), demander les corps, écrire la capture
//! dans `~/.local/state/pilote-ecran/api/ID/`, choisir l'onglet du même site pour rejouer, rendre l'enveloppe.
//!
//! Une capture à la fois, 30 minutes et 3 000 échanges au plus (elle s'écrit d'elle-même au plafond). Un onglet
//! ouvert pendant la capture est écouté dès qu'il est vu (ses toutes premières requêtes peuvent manquer :
//! `ecran recharger`).

// Comme `verbes.rs` : un refus est rendu sous la forme de sa réponse complète (`Err(Rendu)`), aussitôt rendue ; la
// capture lue sur le disque n'existe qu'un instant (`Source::Disque`).
#![allow(clippy::result_large_err, clippy::large_enum_variant)]

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ecran_commun::api::{self as commun, historique, politesse, verdict, ALire, Echange, Garde, Meta, Perdu, Releve};
use ecran_commun::{Code, Effet, Preuve};
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::verbes::{
    choisir_navigateur, controler, echec_cdp, fait, journaliser, lu, navigateurs, non_conforme, ouvrir_onglet_suivi,
    pas_fait, refus, Demande, Nav, Rendu,
};
use crate::agir::Refus;
use crate::devtools::{Devtools, Page};
use crate::pont::Etat;

struct Capture {
    releve: Releve,
    dossier: PathBuf,
    /// Corps demandés à DevTools, pas encore rendus.
    en_attente: usize,
}

struct Active {
    cap: Arc<Mutex<Capture>>,
    arret: watch::Sender<bool>,
    tache: JoinHandle<()>,
}

/// La capture en cours (une à la fois).
fn active() -> &'static Mutex<Option<Active>> {
    static A: OnceLock<Mutex<Option<Active>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(None))
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn local_maintenant() -> String {
    crate::agir::gardes::horodatage_local(SystemTime::now())
}

/// L'heure du service pour les dates vivantes (lot L4) : son jour local ; `ECRAN_AUJOURDHUI_ESSAI` hors du poste réel
/// seulement.
fn horloge_des_dates(e: &Etat) -> commun::plage::Horloge {
    commun::plage::Horloge::du_poste(&local_maintenant(), e.milieu.dossiers.est_reel())
}

// ---------------------------------------------------------------------------------------------------------------
// Les sites de santé (liste et règle posées par le lot L0a ; refus à la capture et au rejeu, lot L2).

/// Les sites qui portent des données de santé de TIERS : jamais capturés ni rejoués. `ECRAN_API_SITES_SANTE` AJOUTE
/// à cette liste, n'en retire rien (relecture finale du 04/12, C41 : elle la remplaçait ; motifs de `commun::sites` :
/// hôte et sous-domaines, `hôte:port`, `https://origine`). Le logiciel métier local de l'installation d'origine :
/// ports 8031, 8034 et 8039, en bouclage, sur le tailnet et sous `.local` (adresses d'EXEMPLE : ajoute les tiennes
/// par la variable). Le DMP (« Web PS DMP », `dmp.fr`, onglet professionnel, CPS ou e-CPS) et la messagerie
/// sécurisée de santé (Mailiz, `mailiz.mssante.fr`, et les autres opérateurs sous `mssante.fr`) : noms relevés le
/// 04/12/2026 sur les pages de l'ANS (critique du 03/12, point 4).
pub(crate) const SITES_SANTE_DEFAUT: &str = "espacepro.ameli.fr,dmp.fr,mssante.fr,127.0.0.1:8031,127.0.0.1:8034,127.0.0.1:8039,\
    localhost:8031,localhost:8034,localhost:8039,100.64.0.1:8034,[fd7a:115c:a1e0::1]:8034,\
    poste.exemple.ts.net:8034,poste.local:8034";

/// Un site de santé, refusé à la capture et au rejeu ? Ceux de la liste (le défaut, plus `ECRAN_API_SITES_SANTE`),
/// par leur nom ou par l'adresse réellement jointe (`distante`) ; et, sur le POSTE RÉEL seulement, toute origine du
/// poste ou du tailnet hors de `ECRAN_API_SITES_LOCAUX` (défaut vide) : un service local inconnu peut porter des
/// données de santé, et un port change. Du poste : par le nom (`commun::sites::locale` : 127/8, localhost, ::1,
/// 100.64/10, *.ts.net, *.local, nom sans point… ; et le nom du poste, même écrit en entier), ou par l'adresse jointe
/// (`adresse_du_poste`). Le banc n'est pas concerné (sa boutique écoute sur 127.0.0.1).
///
/// Jugé aussi sur l'adresse RÉELLEMENT jointe (lot L2) : un nom public mène au poste (`localtest.me` → ::1,
/// `127.0.0.1.nip.io` → 127.0.0.1:8039, la v3) et aucune liste de noms ne les tient tous. Le relevé lit
/// `remoteIPAddress` et `remotePort` à chaque réponse (`commun::api::Releve`), les passe ici et les garde dans
/// l'échange (`serverIPAddress` du HAR) : garder, appeler et relancer refusent aussi sur l'adresse.
#[allow(dead_code)] // la règle d'une adresse seule ; la capture et le rejeu passent par `juge_sante`
pub(crate) fn site_sante(url: &str, distante: Option<SocketAddr>, poste_reel: bool) -> bool {
    juge_sante(poste_reel)(url, distante)
}

/// Le juge des sites de santé d'une capture ou d'un rejeu (la règle de [`site_sante`]), ses listes et le nom du poste
/// lus UNE fois : il juge chaque échange.
fn juge_sante(poste_reel: bool) -> commun::caviardage::Juge {
    let lire = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let (sante, locaux, poste) = (lire("ECRAN_API_SITES_SANTE"), lire("ECRAN_API_SITES_LOCAUX"), nom_du_poste());
    Arc::new(move |url: &str, distante: Option<SocketAddr>| {
        site_sante_selon(url, distante, poste_reel, sante.as_deref(), locaux.as_deref(), poste.as_deref())
    })
}

/// Les comptes d'un TIERS du foyer (un proche, connecté sous SA propre identité : ses comptes, jamais) : jamais
/// capturés, gardés ni rejoués, même avec `--ecrire` (finition du 04/12, critique point 4 : la documentation le
/// promettait, le code ne le tenait qu'à l'automatique). Motifs de `commun::sites` ; le défaut est un EXEMPLE fictif,
/// à remplacer par les sites concernés.
pub(crate) const SITES_DE_TIERS_DEFAUT: &str = "allocations.example";

/// Le juge des comptes de tiers ([`SITES_DE_TIERS_DEFAUT`]), par l'adresse ou l'adresse jointe.
fn juge_tiers() -> commun::caviardage::Juge {
    let liste = commun::sites::liste(Some(SITES_DE_TIERS_DEFAUT));
    Arc::new(move |url: &str, distante: Option<SocketAddr>| commun::caviardage::sante_selon(&liste, url, distante))
}

/// Ce qu'on dit d'un compte de tiers (aucune valeur).
const TIERS: &str = "le compte d'un tiers du foyer";

/// Lot L2 : un échange qui ne se garde ni ne se rejoue jamais, même avec `--ecrire` — d'un site de santé (son
/// adresse, l'adresse jointe, la page d'où il part), du compte d'un tiers, une connexion, un secret retiré à la
/// capture, un envoi multipart non gardé. La raison, sans aucune valeur.
fn jamais_rejoue(e: &Etat, x: &Echange) -> Option<String> {
    jamais_rejoue_selon(e.milieu.dossiers.est_reel(), x)
}

/// La règle de [`jamais_rejoue`], le poste (réel ou banc) donné.
fn jamais_rejoue_selon(poste_reel: bool, x: &Echange) -> Option<String> {
    if commun::caviardage::de_sante(&juge_sante(poste_reel), x) {
        return Some(format!("la n° {} vient d'un site de santé : jamais gardée ni rejouée", x.numero));
    }
    if commun::caviardage::de_sante(&juge_tiers(), x) {
        return Some(format!("la n° {} vient de {TIERS} : jamais gardée ni rejouée", x.numero));
    }
    commun::caviardage::refus(x)
}

/// Relecture du lot L9 (critique du plan, point 5 ; décision du 03/12/2026) : les valeurs d'un site personnel ne vont
/// qu'à Charli, l'agent local. La commande met dans `d.sans_valeurs` les sites personnels du poste quand son lecteur est
/// un agent en ligne et que la ligne montrerait des valeurs (`appeler` et `relancer` hors `--vers` seul, `voir
/// --valeurs`) : ici, l'origine du site visé si une des adresses (page, appel, origine gardée) en relève — la ligne est
/// alors refusée, rien ne part.
fn site_sans_valeurs(d: &Demande, adresses: &[&str]) -> Option<String> {
    if d.sans_valeurs.is_empty() {
        return None;
    }
    adresses
        .iter()
        .filter(|a| !a.is_empty())
        .find(|a| commun::sites::correspond(a, &d.sans_valeurs))
        .map(|a| commun::origine(a))
}

/// Le refus d'une ligne dont les valeurs ne vont pas à ce lecteur (`qui` : « l'appel gardé « NOM » », « la n° N ») ;
/// `vers` : la même commande avec `--vers DOSSIER`.
fn refus_sans_valeurs(qui: &str, site: &str, vers: &str) -> Rendu {
    pas_fait(
        "api",
        Code::Usage,
        format!(
            "{qui} est sur un site de données personnelles ({site}) : ses valeurs ne vont qu'à Charli, l'agent local, \
             jamais à un agent en ligne (décision du 03/12/2026) — rien n'est parti"
        ),
        Some(&format!(
            "`{vers}` range la réponse dans un fichier du poste (sans --json, --champ, --csv sur la sortie ni \
             --comparer) : dis à l'utilisateur où elle est"
        )),
    )
    .into()
}

/// La suite d'un échange qui ne se rejoue jamais.
const SUITE_JAMAIS_REJOUE: &str = "une connexion se fait dans le navigateur (`ecran remplir … --stdin --secret`), \
    jamais par un rejeu ; garde plutôt l'appel qu'elle ouvre (`ecran api voir ID` pour la carte)";

fn site_sante_selon(
    url: &str,
    distante: Option<SocketAddr>,
    poste_reel: bool,
    sante: Option<&str>,
    locaux: Option<&str>,
    poste: Option<&str>,
) -> bool {
    // Le défaut TOUJOURS, plus les sites de la variable (C41), comme les listes des sites à la main et personnels.
    let mut sites = commun::sites::liste(Some(SITES_SANTE_DEFAUT));
    sites.extend(commun::sites::liste(sante));
    // L'adresse jointe, écrite en origine : `http://127.0.0.1.nip.io:8039/` a joint `127.0.0.1:8039`.
    let jointe = distante.map(|a| format!("http://{a}/"));
    if commun::sites::correspond(url, &sites) || jointe.is_some_and(|j| commun::sites::correspond(&j, &sites)) {
        return true;
    }
    let du_poste = || {
        commun::sites::locale(url)
            || poste.is_some_and(|p| commun::sites::correspond(url, &commun::sites::liste(Some(p))))
            || distante.is_some_and(|a| adresse_du_poste(a.ip()))
    };
    poste_reel && du_poste() && !commun::sites::correspond(url, &commun::sites::liste(locaux))
}

/// Le nom du poste (`/proc/sys/kernel/hostname`) : `http://NOM:PORT/` mène au poste par `/etc/hosts`, même quand le
/// nom est écrit en entier (`poste.maison`). Illisible : rien.
fn nom_du_poste() -> Option<String> {
    let nom = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?.trim().to_lowercase();
    commun::sites::motif_valide(&nom).then_some(nom)
}

/// Une adresse du poste lui-même : bouclage et tailnet (`commun::sites::adresse_locale`), lien local (169.254/16,
/// fe80::/10), ou celle d'une de ses interfaces (réseau local, pont des conteneurs : un service qui écoute sur
/// 0.0.0.0 s'y joint aussi). Une prise UDP ne s'attache qu'à une adresse du poste ; rien n'est envoyé.
fn adresse_du_poste(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    let lien_local = match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    };
    commun::sites::adresse_locale(ip) || lien_local || std::net::UdpSocket::bind((ip, 0)).is_ok()
}

pub(super) async fn verbe(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    match d.quoi.as_deref().unwrap_or("") {
        "capturer" => capturer(e, d).await,
        "arreter" => arreter(e, d).await,
        "liste" => liste(e).await,
        "voir" => voir(e, d).await,
        "appeler" => appeler(e, d, echeance).await,
        "garder" => garder(e, d).await,
        "relancer" => relancer(e, d, echeance).await,
        "oublier" => oublier(e, d).await,
        "politesse" => politesse_des_sites(e, d), // lot L1
        autre => pas_fait(
            "api",
            Code::Usage,
            format!("api : « {autre} » inconnu (capturer, arreter, liste, voir, appeler, garder, relancer, oublier, politesse)"),
            None,
        )
        .into(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Capturer.

/// Les pages suivies d'un navigateur : onglets ET cadres hors processus (un formulaire embarqué parle aussi au site).
async fn pages_du_port(dt: &Devtools, port: u16) -> Vec<Arc<Page>> {
    let mut v: Vec<Arc<Page>> = dt.pages_vivantes().await.into_iter().filter(|p| p.port == port).collect();
    v.sort_by_key(|p| p.numero);
    v
}

/// Active l'écoute du réseau d'une page ; rend la tâche qui en reçoit les événements (rien si Chrome refuse).
async fn activer(p: Arc<Page>, cap: Arc<Mutex<Capture>>, arret: watch::Receiver<bool>) -> Option<JoinHandle<()>> {
    // S'abonner AVANT d'activer : aucune requête entre les deux n'est perdue.
    let rx = p.ecouter();
    if p.appeler("Network.enable", commun::parametres_ecoute(), Duration::from_secs(5)).await.is_err() {
        return None;
    }
    Some(tokio::spawn(ecouter(p, cap, rx, arret)))
}

async fn capturer(e: &Etat, d: &Demande) -> Rendu {
    let v = "api";
    // Tenu jusqu'à l'inscription : deux `capturer` simultanés ne démarrent pas deux captures.
    let mut a = active().lock().await;
    if let Some(x) = a.as_ref() {
        let m = x.cap.lock().await.releve.meta.clone();
        return pas_fait(
            v,
            Code::Usage,
            format!("une capture tourne déjà : « {} » ({}), navigateur {}", commun::nom_ou_id(&m), m.id, m.port),
            Some("`ecran api arreter` d'abord (une capture à la fois)"),
        )
        .into();
    }
    let nav = match choisir_navigateur(e, d, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    let pages = pages_du_port(&e.devtools, nav.port).await;
    if pages.is_empty() {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("le {} n'a aucune page suivie", nav.nom()),
            Some("`ecran aller URL` pour ouvrir une page du site, puis relance la capture"),
        )
        .into();
    }
    // Lot L2 : les sites gardés (`--site`, sinon celui de l'onglet actif) ; un site de santé n'est jamais capturé.
    let juge = juge_sante(e.milieu.dossiers.est_reel());
    let actif = adresse_onglet_actif(&pages).await;
    let (sites, par_defaut) = commun::caviardage::sites_de_capture(&d.sites, actif.as_deref());
    if let Some(m) = sites.iter().find(|m| commun::caviardage::motif_de_sante(&juge, m)) {
        let resume = if par_defaut {
            format!("l'onglet actif est sur un site de santé ({m}) : jamais capturé — rien n'est démarré")
        } else {
            format!("« {m} » est un site de santé : jamais capturé — rien n'est démarré")
        };
        return pas_fait(v, Code::Usage, resume, Some("`--site SITE` pour capturer un autre site")).into();
    }
    if let Some(m) = sites.iter().find(|m| commun::caviardage::motif_de_sante(&juge_tiers(), m)) {
        let resume = if par_defaut {
            format!("l'onglet actif est sur {TIERS} ({m}) : jamais capturé — rien n'est démarré")
        } else {
            format!("« {m} » est {TIERS} : jamais capturé — rien n'est démarré")
        };
        return pas_fait(v, Code::Usage, resume, Some("`--site SITE` pour capturer un autre site")).into();
    }
    let racine = e.milieu.dossiers.api();
    let nom = commun::nettoyer_nom(d.nom.as_deref());
    let debut_local = local_maintenant();
    let debut = epoch();
    let id = commun::identifiant(&racine, &nom, &debut_local, debut);
    let meta = Meta {
        id: id.clone(),
        nom,
        par: d.lecteur.clone(),
        port: nav.port,
        profil: nav.entree.as_ref().map(|x| x.profil.clone()).unwrap_or_default(),
        debut,
        debut_local,
        sites: sites.clone(),
        site_par_defaut: par_defaut,
        ..Default::default()
    };
    let cap = Arc::new(Mutex::new(Capture {
        // Le compte d'un tiers (les allocations) est écarté échange par échange, comme un site de santé : une capture « tous
        // les sites » (onglet vide, sans `--site`) ne le garde pas non plus (relecture finale du 04/12).
        releve: Releve::nouveau(meta.clone()).avec_sante(juge).avec_tiers(juge_tiers()),
        dossier: racine.join(&id),
        en_attente: 0,
    }));
    let (tx, rx) = watch::channel(false);
    // L'écoute est active sur chaque page AVANT la réponse : la première requête de l'agent après ce verbe est vue.
    let mut suivies: HashMap<String, Option<JoinHandle<()>>> = HashMap::new();
    for p in &pages {
        let h = activer(p.clone(), cap.clone(), rx.clone()).await;
        suivies.insert(p.id.clone(), h);
    }
    let ecoutees = suivies.values().filter(|h| h.is_some()).count();
    if ecoutees == 0 {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("le {} refuse l'écoute du réseau (Network.enable) sur ses {} page(s)", nav.nom(), pages.len()),
            Some("`ecran page` pour voir l'état de l'onglet"),
        )
        .into();
    }
    let tache = tokio::spawn(tenir(e.devtools.clone(), nav.port, cap.clone(), rx, suivies));
    *a = Some(Active { cap, arret: tx, tache });
    drop(a);
    journaliser(
        e,
        d,
        vec!["capturer".into(), id.clone(), format!("navigateur {}", nav.port), format!("{} site(s)", sites.len())],
        0,
        "",
    );
    let mut env = fait(
        v,
        format!("capture « {} » démarrée sur le {}", commun::nom_ou_id(&meta), nav.nom()),
        "Network.enable",
        vec![
            Preuve::new("relu", format!("écoute du réseau active sur {ecoutees} page(s)")),
            Preuve::new("sites", commun::caviardage::ligne_sites(&sites, par_defaut)),
            Preuve::new("caviardage", commun::caviardage::PROMESSE),
        ],
    );
    env.suite = Some(format!(
        "sers-toi du site (ou laisse l'utilisateur le faire), puis `ecran api arreter` ; 30 minutes au plus ({id})"
    ));
    Rendu {
        env,
        donnees: Some(
            json!({"id": id, "port": nav.port, "pages": ecoutees, "sites": sites, "site_par_defaut": par_defaut}),
        ),
    }
}

/// L'adresse de l'onglet actif : le plus récemment actif de `/json/list` (cadres exclus).
async fn adresse_onglet_actif(pages: &[Arc<Page>]) -> Option<String> {
    let mut v = vec![];
    for p in pages.iter().filter(|p| p.parent.is_none()) {
        v.push((p.lire_ordre().await, p.lire_url().await));
    }
    v.into_iter().min_by_key(|(o, _)| *o).map(|(_, u)| u)
}

/// La boucle d'une capture : écoute les pages qui apparaissent, s'arrête sur demande, au plafond ou après 30 min.
async fn tenir(
    dt: Arc<Devtools>,
    port: u16,
    cap: Arc<Mutex<Capture>>,
    mut arret: watch::Receiver<bool>,
    mut suivies: HashMap<String, Option<JoinHandle<()>>>,
) {
    let fin = Instant::now() + Duration::from_secs(commun::DUREE_MAX_S);
    let mut auto: Option<&str> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            r = arret.changed() => {
                if r.is_err() || *arret.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep_until(fin) => {
                auto = Some("30 minutes écoulées");
                break;
            }
        }
        if cap.lock().await.releve.meta.pleine {
            auto = Some("plafond de 3 000 échanges atteint");
            break;
        }
        for p in pages_du_port(&dt, port).await {
            if !suivies.contains_key(&p.id) {
                let h = activer(p.clone(), cap.clone(), arret.clone()).await;
                suivies.insert(p.id.clone(), h);
            }
        }
    }
    if let Some(raison) = auto {
        // Fin d'elle-même : on la retire et on l'écrit — sauf si `arreter` l'a prise entre-temps.
        let prise = {
            let mut a = active().lock().await;
            match a.as_ref() {
                Some(x) if Arc::ptr_eq(&x.cap, &cap) => a.take(),
                _ => None,
            }
        };
        if let Some(x) = prise {
            let _ = x.arret.send(true);
            attendre_pages(suivies).await;
            if let Err(m) = finir(&cap, raison).await {
                eprintln!("ecran api : capture arrêtée ({raison}) mais pas écrite : {m}");
            }
        }
        return;
    }
    attendre_pages(suivies).await;
}

async fn attendre_pages(suivies: HashMap<String, Option<JoinHandle<()>>>) {
    for h in suivies.into_values().flatten() {
        let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
    }
}

/// Les événements d'une page, jusqu'à l'arrêt ; puis l'écoute du réseau est coupée.
async fn ecouter(
    p: Arc<Page>,
    cap: Arc<Mutex<Capture>>,
    mut rx: broadcast::Receiver<Value>,
    mut arret: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Ok(v) => recevoir(&p, &cap, &v).await,
                Err(broadcast::error::RecvError::Lagged(n)) => cap.lock().await.releve.meta.perdus += n,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            r = arret.changed() => {
                if r.is_err() || *arret.borrow() {
                    break;
                }
            }
        }
    }
    // Les corps déjà demandés se lisent encore (3 s au plus) : couper l'écoute avant les perdrait.
    let fin = Instant::now() + Duration::from_secs(3);
    while cap.lock().await.en_attente > 0 && Instant::now() < fin {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = p.appeler("Network.disable", json!({}), Duration::from_secs(2)).await;
}

async fn recevoir(p: &Arc<Page>, cap: &Arc<Mutex<Capture>>, v: &Value) {
    let a = {
        let mut c = cap.lock().await;
        let a = c.releve.evenement(&p.id, v, epoch());
        if a.is_some() {
            c.en_attente += 1;
        }
        a
    };
    if let Some(a) = a {
        tokio::spawn(lire_corps(p.clone(), cap.clone(), a));
    }
}

/// Le corps d'une réponse ou d'un envoi, demandé à DevTools, rangé dans le relevé.
async fn lire_corps(p: Arc<Page>, cap: Arc<Mutex<Capture>>, a: ALire) {
    let (methode, requete, i, reponse) = match a {
        ALire::Reponse { requete, i, .. } => ("Network.getResponseBody", requete, i, true),
        ALire::Envoi { requete, i, .. } => ("Network.getRequestPostData", requete, i, false),
    };
    let r = p.appeler(methode, json!({"requestId": requete}), Duration::from_secs(8)).await;
    let mut c = cap.lock().await;
    c.en_attente = c.en_attente.saturating_sub(1);
    if let Ok(v) = r {
        if reponse {
            c.releve.reponse_lue(i, &v);
        } else {
            c.releve.envoi_lu(i, &v);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Arrêter, retrouver une capture.

/// Attend les corps encore demandés (5 s au plus), puis écrit la capture. Rend la méta, le chemin du HAR, la carte
/// des points d'entrée et l'appel suivant conseillé (calculés sous le verrou : les échanges ne sont pas recopiés).
async fn finir(cap: &Arc<Mutex<Capture>>, raison: &str) -> Result<(Meta, PathBuf, String, String), String> {
    finir_sous(cap, raison, Duration::from_secs(5)).await
}

/// [`finir`], en attendant les corps encore demandés `attente` au plus.
async fn finir_sous(cap: &Arc<Mutex<Capture>>, raison: &str, attente: Duration) -> Result<(Meta, PathBuf, String, String), String> {
    let t = Instant::now() + attente;
    while cap.lock().await.en_attente > 0 && Instant::now() < t {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut c = cap.lock().await;
    c.releve.clore(epoch(), &local_maintenant(), raison);
    let chemin = commun::ecrire(&c.dossier, &c.releve.meta, &c.releve.echanges)?;
    let resume = commun::resume_texte(&c.releve.meta, &c.releve.echanges, Some(&chemin), false, false);
    let suite = commun::suite_de(&c.releve.meta, &c.releve.echanges);
    Ok((c.releve.meta.clone(), chemin, resume, suite))
}

/// Le service s'arrête (SIGTERM de systemd ou d'un démontage, SIGINT) : la capture en cours, qui n'existe qu'en
/// mémoire jusqu'à `arreter`, est écrite telle qu'elle est (raison « service arrêté »), sans attendre les corps encore
/// demandés à DevTools. Rend la ligne pour le journal du service — un identifiant et un nombre, jamais une valeur ;
/// `None` : aucune capture en cours. Relecture finale du 04/12 (C42) : jusqu'à 30 minutes de relevé disparaissaient
/// sans un mot à chaque redémarrage du service.
pub(crate) async fn ecrire_a_l_arret() -> Option<String> {
    let x = active().lock().await.take()?;
    let _ = x.arret.send(true);
    Some(match finir_sous(&x.cap, "service arrêté", Duration::ZERO).await {
        Ok((m, ..)) => format!("capture {} écrite ({} échange(s)) : le service s'arrête pendant qu'elle tournait", m.id, m.echanges),
        Err(m) => format!("capture en cours NON écrite à l'arrêt du service : {m}"),
    })
}

async fn arreter(e: &Etat, d: &Demande) -> Rendu {
    let v = "api";
    let prise = active().lock().await.take();
    let Some(x) = prise else {
        return pas_fait(
            v,
            Code::Introuvable,
            "aucune capture en cours",
            Some("`ecran api liste` pour les captures déjà écrites"),
        )
        .into();
    };
    let _ = x.arret.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(8), x.tache).await;
    match finir(&x.cap, "demandé").await {
        Ok((m, chemin, resume, suite)) => {
            let nombres = vec![format!("{} échange(s)", m.echanges), format!("{} caviardée(s)", m.caviardes)];
            journaliser(e, d, [vec!["arreter".into(), m.id.clone()], nombres].concat(), 0, "");
            let mut env = fait(
                v,
                format!(
                    "capture « {} » arrêtée : {} échange(s) gardé(s), {} point(s) d'entrée",
                    commun::nom_ou_id(&m),
                    m.echanges,
                    m.points
                ),
                "Network.disable",
                vec![
                    Preuve::new("relu", format!("écrite : {}", chemin.display())),
                    // Lot L2 : la preuve du caviardage, en nombres seulement.
                    Preuve::new("caviardage", commun::caviardage::compte_rendu(&m)),
                ],
            );
            env.lu = Some(resume);
            env.suite = Some(suite);
            Rendu {
                env,
                donnees: Some(json!({"id": m.id, "har": chemin, "echanges": m.echanges, "points": m.points,
                    "caviardes": m.caviardes, "caviardage": m.caviardage, "hors_sites": m.hors_sites,
                    "ecartes_sante": m.ecartes_sante, "ecartes_tiers": m.ecartes_tiers, "sites": m.sites})),
            }
        }
        Err(m) => pas_fait(v, Code::Introuvable, format!("capture arrêtée mais pas écrite : {m}"), None).into(),
    }
}

/// Où est la capture visée : en cours (en mémoire, lue sous son verrou, jamais recopiée en entier) ou écrite.
enum Source {
    Active(Arc<Mutex<Capture>>),
    Disque(Meta, Vec<Echange>, PathBuf),
}

async fn trouver(e: &Etat, motif: Option<&str>) -> Result<Source, Rendu> {
    let motif = commun::motif_utile(motif);
    // La capture en cours d'abord (sans motif, ou si c'est elle qu'on nomme).
    if let Some(x) = active().lock().await.as_ref() {
        if commun::designe(&x.cap.lock().await.releve.meta, motif) {
            return Ok(Source::Active(x.cap.clone()));
        }
    }
    match commun::lire(&e.milieu.dossiers.api(), motif) {
        Ok((m, ech, chemin)) => Ok(Source::Disque(m, ech, chemin)),
        Err(raison) => Err(pas_fait(
            "api",
            Code::Introuvable,
            raison,
            Some("`ecran api liste` ; `ecran api capturer [NOM]` pour en faire une"),
        )
        .into()),
    }
}

/// Applique `f` à la capture visée : (méta, échanges, fichier, en cours ?).
async fn avec_capture<R>(
    e: &Etat,
    motif: Option<&str>,
    f: impl FnOnce(&Meta, &[Echange], Option<&Path>, bool) -> R,
) -> Result<R, Rendu> {
    match trouver(e, motif).await? {
        Source::Active(cap) => {
            let c = cap.lock().await;
            let mut m = c.releve.meta.clone();
            m.echanges = c.releve.echanges.len();
            Ok(f(&m, &c.releve.echanges, None, true))
        }
        Source::Disque(m, ech, chemin) => Ok(f(&m, &ech, Some(&chemin), false)),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Lister, voir.

async fn liste(e: &Etat) -> Rendu {
    let racine = e.milieu.dossiers.api();
    let mut lignes = vec![];
    let mut captures = vec![];
    if let Some(x) = active().lock().await.as_ref() {
        let c = x.cap.lock().await;
        lignes.push(commun::ligne_liste(&c.releve.meta, true, c.releve.echanges.len()));
        captures.push(commun::ligne_liste_json(&c.releve.meta, true, c.releve.echanges.len()));
    }
    let metas = commun::metas(&racine);
    for m in &metas {
        lignes.push(commun::ligne_liste(m, false, m.echanges));
        captures.push(commun::ligne_liste_json(m, false, m.echanges));
    }
    // Les appels gardés : nom, méthode, adresse modèle, capture source, NOMS des paramètres (jamais leurs valeurs).
    let gardes = commun::gardes(&racine);
    if !gardes.is_empty() {
        lignes.push(format!(
            "appels gardés ({}) — `ecran api relancer NOM [--param NOM=VALEUR]…` :",
            gardes.len()
        ));
    }
    let mut appels = vec![];
    // Lot L1 : la dernière relance de chaque appel (heure et verdict, sans valeur).
    let dernieres = historique::derniere_par_appel(&racine);
    for g in &gardes {
        let presente = commun::capture_presente(&metas, g);
        let derniere = dernieres.get(&g.nom.to_lowercase());
        lignes.push(format!("{}{}", commun::ligne_garde(g, presente), historique::mention(derniere)));
        let mut j = commun::ligne_garde_json(g, presente);
        if let Some(o) = j.as_object_mut() {
            o.insert("derniere_relance".into(), historique::mention_json(derniere));
        }
        appels.push(j);
    }
    let (n, k) = (captures.len(), appels.len());
    // Lot L9 (critique, point 9) : ce que pèsent les captures, et la règle de rétention.
    let (poids, ecrites) = commun::retention::taille(&racine);
    if ecrites > 0 {
        lignes.push(format!(
            "captures sur le disque : {} — compactées passé {} jours (`{}`) ; à la main : `ecran api compacter`, `ecran api effacer`",
            commun::retention::octets_lisibles(poids),
            commun::retention::RETENTION_JOURS,
            commun::retention::VARIABLE
        ));
    }
    let resume = match (n, k) {
        (0, 0) => "aucune capture, aucun appel gardé".to_string(),
        (n, 0) => format!("{n} capture(s)"),
        (n, k) => format!("{n} capture(s), {k} appel(s) gardé(s)"),
    };
    let mut env = lu("api", resume, "capture sur le disque", (!lignes.is_empty()).then(|| lignes.join("\n")));
    env.chemin.clear();
    if n == 0 && k == 0 {
        env.suite = Some("`ecran api capturer [NOM]` dans ton navigateur, sers-toi du site, puis `ecran api arreter`".into());
    }
    Rendu {
        env,
        donnees: Some(json!({"captures": captures, "appels": appels, "poids": poids})),
    }
}

async fn voir(e: &Etat, d: &Demande) -> Rendu {
    match avec_capture(e, d.capture.as_deref(), |m, ech, chemin, en_cours| voir_dans(m, ech, chemin, en_cours, d)).await {
        Ok(r) | Err(r) => r,
    }
}

fn voir_dans(m: &Meta, ech: &[Echange], chemin: Option<&Path>, en_cours: bool, d: &Demande) -> Rendu {
    // Relecture du lot L9 : `--valeurs` montre des valeurs ; d'un site personnel, pas à un agent en ligne (l'échange
    // demandé, ou un échange de la capture : la carte entière).
    if d.valeurs {
        let vues: Vec<&Echange> = ech.iter().filter(|x| d.numero.is_none_or(|n| x.numero == n)).collect();
        if let Some(site) = vues.iter().find_map(|x| site_sans_valeurs(d, &[&x.document, &x.url])) {
            let quoi = d.numero.map(|n| format!(" {n}")).unwrap_or_default();
            return pas_fait(
                "api",
                Code::Usage,
                format!(
                    "capture « {} » : un site de données personnelles ({site}) — ses valeurs ne vont qu'à Charli, l'agent \
                     local, jamais à un agent en ligne (décision du 03/12/2026) ; rien n'est montré",
                    commun::nom_ou_id(m)
                ),
                Some(&format!("`ecran api voir {}{quoi}` sans --valeurs : la forme (les noms de champs et l'adresse modèle, tels que le site les écrit)", m.id)),
            )
            .into();
        }
    }
    if let Some(n) = d.numero {
        let Some(x) = ech.iter().find(|x| x.numero == n) else {
            return pas_fait(
                "api",
                Code::Introuvable,
                format!("la capture {} n'a pas d'échange n° {n} ({} en tout)", m.id, ech.len()),
                Some(&format!("`ecran api voir {}` pour la liste", m.id)),
            )
            .into();
        };
        let mut env = lu(
            "api",
            format!("capture « {} », échange n° {n}", commun::nom_ou_id(m)),
            "capture sur le disque",
            Some(commun::detail_texte(m, x, d.valeurs)),
        );
        env.chemin.clear();
        if !d.valeurs {
            env.suite = Some("`--valeurs` pour des exemples de valeurs (les secrets restent masqués)".into());
        }
        return Rendu {
            env,
            donnees: Some(commun::detail_json(m, x)),
        };
    }
    let mut env = lu(
        "api",
        format!(
            "capture « {} » : {} échange(s), {} point(s) d'entrée{}",
            commun::nom_ou_id(m),
            ech.len(),
            commun::points(ech).len(),
            if en_cours { " (en cours)" } else { "" }
        ),
        "capture sur le disque",
        Some(commun::resume_texte(m, ech, chemin, en_cours, d.valeurs)),
    );
    env.chemin.clear();
    env.suite = Some(commun::suite_de(m, ech));
    Rendu {
        env,
        donnees: Some(json!({"capture": m, "en_cours": en_cours, "fichier": chemin, "points": commun::points_json(ech)})),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Appeler : rejouer un échange DANS une page du site.

/// `relancer` : échéance de l'ouverture d'un onglet sur le site (le reste du délai va à l'appel).
const OUVERTURE_MAX: Duration = Duration::from_secs(15);
/// Ce qu'il faut encore à l'appel après l'ouverture d'un onglet ; en deçà, rien ne part.
const RESTE_MIN: Duration = Duration::from_millis(1500);

async fn appeler(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "api";
    let Some(n) = d.numero else {
        return pas_fait(v, Code::Usage, "api appeler : le numéro de l'échange manque", Some("`ecran api voir` pour les numéros")).into();
    };
    let trouve = avec_capture(e, d.capture.as_deref(), |m, ech, _, _| {
        (m.clone(), ech.iter().find(|x| x.numero == n).cloned())
    })
    .await;
    let (m, x) = match trouve {
        Ok((m, Some(x))) => (m, x),
        Ok((m, None)) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("la capture {} n'a pas d'échange n° {n}", m.id),
                Some(&format!("`ecran api voir {}` pour la liste", m.id)),
            )
            .into()
        }
        Err(r) => return r,
    };
    // Lot L2 : une connexion, un secret retiré à la capture, un site de santé ne se rejouent jamais (même --ecrire).
    if let Some(r) = jamais_rejoue(e, &x) {
        return pas_fait(v, Code::Usage, format!("{r} — rien n'est parti"), Some(SUITE_JAMAIS_REJOUE)).into();
    }
    if let Some(site) = site_sans_valeurs(d, &[&x.document, &x.url]) {
        return refus_sans_valeurs(&format!("la n° {n}"), &site, &format!("ecran api appeler {} {n} --vers DOSSIER", m.id));
    }
    // Une lecture se rejoue ; le reste peut commander, envoyer, supprimer : seulement si c'est voulu.
    if let Some((resume, suite)) = commun::refus_methode(&m, &x, d.ecrire) {
        return pas_fait(v, Code::Usage, resume, Some(&suite)).into();
    }
    rejouer(e, d, &m, &x, &d.parametres, None, echeance).await
}

/// Une page de cette origine dans ce navigateur, sans boîte de dialogue ouverte : un onglet avant un cadre, le plus
/// récemment actif d'abord.
async fn page_du_site(e: &Etat, port: u16, origine: &str) -> Option<Arc<Page>> {
    let mut candidats = vec![];
    for p in pages_du_port(&e.devtools, port).await {
        if commun::origine(&p.lire_url().await) == origine && p.lire_dialogue().await.is_none() {
            let rang = (p.parent.is_some(), p.lire_ordre().await);
            candidats.push((rang, p));
        }
    }
    candidats.sort_by_key(|(r, _)| *r);
    candidats.into_iter().next().map(|(_, p)| p)
}

/// Pourquoi l'onglet ouvert pour un appel gardé ne sert pas : un refus ordinaire, ou l'onglet est arrivé sur une
/// autre origine (une page de connexion, FranceConnect : la session est perdue, lot L1).
enum Ouverture {
    Refus(Rendu),
    Ailleurs { onglet: u64, arrivee: String },
}

/// `relancer` quand aucun onglet du site n'est ouvert : un onglet est ouvert sur la RACINE de l'origine (jamais la
/// page d'où partait l'échange : son adresse peut porter des valeurs, et la recharger peut refaire une action ; le
/// `fetch` n'a besoin que d'une page de la même origine), son chargement attendu (15 s au plus : `readyState`
/// complet deux fois de suite sur la même adresse, le document vide du tout début écarté), puis relu : il doit être
/// resté sur le site. `Err` : le refus — l'appel n'est pas parti.
async fn ouvrir_sur_le_site(e: &Etat, nav: &Nav, adresse: &str, origine: &str, echeance: Instant) -> Result<Arc<Page>, Ouverture> {
    let v = "api";
    let limite = echeance.min(Instant::now() + OUVERTURE_MAX);
    let pas_pret = |raison: &str| -> Ouverture {
        Ouverture::Refus(
            pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "aucun onglet de {origine} n'était ouvert ; celui ouvert sur {adresse} n'est pas prêt ({}) — l'appel n'est pas parti",
                    commun::court(raison, 160)
                ),
                Some("`ecran onglets` puis `ecran page`, et relance ; `--delai S` plus long si le site est lent"),
            )
            .into(),
        )
    };
    // En arrière-plan : la fenêtre du navigateur d'agent ne prend pas le focus de l'utilisateur, sa vue ne change pas de bureau.
    let (env, page) = ouvrir_onglet_suivi(e, nav, Some(adresse.to_string()), v, limite, true).await;
    let page = match page {
        Some(p) if env.ok() => p,
        _ => return Err(pas_pret(&env.resume)),
    };
    // `ouvrir_onglet_suivi` peut conclure sur le document vide du tout début (« about:blank », déjà « complete »)
    // quand le site tarde à répondre (relevé au banc le 03/12) : la vraie page est attendue ici.
    let mut precedent: Option<String> = None;
    let mut lue: Option<String> = None;
    loop {
        let a = page
            .appeler(
                "Runtime.evaluate",
                json!({"expression": "JSON.stringify([location.origin, document.readyState, location.href])",
                       "returnByValue": true, "silent": true}),
                Duration::from_millis(800),
            )
            .await
            .ok()
            .and_then(|r| r["result"]["value"].as_str().and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()))
            .filter(|a| a.len() == 3);
        if let Some(a) = a.filter(|a| a[2] != "about:blank") {
            if a[1] == "complete" && precedent.as_deref() == Some(a[2].as_str()) {
                lue = Some(a[0].to_lowercase());
                break;
            }
            precedent = (a[1] == "complete").then(|| a[2].clone());
        }
        if Instant::now() + Duration::from_millis(150) >= limite {
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    if lue.is_none() {
        return Err(pas_pret("chargement non terminé à l'échéance"));
    }
    if lue.as_deref() != Some(origine) {
        // Arrivé ailleurs (une page de connexion, FranceConnect) : la session est perdue (lot L1).
        return Err(Ouverture::Ailleurs {
            onglet: page.numero,
            arrivee: lue.unwrap_or_else(|| "une origine illisible".into()),
        });
    }
    if echeance.saturating_duration_since(Instant::now()) < RESTE_MIN {
        return Err(Ouverture::Refus(
            pas_fait(
                v,
                Code::Introuvable,
                format!("onglet {} ouvert sur {adresse} et chargé, mais le délai est écoulé — l'appel n'est pas parti", page.numero),
                Some("relance : l'onglet est ouvert maintenant ; `--delai S` plus long si le site est lent"),
            )
            .into(),
        ));
    }
    Ok(page)
}

// ---------------------------------------------------------------------------------------------------------------
// La politesse et l'historique des relances (lot L1).

/// Un seul `fetch` rejoué à la fois sur le poste : tenu de la décision de la politesse jusqu'à ce que la réponse soit
/// notée ; relâché pendant une attente (l'écart d'1 s, un `Retry-After`).
fn verrou_rejeu() -> &'static Mutex<()> {
    static V: OnceLock<Mutex<()>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(()))
}

fn horloge() -> politesse::Horloge {
    politesse::Horloge {
        epoch: epoch(),
        local: local_maintenant(),
    }
}

/// L'aléa de l'écart (0 à 300 ms), tiré une fois par relance.
fn alea_ms() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish() % (politesse::ALEA_MAX_MS + 1)
}

/// Attend son tour : le verrou du rejeu pris, et la politesse d'accord pour `origine`. `Err` : le refus, rien n'est
/// parti (pause, plafond du jour, ou une attente qui dépasserait l'échéance).
async fn tour_de_politesse(e: &Etat, origine: &str, alea: u64, echeance: Instant) -> Result<tokio::sync::MutexGuard<'static, ()>, Rendu> {
    let v = "api";
    let racine = e.milieu.dossiers.api();
    loop {
        let Ok(tour) = tokio::time::timeout_at(echeance, verrou_rejeu().lock()).await else {
            return Err(pas_fait(
                v,
                Code::Introuvable,
                "un autre appel rejoué est en cours (un seul à la fois) — rien n'est parti",
                Some("relance dans un instant ; `--delai S` plus long"),
            )
            .into());
        };
        let h = horloge();
        let d = politesse::decider(&politesse::lire_recale(&racine, h.epoch), origine, h.epoch, &h.jour(), alea);
        let attente = match &d {
            politesse::Decision::Partir => return Ok(tour),
            politesse::Decision::Attendre(ms) => Duration::from_millis(*ms),
            politesse::Decision::Refuser { .. } => Duration::MAX,
        };
        drop(tour);
        if attente == Duration::MAX || Instant::now() + attente + RESTE_MIN > echeance {
            let env = pas_fait(v, Code::Introuvable, politesse::refus_texte(origine, &d, &h), Some(&politesse::refus_suite(origine, &d)));
            let jusqu = match &d {
                politesse::Decision::Refuser { jusqu, .. } => *jusqu,
                _ => Some(h.epoch + attente.as_secs_f64()),
            };
            return Err(Rendu {
                env,
                donnees: Some(json!({"politesse": origine, "jusqu": jusqu, "verdict": null})),
            });
        }
        tokio::time::sleep(attente).await;
    }
}

/// Note l'appel parti dans le registre de politesse ; une preuve si le registre ne s'écrit pas.
fn noter_politesse(e: &Etat, origine: &str, vd: &verdict::Verdict) -> Option<Preuve> {
    let h = horloge();
    politesse::avec(&e.milieu.dossiers.api(), |r| politesse::noter(r, origine, vd, h.epoch, &h.jour()))
        .err()
        .map(|m| Preuve::new("politesse", format!("registre non écrit : {}", commun::court(&m, 160))))
}

/// La ligne de l'historique de la capture (aucune valeur) ; une preuve si elle ne s'écrit pas.
#[allow(clippy::too_many_arguments)]
fn noter_historique(
    e: &Etat,
    d: &Demande,
    m: &Meta,
    x: &Echange,
    garde: Option<&Garde>,
    parametres: &[String],
    vd: &verdict::Verdict,
    r: Option<&commun::Resultat>,
    ouvert: bool,
) -> Option<Preuve> {
    let l = historique::Ligne {
        ts: local_maintenant(),
        par: d.lecteur.clone(),
        appel: garde.map(|g| g.nom.clone()),
        numero: x.numero,
        methode: x.methode.clone(),
        params: historique::noms(parametres),
        verdict: vd.etat.nom().to_string(),
        statut: r.map(|r| r.statut).unwrap_or(0),
        octets: r.map(|r| r.taille).unwrap_or(0),
        ms: r.map(|r| r.ms).unwrap_or(0),
        onglet_ouvert: ouvert,
    };
    historique::ajouter(&e.milieu.dossiers.api(), &m.id, &l)
        .err()
        .map(|m| Preuve::new("historique", format!("relance non notée : {}", commun::court(&m, 160))))
}

/// Les garde-fous relus À L'INSTANT du geste (STOP, réservation, souris de l'utilisateur) : `traiter` les a contrôlés à
/// l'entrée, mais choisir le navigateur (5 s au plus) et ouvrir un onglet sur le site (15 s au plus) ont pu durer —
/// l'utilisateur voit l'onglet apparaître et bouge la souris : l'appel ne part plus.
async fn relire_gardes(e: &Etat, d: &Demande) -> Result<(), Refus> {
    controler(e, d)?;
    crate::pont::souris_immobile(e).await
}

/// L'appel qui part est-il une lecture sûre ([`commun::plage::lecture_sure`]) ? Jugé sur l'échange capturé ET sur
/// l'adresse qui partira, paramètres appliqués — la règle de [`commun::refus_action`].
fn lecture_sure_qui_part(x: &Echange, url: &str) -> bool {
    commun::plage::lecture_sure(x).is_ok() && commun::plage::lecture_sure(&Echange { url: url.to_string(), ..x.clone() }).is_ok()
}

/// L'échec de `Runtime.evaluate` qui PORTE le `fetch` (relecture finale du 04/12, C10). Avec `awaitPromise`, Chrome
/// répond aussi par une erreur quand la page navigue ou se ferme APRÈS le départ du `fetch` (« Inspected target
/// navigated or closed ») : hors lecture sûre, l'appel a pu partir — « peut-être envoyé », jamais « rien n'est fait »
/// (un bon rangé « non parti » se proposait à nouveau, et la même écriture repartait). Seul `NonEnvoye` prouve que
/// rien n'est parti. Une lecture sûre : comme avant ([`echec_cdp`]), elle se relance sans risque.
fn echec_du_fetch(v: &str, sure: bool, err: &crate::devtools::EchecCdp) -> ecran_commun::Enveloppe {
    match err {
        crate::devtools::EchecCdp::Refuse(m) if !sure => {
            let mut env = super::verbes::peut_etre(
                v,
                format!(
                    "{v} : le navigateur a rendu une erreur pendant l'appel (Runtime.evaluate : {}) — la page a pu \
                     naviguer ou se fermer après le départ : l'écriture est PEUT-ÊTRE partie, elle n'est pas rejouée",
                    commun::court(m, 160)
                ),
                "Runtime.evaluate (fetch)",
            );
            env.suite = Some("vérifie sur le site ce qui a été fait (`ecran page`, `ecran regard`) ; ne relance pas".into());
            env
        }
        _ => echec_cdp(v, "Runtime.evaluate", err),
    }
}

/// Rejoue l'échange `x` de la capture `m` DANS une page du même site, paramètres appliqués : `appeler`, et `relancer`
/// (`garde` : l'appel gardé ; s'il n'y a aucune page du site dans le navigateur, un onglet y est ouvert). Le refus de
/// la méthode (`--ecrire`) est jugé avant, par l'appelant ; celui d'un GET qui agit, ici, sur l'adresse qui partira ;
/// STOP et réservation, à l'entrée par `traiter`, puis relus avant d'ouvrir un onglet et avant l'envoi.
async fn rejouer(
    e: &Etat,
    d: &Demande,
    m: &Meta,
    x: &Echange,
    parametres: &[String],
    garde: Option<&Garde>,
    echeance: Instant,
) -> Rendu {
    let v = "api";
    let n = x.numero;
    // lot L4 : les dates vivantes (`--param du=@aujourdhui-30j`), au jour du service, dans le format capturé.
    let parametres = &match commun::plage::resoudre(parametres, x, &horloge_des_dates(e)) {
        Ok(p) => p,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est parti"), None).into(),
    };
    let appel = match commun::preparer_appel(x, parametres) {
        Ok(a) => a,
        Err(raison) => return pas_fait(v, Code::Usage, raison, None).into(),
    };
    // Relecture finale du 04/12 : un GET qui AGIT (`/panier/addToCart`, `/deconnexion`, `?mode=supprimer`) est une
    // écriture — il ne part pas sans `--ecrire`, que la commande refuse à un agent. Jugé sur l'adresse qui partira.
    let cible = match garde {
        Some(g) => format!("l'appel gardé « {} »", g.nom),
        None => format!("la n° {n}"),
    };
    if let Some((resume, suite)) = commun::refus_action(x, &appel.url, d.ecrire, &cible, garde.map(|g| g.nom.as_str())) {
        journaliser(e, d, vec![d.quoi.clone().unwrap_or_default(), cible.clone(), "GET qui agit : refusé sans --ecrire".into()], 1, "");
        return pas_fait(v, Code::Usage, resume, Some(&suite)).into();
    }
    // Relancer « quand tu veux » : sans navigateur d'agent, rien à rouvrir — le dire, avec la suite.
    if let Some(g) = garde {
        if d.navigateur.is_none() && !navigateurs(e).await.iter().any(|x| x.provenance.est_agent()) {
            return pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "aucun navigateur d'agent n'est ouvert : l'appel gardé « {} » part d'un onglet de {} dans TON navigateur — rien n'est parti",
                    g.nom, appel.origine
                ),
                Some(&format!(
                    "`ecran navigateur ouvrir {}/` (le profil « pilote » garde la session du site d'un jour à l'autre), puis relance",
                    appel.origine
                )),
            )
            .into();
        }
    }
    // Ce qui est rejoué : la n° N d'une capture, ou l'appel gardé (et l'onglet ouvert pour lui).
    let qui = match garde {
        Some(g) => format!("appel gardé « {} »", g.nom),
        None => format!("n° {n}"),
    };
    // Le navigateur : un navigateur d'agent DU PROFIL de la capture (finition du 04/12, critique point 2 : la session
    // du site vit dans le profil ; deux navigateurs connectés au même site, et la relance partait du mauvais compte
    // avec un verdict conforme) — celui de la capture s'il est encore là, sinon celui de ce profil, sinon refusé.
    let attendu = commun::profil_attendu(garde, m);
    let du_profil = |x: &Nav| attendu.is_none_or(|p| x.entree.as_ref().is_some_and(|en| en.profil == p));
    let mut dn = d.clone();
    if dn.navigateur.is_none() {
        let tous = navigateurs(e).await;
        let capture = tous.iter().find(|x| x.port == m.port && du_profil(x));
        match capture.or_else(|| attendu.and_then(|_| tous.iter().find(|x| x.provenance.est_agent() && du_profil(x)))) {
            Some(x) => dn.navigateur = Some(x.port.to_string()),
            None if attendu.is_some() && tous.iter().any(|x| x.provenance.est_agent()) => {
                let (resume, suite) = commun::refus_profil(&qui, attendu.unwrap_or_default(), &appel.origine, None);
                return pas_fait(v, Code::Introuvable, resume, Some(&suite)).into();
            }
            None => {}
        }
    }
    let nav = match choisir_navigateur(e, &dn, true).await {
        Ok(n) => n,
        Err(env) => return env.into(),
    };
    if let Some(p) = attendu.filter(|_| !du_profil(&nav)) {
        let (resume, suite) = commun::refus_profil(&qui, p, &appel.origine, Some(&nav.nom()));
        return pas_fait(v, Code::Introuvable, resume, Some(&suite)).into();
    }
    // Lot L1 : un jeton d'accès capturé déjà périmé ne part pas (le site n'est pas touché, la politesse ne compte rien).
    let h = horloge();
    if let Some(exp) = verdict::jeton_expire(x, &h) {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("{qui} : le jeton d'accès capturé a expiré à {} — rien n'est parti", h.quand(exp)),
            Some("refais une capture courte juste avant de relancer (`ecran api capturer`), puis `ecran api garder NOM N --remplacer`"),
        )
        .into();
    }
    // La politesse : son tour (un seul rejeu à la fois sur le poste), l'écart d'1 s, les pauses ; AVANT tout geste
    // vers le site (ouvrir un onglet en est un).
    let cle = commun::origine(&appel.url);
    let alea = alea_ms();
    let mut tour = match tour_de_politesse(e, &cle, alea, echeance).await {
        Ok(t) => Some(t),
        Err(r) => return r,
    };
    // L'onglet : une page de la même origine que celle d'où partait l'échange (ses cookies, sa politique).
    let mut ouvert: Option<String> = None;
    let page = match (page_du_site(e, nav.port, &appel.origine).await, garde) {
        (Some(p), _) => p,
        (None, Some(g)) => {
            // `echange_garde` a vérifié que l'origine gardée est celle de l'échange (donc de l'appel).
            let adresse = g.adresse_d_ouverture();
            // Ouvrir un onglet est déjà un geste : STOP relu (le choix du navigateur a pu attendre).
            if let Err(r) = relire_gardes(e, d).await {
                return refus(v, r).into();
            }
            match ouvrir_sur_le_site(e, &nav, &adresse, &appel.origine, echeance).await {
                Ok(p) => {
                    ouvert = Some(adresse);
                    p
                }
                Err(Ouverture::Refus(r)) => return r,
                Err(Ouverture::Ailleurs { onglet, arrivee }) => {
                    // Le site a été touché (la page de l'onglet) : la politesse le compte ; l'appel n'est pas parti.
                    let vd = verdict::onglet_ailleurs(x, &arrivee);
                    let mut env = pas_fait(v, Code::Introuvable, format!("{qui} : {} (onglet {onglet})", vd.resume()), Some(&vd.suite));
                    env.preuves.extend(noter_politesse(e, &cle, &vd));
                    drop(tour);
                    let mut donnees = json!({"capture": m.id, "numero": n, "methode": x.methode, "onglet": onglet,
                        "appel": g.nom, "onglet_ouvert": true});
                    donnees["navigateur"] = json!(nav.port); // lot L5 : une relance automatique referme son onglet
                    if let (Some(o), Value::Object(w)) = (donnees.as_object_mut(), vd.donnees()) {
                        o.extend(w);
                    }
                    return Rendu {
                        env,
                        donnees: Some(donnees),
                    };
                }
            }
        }
        (None, None) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "aucune page de {} n'est ouverte (sans boîte de dialogue) dans le {} : l'appel doit partir d'une page du site — rien n'est parti",
                    appel.origine,
                    nav.nom()
                ),
                Some(&format!("`ecran onglet nouveau {}/` (ou `ecran aller …`), puis relance", appel.origine)),
            )
            .into()
        }
    };
    // STOP relu à l'instant de l'envoi : l'ouverture de l'onglet a pu durer jusqu'à 15 s.
    if let Err(mut r) = relire_gardes(e, d).await {
        let quoi = match &ouvert {
            Some(a) => format!("l'onglet {} est ouvert sur {a}, l'appel n'est pas parti", page.numero),
            None => "l'appel n'est pas parti".to_string(),
        };
        r.message = if r.message.contains("rien n'est exécuté") {
            r.message.replace("rien n'est exécuté", &quoi)
        } else {
            format!("{} — {quoi}", r.message)
        };
        return refus(v, r).into();
    }
    // Le `fetch`, jugé (lot L1) ; une lecture limitée par un `Retry-After` court est réessayée UNE fois, verrou du
    // rejeu relâché pendant l'attente.
    let mut notes: Vec<Preuve> = vec![];
    let mut premier: Option<(u64, u64)> = None;
    let (r, vd) = loop {
        let res = page
            .appeler_suivi(
                "Runtime.evaluate",
                json!({"expression": commun::expression_appel(&appel), "awaitPromise": true, "returnByValue": true}),
                echeance,
            )
            .await;
        let sure = lecture_sure_qui_part(x, &appel.url);
        let res = match res {
            Ok(res) => res,
            Err(err) => return echec_du_fetch(v, sure, &err).into(),
        };
        if let Some(ex) = res.get("exceptionDetails") {
            let m = ex["exception"]["description"].as_str().or(ex["text"].as_str()).unwrap_or("exception");
            let resume = format!("la page a refusé le script de l'appel : {}", commun::court(m, 160));
            // lot L8 : hors lecture sûre, l'appel a pu partir avant l'exception (corps de la réponse coupé) : peut-être parti, jamais rejoué
            return if sure { pas_fait(v, Code::Introuvable, resume, None) } else { super::verbes::peut_etre(v, resume, "Runtime.evaluate (fetch)") }.into();
        }
        let r = match commun::lire_resultat(&res["result"]["value"]) {
            Ok(r) => r,
            Err(raison) => break (None, verdict::juger_echec(x, &raison)),
        };
        let vd = verdict::juger(x, &r, &horloge());
        let Some(s) = politesse::reessai(&vd, &x.methode, premier.is_some()) else {
            break (Some(r), vd);
        };
        // Assez de temps pour attendre puis rejouer ? Sinon, la limite est rendue telle quelle.
        let attente = Duration::from_secs(s) + Duration::from_millis(politesse::ALEA_MAX_MS);
        if Instant::now() + attente + RESTE_MIN > echeance {
            break (Some(r), vd);
        }
        notes.extend(noter_politesse(e, &cle, &vd));
        drop(tour.take());
        match tour_de_politesse(e, &cle, alea, echeance).await {
            Ok(t) => tour = Some(t),
            // L'échéance a manqué entre-temps : la limite du premier essai, telle quelle (déjà notée).
            Err(_) => break (Some(r), vd),
        }
        if let Err(mut refuse) = relire_gardes(e, d).await {
            notes.extend(noter_historique(e, d, m, x, garde, parametres, &vd, Some(&r), ouvert.is_some()));
            refuse.message = format!("{} — le premier essai a reçu {} ; le second n'est pas parti", refuse.message, r.statut);
            let mut env = refus(v, refuse);
            env.preuves.extend(notes);
            return env.into();
        }
        premier = Some((r.statut, s));
    };
    // La politesse note chaque appel parti (sauf la limite d'un premier essai, déjà notée si le second n'a pas pu
    // partir) ; l'historique, une ligne par relance.
    if tour.is_some() {
        notes.extend(noter_politesse(e, &cle, &vd));
    }
    notes.extend(noter_historique(e, d, m, x, garde, parametres, &vd, r.as_ref(), ouvert.is_some()));
    drop(tour);
    let par = "Runtime.evaluate (fetch du navigateur)";
    let dans = match &ouvert {
        Some(a) => format!("dans l'onglet {}, ouvert sur {a} (aucun onglet du site n'était ouvert)", page.numero),
        None => format!("dans l'onglet {}", page.numero),
    };
    let verbe_fait = if garde.is_some() { "relancé" } else { "rejouée" };
    let Some(r) = r else {
        // Le `fetch` a échoué dans la page : une lecture n'a rien pu modifier ; une écriture est peut-être partie.
        let mut env = non_conforme(
            v,
            format!("{qui} : {}", vd.resume()),
            "Runtime.evaluate (fetch)",
            if vd.lecture { Effet::SansEffetProbable } else { Effet::EnvoyeNonVerifie },
            &vd.suite,
        );
        if !vd.lecture {
            env.livraison = ecran_commun::Livraison::PeutEtreEnvoye;
        }
        env.preuves.extend(notes);
        let mut donnees = json!({"capture": m.id, "numero": n, "methode": x.methode, "onglet": page.numero});
        if let (Some(o), Value::Object(w)) = (donnees.as_object_mut(), vd.donnees()) {
            o.extend(w);
        }
        return Rendu {
            env,
            donnees: Some(donnees),
        };
    };
    let mut env = if vd.conforme() {
        let mut env = fait(v, format!("{qui} {verbe_fait} {dans} : {}", commun::quoi(x)), par, vec![Preuve::new("relu", r.detail())]);
        if !vd.raison.is_empty() {
            env.preuves.push(Preuve::new("note", vd.raison.clone()));
        }
        // La réponse s'affiche quand elle est conforme (sinon : `--json`, qui la garde).
        env.lu = Some(r.lu());
        env
    } else {
        let mut env = non_conforme(v, format!("{qui} {verbe_fait} {dans} : {}", vd.resume()), par, Effet::SansEffetProbable, &vd.suite);
        env.preuves = vec![Preuve::new("relu", r.detail())];
        env
    };
    if let Some((statut, s)) = premier {
        env.preuves.push(Preuve::new(
            "politesse",
            format!("premier essai : {statut}, Retry-After {s} s attendu, puis un seul nouvel essai"),
        ));
    }
    if let Some(a) = &ouvert {
        env.preuves.push(Preuve::new("onglet", format!("onglet n° {} ouvert sur {a}, chargé, resté sur le site", page.numero)));
    }
    env.preuves.extend(notes);
    let mut donnees = r.donnees(m, x, json!(page.numero), &vd);
    if let (Some(g), Some(o)) = (garde, donnees.as_object_mut()) {
        o.insert("appel".into(), json!(g.nom));
        o.insert("onglet_ouvert".into(), json!(ouvert.is_some()));
        o.insert("champs".into(), json!(g.champs)); // lot L3 : extraits par la commande si `relancer` n'a pas de --champ
        o.insert("navigateur".into(), json!(nav.port)); // lot L5 : une relance automatique referme son onglet
    }
    Rendu {
        env,
        donnees: Some(donnees),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Garder un appel, le relancer quand on veut, l'oublier.

/// Ce que le journal garde d'un appel gardé : son nom, sa capture, son numéro, les NOMS de ses paramètres.
fn journal_garde(quoi: &str, g: &Garde, remplacer: bool) -> Vec<String> {
    let mut a = vec![
        quoi.to_string(),
        format!("nom={}", g.nom),
        format!("capture={}", g.capture),
        format!("n°{}", g.numero),
    ];
    a.extend(g.noms().into_iter().map(|k| format!("param {}", commun::court(&k, 40))));
    if remplacer {
        a.push("--remplacer".into());
    }
    a
}

/// `ecran api garder NOM [ID] N [--param NOM=VALEUR]… [--remplacer]` : rien n'est envoyé au site ; le fichier de
/// l'appel est écrit (privé), relu, et journalisé (noms seulement).
async fn garder(e: &Etat, d: &Demande) -> Rendu {
    let v = "api";
    let (Some(nom), Some(n)) = (d.nom.as_deref(), d.numero) else {
        return pas_fait(
            v,
            Code::Usage,
            "api garder NOM [ID] N : le nom de l'appel et le numéro de l'échange",
            Some("`ecran api voir` pour les numéros"),
        )
        .into();
    };
    let racine = e.milieu.dossiers.api();
    let motif = commun::motif_utile(d.capture.as_deref());
    // Une capture en cours n'est pas encore écrite : un appel gardé se relit dans une capture ÉCRITE.
    if let Some(x) = active().lock().await.as_ref() {
        let m = x.cap.lock().await.releve.meta.clone();
        if commun::designe(&m, motif) {
            return pas_fait(
                v,
                Code::Usage,
                format!(
                    "la capture « {} » ({}) est en cours : un appel se garde depuis une capture ÉCRITE — rien n'est gardé",
                    commun::nom_ou_id(&m),
                    m.id
                ),
                Some(&format!("`ecran api arreter`, puis `ecran api garder {nom} {} {n}`", m.id)),
            )
            .into();
        }
    }
    let (m, ech, _) = match commun::lire(&racine, motif) {
        Ok(x) => x,
        Err(raison) => {
            return pas_fait(v, Code::Introuvable, raison, Some("`ecran api liste` pour les captures écrites")).into()
        }
    };
    let Some(x) = ech.iter().find(|x| x.numero == n) else {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("la capture {} n'a pas d'échange n° {n} ({} en tout) — rien n'est gardé", m.id, ech.len()),
            Some(&format!("`ecran api voir {}` pour la liste", m.id)),
        )
        .into();
    };
    // Lot L2 : ce qui ne se rejoue jamais ne se garde pas ; un secret ne se garde pas en paramètre.
    let secret = commun::lire_parametres(&d.parametres).and_then(|p| commun::caviardage::refus_parametres(x, &p)).err();
    if let Some(r) = jamais_rejoue(e, x).or(secret) {
        return pas_fait(v, Code::Usage, format!("{r} — rien n'est gardé"), None).into();
    }
    let mut g = match commun::nouvelle_garde(nom, &m, x, &d.parametres, &d.lecteur, &local_maintenant()) {
        Ok(g) => g,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into(),
    };
    // lot L3 : les champs à extraire à chaque relance (`--champ`), relus.
    if let Err(raison) = commun::chemin::garder_champs(&mut g, &d.champs) {
        return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into();
    }
    // lot L4 : dates vivantes gardées vérifiées ; avis (une date qui vaut le jour de la capture, un GET à l'allure
    // d'une action).
    let avis = match commun::plage::juger_garde(x, &g.parametres, &m.debut_local, &horloge_des_dates(e)) {
        Ok(a) => a,
        Err(raison) => return pas_fait(v, Code::Usage, format!("{raison} — rien n'est gardé"), None).into(),
    };
    let (chemin, remplace) = match commun::ecrire_garde(&racine, &g, d.remplacer) {
        Ok(x) => x,
        Err(r) => return pas_fait(v, if r.usage { Code::Usage } else { Code::Introuvable }, r.raison, None).into(),
    };
    // Relu sur le disque : la preuve.
    if commun::lire_garde(&racine, &g.nom).as_ref() != Ok(&g) {
        return pas_fait(
            v,
            Code::Introuvable,
            format!("appel « {} » écrit mais pas relu tel quel ({})", g.nom, chemin.display()),
            None,
        )
        .into();
    }
    journaliser(e, d, journal_garde("garder", &g, d.remplacer), 0, "");
    let noms = g.noms();
    let mut env = lu(
        v,
        format!(
            "appel « {} » gardé{} : {} {} (n° {} de la capture {}) · paramètres gardés : {}",
            g.nom,
            if remplace { " (l'ancien est remplacé)" } else { "" },
            g.methode,
            g.modele,
            g.numero,
            g.capture,
            if noms.is_empty() { "aucun".to_string() } else { noms.join(", ") }
        ),
        "disque",
        None,
    );
    env.chemin.clear();
    env.preuves = vec![Preuve::new("relu", format!("écrit et relu : {}", chemin.display()))];
    if !g.champs.is_empty() {
        env.preuves.push(Preuve::new("champs", format!("extraits à chaque relance : {}", g.champs.join(", ")))); // lot L3
    }
    env.suite = Some(format!(
        "`ecran api relancer {} [--param NOM=VALEUR]…` quand tu veux{}{}",
        g.nom,
        if commun::est_lecture(&g.methode) {
            String::new()
        } else {
            format!(" — c'est un {} : --ecrire à CHAQUE relance", g.methode)
        },
        avis.map(|a| format!(" — ⚠ {a}")).unwrap_or_default() // lot L4
    ));
    Rendu {
        env,
        donnees: Some(json!({"appel": commun::ligne_garde_json(&g, true), "fichier": chemin, "remplace": remplace})),
    }
}

/// `ecran api relancer NOM [--param NOM=VALEUR]… [--ecrire]` : l'appel gardé, relu dans sa capture, rejoué comme
/// `appeler` (paramètres gardés, puis donnés, qui priment). Une ACTION : réservation, garde-fous, journal.
async fn relancer(e: &Etat, d: &Demande, echeance: Instant) -> Rendu {
    let v = "api";
    let Some(nom) = d.nom.as_deref() else {
        return pas_fait(v, Code::Usage, "api relancer NOM : le nom de l'appel gardé manque", Some("`ecran api liste`")).into();
    };
    let racine = e.milieu.dossiers.api();
    let g = match commun::lire_garde(&racine, nom) {
        Ok(g) => g,
        Err(raison) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("{raison} — rien n'est parti"),
                Some("`ecran api liste` pour les appels gardés ; `ecran api garder NOM [ID] N` pour en garder un"),
            )
            .into()
        }
    };
    // Hors lecture : --ecrire, à chaque relance (jamais gardé).
    if let Some((resume, suite)) = commun::refus_relance(&g, d.ecrire) {
        return pas_fait(v, Code::Usage, resume, Some(&suite)).into();
    }
    let (m, x) = match commun::echange_garde(&racine, &g) {
        Ok(x) => x,
        Err(Perdu::Efface) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!(
                    "l'appel gardé « {} » se relit dans la capture {}, qui a été effacée — rien n'est parti",
                    g.nom, g.capture
                ),
                Some(&format!(
                    "refais une capture (`ecran api capturer`), puis `ecran api garder {} N --remplacer` ; ou `ecran api oublier {}`",
                    g.nom, g.nom
                )),
            )
            .into()
        }
        Err(Perdu::Change(raison)) => {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("l'appel gardé « {} » ne se retrouve plus dans sa capture : {raison} — rien n'est parti", g.nom),
                Some(&format!("`ecran api voir {}`, puis `ecran api garder {} N --remplacer`", g.capture, g.nom)),
            )
            .into()
        }
    };
    // Lot L2 : un appel gardé avant ce lot peut viser une connexion ou un site de santé : il ne part pas.
    if let Some(r) = jamais_rejoue(e, &x) {
        return pas_fait(v, Code::Usage, format!("appel gardé « {} » : {r} — rien n'est parti", g.nom), None).into();
    }
    if let Some(site) = site_sans_valeurs(d, &[&format!("{}/", g.origine), &x.document, &x.url]) {
        return refus_sans_valeurs(
            &format!("l'appel gardé « {} »", g.nom),
            &site,
            &format!("ecran api relancer {} --vers DOSSIER", g.nom),
        );
    }
    let parametres = match commun::fusionner(&g.parametres, &d.parametres) {
        Ok(p) => p,
        Err(raison) => return pas_fait(v, Code::Usage, raison, None).into(),
    };
    rejouer(e, d, &m, &x, &parametres, Some(&g), echeance).await
}

/// `ecran api oublier NOM` : rien n'est envoyé au site ; le fichier de l'appel est effacé, relu absent, journalisé.
async fn oublier(e: &Etat, d: &Demande) -> Rendu {
    let v = "api";
    let Some(nom) = d.nom.as_deref() else {
        return pas_fait(v, Code::Usage, "api oublier NOM : le nom de l'appel gardé manque", Some("`ecran api liste`")).into();
    };
    let racine = e.milieu.dossiers.api();
    let g = match commun::oublier(&racine, nom) {
        Ok(g) => g,
        Err(raison) => {
            return pas_fait(v, Code::Introuvable, raison, Some("`ecran api liste` pour les appels gardés")).into()
        }
    };
    if commun::lire_garde(&racine, nom).is_ok() {
        return pas_fait(v, Code::Introuvable, format!("appel « {} » : effacé, mais encore relu sur le disque", g.nom), None)
            .into();
    }
    journaliser(e, d, vec!["oublier".into(), format!("nom={}", g.nom)], 0, "");
    let mut env = lu(v, format!("appel « {} » oublié ({} {})", g.nom, g.methode, g.modele), "disque", None);
    env.chemin.clear();
    env.preuves = vec![Preuve::new("relu", "son fichier est effacé (relu absent)")];
    env.suite = Some(format!("la capture {} reste (`ecran api liste`)", g.capture));
    Rendu {
        env,
        donnees: Some(json!({"oublie": g.nom, "capture": g.capture})),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// `ecran api politesse [SITE] [--reprendre]` (lot L1).

/// L'état de politesse des sites appelés (lecture : rien n'est envoyé) ; `--reprendre` lève la pause des origines
/// du SITE (exigé), journalisé avec l'agent. La commande refuse `--reprendre` à un agent (`cli/src/api/politesse.rs`) :
/// seul l'utilisateur, à son terminal, lève une pause anti-robot.
fn politesse_des_sites(e: &Etat, d: &Demande) -> Rendu {
    let v = "api";
    let racine = e.milieu.dossiers.api();
    let h = horloge();
    let motif = d.motif.as_deref().map(str::trim).filter(|m| !m.is_empty());
    if d.reprendre {
        let Some(m) = motif else {
            return pas_fait(
                v,
                Code::Usage,
                "api politesse SITE --reprendre : le site à reprendre manque",
                Some("`ecran api politesse` pour l'état des sites"),
            )
            .into();
        };
        if politesse::choisies(&politesse::lire(&racine), Some(m)).is_empty() {
            return pas_fait(
                v,
                Code::Introuvable,
                format!("aucun site appelé ne correspond à « {m} » : rien à reprendre"),
                Some("`ecran api politesse` pour l'état des sites"),
            )
            .into();
        }
        let levees = match politesse::avec(&racine, |r| politesse::reprendre(r, m, h.epoch)) {
            Ok(l) => l,
            Err(x) => return pas_fait(v, Code::Introuvable, format!("registre de politesse non écrit : {x}"), None).into(),
        };
        let mut args = vec!["politesse".to_string(), "--reprendre".to_string(), format!("site={}", commun::court(m, 80))];
        args.extend(levees.iter().map(|o| format!("levée {o}")));
        journaliser(e, d, args, 0, "");
        // Relu sur le disque : la preuve.
        let relu = politesse::lire(&racine);
        let encore: Vec<&String> = politesse::choisies(&relu, Some(m))
            .into_iter()
            .filter(|(_, o)| o.pause_jusqu.is_some_and(|p| p > h.epoch))
            .map(|(k, _)| k)
            .collect();
        if !encore.is_empty() {
            return pas_fait(v, Code::Introuvable, format!("pause levée mais encore relue sur : {encore:?}"), None).into();
        }
        let resume = if levees.is_empty() {
            format!("aucune pause en cours sur {m} : rien à lever (compteur d'échecs remis à zéro)")
        } else {
            format!("pause levée : {}", levees.join(", "))
        };
        let mut env = lu(v, resume, "registre de politesse", None);
        env.chemin.clear();
        env.preuves = vec![Preuve::new("relu", format!("{} relu : aucune pause sur {m}", politesse::FICHIER))];
        env.suite = Some(
            "les règles restent : 1 s entre deux appels, 300 par jour ; un nouveau refus anti-robot remet 24 h de pause".into(),
        );
        return Rendu {
            env,
            donnees: Some(json!({"levees": levees})),
        };
    }
    let r = politesse::lire(&racine);
    let choisies = politesse::choisies(&r, motif);
    let lignes: Vec<String> = choisies.iter().map(|(o, x)| politesse::ligne(o, x, &h)).collect();
    let pauses = choisies.iter().filter(|(_, x)| x.pause_jusqu.is_some_and(|p| p > h.epoch)).count();
    let resume = match (choisies.len(), motif) {
        (0, Some(m)) => format!("aucun site appelé ne correspond à « {m} »"),
        (0, None) => "aucun site appelé par un rejeu".to_string(),
        (n, _) => format!("{n} site(s), {pauses} en pause"),
    };
    let mut env = lu(v, resume, "registre de politesse", (!lignes.is_empty()).then(|| lignes.join("\n")));
    env.chemin.clear();
    if pauses > 0 {
        env.suite = Some("une pause anti-robot ne se lève qu'au terminal de l'utilisateur : `ecran api politesse SITE --reprendre`".into());
    }
    Rendu {
        env,
        donnees: Some(json!({"origines": choisies.iter().map(|(o, x)| politesse::ligne_json(o, x, &h)).collect::<Vec<_>>()})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relecture finale du 04/12 (C10) : Chrome répond par une ERREUR à `Runtime.evaluate` quand la page navigue après
    /// le départ du `fetch` (« Inspected target navigated or closed ») — une écriture a pu partir : « peut-être
    /// envoyé », jamais « rien n'est fait » ; une lecture sûre reste « non envoyé » ; seul `NonEnvoye` prouve que
    /// rien n'est parti.
    #[test]
    fn la_page_navigue_pendant_le_fetch() {
        use crate::devtools::EchecCdp;
        use ecran_commun::Livraison;
        let parti = EchecCdp::Refuse("Inspected target navigated or closed".into());
        let e = echec_du_fetch("api", false, &parti);
        assert_eq!((e.livraison, e.effet, e.code_sortie), (Livraison::PeutEtreEnvoye, Effet::EnvoyeNonVerifie, Code::Introuvable));
        assert!(!e.resume.contains("rien n'est fait") && !e.resume.contains("rien n'est parti"), "{}", e.resume);
        assert!(e.suite.as_deref().is_some_and(|s| s.contains("ne relance pas")), "{:?}", e.suite);
        let e = echec_du_fetch("api", true, &parti);
        assert_eq!(e.livraison, Livraison::NonEnvoye, "une lecture sûre : elle se relance");
        for sure in [true, false] {
            let e = echec_du_fetch("api", sure, &EchecCdp::NonEnvoye("session fermée avant l'envoi".into()));
            assert_eq!(e.livraison, Livraison::NonEnvoye, "jamais quitté le service");
            let e = echec_du_fetch("api", sure, &EchecCdp::Inconnu("délai".into()));
            assert_eq!(e.livraison, Livraison::PeutEtreEnvoye, "sans réponse : inconnu, comme avant");
        }
        // Le juge : la méthode, l'échange capturé, et l'adresse qui partira.
        let x = Echange { methode: "GET".into(), url: "https://www.exemple.fr/api/stock?q=a".into(), ..Default::default() };
        assert!(lecture_sure_qui_part(&x, &x.url));
        assert!(!lecture_sure_qui_part(&x, "https://www.exemple.fr/api/stock?mode=supprimer"));
        let x = Echange { methode: "POST".into(), ..x };
        assert!(!lecture_sure_qui_part(&x, &x.url));
    }

    #[test]
    fn journal_d_un_appel_garde_sans_valeur() {
        let g = Garde {
            nom: "stock".into(),
            capture: "20261203-220000-boutique".into(),
            numero: 4,
            parametres: vec![("q".into(), "valeur-de-test".into())],
            ..Default::default()
        };
        let a = journal_garde("garder", &g, true).join(" ");
        assert!(a.contains("nom=stock") && a.contains("param q") && a.contains("n°4") && a.contains("--remplacer"), "{a}");
        assert!(!a.contains("valeur-de-test"), "{a}");
    }

    /// Relecture du lot L9 : les sites dont les valeurs ne vont pas au lecteur (posés par la commande) — la page, l'appel
    /// ou l'origine gardée qui en relève donne son origine ; une liste vide ne restreint rien.
    #[test]
    fn sites_sans_valeurs_pour_ce_lecteur() {
        let d = Demande { sans_valeurs: vec!["allocations.example".into(), "127.0.0.1:8940".into()], ..Default::default() };
        assert_eq!(site_sans_valeurs(&d, &["", "https://www.allocations.example/wps/api/x?id=1"]).as_deref(), Some("https://www.allocations.example"));
        assert_eq!(site_sans_valeurs(&d, &["http://127.0.0.1:8940/", "https://api.ailleurs.fr/"]).as_deref(), Some("http://127.0.0.1:8940"));
        assert_eq!(site_sans_valeurs(&d, &["http://127.0.0.1:8941/", "https://exemple.fr/"]), None, "un autre port, un autre site");
        assert_eq!(site_sans_valeurs(&Demande::default(), &["https://www.allocations.example/"]), None, "aucune restriction");
        let r = refus_sans_valeurs("l'appel gardé « x »", "https://www.allocations.example", "ecran api relancer x --vers DOSSIER");
        assert_eq!(r.env.code_sortie, Code::Usage);
        assert!(r.env.resume.contains("rien n'est parti") && r.env.resume.contains("Charli"), "{}", r.env.resume);
        assert!(r.env.suite.as_deref().is_some_and(|s| s.starts_with("`ecran api relancer x --vers DOSSIER`")));
    }

    /// Les comptes d'un tiers du foyer (les allocations) : jugés comme un site de santé, par le motif et par l'échange.
    #[test]
    fn comptes_de_tiers_jamais() {
        let j = juge_tiers();
        for m in ["allocations.example", "www.allocations.example", "https://www.allocations.example", "Allocations.example"] {
            assert!(commun::caviardage::motif_de_sante(&j, &m.to_lowercase()), "{m}");
        }
        assert!(!commun::caviardage::motif_de_sante(&j, "impots.gouv.fr"));
        assert!(!commun::caviardage::motif_de_sante(&j, "mesallocations.example.fr"), "un autre site");
        let x = Echange { url: "https://www.allocations.example/wps/s/api/paiements?mois=11".into(), ..Default::default() };
        assert!(commun::caviardage::de_sante(&j, &x));
        let x = Echange { url: "https://api.exemple.fr/x".into(), document: "https://www.allocations.example/wps/".into(), ..Default::default() };
        assert!(commun::caviardage::de_sante(&j, &x), "la page d'où il part");
    }

    /// Relecture finale du 04/12 (C57) : le juge des tiers est BRANCHÉ dans `jamais_rejoue`, par où passent `garder`,
    /// `appeler` et `relancer` — `comptes_de_tiers_jamais` ne jugeait que le juge : retirer son branchement ne faisait
    /// tomber aucun essai, et un appel des allocations se serait gardé et rejoué de nouveau. Par l'adresse, par la page d'où
    /// part l'échange ; la raison ne porte aucune valeur ; un site de santé et un site ordinaire restent jugés.
    #[test]
    fn jamais_rejoue_refuse_le_compte_d_un_tiers() {
        let x = Echange { numero: 12, methode: "GET".into(), url: "https://www.allocations.example/wps/s/api/paiements?mois=2026-11".into(), ..Default::default() };
        let r = jamais_rejoue_selon(false, &x).expect("les allocations : jamais gardée ni rejouée");
        assert!(r.contains("la n° 12") && r.contains("compte d'un tiers") && r.contains("jamais gardée ni rejouée"), "{r}");
        assert!(!r.contains("paiements") && !r.contains("2026-11"), "aucune valeur : {r}");
        let depuis_la_page = Echange {
            numero: 13,
            methode: "POST".into(),
            url: "https://api.exemple.fr/x".into(),
            document: "https://www.allocations.example/wps/".into(),
            ..Default::default()
        };
        assert!(jamais_rejoue_selon(false, &depuis_la_page).is_some_and(|r| r.contains("compte d'un tiers")), "la page d'où il part");
        assert!(jamais_rejoue_selon(true, &x).is_some(), "sur le poste réel aussi");
        let sante = Echange { numero: 14, methode: "GET".into(), url: "https://espacepro.ameli.fr/PortailPS/x".into(), ..Default::default() };
        assert!(jamais_rejoue_selon(false, &sante).is_some_and(|r| r.contains("site de santé")));
        let ordinaire = Echange { numero: 15, methode: "GET".into(), url: "https://www.exemple.fr/api/produits?q=x".into(), ..Default::default() };
        assert_eq!(jamais_rejoue_selon(false, &ordinaire), None, "un site ordinaire se garde et se rejoue");
    }

    /// La liste des sites de santé et la règle du poste réel (critique du 03/12, point 4), jugées sur le nom.
    #[test]
    fn sites_de_sante_du_poste() {
        let s = |url: &str, reel: bool, sante: Option<&str>, locaux: Option<&str>| {
            site_sante_selon(url, None, reel, sante, locaux, None)
        };
        // Le DMP (Web PS) et la messagerie sécurisée de santé (Mailiz), même au banc.
        for u in ["https://www.dmp.fr/ps", "https://mailiz.mssante.fr/web/mss/", "https://webmail.exemple.mssante.fr/"] {
            assert!(s(u, false, None, None), "{u}");
        }
        assert!(!s("https://www.monespacesante.fr/", false, None, None), "l'assuré lui-même : site personnel (commande)");
        // La liste par défaut : l'espace pro, le logiciel métier sur ses ports (bouclage et tailnet).
        assert!(s("https://espacepro.ameli.fr/PortailPS/", false, None, None));
        for u in ["http://127.0.0.1:8031/", "http://127.0.0.1:8039/x", "http://localhost:8034/", "http://100.64.0.1:8034/"] {
            assert!(s(u, false, None, None), "{u}");
        }
        assert!(s("https://[fd7a:115c:a1e0::1]:8034/", false, None, None));
        assert!(!s("http://127.0.0.1:8123/", false, None, None), "banc : une origine locale hors liste passe");
        assert!(!s("https://assure.ameli.fr/", false, None, None), "l'espace assuré n'est pas l'espace pro");
        // Poste réel : toute origine du poste ou du tailnet, sauf permise ; la liste prime sur les permis.
        assert!(s("http://127.0.0.1:8123/", true, None, None));
        assert!(s("https://poste.exemple.ts.net/", true, None, None));
        assert!(!s("http://127.0.0.1:8123/", true, None, Some("127.0.0.1:8123")));
        assert!(s("http://127.0.0.1:8039/", true, None, Some("127.0.0.1")));
        assert!(!s("https://exemple.fr/", true, None, None));
        // La variable AJOUTE à la liste, n'en retire rien (relecture finale du 04/12, C41 : elle la remplaçait —
        // ajouter un site dans l'unité du service retirait l'espace pro, le DMP et MSSanté du refus).
        assert!(s("https://exemple.fr/a", false, Some("exemple.fr"), None));
        for u in ["https://espacepro.ameli.fr/", "https://www.dmp.fr/ps", "https://mailiz.mssante.fr/", "http://127.0.0.1:8039/"] {
            assert!(s(u, false, Some("exemple.fr"), None), "{u}");
        }
        assert!(!s("https://autre.exemple.org/", false, Some("exemple.fr"), None));
    }

    /// Relecture du 04/12 : le logiciel métier se joint par `poste.local` (avahi y publie l'adresse du tailnet, où il écoute),
    /// le poste par son nom ; un nom public mène au poste (`localtest.me`, `*.nip.io`) : l'adresse jointe le trahit.
    #[test]
    fn sites_de_sante_par_le_nom_du_poste_et_l_adresse_jointe() {
        let a = |t: &str| Some(t.parse::<SocketAddr>().unwrap());
        // Le logiciel métier par mDNS : dans la liste (même hors du poste réel, même permis), et du poste par `.local`.
        assert!(site_sante_selon("http://poste.local:8034/", None, false, None, None, None));
        assert!(site_sante_selon("http://poste.local:8034/", None, true, None, Some("poste.local"), None));
        assert!(site_sante_selon("http://poste.local:8123/", None, true, None, None, None));
        assert!(!site_sante_selon("http://poste.local:8123/", None, true, None, Some("poste.local:8123"), None));
        // Le nom du poste : nu (sans point), ou écrit en entier (lu dans /proc).
        assert!(site_sante_selon("http://poste:8039/", None, true, None, None, None));
        assert!(!site_sante_selon("http://poste.maison:8123/", None, true, None, None, None));
        assert!(site_sante_selon("http://poste.maison:8123/", None, true, None, None, Some("poste.maison")));
        assert!(!site_sante_selon("http://poste.maison:8123/", None, false, None, None, Some("poste.maison")), "banc");
        // L'adresse jointe : un port de la liste, même hors du poste réel et même permis par le nom.
        assert!(site_sante_selon("http://127.0.0.1.nip.io:8039/", a("127.0.0.1:8039"), false, None, None, None));
        assert!(site_sante_selon("http://localtest.me:8034/", a("[fd7a:115c:a1e0::1]:8034"), false, None, None, None));
        assert!(site_sante_selon(
            "http://metier.exemple.fr:8034/",
            a("100.64.0.1:8034"),
            true,
            None,
            Some("metier.exemple.fr"),
            None
        ));
        // … et, sur le poste réel, toute adresse du poste ; une adresse publique passe.
        assert!(site_sante_selon("http://localtest.me:8123/", a("[::1]:8123"), true, None, None, None));
        assert!(site_sante_selon("http://app.exemple.fr/", a("127.0.1.1:80"), true, None, None, None));
        assert!(!site_sante_selon("http://localtest.me:8123/", a("[::1]:8123"), false, None, None, None), "banc");
        assert!(!site_sante_selon("https://exemple.fr/", a("203.0.113.7:443"), true, None, None, None));
        assert!(!site_sante_selon("http://localtest.me:8123/", a("[::1]:8123"), true, None, Some("localtest.me:8123"), None));
    }

    /// Une adresse du poste : bouclage, tailnet, lien local, et celle de son interface vers le réseau (prise UDP
    /// attachée) ; une adresse de documentation n'est à personne.
    #[test]
    fn adresses_du_poste() {
        for oui in ["127.0.0.1", "127.0.1.1", "::1", "100.64.0.1", "fd7a:115c:a1e0::1", "169.254.1.1", "fe80::1"] {
            assert!(adresse_du_poste(oui.parse().unwrap()), "{oui}");
        }
        for non in ["203.0.113.7", "198.51.100.1", "2001:db8::1"] {
            assert!(!adresse_du_poste(non.parse().unwrap()), "{non}");
        }
        // L'adresse par laquelle le poste sortirait (aucun paquet ne part : une prise UDP « connectée » choisit
        // seulement sa route). Sans réseau, rien à éprouver.
        let sortie = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|p| p.connect("203.0.113.1:9").and_then(|_| p.local_addr()));
        if let Ok(a) = sortie {
            assert!(adresse_du_poste(a.ip()), "{a}");
        }
    }
}
