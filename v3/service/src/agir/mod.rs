//! Le moteur d'actions : `POST /agir` → [`Moteur::agir`] → [`echelle::Echelle::executer`] → une [`Enveloppe`].
//!
//! Répartition (voir `docs/INTERFACES.md`, chaque fichier a UN propriétaire) :
//! - `echelle.rs` : l'orchestrateur, seul endroit qui décide (ordre des barreaux, règle de descente, échéance) ;
//! - `atspi.rs` (P2/A1), `devtools.rs` (P1/A2), `physique.rs` (A3/A4/A5), `vision.rs` (P3/P4) : les barreaux ;
//! - `gardes.rs` : STOP, réservation, cadre, fenêtres de l'utilisateur, journal, main passée à l'utilisateur ;
//! - `verifier.rs` : relectures et attentes d'état après un geste ;
//! - ce fichier : les types et traits que tous partagent, le jeton d'annulation, le moteur.

pub mod atspi;
pub mod devtools;
pub mod echelle;
pub mod gardes;
pub mod physique;
pub mod verifier;
pub mod vision;

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ecran_commun::{
    Apparu, Barreau, Cible, Code, Effet, Enveloppe, Geste, Livraison, Options, Preuve, Requete,
};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;

use crate::modele::Element;
use crate::Partage;

