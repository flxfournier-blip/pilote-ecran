//! Barreaux AT-SPI : P2 (trouver dans l'arbre d'accessibilité) et A1 (action sémantique, SANS souris).
//!
//! PROPRIÉTAIRE : module « atspi » (avec `arbre.rs` et `modele.rs`). Voir `docs/INTERFACES.md` § atspi.
//!
//! Tout passe par le canal du lecteur (`Ressources::lecteur`, point E1 de la carte 02 § 14.3) : les demandes
//! d'action sont sérialisées avec les lectures, exécutées par le seul détenteur du bus, de `racines` et des
//! empreintes. Une demande abandonnée par l'orchestrateur (échéance) n'est JAMAIS exécutée si elle n'a pas démarré
//! ([`super::Jeton`]) ; démarrée puis trop longue, elle est « peut-être partie ».
//!
//! P2 ([`trouver_dans_lecteur`]) : `@"texte"` contre le nom, le libellé associé (`labelled-by`), le texte et la
//! description des objets AT-SPI du modèle, la fenêtre active relue à l'instant d'abord ; clés de bus SEULEMENT.
//! Jumeaux imbriqués (le bouton « 6 » et son label « 6 ») réduits à l'élément extérieur, éléments actionnables
//! préférés ; plusieurs restants : tous rendus avec leur contexte (l'orchestrateur liste, ou prend `--n K`).
//!
//! A1 ([`faire_dans_lecteur`]) : l'objet est relu frais (vivant, même rôle, affiché, activé, pas derrière une boîte
//! modale), puis UN geste sémantique : action choisie par son NOM (`NActions` + `GetName(i)`, revalidé juste avant
//! `DoAction`, jamais l'indice 0 par défaut, jamais `doDefault`), `EditableText`, `Value`, `Selection`, `ScrollTo`.
//! L'effet se juge par une relecture : atteint → vérifié ; inchangé seulement après stabilité (`verifier::STABILITE`,
//! trois lectures égales) → sans effet probable ; un `true` d'API n'est jamais une preuve (I8).
//!
//! Livraison (non négociable, `echelle::decider`) : erreur AVANT envoi ou refus de la méthode par l'application
//! (méthode, interface, objet inconnus, arguments) = `non_envoye` ; `NoReply`, délai ou erreur de transport PENDANT
//! l'appel = `peut_etre`, jamais rejoué.
//!
//! Inspiration (idées, code réécrit) : agent-desktop 1.2.0 (Apache-2.0) — table ordonnée de verbes par geste
//! (`crates/linux/src/tree/capabilities/action_names.rs`), classement des erreurs D-Bus (`actions/write/mutation.rs`),
//! bascule interne d'un bouton à popup (`actions/click.rs`), preuve comptée de `SelectChild` sur GTK4
//! (`actions/select/select_index.rs`) ; mesures du poste (cartes 06, 09, 10 ; banc 91 le 11/11/2026). Voir NOTICE.md.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use atspi::{
    CoordType, Interface, InterfaceSet, ObjectRef, ObjectRefOwned, Role, ScrollType, State,
    StateSet,
};
use ecran_commun::{
    Apparu, Barreau, Bouton, Cible, Code, Effet, Geste, ModeRemplir, Options, Zone,
};
use tokio::sync::oneshot;
use tokio::time::Instant;
use zbus::names::UniqueName;
use zbus::zvariant::ObjectPath;

use super::verifier::{LECTURES_EGALES, PAS, STABILITE};
use super::{par_canal, Agir, Candidat, Fut, Jeton, Percevoir, Ressources, Tentative, Trouvaille};
use crate::arbre::{self, Demande, Lecteur};
use crate::modele::{maintenant, Bureau, Element, Wid, SHELL};

/// Ce que l'orchestrateur demande au lecteur AT-SPI.
#[allow(clippy::large_enum_variant)] // une demande à la fois par action : la taille ne pèse pas
pub enum DemandeAtspi {
    Trouver {
        cible: Cible,
        echeance: Instant,
        jeton: Jeton,
        repondre: oneshot::Sender<Trouvaille>,
    },
    Faire {
        geste: Geste,
        candidat: Candidat,
        options: Options,
        echeance: Instant,
        jeton: Jeton,
        repondre: oneshot::Sender<Tentative>,
    },
}

/// Le STOP relu À L'INSTANT du geste (fichier `stop` du dossier d'état, et du dossier réel quand il est détourné) :
/// une demande qui a attendu dans la file du lecteur (lecture DevTools, OCR, œil) ne part jamais sous STOP (L001).
/// Sans milieu installé (tests unitaires), rien à relire.
pub(crate) fn stop_a_l_instant() -> Option<String> {
    let m = crate::milieu::get()?;
    // STOP, ou réservation rendue pendant le geste (commande tuée puis `ecran stop`) : rien ne part.
    super::gardes::arret_du_geste(&m.dossiers)
}

/// Le refus d'un geste sous STOP, rien n'est parti.
fn refus_stop(s: &str) -> Tentative {
    Tentative::refus(
        Code::Stop,
        format!("ARRÊTÉ : {s} — rien n'est exécuté (STOP relu au moment du geste)"),
    )
}

/// Servi par la boucle du lecteur (`arbre.rs`, `repondre`), entre deux lectures.
/// Invariant : une demande dont le jeton ne démarre pas (appelant parti) n'est pas exécutée.
pub async fn servir(lecteur: &mut Lecteur, d: DemandeAtspi) {
    match d {
        DemandeAtspi::Trouver {
            cible,
            echeance,
            jeton,
            repondre,
        } => {
            if !jeton.demarrer() || repondre.is_closed() {
                return;
            }
            let t = trouver_dans_lecteur(lecteur, &cible, echeance).await;
            let _ = repondre.send(t);
        }
        DemandeAtspi::Faire {
            geste,
            candidat,
            options,
            echeance,
            jeton,
            repondre,
        } => {
            if !jeton.demarrer() || repondre.is_closed() {
                return;
            }
            // La demande a pu attendre son tour plusieurs secondes : STOP relu avant tout.
            if let Some(s) = stop_a_l_instant() {
                let _ = repondre.send(refus_stop(&s));
                return;
            }
            let t = faire_dans_lecteur(lecteur, &geste, &candidat, &options, echeance).await;
            let _ = repondre.send(t);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Délais. Le canal du lecteur coupe à l'échéance exacte (`par_canal`) : on finit AVANT, avec une marge.

/// Marge gardée avant l'échéance de l'orchestrateur pour rendre soi-même la réponse.
const MARGE: Duration = Duration::from_millis(150);
/// Une lecture D-Bus.
const D_LECTURE: Duration = Duration::from_millis(400);
/// L'appel qui porte le geste (`DoAction`, `SetTextContents`…) : une appli chargée peut mettre du temps à répondre.
const D_GESTE: Duration = Duration::from_millis(2000);
/// En dessous de ce temps restant, aucun geste n'est envoyé : on ne saurait pas le relire.
const MIN_POUR_GESTE: Duration = Duration::from_millis(300);
/// Une relecture de la fenêtre pendant l'observation.
const D_FENETRE: Duration = Duration::from_millis(1500);
/// Budget de P2 dans l'échelle (attente de la file du lecteur comprise).
const P2_MAX: Duration = Duration::from_secs(4);
/// Attente des options d'une liste qu'on vient de dérouler (popover GTK4 : vu jusqu'à 688 ms, carte 06 § 5).
const D_DEROULER: Duration = Duration::from_millis(1500);

// ---------------------------------------------------------------------------------------------------------------
// Tables de verbes : noms machine d'actions (`Action.GetName(i)`), comparés sans casse, dans l'ordre de préférence.
// Jamais `doDefault` (Chromium l'annonce sur tout nœud, texte compris), jamais `clipboard.*`, `link.*`, `selection.*`
// (actions GTK4 de chaque label), jamais l'indice 0 « par convention ». Les noms français couvrent une boîte à outils
// qui traduirait ses noms machine (aucune vue sur le poste, gardés par prudence : « Appuyer » est un clic).

/// Cliquer (bouton gauche, un clic).
pub(crate) const VERBES_CLIC: &[&str] = &[
    "click",
    "press",
    "activate",
    "open",
    "jump",
    "clickancestor",
    "appuyer",
    "cliquer",
    "activer",
    "ouvrir",
];
/// Bascule : en plus du clic, seulement pour une case, une radio, un bouton bascule, un interrupteur.
pub(crate) const VERBES_BASCULE: &[&str] = &["toggle", "switch", "check", "basculer"];
/// Clic droit : le menu contextuel.
pub(crate) const VERBES_MENU_CONTEXTUEL: &[&str] = &[
    "showcontextmenu",
    "menu.popup",
    "showmenu",
    "popup",
    "contextmenu",
    "menu",
];
/// Cocher : d'abord le verbe qui fixe l'état, puis ceux qui le basculent (l'état est relu AVANT : jamais à l'envers).
pub(crate) const VERBES_COCHER: &[&str] = &[
    "check", "toggle", "switch", "click", "press", "cocher", "basculer", "appuyer", "cliquer",
];
/// Décocher : `check` en dernier (Gecko n'a que lui, et il bascule dans les deux sens).
pub(crate) const VERBES_DECOCHER: &[&str] = &[
    "uncheck",
    "toggle",
    "switch",
    "click",
    "press",
    "décocher",
    "decocher",
    "basculer",
    "appuyer",
    "cliquer",
    "check",
];
/// Choisir une option (élément de liste, de menu).
pub(crate) const VERBES_OPTION: &[&str] = &[
    "select", "click", "press", "activate", "choisir", "cliquer", "appuyer",
];

/// Rôles qui se cochent.
fn role_a_cocher(role: &str) -> bool {
    matches!(
        role,
        "check box"
            | "radio button"
            | "toggle button"
            | "switch"
            | "check menu item"
            | "radio menu item"
    )
}

/// Rôles de champ de saisie : un clic y place le curseur et le focus, ce qu'aucune action AT-SPI ne fait à
/// l'identique (GTK4 : `activate` d'une entrée répond vrai sans effet, carte 06 § 10 ; Gecko : `activate` = focus).
fn role_champ(role: &str) -> bool {
    matches!(
        role,
        "text" | "entry" | "password text" | "editbar" | "search box" | "terminal" | "spin button"
    )
}

/// Les verbes d'un clic gauche selon le rôle. `None` : ce rôle exige un vrai clic.
pub(crate) fn verbes_clic(role: &str) -> Option<Vec<&'static str>> {
    if role_champ(role) {
        return None;
    }
    let mut v: Vec<&'static str> = VERBES_CLIC.to_vec();
    if role_a_cocher(role) {
        v.extend_from_slice(VERBES_BASCULE);
    }
    if role.contains("menu item") {
        v.push("showmenu"); // Qt : l'action propre d'un élément de menu
    }
    Some(v)
}

/// Un nom d'action qui fait de l'objet un contrôle (clic, bascule, sélection) ; pas le menu contextuel.
pub(crate) fn verbe_utile(nom: &str) -> bool {
    let n = nom.trim().to_lowercase();
    VERBES_CLIC.contains(&n.as_str())
        || VERBES_BASCULE.contains(&n.as_str())
        || VERBES_OPTION.contains(&n.as_str())
        || n == "uncheck"
}

/// L'indice du premier verbe accepté, dans l'ordre de PRÉFÉRENCE des verbes (pas dans l'ordre de l'application).
pub(crate) fn choisir_verbe(noms: &[String], verbes: &[&str]) -> Option<(i32, String)> {
    for v in verbes {
        if let Some(i) = noms.iter().position(|n| n.trim().to_lowercase() == *v) {
            return Some((i as i32, noms[i].clone()));
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------------------------
// Classement des erreurs D-Bus : une réponse d'erreur de l'application dit que la méthode n'a PAS tourné ; un
// silence (délai, `NoReply`) ou une rupture ne dit rien (une appli stoppée exécute l'appel au `SIGCONT`, carte 06).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Classe {
    /// L'application n'est plus sur le bus : rien n'a été exécuté.
    AppliPartie,
    /// L'application a refusé l'appel avant de l'exécuter (méthode, interface, objet, propriété, arguments).
    Rejete,
    /// On ne sait pas : peut-être exécuté.
    Incertain,
}

pub(crate) fn classer_nom(nom: &str) -> Classe {
    if let Some(court) = nom.strip_prefix("org.freedesktop.DBus.Error.") {
        return match court {
            "ServiceUnknown" | "NameHasNoOwner" => Classe::AppliPartie,
            "UnknownMethod" | "UnknownObject" | "UnknownInterface" | "UnknownProperty"
            | "PropertyReadOnly" | "InvalidArgs" | "InvalidSignature" | "NotSupported"
            | "AccessDenied" => Classe::Rejete,
            _ => Classe::Incertain,
        };
    }
    // GLib : « pas d'action à cet indice » (G_IO_ERROR_INVALID_ARGUMENT, carte 06 § 2.1).
    if nom.contains("UnmappedGError") && nom.ends_with("Code13") {
        return Classe::Rejete;
    }
    Classe::Incertain
}

pub(crate) fn classer(e: &zbus::Error) -> Classe {
    use zbus::fdo::Error as F;
    match e {
        zbus::Error::MethodError(nom, _, _) => classer_nom(nom.as_str()),
        zbus::Error::FDO(f) => match &**f {
            F::ServiceUnknown(_) | F::NameHasNoOwner(_) => Classe::AppliPartie,
            F::UnknownMethod(_)
            | F::UnknownObject(_)
            | F::UnknownInterface(_)
            | F::UnknownProperty(_)
            | F::PropertyReadOnly(_)
            | F::InvalidArgs(_)
            | F::NotSupported(_)
            | F::AccessDenied(_) => Classe::Rejete,
            _ => Classe::Incertain,
        },
        // Erreurs de fabrication du message : levées avant tout envoi.
        zbus::Error::Variant(_) | zbus::Error::Names(_) | zbus::Error::MissingParameter(_) => {
            Classe::Rejete
        }
        _ => Classe::Incertain,
    }
}

/// Le nom court d'une erreur, sans son détail (qui peut citer ce que l'application a reçu).
fn nom_erreur(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(nom, _, _) => nom
            .as_str()
            .rsplit('.')
            .next()
            .unwrap_or("erreur")
            .to_string(),
        zbus::Error::FDO(f) => {
            let s = format!("{f:?}");
            s.split('(').next().unwrap_or("erreur").to_string()
        }
        zbus::Error::InputOutput(_) | zbus::Error::Connection(_, _) => "bus rompu".into(),
        _ => "erreur D-Bus".into(),
    }
}

/// Pourquoi un appel borné n'a pas de résultat.
enum Echec {
    Delai,
    Dbus(zbus::Error),
}

/// Un appel D-Bus borné par `max` et par l'échéance.
async fn borne<T, F>(fin: Instant, max: Duration, f: F) -> Result<T, Echec>
where
    F: Future<Output = zbus::Result<T>>,
{
    let limite = (Instant::now() + max).min(fin);
    match tokio::time::timeout_at(limite, f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(Echec::Dbus(e)),
        Err(_) => Err(Echec::Delai),
    }
}

/// La tentative d'un geste dont l'appel a échoué.
fn tentative_d_echec(e: Echec, quoi: &str) -> Tentative {
    match e {
        Echec::Delai => Tentative::peut_etre(format!(
            "{quoi} : pas de réponse à temps, geste peut-être parti"
        )),
        Echec::Dbus(err) => match classer(&err) {
            Classe::AppliPartie => Tentative::non_envoye(format!(
                "{quoi} : l'application a quitté le bus, rien n'a été exécuté"
            )),
            Classe::Rejete => Tentative::non_envoye(format!(
                "{quoi} refusé par l'application avant exécution ({})",
                nom_erreur(&err)
            )),
            Classe::Incertain => Tentative::peut_etre(format!(
                "{quoi} : {} pendant l'appel, geste peut-être parti",
                nom_erreur(&err)
            )),
        },
    }
}

// ---------------------------------------------------------------------------------------------------------------
// P2 — trouver.

/// Pour comparer des libellés : minuscules, accents repliés, blancs réduits, `_` de raccourci, `…` et ponctuation de
/// fin (« Nom du client : ») ôtés. Un motif qui n'est que ponctuation (« : », « . ») reste tel quel.
pub(crate) fn normaliser(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = match c {
            '\u{a0}' | '\u{202f}' | '\t' | '\n' => ' ',
            '_' | '…' => continue,
            c => c,
        };
        for l in c.to_lowercase() {
            out.push(replier(l));
        }
    }
    let s = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = s.trim_end_matches([':', '.', ' ']).trim().to_string();
    if n.is_empty() {
        s.trim().to_string()
    } else {
        n
    }
}

fn replier(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => 'a',
        'ç' => 'c',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' | 'ì' => 'i',
        'ô' | 'ö' | 'ó' | 'ò' | 'õ' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ÿ' | 'ý' => 'y',
        'ñ' => 'n',
        c => c,
    }
}

/// La qualité d'une correspondance : on ne garde que la meilleure présente.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rang {
    /// Nom ou libellé associé égal au motif.
    NomExact,
    /// Texte affiché ou description égal au motif.
    TexteExact,
    /// Nom ou libellé contenant le motif (3 caractères au moins).
    NomContient,
    /// Texte ou description contenant le motif (3 caractères au moins).
    TexteContient,
}

