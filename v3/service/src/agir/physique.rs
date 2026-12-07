//! Barreaux physiques : A3 (vraie souris / vrai clavier sur une cible connue de l'arbre ou du DOM), A4 (sur une
//! cible lue sur l'image), A5 (sur le point de Qwen, avec témoin, UN seul essai).
//!
//! PROPRIÉTAIRE : module « physique » (avec `../x11.rs` et `../entrees.rs`). Voir `docs/INTERFACES.md` § physique.
//!
//! Tout passe par XTest (x11rb), EN PROCESSUS, sur une connexion X11 à part et sur `milieu.display` SEULEMENT
//! (jamais xdotool, jamais le presse-papiers). Déroulé d'une tentative :
//! 1. préalables sans rien envoyer : affichage, geste pris en charge, témoin (A5), usage unique (A4, A5), noms de
//!    touches et de modificateurs, fenêtre de la cible connue et affichée, `--dans` respecté ;
//! 2. la fenêtre de la cible est activée (EWMH `_NET_ACTIVE_WINDOW`) puis CONFIRMÉE active par relecture ;
//! 3. le point : pour une cible de l'arbre ou du DOM, revalidation par le service (`arbre::Demande::Cible`, carte 02
//!    § 10 : relecture fraîche, contenu inchangé, non recouverte, confirmée sous le point) qui donne la boîte fraîche ;
//!    pour une cible lue sur l'image (A4), le texte est relu sur une capture fraîche ; pour Qwen (A5), le témoin ;
//! 4. le point doit être sur l'écran, dans la boîte visible de la fenêtre (géométrie relue, marges CSD ôtées), dans
//!    la ZONE de sa cible (01-conception § 2 ter : une cible d'appli ne produit jamais un clic dans la barre du haut ni
//!    dans le dock), non recouvert (modèle, puis X11 : la fenêtre de premier niveau qui reçoit le point) ;
//! 5. le geste, dans une tâche bloquante : `souris` comparé au pointeur (l'utilisateur a-t-il bougé ?), `occupe` écrit pendant
//!    tout mouvement (rafraîchi toutes les 5 s), `en-cours` pendant une frappe, STOP relu entre deux pas d'un trajet et
//!    entre deux paquets de frappe ; boutons et touches TOUJOURS relâchés (même sur erreur ou abandon) ; à la fin
//!    `souris` (« x y ») puis `occupe` effacé — comme l'ancien `ecran.py` (`agir.__exit__`) ;
//! 6. ce qui peut être relu l'est (texte d'un champ, état d'une case) ; sinon « envoyé, non vérifié », dit tel quel.
//!
//! Livraison : rien d'envoyé → `NonEnvoye` (ou `refus(Stop)` si c'est un STOP) ; tout envoyé → `Envoye` ; interrompu
//! au milieu (STOP, échéance, fenêtre changée) → `Envoye` + `Partiel` avec le compte exact (« N caractères sur M ») ;
//! erreur X11 après un envoi → `PeutEtreEnvoye`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ecran_commun::{Barreau, Bouton, Cible, Code, Effet, Geste, ModeRemplir, Options, Sens};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::gardes::{self, Dossiers};
use super::{Agir, Boite, Candidat, Fut, Ressources, Tentative};
use crate::arbre::Demande;
use crate::entrees::{self, Clavier, Combo, ConnexionX, Emprunts, Frappe};
use crate::modele::{Element, SHELL, TITRE_SHELL};
use crate::x11::{self, Zone, Zones};

/// Écart (px) au-delà duquel un pointeur déplacé est celui de l'utilisateur (`commun.SEUIL`).
pub const SEUIL: i32 = 40;
/// `occupe` meurt à 30 s chez l'ancien cadre : on le réécrit au moins toutes les 5 s (§ 2 bis point 3).
const RAFRAICHIR_OCCUPE: Duration = Duration::from_secs(5);
/// Un clic : appui tenu, puis écart entre deux clics d'un double / triple (cadence totale < 300 ms).
const APPUI: Duration = Duration::from_millis(30);
const ENTRE_CLICS: Duration = Duration::from_millis(70);
/// Molette : écart entre deux crans (xdotool `--delay 40`).
const ENTRE_CRANS: Duration = Duration::from_millis(40);
/// Glisser : ~20 pas de 30 ms, pause avant le relâchement.
const PAS_GLISSER: u32 = 20;
const DUREE_PAS_GLISSER: Duration = Duration::from_millis(30);
/// Trajet `--lent` : 80 pas de 25 ms (~2 s), accélération et décélération continues (comme `bouger_souris_lent`).
const PAS_LENT: u32 = 80;
const DUREE_PAS_LENT: Duration = Duration::from_millis(25);
/// Frappe : paquets de caractères synchronisés avec le serveur, STOP relu entre deux paquets.
const PAQUET: usize = 8;
const ENTRE_PAQUETS: Duration = Duration::from_millis(6);
/// Entre deux combinaisons de `touche` (xdotool `--delay 60`).
const ENTRE_COMBOS: Duration = Duration::from_millis(60);
/// Accusé `_NET_WM_PING` attendu au plus ; sans accusé possible, attente fixe.
const ACCUSE: Duration = Duration::from_millis(1000);
const SANS_ACCUSE: Duration = Duration::from_millis(300);
/// Fichier où sont notés les keycodes prêtés pendant une frappe (rendus après un arrêt brutal).
pub const FICHIER_EMPRUNTS: &str = "emprunts-clavier";

pub struct Physique {
    barreau: Barreau,
    /// L'affichage du service (jamais un autre) et le dossier d'état (`occupe`, `souris`, `en-cours`, `stop`).
    pub milieu: &'static crate::milieu::Milieu,
    pub partage: crate::Partage,
    /// Le canal du lecteur AT-SPI : revalidation d'une cible de l'arbre, relecture d'un champ.
    lecteur: mpsc::Sender<Demande>,
}

impl Physique {
    /// `barreau` : A3Physique, A4PhysiqueTexte ou A5PhysiqueQwen.
    pub fn nouveau(r: &Ressources, barreau: Barreau) -> Self {
        Physique {
            barreau,
            milieu: r.milieu,
            partage: r.partage.clone(),
            lecteur: r.lecteur.clone(),
        }
    }
}

impl Agir for Physique {
    fn barreau(&self) -> Barreau {
        self.barreau
    }

    /// A3/A4/A5. Fenêtre non activable, cible recouverte ou hors zone : `NonEnvoye` (avant tout geste) ; interrompu
    /// au milieu (STOP, échéance) : `Partiel` avec le compte ; erreur après envoi : `PeutEtreEnvoye`.
    fn faire<'a>(
        &'a self,
        geste: &'a Geste,
        cible: &'a Candidat,
        options: &'a Options,
        echeance: Instant,
    ) -> Fut<'a, Tentative> {
        Box::pin(async move {
            let annule = Arc::new(AtomicBool::new(false));
            let _signal = SignalerAbandon(annule.clone());
            match self.essai(geste, cible, options, echeance, annule).await {
                Ok(t) | Err(t) => t,
            }
        })
    }
}

/// Lâché (futur abandonné par l'orchestrateur, ou fin normale) : la tâche bloquante s'arrête au prochain contrôle.
struct SignalerAbandon(Arc<AtomicBool>);

impl Drop for SignalerAbandon {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ce que la tâche bloquante exécute, tout résolu d'avance (points écran, fenêtre, texte).

/// Pas de `Debug` : l'opération porte le texte à taper (S5).
#[derive(Clone)]
enum Operation {
    Cliquer {
        point: (i32, i32),
        bouton: u8,
        nombre: u8,
    },
    Survoler {
        point: (i32, i32),
    },
    Defiler {
        point: (i32, i32),
        bouton: u8,
        crans: u32,
    },
    Glisser {
        de: (i32, i32),
        vers: (i32, i32),
        /// La fenêtre qui doit recevoir le point d'arrivée (modèle) : vérifiée par X11 avant l'appui et avant le
        /// relâchement.
        vers_wid: Option<u32>,
    },
    /// Clic de mise au point facultatif, combinaisons préalables (`ctrl+a`…), puis le texte.
    Taper {
        clic: Option<(i32, i32)>,
        avant: Vec<Combo>,
        texte: String,
    },
    Touches {
        combos: Vec<Combo>,
    },
}

struct Travail {
    dossiers: Dossiers,
    wid: Option<u32>,
    /// Les touches vont à gnome-shell (aucune fenêtre d'appli active) : avant chacune, aucune fenêtre active et le
    /// focus X hors de toute fenêtre cliente, relus sur le serveur X.
    shell: bool,
    titre: String,
    op: Operation,
    /// Modificateurs tenus pendant le geste (`--avec`), en keysyms.
    avec: Vec<u32>,
    lent: bool,
    limite: std::time::Instant,
    annule: Arc<AtomicBool>,
}

/// Le compte rendu de la tâche bloquante.
#[derive(Debug, Default)]
struct Compte {
    /// Quelque chose du geste lui-même est parti (bouton, touche, cran, ou le pointeur pour `survoler`).
    envoye: bool,
    /// Tout le geste est parti.
    complet: bool,
    /// Erreur X11 après un envoi : on ne sait pas.
    incertain: bool,
    /// Arrêt sur STOP (ou souris de l'utilisateur) : la raison.
    stop: Option<String>,
    raison: String,
    preuves: Vec<(String, String)>,
    /// Frappe : (caractères envoyés, caractères demandés).
    caracteres: Option<(usize, usize)>,
    /// Dernière position du pointeur posée par nous.
    position: Option<(i32, i32)>,
}

fn tentative_de(c: Compte) -> Tentative {
    let mut t = if c.incertain {
        Tentative::peut_etre(c.raison)
    } else if !c.envoye {
        match &c.stop {
            Some(_) => Tentative::refus(Code::Stop, c.raison),
            None => Tentative::non_envoye(c.raison),
        }
    } else if c.complet {
        Tentative::envoye(Effet::EnvoyeNonVerifie, c.raison)
    } else {
        Tentative::envoye(Effet::Partiel, c.raison)
    };
    for (q, d) in c.preuves {
        t = t.avec_preuve(&q, d);
    }
    t
}

fn ne(raison: impl Into<String>) -> Tentative {
    Tentative::non_envoye(raison)
}

fn bouton_x(b: Bouton) -> u8 {
    match b {
        Bouton::Gauche => 1,
        Bouton::Milieu => 2,
        Bouton::Droit => 3,
    }
}

fn nom_bouton(b: u8) -> &'static str {
    match b {
        1 => "gauche",
        2 => "milieu",
        3 => "droit",
        4 => "molette haut",
        5 => "molette bas",
        6 => "molette gauche",
        _ => "molette droite",
    }
}

/// Exécute `f` dans le réservoir bloquant de tokio, borné par l'échéance. `None` : pas de réponse à temps.
async fn bloquant<T: Send + 'static>(
    echeance: Instant,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let h = tokio::task::spawn_blocking(f);
    match tokio::time::timeout_at(echeance + Duration::from_millis(200), h).await {
        Ok(Ok(v)) => Some(v),
        _ => None,
    }
}

impl Physique {
    #[allow(clippy::too_many_lines)]
    async fn essai(
        &self,
        geste: &Geste,
        cible: &Candidat,
        options: &Options,
        echeance: Instant,
        annule: Arc<AtomicBool>,
    ) -> Result<Tentative, Tentative> {
        let verbe = geste.verbe();
        // 1. Préalables : rien n'est envoyé.
        let display = self
            .milieu
            .display
            .clone()
            .ok_or_else(|| ne("pas d'affichage X11 (DISPLAY absent) : rien n'est parti"))?;
        match geste {
            Geste::Lire | Geste::Attendre { .. } => {
                return Err(ne("lecture : pas un geste de souris ni de clavier"))
            }
            Geste::Choisir { .. } | Geste::Regler { .. } | Geste::Montrer => {
                return Err(ne(format!(
                    "{verbe} : pas encore de chemin souris/clavier (AT-SPI ou DevTools d'abord)"
                )))
            }
            _ => {}
        }
        // Finitions : `taper --coller` = presse-papiers chargé et relu, puis ctrl+v du vrai clavier — A3 seulement.
        if options.coller
            && !(self.barreau == Barreau::A3Physique && matches!(geste, Geste::Taper { .. }))
        {
            return Err(ne(
                "--coller : seulement `taper`, par le presse-papiers et le vrai clavier (A3)",
            ));
        }
        // L'usage unique d'une cible lue sur l'image porte sur le RELEVÉ (la capture liée, consommée une fois par
        // `releve_lie`), pas sur sa position : un second clic légitime sur le même bouton, après une relecture
        // fraîche, n'est pas refusé (relecture du 11/11).
        if matches!(
            self.barreau,
            Barreau::A4PhysiqueTexte | Barreau::A5PhysiqueQwen
        ) {
            if self.barreau == Barreau::A5PhysiqueQwen
                && cible
                    .temoin
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
            {
                return Err(ne(
                    "point de Qwen sans témoin d'une autre source : aucun clic (règle A5)",
                ));
            }
            // Une cible lue sur l'image n'est pas PROUVÉE être un champ : cliquer un libellé ne donne pas le focus,
            // et la frappe partirait dans le champ qui l'avait (relecture du 11/11).
            if matches!(geste, Geste::Taper { .. } | Geste::Remplir { .. }) {
                return Err(ne(format!(
                    "{verbe} sur une cible lue sur l'image : rien ne prouve que c'est un champ (rien n'est tapé) — clique le champ, puis `taper` sans cible dans la fenêtre de travail"
                )));
            }
        }
        let avec = entrees::modificateurs_de(&options.avec)
            .map_err(|e| Tentative::refus(Code::Usage, e))?;
        let combos: Vec<Combo> = match geste {
            Geste::Touche { combos } => {
                if combos.is_empty() {
                    return Err(Tentative::refus(Code::Usage, "aucune touche donnée"));
                }
                combos
                    .iter()
                    .map(|c| entrees::analyser_combo(c))
                    .collect::<Result<_, _>>()
                    .map_err(|e| Tentative::refus(Code::Usage, e))?
            }
            _ => vec![],
        };
        let puis = match &options.puis {
            Some(p) => {
                Some(entrees::analyser_combo(p).map_err(|e| Tentative::refus(Code::Usage, e))?)
            }
            None => None,
        };

        // La fenêtre de la cible.
        let fenetre_de_travail = cible.source.is_none() && cible.role == "fenêtre";
        let point_seul = cible.source.is_none() && cible.role == "point";
        // Un élément de gnome-shell (barre du haut, dock) : visé exprès (eN de `regard --zone`, @"…" --zone).
        let cible_shell = cible.wid == Some(SHELL) && !point_seul && !fenetre_de_travail;
        // Le clavier à gnome-shell : aucune fenêtre d'appli active (un menu ouvert depuis la barre ou le dock le
        // tient). Seule Échap y part, pour le refermer : ni texte, ni raccourci, ni Entrée, Tab ou flèches, qui
        // choisiraient une entrée du menu (« Quitter N fenêtres » d'une icône du dock, Éteindre…) ; la garde a exigé
        // (sans `--dans`) qu'un clic visé exprès dans la barre ou le dock ait fait du shell la fenêtre de travail.
        let clavier_shell = fenetre_de_travail && cible.wid == Some(SHELL);
        let mut wid = cible.wid.filter(|w| *w != SHELL);
        let mut titre = cible.fenetre.clone().unwrap_or_default();
        if clavier_shell {
            let Geste::Touche { combos: noms } = geste else {
                return Err(Tentative::refus(
                    Code::Usage,
                    format!(
                        "{verbe} : aucune fenêtre d'appli n'a le clavier (« {TITRE_SHELL} ») — aucun texte n'y est tapé, rien n'est parti"
                    ),
                ));
            };
            if let Err(r) = gardes::refus_hors_echap(noms) {
                return Err(Tentative::refus(r.code, r.message));
            }
            if !avec.is_empty() {
                return Err(Tentative::refus(
                    Code::Usage,
                    "--avec vers la barre du haut ou le dock : seule Échap y va, sans modificateur — rien n'est parti",
                ));
            }
        } else if wid.is_none()
            && (fenetre_de_travail || matches!(geste, Geste::Taper { .. } | Geste::Touche { .. }))
        {
            return Err(ne("aucune fenêtre de travail active : rien n'est parti"));
        }
        if wid.is_none() && !point_seul && !cible_shell && !clavier_shell {
            return Err(ne("cible sans fenêtre connue : rien n'est parti"));
        }

        if cible_shell
            && !matches!(
                geste,
                Geste::Cliquer { .. } | Geste::Survoler | Geste::Defiler { .. }
            )
        {
            return Err(ne(format!(
                "{verbe} sur un élément de la barre ou du dock : seulement cliquer, survoler, défiler"
            )));
        }
        if let Some(w) = wid {
            let b = self.partage.read().await;
            match b.fenetres.get(&w) {
                None => return Err(ne(format!("fenêtre {w:#x} disparue du modèle : rien n'est parti"))),
                // « Non affichée » se juge plus bas, sur le serveur X à l'instant : le modèle a jusqu'à 250 ms de
                // retard, et un changement de bureau vient peut-être d'avoir lieu (bureau du pilote).
                Some(f) => titre = f.titre.clone(),
            }
        }
        if let Some(d) = options
            .dans
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            if !titre.to_lowercase().contains(&d.to_lowercase()) {
                return Err(ne(format!(
                    "la fenêtre de la cible « {titre} » n'est pas « {d} » (--dans) : rien n'est parti"
                )));
            }
        }

