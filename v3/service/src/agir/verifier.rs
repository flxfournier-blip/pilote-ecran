//! Relectures et attentes d'état après un geste.
//!
//! PROPRIÉTAIRE : module « commande + gardes » (avec `gardes.rs`, `../pont.rs`, `cli/`). Voir `docs/INTERFACES.md`.
//!
//! Principes (§ 2 bis point 1, carte 99 F4) : un `true` rendu par une API n'est jamais une preuve, une relecture
//! immédiate non plus ; « relu inchangé » ne se conclut qu'après [`STABILITE`] et [`LECTURES_EGALES`] lectures
//! égales. Les barreaux d'action utilisent [`attendre_stable`] ; l'orchestrateur appelle [`Verifier::avant`] puis
//! [`Verifier::apres`] (fenêtres apparues, `--verifier "…"`).
//!
//! Les attentes (`ecran attendre`, `regard --attendre`) suivent le FLUX de deltas du service (le canal qui nourrit
//! `/carte/flux`) : abonnement d'abord, puis lecture du modèle, puis une relecture à chaque delta — pas de sondage
//! aveugle ; un filet relit quand même toutes les [`FILET`] (une lecture identique ne publie rien, I4).

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use ecran_commun::{Apparu, Preuve};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::{Candidat, Fut, Photo, Ressources, Verification, Verifier};
use crate::modele::{Bureau, Element, Fenetre, Wid, SHELL};

/// Durée minimale d'observation avant de conclure « inchangé » (popover GTK4 mesuré jusqu'à 688 ms).
#[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
pub const STABILITE: Duration = Duration::from_millis(800);
/// Nombre de lectures égales consécutives exigées.
#[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
pub const LECTURES_EGALES: usize = 3;
/// Pas entre deux lectures.
#[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
pub const PAS: Duration = Duration::from_millis(100);
/// Relecture de sécurité pendant une attente pilotée par le flux.
pub const FILET: Duration = Duration::from_millis(1000);
/// Après un geste : on attend que le modèle ait relu la fenêtre touchée puis se calme (aucun delta pendant
/// [`CALME_APRES`]), au plus [`ATTENTE_APRES`], pour voir apparaître une boîte de dialogue.
pub const CALME_APRES: Duration = Duration::from_millis(250);
pub const ATTENTE_APRES: Duration = Duration::from_millis(1200);
/// Un `regard` attend au plus ce temps la relecture en attente des fenêtres qu'il détaille (défaut 4 de l'écran
/// réel, 12/11) ; au-delà, il rend l'état connu et dit « relecture en attente ».
pub const ATTENTE_REGARD: Duration = Duration::from_millis(1500);
/// Pas de la relecture du modèle pendant ces attentes : une relecture qui ne change rien ne publie aucun delta (I4).
pub const PAS_RELECTURE: Duration = Duration::from_millis(25);