pub(crate) fn rang(motif: &str, e: &Element) -> Option<Rang> {
    let noms: Vec<String> = [Some(&e.nom), e.libelle.as_ref()]
        .into_iter()
        .flatten()
        .map(|s| normaliser(s))
        .filter(|s| !s.is_empty())
        .collect();
    let textes: Vec<String> = [e.texte.as_ref(), e.description.as_ref()]
        .into_iter()
        .flatten()
        .map(|s| normaliser(s))
        .filter(|s| !s.is_empty())
        .collect();
    if noms.iter().any(|n| n == motif) {
        return Some(Rang::NomExact);
    }
    if textes.iter().any(|n| n == motif) {
        return Some(Rang::TexteExact);
    }
    if motif.chars().count() < 3 {
        return None;
    }
    if noms.iter().any(|n| n.contains(motif)) {
        return Some(Rang::NomContient);
    }
    if textes.iter().any(|n| n.contains(motif)) {
        return Some(Rang::TexteContient);
    }
    None
}

/// Un élément sur lequel un geste sans souris a un sens : un verbe utile, une interface d'écriture, de valeur ou de
/// sélection, ou un rôle de contrôle.
pub(crate) fn actionnable(e: &Element) -> bool {
    let verbe = e.actions.iter().any(|a| verbe_utile(a));
    let lecture_seule = e.etats.iter().any(|s| s == "lecture seule");
    let ecrire = e.interfaces.iter().any(|i| i == "texte_editable") && !lecture_seule;
    let valeur = e
        .interfaces
        .iter()
        .any(|i| i == "valeur" || i == "selection");
    let role = matches!(
        e.role_atspi.as_str(),
        "push button"
            | "button"
            | "toggle button"
            | "check box"
            | "radio button"
            | "switch"
            | "combo box"
            | "list box"
            | "slider"
            | "spin button"
            | "menu item"
            | "check menu item"
            | "radio menu item"
            | "page tab"
            | "link"
    );
    verbe || ecrire || valeur || role
}

/// Une clé de bus AT-SPI (`:1.42/org/a11y/atspi/accessible/123`), pas une clé DevTools, OCR ou Qwen.
pub(crate) fn cle_de_bus(cle: &str) -> bool {
    cle.starts_with(':') && cle.contains('/')
}

/// Le nom à montrer pour un candidat : son nom, sinon son libellé, son texte, sa description.
fn nom_affiche(e: &Element) -> String {
    for s in [
        Some(&e.nom),
        e.libelle.as_ref(),
        e.texte.as_ref(),
        e.description.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        if !s.trim().is_empty() {
            return s.chars().take(80).collect();
        }
    }
    String::new()
}

/// Une fenêtre de navigateur (ses autres fenêtres sont d'autres pages, jamais « la même appli » pour P2).
fn est_navigateur(app: &str) -> bool {
    let a = app.to_lowercase();
    ["chrome", "chromium", "firefox", "brave", "microsoft-edge", "vivaldi", "opera"]
        .iter()
        .any(|n| a.contains(n))
}

/// Les candidats pour un motif normalisé dans les fenêtres données (toutes si `None`), dans l'ordre de lecture :
/// meilleur rang seulement, jumeaux imbriqués réduits à l'extérieur, actionnables préférés. Pure (testable).
pub(crate) fn candidats(
    b: &Bureau,
    motif: &str,
    zone: Option<&Zone>,
    fenetres: Option<&[Wid]>,
) -> Vec<Candidat> {
    candidats_dans(b, motif, zone, fenetres, false)
}

/// Les candidats d'une zone visée EXPRÈS (`--zone barre|dock`, `poste/zones.rs`) : les mêmes règles, mais
/// gnome-shell (la barre du haut, le dock) en fait partie s'il est dans `fenetres`. C'est le SEUL chemin par lequel
/// un élément du shell devient un candidat : un `@"texte"` ordinaire ne clique jamais la barre ni le dock — même
/// sans fenêtre active (le numéro de « aucune fenêtre », 0, est aussi celui du shell).
pub(crate) fn candidats_de_zone(b: &Bureau, motif: &str, zone: &Zone, fenetres: &[Wid]) -> Vec<Candidat> {
    candidats_dans(b, motif, Some(zone), Some(fenetres), true)
}

fn candidats_dans(
    b: &Bureau,
    motif: &str,
    zone: Option<&Zone>,
    fenetres: Option<&[Wid]>,
    avec_shell: bool,
) -> Vec<Candidat> {
    let mut trouves: Vec<(Wid, &Element, Rang)> = vec![];
    for f in b.fenetres.values() {
        // Lecture de GNOME Shell suspendue (un bureau retiré, plantage du 12/11) : ses éléments ne sont plus visés.
        let shell_interdit = f.wid == SHELL && (!avec_shell || crate::shell::suspendue().is_some());
        if shell_interdit || fenetres.map(|w| !w.contains(&f.wid)).unwrap_or(false) {
            continue;
        }
        for e in &f.elements {
            if !cle_de_bus(&e.cle_source) {
                continue;
            }
            if let Some(z) = zone {
                let (cx, cy) = (e.x + e.w / 2, e.y + e.h / 2);
                if cx < z.x || cy < z.y || cx >= z.x + z.l || cy >= z.y + z.h {
                    continue;
                }
            }
            if let Some(r) = rang(motif, e) {
                trouves.push((f.wid, e, r));
            }
        }
    }
    let Some(meilleur) = trouves.iter().map(|t| t.2).min() else {
        return vec![];
    };
    trouves.retain(|t| t.2 == meilleur);
    // Jumeaux imbriqués : le label « 6 » dans le bouton « 6 », le bouton bascule « Pays » dans la liste « Pays ».
    let ids: HashSet<&str> = trouves.iter().map(|t| t.1.id.as_str()).collect();
    let interieur = |wid: Wid, e: &Element| -> bool {
        let Some(f) = b.fenetres.get(&wid) else {
            return false;
        };
        let mut p = e.parent.as_deref();
        let mut n = 0;
        while let Some(pid) = p {
            if ids.contains(pid) {
                return true;
            }
            p = f
                .elements
                .iter()
                .find(|x| x.id == pid)
                .and_then(|x| x.parent.as_deref());
            n += 1;
            if n > 60 {
                break;
            }
        }
        false
    };
    let exterieurs: Vec<(Wid, &Element, Rang)> = trouves
        .iter()
        .filter(|t| !interieur(t.0, t.1))
        .cloned()
        .collect();
    let mut garde = if exterieurs.is_empty() {
        trouves
    } else {
        exterieurs
    };
    if garde.iter().any(|t| actionnable(t.1)) {
        garde.retain(|t| actionnable(t.1));
    }
    garde
        .into_iter()
        .filter_map(|(wid, e, r)| {
            let f = b.fenetres.get(&wid)?;
            let mut c = Candidat::depuis_element(e, wid, &f.titre, &f.app);
            c.nom = nom_affiche(e);
            c.score = match r {
                Rang::NomExact => 1.0,
                Rang::TexteExact => 0.9,
                Rang::NomContient => 0.6,
                Rang::TexteContient => 0.5,
            };
            // Lu par `Candidat::ligne` après « — dans » : « fenêtre « Fiche », bouton « Pays », libellé « Pays : » ».
            let mut ctx: Vec<String> = vec![format!("fenêtre « {} »", f.titre)];
            if let Some(p) = e
                .parent
                .as_deref()
                .and_then(|pid| f.elements.iter().find(|x| x.id == pid))
            {
                let n = nom_affiche(p);
                if !n.is_empty() {
                    ctx.push(format!("{} « {n} »", p.role));
                }
            }
            if let Some(l) = &e.libelle {
                ctx.push(format!("libellé « {l} »"));
            }
            c.contexte = Some(ctx.join(", "));
            Some(c)
        })
        .collect()
}

/// Relit une fenêtre et l'enregistre dans le modèle (le delta part aux abonnés), borné par `fin`.
async fn rafraichir(l: &mut Lecteur, wid: Wid, fin: Instant) -> bool {
    match tokio::time::timeout_at(fin, l.lire_fenetre(wid)).await {
        Ok(lecture) => {
            let mut b = l.partage.write().await;
            if let Some(d) = b.enregistrer(wid, lecture) {
                let _ = l.diffusion.send(d);
            }
            true
        }
        Err(_) => false,
    }
}