        // 2. Connexion à part et activation confirmée.
        let x = {
            let d = display.clone();
            let lim = echeance.into_std();
            bloquant(echeance, move || {
                let x = ConnexionX::ouvrir(Some(&d))?;
                x.borner(Some(lim + Duration::from_millis(150)));
                Ok::<_, String>(Arc::new(x))
            })
            .await
            .ok_or_else(|| ne("X11 : pas de connexion avant l'échéance"))?
            .map_err(|e| ne(format!("{e} : rien n'est parti")))?
        };
        let mut preuves: Vec<(String, String)> = vec![];
        // Un point visé EXPRÈS dans la barre ou le dock (`X Y --zone barre|dock`) vise le shell, pas la fenêtre que le
        // modèle voit dessous : la fenêtre de bureau de DING (« Desktop Icons 1 ») couvre tout l'écran, et l'activer
        // avant le clic déplaçait le focus, ou échouait et rien ne partait (banc du 03/12, vrai gnome-shell). Elle ne
        // reste la cible qu'en plein écran : elle couvre alors la barre et le dock (règle des zones inchangée).
        if point_seul && options.zone.is_some() {
            if let Some(w) = wid {
                let xx = x.clone();
                let plein = bloquant(echeance, move || x11::plein_ecran(&xx, w))
                    .await
                    .and_then(Result::ok)
                    .unwrap_or(true);
                if !plein {
                    preuves.push((
                        "zone visée".into(),
                        format!("« {titre} », sous le point, n'est ni activée ni visée : la zone est au-dessus d'elle"),
                    ));
                    wid = None;
                    titre = TITRE_SHELL.to_string();
                }
            }
        }
        // Une fenêtre réduite ou sur un AUTRE BUREAU n'est jamais atteinte au pointeur ni au clavier (01-conception
        // § 2 ter : le geste physique reste sur le bureau affiché) : l'activer ferait changer de bureau sous les yeux
        // de l'utilisateur. Refus net, avec la suite — pas une descente vers l'utilisateur.
        let mut plein_ecran = false;
        if let Some(w) = wid {
            let xx = x.clone();
            let (affichee, plein) = bloquant(echeance, move || {
                Ok::<_, String>((
                    x11::affichee(&xx, w)?,
                    x11::plein_ecran(&xx, w).unwrap_or(false),
                ))
            })
            .await
            .ok_or_else(|| ne("fenêtre : pas de réponse du serveur X avant l'échéance"))?
            .map_err(|e| ne(format!("{e} : rien n'est parti")))?;
            if !affichee {
                return Err(Tentative::refus(
                    Code::Introuvable,
                    format!(
                        "fenêtre « {titre} » non affichée (réduite ou sur un autre bureau) : rien n'est parti — `ecran fenetre \"{}\"` l'affiche (et change de bureau s'il le faut)",
                        titre.chars().take(40).collect::<String>()
                    ),
                ));
            }
            plein_ecran = plein;
        }
        if let Some(w) = wid {
            let xx = x.clone();
            let lim = echeance.into_std();
            let a = bloquant(echeance, move || x11::activer_et_confirmer(&xx, w, lim))
                .await
                .ok_or_else(|| ne("activation : pas de réponse avant l'échéance"))?
                .map_err(|e| {
                    ne(format!(
                        "fenêtre « {titre} » non activée ({e}) : rien n'est parti"
                    ))
                })?;
            preuves.push((
                "fenêtre".into(),
                if a.deja_active {
                    format!("« {} » déjà active", a.titre)
                } else {
                    format!(
                        "« {} » activée et confirmée en {} ms ({} demande(s) _NET_ACTIVE_WINDOW)",
                        a.titre, a.duree_ms, a.demandes
                    )
                },
            ));
        }

        // 3. Les points du geste.
        let besoin_point = match geste {
            Geste::Taper { .. } => !fenetre_de_travail,
            Geste::Touche { .. } => false,
            _ => true,
        };
        let mut element_frais: Option<Value> = None;
        let point = if besoin_point {
            let (p, e) = self
                .point_de(
                    geste,
                    cible,
                    &display,
                    wid,
                    fenetre_de_travail,
                    &x,
                    echeance,
                    &mut preuves,
                )
                .await?;
            element_frais = e;
            Some(p)
        } else {
            None
        };
        let id_relu = element_frais
            .as_ref()
            .and_then(|e| e.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| cible.id.clone());
        // Finitions (défaut 3 de l'essai réel) : sans cible, `taper` relit le champ qui a le FOCUS dans la fenêtre de
        // travail, quand l'arbre le donne (AT-SPI, DevTools) — `champ_au_focus` porte alors son nom.
        let (id_relu, champ_au_focus) = match (id_relu, wid) {
            (None, Some(w)) if fenetre_de_travail && matches!(geste, Geste::Taper { .. }) => {
                let b = self.partage.read().await;
                // Le focus annoncé est un bouton, une case, un lien… : une frappe l'ACTIONNERAIT (l'espace valide un
                // formulaire) — rien ne part (relecture du 12/11).
                if let Some((nom, role)) = crate::finitions::relecture::focus_actionnable(&b, w) {
                    return Err(Tentative::refus(
                        Code::Introuvable,
                        format!(
                            "le focus est sur « {nom} » ({role}), pas sur un champ : une frappe l'actionnerait, rien n'est tapé \
                             — vise le champ : `ecran remplir eN \"…\"` ou `ecran taper \"…\" --dans @\"champ\"`"
                        ),
                    ));
                }
                match crate::finitions::relecture::champ_au_focus(&b, w) {
                    Some((id, nom)) => (Some(id), Some(nom)),
                    None => (None, None),
                }
            }
            (id, _) => (id, None),
        };

        // Vérifications du point : écran, fenêtre, zone, recouvrement (modèle).
        let zones = self.zones_avec(&x, echeance).await;
        // La zone de la cible : celle de sa fenêtre (centre de sa boîte visible) ; un dock client (plank…) est dans
        // le dock, une appli dans la zone de travail ; un élément de gnome-shell dans la barre ou le dock.
        let zone_fenetre = match (wid, &zones) {
            (Some(w), Some(z)) => {
                let b = self.partage.read().await;
                b.fenetres
                    .get(&w)
                    .and_then(|f| f.boite_visible())
                    .map(|(fx, fy, fl, fh)| z.zone_de(fx + fl / 2, fy + fh / 2))
            }
            _ => None,
        };
        // Un point hors de la zone de sa cible est un REFUS de garde-fou (01-conception § 2 ter : « ce qui supprime
        // les clics égarés ») : rien n'est parti, l'échelle s'arrête là et ne dérange pas l'utilisateur — c'est à l'agent de
        // viser autrement.
        let refus_zone = |raison: String| Tentative::refus(Code::Introuvable, raison);
        let verifier_point = |p: (i32, i32), quoi: &str| -> Result<(), Tentative> {
            let (px, py) = p;
            if px < 0 || py < 0 || px >= x.largeur || py >= x.hauteur {
                return Err(ne(format!(
                    "{quoi} ({px}, {py}) hors de l'écran {}×{} : rien n'est parti",
                    x.largeur, x.hauteur
                )));
            }
            if let Some(z) = &zones {
                let zone = z.zone_de(px, py);
                // Le mot de `--zone` pour la zone où tombe le point (la marge de la bande du dock : le dock).
                let mot = if zone == Zone::Barre { "barre" } else { "dock" };
                if let Some(v) = options.zone {
                    // Visée EXPRÈS (`--zone barre|dock`) : le point doit tomber dans cette zone-là, et nulle part
                    // ailleurs.
                    let attendue = match v {
                        ecran_commun::ZoneEcran::Barre => Zone::Barre,
                        ecran_commun::ZoneEcran::Dock => Zone::Dock,
                    };
                    if zone != attendue {
                        return Err(refus_zone(format!(
                            "{quoi} ({px}, {py}) tombe dans la zone « {} », pas dans {} (--zone {}) : rien n'est parti",
                            zone.nom(),
                            v.nom(),
                            v.mot()
                        )));
                    }
                } else if plein_ecran {
                    // Une fenêtre en plein écran couvre la barre et le dock, que le bureau cache : tout l'écran
                    // est à elle (la fenêtre qui reçoit le point reste contrôlée sur le serveur X, plus bas).
                } else if cible_shell {
                    if !matches!(zone, Zone::Barre | Zone::Dock) {
                        return Err(refus_zone(format!(
                            "{quoi} ({px}, {py}) tombe dans la zone « {} », la cible est un élément de la barre ou du dock : rien n'est parti",
                            zone.nom()
                        )));
                    }
                } else if let Some(zf) =
                    zone_fenetre.filter(|zf| *zf != Zone::Travail && *zf != Zone::Hors)
                {
                    if zone != zf {
                        return Err(refus_zone(format!(
                            "{quoi} ({px}, {py}) tombe dans la zone « {} », la fenêtre de la cible est dans la zone « {} » : rien n'est parti",
                            zone.nom(),
                            zf.nom()
                        )));
                    }
                } else if zone != Zone::Travail {
                    let pourquoi = if wid.is_some() {
                        format!(
                            "la cible est dans la zone de travail (sa fenêtre dépasse dessous ?) — fais-la défiler ou déplace-la ; cette zone ne se touche que visée exprès (`--zone {mot}`)"
                        )
                    } else {
                        format!(
                            "un point brut n'y est jamais cliqué : vise-le exprès (`ecran regard --zone {mot}` puis eN, ou `--zone {mot}`)"
                        )
                    };
                    return Err(refus_zone(format!(
                        "{quoi} ({px}, {py}) tombe dans la zone « {} », {pourquoi} : rien n'est parti",
                        zone.nom()
                    )));
                }
            }
            Ok(())
        };
        if let Some(p) = point {
            verifier_point(p, "le point")?;
            // Un point brut sous lequel le modèle ne connaît aucune fenêtre (zones déjà jugées) : ni la règle des
            // fenêtres de l'utilisateur ni le contrôle X11 de la fenêtre qui reçoit le clic ne pourraient s'appliquer.
            if point_seul && wid.is_none() && options.zone.is_none() {
                return Err(ne(format!(
                    "aucune fenêtre connue du modèle sous ({}, {}) (modèle en retard, bureau vide ?) : rien n'est parti — relis l'écran (`ecran regard`)",
                    p.0, p.1
                )));
            }
            if let Some(w) = wid {
                self.dans_la_fenetre(&x, w, &titre, p, echeance).await?;
            }
            if let Some(z) = &zones {
                let zone = z.zone_de(p.0, p.1);
                preuves.push((
                    "zone".into(),
                    format!("({}, {}) : {}", p.0, p.1, zone.nom()),
                ));
                // Le cadre de la barre ou du dock s'allume : l'agent y agit (01-conception § 2 ter, point 4).
                crate::poste::zones::signaler(zone);
            }
        }