/// Un futur envoyable, emprunté pour `'a` : la forme de retour de tous les barreaux (traits utilisables en `dyn`).
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Une boîte en pixels ÉCRAN.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Boite {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Boite {
    pub fn centre(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// Une cible possible, telle qu'un barreau de perception (ou le modèle, pour un `eN`) la rend.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Candidat {
    /// Le barreau qui l'a trouvée ; décide des barreaux d'action permis ([`echelle::barreaux_action`]).
    /// `None` : point donné par l'agent, ou fenêtre de travail.
    pub source: Option<Barreau>,
    /// `eN` si l'objet est dans le modèle.
    pub id: Option<String>,
    /// Adresse native (`cle_source` du modèle : `:1.42/org/a11y/atspi/accessible/123`, `devtools|…`, `ocr|…`).
    pub cle: Option<String>,
    /// Fenêtre X11 de la cible, son titre et sa classe (garde « fenêtres de l'utilisateur », activation).
    pub wid: Option<u32>,
    pub fenetre: Option<String>,
    pub app: Option<String>,
    pub boite: Option<Boite>,
    pub role: String,
    pub nom: String,
    pub etats: Vec<String>,
    /// Confiance du barreau, 0 à 1.
    pub score: f64,
    /// Témoin d'une autre source (P4 Qwen : obligatoire — texte lu sous le point, ou boîte de l'arbre).
    pub temoin: Option<String>,
    /// Ce qui distingue des jumeaux : libellé associé, ligne, conteneur parent.
    pub contexte: Option<String>,
}

impl Candidat {
    pub fn vide() -> Self {
        Candidat {
            source: None,
            id: None,
            cle: None,
            wid: None,
            fenetre: None,
            app: None,
            boite: None,
            role: String::new(),
            nom: String::new(),
            etats: vec![],
            score: 0.0,
            temoin: None,
            contexte: None,
        }
    }

    /// Un élément du modèle (cible `eN`), avec sa fenêtre.
    pub fn depuis_element(e: &Element, wid: u32, titre: &str, app: &str) -> Self {
        Candidat {
            source: Some(source_de_cle(&e.cle_source)),
            id: Some(e.id.clone()),
            cle: Some(e.cle_source.clone()),
            wid: Some(wid),
            fenetre: Some(titre.to_string()),
            app: Some(app.to_string()),
            boite: Some(Boite {
                x: e.x,
                y: e.y,
                w: e.w,
                h: e.h,
            }),
            role: e.role.clone(),
            nom: e.nom.clone(),
            etats: e.etats.clone(),
            score: 1.0,
            temoin: None,
            contexte: e.parent.clone(),
        }
    }

    /// Une ligne pour la liste des jumeaux d'une ambiguïté.
    pub fn ligne(&self) -> String {
        let mut s = format!(
            "{} « {} »",
            if self.role.is_empty() {
                "?"
            } else {
                &self.role
            },
            self.nom
        );
        if let Some(id) = &self.id {
            s.push_str(&format!(" ({id})"));
        }
        if let Some(c) = &self.contexte {
            s.push_str(&format!(" — dans {c}"));
        }
        if let Some(b) = &self.boite {
            let (x, y) = b.centre();
            s.push_str(&format!(" — centre {x},{y}"));
        }
        s
    }
}

/// Le barreau de perception d'un élément du modèle, d'après sa clé.
pub fn source_de_cle(cle: &str) -> Barreau {
    if cle.starts_with("devtools|") {
        Barreau::P1Devtools
    } else if cle.starts_with("ocr|") {
        Barreau::P3Texte
    } else if cle.starts_with("qwen|") {
        Barreau::P4Qwen
    } else {
        Barreau::P2Atspi
    }
}

/// Ce qu'un barreau de perception a trouvé ; `raison` dit pourquoi il n'y a rien (« pas de page », « 0 correspondance »).
#[derive(Clone, Debug, Default, Serialize)]
pub struct Trouvaille {
    pub candidats: Vec<Candidat>,
    pub raison: String,
    /// Capture à montrer en dernier recours (barreaux image).
    pub capture: Option<String>,
}

impl Trouvaille {
    pub fn rien(raison: impl Into<String>) -> Self {
        Trouvaille {
            candidats: vec![],
            raison: raison.into(),
            capture: None,
        }
    }

    #[allow(dead_code)] // barreaux factices des tests de l'échelle
    pub fn pas_ecrit() -> Self {
        Trouvaille::rien("pas encore écrit")
    }

    #[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
    pub fn un(c: Candidat, raison: impl Into<String>) -> Self {
        Trouvaille {
            candidats: vec![c],
            raison: raison.into(),
            capture: None,
        }
    }
}

/// Le résultat d'un essai de geste par un barreau d'action.
#[derive(Clone, Debug, PartialEq)]
pub struct Tentative {
    pub livraison: Livraison,
    pub effet: Effet,
    /// Ce qui s'est passé, en quelques mots (« action « click » », « pas d'interface Action »).
    pub raison: String,
    pub preuves: Vec<Preuve>,
    pub apparus: Vec<Apparu>,
    /// Pour `effet == Refuse` : le code à rendre (3 STOP, 4 réservé, 1 usage ; 2 par défaut).
    pub code_refus: Option<Code>,
    /// Texte lu (`lire`), jamais une valeur secrète.
    pub lu: Option<String>,
}

impl Tentative {
    fn base(livraison: Livraison, effet: Effet, raison: String) -> Self {
        Tentative {
            livraison,
            effet,
            raison,
            preuves: vec![],
            apparus: vec![],
            code_refus: None,
            lu: None,
        }
    }

    /// Rien n'est parti (preuve) : l'échelle peut descendre.
    pub fn non_envoye(raison: impl Into<String>) -> Self {
        Tentative::base(
            Livraison::NonEnvoye,
            Effet::SansEffetProbable,
            raison.into(),
        )
    }

    /// Barreau pas encore écrit : rien n'est parti.
    #[allow(dead_code)] // barreaux factices des tests de l'échelle
    pub fn pas_ecrit() -> Self {
        Tentative::non_envoye("pas encore écrit")
    }

    /// Envoyé ; `effet` d'après la relecture.
    #[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
    pub fn envoye(effet: Effet, raison: impl Into<String>) -> Self {
        Tentative::base(Livraison::Envoye, effet, raison.into())
    }

    /// Peut-être parti : l'échelle s'arrête, rien n'est rejoué.
    pub fn peut_etre(raison: impl Into<String>) -> Self {
        Tentative::base(
            Livraison::PeutEtreEnvoye,
            Effet::EnvoyeNonVerifie,
            raison.into(),
        )
    }

    /// Déjà dans l'état voulu (relu AVANT d'agir) : aucun geste.
    #[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
    pub fn deja_fait(raison: impl Into<String>) -> Self {
        Tentative::base(Livraison::NonEnvoye, Effet::DejaFait, raison.into())
    }

    /// Refus (rien n'est parti) : l'échelle s'arrête.
    #[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
    pub fn refus(code: Code, raison: impl Into<String>) -> Self {
        let mut t = Tentative::base(Livraison::NonEnvoye, Effet::Refuse, raison.into());
        t.code_refus = Some(code);
        t
    }

    #[allow(dead_code)] // interface posée par le socle, utilisée par les modules (docs/INTERFACES.md)
    pub fn avec_preuve(mut self, quoi: &str, detail: impl Into<String>) -> Self {
        self.preuves.push(Preuve::new(quoi, detail));
        self
    }
}

/// Un refus de garde-fou : arrête toute l'échelle, n'est JAMAIS contourné par le barreau suivant.
#[derive(Clone, Debug, PartialEq)]
pub struct Refus {
    pub code: Code,
    pub message: String,
    pub suite: Option<String>,
}

/// Un barreau de perception (P1 à P4) : trouver la cible.
pub trait Percevoir: Send + Sync {
    fn barreau(&self) -> Barreau;
    /// Les candidats pour une cible `Texte` (ou `Ref` pour `/trouver`), en respectant l'échéance.
    fn trouver<'a>(&'a self, cible: &'a Cible, echeance: Instant) -> Fut<'a, Trouvaille>;
}

/// Un barreau d'action (A1 à A5) : faire le geste sur un candidat.
pub trait Agir: Send + Sync {
    fn barreau(&self) -> Barreau;
    /// Un seul essai, borné par l'échéance. Rendre `NonEnvoye` seulement avec la PREUVE que rien n'est parti ;
    /// `SansEffetProbable` après envoi seulement après une relecture STABLE (`verifier::STABILITE`).
    fn faire<'a>(
        &'a self,
        geste: &'a Geste,
        cible: &'a Candidat,
        options: &'a Options,
        echeance: Instant,
    ) -> Fut<'a, Tentative>;
}

/// Les garde-fous, consultés avant tout geste puis avant CHAQUE barreau d'action (STOP relu à l'instant).
pub trait Garde: Send + Sync {
    fn controler<'a>(
        &'a self,
        requete: &'a Requete,
        candidat: Option<&'a Candidat>,
    ) -> Fut<'a, Result<(), Refus>>;

    /// La règle des fenêtres de l'utilisateur et `--dans` appliquées à une AUTRE fenêtre que celle de la cible (destination
    /// d'un glisser). Sans modèle (barreaux factices des tests), rien à juger.
    fn controler_fenetre<'a>(
        &'a self,
        _requete: &'a Requete,
        _candidat: &'a Candidat,
    ) -> Fut<'a, Result<(), Refus>> {
        Box::pin(async { Ok(()) })
    }

    /// Le geste est parti vers ce candidat (ou l'état voulu y est relu « déjà fait ») : ce qui en découle pour les
    /// gardes (la fenêtre de travail). Jamais appelé pour un geste refusé ou qui n'est pas parti.
    fn apres_geste(&self, _requete: &Requete, _candidat: &Candidat) {}
}