/// P2 : les candidats AT-SPI d'un `@"texte"`. Rend avant `echeance` (chaque lecture bornée).
pub async fn trouver_dans_lecteur(
    lecteur: &mut Lecteur,
    cible: &Cible,
    echeance: Instant,
) -> Trouvaille {
    let Cible::Texte { motif, zone, .. } = cible else {
        return Trouvaille::rien(
            "AT-SPI ne cherche que @\"texte\" (eN et X Y se résolvent par le modèle)",
        );
    };
    let m = normaliser(motif);
    if m.is_empty() {
        return Trouvaille::rien("motif vide");
    }
    let fin = echeance.checked_sub(MARGE).unwrap_or(echeance);
    // 1. La fenêtre active, relue à l'instant : c'est là que l'agent travaille.
    let active = lecteur.partage.read().await.active;
    let mut relue = false;
    if active != 0 && active != SHELL {
        relue = rafraichir(lecteur, active, fin).await;
    }
    let c = candidats(
        &*lecteur.partage.read().await,
        &m,
        zone.as_ref(),
        Some(&[active]),
    );
    if !c.is_empty() {
        let n = c.len();
        return Trouvaille {
            candidats: c,
            raison: format!("{n} correspondance(s) dans la fenêtre active"),
            capture: None,
        };
    }
    // 2. Les autres fenêtres OÙ L'AGENT TRAVAILLE : celles de la même application que la fenêtre active (une boîte
    //    de dialogue, une palette) ; toutes seulement avec `--zone` (l'agent désigne l'endroit) ou sans fenêtre
    //    active. Jamais une fenêtre d'une autre appli en arrière-plan : sur une fenêtre muette, le « Valider » d'une
    //    autre fenêtre serait cliqué au lieu de descendre vers le texte lu (intégration du 11/11/2026).
    //    Relecture du 11/11 : avec `--zone`, seulement les fenêtres AFFICHÉES qui touchent la zone (et, plus bas, un
    //    élément non recouvert à son centre) — jamais une fenêtre cachée derrière la fenêtre active ; sans fenêtre
    //    active, on n'élargit pas (le texte lu sur l'image prend la suite) ; la « même appli » n'est jamais un
    //    navigateur (ses autres fenêtres sont d'autres pages : un « Envoyer » d'un webmail ouvert ailleurs).
    let portee: Option<Vec<Wid>> = {
        let b = lecteur.partage.read().await;
        let pid_actif = b.fenetres.get(&active).and_then(|f| f.pid);
        let navigateur = b
            .fenetres
            .get(&active)
            .map(|f| est_navigateur(&f.app))
            .unwrap_or(false);
        match (zone.as_ref(), active != 0 && active != SHELL, pid_actif) {
            (Some(z), _, _) => Some(
                b.fenetres
                    .values()
                    .filter(|f| f.wid != SHELL && f.wid != active && f.visible != Some(false))
                    .filter(|f| {
                        f.boite_visible().is_some_and(|(fx, fy, fl, fh)| {
                            fx < z.x + z.l && z.x < fx + fl && fy < z.y + z.h && z.y < fy + fh
                        })
                    })
                    .map(|f| f.wid)
                    .collect(),
            ),
            (None, false, _) => Some(vec![]),
            (None, true, Some(_)) if navigateur => Some(vec![]),
            (None, true, Some(pid)) => Some(
                b.fenetres
                    .values()
                    .filter(|f| {
                        f.wid != SHELL
                            && f.wid != active
                            && f.pid == Some(pid)
                            && f.visible != Some(false)
                    })
                    .map(|f| f.wid)
                    .collect(),
            ),
            (None, true, None) => Some(vec![]),
        }
    };
    let autres: Vec<Wid> = {
        let b = lecteur.partage.read().await;
        let now = maintenant();
        b.fenetres
            .values()
            .filter(|f| {
                f.wid != SHELL
                    && f.wid != active
                    && portee.as_ref().map(|p| p.contains(&f.wid)).unwrap_or(true)
                    && (f.perime(now) || f.etat == "a_relire")
            })
            .map(|f| f.wid)
            .collect()
    };
    for w in autres {
        if Instant::now() + D_LECTURE >= fin {
            break;
        }
        rafraichir(lecteur, w, fin).await;
    }
    let b = lecteur.partage.read().await;
    let mut c = match &portee {
        Some(p) if p.is_empty() => vec![],
        Some(p) => candidats(&b, &m, zone.as_ref(), Some(p)),
        None => candidats(&b, &m, zone.as_ref(), None),
    };
    // Hors de la fenêtre active : seulement un élément VISIBLE à l'écran (son centre n'est recouvert par aucune
    // fenêtre au-dessus de la sienne).
    c.retain(|k| {
        let (Some(w), Some(bx)) = (k.wid, k.boite) else {
            return false;
        };
        let (cx, cy) = bx.centre();
        b.recouvert(w, cx, cy).is_none()
    });
    if c.is_empty() {
        let lues = b
            .fenetres
            .values()
            .filter(|f| f.wid != SHELL && f.etat != "indisponible")
            .count();
        let active_lisible = b
            .fenetres
            .get(&active)
            .map(|f| f.elements.iter().any(|e| cle_de_bus(&e.cle_source)))
            .unwrap_or(false);
        let mut raison = match &portee {
            Some(p) => format!(
                "0 correspondance dans la fenêtre active{}",
                if p.is_empty() {
                    String::new()
                } else {
                    format!(" et {} autre(s) fenêtre(s) de la même appli", p.len())
                }
            ),
            None => format!("0 correspondance dans {lues} fenêtre(s) lue(s)"),
        };
        if !active_lisible {
            raison.push_str(if relue {
                " ; la fenêtre active n'expose pas d'arbre AT-SPI"
            } else {
                " ; fenêtre active non relue à temps"
            });
        }
        return Trouvaille::rien(raison);
    }
    let n = c.len();
    Trouvaille {
        candidats: c,
        raison: format!(
            "{n} correspondance(s) hors de la fenêtre active{}",
            if zone.is_some() {
                " (fenêtres affichées dans la zone, éléments non recouverts)"
            } else {
                " (même appli)"
            }
        ),
        capture: None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// A1 — faire.

/// La clé de bus d'un élément → l'objet AT-SPI.
pub(crate) fn objet_de_cle(cle: &str) -> Option<ObjectRefOwned> {
    if !cle_de_bus(cle) {
        return None;
    }
    let (bus, chemin) = cle.split_once('/')?;
    let nom = UniqueName::try_from(bus.to_string()).ok()?;
    let chemin = ObjectPath::try_from(format!("/{chemin}")).ok()?;
    Some(ObjectRef::new_owned(nom, chemin))
}

/// L'objet relu à l'instant.
struct Vue {
    role_nom: String,
    etats: StateSet,
    ifaces: InterfaceSet,
    nom: String,
}

impl Vue {
    fn active(&self) -> bool {
        self.etats.contains(State::Enabled) || self.etats.contains(State::Sensitive)
    }

    /// « « Valider » », ou « ce champ » quand l'objet n'a pas de nom.
    fn designer(&self) -> String {
        if self.nom.trim().is_empty() {
            format!(
                "ce {}",
                arbre::libelle(&self.role_nom).unwrap_or(self.role_nom.as_str())
            )
        } else {
            format!("« {} »", self.nom)
        }
    }
}

async fn lire_vue(l: &Lecteur, o: &ObjectRefOwned, fin: Instant) -> Result<Vue, String> {
    let p = l
        .accessible(o)
        .await
        .ok_or_else(|| "objet AT-SPI injoignable".to_string())?;
    let illisible = |e: Echec| match e {
        Echec::Delai => "relecture de l'objet trop lente".to_string(),
        Echec::Dbus(e) => match classer(&e) {
            Classe::AppliPartie => "l'application a quitté le bus".to_string(),
            _ => format!("objet disparu ou illisible ({})", nom_erreur(&e)),
        },
    };
    let role: Role = borne(fin, D_LECTURE, p.get_role())
        .await
        .map_err(illisible)?;
    let etats = borne(fin, D_LECTURE, p.get_state())
        .await
        .map_err(illisible)?;
    let ifaces = borne(fin, D_LECTURE, p.get_interfaces())
        .await
        .map_err(illisible)?;
    let nom = borne(fin, D_LECTURE, p.name()).await.map_err(illisible)?;
    Ok(Vue {
        role_nom: role.name().to_string(),
        etats,
        ifaces,
        nom: arbre::nettoyer(&nom, 120),
    })
}

/// La boîte à outils de l'application (`GTK 4.14.5`, `gtk 3.24.41`, `Gecko`…), lue une fois par nom de bus.
pub(crate) async fn boite_a_outils(l: &mut Lecteur, o: &ObjectRefOwned, fin: Instant) -> String {
    let bus = o.name_as_str().unwrap_or("").to_string();
    if let Some(t) = l.toolkits.get(&bus) {
        return t.clone();
    }
    let lu = async {
        let p = l.accessible(o).await?;
        let app = borne(fin, D_LECTURE, p.get_application()).await.ok()?;
        let a = l.application(&app).await?;
        let nom = borne(fin, D_LECTURE, a.toolkit_name()).await.ok()?;
        let version = borne(fin, D_LECTURE, a.version()).await.unwrap_or_default();
        Some(format!("{nom} {version}").trim().to_string())
    }
    .await;
    match lu {
        Some(t) => {
            if l.toolkits.len() > 500 {
                l.toolkits.clear();
            }
            l.toolkits.insert(bus, t.clone());
            t
        }
        None => String::new(),
    }
}

pub(crate) fn est_gtk4(tk: &str) -> bool {
    let t = tk.to_lowercase();
    t.starts_with("gtk 4")
}
fn est_gecko(tk: &str) -> bool {
    tk.to_lowercase().contains("gecko")
}
fn est_qt(tk: &str) -> bool {
    tk.to_lowercase().starts_with("qt")
}
fn est_chromium(tk: &str) -> bool {
    let t = tk.to_lowercase();
    t.contains("chrom") || t.contains("electron")
}

/// Longueur d'un texte dans l'unité de `InsertText` : octets UTF-8, ou unités UTF-16 pour Qt (carte 06 § 2.2).
pub(crate) fn longueur_unites(s: &str, qt: bool) -> i32 {
    let n = if qt {
        s.encode_utf16().count()
    } else {
        s.len()
    };
    n.min(i32::MAX as usize) as i32
}

/// Le texte d'un champ après insertion de `ajout` à la position `caret` (en caractères).
pub(crate) fn inserer_au_curseur(avant: &str, caret: usize, ajout: &str) -> String {
    let debut: String = avant.chars().take(caret).collect();
    let fin: String = avant.chars().skip(caret).collect();
    format!("{debut}{ajout}{fin}")
}

/// Ce qu'on relit d'un champ : son texte, ou sa seule longueur quand il est secret.
#[derive(Clone, Debug, PartialEq)]
enum Contenu {
    Texte(String),
    Longueur(i32),
}

impl Contenu {
    fn longueur(&self) -> i32 {
        match self {
            Contenu::Texte(t) => t.chars().count() as i32,
            Contenu::Longueur(n) => *n,
        }
    }
}

async fn lire_contenu(
    l: &Lecteur,
    o: &ObjectRefOwned,
    secret: bool,
    fin: Instant,
) -> Option<Contenu> {
    let t = l.texte(o).await?;
    let n = borne(fin, D_LECTURE, t.character_count()).await.ok()?;
    if secret {
        return Some(Contenu::Longueur(n.max(0)));
    }
    if n <= 0 {
        return Some(Contenu::Texte(String::new()));
    }
    let fin_texte = n.min(arbre::TEXTE_COMPLET_MAX as i32);
    let s = borne(fin, D_LECTURE, t.get_text(0, fin_texte)).await.ok()?;
    Some(Contenu::Texte(s))
}

/// Comment s'est terminée une observation.
#[derive(Debug, PartialEq)]
enum Issue<T> {
    /// L'état voulu est relu.
    Atteint(T),
    /// Stable (trois lectures égales sur 800 ms au moins) et égal à l'état d'avant.
    Inchange(T),
    /// Stable, mais ni l'état d'avant ni l'état voulu.
    Autre(T),
    /// L'échéance est arrivée avant une conclusion : on ne conclut pas « sans effet ».
    Coupe(Option<T>),
}

/// Relit jusqu'à l'état voulu (sortie immédiate) ou jusqu'à la stabilité (règle du § 2 bis point 1), sans dépasser
/// `fin`. Une relecture immédiate inchangée ne conclut jamais rien.
async fn observer<T, F, Fu, B>(mut lire: F, avant: Option<&T>, but: B, fin: Instant) -> Issue<T>
where
    T: PartialEq + Clone,
    F: FnMut() -> Fu,
    Fu: Future<Output = Option<T>>,
    B: Fn(&T) -> bool,
{
    let debut = Instant::now();
    let mut derniere: Option<T> = None;
    let mut egales = 0usize;
    loop {
        if Instant::now() >= fin {
            return Issue::Coupe(derniere);
        }
        let v = match tokio::time::timeout_at(fin, lire()).await {
            Ok(v) => v,
            Err(_) => return Issue::Coupe(derniere),
        };
        if let Some(x) = &v {
            if but(x) {
                return Issue::Atteint(x.clone());
            }
        }
        if v.is_some() && v == derniere {
            egales += 1;
        } else if v.is_some() {
            egales = 1;
            derniere = v;
        }
        if let Some(d) = &derniere {
            if egales >= LECTURES_EGALES && debut.elapsed() >= STABILITE {
                return if Some(d) == avant {
                    Issue::Inchange(d.clone())
                } else {
                    Issue::Autre(d.clone())
                };
            }
        }
        if Instant::now() + PAS >= fin {
            return Issue::Coupe(derniere);
        }
        tokio::time::sleep(PAS).await;
    }
}

/// Les noms d'actions de l'objet, lus à l'instant. Erreur = rien n'est parti.
async fn lire_actions(
    l: &Lecteur,
    o: &ObjectRefOwned,
    fin: Instant,
) -> Result<Vec<String>, Tentative> {
    let p = l
        .action(o)
        .await
        .ok_or_else(|| Tentative::non_envoye("interface Action injoignable, rien n'est parti"))?;
    let n = borne(fin, D_LECTURE, p.n_actions())
        .await
        .map_err(|_| Tentative::non_envoye("liste d'actions illisible, rien n'est parti"))?;
    let mut noms = vec![];
    for i in 0..n.clamp(0, 24) {
        let nom = borne(fin, D_LECTURE, p.get_name(i))
            .await
            .map_err(|_| Tentative::non_envoye("nom d'action illisible, rien n'est parti"))?;
        noms.push(nom);
    }
    Ok(noms)
}

/// LE geste `DoAction` : l'indice est revalidé par son nom juste avant (une liste qui bouge ne fait pas partir une
/// autre action). `Ok(réponse)` : envoyé (la réponse ne prouve rien) ; `Err` : la tentative à rendre.
async fn faire_action(
    l: &Lecteur,
    o: &ObjectRefOwned,
    idx: i32,
    verbe: &str,
    fin: Instant,
) -> Result<bool, Tentative> {
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        return Err(Tentative::non_envoye(
            "échéance trop proche pour agir et relire, rien n'est parti",
        ));
    }
    let p = l
        .action(o)
        .await
        .ok_or_else(|| Tentative::non_envoye("interface Action injoignable, rien n'est parti"))?;
    match borne(fin, D_LECTURE, p.get_name(idx)).await {
        Ok(n) if n == verbe => {}
        _ => {
            return Err(Tentative::non_envoye(
                "la liste d'actions a changé avant l'envoi, rien n'est parti",
            ))
        }
    }
    if let Some(s) = stop_a_l_instant() {
        return Err(refus_stop(&s));
    }
    borne(fin, D_GESTE, p.do_action(idx))
        .await
        .map_err(|e| tentative_d_echec(e, &format!("action « {verbe} »")))
}

/// Un bouton à popup sans verbe propre (liste déroulante GTK4) : l'action est portée par son bouton bascule interne,
/// parmi ses premiers enfants (carte 06 § 2.2, mesuré sur zenity le 11/11).
async fn bascule_interne(
    l: &Lecteur,
    o: &ObjectRefOwned,
    fin: Instant,
) -> Option<(ObjectRefOwned, i32, String)> {
    let p = l.accessible(o).await?;
    let enfants = borne(fin, D_LECTURE, p.get_children()).await.ok()?;
    for e in enfants.iter().take(4) {
        let pe = l.accessible(e).await?;
        let role = borne(fin, D_LECTURE, pe.get_role()).await.ok()?;
        if !matches!(role, Role::ToggleButton | Role::Button) {
            continue;
        }
        let noms = lire_actions(l, e, fin).await.ok()?;
        if let Some((i, v)) = choisir_verbe(&noms, VERBES_CLIC) {
            return Some((e.clone(), i, v));
        }
    }
    None
}

/// Une boîte modale de la même application, affichée, qui n'est pas la fenêtre de la cible : une action sémantique
/// passerait à travers (carte 06 § 2.1, « garde modale »). Rend son nom.
async fn modale_bloquante(
    l: &Lecteur,
    o: &ObjectRefOwned,
    wid: Option<Wid>,
    fin: Instant,
) -> Option<String> {
    let p = l.accessible(o).await?;
    let app = borne(fin, D_LECTURE, p.get_application()).await.ok()?;
    let pa = l.accessible(&app).await?;
    let cadres = borne(fin, D_LECTURE, pa.get_children()).await.ok()?;
    let racine = wid
        .and_then(|w| l.racines.get(&w))
        .map(|(r, _, _)| arbre::cle(r));
    for c in cadres.iter().take(30) {
        if Some(arbre::cle(c)) == racine {
            continue;
        }
        let Some(pc) = l.accessible(c).await else {
            continue;
        };
        let Ok(s) = borne(fin, D_LECTURE, pc.get_state()).await else {
            continue;
        };
        if !(s.contains(State::Modal) && s.contains(State::Showing)) {
            continue;
        }
        if est_dans(l, o, c, fin).await == Some(true) {
            continue;
        }
        let nom = borne(fin, D_LECTURE, pc.name()).await.unwrap_or_default();
        return Some(if nom.is_empty() {
            "sans titre".into()
        } else {
            nom
        });
    }
    None
}

/// L'objet `o` est-il dans le cadre `cadre` ? Remontée des parents, bornée. `None` : on ne sait pas.
async fn est_dans(
    l: &Lecteur,
    o: &ObjectRefOwned,
    cadre: &ObjectRefOwned,
    fin: Instant,
) -> Option<bool> {
    let cible = arbre::cle(cadre);
    let mut courant = o.clone();
    for _ in 0..60 {
        if arbre::cle(&courant) == cible {
            return Some(true);
        }
        let p = l.accessible(&courant).await?;
        let parent = borne(fin, D_LECTURE, p.parent()).await.ok()?;
        if parent.is_null() {
            return Some(false);
        }
        courant = parent;
    }
    None
}

/// Ce qu'on relit pour juger un clic : l'objet, sa fenêtre (contenus, sans positions ni focus) et les fenêtres X11
/// de la même application (une boîte qui s'ouvre).
#[derive(Clone, Debug, PartialEq)]
struct Signature {
    cible: Option<(Vec<String>, String)>,
    elements: Option<Vec<Ligne>>,
    fenetres: Vec<(u32, String)>,
}

/// Un élément de fenêtre, tel que la signature le compare.
#[derive(Clone, Debug, PartialEq)]
struct Ligne {
    cle: String,
    role: String,
    nom: String,
    texte: Option<String>,
    valeur: Option<String>,
    etats: Vec<String>,
}

/// Mesure du calme avant un clic A1 (comme `CALME` du barreau DevTools).
const CALME_AVANT: Duration = Duration::from_millis(120);

/// Les clés des lignes qui ont changé TOUTES SEULES entre deux lectures d'avant le geste.
fn lignes_vivantes(a: Option<&Signature>, b: Option<&Signature>) -> HashSet<String> {
    let (Some(Some(ea)), Some(Some(eb))) = (a.map(|s| &s.elements), b.map(|s| &s.elements)) else {
        return HashSet::new();
    };
    let mut v: HashSet<String> = HashSet::new();
    for la in ea {
        match eb.iter().find(|lb| lb.cle == la.cle) {
            Some(lb) if lb == la => {}
            _ => {
                v.insert(la.cle.clone());
            }
        }
    }
    for lb in eb {
        if !ea.iter().any(|la| la.cle == lb.cle) {
            v.insert(lb.cle.clone());
        }
    }
    v
}

/// Un changement qui peut venir du geste : la cible, les fenêtres de l'appli, ou les éléments hors lignes vivantes.
/// Une fenêtre devenue illisible (lecture coupée : `elements` absent) ne compte jamais comme un effet.
fn difference_reelle(avant: &Signature, apres: &Signature, vivants: &HashSet<String>) -> bool {
    if avant.fenetres != apres.fenetres {
        return true;
    }
    if let (Some(a), Some(b)) = (&avant.cible, &apres.cible) {
        if a != b {
            return true;
        }
    }
    match (&avant.elements, &apres.elements) {
        (Some(a), Some(b)) => {
            let garder = |v: &Vec<Ligne>| -> Vec<Ligne> {
                v.iter()
                    .filter(|l| !vivants.contains(&l.cle))
                    .cloned()
                    .collect()
            };
            garder(a) != garder(b)
        }
        _ => false,
    }
}

fn sans_focus(mut v: Vec<String>) -> Vec<String> {
    v.retain(|s| s != "focus");
    v
}

async fn signature(
    l: &Lecteur,
    o: &ObjectRefOwned,
    wid: Option<Wid>,
    fin: Instant,
) -> Option<Signature> {
    let cible = match l.accessible(o).await {
        Some(p) => {
            let etats = borne(fin, D_LECTURE, p.get_state()).await.ok();
            let nom = borne(fin, D_LECTURE, p.name()).await.ok();
            match (etats, nom) {
                (Some(e), Some(n)) => Some((sans_focus(arbre::etats_de(e)), n)),
                _ => None,
            }
        }
        None => None,
    };
    let elements = match wid.and_then(|w| l.racines.get(&w).cloned()) {
        Some((racine, dx, dy)) => {
            let limite = (Instant::now() + D_FENETRE).min(fin);
            match tokio::time::timeout_at(limite, l.lire_arbre(&racine, (dx, dy), D_FENETRE, wid))
                .await
            {
                Ok((els, _, _)) => Some(
                    els.into_iter()
                        .map(|e| Ligne {
                            cle: e.cle_source,
                            role: e.role,
                            nom: e.nom,
                            texte: e.texte,
                            valeur: e.valeur,
                            etats: sans_focus(e.etats),
                        })
                        .collect(),
                ),
                Err(_) => None,
            }
        }
        None => None,
    };
    let fenetres = {
        let b = l.partage.read().await;
        let pid = wid.and_then(|w| b.fenetres.get(&w)).and_then(|f| f.pid);
        let mut v: Vec<(u32, String)> = b
            .fenetres
            .values()
            .filter(|f| f.wid != SHELL && pid.is_some() && f.pid == pid)
            .map(|f| (f.wid, f.titre.clone()))
            .collect();
        v.sort();
        v
    };
    if cible.is_none() && elements.is_none() {
        return None;
    }
    Some(Signature {
        cible,
        elements,
        fenetres,
    })
}

/// Ce qui a changé entre deux signatures, en clair (sans jamais citer le contenu d'un champ), et les fenêtres
/// apparues.
fn decrire_changement(avant: &Signature, apres: &Signature) -> (String, Vec<Apparu>) {
    let mut quoi: Vec<String> = vec![];
    let mut apparus = vec![];
    for (w, t) in &apres.fenetres {
        if !avant.fenetres.iter().any(|(x, _)| x == w) {
            quoi.push(format!("fenêtre « {t} » apparue"));
            apparus.push(Apparu {
                genre: "fenetre".into(),
                titre: t.clone(),
                id: None,
            });
        }
    }
    for (w, t) in &avant.fenetres {
        if !apres.fenetres.iter().any(|(x, _)| x == w) {
            quoi.push(format!("fenêtre « {t} » fermée"));
        }
    }
    if let (Some(a), Some(b)) = (&avant.cible, &apres.cible) {
        if a.0 != b.0 {
            quoi.push(format!("états [{}] → [{}]", a.0.join(", "), b.0.join(", ")));
        }
        if a.1 != b.1 {
            quoi.push(format!("nom « {} » → « {} »", a.1, b.1));
        }
    }
    match (&avant.elements, &apres.elements) {
        (Some(a), Some(b)) => {
            let mut n_modif = 0;
            for e in b {
                match a.iter().find(|x| x.cle == e.cle) {
                    None => {}
                    Some(x) if x == e => {}
                    Some(x) => {
                        n_modif += 1;
                        if n_modif == 1 {
                            let nom = if e.nom.is_empty() { &e.role } else { &e.nom };
                            if e.role == "champ" {
                                quoi.push(format!("« {nom} » modifié"));
                            } else if x.texte != e.texte || x.valeur != e.valeur {
                                let nouveau = e
                                    .texte
                                    .clone()
                                    .or_else(|| e.valeur.clone())
                                    .unwrap_or_default();
                                quoi.push(format!(
                                    "« {nom} » → « {} »",
                                    nouveau.chars().take(60).collect::<String>()
                                ));
                            } else {
                                quoi.push(format!("« {nom} » [{}]", e.etats.join(", ")));
                            }
                        }
                    }
                }
            }
            if n_modif > 1 {
                quoi.push(format!("{n_modif} éléments modifiés"));
            }
            let ajoutes = b
                .iter()
                .filter(|e| !a.iter().any(|x| x.cle == e.cle))
                .count();
            let retires = a
                .iter()
                .filter(|e| !b.iter().any(|x| x.cle == e.cle))
                .count();
            if ajoutes > 0 {
                quoi.push(format!("{ajoutes} élément(s) apparu(s)"));
            }
            if retires > 0 {
                quoi.push(format!("{retires} élément(s) disparu(s)"));
            }
        }
        (Some(_), None) => quoi.push("fenêtre devenue illisible (fermée ?)".into()),
        _ => {}
    }
    if quoi.is_empty() {
        quoi.push("changement relu".into());
    }
    (quoi.join(" ; "), apparus)
}

/// Le temps écoulé, pour les raisons (« relu en 312 ms »).
fn ms(depuis: Instant) -> u128 {
    depuis.elapsed().as_millis()
}

/// A1 : un seul essai, rendu avant `echeance`. `NonEnvoye` seulement avec la preuve que rien n'est parti.
pub async fn faire_dans_lecteur(
    lecteur: &mut Lecteur,
    geste: &Geste,
    candidat: &Candidat,
    options: &Options,
    echeance: Instant,
) -> Tentative {
    let fin = echeance.checked_sub(MARGE).unwrap_or(echeance);
    // 0. Ce qu'AT-SPI ne sait pas faire : rien n'est parti, la vraie souris ou le vrai clavier prendront la suite.
    if let Some(r) = sans_voie_atspi(geste, options) {
        return Tentative::non_envoye(r);
    }
    let Some(cle) = candidat.cle.as_deref() else {
        return Tentative::non_envoye("cible sans clé AT-SPI");
    };
    let Some(o) = objet_de_cle(cle) else {
        return Tentative::non_envoye("cible lue par une autre source qu'AT-SPI");
    };
    if let Some(d) = options.dans.as_deref() {
        let titre = candidat.fenetre.clone().unwrap_or_default();
        if !d.trim().is_empty() && !titre.to_lowercase().contains(&d.trim().to_lowercase()) {
            return Tentative::refus(
                Code::Usage,
                format!("la cible est dans « {titre} », pas dans « {d} »"),
            );
        }
    }
    // 1. L'objet relu à l'instant : vivant, même rôle, affiché, activé.
    let vue = match lire_vue(lecteur, &o, fin).await {
        Ok(v) => v,
        Err(r) => {
            return Tentative::refus(
                Code::Introuvable,
                format!("{r} : relis l'écran (`ecran regard`)"),
            )
        }
    };
    let tk = boite_a_outils(lecteur, &o, fin).await;
    if let Some(t) = inapte(geste, candidat, &vue, &tk) {
        return t;
    }
    // La fenêtre de la cible est connue du lecteur (cadre AT-SPI) : nécessaire pour relire et pour la garde modale.
    if let Some(w) = candidat.wid {
        if !lecteur.racines.contains_key(&w) {
            rafraichir(lecteur, w, fin).await;
        }
    }
    if !geste.est_lecture() {
        if let Some(m) = modale_bloquante(lecteur, &o, candidat.wid, fin).await {
            return Tentative::refus(
                Code::Introuvable,
                format!(
                    "la boîte modale « {m} » est ouverte : la cible est derrière, rien n'est parti"
                ),
            );
        }
    }
    // 2. Le geste.
    let t = match geste {
        Geste::Cliquer { bouton, nombre } => {
            cliquer(lecteur, candidat, &o, &vue, *bouton, *nombre, fin).await
        }
        Geste::Cocher | Geste::Decocher => {
            cocher(lecteur, &o, &vue, matches!(geste, Geste::Cocher), fin).await
        }
        Geste::Remplir {
            valeur,
            secret,
            mode,
            multiligne,
        } => {
            let Some(v) = valeur.texte() else {
                return Tentative::refus(Code::Usage, "valeur absente (stdin non lu)");
            };
            remplir(
                lecteur,
                candidat,
                &o,
                &vue,
                &tk,
                v,
                *secret,
                *mode,
                *multiligne,
                fin,
            )
            .await
        }
        Geste::Taper { texte } => {
            let Some(v) = texte.texte() else {
                return Tentative::refus(Code::Usage, "texte absent (stdin non lu)");
            };
            taper(lecteur, candidat, &o, &vue, &tk, v, fin).await
        }
        Geste::Choisir { option } => choisir(lecteur, &o, &vue, &tk, option, fin).await,
        Geste::Regler { valeur } => regler(lecteur, &o, &vue, *valeur, fin).await,
        Geste::Montrer => montrer(lecteur, candidat, &o, &vue, fin).await,
        Geste::Lire => lire(lecteur, candidat, &o, &vue, fin).await,
        _ => Tentative::non_envoye(format!("{} : pas de voie AT-SPI", geste.verbe())),
    };
    // 3. Le modèle suit : la fenêtre sera relue au prochain tour du lecteur.
    if t.livraison != ecran_commun::Livraison::NonEnvoye {
        if let Some(w) = candidat.wid {
            lecteur.partage.write().await.programmer(w);
        }
    }
    t
}

/// Les gestes (ou leurs options) qui n'ont pas de voie sémantique : la raison, sinon `None`.
pub(crate) fn sans_voie_atspi(geste: &Geste, o: &Options) -> Option<String> {
    match geste {
        Geste::Cliquer { bouton, nombre } => {
            if *nombre != 1 {
                return Some("double ou triple clic : pas de voie AT-SPI, la vraie souris".into());
            }
            if *bouton == Bouton::Milieu {
                return Some("clic du milieu : pas de voie AT-SPI, la vraie souris".into());
            }
            if !o.avec.is_empty() {
                return Some("--avec : les modificateurs se tiennent au vrai clavier".into());
            }
            if o.lent {
                return Some("--lent : trajet de la vraie souris demandé".into());
            }
            None
        }
        Geste::Remplir { .. } => {
            if o.puis.is_some() {
                return Some(
                    "--entree / --tab : la touche part du vrai clavier, toute la saisie aussi"
                        .into(),
                );
            }
            if o.coller {
                return Some("--coller : passe par le presse-papiers et le vrai clavier".into());
            }
            None
        }
        Geste::Taper { .. } => {
            // `taper "…" --dans @"champ" --entree` (campagne d'essais : le message à Charli) : InsertText écrivait le
            // texte et la touche Entrée ne partait jamais (contrat rejoué le 12/11).
            if o.puis.is_some() {
                return Some(
                    "--entree : la touche part du vrai clavier, toute la saisie aussi".into(),
                );
            }
            if o.coller {
                return Some("--coller : passe par le presse-papiers et le vrai clavier".into());
            }
            None
        }
        Geste::Cocher
        | Geste::Decocher
        | Geste::Choisir { .. }
        | Geste::Regler { .. }
        | Geste::Montrer
        | Geste::Lire => None,
        Geste::Survoler
        | Geste::Touche { .. }
        | Geste::Defiler { .. }
        | Geste::Glisser { .. }
        | Geste::Attendre { .. } => Some(format!(
            "{} : pas de voie AT-SPI (vraie souris ou vrai clavier)",
            geste.verbe()
        )),
    }
}

/// La cible relue est-elle apte au geste ? Un refus arrête l'échelle (une vraie souris viserait le même objet impropre).
fn inapte(geste: &Geste, c: &Candidat, vue: &Vue, tk: &str) -> Option<Tentative> {
    let nom = if c.nom.trim().is_empty() {
        vue.designer()
    } else {
        format!("« {} »", c.nom)
    };
    if !vue.etats.contains(State::Visible) {
        return Some(Tentative::refus(
            Code::Introuvable,
            format!("{nom} n'est plus affiché (objet disparu ou caché) : relis l'écran"),
        ));
    }
    if !c.role.is_empty() {
        if let Some(r) = arbre::libelle(&vue.role_nom) {
            if r != c.role {
                return Some(Tentative::refus(
                    Code::Introuvable,
                    format!(
                        "l'objet a changé (rôle {r} au lieu de {}) : relis l'écran",
                        c.role
                    ),
                ));
            }
        }
    }
    let lecture = geste.est_lecture();
    // Chromium marque des nœuds affichés `VISIBLE` sans `SHOWING` (carte 06 § 10) : pas de conclusion « hors vue ».
    if !lecture
        && !matches!(geste, Geste::Montrer)
        && !vue.etats.contains(State::Showing)
        && !est_chromium(tk)
    {
        return Some(Tentative::refus(
            Code::Introuvable,
            format!("{nom} est hors vue : `ecran montrer` d'abord, rien n'est parti"),
        ));
    }
    if !lecture && !vue.active() {
        return Some(Tentative::refus(
            Code::Introuvable,
            format!("{nom} est désactivé : rien n'est parti"),
        ));
    }
    None
}

async fn cliquer(
    l: &Lecteur,
    c: &Candidat,
    o: &ObjectRefOwned,
    vue: &Vue,
    bouton: Bouton,
    nombre: u8,
    fin: Instant,
) -> Tentative {
    if nombre != 1 || bouton == Bouton::Milieu {
        return Tentative::non_envoye("clic sans voie AT-SPI");
    }
    let verbes: Vec<&'static str> = match bouton {
        Bouton::Droit => VERBES_MENU_CONTEXTUEL.to_vec(),
        _ => match verbes_clic(&vue.role_nom) {
            Some(v) => v,
            None => {
                return Tentative::non_envoye(format!(
                    "un {} se clique à la vraie souris (curseur, focus) : pas d'action AT-SPI équivalente",
                    vue.role_nom
                ))
            }
        },
    };
    let noms = if vue.ifaces.contains(Interface::Action) {
        match lire_actions(l, o, fin).await {
            Ok(n) => n,
            Err(t) => return t,
        }
    } else {
        vec![]
    };
    let (objet, idx, verbe) = match choisir_verbe(&noms, &verbes) {
        Some((i, v)) => (o.clone(), i, v),
        None if bouton == Bouton::Gauche && vue.etats.contains(State::HasPopup) => {
            match bascule_interne(l, o, fin).await {
                Some(x) => x,
                None => {
                    return Tentative::non_envoye(format!(
                        "aucune action de clic (annoncées : {}), ni bouton bascule interne",
                        liste_noms(&noms)
                    ))
                }
            }
        }
        None => {
            return Tentative::non_envoye(format!(
                "aucune action de clic (annoncées : {})",
                liste_noms(&noms)
            ))
        }
    };
    // Le calme d'avant : deux lectures à ~120 ms ; ce qui change TOUT SEUL (horloge, progression, compteur vivant)
    // ne compte pas comme effet du clic (relecture du 11/11).
    let avant = signature(l, o, c.wid, fin).await;
    tokio::time::sleep(CALME_AVANT.min(fin.saturating_duration_since(Instant::now()))).await;
    let avant2 = signature(l, o, c.wid, fin).await;
    let vivants = lignes_vivantes(avant.as_ref(), avant2.as_ref());
    let avant = avant2.or(avant);
    let t0 = Instant::now();
    let reponse = match faire_action(l, &objet, idx, &verbe, fin).await {
        Ok(r) => r,
        Err(t) => return t,
    };
    let refus_annonce = if reponse {
        ""
    } else {
        " (l'application a répondu « échec »)"
    };
    let Some(avant) = avant else {
        return Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("action « {verbe} »{refus_annonce} ; pas de relecture possible"),
        );
    };
    let issue = observer(
        || signature(l, o, c.wid, fin),
        Some(&avant),
        |s: &Signature| difference_reelle(&avant, s, &vivants),
        fin,
    )
    .await;
    // Stable mais différent seulement par des lignes vivantes, ou par une fenêtre devenue illisible : inchangé.
    let issue = match issue {
        Issue::Autre(x) if !difference_reelle(&avant, &x, &vivants) => Issue::Inchange(x),
        i => i,
    };
    match issue {
        Issue::Atteint(apres) | Issue::Autre(apres) => {
            let (quoi, apparus) = decrire_changement(&avant, &apres);
            let mut t =
                Tentative::envoye(Effet::Verifie, format!("action « {verbe} »{refus_annonce}"))
                    .avec_preuve("relu", format!("{quoi} (en {} ms)", ms(t0)));
            t.apparus = apparus;
            t
        }
        Issue::Inchange(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!(
                "action « {verbe} » envoyée{refus_annonce}, rien n'a changé en {} ms",
                ms(t0)
            ),
        ),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("action « {verbe} »{refus_annonce} ; relecture coupée par l'échéance"),
        ),
    }
}