/// Relit `lire()` jusqu'à `LECTURES_EGALES` lectures égales couvrant au moins `STABILITE`, ou l'échéance.
/// Rend la dernière valeur et `true` si elle est stable ; `false` si l'échéance est arrivée avant (alors l'appelant
/// ne doit PAS conclure « sans effet » : il rend `EnvoyeNonVerifie`).
#[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
pub async fn attendre_stable<T, F, Fu>(mut lire: F, echeance: Instant) -> (Option<T>, bool)
where
    T: PartialEq + Clone,
    F: FnMut() -> Fu,
    Fu: Future<Output = Option<T>>,
{
    let debut = Instant::now();
    let mut derniere: Option<T> = None;
    let mut egales = 0usize;
    loop {
        let v = match tokio::time::timeout_at(echeance, lire()).await {
            Ok(v) => v,
            Err(_) => return (derniere, false),
        };
        if v.is_some() && v == derniere {
            egales += 1;
        } else {
            egales = 1;
            derniere = v;
        }
        if derniere.is_some() && egales >= LECTURES_EGALES && debut.elapsed() >= STABILITE {
            return (derniere, true);
        }
        if Instant::now() + PAS >= echeance {
            return (derniere, false);
        }
        tokio::time::sleep(PAS).await;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Lectures du modèle (fonctions pures, testées sans service).

/// Espaces normalisés, sans casse : « Nouveau\u{a0}passage » = « nouveau passage ».
pub fn normaliser(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == '\u{a0}' || c == '\u{202f}')
        .filter(|m| !m.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Une fenêtre est-elle visée par le motif (titre ou application, sans casse) ? Motif vide : toutes.
pub fn fenetre_visee(f: &Fenetre, motif: Option<&str>) -> bool {
    match motif.map(str::trim).filter(|m| !m.is_empty()) {
        None => true,
        Some(m) => {
            let m = m.to_lowercase();
            f.titre.to_lowercase().contains(&m) || f.app.to_lowercase().contains(&m)
        }
    }
}

/// Un texte trouvé dans le modèle.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Trouve {
    pub id: String,
    pub role: String,
    pub nom: String,
    pub fenetre: String,
    pub x: i32,
    pub y: i32,
}

fn trouve(e: &Element, f: &Fenetre) -> Trouve {
    Trouve {
        id: e.id.clone(),
        role: e.role.clone(),
        nom: e.nom.clone(),
        fenetre: f.titre.clone(),
        x: e.x + e.w / 2,
        y: e.y + e.h / 2,
    }
}

/// Le premier élément (fenêtre active d'abord) dont le nom ou le contenu contient `motif` (`regard_attendre` de
/// l'ancien outil : `nom` ou `texte`, sans casse). Un champ mot de passe n'est jamais fouillé par son contenu.
#[cfg_attr(not(test), allow(dead_code))] // forme simple, gardée pour les tests et les appelants à venir
pub fn chercher_texte(b: &Bureau, motif: &str, fenetre: Option<&str>) -> Option<Trouve> {
    chercher_texte_hors(b, motif, fenetre, &HashSet::new(), false)
}

/// La signature d'une occurrence (élément et contenu) : ce qui la distingue d'une occurrence d'avant le geste.
fn signature_occurrence(f: &Fenetre, e: &Element) -> String {
    format!(
        "{}|{}|{}|{}",
        f.wid,
        e.id,
        e.nom,
        e.texte.as_deref().unwrap_or("")
    )
}

/// Toutes les occurrences visibles de `motif` à l'instant (pour la photo d'avant un geste).
pub fn occurrences(b: &Bureau, motif: &str) -> HashSet<String> {
    let m = normaliser(motif);
    let mut v = HashSet::new();
    if m.is_empty() {
        return v;
    }
    for f in b.fenetres.values().filter(|f| f.wid != SHELL) {
        for e in &f.elements {
            let contenu = if e.role_atspi == "password text" {
                None
            } else {
                e.texte.as_deref()
            };
            if normaliser(&e.nom).contains(&m) || contenu.is_some_and(|t| normaliser(t).contains(&m)) {
                v.insert(signature_occurrence(f, e));
            }
        }
        if let Some(lignes) = f.annonce.as_ref().and_then(|a| a.get("lignes")).and_then(|l| l.as_array()) {
            for l in lignes.iter().filter_map(|l| l.as_str()) {
                if normaliser(l).contains(&m) {
                    v.insert(format!("{}|annonce|{l}", f.wid));
                }
            }
        }
    }
    v
}

/// Idem, en ignorant les occurrences de `deja` (vues avant le geste) et, avec `sans_utilisateur`, les fenêtres de l'utilisateur
/// (un mot affiché dans son éditeur ne prouve rien d'un geste ailleurs).
pub fn chercher_texte_hors(
    b: &Bureau,
    motif: &str,
    fenetre: Option<&str>,
    deja: &HashSet<String>,
    sans_utilisateur: bool,
) -> Option<Trouve> {
    let m = normaliser(motif);
    if m.is_empty() {
        return None;
    }
    let mut fenetres: Vec<&Fenetre> = b
        .fenetres
        .values()
        .filter(|f| f.wid != SHELL && fenetre_visee(f, fenetre))
        .filter(|f| !sans_utilisateur || !fenetre_de_l_utilisateur_au_modele(f))
        .collect();
    fenetres.sort_by_key(|f| !f.active);
    for f in fenetres {
        for e in &f.elements {
            let secret = e.role_atspi == "password text";
            let contenu = if secret { None } else { e.texte.as_deref() };
            if (normaliser(&e.nom).contains(&m)
                || contenu.is_some_and(|t| normaliser(t).contains(&m)))
                && !deja.contains(&signature_occurrence(f, e))
            {
                return Some(trouve(e, f));
            }
        }
        // Une fenêtre muette qui DÉCLARE ce qu'elle affiche (POST /annonce) : ses lignes comptent aussi.
        if let Some(lignes) = f
            .annonce
            .as_ref()
            .and_then(|a| a.get("lignes"))
            .and_then(|l| l.as_array())
        {
            if lignes
                .iter()
                .filter_map(|l| l.as_str())
                .any(|l| normaliser(l).contains(&m) && !deja.contains(&format!("{}|annonce|{l}", f.wid)))
            {
                return Some(Trouve {
                    id: String::new(),
                    role: "annonce".into(),
                    nom: motif.to_string(),
                    fenetre: f.titre.clone(),
                    x: 0,
                    y: 0,
                });
            }
        }
    }
    None
}

/// Une fenêtre de l'utilisateur d'après le modèle (titre, classe) — la règle complète est dans `gardes`.
fn fenetre_de_l_utilisateur_au_modele(f: &Fenetre) -> bool {
    let mut c = super::Candidat::vide();
    c.fenetre = Some(f.titre.clone());
    c.app = Some(f.app.clone());
    super::gardes::fenetre_de_l_utilisateur_avec(&c, None, None).is_some()
}

/// La photo d'avant un geste : révision et fenêtres présentes.
pub fn photo(b: &Bureau) -> Photo {
    Photo {
        revision: b.revision,
        fenetres: b
            .fenetres
            .values()
            .filter(|f| f.wid != SHELL)
            .map(|f| (f.wid, f.titre.clone()))
            .collect(),
        attendu_deja: HashSet::new(),
        cible: None,
    }
}

/// Les fenêtres apparues depuis la photo : « dialogue » ou « alerte » si leur premier élément le dit (ou si c'est
/// une fenêtre sans élément nommée comme une boîte), sinon « fenêtre ».
pub fn apparus(avant: &Photo, b: &Bureau) -> Vec<Apparu> {
    let mut v: Vec<Apparu> = b
        .fenetres
        .values()
        .filter(|f| f.wid != SHELL && !avant.fenetres.iter().any(|(w, _)| *w == f.wid))
        .map(|f| {
            let genre = f
                .elements
                .iter()
                .find(|e| e.role == "dialogue" || e.role == "alerte")
                .map(|e| e.role.clone())
                .unwrap_or_else(|| "fenêtre".to_string());
            Apparu {
                genre,
                titre: f.titre.clone(),
                id: Some(f.wid_hex()),
            }
        })
        .collect();
    v.sort_by(|a, b| a.titre.cmp(&b.titre));
    v
}

/// La relecture générique d'un élément du modèle (tel qu'il est à l'instant), pour les barreaux d'action.
#[allow(dead_code)] // offerte aux barreaux (atspi, devtools, physique) : relire un eN après un geste
pub fn relire(b: &Bureau, id: &str) -> Option<Element> {
    b.trouver(id).map(|(_, e)| e.clone())
}

/// Un delta concerne-t-il les fenêtres visées ? (Même règle que `/carte/flux?fenetre=`.)
pub fn delta_concerne(d: &Value, motif: Option<&str>) -> bool {
    let Some(m) = motif.map(str::trim).filter(|m| !m.is_empty()) else {
        return true;
    };
    let m = m.to_lowercase();
    match d.get("type").and_then(|t| t.as_str()) {
        Some("fenetre") | Some("fermeture") => {
            let f = d.get("fenetre").cloned().unwrap_or(Value::Null);
            let t = f
                .get("titre")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            let a = f
                .get("app")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            t.contains(&m) || a.contains(&m)
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Attentes pilotées par le flux.

/// Ce qu'une attente a vu.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Attendu {
    /// La condition est remplie.
    pub ok: bool,
    /// L'élément trouvé (attente d'apparition remplie), ou celui qui est toujours là (disparition non remplie).
    pub trouve: Option<Trouve>,
    pub revision: u64,
    pub duree_ms: u64,
    /// Nombre de deltas reçus pendant l'attente (preuve que le flux a été suivi).
    pub deltas: u64,
}

/// Attend qu'un texte apparaisse (`disparu = false`) ou disparaisse, dans les fenêtres visées, jusqu'à l'échéance.
/// `pendant` est appelé à chaque relecture (le service y rafraîchit `actif` du détenteur).
pub async fn attendre_texte(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    motif: &str,
    disparu: bool,
    fenetre: Option<&str>,
    echeance: Instant,
    pendant: impl FnMut(),
) -> Attendu {
    attendre_texte_gen(
        partage,
        diffusion,
        motif,
        disparu,
        fenetre,
        &HashSet::new(),
        false,
        echeance,
        pendant,
    )
    .await
}

/// Attend qu'une occurrence NOUVELLE de `motif` apparaisse (hors `deja`, hors fenêtres de l'utilisateur si `sans_utilisateur`).
#[allow(clippy::too_many_arguments)]
pub async fn attendre_texte_hors(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    motif: &str,
    fenetre: Option<&str>,
    deja: &HashSet<String>,
    sans_utilisateur: bool,
    echeance: Instant,
    pendant: impl FnMut(),
) -> Attendu {
    attendre_texte_gen(
        partage, diffusion, motif, false, fenetre, deja, sans_utilisateur, echeance, pendant,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn attendre_texte_gen(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    motif: &str,
    disparu: bool,
    fenetre: Option<&str>,
    deja: &HashSet<String>,
    sans_utilisateur: bool,
    echeance: Instant,
    mut pendant: impl FnMut(),
) -> Attendu {
    let debut = Instant::now();
    let mut rx = diffusion.subscribe();
    let mut deltas = 0u64;
    loop {
        let (t, revision) = {
            let b = partage.read().await;
            (
                chercher_texte_hors(&b, motif, fenetre, deja, sans_utilisateur),
                b.revision,
            )
        };
        pendant();
        let rempli = if disparu { t.is_none() } else { t.is_some() };
        if rempli || Instant::now() >= echeance {
            return Attendu {
                ok: rempli,
                trouve: t,
                revision,
                duree_ms: debut.elapsed().as_millis() as u64,
                deltas,
            };
        }
        let prochaine = (Instant::now() + FILET).min(echeance);
        // Un delta (ou un retard du canal : on relit tout) réveille la relecture ; sinon le filet.
        loop {
            match tokio::time::timeout_at(prochaine, rx.recv()).await {
                Ok(Ok(d)) => {
                    deltas += 1;
                    if delta_concerne(&d, fenetre) {
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => break,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    tokio::time::sleep_until(prochaine).await;
                    break;
                }
                Err(_) => break,
            }
        }
    }
}

/// Les fenêtres de `attendues` (fenêtre, génération) qui ne sont pas encore relues depuis leur génération — une
/// fenêtre fermée entre-temps ne s'attend plus.
pub fn pas_encore_relues(b: &Bureau, attendues: &[(Wid, u64)]) -> Vec<Wid> {
    attendues
        .iter()
        .filter(|(w, g)| b.fenetres.contains_key(w) && !b.relue_depuis(*w, *g))
        .map(|(w, _)| *w)
        .collect()
}

/// Attend que chaque fenêtre de `attendues` ait une lecture finie, COMMENCÉE à sa génération ou après (le modèle
/// reflète alors tout ce qui était signalé à la demande ; un signal plus récent ne prolonge pas l'attente), jusqu'à
/// l'échéance. Réveillée par le flux de deltas (une relecture qui change quelque chose en publie un) et, pour une
/// relecture identique (qui ne publie rien, I4), par un pas de [`PAS_RELECTURE`]. Rend celles qui ne l'ont pas été.
pub async fn attendre_relectures(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    attendues: &[(Wid, u64)],
    echeance: Instant,
) -> Vec<Wid> {
    if attendues.is_empty() {
        return vec![];
    }
    let mut rx = diffusion.subscribe();
    loop {
        let restantes = pas_encore_relues(&*partage.read().await, attendues);
        if restantes.is_empty() || Instant::now() >= echeance {
            return restantes;
        }
        let pas = (Instant::now() + PAS_RELECTURE).min(echeance);
        if let Ok(Err(broadcast::error::RecvError::Closed)) = tokio::time::timeout_at(pas, rx.recv()).await {
            tokio::time::sleep_until(pas).await;
        }
    }
}

/// Attend que les fenêtres visées restent calmes (aucun delta les concernant) pendant `calme`, jusqu'à l'échéance.
/// Rend (calme obtenu, révision, nombre de deltas vus).
pub async fn attendre_calme(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    calme: Duration,
    fenetre: Option<&str>,
    echeance: Instant,
    pendant: impl FnMut(),
) -> (bool, u64, u64) {
    attendre_calme_et_relu(partage, diffusion, calme, fenetre, &[], echeance, pendant).await
}

/// Comme [`attendre_calme`], et le calme ne se conclut qu'une fois `attendues` relues (voir [`attendre_relectures`]) :
/// sans relecture, aucun delta n'arrive, et le calme d'après un geste était « constaté » sur l'état d'avant (défaut 4
/// de l'écran réel, 12/11 : la fenêtre calme n'était relue qu'après son repos, jusqu'à 4 s).
pub async fn attendre_calme_et_relu(
    partage: &crate::Partage,
    diffusion: &broadcast::Sender<Value>,
    calme: Duration,
    fenetre: Option<&str>,
    attendues: &[(Wid, u64)],
    echeance: Instant,
    mut pendant: impl FnMut(),
) -> (bool, u64, u64) {
    let mut rx = diffusion.subscribe();
    let mut depuis = Instant::now();
    let mut deltas = 0u64;
    loop {
        pendant();
        let fin_calme = depuis + calme;
        let relu = attendues.is_empty() || pas_encore_relues(&*partage.read().await, attendues).is_empty();
        if Instant::now() >= fin_calme && relu {
            let r = partage.read().await.revision;
            return (true, r, deltas);
        }
        if Instant::now() >= echeance {
            let r = partage.read().await.revision;
            return (false, r, deltas);
        }
        let reveil = if relu {
            fin_calme.min(echeance).min(Instant::now() + FILET)
        } else {
            (Instant::now() + PAS_RELECTURE).min(echeance)
        };
        match tokio::time::timeout_at(reveil, rx.recv()).await {
            Ok(Ok(d)) => {
                deltas += 1;
                if delta_concerne(&d, fenetre) {
                    depuis = Instant::now();
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                depuis = Instant::now();
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                tokio::time::sleep_until(reveil).await;
            }
            Err(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Le vérificateur de l'orchestrateur.

pub struct Verificateur {
    pub partage: crate::Partage,
    pub diffusion: broadcast::Sender<Value>,
}

impl Verificateur {
    pub fn nouveau(r: &Ressources) -> Self {
        Verificateur {
            partage: r.partage.clone(),
            diffusion: r.diffusion.clone(),
        }
    }
}

impl Verifier for Verificateur {
    fn avant<'a>(&'a self, cible: &'a Candidat, attendu: Option<&'a str>) -> Fut<'a, Photo> {
        Box::pin(async move {
            let b = self.partage.read().await;
            let mut p = photo(&b);
            p.cible = cible.wid;
            if let Some(a) = attendu.map(str::trim).filter(|a| !a.is_empty()) {
                p.attendu_deja = occurrences(&b, a);
            }
            p
        })
    }

    /// Après un geste parti : la fenêtre touchée (et l'active, qu'un geste peut changer) est relue aussitôt
    /// ([`relire_apres_geste`]) ; puis attendre que le modèle l'ait relue et se calme (une boîte qui s'ouvre, un menu
    /// qui se déplie), au plus [`ATTENTE_APRES`] ; avec `--verifier "texte"`, attendre ce texte jusqu'à l'échéance de
    /// l'action. Rien n'est déduit d'une révision : seul ce qui est LU dans le modèle frais compte (I8).
    fn apres<'a>(
        &'a self,
        photo_avant: &'a Photo,
        attendu: Option<&'a str>,
        echeance: Instant,
    ) -> Fut<'a, Verification> {
        Box::pin(async move {
            let mut v = Verification::default();
            let relues = relire_apres_geste(&mut *self.partage.write().await, photo_avant.cible);
            match attendu.map(str::trim).filter(|a| !a.is_empty()) {
                Some(a) => {
                    // Seule une occurrence NOUVELLE (absente de la photo d'avant), hors des fenêtres de l'utilisateur, prouve
                    // l'effet du geste.
                    let r = attendre_texte_hors(
                        &self.partage,
                        &self.diffusion,
                        a,
                        None,
                        &photo_avant.attendu_deja,
                        true,
                        echeance,
                        || {},
                    )
                    .await;
                    if !r.ok && !photo_avant.attendu_deja.is_empty() {
                        v.preuves.push(Preuve::new(
                            "relu",
                            format!("« {a} » était déjà affiché avant le geste : cette occurrence ne prouve rien"),
                        ));
                    }
                    v.attendu_vu = Some(r.ok);
                    if let Some(t) = &r.trouve {
                        v.preuves.push(Preuve::new(
                            "relu",
                            format!(
                                "« {a} » visible : {} « {} »{} dans « {} »",
                                t.role,
                                t.nom,
                                if t.id.is_empty() {
                                    String::new()
                                } else {
                                    format!(" {}", t.id)
                                },
                                t.fenetre
                            ),
                        ));
                    } else {
                        v.raison = format!(
                            "pas lu dans le modèle en {:.1} s (révision {})",
                            r.duree_ms as f64 / 1000.0,
                            r.revision
                        );
                    }
                }
                None => {
                    let fin = (Instant::now() + ATTENTE_APRES).min(echeance);
                    let _ = attendre_calme_et_relu(
                        &self.partage,
                        &self.diffusion,
                        CALME_APRES,
                        None,
                        &relues,
                        fin,
                        || {},
                    )
                    .await;
                }
            }
            let b = self.partage.read().await;
            v.apparus = apparus(photo_avant, &b);
            for a in &v.apparus {
                v.preuves.push(Preuve::new(
                    "apparu",
                    format!("{} « {} » apparue", a.genre, a.titre),
                ));
            }
            v
        })
    }
}

/// Le geste est parti : la fenêtre de la cible et la fenêtre active sont relues sans attendre leur repos (un geste
/// est un signal de changement : nouvelle génération, relecture pressée). Rend les (fenêtre, génération) dont la
/// relecture prouvera que le modèle a vu l'écran d'APRÈS le geste ; une fenêtre lue sur ses pixels, une vidéo et
/// gnome-shell gardent leur rythme ([`Bureau::pressable`]). Sans fenêtre de cible (une lecture : photo vide), rien.
pub fn relire_apres_geste(b: &mut Bureau, cible: Option<Wid>) -> Vec<(Wid, u64)> {
    let Some(cible) = cible else {
        return vec![];
    };
    let mut v: Vec<(Wid, u64)> = vec![];
    for w in [cible, b.active] {
        if v.iter().any(|(x, _)| *x == w) || !b.pressable(w) {
            continue;
        }
        b.programmer(w);
        b.presser(w);
        v.push((w, b.generations.get(&w).copied().unwrap_or(0)));
    }
    v
}

/// Le JSON d'une attente, pour la route `/attendre`.
pub fn attendu_json(a: &Attendu, motif: &str, disparu: bool) -> Value {
    json!({
        "ok": a.ok, "motif": motif, "disparu": disparu, "trouve": a.trouve, "revision": a.revision,
        "duree_ms": a.duree_ms, "deltas": a.deltas,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::{Bureau, Fenetre};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn stable_apres_trois_lectures_et_800_ms() {
        let debut = Instant::now();
        let (v, stable) = attendre_stable(
            || async { Some(5) },
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!((v, stable), (Some(5), true));
        assert!(debut.elapsed() >= STABILITE);
    }

    #[tokio::test]
    async fn un_changement_remet_le_compte_a_zero_et_l_echeance_empeche_de_conclure() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let (v, stable) = attendre_stable(
            move || {
                let k = n2.fetch_add(1, Ordering::SeqCst);
                async move { Some(k) }
            },
            Instant::now() + Duration::from_millis(500),
        )
        .await;
        assert!(!stable, "jamais deux lectures égales : pas de conclusion");
        assert!(v.is_some());
        assert!(n.load(Ordering::SeqCst) >= 3);
    }

    fn element(id: &str, role: &str, nom: &str, texte: Option<&str>) -> Element {
        Element {
            id: id.into(),
            cle_source: format!(":1.1/{id}"),
            role: role.into(),
            role_atspi: if role == "champ" {
                "text".into()
            } else {
                "label".into()
            },
            nom: nom.into(),
            texte: texte.map(String::from),
            valeur: None,
            etats: vec![],
            x: 10,
            y: 20,
            w: 100,
            h: 30,
            parent: None,
            profondeur: 1,
            enfants: 0,
            source: "atspi".into(),
            identite: "native".into(),
            visible_source: true,
            hors_vue: false,
            wid: "0x10".into(),
            actions: vec![],
            interfaces: vec![],
            libelle: None,
            description: None,
        }
    }

    fn bureau() -> Bureau {
        let mut b = Bureau::nouveau();
        let mut f = Fenetre::nouvelle(0x10, "Témoin 95".into(), "python3".into(), None, None);
        f.active = true;
        f.elements = vec![
            element("e1", "bouton", "Valider", None),
            element("e2", "texte", "Résultat", Some("résultat : DUPONT")),
        ];
        let mut secret = element("e3", "champ", "Mot de passe", Some("motdepasse"));
        secret.role_atspi = "password text".into();
        f.elements.push(secret);
        b.fenetres.insert(0x10, f);
        b.active = 0x10;
        b
    }

    #[test]
    fn texte_cherche_dans_nom_et_contenu_jamais_dans_un_secret() {
        let b = bureau();
        let t = chercher_texte(&b, "valider", None).expect("nom");
        assert_eq!((t.id.as_str(), t.x, t.y), ("e1", 60, 35));
        assert_eq!(
            chercher_texte(&b, "dupont", None).map(|t| t.id),
            Some("e2".into())
        );
        assert_eq!(
            chercher_texte(&b, "motdepasse", None),
            None,
            "contenu d'un secret jamais fouillé"
        );
        assert_eq!(
            chercher_texte(&b, "Valider", Some("Calculatrice")),
            None,
            "autre fenêtre"
        );
        assert!(chercher_texte(&b, "Valider", Some("témoin")).is_some());
        assert_eq!(chercher_texte(&b, "  ", None), None);
        assert_eq!(normaliser("Nouveau\u{a0} Passage"), "nouveau passage");
    }

    /// Relecture du 11/11 : `--verifier "Enregistré"` était « vu » si un ancien « Enregistré le 10/11 » était déjà
    /// affiché, ou si le mot était dans une fenêtre de l'utilisateur. Seule une occurrence nouvelle, hors de ses fenêtres.
    #[test]
    fn verifier_ne_compte_qu_une_occurrence_nouvelle_hors_fenetres_de_l_utilisateur() {
        let mut b = bureau();
        b.fenetres.get_mut(&0x10).expect("témoin").elements.push(element(
            "e4",
            "texte",
            "Enregistré le 10/11",
            None,
        ));
        let deja = occurrences(&b, "Enregistré");
        assert_eq!(deja.len(), 1);
        assert_eq!(chercher_texte_hors(&b, "Enregistré", None, &deja, true), None, "déjà là");
        // Dans une fenêtre de l'utilisateur : jamais une preuve.
        let mut vs = Fenetre::nouvelle(0x40, "notes.md - projet - Visual Studio Code".into(), "Code".into(), None, None);
        vs.elements = vec![element("e7", "texte", "Enregistré", None)];
        b.fenetres.insert(0x40, vs);
        assert_eq!(chercher_texte_hors(&b, "Enregistré", None, &deja, true), None, "fenêtre de l'utilisateur");
        // Une occurrence nouvelle dans la fenêtre de l'agent : vue.
        b.fenetres.get_mut(&0x10).expect("témoin").elements.push(element(
            "e5",
            "texte",
            "Enregistré",
            None,
        ));
        assert_eq!(
            chercher_texte_hors(&b, "Enregistré", None, &deja, true).map(|t| t.id),
            Some("e5".into())
        );
    }

    #[test]
    fn apparus_depuis_la_photo() {
        let mut b = bureau();
        let p = photo(&b);
        assert!(apparus(&p, &b).is_empty());
        let mut d = Fenetre::nouvelle(0x20, "Confirmation".into(), "python3".into(), None, None);
        d.elements = vec![element("e9", "dialogue", "Confirmation", None)];
        b.fenetres.insert(0x20, d);
        b.fenetres.insert(
            0x30,
            Fenetre::nouvelle(0x30, "Autre".into(), "x".into(), None, None),
        );
        let a = apparus(&p, &b);
        assert_eq!(a.len(), 2);
        assert_eq!(
            (a[0].genre.as_str(), a[0].titre.as_str()),
            ("fenêtre", "Autre")
        );
        assert_eq!(
            (a[1].genre.as_str(), a[1].titre.as_str()),
            ("dialogue", "Confirmation")
        );
        assert_eq!(relire(&b, "e2").map(|e| e.nom), Some("Résultat".into()));
        assert_eq!(relire(&b, "e99"), None);
    }

    #[tokio::test]
    async fn attente_reveillee_par_le_flux() {
        let partage: crate::Partage = Arc::new(RwLock::new(bureau()));
        let (tx, _) = broadcast::channel::<Value>(16);
        // Le texte arrive 150 ms plus tard, avec un delta : l'attente le voit sans attendre le filet d'1 s.
        let (p2, tx2) = (partage.clone(), tx.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            {
                let mut b = p2.write().await;
                if let Some(f) = b.fenetres.get_mut(&0x10) {
                    f.elements.push(element("e7", "texte", "Enregistré", None));
                }
                b.revision += 1;
            }
            let _ = tx2.send(
                json!({"type": "fenetre", "fenetre": {"titre": "Témoin 95", "app": "python3"}}),
            );
        });
        let debut = Instant::now();
        let r = attendre_texte(
            &partage,
            &tx,
            "Enregistré",
            false,
            Some("Témoin"),
            Instant::now() + Duration::from_secs(5),
            || {},
        )
        .await;
        assert!(r.ok, "{r:?}");
        assert_eq!(r.trouve.as_ref().map(|t| t.id.as_str()), Some("e7"));
        assert!(
            debut.elapsed() < Duration::from_millis(800),
            "réveillé par le delta"
        );
        assert!(r.deltas >= 1);
        // Disparition déjà acquise ; échéance tenue pour un texte absent.
        let r = attendre_texte(
            &partage,
            &tx,
            "Inexistant",
            true,
            None,
            Instant::now() + Duration::from_secs(1),
            || {},
        )
        .await;
        assert!(r.ok);
        let debut = Instant::now();
        let r = attendre_texte(
            &partage,
            &tx,
            "Inexistant",
            false,
            None,
            Instant::now() + Duration::from_millis(300),
            || {},
        )
        .await;
        assert!(!r.ok);
        assert!(debut.elapsed() < Duration::from_millis(1200));
    }

    #[tokio::test]
    async fn calme_rompu_par_un_delta_de_la_fenetre_visee() {
        let partage: crate::Partage = Arc::new(RwLock::new(bureau()));
        let (tx, _) = broadcast::channel::<Value>(16);
        let tx2 = tx.clone();
        tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = tx2.send(json!({"type": "fenetre", "fenetre": {"titre": "Témoin 95"}}));
            }
        });
        let debut = Instant::now();
        let (ok, _, deltas) = attendre_calme(
            &partage,
            &tx,
            Duration::from_millis(300),
            Some("témoin"),
            Instant::now() + Duration::from_secs(3),
            || {},
        )
        .await;
        assert!(ok);
        assert!(deltas >= 3);
        assert!(
            debut.elapsed() >= Duration::from_millis(550),
            "le calme repart du dernier delta"
        );
        // Une autre fenêtre n'interrompt pas le calme de la fenêtre visée.
        assert!(!delta_concerne(
            &json!({"type": "fenetre", "fenetre": {"titre": "Calculatrice"}}),
            Some("témoin")
        ));
        assert!(delta_concerne(&json!({"type": "contexte"}), Some("témoin")));
    }

    /// Défaut 4 de l'écran réel (12/11) : le calme d'après un geste se « constatait » faute de relecture (une fenêtre
    /// calme n'était relue qu'après son repos, jusqu'à 4 s ; pas de relecture, pas de delta). Il exige maintenant la
    /// relecture de la fenêtre touchée, commencée APRÈS le geste.
    #[tokio::test]
    async fn calme_d_apres_geste_attend_la_relecture_de_la_fenetre_touchee() {
        let mut b = bureau();
        b.fenetres.get_mut(&0x10).expect("témoin").etat = "observe";
        let partage: crate::Partage = Arc::new(RwLock::new(b));
        let (tx, _) = broadcast::channel::<Value>(16);
        let attendues = relire_apres_geste(&mut *partage.write().await, Some(0x10));
        assert_eq!(attendues.len(), 1, "la cible, qui est aussi l'active : une seule fois");
        {
            let b = partage.read().await;
            assert!(b.presses.contains_key(&0x10) && b.a_relire.contains_key(&0x10));
            assert_eq!(b.fenetres[&0x10].etat, "a_relire", "un geste est un signal de changement");
            assert!(b.relecture_due(0x10));
        }
        // Personne ne relit : le calme n'est pas conclu, l'échéance est tenue.
        let debut = Instant::now();
        let (ok, _, _) = attendre_calme_et_relu(
            &partage,
            &tx,
            Duration::from_millis(100),
            None,
            &attendues,
            Instant::now() + Duration::from_millis(400),
            || {},
        )
        .await;
        assert!(!ok, "rien n'est relu : pas de calme conclu sur l'état d'avant");
        assert!(debut.elapsed() >= Duration::from_millis(400) && debut.elapsed() < Duration::from_millis(900));
        // Une lecture commencée AVANT le geste (génération d'avant) ne suffit pas ; celle d'après, si.
        let g = attendues[0].1;
        partage.write().await.lecture_finie(0x10, g - 1);
        assert_eq!(pas_encore_relues(&*partage.read().await, &attendues), vec![0x10]);
        let p2 = partage.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            p2.write().await.lecture_finie(0x10, g);
        });
        let debut = Instant::now();
        let (ok, _, _) = attendre_calme_et_relu(
            &partage,
            &tx,
            Duration::from_millis(100),
            None,
            &attendues,
            Instant::now() + Duration::from_secs(2),
            || {},
        )
        .await;
        assert!(ok);
        assert!(debut.elapsed() >= Duration::from_millis(120), "pas de calme avant la relecture");
        assert!(debut.elapsed() < Duration::from_millis(800), "{:?}", debut.elapsed());
        // Une lecture (photo vide) : rien n'est relu exprès.
        assert!(relire_apres_geste(&mut *partage.write().await, None).is_empty());
    }

    #[tokio::test]
    async fn attente_de_relecture_bornee_et_fenetre_fermee() {
        let partage: crate::Partage = Arc::new(RwLock::new(bureau()));
        let (tx, _) = broadcast::channel::<Value>(16);
        let debut = Instant::now();
        let r = attendre_relectures(&partage, &tx, &[(0x10, 3)], Instant::now() + Duration::from_millis(200)).await;
        assert_eq!(r, vec![0x10], "jamais relue : dite en attente");
        assert!(debut.elapsed() < Duration::from_millis(600));
        // Une fenêtre fermée ne s'attend plus ; rien à attendre : retour immédiat.
        partage.write().await.fenetres.remove(&0x10);
        let debut = Instant::now();
        assert!(attendre_relectures(&partage, &tx, &[(0x10, 3)], Instant::now() + Duration::from_secs(2)).await.is_empty());
        assert!(attendre_relectures(&partage, &tx, &[], Instant::now() + Duration::from_secs(2)).await.is_empty());
        assert!(debut.elapsed() < Duration::from_millis(100));
    }
}