/// Résoudre ce qui ne passe pas par la perception : `eN` (le modèle), un point, la fenêtre de travail.
pub trait Resoudre: Send + Sync {
    fn par_ref<'a>(&'a self, id: &'a str) -> Fut<'a, Result<Candidat, String>>;
    fn au_point(&self, x: i32, y: i32) -> Fut<'_, Candidat>;
    fn fenetre_de_travail(&self) -> Fut<'_, Candidat>;

    /// Un champ visé par `remplir --secret` : sa clé est notée AVANT le premier barreau, quel que soit celui qui
    /// écrit (A1, A2 ou A3), pour que son texte ne soit plus jamais lu ni rendu (invariant I10).
    fn marquer_secret<'a>(&'a self, _cle: &'a str) -> Fut<'a, ()> {
        Box::pin(async {})
    }

    /// Le barreau qui cherche un `@"texte"` dans une zone visée EXPRÈS (`--zone barre|dock`, 01-conception § 2 ter) :
    /// il remplace P1-P4 pour ce geste — la barre et le dock ne se fouillent jamais par la fenêtre active.
    /// `None` : ce résolveur ne connaît pas les zones de l'écran.
    fn percepteur_de_zone(&self, _zone: ecran_commun::ZoneEcran) -> Option<Arc<dyn Percevoir>> {
        None
    }
}

/// Ce qu'on retient avant le geste pour juger après.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Photo {
    pub revision: u64,
    /// (wid, titre) des fenêtres présentes.
    pub fenetres: Vec<(u32, String)>,
    /// `--verifier "texte"` : ce qui le montrait DÉJÀ avant le geste (élément et contenu) — une occurrence d'avant
    /// ne prouve rien (relecture du 11/11 : un ancien « Enregistré le 10/11 » rendait « vérifié » un clic sans effet).
    pub attendu_deja: std::collections::HashSet<String>,
    /// La fenêtre de la cible : relue aussitôt après le geste, avant de conclure au calme.
    pub cible: Option<u32>,
}

/// Le jugement d'après le geste.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verification {
    pub preuves: Vec<Preuve>,
    pub apparus: Vec<Apparu>,
    /// Le texte de `--verifier` est-il visible ? `None` : pas demandé, ou pas su le dire.
    pub attendu_vu: Option<bool>,
    pub raison: String,
}

/// Relectures et attentes d'état (implémentation : `verifier.rs`).
pub trait Verifier: Send + Sync {
    fn avant<'a>(&'a self, cible: &'a Candidat, attendu: Option<&'a str>) -> Fut<'a, Photo>;
    fn apres<'a>(
        &'a self,
        photo: &'a Photo,
        attendu: Option<&'a str>,
        echeance: Instant,
    ) -> Fut<'a, Verification>;
}

/// Le dernier barreau (P5/A6) : passer la main à l'utilisateur. Rend la raison écrite dans le chemin.
pub trait Humain: Send + Sync {
    fn passer_la_main<'a>(&'a self, requete: &'a Requete, situation: &'a str) -> Fut<'a, String>;

    /// Une capture pour l'utilisateur quand aucun barreau image n'en a pris : la fenêtre `wid` (sinon l'active, sinon
    /// l'écran), publiée dans le dossier d'état. Rend son chemin, ou pourquoi il n'y en a pas.
    fn capturer<'a>(&'a self, _wid: Option<u32>, _echeance: Instant) -> Fut<'a, Result<String, String>> {
        Box::pin(async { Err("pas de capture possible ici".to_string()) })
    }

    /// Finitions (décision 3 du 12/11) : prévenir l'utilisateur APRÈS la capture, pour la joindre à la notification
    /// (`capture` : son chemin ; `wid` : la fenêtre capturée, sinon l'active). Par défaut : [`Self::passer_la_main`].
    fn prevenir<'a>(
        &'a self,
        requete: &'a Requete,
        situation: &'a str,
        _capture: Option<&'a str>,
        _wid: Option<u32>,
    ) -> Fut<'a, String> {
        self.passer_la_main(requete, situation)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Jeton : une demande mise en file (vers le lecteur AT-SPI, une page DevTools…) n'est exécutée que si l'appelant
// l'attend encore ; un appelant qui renonce sait si elle avait démarré (peut-être partie) ou non (rien n'est parti).

const EN_FILE: u8 = 0;
const DEMARRE: u8 = 1;
const ANNULE: u8 = 2;

#[derive(Clone, Debug, Default)]
pub struct Jeton(Arc<AtomicU8>);

impl Jeton {
    pub fn nouveau() -> Self {
        Jeton(Arc::new(AtomicU8::new(EN_FILE)))
    }