fn liste_noms(noms: &[String]) -> String {
    if noms.is_empty() {
        "aucune".into()
    } else {
        noms.iter()
            .take(8)
            .map(|n| format!("« {n} »"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Coché ? (`CHECKED`, ou `PRESSED` pour un bouton bascule GTK4, carte 10 § 3.2).
fn coche(role: &str, s: &StateSet) -> bool {
    s.contains(State::Checked) || (role == "toggle button" && s.contains(State::Pressed))
}

async fn cocher(
    l: &Lecteur,
    o: &ObjectRefOwned,
    vue: &Vue,
    voulu: bool,
    fin: Instant,
) -> Tentative {
    if !role_a_cocher(&vue.role_nom) {
        return Tentative::refus(
            Code::Usage,
            format!(
                "{} n'est pas une case à cocher (rôle {})",
                vue.designer(),
                vue.role_nom
            ),
        );
    }
    if !voulu && vue.role_nom.contains("radio") {
        return Tentative::refus(
            Code::Usage,
            "une radio ne se décoche pas : coche une autre option",
        );
    }
    if vue.etats.contains(State::Indeterminate) {
        return Tentative::refus(
            Code::Introuvable,
            "état indéterminé : l'effet d'une bascule n'est pas prévisible, rien n'est parti",
        );
    }
    let etat = coche(&vue.role_nom, &vue.etats);
    if etat == voulu {
        return Tentative::deja_fait(if voulu {
            "relu coché"
        } else {
            "relu décoché"
        });
    }
    let noms = match lire_actions(l, o, fin).await {
        Ok(n) => n,
        Err(t) => return t,
    };
    let verbes = if voulu {
        VERBES_COCHER
    } else {
        VERBES_DECOCHER
    };
    let Some((idx, verbe)) = choisir_verbe(&noms, verbes) else {
        return Tentative::non_envoye(format!(
            "aucune action de bascule (annoncées : {})",
            liste_noms(&noms)
        ));
    };
    let t0 = Instant::now();
    if let Err(t) = faire_action(l, o, idx, &verbe, fin).await {
        return t;
    }
    let role = vue.role_nom.clone();
    let lire_etat = || {
        let role = role.clone();
        async move {
            let p = l.accessible(o).await?;
            let s = borne(fin, D_LECTURE, p.get_state()).await.ok()?;
            Some(coche(&role, &s))
        }
    };
    match observer(lire_etat, Some(&etat), |e: &bool| *e == voulu, fin).await {
        Issue::Atteint(_) => Tentative::envoye(Effet::Verifie, format!("action « {verbe} »"))
            .avec_preuve(
                "relu",
                format!(
                    "{} en {} ms",
                    if voulu { "coché" } else { "décoché" },
                    ms(t0)
                ),
            ),
        Issue::Inchange(_) | Issue::Autre(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!(
                "action « {verbe} » envoyée, état inchangé après {} ms",
                ms(t0)
            ),
        ),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("action « {verbe} » ; relecture coupée par l'échéance"),
        ),
    }
}

/// Le libellé du champ selon le modèle (relation `labelled-by`), pour reconnaître un champ secret.
async fn libelle_connu(l: &Lecteur, cle: &str) -> Option<String> {
    l.partage
        .read()
        .await
        .actionnables
        .get(cle)
        .and_then(|a| a.libelle.clone())
}

/// Le champ est-il secret ? (déclaré, marqué par un `--secret` passé, nommé comme tel)
async fn secret_connu(l: &Lecteur, cle: &str, vue: &Vue, demande: bool) -> bool {
    if demande || l.partage.read().await.secrets.contains(cle) {
        return true;
    }
    let lib = libelle_connu(l, cle).await;
    arbre::champ_secret(&vue.role_nom, &vue.nom, lib.as_deref())
}

/// Les refus communs à l'écriture de texte.
fn refus_ecriture(vue: &Vue, tk: &str) -> Option<Tentative> {
    if !vue.ifaces.contains(Interface::EditableText) {
        return Some(Tentative::non_envoye(
            "pas d'interface EditableText (champ web : DevTools ; sinon le vrai clavier)",
        ));
    }
    if est_gecko(tk) {
        return Some(Tentative::non_envoye(
            "Firefox (Gecko) accepte EditableText sans l'appliquer (carte 06 § 10) : le vrai clavier",
        ));
    }
    if vue.etats.contains(State::ReadOnly) || !vue.etats.contains(State::Editable) {
        return Some(Tentative::refus(
            Code::Introuvable,
            format!("{} est en lecture seule : rien n'est parti", vue.designer()),
        ));
    }
    None
}

/// Ce que dit une relecture de champ, sans jamais citer son contenu.
fn dire_contenu(c: &Contenu, secret: bool) -> String {
    let n = c.longueur();
    if secret {
        format!("{n} caractère(s), valeur non lue (secret)")
    } else {
        format!("{n} caractère(s)")
    }
}

#[allow(clippy::too_many_arguments)]
async fn remplir(
    l: &Lecteur,
    c: &Candidat,
    o: &ObjectRefOwned,
    vue: &Vue,
    tk: &str,
    valeur: &str,
    secret_demande: bool,
    mode: ModeRemplir,
    multiligne: bool,
    fin: Instant,
) -> Tentative {
    if !multiligne && mode != ModeRemplir::Vider && valeur.contains('\n') {
        return Tentative::refus(
            Code::Usage,
            "la valeur contient un saut de ligne : --multiligne",
        );
    }
    if let Some(t) = refus_ecriture(vue, tk) {
        return t;
    }
    let cle = c.cle.clone().unwrap_or_default();
    let secret = secret_connu(l, &cle, vue, secret_demande).await;
    if secret {
        // Avant toute écriture : la prochaine relecture ne lira jamais ce champ en clair.
        l.partage.write().await.secrets.insert(cle.clone());
        crate::finitions::secrets::retenir_au_service(&cle);
    }
    let avant = lire_contenu(l, o, secret, fin).await;
    let qt = est_qt(tk);
    // L'état voulu, en texte (clair) ou en longueur (secret).
    let voulu: Option<Contenu> = match (mode, &avant) {
        (ModeRemplir::Vider, _) => Some(if secret {
            Contenu::Longueur(0)
        } else {
            Contenu::Texte(String::new())
        }),
        (ModeRemplir::Remplacer, _) => Some(if secret {
            Contenu::Longueur(valeur.chars().count() as i32)
        } else {
            Contenu::Texte(valeur.to_string())
        }),
        (ModeRemplir::Ajouter, Some(Contenu::Texte(t))) => {
            Some(Contenu::Texte(format!("{t}{valeur}")))
        }
        (ModeRemplir::Ajouter, Some(Contenu::Longueur(n))) => {
            Some(Contenu::Longueur(n + valeur.chars().count() as i32))
        }
        (ModeRemplir::Ajouter, None) => {
            return Tentative::non_envoye(
                "contenu du champ illisible : la fin du texte est inconnue, rien n'est parti",
            )
        }
    };
    // Déjà dans l'état voulu (relu AVANT) : aucun geste. Un secret ne se juge que vide (sa longueur ne prouve rien).
    if let (Some(a), Some(v)) = (&avant, &voulu) {
        let sur = !secret || mode == ModeRemplir::Vider;
        if mode != ModeRemplir::Ajouter && sur && a == v {
            return Tentative::deja_fait(format!(
                "relu : le champ contient déjà la valeur ({})",
                dire_contenu(a, secret)
            ));
        }
    }
    let Some(ed) = l.texte_editable(o).await else {
        return Tentative::non_envoye("interface EditableText injoignable, rien n'est parti");
    };
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        return Tentative::non_envoye("échéance trop proche pour agir et relire, rien n'est parti");
    }
    let t0 = Instant::now();
    if let Some(s) = stop_a_l_instant() {
        return refus_stop(&s);
    }
    // Route 1 : SetTextContents (remplacer, vider) ; InsertText en fin de champ (ajouter).
    let route1 = match mode {
        ModeRemplir::Ajouter => {
            let pos = avant.as_ref().map(|a| a.longueur()).unwrap_or(0);
            borne(
                fin,
                D_GESTE,
                ed.insert_text(pos, valeur, longueur_unites(valeur, qt)),
            )
            .await
        }
        ModeRemplir::Vider => borne(fin, D_GESTE, ed.set_text_contents("")).await,
        ModeRemplir::Remplacer => borne(fin, D_GESTE, ed.set_text_contents(valeur)).await,
    };
    let quoi1 = if mode == ModeRemplir::Ajouter {
        "InsertText"
    } else {
        "SetTextContents"
    };
    let route2_permise = mode != ModeRemplir::Ajouter;
    match route1 {
        Ok(_) => {}
        Err(Echec::Dbus(e)) if classer(&e) == Classe::Rejete && route2_permise => {
            // La méthode a été refusée sans être exécutée : la route 2, tout de suite (rien n'est parti).
            return remplir_route2(
                l,
                o,
                &ed,
                &avant,
                voulu.as_ref(),
                valeur,
                mode,
                secret,
                qt,
                fin,
                t0,
                true,
            )
            .await;
        }
        Err(e) => return tentative_d_echec(e, quoi1),
    }
    let Some(voulu) = voulu else {
        return Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{quoi1} ; contenu d'avant illisible, pas de relecture possible"),
        );
    };
    // Un secret se juge à sa longueur : si elle ne change pas, l'écriture n'est pas prouvable.
    if secret && avant.as_ref() == Some(&voulu) && mode == ModeRemplir::Remplacer {
        return Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{quoi1} ; même longueur avant et après : écriture d'un secret non prouvable"),
        );
    }
    let lire_c = || lire_contenu(l, o, secret, fin);
    match observer(lire_c, avant.as_ref(), |x: &Contenu| *x == voulu, fin).await {
        Issue::Atteint(x) => Tentative::envoye(Effet::Verifie, quoi1).avec_preuve(
            "relu",
            format!("conforme : {} (en {} ms)", dire_contenu(&x, secret), ms(t0)),
        ),
        Issue::Inchange(_) if route2_permise => {
            // Relu inchangé après stabilité, geste à état absolu, état relu juste avant : la route 2 peut agir
            // (§ 2 bis point 1 a, b, c).
            remplir_route2(
                l,
                o,
                &ed,
                &avant,
                Some(&voulu),
                valeur,
                mode,
                secret,
                qt,
                fin,
                t0,
                false,
            )
            .await
        }
        Issue::Inchange(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!("{quoi1} envoyé, champ inchangé après {} ms", ms(t0)),
        ),
        Issue::Autre(x) => conclure_autre(&x, &voulu, secret, quoi1),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{quoi1} ; relecture coupée par l'échéance"),
        ),
    }
}