        // 4. L'opération.
        let op = match geste {
            Geste::Cliquer { bouton, nombre } => Operation::Cliquer {
                point: point.unwrap_or_default(),
                bouton: bouton_x(*bouton),
                nombre: (*nombre).clamp(1, 3),
            },
            Geste::Survoler => Operation::Survoler {
                point: point.unwrap_or_default(),
            },
            Geste::Defiler { sens, quantite } => Operation::Defiler {
                point: point.unwrap_or_default(),
                bouton: match sens {
                    Sens::Haut => 4,
                    Sens::Bas => 5,
                    Sens::Gauche => 6,
                    Sens::Droite => 7,
                },
                crans: (*quantite).clamp(1, 50),
            },
            Geste::Glisser { vers } => {
                let (v, vers_wid) = self.destination(vers).await?;
                verifier_point(v, "la destination")?;
                let Some(vw) = vers_wid else {
                    return Err(ne(format!(
                        "aucune fenêtre connue du modèle sous la destination ({}, {}) : rien n'est parti",
                        v.0, v.1
                    )));
                };
                if vw != SHELL {
                    // Destination non recouverte dans le modèle (la règle des fenêtres de l'utilisateur est jugée par l'échelle).
                    let b = self.partage.read().await;
                    if let Some(autre) = b.recouvert(vw, v.0, v.1) {
                        return Err(ne(format!(
                            "la destination ({}, {}) est recouverte par « {} » : rien n'est parti",
                            v.0, v.1, autre.titre
                        )));
                    }
                }
                Operation::Glisser {
                    de: point.unwrap_or_default(),
                    vers: v,
                    vers_wid: Some(vw),
                }
            }
            Geste::Taper { texte } => {
                let t = texte
                    .texte()
                    .ok_or_else(|| Tentative::refus(Code::Usage, "texte de --stdin non lu"))?;
                if point.is_some() && !cible_editable(cible, element_frais.as_ref()) {
                    return Err(ne(format!(
                        "« {} » ({}) n'est pas un champ de saisie : rien n'est cliqué ni tapé",
                        cible.nom, cible.role
                    )));
                }
                // Dans un champ, `taper` AJOUTE À LA FIN (même sens qu'A1 et A2) : ctrl+End après le clic de mise au
                // point, jamais au point du clic (au milieu d'un texte long).
                let avant = if point.is_some() {
                    vec![touche_nommee("ctrl+End")?]
                } else {
                    vec![]
                };
                // Finitions : `--coller` — le texte ne se frappe pas ; ctrl+v part une fois le presse-papiers chargé.
                let (avant, texte) = if options.coller {
                    let mut a = avant;
                    a.push(touche_nommee("ctrl+v")?);
                    (a, String::new())
                } else {
                    (avant, t.to_string())
                };
                Operation::Taper {
                    clic: point,
                    avant,
                    texte,
                }
            }
            Geste::Touche { .. } => Operation::Touches {
                combos: combos.clone(),
            },
            Geste::Cocher | Geste::Decocher => {
                let voulu = matches!(geste, Geste::Cocher);
                let etats = etats_de(element_frais.as_ref()).unwrap_or_else(|| cible.etats.clone());
                let role = element_frais
                    .as_ref()
                    .and_then(|e| e.get("role"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&cible.role)
                    .to_string();
                if !voulu && role == "radio" {
                    return Err(Tentative::refus(
                        Code::Usage,
                        "un bouton radio ne se décoche pas : coche l'autre option",
                    ));
                }
                if !matches!(
                    role.as_str(),
                    "case" | "radio" | "interrupteur" | "menu" | "bouton"
                ) {
                    return Err(Tentative::refus(
                        Code::Usage,
                        format!("« {} » est un(e) {role}, pas une case à cocher", cible.nom),
                    ));
                }
                let coche = etats.iter().any(|s| s == "coché");
                if coche == voulu {
                    return Ok(Tentative::deja_fait(if voulu {
                        "relu coché avant d'agir"
                    } else {
                        "relu décoché avant d'agir"
                    })
                    .avec_preuve("relu", "état avant le geste : déjà celui demandé"));
                }
                Operation::Cliquer {
                    point: point.unwrap_or_default(),
                    bouton: 1,
                    nombre: 1,
                }
            }
            Geste::Remplir {
                valeur,
                mode,
                multiligne,
                ..
            } => {
                let role = element_frais
                    .as_ref()
                    .and_then(|e| e.get("role"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&cible.role)
                    .to_string();
                let conseil = match role.as_str() {
                    "case" | "radio" | "interrupteur" => Some("cocher / decocher"),
                    "curseur" => Some("regler"),
                    "liste" => Some("choisir"),
                    _ => None,
                };
                if let Some(c) = conseil {
                    return Err(Tentative::refus(
                        Code::Usage,
                        format!("« {} » est un(e) {role} : utilise `{c}`", cible.nom),
                    ));
                }
                if !cible_editable(cible, element_frais.as_ref()) {
                    return Err(ne(format!(
                        "« {} » ({role}) n'est pas un champ de saisie : rien n'est cliqué ni tapé",
                        cible.nom
                    )));
                }
                let v = valeur
                    .texte()
                    .ok_or_else(|| Tentative::refus(Code::Usage, "valeur de --stdin non lue"))?
                    .to_string();
                let mut avant = vec![touche_nommee("ctrl+a")?];
                let texte = match mode {
                    ModeRemplir::Vider => {
                        avant.push(touche_nommee("BackSpace")?);
                        String::new()
                    }
                    ModeRemplir::Remplacer if v.is_empty() => {
                        avant.push(touche_nommee("BackSpace")?);
                        String::new()
                    }
                    ModeRemplir::Remplacer => v,
                    ModeRemplir::Ajouter => {
                        avant = vec![touche_nommee(if *multiligne { "ctrl+End" } else { "End" })?];
                        v
                    }
                };
                Operation::Taper {
                    clic: point,
                    avant,
                    texte,
                }
            }
            Geste::Choisir { .. }
            | Geste::Regler { .. }
            | Geste::Montrer
            | Geste::Lire
            | Geste::Attendre { .. } => return Err(ne("geste non pris en charge")),
        };

        // Relecture d'avant (champ) pour juger la frappe.
        let lire_champ =
            matches!(geste, Geste::Taper { .. } | Geste::Remplir { .. }) && id_relu.is_some();
        let avant_texte = if lire_champ {
            self.lire_texte(id_relu.as_deref().unwrap_or_default(), echeance)
                .await
        } else {
            None
        };

        // Remplir en remplacement (geste idempotent) : la valeur relue AVANT d'agir est-elle déjà la bonne ? Un barreau
        // précédent a pu l'écrire sans qu'on le voie (§ 2 bis point 1 c). Jamais pour un secret (jamais relu).
        if let (
            Geste::Remplir {
                valeur,
                mode: ModeRemplir::Remplacer,
                secret: false,
                ..
            },
            Some(a),
        ) = (geste, avant_texte.as_deref())
        {
            if valeur.texte().is_some_and(|v| v == a) {
                return Ok(
                    Tentative::deja_fait("valeur relue avant d'agir : déjà celle demandée")
                        .avec_preuve("relu", "contenu du champ déjà conforme, aucune frappe"),
                );
            }
        }

        // 5. Le geste.
        // Frappe dans une cible de l'arbre AT-SPI : le clic de mise au point d'abord, puis le focus RELU (il doit être
        // allé à la cible), puis seulement la frappe (`ecran.py:2422` : `focus_pris`).
        let mut op = op;
        let mut clic_envoye = false;
        if let Operation::Taper {
            clic: Some(p),
            avant: av,
            texte: tx,
        } = &op
        {
            let cle_focus = element_frais
                .as_ref()
                .and_then(|e| e.get("cle_source"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| cible.cle.clone())
                .filter(|k| k.starts_with(':'));
            if let Some(cle_focus) = cle_focus {
                let depuis = crate::modele::maintenant();
                let clic = Travail {
                    dossiers: self.milieu.dossiers.clone(),
                    wid,
                    shell: false,
                    titre: titre.clone(),
                    op: Operation::Cliquer {
                        point: *p,
                        bouton: 1,
                        nombre: 1,
                    },
                    avec: vec![],
                    lent: options.lent,
                    limite: echeance.into_std(),
                    annule: annule.clone(),
                };
                let xx = x.clone();
                let c1 = match bloquant(echeance, move || executer(&xx, &clic)).await {
                    Some(c) => c,
                    None => {
                        annule.store(true, Ordering::SeqCst);
                        return Err(Tentative::peut_etre(
                            "clic de mise au point en cours à l'échéance : peut-être parti",
                        ));
                    }
                };
                if !(c1.complet && !c1.incertain) {
                    let mut c1 = c1;
                    let mut tout = preuves;
                    tout.append(&mut c1.preuves);
                    c1.preuves = tout;
                    return Ok(tentative_de(c1));
                }
                clic_envoye = true;
                preuves.push(("mise au point".into(), c1.raison.clone()));
                let boite_cible = element_frais.as_ref().and_then(boite_de).or(cible.boite);
                match self
                    .attendre_focus(&cle_focus, boite_cible, depuis, echeance)
                    .await
                {
                    Some(true) => preuves.push((
                        "focus".into(),
                        "relu sur le champ après le clic".into(),
                    )),
                    Some(false) => {
                        let mut t = Tentative::envoye(
                            Effet::SansEffetProbable,
                            format!(
                                "clic de mise au point envoyé, focus NON pris par « {} » : rien n'est tapé",
                                cible.nom
                            ),
                        );
                        for (q, d) in preuves {
                            t = t.avec_preuve(&q, d);
                        }
                        return Ok(t);
                    }
                    None => preuves.push((
                        "focus".into(),
                        "non relu (l'application ne l'annonce pas)".into(),
                    )),
                }
                op = Operation::Taper {
                    clic: None,
                    avant: av.clone(),
                    texte: tx.clone(),
                };
            }
        }
        // Finitions : `taper --coller --secret` — le secret chargé dans le presse-papiers est PURGÉ à TOUTE sortie
        // (collage fait, STOP, fenêtre changée, échéance, erreur X11, chargement raté) : un collage interrompu le
        // laissait au presse-papiers de l'utilisateur au moment même où il reprenait la main (relecture du 12/11).
        let secret_au_presse_papiers = match (options.coller && options.secret, geste) {
            (true, Geste::Taper { texte }) => texte.texte().map(|t| t.to_string()),
            _ => None,
        };
        if let Some(t) = &secret_au_presse_papiers {
            crate::finitions::presse::noter_secret(t);
        }
        let resultat: Result<Tentative, Tentative> = async {
            // Finitions : `--coller` — le presse-papiers est chargé et RELU au dernier moment (après tous les refus) ; s'il
            // ne rend pas exactement le texte, ctrl+v ne part pas.
            if let (true, Geste::Taper { texte }) = (options.coller, geste) {
                let a_coller = texte.texte().unwrap_or_default().to_string();
                let m = self.milieu;
                let charge = bloquant(echeance, move || crate::finitions::presse::charger(m, &a_coller)).await;
                let echec = match charge {
                    Some(Ok(())) => None,
                    Some(Err(e)) => Some(e),
                    None => Some("presse-papiers : pas de réponse avant l'échéance".to_string()),
                };
                if let Some(e) = echec {
                    let raison = format!("{e} — rien n'a été collé");
                    return Err(if clic_envoye {
                        Tentative::envoye(Effet::Partiel, format!("clic de mise au point envoyé ; {raison}"))
                    } else {
                        ne(raison)
                    });
                }
                preuves.push((
                    "presse-papiers".into(),
                    "chargé et relu conforme avant ctrl+v (celui de l'utilisateur est remplacé)".into(),
                ));
                // ESSAI seulement : une pause entre le chargement et ctrl+v (`essai-pause-apres-charge`, en ms, dans
                // le dossier d'état du banc), pour y poser un STOP à coup sûr et éprouver la purge.
                if crate::milieu::en_essai() {
                    if let Some(ms) = std::fs::read_to_string(self.milieu.dossiers.chemin("essai-pause-apres-charge"))
                        .ok()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                    {
                        tokio::time::sleep(Duration::from_millis(ms.min(5000))).await;
                    }
                }
            }
            let travail = Travail {
                dossiers: self.milieu.dossiers.clone(),
                wid,
                shell: clavier_shell,
                titre: titre.clone(),
                op,
                avec,
                lent: options.lent,
                limite: echeance.into_std(),
                annule: annule.clone(),
            };
            let xx = x.clone();
            let mut compte = match bloquant(echeance, move || executer(&xx, &travail)).await {
                Some(c) => c,
                None => {
                    annule.store(true, Ordering::SeqCst);
                    return Err(Tentative::peut_etre(
                        "geste en cours à l'échéance : peut-être parti en partie",
                    ));
                }
            };
            if clic_envoye {
                // Le clic de mise au point est parti : même si la frappe n'a rien envoyé, la livraison n'est plus « rien ».
                compte.envoye = true;
            }
            let mut tout = preuves;
            tout.append(&mut compte.preuves);
            compte.preuves = tout;
            let complet = compte.complet && !compte.incertain;
            let caracteres = compte.caracteres;
            let mut t = tentative_de(compte);
            if !complet {
                return Ok(t);
            }

            // 6. Relectures.
            match geste {
                Geste::Cocher | Geste::Decocher => {
                    let voulu = matches!(geste, Geste::Cocher);
                    if let Some(id) = id_relu.as_deref() {
                        let (etat, stable) = self.relire_coche(id, echeance).await;
                        t = match (etat, stable) {
                            (Some(e), _) if e == voulu => {
                                let mut v =
                                    Tentative::envoye(Effet::Verifie, "clic, état relu conforme");
                                v.preuves = t.preuves;
                                v.avec_preuve("relu", if voulu { "coché" } else { "décoché" })
                            }
                            (Some(_), true) => {
                                let mut v = Tentative::envoye(
                                    Effet::SansEffetProbable,
                                    "clic envoyé, état relu inchangé après stabilité",
                                );
                                v.preuves = t.preuves;
                                v
                            }
                            _ => t.avec_preuve("relu", "état non relu de façon stable"),
                        };
                    }
                }
                Geste::Taper { texte } | Geste::Remplir { valeur: texte, .. } => {
                    let tape = texte.texte().unwrap_or_default();
                    let secret = geste.secret();
                    if options.coller {
                        // Rien n'a été frappé : la preuve « caractères envoyés : 0 sur 0 » n'a pas de sens pour un collage.
                        t.preuves.retain(|p| p.quoi != "caractères envoyés");
                    }
                    if let (Some(id), Some(nom)) = (id_relu.as_deref(), champ_au_focus.as_deref()) {
                        // Finitions (défaut 3) : le champ au focus, relu — conforme, ou ce qu'il affiche vraiment.
                        let (apres, stable) = self.lire_texte_stable(id, echeance).await;
                        t = crate::finitions::relecture::juger(
                            t,
                            nom,
                            tape,
                            avant_texte.as_deref(),
                            apres.as_deref(),
                            stable,
                        );
                    } else if let Some(id) = id_relu.as_deref().filter(|_| lire_champ) {
                        let (apres, stable) = self.lire_texte_stable(id, echeance).await;
                        t = juger_saisie(
                            t,
                            geste,
                            tape,
                            avant_texte.as_deref(),
                            apres.as_deref(),
                            secret,
                        );
                        // « Inchangé » ou « partiel » ne se concluent que sur une relecture STABLE (§ 2 bis 1b) : une
                        // frappe GTK4 met 250-311 ms à paraître ; avant, on ne sait pas.
                        if !stable && matches!(t.effet, Effet::SansEffetProbable | Effet::Partiel) {
                            let preuves = std::mem::take(&mut t.preuves);
                            t = Tentative::envoye(
                                Effet::EnvoyeNonVerifie,
                                "frappe envoyée ; relecture du champ pas encore stable à l'échéance",
                            );
                            t.preuves = preuves;
                        }
                    } else if options.coller {
                        t = t.avec_preuve(
                            "relu",
                            format!(
                                "{} caractère(s) collés par ctrl+v, contenu du champ non relu",
                                tape.chars().count()
                            ),
                        );
                    } else if let Some((n, m)) = caracteres {
                        t = t.avec_preuve(
                            "relu",
                            format!(
                                "{n} caractère(s) sur {m} livrés à la fenêtre (accusés), contenu du champ non relu"
                            ),
                        );
                    }
                    // `--entree` / `--tab` : seulement après une saisie conforme (ou non vérifiable pour `taper`).
                    let conforme = t.effet == Effet::Verifie
                        || (matches!(geste, Geste::Taper { .. }) && t.effet == Effet::EnvoyeNonVerifie);
                    match (puis.clone(), conforme) {
                        (Some(p), true) => t = self.envoyer_puis(t, p, &x, wid, &titre, echeance).await,
                        (Some(p), false) => {
                            t = t.avec_preuve(
                                "puis",
                                format!("{} NON envoyée : saisie non relue conforme", nom_combo(&p)),
                            )
                        }
                        (None, _) => {}
                    }
                }
                _ => {}
            }
            Ok(t)
        }
        .await;
        let Some(texte) = secret_au_presse_papiers else {
            return resultat;
        };
        let m = self.milieu;
        let fin = Instant::now() + Duration::from_secs(4);
        let v = bloquant(fin, move || crate::finitions::presse::vider(m, Some(&texte))).await;
        let preuve = match v {
            Some(Ok(v)) if v.vide => "vidé après le collage (relu vide)".to_string(),
            Some(Ok(v)) if v.laisse => "laissé : il ne contenait déjà plus le texte collé".to_string(),
            Some(Ok(_)) => "NON vidé : il contient encore du texte — `ecran presse-papiers --vider`".to_string(),
            Some(Err(e)) => format!("NON vidé ({e}) — `ecran presse-papiers --vider`"),
            None => "NON vidé (pas de réponse) — `ecran presse-papiers --vider`".to_string(),
        };
        match resultat {
            Ok(t) => Ok(t.avec_preuve("presse-papiers", preuve)),
            Err(t) => Err(t.avec_preuve("presse-papiers", preuve)),
        }
    }

    /// Le point d'action d'une cible, et l'élément relu par le service quand il y en a un.
    #[allow(clippy::too_many_arguments)]
    async fn point_de(
        &self,
        geste: &Geste,
        cible: &Candidat,
        display: &str,
        wid: Option<u32>,
        fenetre_de_travail: bool,
        x: &Arc<ConnexionX>,
        echeance: Instant,
        preuves: &mut Vec<(String, String)>,
    ) -> Result<((i32, i32), Option<Value>), Tentative> {
        let _ = geste;
        if cible.wid == Some(SHELL) && cible.role != "point" && cible.role != "fenêtre" {
            // gnome-shell n'a pas de fenêtre cliente : pas de revalidation par le service (elle exige une fenêtre
            // active) ; la boîte relue dans le modèle à l'instant, et la zone (barre ou dock) contrôlée ensuite.
            let b = self.partage.read().await;
            let frais = cible
                .id
                .as_deref()
                .and_then(|id| b.trouver(id))
                .map(|(_, e)| Boite {
                    x: e.x,
                    y: e.y,
                    w: e.w,
                    h: e.h,
                })
                .or(cible.boite)
                .filter(|b| b.w > 0 && b.h > 0)
                .ok_or_else(|| ne("élément de gnome-shell sans boîte : rien n'est parti"))?;
            preuves.push((
                "shell".into(),
                format!(
                    "« {} » : élément de gnome-shell, boîte relue dans le modèle",
                    cible.nom
                ),
            ));
            return Ok((frais.centre(), None));
        }
        match cible.source {
            Some(
                Barreau::P1Devtools | Barreau::P2Atspi | Barreau::A1Atspi | Barreau::A2Devtools,
            ) => {
                let id = match &cible.id {
                    Some(i) => i.clone(),
                    None => {
                        let b = self.partage.read().await;
                        let cle = cible.cle.clone().unwrap_or_default();
                        b.fenetres
                            .values()
                            .flat_map(|f| f.elements.iter())
                            .find(|e| !cle.is_empty() && e.cle_source == cle)
                            .map(|e| e.id.clone())
                            .ok_or_else(|| {
                                ne("cible de l'arbre absente du modèle : revalidation impossible, rien n'est parti")
                            })?
                    }
                };
                if let Some(w) = wid {
                    self.attendre_active_modele(w, echeance).await;
                }
                let e = self.revalider(&id, echeance).await?;
                let boite = boite_de(&e)
                    .ok_or_else(|| ne("revalidation sans coordonnées : rien n'est parti"))?;
                preuves.push((
                    "revalidé".into(),
                    format!(
                        "{id} relu par le service à l'instant (même contenu, non recouvert, confirmé sous le point)"
                    ),
                ));
                Ok((boite.centre(), Some(e)))
            }
            Some(Barreau::P3Texte | Barreau::A4PhysiqueTexte) => {
                let b = cible
                    .boite
                    .ok_or_else(|| ne("cible lue sur l'image sans boîte : rien n'est parti"))?;
                // La preuve d'A4 est la capture liée (usage unique, moins de 60 s, zone recapturée inchangée :
                // `releve_lie`). La relecture OCR directe de la boîte, à ×1, n'est qu'un plus : elle échoue sur un
                // petit texte (« OK » de 23×12 px, lu sûrement par P3 à ×2 puis au zoom ×3), mesuré au banc.
                self.releve_lie(cible, display, echeance, preuves).await?;
                let e = element_image(cible, b);
                let d = display.to_string();
                let lu = tokio::time::timeout_at(echeance, crate::pixels::verifier(Some(d), &e))
                    .await
                    .ok()
                    .flatten();
                preuves.push((
                    "relu sur l'image".into(),
                    if lu == Some(true) {
                        format!("« {} » relu à l'instant sur une capture fraîche", cible.nom)
                    } else {
                        format!(
                            "« {} » trop petit pour une relecture directe ; zone inchangée depuis sa lecture",
                            cible.nom
                        )
                    },
                ));
                Ok((b.centre(), None))
            }
            Some(Barreau::P4Qwen | Barreau::A5PhysiqueQwen) => {
                let b = cible
                    .boite
                    .ok_or_else(|| ne("point de Qwen sans boîte : rien n'est parti"))?;
                self.releve_lie(cible, display, echeance, preuves).await?;
                preuves.push(("témoin".into(), cible.temoin.clone().unwrap_or_default()));
                Ok((b.centre(), None))
            }
            _ => {
                if fenetre_de_travail {
                    let w =
                        wid.ok_or_else(|| ne("aucune fenêtre de travail : rien n'est parti"))?;
                    let xx = x.clone();
                    let g = bloquant(echeance, move || x11::geometrie(&xx, w))
                        .await
                        .and_then(|r| r.ok())
                        .ok_or_else(|| {
                            ne("géométrie de la fenêtre illisible : rien n'est parti")
                        })?;
                    let (vx, vy, vl, vh) = g.visible();
                    return Ok(((vx + vl / 2, vy + vh / 2), None));
                }
                let b = cible
                    .boite
                    .ok_or_else(|| ne("point sans coordonnées : rien n'est parti"))?;
                Ok(((b.x, b.y), None))
            }
        }
    }

    /// A4/A5 : la capture liée à ce candidat (laissée par le barreau image) est prise UNE fois, doit avoir moins de
    /// 60 s, et la zone recapturée doit ressembler à ce qui a été lu (écart d'empreinte ≤ 8 %) — sinon rien ne part.
    async fn releve_lie(
        &self,
        cible: &Candidat,
        display: &str,
        echeance: Instant,
        preuves: &mut Vec<(String, String)>,
    ) -> Result<(), Tentative> {
        let cle = cible
            .cle
            .as_deref()
            .ok_or_else(|| ne("cible lue sur l'image sans clé : rien n'est parti"))?;
        let r = super::vision::consommer(cle).map_err(|e| ne(format!("{e} : rien n'est parti")))?;
        super::vision::toujours_la(Some(display.to_string()), &r, echeance)
            .await
            .map_err(|e| ne(format!("{e} : rien n'est parti")))?;
        preuves.push((
            "capture liée".into(),
            format!(
                "lue il y a {} ms, usage unique, zone inchangée",
                r.lu_a.elapsed().as_millis()
            ),
        ));
        Ok(())
    }

    /// Après un clic de mise au point (`depuis`) : le focus AT-SPI est-il sur la cible `cle` (boîte `boite`) ?
    /// `Some(true)` : sur elle, ou sur un champ qui vient de le prendre (GTK4 : un enfant interne du champ) ;
    /// `Some(false)` : passé à autre chose qu'un champ après le clic, ou resté sur un AUTRE élément du modèle, à
    /// l'écart de la cible (un libellé cliqué ne prend pas le focus) ; `None` : on ne sait pas (pas d'annonce de
    /// focus, objet focalisé absent du modèle). 800 ms au plus.
    async fn attendre_focus(
        &self,
        cle: &str,
        boite: Option<Boite>,
        depuis: f64,
        echeance: Instant,
    ) -> Option<bool> {
        let fin = echeance.min(Instant::now() + Duration::from_millis(800));
        let editable = |r: &str| {
            matches!(
                r,
                "text" | "entry" | "password text" | "editbar" | "search box" | "spin button"
                    | "terminal" | "document text" | "paragraph" | "combo box"
            )
        };
        loop {
            let juge = {
                let b = self.partage.read().await;
                b.focus.as_ref().and_then(|f| {
                    let k = f.get("cle").and_then(|v| v.as_str()).unwrap_or("");
                    let a = f.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let r = f.get("role").and_then(|v| v.as_str()).unwrap_or("");
                    if k == cle || (a >= depuis && editable(r)) {
                        return Some(true);
                    }
                    if a >= depuis {
                        return Some(false);
                    }
                    let autre = b
                        .fenetres
                        .values()
                        .flat_map(|w| w.elements.iter())
                        .find(|e| !k.is_empty() && e.cle_source == k)?;
                    let a_l_ecart = boite.is_some_and(|c| {
                        autre.x + autre.w <= c.x
                            || c.x + c.w <= autre.x
                            || autre.y + autre.h <= c.y
                            || c.y + c.h <= autre.y
                    });
                    a_l_ecart.then_some(false)
                })
            };
            if juge == Some(true) || Instant::now() >= fin {
                return juge;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    /// Attend (1 s au plus) que le modèle voie la fenêtre active : la revalidation l'exige.
    async fn attendre_active_modele(&self, w: u32, echeance: Instant) {
        let fin = echeance.min(Instant::now() + Duration::from_secs(1));
        loop {
            if self.partage.read().await.active == w || Instant::now() >= fin {
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    /// La revalidation d'une cible de l'arbre par le service (carte 02 § 10), juste avant l'appui.
    async fn revalider(&self, id: &str, echeance: Instant) -> Result<Value, Tentative> {
        let (tx, rx) = oneshot::channel();
        let d = Demande::Cible {
            id: id.to_string(),
            repondre: tx,
        };
        match tokio::time::timeout_at(echeance, self.lecteur.send(d)).await {
            Ok(Ok(())) => {}
            _ => {
                return Err(ne(
                    "lecteur indisponible pour la revalidation : rien n'est parti",
                ))
            }
        }
        match tokio::time::timeout_at(echeance, rx).await {
            Ok(Ok((200, v))) => v
                .get("element")
                .cloned()
                .ok_or_else(|| ne("revalidation sans élément : rien n'est parti")),
            Ok(Ok((_, v))) => Err(ne(format!(
                "revalidation refusée : {} — rien n'est parti",
                v.get("erreur").and_then(|e| e.as_str()).unwrap_or("?")
            ))),
            _ => Err(ne(
                "revalidation sans réponse avant l'échéance : rien n'est parti",
            )),
        }
    }

    /// Le texte complet d'un élément (`arbre::Demande::Texte`), jamais journalisé.
    async fn lire_texte(&self, id: &str, echeance: Instant) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        let d = Demande::Texte {
            id: id.to_string(),
            repondre: tx,
        };
        tokio::time::timeout_at(echeance, self.lecteur.send(d))
            .await
            .ok()?
            .ok()?;
        match tokio::time::timeout_at(echeance, rx).await {
            Ok(Ok((200, v))) | Ok(Ok((204, v))) => {
                v.get("texte").and_then(|t| t.as_str()).map(str::to_string)
            }
            _ => None,
        }
    }

    /// Le texte relu après stabilité (`verifier::attendre_stable`), ou la dernière lecture ; et si elle était stable.
    async fn lire_texte_stable(&self, id: &str, echeance: Instant) -> (Option<String>, bool) {
        let fin = echeance.min(Instant::now() + Duration::from_millis(2500));
        super::verifier::attendre_stable(|| self.lire_texte(id, fin), fin).await
    }

    /// L'état coché d'un élément du modèle, relu après stabilité : (état, stable).
    async fn relire_coche(&self, id: &str, echeance: Instant) -> (Option<bool>, bool) {
        let fin = echeance.min(Instant::now() + Duration::from_millis(2500));
        super::verifier::attendre_stable(
            || async {
                let b = self.partage.read().await;
                b.trouver(id)
                    .map(|(_, e)| e.etats.iter().any(|s| s == "coché"))
            },
            fin,
        )
        .await
    }

    /// Les zones de l'écran (barre, dock lu dans l'arbre de gnome-shell s'il est connu, zone de travail).
    async fn zones_avec(&self, x: &Arc<ConnexionX>, echeance: Instant) -> Option<Zones> {
        let xx = x.clone();
        let travail = bloquant(echeance, move || x11::zone_de_travail(&xx))
            .await
            .and_then(|r| r.ok())
            .flatten();
        let z0 = x11::calculer_zones(x.largeur, x.hauteur, travail, None);
        let Some(bande) = z0.dock else {
            return Some(z0);
        };
        let lu = {
            let b = self.partage.read().await;
            dock_lu(&b, bande)
        };
        Some(x11::calculer_zones(x.largeur, x.hauteur, travail, lu)).or(Some(z0))
    }

    /// Le point est-il dans la boîte visible de la fenêtre (géométrie relue) et non recouvert dans le modèle ?
    async fn dans_la_fenetre(
        &self,
        x: &Arc<ConnexionX>,
        w: u32,
        titre: &str,
        p: (i32, i32),
        echeance: Instant,
    ) -> Result<(), Tentative> {
        let xx = x.clone();
        let g = bloquant(echeance, move || x11::geometrie(&xx, w))
            .await
            .and_then(|r| r.ok())
            .ok_or_else(|| ne("géométrie de la fenêtre illisible : rien n'est parti"))?;
        let xx = x.clone();
        let montree = bloquant(echeance, move || x11::affichee(&xx, w))
            .await
            .and_then(|r| r.ok())
            .unwrap_or(false);
        if !montree {
            return Err(ne(format!(
                "fenêtre « {titre} » non affichée (réduite ou sur un autre bureau) : rien n'est parti"
            )));
        }
        let (vx, vy, vl, vh) = g.visible();
        if !(p.0 >= vx && p.0 < vx + vl && p.1 >= vy && p.1 < vy + vh) {
            return Err(ne(format!(
                "le point ({}, {}) est hors de la fenêtre « {titre} » ({vx},{vy} {vl}×{vh}) : rien n'est parti",
                p.0, p.1
            )));
        }
        let recouvrants: Vec<(u32, String)> = {
            let b = self.partage.read().await;
            b.recouvrants(w, p.0, p.1).into_iter().map(|f| (f.wid, f.titre.clone())).collect()
        };
        for (autre, titre_autre) in recouvrants {
            // Le modèle apprend avec un quart de seconde de retard qu'une fenêtre a quitté l'écran (elle vient de
            // passer sur un autre bureau, ou d'être réduite) : une fenêtre qui n'est plus affichée ne recouvre rien
            // (contrat rejoué le 12/11 : clic refusé juste après `ecran fenetre`). Le serveur X tranche de toute
            // façon à l'instant du geste (`x11::qui_recoit`).
            let xx = x.clone();
            let affichee = bloquant(echeance, move || x11::affichee(&xx, autre))
                .await
                .and_then(|r| r.ok())
                .unwrap_or(true);
            if affichee {
                return Err(ne(format!(
                    "le point ({}, {}) est recouvert par « {titre_autre} » : rien n'est parti",
                    p.0, p.1
                )));
            }
        }
        Ok(())
    }

    /// La destination d'un glisser : `eN` (centre de sa boîte dans le modèle) ou `X Y`, et la fenêtre qui doit la
    /// recevoir (celle de l'élément, ou la fenêtre visible la plus haute sous le point).
    async fn destination(&self, vers: &Cible) -> Result<((i32, i32), Option<u32>), Tentative> {
        match vers {
            Cible::Point { x, y } => {
                let b = self.partage.read().await;
                let mut w = None;
                for id in b.empilement.iter().rev() {
                    if let Some(f) = b.fenetres.get(id) {
                        if f.visible == Some(false) {
                            continue;
                        }
                        if let Some((bx, by, bl, bh)) = f.boite_visible() {
                            if *x >= bx && *x < bx + bl && *y >= by && *y < by + bh {
                                w = Some(f.wid);
                                break;
                            }
                        }
                    }
                }
                Ok(((*x, *y), w))
            }
            Cible::Ref { id } => {
                let b = self.partage.read().await;
                let (f, e) = b.trouver(id).ok_or_else(|| {
                    ne(format!(
                        "destination {id} inconnue du modèle : rien n'est parti"
                    ))
                })?;
                if e.w <= 0 || e.h <= 0 {
                    return Err(ne(format!(
                        "destination {id} sans coordonnées : rien n'est parti"
                    )));
                }
                Ok(((e.x + e.w / 2, e.y + e.h / 2), Some(f.wid)))
            }
            Cible::Texte { motif, .. } => Err(ne(format!(
                "destination @\"{motif}\" : désigne-la par un eN ou par X Y (rien n'est parti)"
            ))),
            Cible::Ancienne { brute } => Err(ne(format!(
                "destination ancienne « {brute} » non portée : rien n'est parti"
            ))),
        }
    }

    /// `--entree` / `--tab` après une saisie conforme : une seconde tâche, mêmes contrôles.
    async fn envoyer_puis(
        &self,
        t: Tentative,
        p: Combo,
        x: &Arc<ConnexionX>,
        wid: Option<u32>,
        titre: &str,
        echeance: Instant,
    ) -> Tentative {
        let travail = Travail {
            dossiers: self.milieu.dossiers.clone(),
            wid,
            shell: false,
            titre: titre.to_string(),
            op: Operation::Touches { combos: vec![p] },
            avec: vec![],
            lent: false,
            limite: echeance.into_std(),
            annule: Arc::new(AtomicBool::new(false)),
        };
        let xx = x.clone();
        match bloquant(echeance, move || executer(&xx, &travail)).await {
            Some(c) if c.complet && !c.incertain => {
                t.avec_preuve("puis", "touche envoyée après la saisie")
            }
            Some(c) => {
                let mut v = Tentative::envoye(
                    Effet::Partiel,
                    format!("saisie faite, touche finale non envoyée ({})", c.raison),
                );
                v.preuves = t.preuves;
                v
            }
            None => {
                let mut v = Tentative::peut_etre("touche finale : pas de réponse avant l'échéance");
                v.preuves = t.preuves;
                v
            }
        }
    }
}

/// La cible relue (ou, à défaut, telle que trouvée) est-elle un champ où l'on peut écrire ? Rôle champ ou compteur,
/// état « éditable », interface `texte_editable` (liste éditable comprise). Un bouton, un libellé, un lien : non —
/// les cliquer pour « mettre au point » les ACTIONNERAIT, puis la frappe partirait dans le champ qui avait le focus
/// (`ecran.py:2411` : « pas un champ de saisie »).
fn cible_editable(cible: &Candidat, frais: Option<&Value>) -> bool {
    let role = frais
        .and_then(|e| e.get("role"))
        .and_then(|v| v.as_str())
        .unwrap_or(&cible.role)
        .to_string();
    let etats = etats_de(frais).unwrap_or_else(|| cible.etats.clone());
    let interfaces: Vec<String> = frais
        .and_then(|e| e.get("interfaces"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if etats.iter().any(|e| e == "lecture seule") {
        return false;
    }
    matches!(role.as_str(), "champ" | "compteur")
        || etats.iter().any(|e| e == "éditable")
        || interfaces.iter().any(|i| i == "texte_editable")
}

fn touche_nommee(s: &str) -> Result<Combo, Tentative> {
    entrees::analyser_combo(s).map_err(|e| Tentative::refus(Code::Usage, e))
}

fn boite_de(e: &Value) -> Option<Boite> {
    let n = |k: &str| e.get(k).and_then(|v| v.as_i64()).map(|v| v as i32);
    let b = Boite {
        x: n("x")?,
        y: n("y")?,
        w: n("w")?,
        h: n("h")?,
    };
    (b.w > 0 && b.h > 0).then_some(b)
}

fn etats_de(e: Option<&Value>) -> Option<Vec<String>> {
    e?.get("etats")?.as_array().map(|a| {
        a.iter()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect()
    })
}

/// Un élément factice pour relire une cible lue sur l'image (`pixels::verifier` lit `nom` et la boîte).
fn element_image(c: &Candidat, b: Boite) -> Element {
    Element {
        id: c.id.clone().unwrap_or_default(),
        cle_source: c.cle.clone().unwrap_or_default(),
        role: c.role.clone(),
        role_atspi: String::new(),
        nom: c.nom.clone(),
        texte: None,
        valeur: None,
        etats: vec![],
        x: b.x,
        y: b.y,
        w: b.w,
        h: b.h,
        parent: None,
        profondeur: 0,
        enfants: 0,
        source: "ocr".into(),
        identite: "estimee".into(),
        visible_source: true,
        hors_vue: false,
        wid: String::new(),
        actions: vec![],
        interfaces: vec![],
        libelle: None,
        description: None,
    }
}

/// La boîte réelle du dock : l'union des éléments de gnome-shell contenus dans la bande du dock (`None` : inconnue).
pub(crate) fn dock_lu(b: &crate::modele::Bureau, bande: Boite) -> Option<Boite> {
    let f = b.fenetres.get(&SHELL)?;
    let mut u: Option<(i32, i32, i32, i32)> = None;
    for e in &f.elements {
        if e.w <= 0 || e.h <= 0 {
            continue;
        }
        let dedans = e.x >= bande.x - 2
            && e.y >= bande.y - 2
            && e.x + e.w <= bande.x + bande.w + 2
            && e.y + e.h <= bande.y + bande.h + 2;
        if !dedans || (e.w >= bande.w - 4 && e.h >= bande.h - 4) {
            continue;
        }
        u = Some(match u {
            None => (e.x, e.y, e.x + e.w, e.y + e.h),
            Some((x0, y0, x1, y1)) => (
                x0.min(e.x),
                y0.min(e.y),
                x1.max(e.x + e.w),
                y1.max(e.y + e.h),
            ),
        });
    }
    u.map(|(x0, y0, x1, y1)| Boite {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// Juge une frappe d'après le texte relu du champ (avant / après), sans jamais recopier une valeur secrète.
fn juger_saisie(
    t: Tentative,
    geste: &Geste,
    tape: &str,
    avant: Option<&str>,
    apres: Option<&str>,
    secret: bool,
) -> Tentative {
    let Some(apres) = apres else {
        return t.avec_preuve(
            "relu",
            "contenu du champ non relu (l'application ne l'expose pas)",
        );
    };
    let n_apres = apres.chars().count();
    let n_tape = tape.chars().count();
    let preuves = t.preuves.clone();
    let avec = |mut v: Tentative| {
        v.preuves = preuves.clone();
        v
    };
    let remplacer = matches!(
        geste,
        Geste::Remplir {
            mode: ModeRemplir::Remplacer | ModeRemplir::Vider,
            ..
        }
    );
    let conforme = if secret {
        // Un secret se juge à sa longueur seulement (le champ montre des puces).
        if remplacer {
            n_apres == n_tape
        } else {
            avant
                .map(|a| a.chars().count() + n_tape == n_apres)
                .unwrap_or(false)
        }
    } else if remplacer {
        normaliser(apres) == normaliser(tape)
    } else {
        apres.contains(tape)
    };
    if conforme {
        let detail = if secret {
            format!("longueur relue conforme ({n_apres} caractère(s))")
        } else {
            format!("champ relu : les {n_tape} caractère(s) y sont")
        };
        return avec(Tentative::envoye(Effet::Verifie, "saisie relue conforme"))
            .avec_preuve("relu", detail);
    }
    if avant == Some(apres) {
        return avec(Tentative::envoye(
            Effet::SansEffetProbable,
            "frappe envoyée, champ relu inchangé",
        ))
        .avec_preuve("relu", "le champ n'a pas changé");
    }
    let arrives = n_apres.saturating_sub(if remplacer {
        0
    } else {
        avant.map(|a| a.chars().count()).unwrap_or(0)
    });
    if arrives < n_tape {
        return avec(Tentative::envoye(
            Effet::Partiel,
            format!("relu : environ {arrives} caractère(s) arrivés sur {n_tape}"),
        ))
        .avec_preuve(
            "relu",
            format!("{arrives} caractère(s) sur {n_tape} retrouvés dans le champ"),
        );
    }
    avec(Tentative::envoye(
        Effet::EnvoyeNonVerifie,
        "frappe envoyée, champ relu différent de ce qui a été tapé (l'application transforme ?)",
    ))
    .avec_preuve(
        "relu",
        format!("{n_apres} caractère(s) relus, {n_tape} tapés"),
    )
}

/// Comparaison de saisie : espaces insécables et fins de ligne unifiés, espaces de bord ignorés.
fn normaliser(s: &str) -> String {
    s.replace(['\u{a0}', '\u{202f}'], " ")
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

// ---------------------------------------------------------------------------------------------------------------
// Les fichiers d'état partagés avec l'ancien cadre et la vigie (`cartes/01` § 6) : mêmes noms, mêmes formats,
// écriture atomique (fichier temporaire propre au processus, puis renommage).

fn ecrire_etat(d: &Dossiers, nom: &str, contenu: &str) {
    let _ = std::fs::create_dir_all(&d.etat);
    let tmp = d.chemin(&format!("{nom}.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, contenu).is_ok() {
        let _ = std::fs::rename(&tmp, d.chemin(nom));
    }
}

fn effacer_etat(d: &Dossiers, nom: &str) {
    let _ = std::fs::remove_file(d.chemin(nom));
}

fn heure() -> String {
    let h = gardes::horodatage_local(std::time::SystemTime::now());
    h.get(11..).unwrap_or(&h).to_string()
}

/// La dernière position laissée par un agent (`souris` : « x y »).
fn souris_notee(d: &Dossiers) -> Option<(i32, i32)> {
    let s = std::fs::read_to_string(d.chemin("souris")).ok()?;
    let mut it = s.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

fn ecart(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.0).abs().max((a.1 - b.1).abs())
}

/// `occupe` (pid) pendant un mouvement du pointeur ; à la fin `souris` (« x y », position laissée) PUIS `occupe`
/// effacé — sauf si le pointeur a été déplacé par quelqu'un d'autre : alors `stop` (comme `agir.__exit__`).
struct Occupe<'a> {
    d: &'a Dossiers,
    ecrit: std::time::Instant,
    attendu: Option<(i32, i32)>,
    fin: Option<(i32, i32)>,
}

impl<'a> Occupe<'a> {
    fn poser(d: &'a Dossiers) -> Self {
        ecrire_etat(d, "occupe", &std::process::id().to_string());
        Occupe {
            d,
            ecrit: std::time::Instant::now(),
            attendu: None,
            fin: None,
        }
    }

    fn rafraichir(&mut self) {
        if self.ecrit.elapsed() >= RAFRAICHIR_OCCUPE {
            ecrire_etat(self.d, "occupe", &std::process::id().to_string());
            self.ecrit = std::time::Instant::now();
        }
    }

    /// Ferme : `fin` = position relue, `attendu` = celle que nous avons posée.
    fn fermer(mut self, attendu: Option<(i32, i32)>, fin: Option<(i32, i32)>) {
        self.attendu = attendu;
        self.fin = fin;
    }
}

impl Drop for Occupe<'_> {
    fn drop(&mut self) {
        match (self.attendu, self.fin) {
            (Some(a), Some(f)) if ecart(a, f) > SEUIL => {
                gardes::poser_stop(
                    self.d,
                    &format!(
                        "[ecran] souris bougée par l'utilisateur pendant l'action ({},{} → {},{}) à {}",
                        a.0,
                        a.1,
                        f.0,
                        f.1,
                        heure()
                    ),
                );
            }
            (_, Some(f)) => ecrire_etat(self.d, "souris", &format!("{} {}", f.0, f.1)),
            _ => {}
        }
        effacer_etat(self.d, "occupe");
    }
}

/// `en-cours` (« taper <pid> » / « touche <pid> ») le temps d'une frappe : la vigie arrête alors aussi sur une touche
/// du clavier de l'utilisateur.
struct EnCours<'a>(&'a Dossiers);

impl<'a> EnCours<'a> {
    fn poser(d: &'a Dossiers, quoi: &str) -> Self {
        ecrire_etat(d, "en-cours", &format!("{quoi} {}", std::process::id()));
        EnCours(d)
    }
}

impl Drop for EnCours<'_> {
    fn drop(&mut self) {
        effacer_etat(self.0, "en-cours");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// La tâche bloquante : le geste lui-même.

/// Pourquoi un geste s'arrête avant la fin.
enum Fin {
    /// STOP (fichier) ou souris de l'utilisateur : la raison.
    Stop(String),
    /// Abandon de l'orchestrateur, échéance, fenêtre changée, refus d'avant envoi.
    Arret(String),
    /// Erreur du serveur X.
    X(String),
}

/// Ce qui est tenu (boutons, touches) : TOUT est relâché au `Drop`, même sur erreur ou abandon.
struct Tenus<'a> {
    x: &'a ConnexionX,
    boutons: Vec<u8>,
    touches: Vec<u8>,
}

impl<'a> Tenus<'a> {
    fn nouveau(x: &'a ConnexionX) -> Self {
        Tenus {
            x,
            boutons: vec![],
            touches: vec![],
        }
    }

    fn appuyer_touche(&mut self, kc: u8) -> Result<(), String> {
        self.x.touche(kc, true)?;
        self.touches.push(kc);
        Ok(())
    }

    fn relacher_touche(&mut self, kc: u8) -> Result<(), String> {
        if let Some(i) = self.touches.iter().rposition(|k| *k == kc) {
            self.touches.remove(i);
        }
        self.x.touche(kc, false)
    }

    fn appuyer_bouton(&mut self, b: u8) -> Result<(), String> {
        self.x.bouton(b, true)?;
        self.boutons.push(b);
        Ok(())
    }

    fn relacher_bouton(&mut self, b: u8) -> Result<(), String> {
        if let Some(i) = self.boutons.iter().rposition(|k| *k == b) {
            self.boutons.remove(i);
        }
        self.x.bouton(b, false)
    }

    fn tout_relacher(&mut self) {
        while let Some(b) = self.boutons.pop() {
            let _ = self.x.bouton(b, false);
        }
        while let Some(k) = self.touches.pop() {
            let _ = self.x.touche(k, false);
        }
        let _ = self.x.synchroniser();
    }
}

impl Drop for Tenus<'_> {
    fn drop(&mut self) {
        self.tout_relacher();
    }
}

struct Execution<'a> {
    x: &'a ConnexionX,
    t: &'a Travail,
    c: Compte,
    /// Le pointeur au départ (frappe : il ne doit pas bouger).
    depart: Option<(i32, i32)>,
}

fn executer(x: &ConnexionX, t: &Travail) -> Compte {
    x.borner(Some(t.limite + Duration::from_millis(150)));
    let mut e = Execution {
        x,
        t,
        c: Compte::default(),
        depart: None,
    };
    let r = e.derouler();
    let mut c = std::mem::take(&mut e.c);
    match r {
        Ok(()) => c.complet = true,
        Err(Fin::Stop(r)) => {
            c.raison = if c.raison.is_empty() {
                format!("arrêté : {r}")
            } else {
                format!("{} ; arrêté : {r}", c.raison)
            };
            c.stop = Some(r);
        }
        Err(Fin::Arret(r)) => {
            c.raison = if c.raison.is_empty() {
                r
            } else {
                format!("{} ; {r}", c.raison)
            };
        }
        Err(Fin::X(r)) => {
            c.incertain = c.envoye;
            c.raison = if c.envoye {
                format!("erreur X11 après un envoi ({r}) : peut-être parti")
            } else {
                format!("{r} : rien n'est parti")
            };
        }
    }
    c
}

impl Execution<'_> {
    /// Les contrôles entre deux pas : STOP, abandon, échéance.
    fn controle(&self) -> Result<(), Fin> {
        // STOP, ou réservation rendue pendant le geste (commande tuée puis `ecran stop`) : rien de plus ne part.
        if let Some(s) = gardes::arret_du_geste(&self.t.dossiers) {
            return Err(Fin::Stop(s));
        }
        if self.t.annule.load(Ordering::SeqCst) {
            return Err(Fin::Arret(
                "abandonné par l'orchestrateur (échéance)".into(),
            ));
        }
        if std::time::Instant::now() >= self.t.limite {
            return Err(Fin::Arret("échéance atteinte".into()));
        }
        Ok(())
    }

    fn px(&self) -> Result<(i32, i32), Fin> {
        self.x.pointeur().map_err(Fin::X)
    }

    fn sync(&self) -> Result<(), Fin> {
        self.x.synchroniser().map_err(Fin::X)
    }

    /// L'utilisateur a-t-il bougé la souris depuis la dernière action d'un agent ? (`agir._verifier_pointeur`)
    fn verifier_souris(&self, ici: (i32, i32)) -> Result<(), Fin> {
        if let Some(s) = souris_notee(&self.t.dossiers) {
            if ecart(s, ici) > SEUIL {
                let r = format!(
                    "[ecran] souris bougée par l'utilisateur ({},{} → {},{}) à {}",
                    s.0,
                    s.1,
                    ici.0,
                    ici.1,
                    heure()
                );
                gardes::poser_stop(&self.t.dossiers, &r);
                return Err(Fin::Stop(format!(
                    "la souris a bougé ({},{} → {},{}) avant l'action",
                    s.0, s.1, ici.0, ici.1
                )));
            }
        }
        Ok(())
    }

    /// La fenêtre de la cible doit être l'active, et recevoir le point (pile X11) : sinon rien ne part.
    fn verifier_fenetre(&self, point: Option<(i32, i32)>) -> Result<(), Fin> {
        if self.t.shell {
            return self.verifier_clavier_shell();
        }
        let Some(w) = self.t.wid else {
            return Ok(());
        };
        let a = x11::fenetre_active(self.x).map_err(Fin::X)?;
        if a != w {
            return Err(Fin::Arret(format!(
                "la fenêtre « {} » n'est plus l'active ({})",
                self.t.titre,
                x11::decrire_haut(self.x, a)
            )));
        }
        if let Some((px, py)) = point {
            if let Some(autre) = x11::qui_recoit(self.x, w, px, py).map_err(Fin::X)? {
                return Err(Fin::Arret(format!(
                    "le point ({px}, {py}) tombe sur {} et non sur « {} »",
                    x11::decrire_haut(self.x, autre),
                    self.t.titre
                )));
            }
        }
        Ok(())
    }

    /// Une touche destinée à gnome-shell (un menu de la barre ou du dock) : toujours AUCUNE fenêtre active, et le focus
    /// clavier X hors de toute fenêtre cliente — sinon elle partirait dans une appli (celle de l'utilisateur ?), rien ne part.
    fn verifier_clavier_shell(&self) -> Result<(), Fin> {
        let a = x11::fenetre_active(self.x).map_err(Fin::X)?;
        if a != 0 {
            return Err(Fin::Arret(format!(
                "{} est devenue la fenêtre active : la touche destinée à la barre ou au dock n'y part pas",
                x11::decrire_haut(self.x, a)
            )));
        }
        match x11::cliente_au_clavier(self.x).map_err(Fin::X)? {
            Ok(None) => Ok(()),
            Ok(Some(c)) => Err(Fin::Arret(format!(
                "le focus clavier est dans {} : la touche destinée à la barre ou au dock n'y part pas",
                x11::decrire_haut(self.x, c)
            ))),
            Err(pourquoi) => Err(Fin::Arret(format!(
                "{pourquoi} : la touche destinée à la barre ou au dock ne part pas"
            ))),
        }
    }

    /// Le pointeur en `p`, arrivée vérifiée (300 ms au plus, comme `bouger_souris`).
    fn aller(&mut self, p: (i32, i32)) -> Result<(), Fin> {
        self.x.bouger(p.0, p.1).map_err(Fin::X)?;
        // La position ATTENDUE est posée dès l'envoi : si le pointeur n'y arrive pas (l'utilisateur le tient), la fin du geste
        // compare la position finale à `p` et pose STOP au-delà de 40 px, au lieu de prendre la position de l'utilisateur
        // pour nouvelle référence (`agir.__exit__` : `attendu = self.vers`).
        self.c.position = Some(p);
        self.sync()?;
        let fin = std::time::Instant::now() + Duration::from_millis(300);
        loop {
            let ici = self.px()?;
            if ici == p {
                return Ok(());
            }
            if std::time::Instant::now() >= fin {
                let r = format!(
                    "le pointeur n'a pas atteint {},{} (resté en {},{}) — quelqu'un d'autre le tient ?",
                    p.0, p.1, ici.0, ici.1
                );
                if ecart(ici, p) > SEUIL {
                    // Au-delà du seuil, c'est un geste de l'utilisateur : STOP (le `Drop` d'`Occupe` l'écrit aussi).
                    return Err(Fin::Stop(r));
                }
                return Err(Fin::Arret(r));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Trajet progressif de la position actuelle à `vers` (accélération et décélération continues), STOP relu et
    /// position contrôlée à chaque pas : un écart est un geste de l'utilisateur (STOP posé, comme `verifier_position_souris`).
    fn trajet(
        &mut self,
        vers: (i32, i32),
        pas: u32,
        duree: Duration,
        occupe: &mut Occupe<'_>,
    ) -> Result<(), Fin> {
        let depart = self.c.position.map(Ok).unwrap_or_else(|| self.px())?;
        let debut = std::time::Instant::now();
        let mut precedent = depart;
        for i in 1..=pas {
            let cible_t = debut + duree * i;
            let attente = cible_t.saturating_duration_since(std::time::Instant::now());
            if !attente.is_zero() {
                std::thread::sleep(attente);
            }
            self.controle()?;
            occupe.rafraichir();
            let ici = self.px()?;
            if ecart(ici, precedent) > 1 {
                let r = format!(
                    "[ecran] souris déplacée pendant le trajet ({},{} → {},{}) à {}",
                    precedent.0,
                    precedent.1,
                    ici.0,
                    ici.1,
                    heure()
                );
                gardes::poser_stop(&self.t.dossiers, &r);
                return Err(Fin::Stop("souris déplacée pendant le trajet".into()));
            }
            let s = i as f64 / pas as f64;
            let k = s * s * (3.0 - 2.0 * s);
            let point = (
                (depart.0 as f64 + (vers.0 - depart.0) as f64 * k).round() as i32,
                (depart.1 as f64 + (vers.1 - depart.1) as f64 * k).round() as i32,
            );
            if point != precedent {
                self.x.bouger(point.0, point.1).map_err(Fin::X)?;
                self.sync()?;
            }
            precedent = point;
            self.c.position = Some(point);
        }
        // L'arrivée exacte.
        let ici = self.px()?;
        if ici != vers {
            return Err(Fin::Arret(format!(
                "le pointeur n'a pas atteint {},{} (en {},{})",
                vers.0, vers.1, ici.0, ici.1
            )));
        }
        Ok(())
    }

    /// Amène le pointeur en `p` : saut, ou trajet lent avec `--lent`.
    fn approcher(&mut self, p: (i32, i32), occupe: &mut Occupe<'_>) -> Result<(), Fin> {
        if self.t.lent {
            self.trajet(p, PAS_LENT, DUREE_PAS_LENT, occupe)
        } else {
            self.aller(p)
        }
    }

    /// Les keycodes (et le masque) des modificateurs de `--avec`.
    fn modificateurs(&self, clavier: &Clavier, keysyms: &[u32]) -> Result<(Vec<u8>, u16), Fin> {
        let mut kcs = vec![];
        let mut m = 0u16;
        for k in keysyms {
            let (kc, mm) = clavier.modificateur(*k).ok_or_else(|| {
                Fin::Arret(format!(
                    "modificateur {} absent de la disposition",
                    xkeysym::Keysym::new(*k).name().unwrap_or("?")
                ))
            })?;
            kcs.push(kc);
            m |= mm;
        }
        Ok((kcs, m))
    }

    fn derouler(&mut self) -> Result<(), Fin> {
        self.controle()?;
        let ici = self.px()?;
        self.depart = Some(ici);
        self.verifier_souris(ici)?;
        let clavier = self.x.lire_clavier().map_err(Fin::X)?;
        let op = self.t.op.clone();
        match op {
            Operation::Cliquer {
                point,
                bouton,
                nombre,
            } => self.cliquer(&clavier, point, bouton, nombre),
            Operation::Survoler { point } => self.survoler(point),
            Operation::Defiler {
                point,
                bouton,
                crans,
            } => self.defiler(&clavier, point, bouton, crans),
            Operation::Glisser { de, vers, vers_wid } => {
                self.glisser(&clavier, de, vers, vers_wid)
            }
            Operation::Taper { clic, avant, texte } => self.saisir(&clavier, clic, &avant, &texte),
            Operation::Touches { combos } => {
                let _en_cours = EnCours::poser(&self.t.dossiers, "touche");
                self.touches(&clavier, &combos)
            }
        }
    }

    fn cliquer(
        &mut self,
        clavier: &Clavier,
        p: (i32, i32),
        bouton: u8,
        nombre: u8,
    ) -> Result<(), Fin> {
        let (mods, _) = self.modificateurs(clavier, &self.t.avec)?;
        let mut occupe = Occupe::poser(&self.t.dossiers);
        let r = self.cliquer_dans(&mut occupe, p, bouton, nombre, &mods);
        let fin = self.px().ok();
        occupe.fermer(self.c.position, fin);
        r
    }

    fn cliquer_dans(
        &mut self,
        occupe: &mut Occupe<'_>,
        p: (i32, i32),
        bouton: u8,
        nombre: u8,
        mods: &[u8],
    ) -> Result<(), Fin> {
        self.approcher(p, occupe)?;
        self.controle()?;
        self.verifier_fenetre(Some(p))?;
        let mut tenus = Tenus::nouveau(self.x);
        for kc in mods {
            tenus.appuyer_touche(*kc).map_err(Fin::X)?;
        }
        for i in 0..nombre {
            if i > 0 {
                std::thread::sleep(ENTRE_CLICS);
            }
            tenus.appuyer_bouton(bouton).map_err(Fin::X)?;
            self.c.envoye = true;
            self.sync()?;
            std::thread::sleep(APPUI);
            tenus.relacher_bouton(bouton).map_err(Fin::X)?;
            self.sync()?;
        }
        for kc in mods.iter().rev() {
            tenus.relacher_touche(*kc).map_err(Fin::X)?;
        }
        self.sync()?;
        let ici = self.px()?;
        let avec = if self.t.avec.is_empty() {
            String::new()
        } else {
            format!(" avec {}", noms_keysyms(&self.t.avec))
        };
        let quoi = match nombre {
            2 => "double clic",
            3 => "triple clic",
            _ => "clic",
        };
        self.c.raison = format!(
            "{quoi} {}{avec} en ({}, {}) par XTest",
            nom_bouton(bouton),
            p.0,
            p.1
        );
        self.c
            .preuves
            .push(("pointeur".into(), format!("relu en ({}, {})", ici.0, ici.1)));
        Ok(())
    }

    fn survoler(&mut self, p: (i32, i32)) -> Result<(), Fin> {
        let mut occupe = Occupe::poser(&self.t.dossiers);
        let r = (|| {
            self.verifier_fenetre(Some(p))?;
            self.approcher(p, &mut occupe)?;
            self.c.envoye = true;
            Ok(())
        })();
        let fin = self.px().ok();
        occupe.fermer(self.c.position, fin);
        r?;
        let ici = fin.unwrap_or(p);
        self.c.raison = format!("pointeur posé en ({}, {}) par XTest", p.0, p.1);
        self.c.preuves.push((
            "pointeur".into(),
            format!(
                "relu en ({}, {}) ; l'effet du survol (bulle, menu) n'est PAS vérifié",
                ici.0, ici.1
            ),
        ));
        Ok(())
    }

    fn defiler(
        &mut self,
        clavier: &Clavier,
        p: (i32, i32),
        bouton: u8,
        crans: u32,
    ) -> Result<(), Fin> {
        let (mods, _) = self.modificateurs(clavier, &self.t.avec)?;
        let mut occupe = Occupe::poser(&self.t.dossiers);
        let mut faits = 0u32;
        let r = (|| {
            self.approcher(p, &mut occupe)?;
            self.controle()?;
            self.verifier_fenetre(Some(p))?;
            let mut tenus = Tenus::nouveau(self.x);
            for kc in &mods {
                tenus.appuyer_touche(*kc).map_err(Fin::X)?;
            }
            for i in 0..crans {
                if i > 0 {
                    std::thread::sleep(ENTRE_CRANS);
                    self.controle()?;
                    occupe.rafraichir();
                }
                tenus.appuyer_bouton(bouton).map_err(Fin::X)?;
                self.c.envoye = true;
                tenus.relacher_bouton(bouton).map_err(Fin::X)?;
                self.sync()?;
                faits += 1;
            }
            for kc in mods.iter().rev() {
                tenus.relacher_touche(*kc).map_err(Fin::X)?;
            }
            self.sync()
        })();
        let fin = self.px().ok();
        occupe.fermer(self.c.position, fin);
        self.c.raison = format!(
            "{faits} cran(s) de {} sur {crans} en ({}, {}) par XTest",
            nom_bouton(bouton),
            p.0,
            p.1
        );
        self.c.preuves.push((
            "molette".into(),
            format!("{faits} cran(s) sur {crans} envoyés"),
        ));
        r
    }

    /// La fenêtre qui reçoit le point d'arrivée d'un glisser doit être `vers_wid` (X11, à l'instant).
    fn verifier_arrivee(&self, vers: (i32, i32), vers_wid: Option<u32>) -> Result<(), Fin> {
        let Some(w) = vers_wid.filter(|w| *w != SHELL) else {
            return Ok(());
        };
        if let Some(autre) = x11::qui_recoit(self.x, w, vers.0, vers.1).map_err(Fin::X)? {
            return Err(Fin::Arret(format!(
                "la destination ({}, {}) tombe sur {} et non sur la fenêtre visée",
                vers.0,
                vers.1,
                x11::decrire_haut(self.x, autre)
            )));
        }
        Ok(())
    }

    fn glisser(
        &mut self,
        clavier: &Clavier,
        de: (i32, i32),
        vers: (i32, i32),
        vers_wid: Option<u32>,
    ) -> Result<(), Fin> {
        let (mods, _) = self.modificateurs(clavier, &self.t.avec)?;
        let mut occupe = Occupe::poser(&self.t.dossiers);
        let mut relache_en: Option<(i32, i32)> = None;
        let r = (|| {
            self.approcher(de, &mut occupe)?;
            self.controle()?;
            self.verifier_fenetre(Some(de))?;
            // La destination aussi, AVANT l'appui : la fenêtre qui reçoit le point d'arrivée est celle visée.
            self.verifier_arrivee(vers, vers_wid)?;
            let mut tenus = Tenus::nouveau(self.x);
            for kc in &mods {
                tenus.appuyer_touche(*kc).map_err(Fin::X)?;
            }
            tenus.appuyer_bouton(1).map_err(Fin::X)?;
            self.c.envoye = true;
            self.sync()?;
            std::thread::sleep(Duration::from_millis(80));
            let (pas, duree) = if self.t.lent {
                (PAS_LENT, DUREE_PAS_LENT)
            } else {
                (PAS_GLISSER, DUREE_PAS_GLISSER)
            };
            // Le trajet, bouton tenu : un arrêt relâche le bouton là où il est (Tenus::drop) et le dit.
            let t = self.trajet(vers, pas, duree, &mut occupe);
            if t.is_err() {
                relache_en = self.c.position;
            }
            t?;
            std::thread::sleep(Duration::from_millis(120));
            // Juste avant le relâchement : si une autre fenêtre (de l'utilisateur ?) a pris la place, on revient au départ et
            // on y relâche (le dépôt n'a pas lieu sur elle).
            if let Err(f) = self.verifier_arrivee(vers, vers_wid) {
                let retour = self.trajet(de, pas, duree, &mut occupe);
                relache_en = self.c.position;
                let _ = tenus.relacher_bouton(1);
                for kc in mods.iter().rev() {
                    let _ = tenus.relacher_touche(*kc);
                }
                let _ = self.sync();
                retour?;
                return Err(f);
            }
            tenus.relacher_bouton(1).map_err(Fin::X)?;
            for kc in mods.iter().rev() {
                tenus.relacher_touche(*kc).map_err(Fin::X)?;
            }
            self.sync()
        })();
        let fin = self.px().ok();
        occupe.fermer(self.c.position, fin);
        match (&r, relache_en) {
            (Ok(()), _) => {
                self.c.raison = format!(
                    "glissé de ({}, {}) à ({}, {}) par XTest, bouton relâché à l'arrivée",
                    de.0, de.1, vers.0, vers.1
                );
                self.c.preuves.push((
                    "pointeur".into(),
                    format!("relâché en ({}, {})", vers.0, vers.1),
                ));
            }
            (Err(_), Some(p)) => {
                self.c.raison = format!(
                    "glisser interrompu : bouton relâché en ({}, {}) avant la destination ({}, {})",
                    p.0, p.1, vers.0, vers.1
                );
            }
            _ => {}
        }
        r
    }

    /// Clic de mise au point facultatif, combinaisons préalables, puis le texte.
    fn saisir(
        &mut self,
        clavier: &Clavier,
        clic: Option<(i32, i32)>,
        avant: &[Combo],
        texte: &str,
    ) -> Result<(), Fin> {
        if let Some(obstacle) = clavier.obstacle() {
            return Err(Fin::Arret(obstacle));
        }
        // Le plan d'abord : un caractère impossible refuse tout AVANT le moindre envoi.
        let plan = entrees::planifier(texte, clavier).map_err(Fin::Arret)?;
        let libres = clavier.libres();
        let segs = entrees::segments(&plan, libres.len()).map_err(Fin::Arret)?;
        let m = texte.chars().count();
        if let Some(p) = clic {
            let mut occupe = Occupe::poser(&self.t.dossiers);
            let r = self.cliquer_dans(&mut occupe, p, 1, 1, &[]);
            let fin = self.px().ok();
            occupe.fermer(self.c.position, fin);
            r?;
            self.depart = fin;
            std::thread::sleep(Duration::from_millis(120));
        }
        let _en_cours = EnCours::poser(&self.t.dossiers, "taper");
        if !avant.is_empty() {
            self.touches(clavier, avant)?;
        }
        let mut n = 0usize;
        let r = self.frapper(clavier, &plan, &segs, libres, &mut n);
        self.c.caracteres = Some((n, m));
        let fin = format!("{n} caractère(s) sur {m} envoyé(s)");
        self.c
            .preuves
            .push(("caractères envoyés".into(), format!("{n} sur {m}")));
        let avant_txt = if clic.is_some() {
            "clic de mise au point, puis "
        } else {
            ""
        };
        self.c.raison = match &r {
            Ok(()) => format!("{avant_txt}{fin} par XTest (plan XKB, accusés par la fenêtre)"),
            Err(_) => format!("{avant_txt}{fin}"),
        };
        r
    }

    /// La frappe du plan, segment par segment (emprunts liés avant, rendus après l'accusé de la fenêtre).
    fn frapper(
        &mut self,
        clavier: &Clavier,
        plan: &[entrees::Pas],
        segs: &[std::ops::Range<usize>],
        libres: Vec<u8>,
        n: &mut usize,
    ) -> Result<(), Fin> {
        let fichier = self.t.dossiers.chemin(FICHIER_EMPRUNTS);
        let _ = entrees::reparer_emprunts(self.x, &fichier);
        let mut emprunts = Emprunts::nouveau(self.x, libres, Some(fichier));
        let mut r = Ok(());
        for (i, seg) in segs.iter().enumerate() {
            let morceau = &plan[seg.clone()];
            let syms = entrees::emprunts_de(morceau);
            let mut table = HashMap::new();
            if !syms.is_empty() {
                if i > 0 {
                    // Les touches d'avant doivent être traduites avant de réattribuer les keycodes.
                    self.accuser();
                }
                table = match emprunts.lier(&syms) {
                    Ok(t) => t,
                    Err(e) => {
                        r = Err(Fin::X(e));
                        break;
                    }
                };
            }
            r = self.frapper_segment(clavier, morceau, &table, n);
            if r.is_err() {
                break;
            }
        }
        // L'accusé de la fenêtre, puis les keycodes rendus (même après un arrêt).
        if self.c.envoye {
            let a = self.accuser();
            self.c.preuves.push(("accusé".into(), a));
        }
        if let Err(e) = emprunts.rendre() {
            self.c
                .preuves
                .push(("emprunts".into(), format!("restitution incomplète : {e}")));
        }
        r
    }

    fn frapper_segment(
        &mut self,
        clavier: &Clavier,
        morceau: &[entrees::Pas],
        table: &HashMap<u32, u8>,
        n: &mut usize,
    ) -> Result<(), Fin> {
        let etat0 = clavier.etat;
        for paquet in morceau.chunks(PAQUET) {
            self.controle()?;
            self.verifier_fenetre(None)?;
            self.verifier_clavier(etat0)?;
            self.verifier_pointeur_immobile()?;
            let mut tenus = Tenus::nouveau(self.x);
            let mut dans_paquet = 0usize;
            for pas in paquet {
                match &pas.frappe {
                    None => {}
                    Some(Frappe::Appui(a)) => {
                        for m in &a.modificateurs {
                            tenus.appuyer_touche(*m).map_err(Fin::X)?;
                        }
                        tenus.appuyer_touche(a.kc).map_err(Fin::X)?;
                        self.c.envoye = true;
                        tenus.relacher_touche(a.kc).map_err(Fin::X)?;
                        for m in a.modificateurs.iter().rev() {
                            tenus.relacher_touche(*m).map_err(Fin::X)?;
                        }
                    }
                    Some(Frappe::Emprunt(k)) => {
                        let kc = *table
                            .get(k)
                            .ok_or_else(|| Fin::Arret("keycode prêté introuvable".into()))?;
                        tenus.appuyer_touche(kc).map_err(Fin::X)?;
                        self.c.envoye = true;
                        tenus.relacher_touche(kc).map_err(Fin::X)?;
                    }
                }
                dans_paquet += pas.caracteres;
            }
            // Le serveur a traité le paquet : ces caractères sont partis.
            self.sync()?;
            *n += dans_paquet;
            std::thread::sleep(ENTRE_PAQUETS);
        }
        Ok(())
    }

    /// L'état XKB ne doit pas changer pendant une frappe (groupe, verrous, touche tenue par quelqu'un).
    fn verifier_clavier(&self, avant: entrees::EtatClavier) -> Result<(), Fin> {
        let e = self.x.etat_clavier().map_err(Fin::X)?;
        if let Some(o) = entrees::obstacle(&e) {
            return Err(Fin::Arret(o));
        }
        if e.groupe != avant.groupe {
            return Err(Fin::Arret(format!(
                "la disposition du clavier a changé pendant la frappe (groupe {} → {})",
                avant.groupe, e.groupe
            )));
        }
        Ok(())
    }

    /// Pendant une frappe le pointeur ne bouge pas : s'il bouge, c'est l'utilisateur (STOP, comme `pointeur_devie`).
    fn verifier_pointeur_immobile(&self) -> Result<(), Fin> {
        let Some(d) = self.depart else {
            return Ok(());
        };
        let ici = self.px()?;
        if ecart(ici, d) > SEUIL {
            let r = format!(
                "[ecran] souris bougée par l'utilisateur pendant la frappe ({},{} → {},{}) à {}",
                d.0,
                d.1,
                ici.0,
                ici.1,
                heure()
            );
            gardes::poser_stop(&self.t.dossiers, &r);
            return Err(Fin::Stop("souris bougée pendant la frappe".into()));
        }
        Ok(())
    }

    /// L'accusé `_NET_WM_PING` de la fenêtre (elle a traduit tout ce qui précède), ou une attente bornée.
    fn accuser(&self) -> String {
        let Some(w) = self.t.wid else {
            std::thread::sleep(SANS_ACCUSE);
            return format!(
                "pas de fenêtre : attente fixe de {} ms",
                SANS_ACCUSE.as_millis()
            );
        };
        match self.x.ping(w, ACCUSE) {
            Ok(Some(true)) => "la fenêtre a répondu au _NET_WM_PING : touches traduites".into(),
            Ok(Some(false)) => format!(
                "pas de réponse au _NET_WM_PING en {} ms",
                ACCUSE.as_millis()
            ),
            Ok(None) | Err(_) => {
                std::thread::sleep(SANS_ACCUSE);
                format!(
                    "fenêtre sans _NET_WM_PING : attente fixe de {} ms",
                    SANS_ACCUSE.as_millis()
                )
            }
        }
    }

    /// Les combinaisons (`ctrl+l`, `Return`…), une par une, STOP relu entre deux.
    fn touches(&mut self, clavier: &Clavier, combos: &[Combo]) -> Result<(), Fin> {
        if let Some(o) = entrees::obstacle_touches(&clavier.etat) {
            return Err(Fin::Arret(o));
        }
        let mut faites = 0usize;
        let fichier = self.t.dossiers.chemin(FICHIER_EMPRUNTS);
        let _ = entrees::reparer_emprunts(self.x, &fichier);
        let mut emprunts = Emprunts::nouveau(self.x, clavier.libres(), Some(fichier));
        let mut emprunte = false;
        let r = (|| {
            for (i, c) in combos.iter().enumerate() {
                if i > 0 {
                    std::thread::sleep(ENTRE_COMBOS);
                }
                self.controle()?;
                self.verifier_pointeur_immobile()?;
                // Avant CHAQUE combinaison : un `ctrl+w` qui ferme la fenêtre, un `alt+F4`, donne le focus à une autre
                // fenêtre (celle de l'utilisateur ?) ; la suivante n'y part jamais (`ecran.py` revérifiait à chaque touche).
                // Pour changer de fenêtre exprès : deux appels `touche`, séparés par `ecran fenetre`.
                self.verifier_fenetre(None)?;
                let (mods, masque) = self.modificateurs(clavier, &c.modificateurs)?;
                let mut tenus = Tenus::nouveau(self.x);
                let frappe = clavier.plan_keysym(c.touche, masque);
                let (kc, plus) = match frappe {
                    Frappe::Appui(a) => (a.kc, a.modificateurs),
                    Frappe::Emprunt(k) => {
                        if emprunte && self.c.envoye {
                            // Le symbole prêté précédent doit être traduit avant de réattribuer le keycode.
                            let _ = self.accuser();
                        }
                        emprunte = true;
                        let t = emprunts.lier(&[k]).map_err(Fin::X)?;
                        (
                            *t.get(&k)
                                .ok_or_else(|| Fin::Arret("keycode prêté introuvable".into()))?,
                            vec![],
                        )
                    }
                };
                for m in mods.iter().chain(plus.iter()) {
                    tenus.appuyer_touche(*m).map_err(Fin::X)?;
                }
                tenus.appuyer_touche(kc).map_err(Fin::X)?;
                self.c.envoye = true;
                tenus.relacher_touche(kc).map_err(Fin::X)?;
                for m in mods.iter().chain(plus.iter()).rev() {
                    tenus.relacher_touche(*m).map_err(Fin::X)?;
                }
                self.sync()?;
                faites += 1;
            }
            Ok(())
        })();
        if emprunte && self.c.envoye {
            // Un symbole prêté doit être traduit avant d'être rendu.
            let _ = self.accuser();
        }
        let _ = emprunts.rendre();
        let noms = combos.iter().map(nom_combo).collect::<Vec<_>>().join(" ");
        self.c.preuves.push((
            "touches".into(),
            format!("{faites} combinaison(s) sur {} : {noms}", combos.len()),
        ));
        if self.c.raison.is_empty() {
            self.c.raison = format!(
                "{faites} combinaison(s) sur {} envoyée(s) par XTest",
                combos.len()
            );
        }
        r
    }
}

fn noms_keysyms(k: &[u32]) -> String {
    k.iter()
        .map(|k| {
            xkeysym::Keysym::new(*k)
                .name()
                .map(|n| n.trim_start_matches("XK_").to_string())
                .unwrap_or_else(|| format!("{k:#x}"))
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn nom_combo(c: &Combo) -> String {
    let mut v = c.modificateurs.clone();
    v.push(c.touche);
    noms_keysyms(&v)
}

// ---------------------------------------------------------------------------------------------------------------
// Pour la commande (`ecran fenetre MOTIF|0xID`, `ecran lancer`) : activation et placement, sans geste.
// Ces fonctions n'appliquent AUCUN garde-fou : la route qui les appelle contrôle STOP, réservation et fenêtres de
// l'utilisateur (`gardes`), comme pour un geste.

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// Une fenêtre désignée par `0x…` (wid) ou par un motif (sous-chaîne du titre ou de la classe, sans casse).
pub async fn trouver_fenetre(
    partage: &crate::Partage,
    motif: &str,
) -> Result<(u32, String), String> {
    let m = motif.trim();
    if m.is_empty() {
        return Err("motif de fenêtre vide".into());
    }
    let b = partage.read().await;
    if let Some(h) = m.strip_prefix("0x").or_else(|| m.strip_prefix("0X")) {
        let w = u32::from_str_radix(h, 16)
            .map_err(|_| format!("identifiant de fenêtre illisible : {m}"))?;
        return b
            .fenetres
            .get(&w)
            .filter(|f| f.wid != SHELL)
            .map(|f| (f.wid, f.titre.clone()))
            .ok_or_else(|| format!("fenêtre {m} inconnue"));
    }
    let bas = m.to_lowercase();
    let trouvees: Vec<(u32, String)> = b
        .fenetres
        .values()
        .filter(|f| f.wid != SHELL)
        .filter(|f| f.titre.to_lowercase().contains(&bas) || f.app.to_lowercase().contains(&bas))
        .map(|f| (f.wid, f.titre.clone()))
        .collect();
    if let Some(exacte) = trouvees.iter().find(|(_, t)| t.to_lowercase() == bas) {
        return Ok(exacte.clone());
    }
    match trouvees.len() {
        0 => Err(format!("aucune fenêtre ne correspond à « {m} »")),
        1 => Ok(trouvees[0].clone()),
        n => Err(format!(
            "{n} fenêtres correspondent à « {m} » : {}",
            trouvees
                .iter()
                .map(|(w, t)| format!("{w:#x} « {t} »"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// `ecran fenetre MOTIF|0xID` : active la fenêtre (EWMH `_NET_ACTIVE_WINDOW`) et CONFIRME qu'elle est l'active.
pub async fn activer_fenetre(
    milieu: &'static crate::milieu::Milieu,
    partage: &crate::Partage,
    motif: &str,
    echeance: Instant,
) -> Result<x11::Activation, String> {
    let (w, _) = trouver_fenetre(partage, motif).await?;
    let d = milieu.display.clone();
    let lim = echeance.into_std();
    bloquant(echeance, move || {
        let x = ConnexionX::ouvrir(d.as_deref())?;
        x.borner(Some(lim + Duration::from_millis(150)));
        x11::activer_et_confirmer(&x, w, lim)
    })
    .await
    .unwrap_or_else(|| Err("activation : pas de réponse avant l'échéance".into()))
}

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// Ce que [`placer_fenetre`] a fait.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Placement {
    pub wid: u32,
    pub bureau: Option<u32>,
    pub agrandie: bool,
    pub activee: Option<x11::Activation>,
}

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// `ecran lancer` (bureau du pilote) : envoie la fenêtre sur `bureau`, l'agrandit, l'active ; chaque étape confirmée.
pub async fn placer_fenetre(
    milieu: &'static crate::milieu::Milieu,
    wid: u32,
    bureau: Option<u32>,
    agrandir: bool,
    activer: bool,
    echeance: Instant,
) -> Result<Placement, String> {
    let d = milieu.display.clone();
    let lim = echeance.into_std();
    bloquant(echeance, move || {
        let x = ConnexionX::ouvrir(d.as_deref())?;
        x.borner(Some(lim + Duration::from_millis(150)));
        if let Some(n) = bureau {
            x11::deplacer_vers_bureau(&x, wid, n)?;
        }
        if agrandir {
            x11::agrandir(&x, wid)?;
        }
        let activee = if activer {
            Some(x11::activer_et_confirmer(&x, wid, lim)?)
        } else {
            None
        };
        Ok(Placement {
            wid,
            bureau,
            agrandie: agrandir,
            activee,
        })
    })
    .await
    .unwrap_or_else(|| Err("placement : pas de réponse avant l'échéance".into()))
}

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// Le bureau courant et le nombre de bureaux (`_NET_CURRENT_DESKTOP`, `_NET_NUMBER_OF_DESKTOPS`).
pub async fn bureaux(
    milieu: &'static crate::milieu::Milieu,
    echeance: Instant,
) -> Result<(Option<u32>, Option<u32>), String> {
    let d = milieu.display.clone();
    bloquant(echeance, move || {
        let x = ConnexionX::ouvrir(d.as_deref())?;
        x11::bureaux(&x)
    })
    .await
    .unwrap_or_else(|| Err("bureaux : pas de réponse avant l'échéance".into()))
}

#[allow(dead_code)] // interface pour le module commande (docs/INTERFACES.md § 4.3)
/// Les trois zones de l'écran à l'instant (zone de travail, barre du haut, dock à sa taille lue si connue).
pub async fn zones(
    milieu: &'static crate::milieu::Milieu,
    partage: &crate::Partage,
    echeance: Instant,
) -> Result<Zones, String> {
    let d = milieu.display.clone();
    let (l, h, travail) = bloquant(echeance, move || {
        let x = ConnexionX::ouvrir(d.as_deref())?;
        Ok::<_, String>((x.largeur, x.hauteur, x11::zone_de_travail(&x)?))
    })
    .await
    .unwrap_or_else(|| Err("zones : pas de réponse avant l'échéance".into()))?;
    let z0 = x11::calculer_zones(l, h, travail, None);
    let lu = match z0.dock {
        Some(bande) => dock_lu(&*partage.read().await, bande),
        None => None,
    };
    Ok(x11::calculer_zones(l, h, travail, lu))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::{Livraison, Saisie};

    /// Un barreau sans affichage ni lecteur : seuls les refus d'avant toute connexion X11 sont atteignables.
    fn barreau_sans_ecran(b: Barreau, display: Option<&str>) -> Physique {
        let t = tempfile::tempdir().expect("tmp").keep();
        let milieu: &'static crate::milieu::Milieu = Box::leak(Box::new(crate::milieu::Milieu {
            display: display.map(str::to_string),
            dossiers: Dossiers {
                etat: t.join("etat"),
                reel: t.join("reel"),
            },
            essai: true,
            port: 8999,
            ports_cdp: vec![],
            cdp_ecartes: vec![],
            ports_utilisateur: vec![],
            bus_atspi: std::sync::Mutex::new(None),
        }));
        let (lecteur, _rx) = mpsc::channel(1);
        Physique {
            barreau: b,
            milieu,
            partage: Arc::new(tokio::sync::RwLock::new(crate::modele::Bureau::nouveau())),
            lecteur,
        }
    }

    fn clic() -> Geste {
        Geste::Cliquer {
            bouton: Bouton::Gauche,
            nombre: 1,
        }
    }

    #[tokio::test]
    async fn refus_avant_toute_connexion() {
        let echeance = Instant::now() + Duration::from_secs(2);
        let mut c = Candidat::vide();
        c.role = "point".into();
        c.boite = Some(Boite {
            x: 10,
            y: 10,
            w: 1,
            h: 1,
        });
        // Sans affichage : rien ne part.
        let p = barreau_sans_ecran(Barreau::A3Physique, None);
        let t = p.faire(&clic(), &c, &Options::default(), echeance).await;
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        assert!(t.raison.contains("pas d'affichage"), "{}", t.raison);
        // A5 sans témoin : refusé, même avec un affichage (aucune connexion n'est ouverte avant ce refus).
        let p = barreau_sans_ecran(Barreau::A5PhysiqueQwen, Some(":999"));
        c.source = Some(Barreau::P4Qwen);
        c.cle = Some("qwen|1|0|0|OK".into());
        let t = p.faire(&clic(), &c, &Options::default(), echeance).await;
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        assert!(t.raison.contains("sans témoin"), "{}", t.raison);
        // Avec un témoin, les autres refus d'avant connexion.
        c.temoin = Some("texte lu sous le point : OK".into());
        // Lectures et gestes sans chemin souris : non envoyés, avec la raison.
        let t = p
            .faire(&Geste::Lire, &c, &Options::default(), echeance)
            .await;
        assert!(t.raison.contains("lecture"), "{}", t.raison);
        let t = p
            .faire(&Geste::Montrer, &c, &Options::default(), echeance)
            .await;
        assert!(t.raison.contains("pas encore de chemin"), "{}", t.raison);
        // Noms inconnus : refus d'usage (code 1), rien n'est parti.
        let o = Options {
            avec: vec!["hyperespace".into()],
            ..Default::default()
        };
        let t = p.faire(&clic(), &c, &o, echeance).await;
        assert_eq!((t.effet, t.code_refus), (Effet::Refuse, Some(Code::Usage)));
        let touche = Geste::Touche {
            combos: vec!["ctrl+toucheinconnue".into()],
        };
        let t = p.faire(&touche, &c, &Options::default(), echeance).await;
        assert_eq!(t.code_refus, Some(Code::Usage));
        // `--coller` ne va qu'avec `taper` (finitions du 12/11 : porté) : pour un autre geste, rien ne part.
        let o = Options {
            coller: true,
            ..Default::default()
        };
        let t = p.faire(&clic(), &c, &o, echeance).await;
        assert!(t.raison.contains("presse-papiers"), "{}", t.raison);
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        // Un candidat sans fenêtre qui n'est pas un point : rien n'est parti.
        let t = p.faire(&clic(), &c, &Options::default(), echeance).await;
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        assert!(t.raison.contains("sans fenêtre"), "{}", t.raison);
    }

    /// Défaut 2 de l'écran réel (12/11) : la fenêtre de travail est gnome-shell (un menu de la barre tient le clavier,
    /// aucune fenêtre d'appli active). Avant, toute touche y était refusée (« aucune fenêtre de travail active ») ; Échap
    /// passe désormais jusqu'au contrôle du serveur X. Rien d'autre : ni texte, ni raccourci, ni touche qui parcourt ou
    /// actionne un menu du shell (relecture adverse du 03/12 : `Up Return` dans le menu d'une icône du dock choisit
    /// « Quitter N fenêtres », qui ferme aussi les fenêtres de l'utilisateur de la même appli).
    #[tokio::test]
    async fn clavier_du_shell_seulement_echap() {
        let echeance = Instant::now() + Duration::from_secs(2);
        let p = barreau_sans_ecran(Barreau::A3Physique, Some(":999"));
        let mut c = Candidat::vide();
        c.role = "fenêtre".into();
        c.wid = Some(SHELL);
        c.fenetre = Some(TITRE_SHELL.into());
        let touche = |k: &[&str]| Geste::Touche {
            combos: k.iter().map(|s| s.to_string()).collect(),
        };
        for k in [&["Escape"][..], &["Echap"], &["Escape", "Escape"]] {
            let t = p.faire(&touche(k), &c, &Options::default(), echeance).await;
            // L'affichage « :999 » n'existe pas : la connexion X échoue, rien ne part — mais aucun refus avant elle.
            assert_eq!(t.livraison, Livraison::NonEnvoye, "{k:?}");
            assert_ne!(t.effet, Effet::Refuse, "{k:?} : {}", t.raison);
            assert!(!t.raison.contains("aucune fenêtre de travail"), "{k:?} : {}", t.raison);
            assert!(t.raison.contains("X11"), "{k:?} : {}", t.raison);
        }
        let avec_ctrl = Options {
            avec: vec!["ctrl".into()],
            ..Default::default()
        };
        let mut refuses = vec![
            (taper("bonjour"), Options::default(), "aucun texte"),
            (touche(&["a"]), Options::default(), "seule Échap (Escape) y va"),
            (touche(&["Escape", "ctrl+q"]), Options::default(), "seule Échap (Escape) y va"),
            (touche(&["Escape"]), avec_ctrl, "sans modificateur"),
        ];
        for k in [
            &["Up", "Return"][..],
            &["Down", "Return"],
            &["Return"],
            &["KP_Enter"],
            &["shift+Tab"],
            &["Tab"],
            &["Left"],
            &["Right"],
            &["Escape", "Down"],
        ] {
            refuses.push((touche(k), Options::default(), "seule Échap (Escape) y va"));
        }
        for (g, o, attendu) in refuses {
            let t = p.faire(&g, &c, &o, echeance).await;
            assert_eq!(
                (t.effet, t.code_refus, t.livraison),
                (Effet::Refuse, Some(Code::Usage), Livraison::NonEnvoye),
                "{g:?} : {}",
                t.raison
            );
            assert!(t.raison.contains(attendu), "{g:?} : {}", t.raison);
        }
    }

    /// Relecture du 11/11 : une table « position + texte → 60 s » refusait un second clic légitime sur le même bouton
    /// après une relecture fraîche. L'usage unique porte sur le relevé (`vision::consommer`) : une cible déjà
    /// actionnée n'est plus refusée d'avance, elle va jusqu'à sa capture liée.
    #[tokio::test]
    async fn a4_usage_unique_par_le_releve_pas_par_la_position() {
        let p = barreau_sans_ecran(Barreau::A4PhysiqueTexte, Some(":999"));
        let mut c = Candidat::vide();
        c.source = Some(Barreau::P3Texte);
        c.cle = Some("ocr|5|1|2|3|4|OK".into());
        c.wid = Some(5);
        c.boite = Some(Boite {
            x: 1,
            y: 2,
            w: 3,
            h: 4,
        });
        for _ in 0..2 {
            let t = p
                .faire(
                    &clic(),
                    &c,
                    &Options::default(),
                    Instant::now() + Duration::from_secs(2),
                )
                .await;
            assert_eq!(t.livraison, Livraison::NonEnvoye);
            assert!(!t.raison.contains("usage unique"), "{}", t.raison);
        }
        // Taper ou remplir sur une cible lue sur l'image : jamais (rien ne prouve un champ).
        let t = p
            .faire(
                &taper("DUPONT"),
                &c,
                &Options::default(),
                Instant::now() + Duration::from_secs(2),
            )
            .await;
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        assert!(t.raison.contains("rien ne prouve que c'est un champ"), "{}", t.raison);
    }

    fn taper(t: &str) -> Geste {
        Geste::Taper {
            texte: Saisie::Texte(t.into()),
        }
    }

    fn remplir(t: &str, secret: bool) -> Geste {
        Geste::Remplir {
            valeur: Saisie::Texte(t.into()),
            secret,
            mode: ModeRemplir::Remplacer,
            multiligne: false,
        }
    }

    fn base() -> Tentative {
        Tentative::envoye(Effet::EnvoyeNonVerifie, "x")
    }

    #[test]
    fn compte_rendu_vers_tentative() {
        let rien = Compte {
            raison: "fenêtre changée".into(),
            ..Default::default()
        };
        assert_eq!(tentative_de(rien).livraison, Livraison::NonEnvoye);
        let stop = Compte {
            stop: Some("[cadre] x".into()),
            raison: "arrêté".into(),
            ..Default::default()
        };
        let t = tentative_de(stop);
        assert_eq!(
            (t.effet, t.code_refus),
            (Effet::Refuse, Some(Code::Stop)),
            "STOP avant envoi"
        );
        let partiel = Compte {
            envoye: true,
            stop: Some("[cadre] x".into()),
            caracteres: Some((120, 2000)),
            raison: "120 sur 2000".into(),
            ..Default::default()
        };
        let t = tentative_de(partiel);
        assert_eq!(
            (t.livraison, t.effet),
            (Livraison::Envoye, Effet::Partiel),
            "STOP au milieu : partiel"
        );
        let incertain = Compte {
            envoye: true,
            incertain: true,
            ..Default::default()
        };
        assert_eq!(tentative_de(incertain).livraison, Livraison::PeutEtreEnvoye);
        let fait = Compte {
            envoye: true,
            complet: true,
            ..Default::default()
        };
        assert_eq!(
            tentative_de(fait).effet,
            Effet::EnvoyeNonVerifie,
            "jamais « vérifié » sans relecture"
        );
    }

    #[test]
    fn saisie_relue_conforme_ou_partielle() {
        let t = juger_saisie(
            base(),
            &taper("Bonjour"),
            "Bonjour",
            Some(""),
            Some("Bonjour"),
            false,
        );
        assert_eq!(t.effet, Effet::Verifie);
        let t = juger_saisie(
            base(),
            &taper("Bonjour"),
            "Bonjour",
            Some("x"),
            Some("x"),
            false,
        );
        assert_eq!(t.effet, Effet::SansEffetProbable);
        let t = juger_saisie(
            base(),
            &taper("Bonjour"),
            "Bonjour",
            Some(""),
            Some("Bjour"),
            false,
        );
        assert_eq!(t.effet, Effet::Partiel, "caractères perdus");
        let t = juger_saisie(base(), &taper("(a"), "(a", Some(""), Some("(a)x"), false);
        assert_eq!(
            t.effet,
            Effet::Verifie,
            "l'appli complète la parenthèse : le tapé y est"
        );
        let t = juger_saisie(base(), &taper("a"), "a", None, None, false);
        assert_eq!(
            t.effet,
            Effet::EnvoyeNonVerifie,
            "rien de relu : non vérifié"
        );
    }

    #[test]
    fn secret_juge_par_sa_longueur_sans_jamais_la_recopier() {
        let t = juger_saisie(
            base(),
            &remplir("motdepasse", true),
            "motdepasse",
            Some(""),
            Some("••••••••••"),
            true,
        );
        assert_eq!(t.effet, Effet::Verifie);
        let tout = format!("{} {:?}", t.raison, t.preuves);
        assert!(!tout.contains("motdepasse"), "{tout}");
        let t = juger_saisie(
            base(),
            &remplir("motdepasse", true),
            "motdepasse",
            Some(""),
            Some("•••"),
            true,
        );
        assert_eq!(t.effet, Effet::Partiel);
    }

    #[test]
    fn remplacer_compare_apres_normalisation() {
        let t = juger_saisie(
            base(),
            &remplir("12 €", false),
            "12 €",
            Some("ancien"),
            Some("12\u{a0}€"),
            false,
        );
        assert_eq!(t.effet, Effet::Verifie);
    }

    #[test]
    fn dock_lu_dans_l_arbre_du_shell() {
        let mut b = crate::modele::Bureau::nouveau();
        let mut f = crate::modele::Fenetre::nouvelle(
            SHELL,
            "gnome-shell".into(),
            "gnome-shell".into(),
            None,
            None,
        );
        let el = |x: i32, y: i32, w: i32, h: i32| Element {
            id: "e1".into(),
            cle_source: String::new(),
            role: "bouton".into(),
            role_atspi: String::new(),
            nom: "Fichiers".into(),
            texte: None,
            valeur: None,
            etats: vec![],
            x,
            y,
            w,
            h,
            parent: None,
            profondeur: 0,
            enfants: 0,
            source: "atspi".into(),
            identite: "native".into(),
            visible_source: true,
            hors_vue: false,
            wid: "shell".into(),
            actions: vec![],
            interfaces: vec![],
            libelle: None,
            description: None,
        };
        f.elements = vec![
            el(1000, 1380, 60, 56),
            el(1070, 1380, 60, 56),
            el(0, 0, 2560, 1440), // la scène entière : ignorée
            el(10, 5, 80, 20),    // dans la barre : ignoré
        ];
        b.fenetres.insert(SHELL, f);
        let bande = Boite {
            x: 0,
            y: 1373,
            w: 2560,
            h: 67,
        };
        assert_eq!(
            dock_lu(&b, bande),
            Some(Boite {
                x: 1000,
                y: 1380,
                w: 130,
                h: 56
            })
        );
    }

    #[test]
    fn fichiers_d_etat_comme_l_ancien_outil() {
        let t = tempfile::tempdir().expect("tmp");
        let d = Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        {
            let o = Occupe::poser(&d);
            let pid = std::fs::read_to_string(d.chemin("occupe")).expect("occupe");
            assert_eq!(pid, std::process::id().to_string());
            o.fermer(Some((100, 200)), Some((100, 200)));
        }
        assert!(!d.chemin("occupe").exists(), "occupe effacé");
        assert_eq!(
            std::fs::read_to_string(d.chemin("souris")).expect("souris"),
            "100 200"
        );
        assert!(!d.chemin("stop").exists());
        {
            let o = Occupe::poser(&d);
            o.fermer(Some((100, 200)), Some((400, 200)));
        }
        let stop = std::fs::read_to_string(d.chemin("stop")).expect("stop posé");
        assert!(
            stop.starts_with("[ecran] souris bougée par l'utilisateur pendant l'action"),
            "{stop}"
        );
        assert_eq!(
            std::fs::read_to_string(d.chemin("souris")).expect("souris"),
            "100 200",
            "inchangé"
        );
        {
            let _e = EnCours::poser(&d, "taper");
            assert_eq!(
                std::fs::read_to_string(d.chemin("en-cours")).expect("en-cours"),
                format!("taper {}", std::process::id())
            );
        }
        assert!(!d.chemin("en-cours").exists());
        assert_eq!(souris_notee(&d), Some((100, 200)));
    }

    #[test]
    fn boites_et_etats_relus() {
        let v = serde_json::json!({"id": "e5", "x": 10, "y": 20, "w": 30, "h": 40, "etats": ["coché", "focus"]});
        assert_eq!(boite_de(&v).map(|b| b.centre()), Some((25, 40)));
        assert_eq!(
            etats_de(Some(&v)),
            Some(vec!["coché".to_string(), "focus".to_string()])
        );
        let vide = serde_json::json!({"x": 10, "y": 20, "w": 0, "h": 40});
        assert_eq!(boite_de(&vide), None);
    }
}