    /// Côté exécutant, juste avant le geste : faux si l'appelant a renoncé — alors NE RIEN FAIRE.
    pub fn demarrer(&self) -> bool {
        self.0
            .compare_exchange(EN_FILE, DEMARRE, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Côté appelant, quand il renonce : vrai si rien n'avait démarré (donc rien ne partira).
    pub fn annuler(&self) -> bool {
        self.0
            .compare_exchange(EN_FILE, ANNULE, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn a_demarre(&self) -> bool {
        self.0.load(Ordering::SeqCst) == DEMARRE
    }
}

/// Annule le jeton si le futur qui le porte est abandonné (échéance de l'orchestrateur, client parti).
struct AnnulerSiAbandonne(Jeton);

impl Drop for AnnulerSiAbandonne {
    fn drop(&mut self) {
        let _ = self.0.annuler();
    }
}

/// Pourquoi une demande par canal n'a pas de réponse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attente {
    /// La demande avait démarré : son effet est inconnu (peut-être parti).
    pub demarre: bool,
    pub raison: String,
}

/// Envoie une demande dans un canal (celui du lecteur AT-SPI : point E1 de la carte 02 § 14.3) et attend sa réponse
/// jusqu'à l'échéance. La demande abandonnée (échéance, futur lâché) n'est jamais exécutée si elle n'a pas démarré.
pub async fn par_canal<D, T, F>(
    tx: &mpsc::Sender<D>,
    fabriquer: F,
    echeance: Instant,
) -> Result<T, Attente>
where
    F: FnOnce(Jeton, oneshot::Sender<T>) -> D,
{
    let jeton = Jeton::nouveau();
    let _garde = AnnulerSiAbandonne(jeton.clone());
    let (rtx, rrx) = oneshot::channel();
    let demande = fabriquer(jeton.clone(), rtx);
    match tokio::time::timeout_at(echeance, tx.send(demande)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            return Err(Attente {
                demarre: false,
                raison: "canal fermé (lecteur indisponible)".into(),
            })
        }
        Err(_) => {
            return Err(Attente {
                demarre: false,
                raison: "file pleine jusqu'à l'échéance".into(),
            })
        }
    }
    let echec = |raison: &str| {
        let demarre = !jeton.annuler() && jeton.a_demarre();
        Attente {
            demarre,
            raison: raison.to_string(),
        }
    };
    match tokio::time::timeout_at(echeance, rrx).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(_)) => Err(echec("demande abandonnée sans réponse")),
        Err(_) => Err(echec("pas de réponse avant l'échéance")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Les ressources du service, passées à chaque barreau (un module prend ce qu'il lui faut sans toucher à ce fichier).

#[derive(Clone)]
pub struct Ressources {
    pub partage: Partage,
    /// Le canal du lecteur AT-SPI (le même que les lectures : sérialisé avec elles).
    pub lecteur: mpsc::Sender<crate::arbre::Demande>,
    pub devtools: Arc<crate::devtools::Devtools>,
    pub diffusion: broadcast::Sender<Value>,
    pub milieu: &'static crate::milieu::Milieu,
}

/// La résolution par le modèle : `eN`, point, fenêtre active.
pub struct ResolveurModele {
    partage: Partage,
    /// Le milieu du service : il faut l'affichage pour lire les zones de l'écran.
    milieu: Option<&'static crate::milieu::Milieu>,
}

impl ResolveurModele {
    pub fn nouveau(partage: Partage) -> Self {
        ResolveurModele {
            partage,
            milieu: None,
        }
    }

    /// Avec le milieu du service : `--zone barre|dock` devient cherchable.
    pub fn avec_milieu(mut self, milieu: &'static crate::milieu::Milieu) -> Self {
        self.milieu = Some(milieu);
        self
    }
}

impl Resoudre for ResolveurModele {
    fn par_ref<'a>(&'a self, id: &'a str) -> Fut<'a, Result<Candidat, String>> {
        Box::pin(async move {
            let b = self.partage.read().await;
            let Some((f, e)) = b.trouver(id) else {
                return Err(format!("{id} inconnu du modèle"));
            };
            // Un élément de gnome-shell (barre du haut, dock) est une cible quand on le vise exprès par son eN,
            // lu dans `ecran regard --zone barre|dock` : le barreau physique ne le clique que dans sa zone.
            Ok(Candidat::depuis_element(e, f.wid, &f.titre, &f.app))
        })
    }

    fn percepteur_de_zone(&self, zone: ecran_commun::ZoneEcran) -> Option<Arc<dyn Percevoir>> {
        let milieu = self.milieu?;
        Some(Arc::new(crate::poste::zones::Percepteur {
            partage: self.partage.clone(),
            milieu,
            zone,
        }))
    }

    fn au_point(&self, x: i32, y: i32) -> Fut<'_, Candidat> {
        Box::pin(async move {
            let mut c = Candidat::vide();
            c.role = "point".into();
            c.nom = format!("({x}, {y})");
            c.boite = Some(Boite { x, y, w: 1, h: 1 });
            // Les fenêtres dont la boîte contient le point, de la plus haute à la plus basse (empilement de bas en
            // haut), avec ce que le MODÈLE croit de leur affichage.
            let dessous: Vec<(u32, String, String, bool)> = {
                let b = self.partage.read().await;
                b.empilement
                    .iter()
                    .rev()
                    .filter_map(|w| b.fenetres.get(w))
                    .filter(|f| {
                        f.boite_visible()
                            .is_some_and(|(bx, by, bl, bh)| x >= bx && x < bx + bl && y >= by && y < by + bh)
                    })
                    .map(|f| (f.wid, f.titre.clone(), f.app.clone(), f.visible != Some(false)))
                    .collect()
            };
            // Le modèle apprend avec un quart de seconde de retard qu'une fenêtre a quitté l'écran ou y est revenue
            // (changement de bureau, réduction) : juste après `ecran fenetre`, il tenait encore pour affichée la
            // fenêtre restée sur l'autre bureau, et pour cachée celle qu'on venait d'activer — le clic était refusé
            // « fenêtre non affichée » (contrat rejoué le 12/11). La première VRAIMENT affichée est donc relue sur
            // le serveur X ; sans réponse de sa part, le modèle fait foi.
            let selon_modele = dessous.iter().position(|d| d.3);
            let mut choix = selon_modele;
            if let Some(d) = self.milieu.and_then(|m| m.display.clone()).filter(|_| !dessous.is_empty()) {
                let wids: Vec<(u32, bool)> = dessous.iter().map(|d| (d.0, d.3)).collect();
                let lu = crate::pont::bureau::borne(std::time::Duration::from_millis(800), move || {
                    let cx = crate::entrees::ConnexionX::ouvrir(Some(&d))?;
                    Ok(wids
                        .iter()
                        .position(|(w, modele)| crate::x11::affichee(&cx, *w).unwrap_or(*modele)))
                })
                .await;
                if let Ok(i) = lu {
                    choix = i;
                }
            }
            if let Some((wid, titre, app, _)) = choix.and_then(|i| dessous.into_iter().nth(i)) {
                c.wid = Some(wid);
                c.fenetre = Some(titre);
                c.app = Some(app);
            }
            c
        })
    }

    fn marquer_secret<'a>(&'a self, cle: &'a str) -> Fut<'a, ()> {
        Box::pin(async move {
            if !cle.is_empty() {
                self.partage.write().await.secrets.insert(cle.to_string());
                // Gardée dans le dossier d'état : le champ reste masqué après un redémarrage du service.
                crate::finitions::secrets::retenir_au_service(cle);
            }
        })
    }

    fn fenetre_de_travail(&self) -> Fut<'_, Candidat> {
        Box::pin(async move {
            let b = self.partage.read().await;
            let mut c = Candidat::vide();
            c.role = "fenêtre".into();
            if let Some(f) = b.fenetre_active() {
                c.wid = Some(f.wid);
                c.fenetre = Some(f.titre.clone());
                c.app = Some(f.app.clone());
                c.nom = f.titre.clone();
                c.boite = f.boite_visible().map(|(x, y, w, h)| Boite { x, y, w, h });
            }
            c
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Une action est-elle en cours ? La boucle du lecteur AT-SPI (héritée de regard) fait l'OCR de secours d'une fenêtre
// muette et l'œil Qwen EN LIGNE : pendant une action, elle s'en abstient, pour que les demandes de l'action (P2, A1,
// revalidation d'A3) ne restent pas en file derrière 12 s d'OCR ou 45 s de Qwen (01-conception § 2 bis, point 2).

static ACTIONS_EN_COURS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Vrai pendant qu'une action (`/agir`) tient le tour du moteur.
pub fn action_en_cours() -> bool {
    ACTIONS_EN_COURS.load(Ordering::SeqCst) > 0
}

/// L'action qui tient le tour du moteur, décrite (relecture du 12/11, constats « commande tuée ») : l'agent, le
/// verbe, la cible, depuis quand — pour refuser un second geste au lieu de le mettre en file (le même clic partait
/// deux fois quand une commande tuée était rejouée), pour tenir le cadre et la vigie tant qu'elle vit (même après
/// `ecran stop`), et pour la montrer dans `regard`, `ecran etat` et `/sante`.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionDecrite {
    pub agent: String,
    pub verbe: String,
    pub cible: String,
    /// Une lecture (`lire`, `attendre`, lectures du navigateur) : jamais refusée, jamais une raison de tenir le cadre.
    pub lecture: bool,
    /// Le dossier d'état du service qui la mène (les tests d'un même processus ne se mélangent pas).
    pub dossier: std::path::PathBuf,
    pub depuis: std::time::Instant,
    numero: u64,
}

impl ActionDecrite {
    pub fn nouvelle(agent: &str, verbe: &str, cible: &str, lecture: bool, dossier: &std::path::Path) -> Self {
        ActionDecrite {
            agent: agent.to_string(),
            verbe: verbe.to_string(),
            cible: cible.to_string(),
            lecture,
            dossier: dossier.to_path_buf(),
            depuis: std::time::Instant::now(),
            numero: 0,
        }
    }

    /// « cliquer (520, 362) » / « navigateur aller ».
    pub fn geste(&self) -> String {
        if self.cible.is_empty() {
            self.verbe.clone()
        } else {
            format!("{} {}", self.verbe, self.cible)
        }
    }

    pub fn depuis_s(&self) -> f64 {
        self.depuis.elapsed().as_secs_f64()
    }

    /// La forme JSON de `/sante` et de `/poste`.
    pub fn json(&self) -> Value {
        json!({"agent": self.agent, "verbe": self.verbe, "cible": self.cible, "lecture": self.lecture,
               "depuis_s": (self.depuis_s() * 10.0).round() / 10.0})
    }

    /// Le refus d'un second geste pendant celui-ci : rien n'est parti.
    pub fn refus_second_geste(&self, verbe: &str) -> String {
        format!(
            "{verbe} : l'action précédente ({}, par « {} », depuis {:.0} s) est encore en cours — rien n'est parti",
            self.geste(),
            self.agent,
            self.depuis_s()
        )
    }
}

fn actions_decrites() -> &'static std::sync::Mutex<Vec<ActionDecrite>> {
    static A: std::sync::OnceLock<std::sync::Mutex<Vec<ActionDecrite>>> = std::sync::OnceLock::new();
    A.get_or_init(|| std::sync::Mutex::new(vec![]))
}

/// L'action en cours (la plus ancienne qui n'est pas une lecture, sinon la plus ancienne), pour ce dossier d'état.
pub fn action_courante(dossier: &std::path::Path) -> Option<ActionDecrite> {
    let v = actions_decrites().lock().unwrap_or_else(|e| e.into_inner());
    let de_ce_dossier = || v.iter().filter(|a| gardes::meme_dossier(&a.dossier, dossier));
    de_ce_dossier().find(|a| !a.lecture).or_else(|| de_ce_dossier().next()).cloned()
}

/// L'action en cours du service (son dossier d'état), s'il y a un milieu installé.
pub fn action_courante_du_service() -> Option<ActionDecrite> {
    action_courante(&crate::milieu::get()?.dossiers.etat)
}

/// Compte une action en cours le temps de sa vie (lâché à la fin, même sur abandon).
pub(crate) struct ActionEnCours(u64);

impl ActionEnCours {
    /// L'action, avec sa description (vue par `regard`, `etat`, le fil du poste).
    pub(crate) fn decrite(mut a: ActionDecrite) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let numero = N.fetch_add(1, Ordering::SeqCst);
        a.numero = numero;
        ACTIONS_EN_COURS.fetch_add(1, Ordering::SeqCst);
        actions_decrites().lock().unwrap_or_else(|e| e.into_inner()).push(a);
        ActionEnCours(numero)
    }
}

impl Drop for ActionEnCours {
    fn drop(&mut self) {
        let n = self.0;
        actions_decrites()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|a| a.numero != n);
        ACTIONS_EN_COURS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Au-delà, une cible vérifiée sur l'image AVANT l'attente du tour n'est plus tenue pour vérifiée.
pub const FRAICHEUR_VERIFIEE: Duration = Duration::from_millis(500);

/// Le temps laissé à une action qui finit pour lâcher le tour avant de juger qu'une autre « est en cours ».
const GRACE_DU_TOUR: Duration = Duration::from_millis(250);

/// Pourquoi le tour n'a pas été obtenu.
#[derive(Debug)]
pub enum TourRefuse {
    /// Un geste (pas une lecture) est en cours : un second geste est refusé AUSSITÔT, jamais mis en file.
    GesteEnCours(Box<ActionDecrite>),
    /// L'attente a dépassé son échéance (une lecture tenait le tour).
    Echeance,
}

// ---------------------------------------------------------------------------------------------------------------
// Le moteur : une action à la fois, un journal sans valeurs saisies.

const JOURNAL_MAX: usize = 300;

pub struct Moteur {
    pub echelle: echelle::Echelle,
    verrou: tokio::sync::Mutex<()>,
    journal: std::sync::Mutex<VecDeque<Value>>,
    dossiers: gardes::Dossiers,
    /// Le modèle, pour le titre de la fenêtre de la cible dans le journal (format de l'ancien outil).
    partage: Option<Partage>,
}

impl Moteur {
    /// Le moteur du service, avec tous ses barreaux.
    pub fn nouveau(r: &Ressources) -> Self {
        let atspi = Arc::new(atspi::BarreauAtspi::nouveau(r));
        let devtools = Arc::new(devtools::BarreauDevtools::nouveau(r));
        let echelle = echelle::Echelle {
            perception: vec![
                devtools.clone() as Arc<dyn Percevoir>,
                atspi.clone() as Arc<dyn Percevoir>,
                Arc::new(vision::Vision::nouveau(r, Barreau::P3Texte)),
                Arc::new(vision::Vision::nouveau(r, Barreau::P4Qwen)),
            ],
            actions: vec![
                atspi as Arc<dyn Agir>,
                devtools as Arc<dyn Agir>,
                Arc::new(physique::Physique::nouveau(r, Barreau::A3Physique)),
                Arc::new(physique::Physique::nouveau(r, Barreau::A4PhysiqueTexte)),
                Arc::new(physique::Physique::nouveau(r, Barreau::A5PhysiqueQwen)),
            ],
            garde: Arc::new(gardes::GardesFichiers::du_service(r)),
            resolveur: Arc::new(ResolveurModele::nouveau(r.partage.clone()).avec_milieu(r.milieu)),
            verificateur: Arc::new(verifier::Verificateur::nouveau(r)),
            humain: Arc::new(gardes::Utilisateur::avec_capture(r)),
            delai_defaut: echelle::DELAI_DEFAUT,
            delai_max: echelle::DELAI_MAX,
            grace: echelle::GRACE,
        };
        let mut m = Moteur::avec(echelle, r.milieu.dossiers.clone());
        m.partage = Some(r.partage.clone());
        m
    }

    pub fn avec(echelle: echelle::Echelle, dossiers: gardes::Dossiers) -> Self {
        Moteur {
            echelle,
            verrou: tokio::sync::Mutex::new(()),
            journal: std::sync::Mutex::new(VecDeque::new()),
            dossiers,
            partage: None,
        }
    }

    /// Le tour du moteur — une seule chose à la fois sur l'écran, `/fenetre`, `/bureau` et le navigateur compris —
    /// pour `lecture` (vrai : une lecture). Un GESTE qui trouve un autre geste en cours est refusé aussitôt (après une courte grâce, le temps qu'une action qui finit lâche le tour) : la commande qui
    /// l'avait lancé a pu être tuée (Échap, `timeout`) pendant que l'action détachée continuait, et rejouer le
    /// même geste le faisait partir deux fois (relecture du 12/11). Le verrou de la commande (`flock`) sérialise
    /// déjà les commandes vivantes : ici, le tour n'est disputé que par une action orpheline ou un appel direct.
    /// Une lecture, ou un geste derrière une lecture, attend son tour comme avant (au plus `attente`).
    pub async fn tour_pour(
        &self,
        lecture: bool,
        attente: Duration,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, TourRefuse> {
        if let Ok(g) = tokio::time::timeout(GRACE_DU_TOUR.min(attente), self.verrou.lock()).await {
            return Ok(g);
        }
        if !lecture {
            if let Some(a) = action_courante(&self.dossiers.etat).filter(|a| !a.lecture) {
                return Err(TourRefuse::GesteEnCours(Box::new(a)));
            }
        }
        match tokio::time::timeout(attente.saturating_sub(GRACE_DU_TOUR), self.verrou.lock()).await {
            Ok(g) => Ok(g),
            Err(_) => Err(TourRefuse::Echeance),
        }
    }

    /// Une action : contrôle du dossier d'état de l'appelant, une action à la fois, journal.
    #[cfg_attr(not(test), allow(dead_code))] // la route passe par `agir_verifie` ; les tests du moteur, par ici
    pub async fn agir(&self, req: Requete) -> Enveloppe {
        self.agir_verifie(req, None).await
    }

    /// Comme [`Moteur::agir`], pour une cible VÉRIFIÉE avant l'attente du tour (`verifiee_a` : une ancienne référence
    /// `tN`, ses pixels relus à cet instant) : si le tour s'est fait attendre plus de [`FRAICHEUR_VERIFIEE`], la
    /// vérification ne vaut plus pour l'écran d'après — rien ne part (relecture du 12/11 : le point brut était cliqué
    /// jusqu'à 15 s plus tard, sur une page qui avait pu changer).
    pub async fn agir_verifie(&self, req: Requete, verifiee_a: Option<std::time::Instant>) -> Enveloppe {
        let debut = tokio::time::Instant::now();
        if let Some(p) = &req.etat {
            if !gardes::meme_dossier(std::path::Path::new(p), &self.dossiers.etat) {
                let mut e = Enveloppe::usage(
                    req.geste.verbe(),
                    format!(
                        "dossier d'état de la commande ({p}) ≠ celui du service ({}) : rien n'est envoyé",
                        self.dossiers.etat.display()
                    ),
                );
                e.suite = Some(
                    "vérifie PILOTE_ETAT et PILOTE_REGARD_PORT : la commande vise un autre service"
                        .into(),
                );
                self.journaliser(&req, &e);
                return e;
            }
        }
        let attente = req
            .options
            .delai_max_s
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(Duration::from_secs_f64)
            .unwrap_or(self.echelle.delai_defaut)
            .min(self.echelle.delai_max);
        let lecture = req.geste.est_lecture();
        let _tour = match self.tour_pour(lecture, attente).await {
            Ok(g) => g,
            Err(refus) => {
                let mut e = Enveloppe::pour(req.geste.verbe());
                e.effet = Effet::SansEffetProbable;
                e.code_sortie = Code::Introuvable;
                match refus {
                    TourRefuse::GesteEnCours(a) => {
                        e.resume = a.refus_second_geste(req.geste.verbe());
                        e.suite = Some(
                            "ne rejoue pas : `ecran journal` dit son résultat dès qu'elle finit, puis relis l'écran (`ecran regard`)"
                                .into(),
                        );
                    }
                    TourRefuse::Echeance => {
                        e.resume = format!(
                            "{} : une autre action est en cours, rien n'est parti",
                            req.geste.verbe()
                        );
                        e.suite = Some("réessaie dans un instant".into());
                    }
                }
                self.journaliser(&req, &e);
                return e;
            }
        };
        if let Some(t) = verifiee_a.filter(|t| t.elapsed() > FRAICHEUR_VERIFIEE && !lecture) {
            let mut e = Enveloppe::pour(req.geste.verbe());
            e.effet = Effet::SansEffetProbable;
            e.code_sortie = Code::Introuvable;
            e.resume = format!(
                "{} : la cible a été vérifiée sur l'image il y a {} ms, avant d'attendre son tour — rien n'est parti",
                req.geste.verbe(),
                t.elapsed().as_millis()
            );
            e.suite = Some("relis l'écran (`ecran voir` ou `ecran regard`) puis vise la cible de nouveau".into());
            self.journaliser(&req, &e);
            return e;
        }
        let _en_cours = ActionEnCours::decrite(ActionDecrite::nouvelle(
            &req.lecteur,
            req.geste.verbe(),
            &req.cible.as_ref().map(|c| c.decrire()).unwrap_or_default(),
            lecture,
            &self.dossiers.etat,
        ));
        let e = self.echelle.executer_depuis(&req, debut).await;
        self.journaliser(&req, &e);
        e
    }

    /// `/trouver` : ce que chaque barreau de perception voit (lecture, permise sous STOP).
    pub async fn trouver(&self, cible: &Cible, delai: Duration) -> Value {
        self.echelle.trouver(cible, delai).await
    }

    /// Les dernières actions, les plus récentes à la fin.
    pub fn journal(&self, n: usize) -> Vec<Value> {
        let j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let debut = j.len().saturating_sub(n);
        j.iter().skip(debut).cloned().collect()
    }

    /// Une ligne de journal : JAMAIS une valeur saisie (seulement la longueur), jamais le corps de la requête.
    fn journaliser(&self, req: &Requete, e: &Enveloppe) {
        let maintenant = SystemTime::now();
        let mut args: Vec<String> = vec![];
        if let Some(c) = &req.cible {
            args.push(c.decrire());
        }
        if let Some(n) = req.geste.saisie().and_then(|s| s.longueur()) {
            args.push(format!("<{n} caractère(s)>"));
        }
        // Les touches ne sont pas des saisies : l'ancien outil les journalisait (`touche ctrl+s Return`).
        if let Geste::Touche { combos } = &req.geste {
            args.extend(combos.iter().cloned());
        }
        if let Some(d) = &req.options.dans {
            args.push(format!("--dans {d}"));
        }
        // Le titre de la fenêtre active, comme l'ancien outil (`commun.journaliser`) ; à défaut, le nom de la cible.
        let fenetre = self
            .partage
            .as_ref()
            .and_then(|p| p.try_read().ok())
            .and_then(|b| b.fenetre_active().map(|f| f.titre.clone()))
            .or_else(|| e.cible.as_ref().map(|c| c.nom.clone()));
        let entree = json!({
            "ts": gardes::horodatage_local(maintenant),
            "agent": req.lecteur,
            "commande": req.geste.verbe(),
            "args": args,
            "sortie": e.code_sortie.valeur(),
            "fenetre": fenetre,
            "livraison": e.livraison,
            "effet": e.effet,
            "chemin": e.chemin.iter().map(|s| format!("{}:{:?}", s.barreau.nom(), s.resultat)).collect::<Vec<_>>(),
            "duree_ms": e.duree_ms,
            "par": "ecran-service",
        });
        gardes::journaliser(&self.dossiers, &entree);
        let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        j.push_back(entree);
        while j.len() > JOURNAL_MAX {
            j.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jeton_annule_avant_demarrage_rien_ne_part() {
        let j = Jeton::nouveau();
        assert!(j.annuler(), "rien n'avait démarré");
        assert!(!j.demarrer(), "l'exécutant voit l'abandon et ne fait rien");
        let j = Jeton::nouveau();
        assert!(j.demarrer());
        assert!(!j.annuler(), "trop tard : peut-être parti");
        assert!(j.a_demarre());
    }

    #[tokio::test]
    async fn par_canal_abandonne_ne_s_execute_jamais() {
        // Un exécutant lent : la demande attend en file au-delà de l'échéance.
        let (tx, mut rx) = mpsc::channel::<(Jeton, oneshot::Sender<u8>)>(4);
        let echeance = Instant::now() + Duration::from_millis(50);
        let r = par_canal(&tx, |j, r| (j, r), echeance).await;
        let attente = r.expect_err("pas de réponse");
        assert!(!attente.demarre, "jamais démarrée : rien n'est parti");
        // L'exécutant se réveille : il voit que l'appelant a renoncé.
        let (jeton, _rep) = rx.recv().await.expect("en file");
        assert!(!jeton.demarrer(), "abandonnée : ne pas l'exécuter");
    }

    #[tokio::test]
    async fn par_canal_demarree_puis_trop_longue_est_peut_etre_partie() {
        let (tx, mut rx) = mpsc::channel::<(Jeton, oneshot::Sender<u8>)>(4);
        let executant = tokio::spawn(async move {
            let (jeton, rep) = rx.recv().await.expect("demande");
            assert!(jeton.demarrer());
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = rep.send(1);
        });
        let echeance = Instant::now() + Duration::from_millis(60);
        let attente = par_canal(&tx, |j, r| (j, r), echeance)
            .await
            .expect_err("trop long");
        assert!(attente.demarre, "démarrée : effet inconnu");
        let _ = executant.await;
    }

    #[tokio::test]
    async fn par_canal_repond() {
        let (tx, mut rx) = mpsc::channel::<(Jeton, oneshot::Sender<u8>)>(4);
        tokio::spawn(async move {
            if let Some((j, r)) = rx.recv().await {
                if j.demarrer() {
                    let _ = r.send(7);
                }
            }
        });
        let v = par_canal(&tx, |j, r| (j, r), Instant::now() + Duration::from_secs(2)).await;
        assert_eq!(v, Ok(7));
    }

    #[test]
    fn source_suivant_la_cle() {
        assert_eq!(
            source_de_cle(":1.42/org/a11y/atspi/accessible/123"),
            Barreau::P2Atspi
        );
        assert_eq!(
            source_de_cle("devtools|9340|p|c|f|l|r|12"),
            Barreau::P1Devtools
        );
        assert_eq!(source_de_cle("ocr|5|1|2|3|4|OK"), Barreau::P3Texte);
        assert_eq!(source_de_cle("qwen|5|0|1|2|OK"), Barreau::P4Qwen);
    }
}