/// Le champ relu stable, mais ni l'ancienne ni la nouvelle valeur : tronqué (Partiel) ou transformé par l'application.
fn conclure_autre(x: &Contenu, voulu: &Contenu, secret: bool, quoi: &str) -> Tentative {
    let tronque = match (x, voulu) {
        (Contenu::Texte(a), Contenu::Texte(b)) => !a.is_empty() && b.starts_with(a.as_str()),
        (Contenu::Longueur(a), Contenu::Longueur(b)) => a < b,
        _ => false,
    };
    if tronque {
        Tentative::envoye(
            Effet::Partiel,
            format!(
                "{quoi} : texte tronqué ({} au lieu de {})",
                dire_contenu(x, secret),
                voulu.longueur()
            ),
        )
    } else {
        Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!(
                "{quoi} : relu une autre valeur ({} au lieu de {}) — l'application l'a peut-être mise en forme",
                dire_contenu(x, secret),
                voulu.longueur()
            ),
        )
    }
}

/// Route 2 de `remplir`/`vider` : DeleteText(0, n) puis InsertText(0, valeur). État relu juste avant d'agir (si
/// l'effet de la route 1 était finalement arrivé : `deja_fait`).
#[allow(clippy::too_many_arguments)]
async fn remplir_route2(
    l: &Lecteur,
    o: &ObjectRefOwned,
    ed: &atspi::proxy::editable_text::EditableTextProxy<'_>,
    avant: &Option<Contenu>,
    voulu: Option<&Contenu>,
    valeur: &str,
    mode: ModeRemplir,
    secret: bool,
    qt: bool,
    fin: Instant,
    t0: Instant,
    premiere: bool,
) -> Tentative {
    // État relu juste avant d'agir (§ 2 bis point 1 c) : l'effet de la route 1 est peut-être arrivé tard.
    let maintenant_lu = lire_contenu(l, o, secret, fin).await;
    if !premiere {
        if let (Some(m), Some(v)) = (&maintenant_lu, voulu) {
            if m == v && maintenant_lu != *avant {
                return Tentative::envoye(Effet::Verifie, "SetTextContents (effet arrivé tard)")
                    .avec_preuve("relu", format!("conforme : {}", dire_contenu(m, secret)));
            }
        }
    }
    let n = maintenant_lu
        .as_ref()
        .or(avant.as_ref())
        .map(|c| c.longueur())
        .unwrap_or(0);
    if let Some(s) = stop_a_l_instant() {
        return if premiere {
            refus_stop(&s)
        } else {
            Tentative::envoye(
                Effet::SansEffetProbable,
                format!("SetTextContents envoyé sans effet relu ; arrêté avant DeleteText + InsertText ({s})"),
            )
        };
    }
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        let t = if premiere {
            Tentative::non_envoye(
                "échéance trop proche pour la route DeleteText + InsertText, rien n'est parti",
            )
        } else {
            Tentative::envoye(
                Effet::SansEffetProbable,
                "SetTextContents envoyé sans effet ; plus le temps d'essayer DeleteText + InsertText",
            )
        };
        return t;
    }
    if n > 0 {
        match borne(fin, D_GESTE, ed.delete_text(0, n)).await {
            Ok(_) => {}
            Err(e) if premiere => return tentative_d_echec(e, "DeleteText"),
            Err(e) => {
                // La route 1 est partie (sans effet relu) : quoi qu'il arrive ici, la livraison n'est plus « rien ».
                let mut t = tentative_d_echec(e, "DeleteText");
                if t.livraison == ecran_commun::Livraison::NonEnvoye {
                    t = Tentative::envoye(
                        Effet::SansEffetProbable,
                        format!("SetTextContents sans effet, puis {}", t.raison),
                    );
                }
                return t;
            }
        }
    }
    if mode != ModeRemplir::Vider && !valeur.is_empty() {
        match borne(
            fin,
            D_GESTE,
            ed.insert_text(0, valeur, longueur_unites(valeur, qt)),
        )
        .await
        {
            Ok(_) => {}
            Err(Echec::Delai) => {
                return Tentative::peut_etre(
                    "InsertText : pas de réponse à temps après l'effacement",
                )
            }
            Err(Echec::Dbus(e)) => {
                return Tentative::envoye(
                    Effet::Partiel,
                    format!(
                        "ancien texte effacé, insertion refusée ({}) : le champ est peut-être vide",
                        nom_erreur(&e)
                    ),
                )
            }
        }
    }
    let quoi = "DeleteText + InsertText";
    let Some(voulu) = voulu else {
        return Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{quoi} ; pas de relecture possible"),
        );
    };
    let lire_c = || lire_contenu(l, o, secret, fin);
    match observer(
        lire_c,
        maintenant_lu.as_ref(),
        |x: &Contenu| x == voulu,
        fin,
    )
    .await
    {
        Issue::Atteint(x) => Tentative::envoye(Effet::Verifie, quoi).avec_preuve(
            "relu",
            format!("conforme : {} (en {} ms)", dire_contenu(&x, secret), ms(t0)),
        ),
        Issue::Inchange(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!("{quoi} envoyés, champ inchangé après {} ms", ms(t0)),
        ),
        Issue::Autre(x) => conclure_autre(&x, voulu, secret, quoi),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{quoi} ; relecture coupée par l'échéance"),
        ),
    }
}

async fn taper(
    l: &Lecteur,
    c: &Candidat,
    o: &ObjectRefOwned,
    vue: &Vue,
    tk: &str,
    texte: &str,
    fin: Instant,
) -> Tentative {
    if texte.chars().any(|ch| ch.is_control()) {
        return Tentative::non_envoye(
            "caractères de contrôle (Entrée, Tab…) : ils ont un sens au clavier, le vrai clavier",
        );
    }
    if texte.is_empty() {
        return Tentative::refus(Code::Usage, "texte vide");
    }
    if let Some(t) = refus_ecriture(vue, tk) {
        return t;
    }
    let cle = c.cle.clone().unwrap_or_default();
    let secret = secret_connu(l, &cle, vue, false).await;
    let Some(tp) = l.texte(o).await else {
        return Tentative::non_envoye(
            "interface Text injoignable (curseur illisible), rien n'est parti",
        );
    };
    // `taper` dans un champ AJOUTE À LA FIN, quel que soit le barreau (A2 DevTools : fin du champ ; A3 : ctrl+End après
    // le clic) : jamais « au curseur », qui vaut le début d'un champ jamais visité (relecture du 11/11).
    let Ok(n) = borne(fin, D_LECTURE, tp.character_count()).await else {
        return Tentative::non_envoye("longueur du champ illisible, rien n'est parti");
    };
    let fin_du_champ = n.max(0);
    let avant = lire_contenu(l, o, secret, fin).await;
    let voulu = match &avant {
        Some(Contenu::Texte(t)) => Some(Contenu::Texte(inserer_au_curseur(
            t,
            t.chars().count(),
            texte,
        ))),
        Some(Contenu::Longueur(n)) => Some(Contenu::Longueur(n + texte.chars().count() as i32)),
        None => None,
    };
    let Some(ed) = l.texte_editable(o).await else {
        return Tentative::non_envoye("interface EditableText injoignable, rien n'est parti");
    };
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        return Tentative::non_envoye("échéance trop proche pour agir et relire, rien n'est parti");
    }
    let t0 = Instant::now();
    if let Some(s) = stop_a_l_instant() {
        return refus_stop(&s);
    }
    if let Err(e) = borne(
        fin,
        D_GESTE,
        ed.insert_text(fin_du_champ, texte, longueur_unites(texte, est_qt(tk))),
    )
    .await
    {
        return tentative_d_echec(e, "InsertText");
    }
    let Some(voulu) = voulu else {
        return Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            "InsertText en fin de champ ; contenu d'avant illisible, pas de relecture possible",
        );
    };
    let lire_c = || lire_contenu(l, o, secret, fin);
    match observer(lire_c, avant.as_ref(), |x: &Contenu| *x == voulu, fin).await {
        Issue::Atteint(x) => Tentative::envoye(Effet::Verifie, "InsertText en fin de champ")
            .avec_preuve(
                "relu",
                format!("conforme : {} (en {} ms)", dire_contenu(&x, secret), ms(t0)),
            ),
        Issue::Inchange(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!("InsertText envoyé, champ inchangé après {} ms", ms(t0)),
        ),
        Issue::Autre(x) => conclure_autre(&x, &voulu, secret, "InsertText"),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            "InsertText ; relecture coupée par l'échéance",
        ),
    }
}

// --- choisir ---------------------------------------------------------------------------------------------------

/// Rôles d'une option de liste ou de menu.
fn role_option(r: Role) -> bool {
    matches!(
        r,
        Role::MenuItem
            | Role::ListItem
            | Role::RadioMenuItem
            | Role::CheckMenuItem
            | Role::TreeItem
            | Role::TableCell
            | Role::PageTab
    )
}

/// Le nom d'un objet, sinon celui du premier label de ses descendants, en ordre de lecture (une ligne de liste GTK4
/// n'a pas de nom : son label, si ; le label de la valeur d'une liste déroulante GTK4 est à 6 niveaux sous son
/// bouton bascule, mesuré sur zenity le 11/11). Bornée : 8 niveaux, 80 objets.
async fn nom_ou_label(l: &Lecteur, o: &ObjectRefOwned, fin: Instant) -> Option<String> {
    let p = l.accessible(o).await?;
    let nom = borne(fin, D_LECTURE, p.name()).await.ok()?;
    if !nom.trim().is_empty() {
        return Some(nom);
    }
    let mut file = vec![(o.clone(), 0u8)];
    let mut vus = 0;
    while let Some((x, prof)) = file.pop() {
        vus += 1;
        if vus > 80 || Instant::now() >= fin {
            break;
        }
        let Some(px) = l.accessible(&x).await else {
            continue;
        };
        if prof > 0 {
            if let Ok(Role::Label) = borne(fin, D_LECTURE, px.get_role()).await {
                if let Ok(n) = borne(fin, D_LECTURE, px.name()).await {
                    if !n.trim().is_empty() {
                        return Some(n);
                    }
                }
            }
        }
        if prof < 8 {
            if let Ok(enfants) = borne(fin, D_LECTURE, px.get_children()).await {
                for e in enfants.into_iter().rev() {
                    file.push((e, prof + 1));
                }
            }
        }
    }
    None
}

/// La valeur affichée par une liste : le label de son bouton bascule (GTK4), son nom (liste déroulante GTK3), ou
/// l'enfant sélectionné (liste à interface Selection).
async fn valeur_affichee(
    l: &Lecteur,
    o: &ObjectRefOwned,
    vue: &Vue,
    fin: Instant,
) -> Option<String> {
    if vue.role_nom == "combo box" {
        if let Some((bascule, _, _)) = bascule_interne(l, o, fin).await {
            // Le label du bouton bascule, hors popover (le popover est un frère, pas un enfant du bouton).
            let p = l.accessible(&bascule).await?;
            let enfants = borne(fin, D_LECTURE, p.get_children()).await.ok()?;
            for e in enfants {
                if let Some(n) = nom_ou_label(l, &e, fin).await {
                    return Some(n);
                }
            }
        }
        let p = l.accessible(o).await?;
        let nom = borne(fin, D_LECTURE, p.name()).await.ok()?;
        return Some(nom);
    }
    if vue.ifaces.contains(Interface::Selection) {
        let s = l.selection(o).await?;
        let k = borne(fin, D_LECTURE, s.n_selected_children()).await.ok()?;
        if k != 1 {
            return Some(String::new());
        }
        let enfant = borne(fin, D_LECTURE, s.get_selected_child(0)).await.ok()?;
        return nom_ou_label(l, &enfant, fin).await;
    }
    None
}

/// Une option trouvée : l'objet et son parent (pour `SelectChild`).
struct OptionTrouvee {
    objet: ObjectRefOwned,
    parent: ObjectRefOwned,
}

/// Les options dont le nom (ou le label) vaut `option` (normalisée), sous `racine` ; et les noms d'options vus.
async fn chercher_options(
    l: &Lecteur,
    racine: &ObjectRefOwned,
    option: &str,
    fin: Instant,
) -> (Vec<OptionTrouvee>, Vec<String>) {
    let mut trouvees = vec![];
    let mut vues: Vec<String> = vec![];
    let mut file: std::collections::VecDeque<(ObjectRefOwned, ObjectRefOwned, u8)> =
        std::collections::VecDeque::new();
    file.push_back((racine.clone(), racine.clone(), 0));
    let mut n = 0;
    while let Some((x, parent, prof)) = file.pop_front() {
        n += 1;
        if n > 600 || Instant::now() + D_LECTURE >= fin {
            break;
        }
        let Some(px) = l.accessible(&x).await else {
            continue;
        };
        if prof > 0 {
            if let Ok(r) = borne(fin, D_LECTURE, px.get_role()).await {
                if role_option(r) {
                    if let Some(nom) = nom_ou_label(l, &x, fin).await {
                        if normaliser(&nom) == option {
                            trouvees.push(OptionTrouvee {
                                objet: x.clone(),
                                parent: parent.clone(),
                            });
                        }
                        if vues.len() < 12 {
                            vues.push(nom);
                        }
                    }
                    continue;
                }
            }
        }
        if prof < 10 {
            if let Ok(enfants) = borne(fin, D_LECTURE, px.get_children()).await {
                for e in enfants.into_iter().take(200) {
                    file.push_back((e, x.clone(), prof + 1));
                }
            }
        }
    }
    (trouvees, vues)
}

/// L'indice de `objet` dans `parent`, prouvé : `GetIndexInParent` puis `GetChildAtIndex` qui rend bien cet objet ;
/// pour GTK4 en plus, la preuve comptée qu'aucun enfant caché ne décale les indices de `SelectChild` (carte 06 § 2.2).
async fn indice_prouve(
    l: &Lecteur,
    objet: &ObjectRefOwned,
    parent: &ObjectRefOwned,
    gtk4: bool,
    fin: Instant,
) -> Option<i32> {
    let po = l.accessible(objet).await?;
    let i = borne(fin, D_LECTURE, po.get_index_in_parent()).await.ok()?;
    let pp = l.accessible(parent).await?;
    let x = borne(fin, D_LECTURE, pp.get_child_at_index(i)).await.ok()?;
    if arbre::cle(&x) != arbre::cle(objet) {
        return None;
    }
    if gtk4 {
        let n = borne(fin, D_LECTURE, pp.get_children()).await.ok()?.len() as i32;
        let s = l.selection(parent).await?;
        borne(fin, D_LECTURE, s.is_child_selected(n - 1))
            .await
            .ok()?;
        if borne(fin, D_LECTURE, s.is_child_selected(n)).await.is_ok() {
            return None; // un enfant de plus que ceux qu'on voit : indices non prouvés
        }
    }
    Some(i)
}

/// Le plus proche ancêtre de `o` (au plus 6 niveaux) qui annonce `default.activate` (popover GTK4).
async fn activateur(
    l: &Lecteur,
    o: &ObjectRefOwned,
    fin: Instant,
) -> Option<(ObjectRefOwned, i32, String)> {
    let mut courant = o.clone();
    for _ in 0..6 {
        let p = l.accessible(&courant).await?;
        let parent = borne(fin, D_LECTURE, p.parent()).await.ok()?;
        if parent.is_null() {
            return None;
        }
        if let Ok(noms) = lire_actions(l, &parent, fin).await {
            if let Some((i, v)) = choisir_verbe(&noms, &["default.activate"]) {
                return Some((parent, i, v));
            }
        }
        courant = parent;
    }
    None
}

/// Une tentative de refus APRÈS un geste (la liste a été dépliée) : la livraison dit qu'un geste est parti.
fn refus_apres_envoi(raison: String) -> Tentative {
    let mut t = Tentative::envoye(Effet::Refuse, raison);
    t.code_refus = Some(Code::Introuvable);
    t
}

/// Fin d'un `choisir` qui n'aboutit pas : une liste dépliée par nous est refermée (même bouton bascule), et la
/// livraison dit qu'un geste est parti ; sinon rien n'est parti.
async fn refermer(
    l: &Lecteur,
    liste: &ObjectRefOwned,
    deplie: &Option<(ObjectRefOwned, i32, String)>,
    fin: Instant,
    raison: String,
) -> Tentative {
    let Some((b, i, v)) = deplie else {
        return Tentative::refus(Code::Introuvable, format!("{raison}, rien n'est parti"));
    };
    let etat = if faire_action(l, b, *i, v, fin).await.is_err() {
        "laissée ouverte (repliage non envoyé)"
    } else {
        // Le repliage se juge à la relecture de l'état « déplié » de la liste, pas à la réponse de l'action.
        let limite = (Instant::now() + Duration::from_millis(1500)).min(fin);
        let lire_deplie = || async move {
            let p = l.accessible(liste).await?;
            let s = borne(limite, D_LECTURE, p.get_state()).await.ok()?;
            Some(s.contains(State::Expanded))
        };
        match observer(lire_deplie, Some(&true), |d: &bool| !*d, limite).await {
            Issue::Atteint(_) => "refermée (relu)",
            _ => "repliage envoyé, non relu",
        }
    };
    refus_apres_envoi(format!("{raison} (liste dépliée puis {etat})"))
}

async fn choisir(
    l: &Lecteur,
    o: &ObjectRefOwned,
    vue: &Vue,
    tk: &str,
    option: &str,
    fin: Instant,
) -> Tentative {
    let voulu = normaliser(option);
    if voulu.is_empty() {
        return Tentative::refus(Code::Usage, "option vide");
    }
    let lue = valeur_affichee(l, o, vue, fin).await;
    if lue.as_deref().map(normaliser).as_deref() == Some(voulu.as_str()) {
        return Tentative::deja_fait(format!("relu : « {option} » déjà choisi"));
    }
    let t0 = Instant::now();
    let (mut options, mut vues) = chercher_options(l, o, &voulu, fin).await;
    // Liste GTK4 repliée : ses options n'existent qu'une fois dépliée. Dérouler est un geste.
    let mut deplie: Option<(ObjectRefOwned, i32, String)> = None;
    if options.is_empty()
        && vue.etats.contains(State::Expandable)
        && !vue.etats.contains(State::Expanded)
    {
        let Some((b, i, v)) = bascule_interne(l, o, fin).await else {
            return Tentative::non_envoye("liste repliée sans action AT-SPI pour la dérouler");
        };
        if let Err(t) = faire_action(l, &b, i, &v, fin).await {
            return t;
        }
        deplie = Some((b, i, v));
        let limite = (Instant::now() + D_DEROULER).min(fin);
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let (x, y) = chercher_options(l, o, &voulu, fin).await;
            options = x;
            vues = y;
            if !options.is_empty() || !vues.is_empty() || Instant::now() >= limite {
                break;
            }
        }
    }
    if options.is_empty() {
        let vu = if vues.is_empty() {
            "aucune option lisible".to_string()
        } else {
            format!("vu : {}", vues.join(", "))
        };
        let raison = format!("option « {option} » absente de la liste ({vu})");
        return refermer(l, o, &deplie, fin, raison).await;
    }
    if options.len() > 1 {
        let raison = format!("option « {option} » en {} exemplaires", options.len());
        return refermer(l, o, &deplie, fin, raison).await;
    }
    let opt = &options[0];
    // Route a : l'action propre de l'option (GTK3 : `click` sur l'élément de menu, liste repliée).
    let noms = lire_actions(l, &opt.objet, fin).await.unwrap_or_default();
    let par = if let Some((i, v)) = choisir_verbe(&noms, VERBES_OPTION) {
        if let Err(t) = faire_action(l, &opt.objet, i, &v, fin).await {
            // Peut-être parti : on n'ajoute AUCUN geste (pas même refermer la liste).
            if deplie.is_none() || t.livraison != ecran_commun::Livraison::NonEnvoye {
                return t;
            }
            return refermer(l, o, &deplie, fin, t.raison).await;
        }
        format!("action « {v} » sur l'option")
    } else {
        // Route b : `Selection.SelectChild` sur le conteneur, indice prouvé, puis validation du popover.
        let Some(sel) = l.selection(&opt.parent).await else {
            let raison = "ni action sur l'option, ni Selection sur la liste".to_string();
            return refermer(l, o, &deplie, fin, raison).await;
        };
        let Some(i) = indice_prouve(l, &opt.objet, &opt.parent, est_gtk4(tk), fin).await else {
            return refermer(l, o, &deplie, fin, "indice de sélection non prouvé".into()).await;
        };
        if let Some(s) = stop_a_l_instant() {
            return match deplie {
                None => refus_stop(&s),
                Some(_) => Tentative::envoye(
                    Effet::Partiel,
                    format!("liste dépliée, arrêté avant le choix de l'option ({s})"),
                ),
            };
        }
        match borne(fin, D_GESTE, sel.select_child(i)).await {
            Ok(_) => {}
            Err(e) => {
                let t = tentative_d_echec(e, "SelectChild");
                if deplie.is_none() || t.livraison != ecran_commun::Livraison::NonEnvoye {
                    return t;
                }
                return refermer(l, o, &deplie, fin, t.raison).await;
            }
        }
        let mut par = format!("SelectChild({i})");
        if deplie.is_some() {
            if let Some((a, j, v)) = activateur(l, &opt.objet, fin).await {
                match faire_action(l, &a, j, &v, fin).await {
                    Ok(_) => par.push_str(&format!(" puis « {v} »")),
                    Err(t) if t.livraison != ecran_commun::Livraison::NonEnvoye => return t,
                    Err(_) => {}
                }
            }
        }
        par
    };
    let vue_ref = vue;
    let lire_v = || async move {
        valeur_affichee(l, o, vue_ref, fin)
            .await
            .map(|s| normaliser(&s))
    };
    let avant = lue.map(|s| normaliser(&s));
    match observer(lire_v, avant.as_ref(), |s: &String| *s == voulu, fin).await {
        Issue::Atteint(_) => Tentative::envoye(Effet::Verifie, par)
            .avec_preuve("relu", format!("« {option} » affiché (en {} ms)", ms(t0))),
        Issue::Inchange(_) | Issue::Autre(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!(
                "{par} envoyé, valeur affichée inchangée après {} ms",
                ms(t0)
            ),
        ),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            format!("{par} ; relecture coupée par l'échéance"),
        ),
    }
}

// --- régler, montrer, lire -------------------------------------------------------------------------------------

async fn regler(l: &Lecteur, o: &ObjectRefOwned, vue: &Vue, x: f64, fin: Instant) -> Tentative {
    if !x.is_finite() {
        return Tentative::refus(Code::Usage, "valeur non finie");
    }
    if !vue.ifaces.contains(Interface::Value) {
        return Tentative::non_envoye("pas d'interface Value (la vraie souris ou le clavier)");
    }
    if vue.etats.contains(State::ReadOnly) {
        return Tentative::refus(
            Code::Introuvable,
            format!("{} est en lecture seule : rien n'est parti", vue.designer()),
        );
    }
    let Some(v) = l.valeur(o).await else {
        return Tentative::non_envoye("interface Value injoignable, rien n'est parti");
    };
    let (Ok(min), Ok(max), Ok(cur)) = (
        borne(fin, D_LECTURE, v.minimum_value()).await,
        borne(fin, D_LECTURE, v.maximum_value()).await,
        borne(fin, D_LECTURE, v.current_value()).await,
    ) else {
        return Tentative::non_envoye("bornes ou valeur illisibles, rien n'est parti");
    };
    let pas = borne(fin, D_LECTURE, v.minimum_increment())
        .await
        .unwrap_or(0.0);
    let tol = if pas.is_finite() && pas > 0.0 {
        pas / 2.0
    } else {
        1e-6 * x.abs().max(1.0)
    };
    if min.is_finite() && max.is_finite() && min <= max && (x < min - tol || x > max + tol) {
        return Tentative::refus(
            Code::Usage,
            format!("{x} hors bornes [{min}, {max}] : rien n'est parti"),
        );
    }
    if (cur - x).abs() <= tol {
        return Tentative::deja_fait(format!("relu : valeur déjà à {cur}"));
    }
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        return Tentative::non_envoye("échéance trop proche pour agir et relire, rien n'est parti");
    }
    let t0 = Instant::now();
    if let Some(s) = stop_a_l_instant() {
        return refus_stop(&s);
    }
    if let Err(e) = borne(fin, D_GESTE, v.set_current_value(x)).await {
        return tentative_d_echec(e, "Value.CurrentValue");
    }
    let lire_v = || async move {
        let v = l.valeur(o).await?;
        borne(fin, D_LECTURE, v.current_value()).await.ok()
    };
    // Égalité au pas près : `observer` compare des valeurs exactes, on arrondit à la tolérance.
    let arrondi = |y: f64| (y / tol).round() as i64;
    let lire_a = || async move { lire_v().await.map(arrondi) };
    match observer(lire_a, Some(&arrondi(cur)), |y: &i64| *y == arrondi(x), fin).await {
        Issue::Atteint(_) => Tentative::envoye(Effet::Verifie, "Value.CurrentValue")
            .avec_preuve("relu", format!("valeur {x} (en {} ms)", ms(t0))),
        Issue::Inchange(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!(
                "Value.CurrentValue écrit, valeur inchangée ({cur}) après {} ms",
                ms(t0)
            ),
        ),
        Issue::Autre(y) => Tentative::envoye(
            Effet::Partiel,
            format!(
                "réglé à {} au lieu de {x} (pas ou bornes de l'application)",
                y as f64 * tol
            ),
        ),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            "Value.CurrentValue ; relecture coupée par l'échéance",
        ),
    }
}

/// Affiché et dans la fenêtre ? (états SHOWING + boîte, en repère fenêtre, dans la taille du cadre)
async fn en_vue(l: &Lecteur, o: &ObjectRefOwned, wid: Option<Wid>, fin: Instant) -> Option<bool> {
    let p = l.accessible(o).await?;
    let s = borne(fin, D_LECTURE, p.get_state()).await.ok()?;
    if !s.contains(State::Showing) {
        return Some(false);
    }
    let comp = l.composant(o).await?;
    let (x, y, w, h) = borne(fin, D_LECTURE, comp.get_extents(CoordType::Window))
        .await
        .ok()?;
    if w <= 0 || h <= 0 {
        return Some(false);
    }
    let Some((racine, _, _)) = wid.and_then(|w| l.racines.get(&w)) else {
        return Some(true);
    };
    let cr = l.composant(racine).await?;
    let (_, _, rw, rh) = borne(fin, D_LECTURE, cr.get_extents(CoordType::Window))
        .await
        .ok()?;
    let (cx, cy) = (x + w / 2, y + h / 2);
    Some(cx >= 0 && cy >= 0 && (rw <= 0 || cx < rw) && (rh <= 0 || cy < rh))
}

async fn montrer(
    l: &Lecteur,
    c: &Candidat,
    o: &ObjectRefOwned,
    vue: &Vue,
    fin: Instant,
) -> Tentative {
    let avant = en_vue(l, o, c.wid, fin).await;
    if avant == Some(true) {
        return Tentative::deja_fait("relu : déjà affiché dans la fenêtre");
    }
    if !vue.ifaces.contains(Interface::Component) {
        return Tentative::non_envoye("pas d'interface Component (ScrollTo)");
    }
    let Some(comp) = l.composant(o).await else {
        return Tentative::non_envoye("interface Component injoignable, rien n'est parti");
    };
    if fin.saturating_duration_since(Instant::now()) < MIN_POUR_GESTE {
        return Tentative::non_envoye("échéance trop proche pour agir et relire, rien n'est parti");
    }
    let t0 = Instant::now();
    if let Some(s) = stop_a_l_instant() {
        return refus_stop(&s);
    }
    match borne(fin, D_GESTE, comp.scroll_to(ScrollType::Anywhere)).await {
        // ScrollTo rend la vraie réponse de la boîte à outils (carte 15 § 3.2) : GTK3 répond « non » sans défiler.
        Ok(false) => {
            return Tentative::non_envoye(
                "ScrollTo refusé par l'application (réponse « non », GTK3 ne l'implémente pas)",
            )
        }
        Ok(true) => {}
        Err(e) => return tentative_d_echec(e, "ScrollTo"),
    }
    let lire_v = || en_vue(l, o, c.wid, fin);
    match observer(lire_v, avant.as_ref(), |v: &bool| *v, fin).await {
        Issue::Atteint(_) => Tentative::envoye(Effet::Verifie, "Component.ScrollTo").avec_preuve(
            "relu",
            format!("affiché dans la fenêtre (en {} ms)", ms(t0)),
        ),
        Issue::Inchange(_) | Issue::Autre(_) => Tentative::envoye(
            Effet::SansEffetProbable,
            format!("ScrollTo accepté, toujours hors vue après {} ms", ms(t0)),
        ),
        Issue::Coupe(_) => Tentative::envoye(
            Effet::EnvoyeNonVerifie,
            "ScrollTo ; relecture coupée par l'échéance",
        ),
    }
}

async fn lire(l: &Lecteur, c: &Candidat, o: &ObjectRefOwned, vue: &Vue, fin: Instant) -> Tentative {
    let cle = c.cle.clone().unwrap_or_default();
    if secret_connu(l, &cle, vue, false).await {
        return Tentative::refus(
            Code::Usage,
            "champ secret : son texte n'est jamais lu ni rendu",
        );
    }
    let mut texte: Option<String> = None;
    if vue.ifaces.contains(Interface::Text) {
        if let Some(Contenu::Texte(t)) = lire_contenu(l, o, false, fin).await {
            let t = t.replace('\u{FFFC}', " ");
            if !t.trim().is_empty() {
                texte = Some(t);
            }
        }
    }
    if texte.is_none() && vue.ifaces.contains(Interface::Value) {
        if let Some(v) = l.valeur(o).await {
            if let Ok(x) = borne(fin, D_LECTURE, v.current_value()).await {
                texte = Some(if x.fract() == 0.0 {
                    format!("{}", x as i64)
                } else {
                    format!("{x}")
                });
            }
        }
    }
    let texte = texte.unwrap_or_else(|| vue.nom.clone());
    let mut t = Tentative::non_envoye("lu par AT-SPI (Text, Value ou nom)");
    t.effet = Effet::Verifie;
    t.lu = Some(texte);
    t
}

// ---------------------------------------------------------------------------------------------------------------

/// Le barreau vu de l'orchestrateur : il passe par le canal du lecteur.
pub struct BarreauAtspi {
    lecteur: tokio::sync::mpsc::Sender<Demande>,
}

impl BarreauAtspi {
    pub fn nouveau(r: &Ressources) -> Self {
        BarreauAtspi {
            lecteur: r.lecteur.clone(),
        }
    }
}

impl Percevoir for BarreauAtspi {
    fn barreau(&self) -> Barreau {
        Barreau::P2Atspi
    }

    fn trouver<'a>(&'a self, cible: &'a Cible, echeance: Instant) -> Fut<'a, Trouvaille> {
        Box::pin(async move {
            let cible = cible.clone();
            // Un budget propre (comme P1) : un lecteur occupé (lecture longue, œil) ne mange pas le temps du texte lu
            // et de Qwen (relecture du 11/11).
            let echeance = echeance.min(Instant::now() + P2_MAX);
            match par_canal(
                &self.lecteur,
                move |jeton, repondre| {
                    Demande::Atspi(DemandeAtspi::Trouver {
                        cible,
                        echeance,
                        jeton,
                        repondre,
                    })
                },
                echeance,
            )
            .await
            {
                Ok(t) => t,
                Err(a) => Trouvaille::rien(format!("lecteur AT-SPI : {}", a.raison)),
            }
        })
    }
}

impl Agir for BarreauAtspi {
    fn barreau(&self) -> Barreau {
        Barreau::A1Atspi
    }

    fn faire<'a>(
        &'a self,
        geste: &'a Geste,
        cible: &'a Candidat,
        options: &'a Options,
        echeance: Instant,
    ) -> Fut<'a, Tentative> {
        Box::pin(async move {
            let (geste, candidat, options) = (geste.clone(), cible.clone(), options.clone());
            match par_canal(
                &self.lecteur,
                move |jeton, repondre| {
                    Demande::Atspi(DemandeAtspi::Faire {
                        geste,
                        candidat,
                        options,
                        echeance,
                        jeton,
                        repondre,
                    })
                },
                echeance,
            )
            .await
            {
                Ok(t) => t,
                Err(a) if a.demarre => {
                    Tentative::peut_etre(format!("lecteur AT-SPI : {}", a.raison))
                }
                Err(a) => Tentative::non_envoye(format!(
                    "lecteur AT-SPI : {} (rien n'est parti)",
                    a.raison
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ligne(cle: &str, texte: &str) -> Ligne {
        Ligne {
            cle: cle.into(),
            role: "texte".into(),
            nom: String::new(),
            texte: Some(texte.into()),
            valeur: None,
            etats: vec![],
        }
    }

    fn sig(lignes: Option<Vec<Ligne>>) -> Signature {
        Signature {
            cible: Some((vec![], "Valider".into())),
            elements: lignes,
            fenetres: vec![(1, "Témoin".into())],
        }
    }

    /// Relecture du 11/11 : une horloge qui change toute seule, ou une lecture d'arbre coupée (fenêtre « devenue
    /// illisible »), suffisait à déclarer un clic A1 « vérifié ».
    #[test]
    fn effet_du_clic_ni_ligne_vivante_ni_fenetre_illisible() {
        let a1 = sig(Some(vec![ligne("h", "10:00:01"), ligne("r", "clics=0")]));
        let a2 = sig(Some(vec![ligne("h", "10:00:02"), ligne("r", "clics=0")]));
        let vivants = lignes_vivantes(Some(&a1), Some(&a2));
        assert!(vivants.contains("h") && !vivants.contains("r"));
        let horloge_seule = sig(Some(vec![ligne("h", "10:00:03"), ligne("r", "clics=0")]));
        assert!(!difference_reelle(&a2, &horloge_seule, &vivants));
        let illisible = sig(None);
        assert!(!difference_reelle(&a2, &illisible, &vivants), "lecture coupée : pas un effet");
        let effet = sig(Some(vec![ligne("h", "10:00:03"), ligne("r", "clics=1")]));
        assert!(difference_reelle(&a2, &effet, &vivants));
        let mut fermee = a2.clone();
        fermee.fenetres.clear();
        assert!(difference_reelle(&a2, &fermee, &vivants), "fenêtre fermée : un effet");
    }
    use crate::modele::{Actionnable, Fenetre, Lecture, Lu};
    use ecran_commun::{Livraison, Saisie};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn noms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn verbe_choisi_par_son_nom_jamais_l_indice_0() {
        // GTK4 : actions de presse-papiers d'abord, le clic ensuite.
        let n = noms(&["clipboard.copy", "menu.popup", "Click"]);
        assert_eq!(choisir_verbe(&n, VERBES_CLIC), Some((2, "Click".into())));
        // Chromium : doDefault partout, jamais pris pour un clic.
        assert_eq!(choisir_verbe(&noms(&["doDefault"]), VERBES_CLIC), None);
        // Ordre de PRÉFÉRENCE des verbes, pas de l'application.
        let n = noms(&["activate", "click"]);
        assert_eq!(choisir_verbe(&n, VERBES_CLIC), Some((1, "click".into())));
        assert_eq!(choisir_verbe(&[], VERBES_CLIC), None);
        // Décocher : `check` en dernier recours seulement (Gecko).
        let n = noms(&["check", "toggle"]);
        assert_eq!(
            choisir_verbe(&n, VERBES_DECOCHER),
            Some((1, "toggle".into()))
        );
        assert_eq!(
            choisir_verbe(&noms(&["check"]), VERBES_DECOCHER),
            Some((0, "check".into()))
        );
        // « Appuyer » (nom traduit) vaut un clic.
        assert_eq!(
            choisir_verbe(&noms(&["Appuyer"]), VERBES_CLIC),
            Some((0, "Appuyer".into()))
        );
    }

    #[test]
    fn verbes_selon_le_role() {
        assert!(
            verbes_clic("text").is_none(),
            "un champ se clique à la souris"
        );
        assert!(verbes_clic("password text").is_none());
        assert!(verbes_clic("terminal").is_none());
        let b = verbes_clic("push button").expect("bouton");
        assert!(b.contains(&"click") && !b.contains(&"toggle"));
        let c = verbes_clic("check box").expect("case");
        assert!(c.contains(&"toggle"), "une case se bascule");
        assert!(verbes_clic("menu item")
            .expect("menu")
            .contains(&"showmenu"));
        assert!(verbe_utile("Click") && verbe_utile("toggle") && verbe_utile("select"));
        assert!(
            !verbe_utile("clipboard.copy")
                && !verbe_utile("menu.popup")
                && !verbe_utile("doDefault")
        );
    }

    #[test]
    fn classement_des_erreurs() {
        assert_eq!(
            classer_nom("org.freedesktop.DBus.Error.ServiceUnknown"),
            Classe::AppliPartie
        );
        assert_eq!(
            classer_nom("org.freedesktop.DBus.Error.NameHasNoOwner"),
            Classe::AppliPartie
        );
        for n in [
            "UnknownMethod",
            "UnknownObject",
            "UnknownInterface",
            "InvalidArgs",
            "NotSupported",
            "AccessDenied",
            "PropertyReadOnly",
        ] {
            assert_eq!(
                classer_nom(&format!("org.freedesktop.DBus.Error.{n}")),
                Classe::Rejete,
                "{n}"
            );
        }
        for n in ["NoReply", "Timeout", "Failed", "TimedOut"] {
            assert_eq!(
                classer_nom(&format!("org.freedesktop.DBus.Error.{n}")),
                Classe::Incertain,
                "{n}"
            );
        }
        assert_eq!(
            classer_nom("org.gtk.GDBus.UnmappedGError.Quark._g_2dio_2derror_2dquark.Code13"),
            Classe::Rejete
        );
        assert_eq!(classer_nom("com.exemple.Inconnue"), Classe::Incertain);
        let io = zbus::Error::InputOutput(Arc::new(std::io::Error::other("rompu")));
        assert_eq!(classer(&io), Classe::Incertain);
        let fdo = zbus::Error::FDO(Box::new(zbus::fdo::Error::NoReply("x".into())));
        assert_eq!(classer(&fdo), Classe::Incertain);
        let fdo = zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownMethod("x".into())));
        assert_eq!(classer(&fdo), Classe::Rejete);
    }

    #[test]
    fn livraison_d_un_appel_echoue() {
        assert_eq!(
            tentative_d_echec(Echec::Delai, "x").livraison,
            Livraison::PeutEtreEnvoye
        );
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownMethod("x".into())));
        let t = tentative_d_echec(Echec::Dbus(e), "x");
        assert_eq!(t.livraison, Livraison::NonEnvoye);
        assert!(t.raison.contains("avant exécution"), "{}", t.raison);
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        assert_eq!(
            tentative_d_echec(Echec::Dbus(e), "x").livraison,
            Livraison::NonEnvoye
        );
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::NoReply("x".into())));
        assert_eq!(
            tentative_d_echec(Echec::Dbus(e), "x").livraison,
            Livraison::PeutEtreEnvoye
        );
    }

    #[test]
    fn gestes_sans_voie_atspi() {
        let o = Options::default();
        let clic = |bouton, nombre| Geste::Cliquer { bouton, nombre };
        assert!(sans_voie_atspi(&clic(Bouton::Gauche, 1), &o).is_none());
        assert!(sans_voie_atspi(&clic(Bouton::Droit, 1), &o).is_none());
        assert!(sans_voie_atspi(&clic(Bouton::Gauche, 2), &o).is_some());
        assert!(sans_voie_atspi(&clic(Bouton::Milieu, 1), &o).is_some());
        let lent = Options {
            lent: true,
            ..Default::default()
        };
        assert!(sans_voie_atspi(&clic(Bouton::Gauche, 1), &lent).is_some());
        let entree = Options {
            puis: Some("Return".into()),
            ..Default::default()
        };
        let remplir = Geste::Remplir {
            valeur: Saisie::Texte("A".into()),
            secret: false,
            mode: ModeRemplir::Remplacer,
            multiligne: false,
        };
        assert!(sans_voie_atspi(&remplir, &o).is_none());
        assert!(sans_voie_atspi(&remplir, &entree).is_some());
        assert!(sans_voie_atspi(&Geste::Survoler, &o).is_some());
        assert!(sans_voie_atspi(
            &Geste::Touche {
                combos: vec!["Return".into()]
            },
            &o
        )
        .is_some());
        assert!(sans_voie_atspi(&Geste::Cocher, &o).is_none());
    }

    #[test]
    fn normalisation_des_libelles() {
        assert_eq!(
            normaliser("Nom du client fictif :"),
            "nom du client fictif"
        );
        assert_eq!(normaliser("  Éloïse   Zoé "), "eloise zoe");
        assert_eq!(normaliser("_Valider"), "valider");
        assert_eq!(normaliser("="), "=");
        assert_eq!(normaliser(":"), ":");
        assert_eq!(normaliser("Calcule le résultat…"), "calcule le resultat");
    }

    #[test]
    fn longueurs_et_insertion() {
        assert_eq!(longueur_unites("é€", false), 5); // octets UTF-8
        assert_eq!(longueur_unites("é€", true), 2); // unités UTF-16 (Qt)
        assert_eq!(longueur_unites("😀", true), 2);
        assert_eq!(inserer_au_curseur("Zoé", 2, "x"), "Zoxé");
        assert_eq!(inserer_au_curseur("", 0, "abc"), "abc");
        assert_eq!(inserer_au_curseur("ab", 9, "c"), "abc");
    }

    #[test]
    fn noms_de_champs_secrets() {
        assert!(arbre::nom_de_secret("Mot de passe"));
        assert!(arbre::nom_de_secret("Password"));
        assert!(arbre::nom_de_secret("Code PIN"));
        assert!(!arbre::nom_de_secret("Code postal"));
        assert!(!arbre::nom_de_secret("Pinceau"));
        assert!(arbre::champ_secret("password text", "Code", None));
        assert!(arbre::champ_secret(
            "text",
            "Champ 2",
            Some("Mot de passe :")
        ));
        assert!(!arbre::champ_secret("text", "Nom", Some("Nom du client")));
    }

    #[test]
    fn cle_de_bus_vers_objet() {
        let o = objet_de_cle(":1.42/org/a11y/atspi/accessible/123").expect("objet");
        assert_eq!(o.name_as_str(), Some(":1.42"));
        assert_eq!(o.path_as_str(), "/org/a11y/atspi/accessible/123");
        assert!(objet_de_cle("devtools|9345|p|c|f|l|r|12").is_none());
        assert!(objet_de_cle("ocr|5|1|2|3|4|OK").is_none());
        assert!(objet_de_cle(":1.42").is_none());
    }

    // --- P2 sur un modèle construit à la main -----------------------------------------------------------------

    fn lu(cle: &str, role: &str, role_atspi: &str, nom: &str, parent: Option<&str>, x: i32) -> Lu {
        Lu {
            cle_source: cle.into(),
            role: role.into(),
            role_atspi: role_atspi.into(),
            nom: nom.into(),
            texte: None,
            valeur: None,
            etats: vec![],
            x,
            y: 100,
            w: 60,
            h: 30,
            parent_cle: parent.map(String::from),
            profondeur: 1,
            enfants: 0,
            source: None,
        }
    }

    fn lecture(els: Vec<Lu>) -> Lecture {
        Lecture {
            elements: Some(els),
            source: "atspi".into(),
            voie: "cache",
            tronquee: false,
            lecture_ms: 1,
            observe_a: maintenant(),
            lisible: true,
            scene: None,
        }
    }

    #[allow(clippy::type_complexity)] // fabrique de test
    fn bureau(
        fenetres: &[(Wid, &str, Vec<Lu>)],
        actions: &[(&str, &[&str], &[&str], Option<&str>)],
    ) -> Bureau {
        let mut b = Bureau::nouveau();
        b.largeur = 2560;
        b.hauteur = 1440;
        for (cle, act, ifs, libelle) in actions {
            b.actionnables.insert(
                cle.to_string(),
                Actionnable {
                    actions: noms(act),
                    interfaces: noms(ifs),
                    libelle: libelle.map(String::from),
                    description: None,
                },
            );
        }
        for (wid, titre, els) in fenetres {
            b.fenetres.insert(
                *wid,
                Fenetre::nouvelle(*wid, titre.to_string(), "appli".into(), Some(7), None),
            );
            b.enregistrer(*wid, lecture(els.clone()));
        }
        b
    }

    #[test]
    fn le_bouton_6_et_son_label_6_donnent_un_seul_candidat() {
        let b = bureau(
            &[(
                5,
                "Calculatrice",
                vec![
                    lu(":1.9/b6", "bouton", "push button", "6", None, 10),
                    lu(":1.9/l6", "texte", "label", "6", Some(":1.9/b6"), 10),
                    lu(":1.9/b16", "bouton", "push button", "16", None, 90),
                ],
            )],
            &[
                (":1.9/b6", &["click"], &["action", "composant"], None),
                (
                    ":1.9/l6",
                    &["clipboard.copy", "menu.popup"],
                    &["action", "texte"],
                    None,
                ),
            ],
        );
        let c = candidats(&b, &normaliser("6"), None, None);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].cle.as_deref(), Some(":1.9/b6"));
        assert_eq!(c[0].role, "bouton");
        assert_eq!(c[0].score, 1.0);
    }

    #[test]
    fn libelle_associe_et_preference_aux_actionnables() {
        // Le label « Pays », la liste « Pays » et son bouton bascule « Pays » : la liste seule.
        let b = bureau(
            &[(
                5,
                "Fiche",
                vec![
                    lu(":1.9/lp", "texte", "label", "Pays", None, 10),
                    lu(":1.9/cp", "liste", "combo box", "Pays", None, 80),
                    lu(
                        ":1.9/tp",
                        "bouton",
                        "toggle button",
                        "Pays",
                        Some(":1.9/cp"),
                        80,
                    ),
                    lu(
                        ":1.9/ln",
                        "texte",
                        "label",
                        "Nom du client fictif :",
                        None,
                        10,
                    ),
                    lu(":1.9/en", "champ", "text", "Nom", None, 80),
                ],
            )],
            &[
                (":1.9/cp", &[], &["action", "composant"], Some("Pays")),
                (":1.9/tp", &["click"], &["action", "composant"], None),
                (
                    ":1.9/en",
                    &["activate"],
                    &["action", "texte_editable", "texte"],
                    Some("Nom du client fictif :"),
                ),
            ],
        );
        let c = candidats(&b, &normaliser("Pays"), None, None);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].cle.as_deref(), Some(":1.9/cp"));
        // Le champ par son libellé associé, pas le label lui-même.
        let c = candidats(&b, &normaliser("Nom du client fictif"), None, None);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].cle.as_deref(), Some(":1.9/en"));
        assert!(
            c[0].contexte.as_deref().unwrap_or("").contains("libellé"),
            "{c:?}"
        );
    }

    #[test]
    fn jumeaux_rendus_avec_leur_contexte_et_zone() {
        let b = bureau(
            &[(
                5,
                "Fiche",
                vec![
                    lu(":1.9/n1", "champ", "text", "Nom", None, 100),
                    lu(":1.9/n2", "champ", "text", "Nom", None, 900),
                ],
            )],
            &[
                (":1.9/n1", &[], &["texte_editable"], None),
                (":1.9/n2", &[], &["texte_editable"], None),
            ],
        );
        let c = candidats(&b, &normaliser("Nom"), None, None);
        assert_eq!(c.len(), 2, "jumeaux : l'orchestrateur liste et arrête");
        assert!(c.iter().all(|x| x
            .contexte
            .as_deref()
            .unwrap_or("")
            .contains("fenêtre « Fiche »")));
        assert_eq!(c[0].cle.as_deref(), Some(":1.9/n1"), "ordre de lecture");
        let z = Zone {
            x: 800,
            y: 0,
            l: 400,
            h: 400,
        };
        let c = candidats(&b, &normaliser("Nom"), Some(&z), None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].cle.as_deref(), Some(":1.9/n2"));
    }

    #[test]
    fn fenetre_choisie_cles_devtools_ignorees_et_rang() {
        let b = bureau(
            &[
                (
                    5,
                    "Une",
                    vec![lu(":1.9/a", "bouton", "push button", "Valider", None, 10)],
                ),
                (
                    6,
                    "Deux",
                    vec![
                        lu(":1.10/b", "bouton", "push button", "Valider", None, 10),
                        lu(
                            "devtools|9345|p|c|f|l|r|12",
                            "bouton",
                            "button",
                            "Valider",
                            None,
                            50,
                        ),
                        lu(
                            ":1.10/c",
                            "bouton",
                            "push button",
                            "Valider la commande",
                            None,
                            90,
                        ),
                    ],
                ),
            ],
            &[],
        );
        let c = candidats(&b, &normaliser("Valider"), None, Some(&[6]));
        assert_eq!(
            c.len(),
            1,
            "exact seulement, jamais une clé DevTools : {c:?}"
        );
        assert_eq!(c[0].cle.as_deref(), Some(":1.10/b"));
        assert_eq!(c[0].wid, Some(6));
        assert_eq!(candidats(&b, &normaliser("Valider"), None, None).len(), 2);
        let c = candidats(&b, &normaliser("la commande"), None, None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].score, 0.6);
        assert!(candidats(&b, &normaliser("zz"), None, None).is_empty());
    }

    #[test]
    fn les_infos_d_actions_entrent_dans_le_modele_sans_le_rendre_volatil() {
        let mut b = bureau(
            &[(
                5,
                "Témoin",
                vec![lu(":1.9/v", "bouton", "push button", "Valider", None, 10)],
            )],
            &[(":1.9/v", &["click"], &["action", "composant"], None)],
        );
        let e = &b.fenetres[&5].elements[0];
        assert_eq!(e.actions, vec!["click".to_string()]);
        assert_eq!(
            e.interfaces,
            vec!["action".to_string(), "composant".to_string()]
        );
        // I4 : la même lecture ne publie rien.
        let d = b.enregistrer(
            5,
            lecture(vec![lu(
                ":1.9/v",
                "bouton",
                "push button",
                "Valider",
                None,
                10,
            )]),
        );
        assert!(d.is_none(), "relecture identique : rien à publier");
        // Une action de plus est un vrai changement.
        b.actionnables.insert(
            ":1.9/v".into(),
            Actionnable {
                actions: noms(&["click", "press"]),
                interfaces: noms(&["action"]),
                ..Default::default()
            },
        );
        let d = b.enregistrer(
            5,
            lecture(vec![lu(
                ":1.9/v",
                "bouton",
                "push button",
                "Valider",
                None,
                10,
            )]),
        );
        assert!(d.is_some());
        let json = serde_json::to_value(&b.fenetres[&5].elements[0]).expect("json");
        assert_eq!(json["actions"], serde_json::json!(["click", "press"]));
        assert!(json.get("libelle").is_none(), "champ vide non sérialisé");
    }

    // --- observation ------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn observer_sort_des_que_l_etat_voulu_est_relu() {
        let n = Arc::new(AtomicUsize::new(0));
        let debut = Instant::now();
        let r = observer(
            || {
                let k = n.fetch_add(1, Ordering::SeqCst);
                async move { Some(if k >= 2 { 1 } else { 0 }) }
            },
            Some(&0),
            |v: &i32| *v == 1,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!(r, Issue::Atteint(1));
        assert!(debut.elapsed() < STABILITE, "pas d'attente inutile");
    }

    #[tokio::test]
    async fn observer_ne_conclut_inchange_qu_apres_la_stabilite() {
        let debut = Instant::now();
        let r = observer(
            || async { Some(0) },
            Some(&0),
            |v: &i32| *v == 1,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!(r, Issue::Inchange(0));
        assert!(debut.elapsed() >= STABILITE);
        let r = observer(
            || async { Some(5) },
            Some(&0),
            |v: &i32| *v == 1,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!(r, Issue::Autre(5));
    }

    #[tokio::test]
    async fn observer_coupe_par_l_echeance_ne_conclut_rien() {
        let r = observer(
            || async { Some(0) },
            Some(&0),
            |v: &i32| *v == 1,
            Instant::now() + Duration::from_millis(300),
        )
        .await;
        assert_eq!(r, Issue::Coupe(Some(0)));
        let r: Issue<i32> = observer(
            || async { None },
            None,
            |_| true,
            Instant::now() + Duration::from_millis(250),
        )
        .await;
        assert_eq!(r, Issue::Coupe(None));
    }

    #[test]
    fn changement_decrit_sans_citer_un_champ() {
        let ligne = |cle: &str, role: &str, nom: &str, texte: Option<&str>| Ligne {
            cle: cle.into(),
            role: role.into(),
            nom: nom.into(),
            texte: texte.map(String::from),
            valeur: None,
            etats: vec![],
        };
        let avant = Signature {
            cible: Some((vec![], "Valider".into())),
            elements: Some(vec![
                ligne("a", "champ", "Nom", Some("DUPONT")),
                ligne("b", "texte", "Résultat", Some("(rien)")),
            ]),
            fenetres: vec![(1, "Témoin".into())],
        };
        let mut apres = avant.clone();
        apres.elements = Some(vec![
            ligne("a", "champ", "Nom", Some("DURAND")),
            ligne("b", "texte", "Résultat", Some("(rien)")),
        ]);
        let (d, _) = decrire_changement(&avant, &apres);
        assert!(
            d.contains("« Nom » modifié") && !d.contains("DURAND"),
            "{d}"
        );
        apres.elements = Some(vec![
            ligne("a", "champ", "Nom", Some("DUPONT")),
            ligne("b", "texte", "Résultat", Some("42")),
        ]);
        apres.fenetres.push((2, "Confirmation".into()));
        let (d, apparus) = decrire_changement(&avant, &apres);
        assert!(d.contains("« Résultat » → « 42 »"), "{d}");
        assert!(d.contains("fenêtre « Confirmation » apparue"), "{d}");
        assert_eq!(apparus.len(), 1);
    }

    #[test]
    fn contenus_compares_sans_valeur_pour_un_secret() {
        let v = Contenu::Longueur(8);
        assert_eq!(
            dire_contenu(&v, true),
            "8 caractère(s), valeur non lue (secret)"
        );
        let t = conclure_autre(
            &Contenu::Texte("DUP".into()),
            &Contenu::Texte("DUPONT".into()),
            false,
            "SetTextContents",
        );
        assert_eq!(t.effet, Effet::Partiel);
        assert!(!t.raison.contains("DUP"), "jamais la valeur : {}", t.raison);
        let t = conclure_autre(
            &Contenu::Texte("dupont".into()),
            &Contenu::Texte("DUPONT".into()),
            false,
            "x",
        );
        assert_eq!(t.effet, Effet::EnvoyeNonVerifie);
    }
}
