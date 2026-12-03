//! La commande `ecran <verbe>` (MODULE « commande » — agent E). Signature FIXÉE : `principal(args) -> code`.
//!
//! Cliente HTTP minimale (std seulement : `TcpStream` vers 127.0.0.1:port, HTTP/1.1, `Connection: close`,
//! `Content-Length`, en-tête `X-Ecran-Jeton`), mêmes verbes, mêmes options et même sortie que la v3 Linux
//! (`cli/src/agir.rs`, `cli/src/analyse.rs` : ligne → `Requete` → `POST /agir` ; `ecran_commun::forme::texte` pour une
//! enveloppe), codes de sortie 0/1/2/3/4. Un succès sort sur stdout, un échec sur stderr. Plus : `ecran installer` /
//! `ecran desinstaller` (valeur `PiloteEcran` de `HKCU\…\Run` qui lance `ecran service --detache` à l'ouverture de
//! session).
//!
//! Règles :
//! - l'analyse des arguments ne touche ni au réseau ni à l'entrée standard : `analyser` est pure, testée plus bas ;
//! - `--stdin` est lu APRÈS l'analyse, jamais affiché ni cité dans un message ; `--secret` exige `--stdin` ;
//! - le jeton (`etat::lire_jeton`) n'est jamais affiché ; une requête vers une page web est impossible (pas d'`Origin`) ;
//! - service injoignable = rien n'est parti (code 1) ; requête partie sans réponse = « peut-être parti » (code 2,
//!   jamais rejouable).
//!
//! Le fichier compile aussi hors Windows (les appels système sont dans `systeme`) : seule la commande Windows l'utilise,
//! mais l'analyse peut ainsi s'éprouver n'importe où.

use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use ecran_commun::{
    forme, Bouton, Cible, Code, Effet, Enveloppe, Geste, Livraison, ModeRemplir, Options, Requete, Saisie, Sens, Zone,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::etat;
use crate::modele::Boite;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Échéance d'une action quand `--delai` n'est pas donné (celle du service), et son plafond.
const DELAI_DEFAUT_S: f64 = 15.0;
const DELAI_MAX_S: f64 = 120.0;
/// Lecture de la réponse : échéance de l'action + cette marge.
const MARGE: Duration = Duration::from_secs(5);
const CONNEXION: Duration = Duration::from_secs(1);
const ECRITURE: Duration = Duration::from_secs(5);
/// Une lecture simple (regard, fenêtres, champs…), une lecture par image (capture + OCR), un lancement.
const LECTURE: Duration = Duration::from_secs(15);
const IMAGE: Duration = Duration::from_secs(60);
const LANCEMENT: Duration = Duration::from_secs(25);
/// `remplir` : 2 000 caractères au plus (comme la v3).
const MAX_REMPLIR: usize = 2000;
const STDIN_MAX: u64 = 1 << 20;
const CORPS_MAX: usize = 64 << 20;
/// Où `ecran installer` inscrit le service.
const CLE_RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const VALEUR_RUN: &str = "PiloteEcran";

const ARRETE: &str = "service arrêté : `ecran installer` (ou `ecran service` dans la session ouverte)";

/// Le mode d'emploi d'une page (`ecran`, `ecran aide`).
pub const AIDE: &str = "\
ecran (Windows) — pilote d'écran : une commande, trois gestes. L'écran se lit en DONNÉES (UI Automation).

  set PILOTE_AGENT=claude           ton nom (PowerShell : $env:PILOTE_AGENT = \"claude\") ; sans lui : « claude »
                                    sous Claude Code, sinon « inconnu »
  ecran prendre                     réserver l'écran (la première action le fait aussi) : le cadre orange s'affiche
  ecran regard [--fenetre MOTIF]    LIRE l'écran : une page de texte, des références eN
  ecran <verbe> <cible> [valeur]    AGIR ; puis `ecran regard` pour lire le résultat
  ecran stop                        libérer (fin de tâche) ; `ecran etat` pour savoir

Verbes : cliquer (--double --triple --droit --milieu --avec ctrl|shift|alt), survoler, taper, touche, remplir,
vider, cocher, decocher, choisir, regler, defiler, glisser, montrer, lire, attendre, lancer, fenetre, fenetres,
champs, copier, coller, presse-papiers, journal. `ecran aide COMMANDE` : l'usage d'une commande.
Sur tous les verbes d'action : --dans \"Titre\" (la fenêtre visée ; seule levée, à la demande de l'utilisateur, de
la règle de ses fenêtres), --verifier \"texte attendu\", --delai S (15 s, 120 au plus), --json ; --lent pour la souris.

Cible : eN (lue dans `ecran regard`) · @\"texte\" (un libellé visible : données, puis image ; --n K pour la K-ième)
· X Y (un point de l'écran en pixels physiques, en dernier recours). PowerShell : '@Valider', '@\"Mon libellé\"'.

Repli par l'image, quand `regard` ne montre rien (appli muette) : ecran voir [--zone X Y L H | --fenetre-active]
[--sans-ocr] · ecran texte · ecran chercher \"…\" (OCR intégré à Windows, rien à installer).

Réponse : ✓ fait · ✗ pas fait · ⛔ arrêt ou refus de garde-fou · ⚠ peut-être parti (relis AVANT tout nouveau
geste). Codes : 0 fait, 1 usage ou garde-fou, 2 introuvable / non conforme / délai, 3 STOP, 4 réservé.
remplir, cocher, choisir, regler : ✓ = RELU conforme ; code 2 = relis ce qui est affiché.
Secret : jamais en argument — `type secret.txt | ecran remplir eN --stdin --secret`.

Garde-fous : STOP dès que l'utilisateur bouge la souris ou touche le clavier (cadre rouge, code 3 ; seul
`ecran reprendre`, sur son accord) ; ses fenêtres (celles que tu n'as pas ouvertes par `ecran lancer`) se lisent,
elles ne se pilotent pas sans --dans \"Titre\" à sa demande ; rien d'irréversible sans lui.
Service : `ecran installer` (lancé à chaque ouverture de session) · `ecran desinstaller` · `ecran --version`.
Par SSH : `ssh poste ecran regard` (la commande parle au service de la session ouverte, sur 127.0.0.1).
";

/// Options communes aux verbes d'action (ajoutées à leur aide).
const COMMUNES: &str = "  Sur tous les verbes d'action : --dans \"Titre\" (la fenêtre visée), --verifier \"texte attendu\",\n  --delai S (15 s, 120 au plus), --json. Réponse : ✓ fait · ✗ pas fait · ⛔ arrêt · ⚠ peut-être parti.";

/// (commande, usage) : `ecran aide COMMANDE`. Toute commande reconnue par [`analyser`] a la sienne (test).
const AIDES: &[(&str, &str)] = &[
    ("regard", "ecran regard [--fenetre MOTIF] [--element eN] [--tout] [--lignes N] [--sans-memoire] [--json]\n  LIRE l'écran : une page de texte, des références eN ; « depuis ton dernier regard » : ce qui a changé.\n  --attendre \"texte\" | --disparu \"texte\" [--max S] : attendre sans image. Lecture seule : ni réservation ni cadre."),
    ("cliquer", "ecran cliquer eN | @\"texte\" [--n K] [--zone X Y L H] | X Y\n  [--double | --triple] [--droit | --milieu] [--avec ctrl|shift|alt] [--lent]\n  Le service choisit le chemin (UI Automation, puis la souris) et dit par où il est passé."),
    ("survoler", "ecran survoler eN | @\"texte\" | X Y [--lent]\n  Amène le pointeur sans cliquer."),
    ("taper", "ecran taper \"texte\" | --stdin  [--dans \"Titre\" | --dans @\"champ\"] [--entree] [--multiligne]\n  [--coller [--secret]]\n  Frappe dans la fenêtre de travail (ou dans le champ désigné). Un saut de ligne est refusé (il partirait\n  comme Entrée) sauf --multiligne. --coller : par le presse-papiers puis ctrl+v ; --secret (avec --coller et\n  --stdin) : le presse-papiers est vidé juste après. Un secret ne passe JAMAIS en argument."),
    ("touche", "ecran touche K [K…]   (Return, Tab, Escape, ctrl+a, alt+F4… noms xdotool)\n  Dans la fenêtre de travail ; un nom inconnu est refusé avant tout envoi."),
    ("remplir", "ecran remplir eN | @\"texte\"  \"valeur\" | --stdin | --vider\n  [--secret] [--ajouter] [--multiligne] [--entree | --tab] [--lent]\n  Remplace le contenu et RELIT : ✓ seulement si la valeur relue est la bonne (code 2 sinon).\n  Secret : `type secret.txt | ecran remplir eN --stdin --secret` — vérifié par sa longueur, jamais affiché."),
    ("vider", "ecran vider eN | @\"texte\"\n  Vide un champ (= remplir --vider), relu."),
    ("cocher", "ecran cocher eN | @\"texte\" [--lent]\n  Idempotent : déjà coché = aucun clic. Relu."),
    ("decocher", "ecran decocher eN | @\"texte\" [--lent]\n  Idempotent : déjà décoché = aucun clic. Relu."),
    ("choisir", "ecran choisir eN | @\"texte\"  \"option\" [--lent]\n  Liste déroulante ou liste ; ✗ avec la valeur affichée si l'option n'a pas pris."),
    ("regler", "ecran regler eN | @\"texte\"  VALEUR\n  Curseur ; relu. Un compteur se remplit avec `remplir`."),
    ("defiler", "ecran defiler bas|haut|gauche|droite [N] [--a eN | @\"texte\" | X Y] [--lent]\n  N crans de molette (5 par défaut, 50 au plus), au point donné ou dans la fenêtre de travail."),
    ("glisser", "ecran glisser eN|@\"texte\"|X Y  eN|@\"texte\"|X Y [--lent]\n  Glisser-déposer progressif ; le bouton est toujours relâché."),
    ("montrer", "ecran montrer eN | @\"texte\"\n  Amène à l'écran un élément hors vue."),
    ("lire", "ecran lire eN\n  Le texte COMPLET d'une référence (document, champ, liste) — sans image. Jamais un secret.\n  Repli par l'image : ecran lire --zone X Y L H (= ecran texte --zone)."),
    ("attendre", "ecran attendre S | --texte \"…\" | --disparu \"…\"  [--max S] [--fenetre MOTIF]\n  Une pause (60 s au plus), ou jusqu'à ce qu'un texte apparaisse / disparaisse (code 2 au délai). Lecture seule."),
    ("champs", "ecran champs [--fenetre MOTIF] [--tout] [--json]\n  Les contrôles de saisie d'une fenêtre (libellé, valeur, états, eN) ; --tout ajoute boutons, liens, onglets."),
    ("fenetres", "ecran fenetres\n  Les fenêtres, la plus en avant d'abord (▶ = active). Lecture seule."),
    ("fenetre", "ecran fenetre MOTIF | 0xID [--dans \"Titre\"]\n  Met une fenêtre au premier plan, CONFIRMÉ. Une fenêtre de l'utilisateur seulement avec --dans (à sa demande)."),
    ("lancer", "ecran lancer CMD [ARGS…]\n  Lance une appli (notepad, calc, msedge, un .exe…) : ses fenêtres sont à toi ; la première est activée."),
    ("prendre", "ecran prendre [NOM]\n  Réserve l'écran (une action le fait aussi d'elle-même) ; le cadre orange s'affiche. Un autre agent le tient :\n  code 4."),
    ("rendre", "ecran rendre\n  Rend la réservation (le cadre disparaît avec elle). Fin de tâche : `ecran stop`."),
    ("stop", "ecran stop [--forcer]\n  Fin de tâche : libère l'écran, retire le cadre. Ne lève JAMAIS un STOP de l'utilisateur.\n  --forcer : libère la réservation d'un autre agent (journalisé)."),
    ("reprendre", "ecran reprendre [--raison \"…\"]\n  Lève le STOP posé quand l'utilisateur a bougé la souris — SEULEMENT sur son accord. Journalisé."),
    ("etat", "ecran etat\n  Qui a l'écran, STOP ou non, cadre, vigie, fenêtre active. Lecture seule."),
    ("journal", "ecran journal [N]\n  Les N dernières actions des agents (20 par défaut, 1000 au plus). Jamais une valeur saisie."),
    ("voir", "ecran voir [--zone X Y L H | --fenetre-active] [--sans-ocr]\n  Repli par l'image : capture PNG (chemin, origine) et texte lu (lignes numérotées, centres en pixels écran).\n  Le mode normal est `ecran regard` ; `cliquer @\"texte\"` descend seul vers l'image."),
    ("texte", "ecran texte [--zone X Y L H | --fenetre-active]\n  Repli par l'image : le texte lu sur une capture (code 2 si rien n'est lu)."),
    ("chercher", "ecran chercher \"texte\" [\"texte2\"…] [--zone X Y L H | --fenetre-active]\n  Repli par l'image : où ce texte est-il à l'écran ? (code 2 si un texte manque)."),
    ("copier", "ecran copier [--dans \"Titre\"]          ctrl+c dans la fenêtre de travail, puis le presse-papiers lu\n  ecran copier --texte \"…\" | --stdin     met ce texte dans le presse-papiers (celui de l'utilisateur est remplacé)"),
    ("coller", "ecran coller [--dans \"Titre\"]\n  ctrl+v du presse-papiers actuel dans la fenêtre de travail. Un texte donné : `ecran taper --coller`."),
    ("presse-papiers", "ecran presse-papiers [--vider]\n  Affiche le presse-papiers (lecture seule), ou le vide."),
    ("installer", "ecran installer\n  Inscrit le service à l'ouverture de session (HKCU\\…\\Run, valeur PiloteEcran : \"<ecran.exe>\" service --detache),\n  le démarre tout de suite, sans fenêtre, et attend qu'il réponde. Rien n'est copié : garde ecran.exe où il est."),
    ("desinstaller", "ecran desinstaller\n  Retire la valeur PiloteEcran et arrête le service en marche (pid de service.json, confirmé par /sante)."),
    ("service", "ecran service [--port N] [--detache]\n  Le service lui-même (UI Automation, entrées, cadre, garde-fou, pont HTTP 127.0.0.1). Dans la session ouverte\n  de l'utilisateur seulement (jamais depuis SSH : pas de bureau). D'ordinaire lancé par `ecran installer`."),
    ("aide", "ecran aide [COMMANDE]\n  Le mode d'emploi (une page), ou l'usage d'une commande."),
];

const ACTIONS: &[&str] = &[
    "cliquer", "survoler", "souris", "taper", "touche", "remplir", "vider", "cocher", "decocher", "choisir", "regler",
    "defiler", "glisser", "montrer", "copier", "coller",
];

/// Les verbes d'action traduits en geste (→ `POST /agir`).
const VERBES: &[&str] = &[
    "cliquer", "survoler", "souris", "taper", "touche", "remplir", "vider", "cocher", "decocher", "choisir", "regler",
    "defiler", "glisser", "montrer",
];

const MODIFICATEURS: &[&str] = &["ctrl", "shift", "alt", "super", "win"];

// ---------------------------------------------------------------------------------------------------------------
// La ligne de commande analysée

/// Un verbe d'action traduit.
#[derive(Clone, Debug, PartialEq)]
struct Action {
    geste: Geste,
    cible: Option<Cible>,
    options: Options,
}

/// `ecran regard …`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Regard {
    fenetre: Option<String>,
    element: Option<String>,
    lignes: Option<u32>,
    lecteur: Option<String>,
    tout: bool,
    sans_memoire: bool,
    json: bool,
    attendre: Option<String>,
    disparu: Option<String>,
    /// `--max S` (1 à 600, défaut 60).
    max: f64,
}

/// `ecran attendre …`.
#[derive(Clone, Debug, PartialEq)]
enum Attente {
    Pause(f64),
    Texte { texte: String, disparu: bool, max: f64, fenetre: Option<String> },
}

/// Les lectures par image (`POST /image/…`).
#[derive(Clone, Debug, PartialEq)]
enum Image {
    Voir { zone: Option<Boite>, fenetre_active: bool, ocr: bool },
    Texte { zone: Option<Boite>, fenetre_active: bool },
    Chercher { motifs: Vec<String>, zone: Option<Boite>, fenetre_active: bool },
}

/// D'où vient le texte de `copier`.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// `ecran copier` : ctrl+c dans la fenêtre de travail.
    Selection,
    Texte(String),
    Stdin,
}

#[derive(Clone, Debug, PartialEq)]
enum Commande {
    Aide(Option<String>),
    Version,
    Prendre { nom: Option<String> },
    Rendre,
    Stop { forcer: bool },
    Reprendre { raison: String },
    Etat,
    Journal { n: u32 },
    Regard(Regard),
    Fenetres,
    Fenetre { motif: String, dans: Option<String> },
    Lancer { programme: String, args: Vec<String> },
    Champs { fenetre: Option<String>, tout: bool, json: bool },
    Lire { id: String },
    Action(Box<Action>),
    Attendre(Attente),
    Image(Image),
    Copier { source: Source, dans: Option<String> },
    Coller { dans: Option<String>, json: bool },
    PressePapiers { vider: bool },
    Installer,
    Desinstaller,
}

fn reel(v: &str, quoi: &str) -> Result<f64, String> {
    v.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|x| x.is_finite())
        .ok_or_else(|| format!("{quoi} : nombre attendu, pas « {v} »"))
}

/// Un entier borné (bornes et messages de la v3).
fn entier_borne(v: &str, quoi: &str, mini: i64, maxi: i64) -> Result<i64, String> {
    let n = v.trim().parse::<i64>().map_err(|_| format!("{quoi} : un entier est attendu, reçu « {v} »"))?;
    if n < mini {
        return Err(format!("{quoi} : minimum {mini}, reçu {n}"));
    }
    if n > maxi {
        return Err(format!("{quoi} : maximum {maxi}, reçu {n}"));
    }
    Ok(n)
}

fn entier(v: &str, quoi: &str) -> Result<i32, String> {
    v.trim().parse::<i32>().map_err(|_| format!("{quoi} : entier attendu, pas « {v} »"))
}

/// La valeur d'une option (une valeur qui commence par `--` est refusée, comme dans la v3).
fn valeur<'a>(args: &'a [String], i: usize, opt: &str) -> Result<&'a String, String> {
    match args.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok(v),
        _ => Err(format!("{opt} attend une valeur")),
    }
}

/// Les mots d'une option à plusieurs valeurs.
fn valeurs<'a>(args: &'a [String], i: usize, n: usize, opt: &str) -> Result<&'a [String], String> {
    match args.get(i + 1..i + 1 + n) {
        Some(v) if v.iter().all(|x| !x.starts_with("--")) => Ok(v),
        _ => Err(format!("{opt} attend {n} valeur(s)")),
    }
}

/// `--zone X Y L H` (pixels écran, L et H positifs).
fn zone_depuis(args: &[String], i: usize) -> Result<Boite, String> {
    if let Some(m) = args.get(i + 1).filter(|m| matches!(m.as_str(), "barre" | "dock")) {
        return Err(format!(
            "--zone {m} : sans objet sous Windows (ni barre du haut ni dock à viser) — --zone X Y L H"
        ));
    }
    let v = valeurs(args, i, 4, "--zone")?;
    let b = Boite {
        x: entier(&v[0], "--zone X")?,
        y: entier(&v[1], "--zone Y")?,
        w: entier(&v[2], "--zone L")?,
        h: entier(&v[3], "--zone H")?,
    };
    if b.vide() {
        return Err("--zone : largeur et hauteur positives (X Y L H)".into());
    }
    Ok(b)
}

/// `X Y` (deux entiers) ou une cible d'un mot ; rend la cible et le nombre de mots lus.
fn cible_depuis(mots: &[String]) -> Result<(Cible, usize), String> {
    if mots.len() >= 2 {
        if let (Ok(x), Ok(y)) = (mots[0].trim().parse::<i32>(), mots[1].trim().parse::<i32>()) {
            return Ok((Cible::Point { x, y }, 2));
        }
    }
    let Some(m) = mots.first() else {
        return Err("cible manquante (eN, @\"texte\" ou X Y)".into());
    };
    cible_mot_seul(m).map(|c| (c, 1))
}

/// Une cible d'un seul mot (`eN`, `@texte`) ; les formes anciennes de la v3 Linux (`12`, `tN`, `id:…`) n'existent pas
/// ici : refusées avec la forme à employer.
fn cible_mot_seul(m: &str) -> Result<Cible, String> {
    match Cible::depuis_mot(m) {
        Some(Cible::Ancienne { brute }) => Err(format!(
            "cible « {brute} » : forme ancienne, absente sous Windows — eN (lu dans `ecran regard`), @\"texte\" ou X Y"
        )),
        Some(c) => Ok(c),
        None => Err(format!("cible illisible : « {m} » (eN, @\"texte\" ou X Y)")),
    }
}

fn cible_mot(mots: &[String]) -> Result<Cible, String> {
    match mots.first() {
        Some(m) => cible_mot_seul(m),
        None => Err("cible manquante (eN ou @\"texte\")".into()),
    }
}

/// Analyse `ecran <sous-commande> [args…]` (`args` sans le nom du programme). Ne lit ni le réseau ni l'entrée standard.
fn analyser(args: &[String]) -> Result<Commande, String> {
    let Some(nom) = args.first() else {
        return Ok(Commande::Aide(None));
    };
    let reste = &args[1..];
    match nom.as_str() {
        v if VERBES.contains(&v) => analyser_action(v, reste).map(|a| Commande::Action(Box::new(a))),
        "regard" => analyser_regard(reste).map(Commande::Regard),
        "lire" => match reste {
            [id, ..] if ecran_commun::cible::est_ref(id) => Ok(Commande::Lire { id: id.clone() }),
            [z, ..] if z == "--zone" => {
                Ok(Commande::Image(Image::Texte { zone: Some(zone_depuis(reste, 0)?), fenetre_active: false }))
            }
            _ => Err("usage : ecran lire eN (ou lire --zone X Y L H pour le texte lu sur l'image)".into()),
        },
        "voir" | "texte" | "chercher" => analyser_image(nom, reste).map(Commande::Image),
        "champs" => analyser_champs(reste),
        // Comme la v3 : `fenetres` ignore ses arguments.
        "fenetres" => Ok(Commande::Fenetres),
        "fenetre" => analyser_fenetre(reste),
        "lancer" => {
            // `--sans-agrandir` (v3) : sans objet ici, accepté.
            let cmd = match reste.first().map(String::as_str) {
                Some("--sans-agrandir") => &reste[1..],
                _ => reste,
            };
            match cmd.split_first() {
                Some((p, a)) if !p.trim().is_empty() => Ok(Commande::Lancer { programme: p.clone(), args: a.to_vec() }),
                _ => Err("usage : ecran lancer CMD [ARGS…]".into()),
            }
        }
        "attendre" => analyser_attendre(reste).map(Commande::Attendre),
        "etat" => Ok(Commande::Etat),
        "prendre" => {
            if let Some(o) = reste.iter().find(|a| a.starts_with("--")) {
                return Err(format!("option inconnue pour `prendre` : {o} (usage : ecran prendre [NOM])"));
            }
            let n = reste.join(" ").trim().to_string();
            Ok(Commande::Prendre { nom: (!n.is_empty()).then_some(n) })
        }
        // Comme la v3 : `rendre` ignore ses arguments.
        "rendre" => Ok(Commande::Rendre),
        "stop" => match reste.iter().find(|a| a.as_str() != "--forcer") {
            Some(a) => Err(format!("`stop` : « {a} » en trop (usage : ecran stop [--forcer])")),
            None => Ok(Commande::Stop { forcer: !reste.is_empty() }),
        },
        "reprendre" => {
            let mut raison = String::new();
            let mut i = 0;
            while i < reste.len() {
                match reste[i].as_str() {
                    "--raison" => {
                        raison = valeur(reste, i, "--raison")?.clone();
                        i += 1;
                    }
                    a => {
                        return Err(format!("`reprendre` : « {a} » en trop (usage : ecran reprendre [--raison \"…\"])"))
                    }
                }
                i += 1;
            }
            Ok(Commande::Reprendre { raison })
        }
        "journal" => match reste {
            [] => Ok(Commande::Journal { n: 20 }),
            [n] if !n.starts_with("--") => Ok(Commande::Journal { n: entier_borne(n, "N", 1, 1000)? as u32 }),
            _ => Err("usage : ecran journal [N]".into()),
        },
        "presse-papiers" => match reste {
            [] => Ok(Commande::PressePapiers { vider: false }),
            [o] if o == "--vider" => Ok(Commande::PressePapiers { vider: true }),
            _ => Err("usage : ecran presse-papiers [--vider]".into()),
        },
        "copier" => analyser_copier(reste),
        "coller" => {
            let (mut dans, mut json) = (None, false);
            let mut i = 0;
            while i < reste.len() {
                match reste[i].as_str() {
                    "--dans" => {
                        dans = Some(valeur(reste, i, "--dans")?.clone());
                        i += 1;
                    }
                    "--json" => json = true,
                    autre => {
                        return Err(format!(
                            "usage : ecran coller [--dans \"Titre\"] — « {autre} » en trop (un texte donné : `ecran taper --coller`)"
                        ))
                    }
                }
                i += 1;
            }
            Ok(Commande::Coller { dans, json })
        }
        "installer" | "desinstaller" => match reste {
            [] if nom == "installer" => Ok(Commande::Installer),
            [] => Ok(Commande::Desinstaller),
            _ => Err(format!("usage : ecran {nom} (sans argument)")),
        },
        "aide" | "-h" | "--help" | "/?" => match reste {
            [] => Ok(Commande::Aide(None)),
            [c] => Ok(Commande::Aide(Some(c.clone()))),
            _ => Err("usage : ecran aide [COMMANDE]".into()),
        },
        "--version" | "-V" | "version" => Ok(Commande::Version),
        autre => Err(format!("commande inconnue : {autre} — `ecran aide` pour le mode d'emploi")),
    }
}

fn analyser_regard(args: &[String]) -> Result<Regard, String> {
    let mut r = Regard { max: 60.0, ..Default::default() };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let suivant = args.get(i + 1).cloned();
        match (a, suivant) {
            ("--tout", _) => r.tout = true,
            ("--sans-memoire", _) => r.sans_memoire = true,
            ("--json", _) => r.json = true,
            ("--fenetre", Some(v)) => {
                r.fenetre = Some(v);
                i += 1;
            }
            ("--element", Some(v)) => {
                r.element = Some(v);
                i += 1;
            }
            ("--lecteur", Some(v)) => {
                r.lecteur = Some(v);
                i += 1;
            }
            ("--lignes", Some(v)) => {
                r.lignes = Some(entier_borne(&v, "N", 10, 2000)? as u32);
                i += 1;
            }
            ("--attendre", Some(v)) => {
                r.attendre = Some(v);
                i += 1;
            }
            ("--disparu", Some(v)) => {
                r.disparu = Some(v);
                i += 1;
            }
            ("--max", Some(v)) => {
                r.max = entier_borne(&v, "S", 1, 600)? as f64;
                i += 1;
            }
            _ => return Err(format!("regard : option inconnue ou sans valeur : {a}")),
        }
        i += 1;
    }
    if r.attendre.is_some() && r.disparu.is_some() {
        return Err("regard : --attendre ou --disparu, pas les deux".into());
    }
    Ok(r)
}

fn analyser_champs(args: &[String]) -> Result<Commande, String> {
    let (mut fenetre, mut tout, mut json) = (None, false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fenetre" => {
                fenetre = Some(valeur(args, i, "--fenetre")?.clone());
                i += 1;
            }
            "--tout" => tout = true,
            "--json" => json = true,
            x => {
                return Err(format!(
                    "`champs` : « {x} » inconnu (usage : ecran champs [--fenetre MOTIF] [--tout] [--json])"
                ))
            }
        }
        i += 1;
    }
    Ok(Commande::Champs { fenetre, tout, json })
}

fn analyser_fenetre(args: &[String]) -> Result<Commande, String> {
    let mut mots = vec![];
    let mut dans = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dans" => {
                dans = Some(valeur(args, i, "--dans")?.clone());
                i += 1;
            }
            "--deplacer" => return Err("fenetre --deplacer : pas encore porté sous Windows".into()),
            _ => mots.push(args[i].clone()),
        }
        i += 1;
    }
    // Comme la v3 : le motif est la jonction des mots.
    let motif = mots.join(" ");
    if motif.trim().is_empty() {
        return Err("usage : ecran fenetre MOTIF | 0xID [--dans \"Titre\"]".into());
    }
    Ok(Commande::Fenetre { motif, dans })
}

fn analyser_attendre(args: &[String]) -> Result<Attente, String> {
    let (mut texte, mut disparu, mut max, mut fenetre) = (None, None, None, None);
    let mut libres = vec![];
    let mut i = 0;
    while i < args.len() {
        let x = args[i].as_str();
        match x {
            "--texte" => texte = Some(valeur(args, i, x)?.clone()),
            "--disparu" => disparu = Some(valeur(args, i, x)?.clone()),
            "--max" => max = Some(entier_borne(valeur(args, i, x)?, "--max (s)", 1, 600)? as f64),
            "--fenetre" => fenetre = Some(valeur(args, i, x)?.clone()),
            y if y.starts_with("--") => return Err(format!("option inconnue pour `attendre` : {y}")),
            _ => {
                libres.push(args[i].clone());
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    let condition = match (texte, disparu) {
        (Some(_), Some(_)) => return Err("attendre : --texte ou --disparu, pas les deux".into()),
        (Some(t), None) => Some((t, false)),
        (None, Some(t)) => Some((t, true)),
        (None, None) => None,
    };
    match condition {
        None => {
            if max.is_some() || fenetre.is_some() {
                return Err("--max et --fenetre vont avec --texte ou --disparu".into());
            }
            if libres.len() > 1 {
                return Err("usage : ecran attendre S | --texte \"…\" | --disparu \"…\"".into());
            }
            let s = match libres.first() {
                Some(s) => reel(s, "durée (s)")?,
                None => 1.0,
            };
            if !(0.0..=60.0).contains(&s) {
                return Err(format!("durée (s) : de 0 à 60, reçu {s}"));
            }
            Ok(Attente::Pause(s))
        }
        Some((texte, disparu)) => {
            if !libres.is_empty() {
                return Err("durée ET condition : la durée maximale se donne par --max S".into());
            }
            Ok(Attente::Texte { texte, disparu, max: max.unwrap_or(60.0), fenetre })
        }
    }
}

fn analyser_image(nom: &str, args: &[String]) -> Result<Image, String> {
    let (mut zone, mut fenetre_active, mut ocr) = (None, false, true);
    let mut motifs = vec![];
    let mut i = 0;
    while i < args.len() {
        match (nom, args[i].as_str()) {
            (_, "--zone") => {
                zone = Some(zone_depuis(args, i)?);
                i += 4;
            }
            (_, "--fenetre-active") => fenetre_active = true,
            ("voir", "--sans-ocr") => ocr = false,
            // Sans objet ici (aucune marque n'est dessinée sur l'image) : accepté, comme dans la v3.
            ("voir", "--sans-marques") => {}
            (_, x) if x.starts_with("--") => return Err(format!("option inconnue pour `{nom}` : {x}")),
            ("chercher", m) => motifs.push(m.to_string()),
            (_, m) => return Err(format!("`{nom}` : « {m} » en trop")),
        }
        i += 1;
    }
    if zone.is_some() && fenetre_active {
        return Err("--zone et --fenetre-active sont exclusifs".into());
    }
    Ok(match nom {
        "voir" => Image::Voir { zone, fenetre_active, ocr },
        "texte" => Image::Texte { zone, fenetre_active },
        _ => {
            if motifs.iter().all(|m| m.trim().is_empty()) {
                return Err("usage : ecran chercher \"texte\" [\"texte2\"…] [--zone X Y L H | --fenetre-active]".into());
            }
            Image::Chercher { motifs, zone, fenetre_active }
        }
    })
}

fn analyser_copier(args: &[String]) -> Result<Commande, String> {
    let (mut source, mut dans) = (Source::Selection, None);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--texte" | "--stdin" if source != Source::Selection => {
                return Err("--texte et --stdin sont exclusifs".into());
            }
            "--texte" => {
                source = Source::Texte(valeur(args, i, "--texte")?.clone());
                i += 1;
            }
            "--stdin" => source = Source::Stdin,
            "--dans" => {
                dans = Some(valeur(args, i, "--dans")?.clone());
                i += 1;
            }
            autre => {
                return Err(format!(
                    "usage : ecran copier [--dans \"Titre\"] | --texte \"…\" | --stdin — « {autre} » en trop"
                ))
            }
        }
        i += 1;
    }
    if source != Source::Selection && dans.is_some() {
        return Err("--dans ne va qu'avec `ecran copier` sans texte (ctrl+c dans cette fenêtre)".into());
    }
    Ok(Commande::Copier { source, dans })
}

/// Les verbes d'action : la même analyse que la v3 (`cli/src/analyse.rs`), sans les formes anciennes ni la capture.
fn analyser_action(verbe: &str, args: &[String]) -> Result<Action, String> {
    let mut o = Options::default();
    let mut mots: Vec<String> = vec![];
    let (mut n, mut zone): (Option<u32>, Option<Zone>) = (None, None);
    let (mut droit, mut milieu, mut double, mut triple) = (false, false, false, false);
    let (mut stdin, mut secret, mut vider, mut ajouter, mut multiligne) = (false, false, false, false, false);
    let mut dans_champ: Option<Cible> = None;
    let mut a_cible: Option<Cible> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut pris = 0;
        match (verbe, a) {
            (_, "--json") => o.json = true,
            // Sans objet sous Windows (rien n'est capturé d'office) : acceptés pour les habitudes prises sous Linux.
            (_, "--sans-capture" | "--profil") => {}
            (_, "--delai") => {
                let v = reel(valeur(args, i, a)?, "--delai")?;
                if v <= 0.0 {
                    return Err("--delai doit être positif".into());
                }
                o.delai_max_s = Some(v.min(DELAI_MAX_S));
                pris = 1;
            }
            (
                "cliquer" | "taper" | "touche" | "defiler" | "survoler" | "souris" | "glisser" | "cocher" | "decocher"
                | "choisir" | "regler" | "remplir" | "vider" | "montrer",
                "--verifier",
            ) => {
                o.verifier = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            (
                "cliquer" | "survoler" | "souris" | "remplir" | "vider" | "glisser" | "cocher" | "decocher" | "choisir"
                | "defiler",
                "--lent",
            ) => o.lent = true,
            ("cliquer", "--double") => double = true,
            ("cliquer", "--triple") => triple = true,
            ("cliquer", "--droit") => droit = true,
            ("cliquer", "--milieu") => milieu = true,
            ("cliquer", "--avec") => {
                let v = valeur(args, i, a)?.to_lowercase();
                let mods: Vec<String> = v.split('+').map(|m| m.trim().to_string()).collect();
                if mods.iter().any(|m| !MODIFICATEURS.contains(&m.as_str())) {
                    return Err(format!("--avec : {v} (attendu : ctrl, shift, alt, super, ou ctrl+shift…)"));
                }
                o.avec.extend(mods);
                pris = 1;
            }
            ("cliquer" | "survoler" | "souris", "--n") => {
                let k = entier(valeur(args, i, a)?, "--n")?;
                if k < 1 {
                    return Err("--n commence à 1".into());
                }
                n = Some(k as u32);
                pris = 1;
            }
            ("cliquer" | "survoler" | "souris", "--zone") => {
                let b = zone_depuis(args, i)?;
                zone = Some(Zone { x: b.x, y: b.y, l: b.w, h: b.h });
                pris = 4;
            }
            (
                "taper" | "touche" | "remplir" | "vider" | "cliquer" | "survoler" | "souris" | "glisser" | "cocher"
                | "decocher" | "choisir" | "regler" | "defiler" | "montrer",
                "--dans",
            ) => {
                let v = valeur(args, i, a)?.clone();
                if verbe == "taper" && v.starts_with('@') {
                    // `--dans @"champ"` : taper DANS ce champ ; `--dans "Titre"` : la fenêtre.
                    dans_champ = Some(cible_mot_seul(&v)?);
                } else {
                    o.dans = Some(v);
                }
                pris = 1;
            }
            ("taper" | "remplir", "--stdin") => stdin = true,
            ("taper", "--coller") => o.coller = true,
            ("taper", "--secret") => o.secret = true,
            ("taper" | "remplir", "--entree") => o.puis = Some("Return".into()),
            ("remplir", "--tab") => o.puis = Some("Tab".into()),
            ("remplir", "--secret") => secret = true,
            ("remplir", "--vider") => vider = true,
            ("remplir", "--ajouter") => ajouter = true,
            ("remplir", "--multiligne") => multiligne = true,
            ("taper", "--multiligne") => o.multiligne = true,
            ("defiler", "--a") => {
                let (cible, k) = cible_depuis(&args[i + 1..])?;
                a_cible = Some(cible);
                pris = k;
            }
            (_, "--voir" | "--attendre" | "--img") => {
                return Err(format!(
                    "{a} : non porté sous Windows (`ecran regard` après l'action, ou `--verifier \"texte\"`)"
                ))
            }
            (_, x) if x.starts_with("--") => return Err(format!("option non reconnue pour {verbe} : {x}")),
            _ => mots.push(a.to_string()),
        }
        i += 1 + pris;
    }
    if droit && milieu {
        return Err("--droit et --milieu sont exclusifs".into());
    }
    if double && triple {
        return Err("--double et --triple sont exclusifs".into());
    }
    if o.secret && !o.coller {
        return Err("--secret sur `taper` ne va qu'avec --coller (presse-papiers vidé après le collage) ; pour un champ : `remplir eN --stdin --secret`".into());
    }
    if o.secret && !stdin {
        return Err("--secret exige --stdin : jamais un secret en argument".into());
    }
    let refuser_si = |cond: bool, m: &str| if cond { Err(m.to_string()) } else { Ok(()) };
    let (geste, cible) = match verbe {
        "cliquer" | "survoler" | "souris" => {
            let (mut cible, k) = cible_depuis(&mots)?;
            refuser_si(mots.len() > k, "mots en trop après la cible")?;
            if n.is_some() || zone.is_some() {
                match &mut cible {
                    Cible::Texte { n: cn, zone: cz, .. } => {
                        *cn = n;
                        *cz = zone;
                    }
                    _ => return Err("--n et --zone ne vont qu'avec @\"texte\"".into()),
                }
            }
            let geste = if verbe == "cliquer" {
                Geste::Cliquer {
                    bouton: if droit {
                        Bouton::Droit
                    } else if milieu {
                        Bouton::Milieu
                    } else {
                        Bouton::Gauche
                    },
                    nombre: if triple {
                        3
                    } else if double {
                        2
                    } else {
                        1
                    },
                }
            } else {
                Geste::Survoler
            };
            (geste, Some(cible))
        }
        "taper" => {
            refuser_si(stdin && !mots.is_empty(), "texte en argument ET --stdin")?;
            let texte = if stdin {
                Saisie::Stdin
            } else {
                let t = mots.join(" ");
                refuser_si(t.is_empty(), "rien à taper (texte en argument, ou `--stdin`)")?;
                Saisie::Texte(valeur_taper(t, false, o.multiligne, o.coller)?)
            };
            (Geste::Taper { texte }, dans_champ)
        }
        "touche" => {
            refuser_si(mots.is_empty(), "touche : au moins une touche (Return, ctrl+a…)")?;
            refuser_si(mots.iter().any(|k| k.starts_with('-')), "une touche ne commence pas par « - »")?;
            (Geste::Touche { combos: mots }, None)
        }
        "remplir" | "vider" => {
            let cible = cible_mot(&mots)?;
            let reste = &mots[1..];
            refuser_si(vider && ajouter, "--vider et --ajouter se contredisent")?;
            let mode = if verbe == "vider" || vider {
                ModeRemplir::Vider
            } else if ajouter {
                ModeRemplir::Ajouter
            } else {
                ModeRemplir::Remplacer
            };
            let valeur = if mode == ModeRemplir::Vider {
                refuser_si(!reste.is_empty() || stdin || secret, "vider : pas de valeur")?;
                Saisie::Texte(String::new())
            } else if stdin {
                refuser_si(!reste.is_empty(), "valeur en argument ET --stdin")?;
                Saisie::Stdin
            } else {
                refuser_si(secret, "--secret exige --stdin : jamais un secret en argument")?;
                refuser_si(reste.len() != 1, "remplir eN \"valeur\" (une seule valeur, entre guillemets)")?;
                // Les règles sur la valeur (saut de ligne, longueur) : `valeur_remplir`, sans jamais la citer.
                Saisie::Texte(valeur_remplir(reste[0].clone(), multiligne, false)?)
            };
            (Geste::Remplir { valeur, secret, mode, multiligne }, Some(cible))
        }
        "cocher" | "decocher" | "montrer" => {
            let cible = cible_mot(&mots)?;
            refuser_si(mots.len() != 1, "une seule cible")?;
            let geste = match verbe {
                "cocher" => Geste::Cocher,
                "decocher" => Geste::Decocher,
                _ => Geste::Montrer,
            };
            (geste, Some(cible))
        }
        "choisir" => {
            let cible = cible_mot(&mots)?;
            refuser_si(mots.len() != 2, "choisir eN \"option\"")?;
            (Geste::Choisir { option: mots[1].clone() }, Some(cible))
        }
        "regler" => {
            let cible = cible_mot(&mots)?;
            refuser_si(mots.len() != 2, "regler eN VALEUR")?;
            (Geste::Regler { valeur: reel(&mots[1], "valeur")? }, Some(cible))
        }
        "defiler" => {
            let sens = match mots.first().map(String::as_str).unwrap_or("bas") {
                "bas" => Sens::Bas,
                "haut" => Sens::Haut,
                "gauche" => Sens::Gauche,
                "droite" => Sens::Droite,
                s => return Err(format!("sens inconnu : {s} (bas|haut|gauche|droite)")),
            };
            let quantite = match mots.get(1) {
                Some(q) => entier_borne(q, "N (crans)", 1, 50)? as u32,
                None => 5,
            };
            refuser_si(mots.len() > 2, "mots en trop")?;
            (Geste::Defiler { sens, quantite }, a_cible)
        }
        "glisser" => {
            let (source, k) = cible_depuis(&mots)?;
            let (vers, k2) = cible_depuis(&mots[k..])?;
            refuser_si(mots.len() != k + k2, "glisser eN|X Y  eN|X Y")?;
            (Geste::Glisser { vers }, Some(source))
        }
        v => return Err(format!("verbe non traduit : {v}")),
    };
    Ok(Action { geste, cible, options: o })
}

// ---------------------------------------------------------------------------------------------------------------
// Valeurs saisies (jamais citées dans un message)

/// Un saut de ligne final ôté (`\r\n` de PowerShell compris) ; un BOM de tête ôté.
fn sans_fin_de_ligne(mut v: String) -> String {
    if v.starts_with('\u{feff}') {
        v.remove(0);
    }
    if v.ends_with("\r\n") {
        v.truncate(v.len() - 2);
    } else if v.ends_with('\n') {
        v.pop();
    }
    v
}

/// Les règles de `remplir` : un saut de ligne final ôté (entrée standard), aucun autre sans `--multiligne` (alors
/// `\r\n` → `\n`), 2 000 caractères au plus. Le message ne cite JAMAIS la valeur.
fn valeur_remplir(v: String, multiligne: bool, de_stdin: bool) -> Result<String, String> {
    let v = if de_stdin { sans_fin_de_ligne(v) } else { v };
    let v = if multiligne { v.replace("\r\n", "\n") } else { v };
    if (v.contains('\n') || v.contains('\r')) && !multiligne {
        return Err("saut de ligne dans la valeur : ajoute --multiligne (zone de texte) ; dans un champ simple, Entrée validerait le formulaire".into());
    }
    let n = v.chars().count();
    if n > MAX_REMPLIR {
        return Err(format!(
            "valeur de {n} caractères (maximum {MAX_REMPLIR}) : `ecran taper --coller` pour un long texte"
        ));
    }
    Ok(v)
}

/// Les règles de `taper` : un saut de ligne FINAL de `--stdin` ôté, aucun autre (au clavier il partirait comme
/// Entrée) sauf `--multiligne` ou `--coller`. Le message ne cite JAMAIS le texte.
fn valeur_taper(v: String, de_stdin: bool, multiligne: bool, coller: bool) -> Result<String, String> {
    let v = if de_stdin { sans_fin_de_ligne(v) } else { v };
    if multiligne || coller {
        return Ok(if multiligne { v.replace("\r\n", "\n") } else { v });
    }
    if v.contains('\n') || v.contains('\r') {
        return Err("saut de ligne dans le texte à taper : au clavier il partirait comme Entrée (formulaire validé, message envoyé) — rien n'est tapé ; `--multiligne` si les sauts de ligne sont voulus, `--entree` ou `touche Return` pour valider".into());
    }
    Ok(v)
}

/// Lit l'entrée standard pour `--stdin` (jamais un terminal : la commande attendrait sans fin).
fn lire_stdin() -> Result<String, String> {
    let entree = std::io::stdin();
    if entree.is_terminal() {
        return Err(
            "--stdin attend le texte sur l'entrée standard (tube : `type f.txt | ecran …`), pas un terminal".into()
        );
    }
    let mut octets = Vec::new();
    entree
        .lock()
        .take(STDIN_MAX + 1)
        .read_to_end(&mut octets)
        .map_err(|e| format!("entrée standard illisible ({e})"))?;
    if octets.len() as u64 > STDIN_MAX {
        return Err("entrée standard trop longue (1 Mo au plus)".into());
    }
    String::from_utf8(octets).map_err(|_| {
        "entrée standard illisible : UTF-8 attendu (PowerShell : $OutputEncoding = [Text.UTF8Encoding]::new($false))".into()
    })
}

/// La requête de `POST /agir`, `--stdin` résolu (`stdin` n'est appelé que si le geste le demande).
fn requete(mut a: Action, lecteur: String, stdin: impl FnOnce() -> Result<String, String>) -> Result<Requete, String> {
    let multiligne = matches!(a.geste, Geste::Remplir { multiligne: true, .. });
    let remplir = matches!(a.geste, Geste::Remplir { .. });
    let (taper_multiligne, coller) = (a.options.multiligne, a.options.coller);
    if let Some(s) = a.geste.saisie_mut() {
        if *s == Saisie::Stdin {
            let lu = stdin()?;
            *s = Saisie::Texte(if remplir {
                valeur_remplir(lu, multiligne, true)?
            } else {
                valeur_taper(lu, true, taper_multiligne, coller)?
            });
        } else if !remplir {
            if let Saisie::Texte(t) = s {
                *t = valeur_taper(std::mem::take(t), false, taper_multiligne, coller)?;
            }
        }
    }
    if let Geste::Taper { texte } = &a.geste {
        if texte.longueur() == Some(0) {
            return Err("rien à taper (texte en argument, ou `--stdin`)".into());
        }
    }
    Ok(Requete {
        lecteur,
        geste: a.geste,
        cible: a.cible,
        options: a.options,
        etat: Some(etat::dossier().display().to_string()),
    })
}

/// L'échéance de lecture d'une action : son délai (défaut 15 s, plafond 120 s) + la marge.
fn echeance_action(o: &Options) -> Duration {
    Duration::from_secs_f64(o.delai_max_s.unwrap_or(DELAI_DEFAUT_S).clamp(0.1, DELAI_MAX_S)) + MARGE
}

// ---------------------------------------------------------------------------------------------------------------
// Qui agit

/// `PILOTE_AGENT`, sinon `claude` si `CLAUDECODE` existe, sinon `inconnu`.
fn agent_depuis(var: impl Fn(&str) -> Option<String>) -> String {
    if let Some(n) = var("PILOTE_AGENT").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return n;
    }
    if var("CLAUDECODE").is_some() {
        return "claude".into();
    }
    "inconnu".into()
}

fn agent_courant() -> String {
    agent_depuis(|k| std::env::var(k).ok())
}

// ---------------------------------------------------------------------------------------------------------------
// HTTP/1.1 minimal vers 127.0.0.1

/// La réponse du service : code HTTP et corps.
#[derive(Debug, PartialEq, Eq)]
struct ReponseHttp {
    code: u16,
    corps: Vec<u8>,
}

impl ReponseHttp {
    fn texte(&self) -> String {
        String::from_utf8_lossy(&self.corps).into_owned()
    }
}

/// Pourquoi un appel n'a pas abouti.
#[derive(Debug, PartialEq, Eq)]
enum ErreurAppel {
    /// Connexion refusée : le service ne tourne pas (rien n'est parti).
    Arrete,
    /// Le service tourne mais le jeton manque (rien n'est parti).
    SansJeton,
    /// Le service a refusé le jeton (401 ; rien n'est parti).
    JetonRefuse,
    /// La requête n'a pas pu être écrite (rien n'est parti, ou rien d'exploitable).
    Envoi(String),
    /// La requête est partie, la réponse manque ou est incomplète : effet inconnu.
    SansReponse(String),
}

impl ErreurAppel {
    fn rien_parti(&self) -> bool {
        !matches!(self, ErreurAppel::SansReponse(_))
    }

    fn message(&self, port: u16) -> String {
        match self {
            ErreurAppel::Arrete if port == etat::PORT_DEFAUT => ARRETE.to_string(),
            ErreurAppel::Arrete => format!("{ARRETE} — port {port} (PILOTE_REGARD_PORT)"),
            ErreurAppel::SansJeton => format!(
                "jeton du service introuvable ({}) : la commande doit tourner sous le même compte que la session ouverte, avec le même PILOTE_ETAT — rien n'est parti",
                etat::dossier().join("jeton").display()
            ),
            ErreurAppel::JetonRefuse => "jeton refusé par le service (ECRAN_JETON périmé, ou dossier d'état d'un autre service ?) — rien n'est parti".into(),
            ErreurAppel::Envoi(e) => format!("envoi au service impossible ({e}) : rien n'est parti"),
            ErreurAppel::SansReponse(e) => format!("pas de réponse complète du service ({e}) : effet inconnu"),
        }
    }
}

/// `?a=1&b=deux%20mots` : paramètres encodés (octets UTF-8), `None` omis.
fn chemin_avec(chemin: &str, params: &[(&str, Option<String>)]) -> String {
    let mut s = chemin.to_string();
    let mut premier = true;
    for (k, v) in params {
        let Some(v) = v else { continue };
        s.push(if premier { '?' } else { '&' });
        premier = false;
        s.push_str(&encoder(k));
        s.push('=');
        s.push_str(&encoder(v));
    }
    s
}

fn encoder(v: &str) -> String {
    let mut s = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// La requête brute (en-têtes + corps).
fn requete_http(methode: &str, chemin: &str, port: u16, jeton: Option<&str>, corps: &[u8]) -> Vec<u8> {
    let jeton = jeton.map(|j| format!("X-Ecran-Jeton: {j}\r\n")).unwrap_or_default();
    let type_corps = if corps.is_empty() { "" } else { "Content-Type: application/json\r\n" };
    let mut r = format!(
        "{methode} {chemin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: ecran/{VERSION}\r\n{jeton}{type_corps}\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        corps.len()
    )
    .into_bytes();
    r.extend_from_slice(corps);
    r
}

/// Fin des en-têtes et longueur annoncée, si la réponse en est déjà là.
fn tete(brut: &[u8]) -> Option<(usize, Option<usize>, bool)> {
    let fin = brut.windows(4).position(|w| w == b"\r\n\r\n")?;
    let t = String::from_utf8_lossy(&brut[..fin]).to_ascii_lowercase();
    let mut longueur = None;
    let mut decoupe = false;
    for l in t.split("\r\n").skip(1) {
        if let Some(v) = l.strip_prefix("content-length:") {
            longueur = v.trim().parse().ok();
        } else if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            decoupe = true;
        }
    }
    Some((fin + 4, longueur, decoupe))
}

/// Analyse une réponse HTTP/1.1 (longueur connue ou découpage « chunked »).
fn lire_reponse(brut: &[u8]) -> Result<ReponseHttp, String> {
    let (debut, longueur, decoupe) = tete(brut).ok_or("réponse HTTP sans en-têtes")?;
    let statut = String::from_utf8_lossy(brut[..debut].split(|b| *b == b'\r').next().unwrap_or(&[])).into_owned();
    let code = statut
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("ligne de statut illisible : « {statut} »"))?;
    let corps = &brut[debut..];
    let corps = if decoupe {
        dechunker(corps)?
    } else if let Some(n) = longueur {
        if corps.len() < n {
            return Err(format!("corps tronqué ({} octets sur {n})", corps.len()));
        }
        corps[..n].to_vec()
    } else {
        corps.to_vec()
    };
    Ok(ReponseHttp { code, corps })
}

fn dechunker(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    loop {
        let fin = b.windows(2).position(|w| w == b"\r\n").ok_or("morceau HTTP sans taille")?;
        let taille_txt = String::from_utf8_lossy(&b[..fin]).into_owned();
        let taille = usize::from_str_radix(taille_txt.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| format!("taille de morceau illisible : « {taille_txt} »"))?;
        b = &b[fin + 2..];
        if taille == 0 {
            return Ok(out);
        }
        if b.len() < taille {
            return Err("morceau HTTP tronqué".into());
        }
        out.extend_from_slice(&b[..taille]);
        b = b.get(taille + 2..).unwrap_or(&[]);
    }
}

/// Un appel : connexion 1 s, écriture 5 s, lecture bornée par `delai` (au total, pas par paquet).
fn http(
    port: u16,
    methode: &str,
    chemin: &str,
    jeton: Option<&str>,
    corps: &[u8],
    delai: Duration,
) -> Result<ReponseHttp, ErreurAppel> {
    let adresse = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut flux = TcpStream::connect_timeout(&adresse, CONNEXION).map_err(|_| ErreurAppel::Arrete)?;
    let _ = flux.set_nodelay(true);
    flux.set_write_timeout(Some(ECRITURE)).map_err(|e| ErreurAppel::Envoi(e.to_string()))?;
    flux.write_all(&requete_http(methode, chemin, port, jeton, corps))
        .and_then(|_| flux.flush())
        .map_err(|e| ErreurAppel::Envoi(e.to_string()))?;
    let echeance = Instant::now() + delai;
    let mut brut = Vec::new();
    let mut tampon = [0u8; 16 * 1024];
    loop {
        // Toute la réponse annoncée est là : inutile d'attendre la fermeture.
        if let Some((debut, Some(n), false)) = tete(&brut) {
            if brut.len() >= debut + n {
                break;
            }
        }
        let reste = echeance.saturating_duration_since(Instant::now());
        if reste.is_zero() {
            return Err(ErreurAppel::SansReponse(format!("aucune réponse complète en {:.0} s", delai.as_secs_f64())));
        }
        flux.set_read_timeout(Some(reste.max(Duration::from_millis(1))))
            .map_err(|e| ErreurAppel::SansReponse(e.to_string()))?;
        match flux.read(&mut tampon) {
            Ok(0) => break,
            Ok(k) => {
                brut.extend_from_slice(&tampon[..k]);
                if brut.len() > CORPS_MAX {
                    return Err(ErreurAppel::SansReponse("réponse trop longue".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                return Err(ErreurAppel::SansReponse(format!(
                    "aucune réponse complète en {:.0} s",
                    delai.as_secs_f64()
                )))
            }
            Err(e) => return Err(ErreurAppel::SansReponse(e.to_string())),
        }
    }
    lire_reponse(&brut).map_err(ErreurAppel::SansReponse)
}

/// `GET /sante` (sans jeton) : le JSON du service, ou rien.
fn sante(port: u16) -> Option<Value> {
    let r = http(port, "GET", "/sante", None, &[], Duration::from_secs(2)).ok()?;
    (r.code == 200).then(|| serde_json::from_slice(&r.corps).ok()).flatten()
}

/// Le service visé : son port et le jeton.
struct Liaison {
    port: u16,
    jeton: Option<String>,
}

impl Liaison {
    fn depuis_env() -> Liaison {
        // Un jeton qui n'est pas imprimable ne part jamais dans un en-tête.
        let jeton = etat::lire_jeton().filter(|j| j.bytes().all(|b| b.is_ascii_graphic()));
        Liaison { port: etat::port(), jeton }
    }

    fn appeler(
        &self,
        methode: &str,
        chemin: &str,
        corps: Option<&Value>,
        delai: Duration,
    ) -> Result<ReponseHttp, ErreurAppel> {
        let Some(jeton) = self.jeton.as_deref() else {
            // Sans jeton, dire le vrai problème : service arrêté (le plus courant) ou jeton absent.
            return Err(if sante(self.port).is_some() { ErreurAppel::SansJeton } else { ErreurAppel::Arrete });
        };
        let corps = corps.map(|c| c.to_string().into_bytes()).unwrap_or_default();
        let r = http(self.port, methode, chemin, Some(jeton), &corps, delai)?;
        if r.code == 401 {
            return Err(ErreurAppel::JetonRefuse);
        }
        Ok(r)
    }

    fn obtenir(&self, chemin: &str, delai: Duration) -> Result<ReponseHttp, ErreurAppel> {
        self.appeler("GET", chemin, None, delai)
    }

    fn poster(&self, chemin: &str, corps: &Value, delai: Duration) -> Result<ReponseHttp, ErreurAppel> {
        self.appeler("POST", chemin, Some(corps), delai)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Sorties

fn echec(code: i32, m: impl AsRef<str>) -> i32 {
    eprintln!("✗ {}", m.as_ref().trim_end());
    code
}

fn echec_appel(e: &ErreurAppel, port: u16) -> i32 {
    echec(if e.rien_parti() { 1 } else { 2 }, e.message(port))
}

/// Imprime un texte tel quel, avec un saut de ligne final.
fn imprimer(t: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(t.as_bytes());
    if !t.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
}

/// Un code HTTP d'échec → code de sortie : 404 (fenêtre ou eN inconnu) = introuvable, le reste = usage.
fn code_http(code: u16) -> i32 {
    if code == 404 {
        2
    } else {
        1
    }
}

/// Une route qui rend du texte (`/regard`, `/fenetres`, `/champs`, `/etat`, `/journal`).
fn rendre_texte(r: Result<ReponseHttp, ErreurAppel>, quoi: &str, port: u16) -> i32 {
    match r {
        Ok(r) if r.code == 200 => {
            imprimer(&r.texte());
            0
        }
        Ok(r) => echec(code_http(r.code), format!("{quoi} : {}", r.texte().trim())),
        Err(e) => echec_appel(&e, port),
    }
}

/// La réponse `{code, message}` d'une commande de poste ou de fenêtre.
#[derive(Debug, Deserialize)]
struct ReponseService {
    code: u8,
    #[serde(default)]
    message: String,
}

/// Le message, précédé de son signe s'il ne l'a pas déjà (✓ succès, ⛔ STOP ou réservé, ✗ le reste).
fn avec_signe(code: Code, m: &str) -> String {
    let m = m.trim_end();
    if m.starts_with(['✓', '✗', '⛔', '⚠', 'ℹ']) {
        return m.to_string();
    }
    let signe = match code {
        Code::Succes => "✓",
        Code::Stop | Code::Reserve => "⛔",
        _ => "✗",
    };
    format!("{signe} {m}")
}

fn rendre_reponse(r: Result<ReponseHttp, ErreurAppel>, quoi: &str, port: u16) -> i32 {
    let r = match r {
        Ok(r) => r,
        Err(e @ ErreurAppel::SansReponse(_)) => {
            return echec(
                2,
                format!("{quoi} : {} — relis l'écran (`ecran etat`, `ecran regard`) avant de refaire", e.message(port)),
            )
        }
        Err(e) => return echec_appel(&e, port),
    };
    if r.code != 200 {
        return echec(1, format!("{quoi} : refusé par le service (HTTP {}) : {}", r.code, r.texte().trim()));
    }
    match serde_json::from_slice::<ReponseService>(&r.corps) {
        Ok(rep) => {
            let code = Code::depuis(rep.code);
            let t = avec_signe(code, &rep.message);
            if code == Code::Succes {
                println!("{t}");
            } else {
                eprintln!("{t}");
            }
            i32::from(code.valeur())
        }
        Err(_) => echec(2, format!("{quoi} : réponse illisible du service : effet inconnu, relis l'écran")),
    }
}

/// Une réponse qui n'est pas une enveloppe alors que la requête est partie : « peut-être parti », code 2, jamais
/// « rien n'est parti » (un agent qui suit le contrat rejouerait un geste peut-être fait).
fn peut_etre_parti(verbe: &str, m: String) -> Enveloppe {
    let mut e = Enveloppe::usage(verbe, m);
    e.livraison = Livraison::PeutEtreEnvoye;
    e.effet = Effet::EnvoyeNonVerifie;
    e.code_sortie = Code::Introuvable;
    e.suite = Some("relis l'écran (`ecran regard`) avant de refaire : le geste est peut-être parti".into());
    e
}

/// La réponse d'une route qui rend une enveloppe (`/agir`, `/attendre`).
fn enveloppe_de(verbe: &str, r: Result<ReponseHttp, ErreurAppel>, port: u16) -> Enveloppe {
    match r {
        Ok(r) if r.code == 200 => match serde_json::from_slice::<Enveloppe>(&r.corps) {
            Ok(e) => e,
            Err(_) => peut_etre_parti(verbe, "réponse illisible du service (HTTP 200) : effet inconnu".into()),
        },
        // 4xx : refusé à l'entrée (corps illisible, route inconnue) — rien n'a été tenté.
        Ok(r) if (400..500).contains(&r.code) => Enveloppe::usage(
            verbe,
            format!("refusé par le service (HTTP {}) : {} — rien n'est parti", r.code, r.texte().trim()),
        ),
        Ok(r) => peut_etre_parti(verbe, format!("réponse illisible du service (HTTP {}) : effet inconnu", r.code)),
        Err(e) if e.rien_parti() => Enveloppe::usage(verbe, e.message(port)),
        Err(e) => peut_etre_parti(verbe, e.message(port)),
    }
}

/// Imprime l'enveloppe (texte ou JSON) et rend le code de sortie.
fn rendre_enveloppe(e: &Enveloppe, json: bool) -> i32 {
    if json {
        match serde_json::to_string(e) {
            Ok(s) => println!("{s}"),
            Err(err) => eprintln!("✗ enveloppe impossible à écrire en JSON ({err})"),
        }
    } else {
        let t = forme::texte(e);
        if forme::vers_stderr(e) {
            eprintln!("{t}");
        } else {
            println!("{t}");
        }
    }
    i32::from(e.code_sortie.valeur())
}

// ---------------------------------------------------------------------------------------------------------------
// Image : mise en forme des réponses de `/image/*`

#[derive(Debug, Default, Deserialize)]
struct LigneRecue {
    #[serde(default)]
    id: String,
    #[serde(default)]
    texte: String,
    #[serde(default)]
    boite: Boite,
}

#[derive(Debug, Default, Deserialize)]
struct VueRecue {
    #[serde(default)]
    png: String,
    #[serde(default)]
    origine: Boite,
    #[serde(default)]
    lignes: Vec<LigneRecue>,
}

#[derive(Debug, Default, Deserialize)]
struct RechercheRecue {
    #[serde(default)]
    resultats: HashMap<String, Vec<LigneRecue>>,
}

/// Une ligne lue (format F3 de la v3, sans la confiance que l'OCR de Windows ne donne pas) :
/// `   t2  « Bienvenue »  centre 145,307  90×14`.
fn ligne_lue(k: usize, l: &LigneRecue) -> String {
    let id = if l.id.is_empty() { format!("t{}", k + 1) } else { l.id.clone() };
    let (cx, cy) = l.boite.centre();
    format!("{id:>5}  « {} »  centre {cx},{cy}  {}×{}", l.texte, l.boite.w, l.boite.h)
}

fn ou(o: &Boite) -> String {
    format!("{}×{} à {},{}", o.w, o.h, o.x, o.y)
}

fn sortie_voir(v: &VueRecue, ocr: bool) -> String {
    let o = &v.origine;
    let mut s = vec![format!(
        "Image : {} ({}×{}, origine {},{}, échelle 1) → écran = origine + point de l'image",
        v.png, o.w, o.h, o.x, o.y
    )];
    if ocr {
        s.push(format!(
            "Texte lu sur la capture (OCR) — {} ligne(s) ; `ecran cliquer @\"texte\"` vise un libellé, `X Y` un centre",
            v.lignes.len()
        ));
        s.extend(v.lignes.iter().enumerate().map(|(k, l)| ligne_lue(k, l)));
    } else {
        s.push("Texte lu : non demandé (--sans-ocr)".into());
    }
    s.join("\n")
}

fn sortie_texte(v: &VueRecue) -> String {
    let mut s = vec![format!("Texte lu (zone {}) — {} ligne(s)", ou(&v.origine), v.lignes.len())];
    s.extend(v.lignes.iter().enumerate().map(|(k, l)| ligne_lue(k, l)));
    s.join("\n")
}

/// `chercher` (format F2 de la v3) : rend la sortie et le nombre de motifs introuvables.
fn sortie_chercher(r: &RechercheRecue, motifs: &[String]) -> (String, usize) {
    let mut s = vec![];
    let mut manque = 0;
    for m in motifs {
        match r.resultats.get(m).filter(|v| !v.is_empty()) {
            None => {
                manque += 1;
                s.push(format!("« {m} » : INTROUVABLE à l'écran"));
            }
            Some(occ) => {
                s.push(format!(
                    "« {m} » : {} occurrence(s){}",
                    occ.len(),
                    if occ.len() > 1 { "  → `cliquer @\"…\" --n K` pour choisir" } else { "" }
                ));
                for (k, o) in occ.iter().enumerate() {
                    let (cx, cy) = o.boite.centre();
                    s.push(format!(
                        "  @{}  « {} »  centre {cx},{cy}  boîte {},{} {}×{}",
                        k + 1,
                        o.texte,
                        o.boite.x,
                        o.boite.y,
                        o.boite.w,
                        o.boite.h
                    ));
                }
            }
        }
    }
    (s.join("\n"), manque)
}

fn executer_image(l: &Liaison, i: Image) -> i32 {
    let (route, corps, quoi) = match &i {
        Image::Voir { zone, fenetre_active, ocr } => {
            ("/image/voir", json!({"zone": zone, "fenetre_active": fenetre_active, "ocr": ocr}), "voir")
        }
        Image::Texte { zone, fenetre_active } => {
            ("/image/texte", json!({"zone": zone, "fenetre_active": fenetre_active}), "texte")
        }
        Image::Chercher { motifs, zone, fenetre_active } => {
            ("/image/chercher", json!({"motifs": motifs, "zone": zone, "fenetre_active": fenetre_active}), "chercher")
        }
    };
    let r = match l.poster(route, &corps, IMAGE + MARGE) {
        Ok(r) if r.code == 200 => r,
        Ok(r) => return echec(1, format!("{quoi} : {}", r.texte().trim())),
        Err(e) => return echec_appel(&e, l.port),
    };
    match i {
        Image::Voir { ocr, .. } => match serde_json::from_slice::<VueRecue>(&r.corps) {
            Ok(v) => {
                println!("{}", sortie_voir(&v, ocr));
                0
            }
            Err(e) => echec(1, format!("voir : réponse illisible du service ({e})")),
        },
        Image::Texte { .. } => match serde_json::from_slice::<VueRecue>(&r.corps) {
            Ok(v) => {
                println!("{}", sortie_texte(&v));
                if v.lignes.is_empty() {
                    2
                } else {
                    0
                }
            }
            Err(e) => echec(1, format!("texte : réponse illisible du service ({e})")),
        },
        Image::Chercher { motifs, .. } => match serde_json::from_slice::<RechercheRecue>(&r.corps) {
            Ok(v) => {
                let (s, manque) = sortie_chercher(&v, &motifs);
                if manque > 0 {
                    eprintln!("{s}");
                    2
                } else {
                    println!("{s}");
                    0
                }
            }
            Err(e) => echec(1, format!("chercher : réponse illisible du service ({e})")),
        },
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Exécution

/// Point d'entrée de la commande ; rend le code de sortie.
pub fn principal(args: &[String]) -> i32 {
    match analyser(args) {
        Ok(c) => executer(c),
        Err(m) => echec(1, m),
    }
}

fn executer(c: Commande) -> i32 {
    let l = Liaison::depuis_env();
    let agent = agent_courant();
    match c {
        Commande::Aide(None) => {
            print!("{AIDE}");
            0
        }
        Commande::Aide(Some(cmd)) => match aide_de(&cmd) {
            Ok(t) => {
                println!("{t}");
                0
            }
            Err(m) => echec(1, m),
        },
        Commande::Version => {
            println!("ecran (Windows) {VERSION}");
            0
        }
        Commande::Prendre { nom } => {
            let lecteur = nom.clone().unwrap_or_else(|| agent.clone());
            let code = rendre_reponse(l.poster("/prendre", &json!({"lecteur": lecteur}), LECTURE), "prendre", l.port);
            if code == 0 && nom.is_some() && lecteur != agent {
                println!("  (pose PILOTE_AGENT={lecteur} — PowerShell : $env:PILOTE_AGENT = \"{lecteur}\" — pour que tes commandes soient reconnues)");
            }
            code
        }
        Commande::Rendre => rendre_reponse(l.poster("/rendre", &json!({"lecteur": agent}), LECTURE), "rendre", l.port),
        Commande::Stop { forcer } => {
            rendre_reponse(l.poster("/stop", &json!({"lecteur": agent, "forcer": forcer}), LECTURE), "stop", l.port)
        }
        Commande::Reprendre { raison } => rendre_reponse(
            l.poster("/reprendre", &json!({"lecteur": agent, "raison": raison}), LECTURE),
            "reprendre",
            l.port,
        ),
        Commande::Etat => match l.obtenir("/etat", LECTURE) {
            Ok(r) if r.code == 200 => {
                imprimer(&r.texte());
                0
            }
            r => {
                println!(
                    "ecran (Windows) {VERSION} — commande : service attendu sur 127.0.0.1:{}, dossier d'état {}",
                    l.port,
                    etat::dossier().display()
                );
                rendre_texte(r, "etat", l.port)
            }
        },
        Commande::Journal { n } => {
            rendre_texte(l.obtenir(&chemin_avec("/journal", &[("n", Some(n.to_string()))]), LECTURE), "journal", l.port)
        }
        Commande::Fenetres => rendre_texte(l.obtenir("/fenetres", LECTURE), "fenetres", l.port),
        Commande::Fenetre { motif, dans } => rendre_reponse(
            l.poster("/fenetre", &json!({"lecteur": agent, "motif": motif, "dans": dans}), LECTURE + MARGE),
            "fenetre",
            l.port,
        ),
        Commande::Lancer { programme, args } => rendre_reponse(
            l.poster("/lancer", &json!({"lecteur": agent, "programme": programme, "args": args}), LANCEMENT + MARGE),
            "lancer",
            l.port,
        ),
        Commande::Champs { fenetre, tout, json } => {
            let un = |b: bool| b.then(|| "1".to_string());
            let chemin = chemin_avec("/champs", &[("fenetre", fenetre), ("tout", un(tout)), ("json", un(json))]);
            rendre_texte(l.obtenir(&chemin, LECTURE + MARGE), "champs", l.port)
        }
        Commande::Regard(r) => regard(&l, r, agent),
        Commande::Lire { id } => lire(&l, &id),
        Commande::Attendre(Attente::Pause(s)) => {
            std::thread::sleep(Duration::from_secs_f64(s));
            println!("✓ attendu {s} s");
            0
        }
        Commande::Attendre(Attente::Texte { texte, disparu, max, fenetre }) => {
            let corps = json!({"lecteur": agent, "texte": texte, "disparu": disparu, "fenetre": fenetre, "max_s": max});
            let r = l.poster("/attendre", &corps, Duration::from_secs_f64(max) + MARGE);
            rendre_enveloppe(&enveloppe_de("attendre", r, l.port), false)
        }
        Commande::Action(a) => agir(&l, *a, agent),
        Commande::Image(i) => executer_image(&l, i),
        Commande::Copier { source, dans } => copier(&l, source, dans, agent),
        Commande::Coller { dans, json } => {
            let a = Action {
                geste: Geste::Touche { combos: vec!["ctrl+v".into()] },
                cible: None,
                options: Options { dans, json, ..Default::default() },
            };
            agir(&l, a, agent)
        }
        Commande::PressePapiers { vider: false } => match lire_presse_papiers(&l) {
            Ok(t) if t.is_empty() => echec(2, "presse-papiers vide"),
            Ok(t) => {
                println!("presse-papiers — {} caractère(s)", t.chars().count());
                imprimer(&t);
                0
            }
            Err(m) => echec(1, m),
        },
        Commande::PressePapiers { vider: true } => rendre_reponse(
            l.poster("/presse-papiers", &json!({"lecteur": agent, "vider": true}), LECTURE),
            "presse-papiers",
            l.port,
        ),
        Commande::Installer => installer(&l),
        Commande::Desinstaller => desinstaller(),
    }
}

/// Une action : `--stdin` lu, `POST /agir`, l'enveloppe imprimée.
fn agir(l: &Liaison, a: Action, agent: String) -> i32 {
    let json = a.options.json;
    rendre_enveloppe(&jouer(l, a, agent), json)
}

/// Une action sans l'impression : l'enveloppe (un refus d'avant l'appel a la même forme).
fn jouer(l: &Liaison, a: Action, agent: String) -> Enveloppe {
    let verbe = a.geste.verbe();
    let req = match requete(a, agent, lire_stdin) {
        Ok(r) => r,
        Err(m) => return Enveloppe::usage(verbe, m),
    };
    let corps = match serde_json::to_value(&req) {
        Ok(v) => v,
        Err(e) => return Enveloppe::usage(verbe, format!("requête impossible à écrire ({e})")),
    };
    enveloppe_de(verbe, l.poster("/agir", &corps, echeance_action(&req.options)), l.port)
}

fn regard(l: &Liaison, r: Regard, agent: String) -> i32 {
    let lecteur = r.lecteur.clone().unwrap_or(agent);
    if let Some((texte, disparu)) =
        r.attendre.clone().map(|t| (t, false)).or_else(|| r.disparu.clone().map(|t| (t, true)))
    {
        let corps =
            json!({"lecteur": lecteur, "texte": texte, "disparu": disparu, "fenetre": r.fenetre, "max_s": r.max});
        let rep = l.poster("/attendre", &corps, Duration::from_secs_f64(r.max) + MARGE);
        return rendre_enveloppe(&enveloppe_de("attendre", rep, l.port), false);
    }
    let un = |b: bool| b.then(|| "1".to_string());
    let chemin = if r.json {
        chemin_avec("/regard.json", &[("fenetre", r.fenetre), ("tout", un(r.tout))])
    } else {
        chemin_avec(
            "/regard",
            &[
                ("lecteur", Some(lecteur)),
                ("fenetre", r.fenetre),
                ("element", r.element),
                ("tout", un(r.tout)),
                ("lignes", r.lignes.map(|n| n.to_string())),
                ("sans_memoire", un(r.sans_memoire)),
            ],
        )
    };
    rendre_texte(l.obtenir(&chemin, LECTURE + MARGE), "regard", l.port)
}

/// `ecran lire eN` : une ligne d'en-tête, puis le texte brut.
fn lire(l: &Liaison, id: &str) -> i32 {
    match l.obtenir(&chemin_avec("/texte", &[("id", Some(id.to_string()))]), LECTURE + MARGE) {
        Ok(r) if r.code == 200 => {
            let t = r.texte();
            if t.is_empty() {
                println!("{id} : aucun texte exposé par l'application");
            } else {
                println!("{id} — {} caractère(s) (UI Automation)", t.chars().count());
                imprimer(&t);
            }
            0
        }
        // 404 : inconnu ou disparu (relire l'écran) ; 403 : un secret, jamais lu.
        Ok(r) => echec(code_http(r.code), format!("lire {id} : {}", r.texte().trim())),
        Err(e) => echec_appel(&e, l.port),
    }
}

fn lire_presse_papiers(l: &Liaison) -> Result<String, String> {
    match l.obtenir("/presse-papiers", LECTURE) {
        Ok(r) if r.code == 200 => Ok(r.texte()),
        Ok(r) => Err(format!("presse-papiers illisible (HTTP {}) : {}", r.code, r.texte().trim())),
        Err(e) => Err(e.message(l.port)),
    }
}

/// `copier [--dans]` : ctrl+c par `/agir` (garde-fous, fenêtre vérifiée), puis le presse-papiers relu (1,5 s au plus).
/// `copier --texte | --stdin` : le presse-papiers chargé (le texte n'est jamais réimprimé).
fn copier(l: &Liaison, source: Source, dans: Option<String>, agent: String) -> i32 {
    let texte = match source {
        Source::Selection => {
            let avant = match lire_presse_papiers(l) {
                Ok(t) => t,
                Err(m) => return echec(1, m),
            };
            let a = Action {
                geste: Geste::Touche { combos: vec!["ctrl+c".into()] },
                cible: None,
                options: Options { dans, ..Default::default() },
            };
            let e = jouer(l, a, agent);
            if !e.ok() {
                return rendre_enveloppe(&e, false);
            }
            let fin = Instant::now() + Duration::from_millis(1500);
            let mut apres = lire_presse_papiers(l).unwrap_or_default();
            while apres == avant && Instant::now() < fin {
                std::thread::sleep(Duration::from_millis(100));
                apres = lire_presse_papiers(l).unwrap_or_default();
            }
            return if apres.is_empty() {
                echec(2, "rien de copié : presse-papiers vide après ctrl+c (rien de sélectionné ?)")
            } else if apres == avant {
                echec(2, format!(
                    "presse-papiers inchangé après ctrl+c (rien de sélectionné, ou le même texte déjà copié) — {} caractère(s)",
                    apres.chars().count()
                ))
            } else {
                println!("✓ copié — {} caractère(s)", apres.chars().count());
                imprimer(&apres);
                0
            };
        }
        Source::Texte(t) => t,
        Source::Stdin => match lire_stdin() {
            Ok(t) => sans_fin_de_ligne(t),
            Err(m) => return echec(1, m),
        },
    };
    if texte.is_empty() {
        return echec(1, "rien à copier (`--texte \"…\"`, ou `--stdin`)");
    }
    rendre_reponse(l.poster("/presse-papiers", &json!({"lecteur": agent, "texte": texte}), LECTURE), "copier", l.port)
}

/// Le texte d'aide d'une commande.
fn aide_de(commande: &str) -> Result<String, String> {
    let c = if commande == "souris" { "survoler" } else { commande };
    match AIDES.iter().find(|(nom, _)| *nom == c) {
        Some((nom, usage)) => {
            let mut t = usage.to_string();
            if ACTIONS.contains(nom) {
                t.push('\n');
                t.push_str(COMMUNES);
            }
            Ok(t)
        }
        None => Err(format!(
            "aide : commande inconnue « {commande} » — commandes : {}",
            AIDES.iter().map(|(c, _)| *c).collect::<Vec<_>>().join(", ")
        )),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// installer / desinstaller

/// La donnée de la valeur `PiloteEcran` : le chemin entre guillemets, puis les arguments du service.
fn ligne_run(exe: &str) -> String {
    format!("\"{exe}\" service --detache")
}

/// Attend que `/sante` réponde (avec le pid attendu s'il est connu) ; rend le JSON.
fn attendre_sante(port: u16, delai: Duration, pid: Option<u32>, mut vivant: impl FnMut() -> bool) -> Option<Value> {
    let fin = Instant::now() + delai;
    loop {
        if let Some(v) = sante(port) {
            let p = v.get("pid").and_then(Value::as_u64).map(|p| p as u32);
            if pid.is_none() || p == pid {
                return Some(v);
            }
        }
        if Instant::now() >= fin || !vivant() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn installer(l: &Liaison) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(p) => p.display().to_string(),
        Err(e) => return echec(1, format!("chemin de ecran.exe introuvable ({e})")),
    };
    if let Err(m) = systeme::reg(&["add", CLE_RUN, "/v", VALEUR_RUN, "/t", "REG_SZ", "/d", &ligne_run(&exe), "/f"]) {
        return echec(1, format!("inscription impossible dans {CLE_RUN} ({m})"));
    }
    println!("✓ inscrit à l'ouverture de session : {CLE_RUN}, valeur {VALEUR_RUN} = {}", ligne_run(&exe));
    if std::env::var_os("PILOTE_ETAT").is_some() || std::env::var_os("PILOTE_REGARD_PORT").is_some() {
        println!("  ⚠ PILOTE_ETAT / PILOTE_REGARD_PORT posés dans cette console : le service lancé à l'ouverture de session ne les verra pas (variables d'utilisateur : setx)");
    }
    if let Some(v) = sante(l.port) {
        let pid = v.get("pid").and_then(Value::as_u64).unwrap_or(0);
        let version = v.get("version").and_then(Value::as_str).unwrap_or("?");
        println!("✓ service déjà en marche : pid {pid}, version {version}, 127.0.0.1:{}", l.port);
        if version != VERSION {
            println!("  ⚠ cette commande est la version {VERSION} : `ecran desinstaller` puis `ecran installer` pour relancer la bonne");
        }
        return 0;
    }
    if systeme::session_zero() {
        println!("ℹ session sans bureau (SSH, service Windows) : le service démarrera à la prochaine ouverture de session de l'utilisateur");
        return 0;
    }
    let mut enfant = match systeme::demarrer_service(std::path::Path::new(&exe)) {
        Ok(c) => c,
        Err(m) => {
            return echec(
                1,
                format!(
                "service non démarré ({m}) — l'inscription reste : il démarrera à la prochaine ouverture de session"
            ),
            )
        }
    };
    let pid = enfant.id();
    let mut code_fin = None;
    let v = attendre_sante(l.port, Duration::from_secs(10), Some(pid), || match enfant.try_wait() {
        Ok(Some(s)) => {
            code_fin = s.code();
            false
        }
        _ => true,
    });
    match (v, code_fin) {
        (Some(_), _) => {
            println!("✓ service démarré : pid {pid}, 127.0.0.1:{} — prêt (`ecran etat`)", l.port);
            0
        }
        (None, Some(c)) => echec(1, format!(
            "le service s'est arrêté aussitôt (code {c}) : lance `ecran service` dans la session ouverte pour lire son erreur"
        )),
        (None, None) => echec(1, format!(
            "le service (pid {pid}) ne répond pas sur 127.0.0.1:{} après 10 s : lance `ecran service` dans la session ouverte pour lire son erreur",
            l.port
        )),
    }
}

fn desinstaller() -> i32 {
    let mut code = 0;
    match systeme::reg(&["query", CLE_RUN, "/v", VALEUR_RUN]) {
        Ok(_) => match systeme::reg(&["delete", CLE_RUN, "/v", VALEUR_RUN, "/f"]) {
            Ok(_) => println!("✓ valeur {VALEUR_RUN} retirée de {CLE_RUN}"),
            Err(m) => code = echec(1, format!("valeur {VALEUR_RUN} non retirée ({m})")),
        },
        Err(_) => println!("✓ aucune valeur {VALEUR_RUN} dans {CLE_RUN} (déjà retirée)"),
    }
    let fichier = etat::dossier().join("service.json");
    let decrit: Option<Value> = std::fs::read_to_string(&fichier).ok().and_then(|s| serde_json::from_str(&s).ok());
    let Some(decrit) = decrit else {
        if let Some(v) = sante(etat::port()) {
            let pid = v.get("pid").and_then(Value::as_u64).unwrap_or(0);
            return echec(
                1,
                format!(
                    "un service répond (pid {pid}) mais {} manque : rien n'est arrêté (taskkill /PID {pid})",
                    fichier.display()
                ),
            );
        }
        println!("✓ aucun service en marche");
        return code;
    };
    let pid = decrit.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
    let port =
        decrit.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or_else(etat::port);
    let Some(v) = sante(port) else {
        // Rien ne le confirme : aucun processus n'est arrêté à l'aveugle.
        println!(
            "✓ aucun service ne répond sur 127.0.0.1:{port} : rien à arrêter (s'il tourne encore sans répondre : taskkill /PID {pid})"
        );
        return code;
    };
    let repond = v.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
    if repond != pid || pid == 0 {
        return echec(1, format!(
            "le service qui répond sur 127.0.0.1:{port} (pid {repond}) n'est pas celui de service.json (pid {pid}) : rien n'est arrêté"
        ));
    }
    if let Err(m) = systeme::terminer(pid) {
        return echec(1, format!("service (pid {pid}) non arrêté ({m})"));
    }
    let fin = Instant::now() + Duration::from_secs(5);
    while sante(port).is_some() && Instant::now() < fin {
        std::thread::sleep(Duration::from_millis(200));
    }
    if sante(port).is_some() {
        return echec(1, format!("le service (pid {pid}) répond encore après 5 s"));
    }
    let _ = std::fs::remove_file(&fichier);
    println!("✓ service arrêté (pid {pid})");
    code
}

/// Ce qui touche au système : registre (reg.exe), démarrage détaché, arrêt par pid, session.
#[cfg(windows)]
mod systeme {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    /// `reg.exe` du système (jamais celui que le PATH trouverait d'abord).
    fn reg_exe() -> PathBuf {
        match std::env::var_os("SystemRoot") {
            Some(r) => PathBuf::from(r).join("System32").join("reg.exe"),
            None => PathBuf::from("reg.exe"),
        }
    }

    /// Lance `reg.exe` ; rend sa sortie, ou son message d'erreur.
    pub fn reg(args: &[&str]) -> Result<String, String> {
        let s = Command::new(reg_exe())
            .args(args)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("reg.exe : {e}"))?;
        if s.status.success() {
            Ok(String::from_utf8_lossy(&s.stdout).trim().to_string())
        } else {
            let m = String::from_utf8_lossy(&s.stderr).trim().to_string();
            Err(if m.is_empty() { format!("reg.exe : code {:?}", s.status.code()) } else { m })
        }
    }

    /// `ecran service --detache`, sans console ni fenêtre, détaché de cette commande.
    pub fn demarrer_service(exe: &Path) -> Result<Child, String> {
        Command::new(exe)
            .args(["service", "--detache"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| e.to_string())
    }

    /// Arrête un processus par son pid.
    pub fn terminer(pid: u32) -> Result<(), String> {
        // SAFETY : poignée ouverte, utilisée puis refermée ici ; aucun pointeur n'est conservé.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| e.message())?;
            let r = TerminateProcess(h, 1).map_err(|e| e.message());
            let _ = CloseHandle(h);
            r
        }
    }

    /// La commande tourne-t-elle dans la session 0 (SSH, service Windows : pas de bureau) ?
    pub fn session_zero() -> bool {
        let mut s = 0u32;
        // SAFETY : `s` est un u32 valide pour toute la durée de l'appel.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut s).is_ok() && s == 0 }
    }
}

/// Hors Windows : rien de tout cela n'existe (la commande ne sert que sous Windows ; l'analyse s'éprouve partout).
#[cfg(not(windows))]
mod systeme {
    use std::path::Path;
    use std::process::Child;

    const HORS: &str = "Windows seulement";

    pub fn reg(_args: &[&str]) -> Result<String, String> {
        Err(HORS.into())
    }
    pub fn demarrer_service(_exe: &Path) -> Result<Child, String> {
        Err(HORS.into())
    }
    pub fn terminer(_pid: u32) -> Result<(), String> {
        Err(HORS.into())
    }
    pub fn session_zero() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Result<Commande, String> {
        analyser(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    fn action(s: &[&str]) -> Action {
        match a(s) {
            Ok(Commande::Action(x)) => *x,
            autre => panic!("{s:?} → {autre:?}"),
        }
    }

    #[test]
    fn cliquer_les_trois_formes_et_les_options() {
        assert_eq!(action(&["cliquer", "e12"]).cible, Some(Cible::Ref { id: "e12".into() }));
        assert_eq!(action(&["cliquer", "1400", "900"]).cible, Some(Cible::Point { x: 1400, y: 900 }));
        // Écran à gauche du principal : coordonnées négatives.
        assert_eq!(action(&["cliquer", "-1200", "40"]).cible, Some(Cible::Point { x: -1200, y: 40 }));
        // `@"texte"` passé par cmd.exe arrive `@texte` ; passé sans shell, il garde ses guillemets.
        for mot in ["@Valider", "@\"Valider\""] {
            assert_eq!(
                action(&["cliquer", mot]).cible,
                Some(Cible::Texte { motif: "Valider".into(), n: None, zone: None })
            );
        }
        let x = action(&["cliquer", "@Nouveau passage", "--n", "2", "--zone", "0", "69", "2560", "80"]);
        assert_eq!(
            x.cible,
            Some(Cible::Texte {
                motif: "Nouveau passage".into(),
                n: Some(2),
                zone: Some(Zone { x: 0, y: 69, l: 2560, h: 80 })
            })
        );
        let x = action(&[
            "cliquer",
            "e3",
            "--double",
            "--lent",
            "--avec",
            "ctrl+shift",
            "--verifier",
            "Confirmation",
            "--json",
            "--delai",
            "4",
            "--dans",
            "Banc ecran",
        ]);
        assert_eq!(x.geste, Geste::Cliquer { bouton: Bouton::Gauche, nombre: 2 });
        assert!(x.options.lent && x.options.json);
        assert_eq!(x.options.avec, vec!["ctrl".to_string(), "shift".to_string()]);
        assert_eq!(x.options.verifier.as_deref(), Some("Confirmation"));
        assert_eq!(x.options.delai_max_s, Some(4.0));
        assert_eq!(x.options.dans.as_deref(), Some("Banc ecran"));
        assert_eq!(action(&["cliquer", "e1", "--triple"]).geste, Geste::Cliquer { bouton: Bouton::Gauche, nombre: 3 });
        assert_eq!(action(&["cliquer", "e1", "--droit"]).geste, Geste::Cliquer { bouton: Bouton::Droit, nombre: 1 });
        assert_eq!(action(&["cliquer", "e1", "--milieu"]).geste, Geste::Cliquer { bouton: Bouton::Milieu, nombre: 1 });
        // `--delai` plafonné à 120 s ; `--sans-capture` accepté sans effet.
        assert_eq!(action(&["cliquer", "e1", "--delai", "500"]).options.delai_max_s, Some(120.0));
        assert_eq!(action(&["cliquer", "e1", "--sans-capture"]).options, Options::default());
        assert_eq!(action(&["survoler", "e4", "--lent"]).geste, Geste::Survoler);
        assert_eq!(action(&["souris", "10", "20"]).geste, Geste::Survoler);
    }

    #[test]
    fn refus_avant_tout_appel() {
        for s in [
            vec!["cliquer"],
            vec!["cliquer", "e1", "--droit", "--milieu"],
            vec!["cliquer", "e1", "--double", "--triple"],
            vec!["cliquer", "e1", "--avec", "hyper"],
            vec!["cliquer", "e1", "--n", "2"],
            vec!["cliquer", "@OK", "--n", "0"],
            vec!["cliquer", "e1", "--option-inconnue"],
            vec!["cliquer", "e1", "--verifier", "--json"],
            vec!["cliquer", "e1", "e2"],
            vec!["cliquer", "--zone", "1", "2"],
            vec!["cliquer", "@OK", "--zone", "barre"],
            vec!["cliquer", "@OK", "--zone", "0", "0", "0", "10"],
            vec!["cliquer", "e1", "--voir"],
            vec!["cliquer", "e1", "--attendre", "2"],
            vec!["cliquer", "10", "20", "--img"],
            vec!["cliquer", "e1", "--delai", "0"],
            vec!["cliquer", "e1", "--delai", "vite"],
            // Formes anciennes de la v3 Linux : absentes ici.
            vec!["cliquer", "12"],
            vec!["cliquer", "t3"],
            vec!["cliquer", "id:e5"],
            vec!["taper"],
            vec!["taper", "x", "--stdin"],
            vec!["taper", "deux\nlignes"],
            vec!["taper", "x", "--secret"],
            vec!["taper", "--stdin", "--secret"],
            vec!["taper", "x", "--tab"],
            vec!["touche"],
            vec!["touche", "-x"],
            vec!["remplir", "e1"],
            vec!["remplir", "e1", "a", "b"],
            vec!["remplir", "e1", "--secret", "valeur"],
            vec!["remplir", "e1", "--secret"],
            vec!["remplir", "e1", "deux\nlignes"],
            vec!["remplir", "e1", "--vider", "x"],
            vec!["remplir", "e1", "--vider", "--ajouter"],
            vec!["vider", "e1", "x"],
            vec!["cocher"],
            vec!["cocher", "e1", "e2"],
            vec!["choisir", "e1"],
            vec!["regler", "e1", "fort"],
            vec!["defiler", "travers"],
            vec!["defiler", "bas", "99"],
            vec!["defiler", "bas", "5", "x"],
            vec!["glisser", "e1"],
            vec!["glisser", "e1", "e2", "e3"],
            vec!["montrer"],
        ] {
            assert!(a(&s).is_err(), "{s:?} devrait être refusé : {:?}", a(&s));
        }
        let e = a(&["remplir", "e1", "--secret", "motdepasse-a-ne-pas-montrer"]).expect_err("secret en argument");
        assert!(e.contains("--stdin") && !e.contains("motdepasse"), "{e}");
        let e = a(&["remplir", "e1", &"x".repeat(2001)]).expect_err("trop long");
        assert!(e.starts_with("valeur de 2001 caractères"), "{e}");
    }

    #[test]
    fn taper_touche_remplir() {
        let x = action(&["taper", "bonjour", "toi", "--dans", "Bloc-notes", "--entree"]);
        assert_eq!(x.geste, Geste::Taper { texte: Saisie::Texte("bonjour toi".into()) });
        assert_eq!(x.options.dans.as_deref(), Some("Bloc-notes"));
        assert_eq!(x.options.puis.as_deref(), Some("Return"));
        assert_eq!(x.cible, None);
        let x = action(&["taper", "--stdin", "--coller", "--secret", "--dans", "@Message"]);
        assert_eq!(x.geste, Geste::Taper { texte: Saisie::Stdin });
        assert!(x.options.coller && x.options.secret);
        assert_eq!(x.cible, Some(Cible::Texte { motif: "Message".into(), n: None, zone: None }));
        assert!(action(&["taper", "a", "--multiligne"]).options.multiligne);
        let x = action(&["touche", "ctrl+a", "Return", "--dans", "Banc"]);
        assert_eq!(x.geste, Geste::Touche { combos: vec!["ctrl+a".into(), "Return".into()] });
        let x = action(&["remplir", "@Nom", "FOURNIER éàç", "--tab", "--lent"]);
        assert_eq!(
            x.geste,
            Geste::Remplir {
                valeur: Saisie::Texte("FOURNIER éàç".into()),
                secret: false,
                mode: ModeRemplir::Remplacer,
                multiligne: false
            }
        );
        assert_eq!(x.options.puis.as_deref(), Some("Tab"));
        let x = action(&["remplir", "e14", "--stdin", "--secret"]);
        assert!(x.geste.secret());
        assert_eq!(x.geste.saisie(), Some(&Saisie::Stdin));
        assert_eq!(action(&["vider", "e14"]).geste.verbe(), "vider");
        assert_eq!(action(&["remplir", "e14", "--vider"]).geste.verbe(), "vider");
        let x = action(&["remplir", "e14", " suite", "--ajouter"]);
        assert!(matches!(x.geste, Geste::Remplir { mode: ModeRemplir::Ajouter, .. }));
        let x = action(&["remplir", "e2", "l1\nl2", "--multiligne"]);
        assert!(matches!(x.geste, Geste::Remplir { multiligne: true, .. }));
    }

    #[test]
    fn cases_listes_curseurs_defiler_glisser() {
        assert_eq!(action(&["cocher", "@Accepter"]).geste, Geste::Cocher);
        assert_eq!(action(&["decocher", "e2", "--lent"]).geste, Geste::Decocher);
        assert_eq!(action(&["montrer", "e9"]).geste, Geste::Montrer);
        assert_eq!(action(&["choisir", "@Pays", "Belgique"]).geste, Geste::Choisir { option: "Belgique".into() });
        assert_eq!(action(&["regler", "@Volume", "7,5"]).geste, Geste::Regler { valeur: 7.5 });
        let x = action(&["defiler", "bas", "15", "--a", "2090", "800"]);
        assert_eq!(x.geste, Geste::Defiler { sens: Sens::Bas, quantite: 15 });
        assert_eq!(x.cible, Some(Cible::Point { x: 2090, y: 800 }));
        assert_eq!(action(&["defiler"]).geste, Geste::Defiler { sens: Sens::Bas, quantite: 5 });
        assert_eq!(action(&["defiler", "haut", "--a", "e4"]).cible, Some(Cible::Ref { id: "e4".into() }));
        let x = action(&["glisser", "e50", "300", "900"]);
        assert_eq!(x.geste, Geste::Glisser { vers: Cible::Point { x: 300, y: 900 } });
        assert_eq!(x.cible, Some(Cible::Ref { id: "e50".into() }));
        let x = action(&["glisser", "10", "20", "e51"]);
        assert_eq!(x.cible, Some(Cible::Point { x: 10, y: 20 }));
    }

    #[test]
    fn lectures_poste_et_divers() {
        let Ok(Commande::Regard(r)) =
            a(&["regard", "--lignes", "120", "--sans-memoire", "--fenetre", "Banc ecran", "--tout"])
        else {
            panic!("regard")
        };
        assert_eq!(
            (r.lignes, r.sans_memoire, r.tout, r.fenetre.as_deref(), r.max),
            (Some(120), true, true, Some("Banc ecran"), 60.0)
        );
        let Ok(Commande::Regard(r)) = a(&["regard", "--attendre", "clics=1", "--max", "20"]) else {
            panic!("attendre")
        };
        assert_eq!((r.attendre.as_deref(), r.max), (Some("clics=1"), 20.0));
        for s in [
            vec!["regard", "--lignes", "5"],
            vec!["regard", "--inconnue"],
            vec!["regard", "--fenetre"],
            vec!["regard", "--max", "601"],
            vec!["regard", "--attendre", "a", "--disparu", "b"],
        ] {
            assert!(a(&s).is_err(), "{s:?}");
        }
        assert_eq!(a(&["attendre", "2,5"]), Ok(Commande::Attendre(Attente::Pause(2.5))));
        assert_eq!(a(&["attendre"]), Ok(Commande::Attendre(Attente::Pause(1.0))));
        assert_eq!(
            a(&["attendre", "--disparu", "Chargement", "--max", "30", "--fenetre", "Banc"]),
            Ok(Commande::Attendre(Attente::Texte {
                texte: "Chargement".into(),
                disparu: true,
                max: 30.0,
                fenetre: Some("Banc".into())
            }))
        );
        for s in [
            vec!["attendre", "61"],
            vec!["attendre", "--max", "5"],
            vec!["attendre", "5", "--texte", "x"],
            vec!["attendre", "--texte", "x", "--disparu", "y"],
            vec!["attendre", "--zone", "1", "2", "3", "4"],
        ] {
            assert!(a(&s).is_err(), "{s:?}");
        }
        assert_eq!(a(&["lire", "e42"]), Ok(Commande::Lire { id: "e42".into() }));
        assert_eq!(
            a(&["lire", "--zone", "1", "2", "30", "40"]),
            Ok(Commande::Image(Image::Texte { zone: Some(Boite { x: 1, y: 2, w: 30, h: 40 }), fenetre_active: false }))
        );
        assert!(a(&["lire", "t3"]).is_err());
        assert_eq!(a(&["fenetres", "--x"]), Ok(Commande::Fenetres));
        assert_eq!(
            a(&["fenetre", "Sans", "titre", "--dans", "Bloc-notes"]),
            Ok(Commande::Fenetre { motif: "Sans titre".into(), dans: Some("Bloc-notes".into()) })
        );
        assert!(a(&["fenetre"]).is_err());
        assert_eq!(
            a(&["champs", "--fenetre", "Banc", "--json"]),
            Ok(Commande::Champs { fenetre: Some("Banc".into()), tout: false, json: true })
        );
        assert!(a(&["champs", "--inconnue"]).is_err());
        assert_eq!(
            a(&["lancer", "powershell", "-NoProfile", "-File", "C:\\banc\\banc.ps1"]),
            Ok(Commande::Lancer {
                programme: "powershell".into(),
                args: vec!["-NoProfile".into(), "-File".into(), "C:\\banc\\banc.ps1".into()]
            })
        );
        assert!(a(&["lancer"]).is_err());
        assert_eq!(a(&["prendre"]), Ok(Commande::Prendre { nom: None }));
        assert_eq!(a(&["prendre", "codex"]), Ok(Commande::Prendre { nom: Some("codex".into()) }));
        assert!(a(&["prendre", "--bureau"]).is_err());
        assert_eq!(a(&["rendre", "x"]), Ok(Commande::Rendre));
        assert_eq!(a(&["stop"]), Ok(Commande::Stop { forcer: false }));
        assert_eq!(a(&["stop", "--forcer"]), Ok(Commande::Stop { forcer: true }));
        assert!(a(&["stop", "--x"]).is_err());
        assert_eq!(
            a(&["reprendre", "--raison", "accord donné"]),
            Ok(Commande::Reprendre { raison: "accord donné".into() })
        );
        assert_eq!(a(&["reprendre"]), Ok(Commande::Reprendre { raison: String::new() }));
        assert!(a(&["reprendre", "--raison"]).is_err());
        assert_eq!(a(&["journal"]), Ok(Commande::Journal { n: 20 }));
        assert_eq!(a(&["journal", "200"]), Ok(Commande::Journal { n: 200 }));
        for s in [vec!["journal", "0"], vec!["journal", "1001"], vec!["journal", "--stop"], vec!["journal", "1", "2"]] {
            assert!(a(&s).is_err(), "{s:?}");
        }
        assert_eq!(a(&["etat", "--x"]), Ok(Commande::Etat));
        assert_eq!(a(&[]), Ok(Commande::Aide(None)));
        assert_eq!(a(&["--help"]), Ok(Commande::Aide(None)));
        assert_eq!(a(&["aide", "cliquer"]), Ok(Commande::Aide(Some("cliquer".into()))));
        assert_eq!(a(&["--version"]), Ok(Commande::Version));
        assert_eq!(a(&["installer"]), Ok(Commande::Installer));
        assert_eq!(a(&["desinstaller"]), Ok(Commande::Desinstaller));
        assert!(a(&["installer", "--x"]).is_err());
        let e = a(&["inconnue"]).expect_err("commande inconnue");
        assert!(e.contains("commande inconnue : inconnue"), "{e}");
    }

    #[test]
    fn image_et_presse_papiers() {
        assert_eq!(a(&["voir"]), Ok(Commande::Image(Image::Voir { zone: None, fenetre_active: false, ocr: true })));
        assert_eq!(
            a(&["voir", "--fenetre-active", "--sans-ocr", "--sans-marques"]),
            Ok(Commande::Image(Image::Voir { zone: None, fenetre_active: true, ocr: false }))
        );
        assert_eq!(
            a(&["texte", "--zone", "10", "20", "300", "40"]),
            Ok(Commande::Image(Image::Texte {
                zone: Some(Boite { x: 10, y: 20, w: 300, h: 40 }),
                fenetre_active: false
            }))
        );
        assert_eq!(
            a(&["chercher", "Valider", "Annuler", "--fenetre-active"]),
            Ok(Commande::Image(Image::Chercher {
                motifs: vec!["Valider".into(), "Annuler".into()],
                zone: None,
                fenetre_active: true
            }))
        );
        for s in [
            vec!["chercher"],
            vec!["voir", "--zone", "1", "2", "3", "4", "--fenetre-active"],
            vec!["voir", "--tout"],
            vec!["voir", "mot"],
            vec!["texte", "--sans-ocr"],
            vec!["voir", "--zone", "1", "2", "3"],
        ] {
            assert!(a(&s).is_err(), "{s:?}");
        }
        assert_eq!(a(&["presse-papiers"]), Ok(Commande::PressePapiers { vider: false }));
        assert_eq!(a(&["presse-papiers", "--vider"]), Ok(Commande::PressePapiers { vider: true }));
        assert!(a(&["presse-papiers", "x"]).is_err());
        assert_eq!(a(&["copier"]), Ok(Commande::Copier { source: Source::Selection, dans: None }));
        assert_eq!(
            a(&["copier", "--dans", "Bloc-notes"]),
            Ok(Commande::Copier { source: Source::Selection, dans: Some("Bloc-notes".into()) })
        );
        assert_eq!(a(&["copier", "--stdin"]), Ok(Commande::Copier { source: Source::Stdin, dans: None }));
        assert!(a(&["copier", "--texte", "a", "--stdin"]).is_err());
        assert!(a(&["copier", "--texte", "a", "--dans", "X"]).is_err());
        assert_eq!(a(&["coller", "--json"]), Ok(Commande::Coller { dans: None, json: true }));
        assert!(a(&["coller", "texte"]).is_err());
    }

    #[test]
    fn saisies_jamais_citees_et_stdin_resolu() {
        assert_eq!(valeur_remplir("DUPONT\r\n".into(), false, true), Ok("DUPONT".into()));
        assert_eq!(valeur_remplir("\u{feff}DUPONT\n".into(), false, true), Ok("DUPONT".into()));
        assert_eq!(valeur_remplir("a\r\nb\r\n".into(), true, true), Ok("a\nb".into()));
        let e = valeur_remplir("ligne-un\nligne-deux".into(), false, true).expect_err("saut de ligne");
        assert!(!e.contains("ligne-un"), "{e}");
        assert_eq!(valeur_taper("123456\r\n".into(), true, false, false), Ok("123456".into()));
        let e = valeur_taper("code-1\ncode-2".into(), true, false, false).expect_err("saut de ligne");
        assert!(e.contains("Entrée") && !e.contains("code-1"), "{e}");
        assert!(valeur_taper("a\n".into(), false, false, false).is_err(), "en argument : aucun ôté");
        assert_eq!(valeur_taper("l1\nl2\n".into(), true, false, true), Ok("l1\nl2".into()));
        assert_eq!(valeur_taper("a\r\nb".into(), false, true, false), Ok("a\nb".into()));
        // --stdin : lu seulement si le geste le demande, jamais cité.
        let r = requete(action(&["remplir", "@Secret", "--stdin", "--secret"]), "e2e".into(), || {
            Ok("MotDePasse-Essai-42\r\n".into())
        })
        .expect("requête");
        assert_eq!(r.geste.saisie(), Some(&Saisie::Texte("MotDePasse-Essai-42".into())));
        assert_eq!(r.lecteur, "e2e");
        assert!(!format!("{:?}", r.geste).contains("MotDePasse"));
        let e =
            requete(action(&["remplir", "@Secret", "--stdin", "--secret"]), "e2e".into(), || Ok("a\nb-secret".into()))
                .expect_err("saut de ligne");
        assert!(!e.contains("secret"), "{e}");
        let r = requete(action(&["cliquer", "e1"]), "x".into(), || panic!("stdin lu sans --stdin")).expect("cliquer");
        assert_eq!(r.cible, Some(Cible::Ref { id: "e1".into() }));
        assert!(requete(action(&["taper", "--stdin"]), "x".into(), || Ok("\n".into())).is_err(), "rien à taper");
        // L'échéance de lecture : délai de l'action + 5 s.
        assert_eq!(echeance_action(&Options::default()), Duration::from_secs(20));
        let o = Options { delai_max_s: Some(4.0), ..Default::default() };
        assert_eq!(echeance_action(&o), Duration::from_secs(9));
    }

    #[test]
    fn agent_courant_selon_l_environnement() {
        let env = |paires: &'static [(&'static str, &'static str)]| {
            move |k: &str| paires.iter().find(|(c, _)| *c == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(agent_depuis(env(&[("PILOTE_AGENT", " codex "), ("CLAUDECODE", "1")])), "codex");
        assert_eq!(agent_depuis(env(&[("PILOTE_AGENT", "  "), ("CLAUDECODE", "1")])), "claude");
        assert_eq!(agent_depuis(env(&[("CLAUDECODE", "")])), "claude");
        assert_eq!(agent_depuis(env(&[])), "inconnu");
    }

    #[test]
    fn http_minimal() {
        let r = lire_reponse(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").expect("simple");
        assert_eq!(r, ReponseHttp { code: 200, corps: b"{}".to_vec() });
        let r = lire_reponse(
            b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        )
        .expect("chunked");
        assert_eq!(r, ReponseHttp { code: 404, corps: b"abcde".to_vec() });
        assert!(lire_reponse(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n{}").is_err(), "tronqué");
        assert!(lire_reponse(b"pas du http").is_err());
        let brut = String::from_utf8(requete_http("POST", "/agir", 8793, Some("abc"), b"{}")).expect("utf8");
        assert!(brut.starts_with("POST /agir HTTP/1.1\r\nHost: 127.0.0.1:8793\r\n"), "{brut}");
        for l in [
            "X-Ecran-Jeton: abc\r\n",
            "Content-Length: 2\r\n",
            "Connection: close\r\n",
            "Content-Type: application/json\r\n",
        ] {
            assert!(brut.contains(l), "{l}");
        }
        assert!(!brut.to_lowercase().contains("origin:"));
        assert!(brut.ends_with("\r\n\r\n{}"));
        let sans = String::from_utf8(requete_http("GET", "/sante", 1, None, b"")).expect("utf8");
        assert!(!sans.contains("X-Ecran-Jeton") && sans.contains("Content-Length: 0\r\n"));
        assert_eq!(
            chemin_avec(
                "/regard",
                &[("lecteur", Some("claude".into())), ("tout", None), ("fenetre", Some("Témoin 95 & co".into()))]
            ),
            "/regard?lecteur=claude&fenetre=T%C3%A9moin%2095%20%26%20co"
        );
        assert_eq!(chemin_avec("/fenetres", &[("x", None)]), "/fenetres");
    }

    /// Un faux service sur 127.0.0.1 : l'en-tête du jeton part, la réponse est lue sans attendre la fermeture ;
    /// un port fermé = « service arrêté », rien n'est parti.
    #[test]
    fn appel_local_et_service_arrete() {
        let ecoute = std::net::TcpListener::bind("127.0.0.1:0").expect("écoute");
        let port = ecoute.local_addr().expect("adresse").port();
        let fil = std::thread::spawn(move || {
            let (mut c, _) = ecoute.accept().expect("accept");
            let mut lu = Vec::new();
            let mut t = [0u8; 4096];
            while !lu.ends_with(b"{\"lecteur\":\"e2e\"}") {
                let n = c.read(&mut t).expect("lecture");
                assert!(n > 0, "requête incomplète");
                lu.extend_from_slice(&t[..n]);
            }
            let req = String::from_utf8_lossy(&lu).into_owned();
            c.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 29\r\n\r\n{\"code\":0,\"message\":\"rendu\"}\n")
                .expect("réponse");
            // La connexion reste ouverte : le client doit s'arrêter à la longueur annoncée.
            std::thread::sleep(Duration::from_millis(600));
            req
        });
        let l = Liaison { port, jeton: Some("0123abcd".into()) };
        let t0 = Instant::now();
        let r = l.poster("/rendre", &json!({"lecteur": "e2e"}), Duration::from_secs(5)).expect("réponse");
        assert!(t0.elapsed() < Duration::from_millis(500), "lu sans attendre la fermeture");
        assert_eq!(r.code, 200);
        let rep: ReponseService = serde_json::from_slice(&r.corps).expect("reponse");
        assert_eq!((rep.code, rep.message.as_str()), (0, "rendu"));
        let req = fil.join().expect("fil");
        assert!(req.contains("X-Ecran-Jeton: 0123abcd\r\n") && req.ends_with("{\"lecteur\":\"e2e\"}"), "{req}");
        // Port fermé : arrêté, rien n'est parti, le message est celui du contrat.
        let ferme = std::net::TcpListener::bind("127.0.0.1:0").expect("écoute").local_addr().expect("adresse").port();
        let l = Liaison { port: ferme, jeton: Some("x".into()) };
        let e = l.obtenir("/regard", Duration::from_secs(1)).expect_err("fermé");
        assert_eq!(e, ErreurAppel::Arrete);
        assert!(e.rien_parti());
        assert_eq!(ErreurAppel::Arrete.message(etat::PORT_DEFAUT), ARRETE);
        // Sans jeton et sans service : « arrêté » d'abord (le plus utile à dire).
        let l = Liaison { port: ferme, jeton: None };
        assert_eq!(l.obtenir("/etat", Duration::from_secs(1)), Err(ErreurAppel::Arrete));
        assert!(!ErreurAppel::SansReponse("x".into()).rien_parti());
    }

    #[test]
    fn enveloppes_et_reponses() {
        let e = enveloppe_de("cliquer", Err(ErreurAppel::Arrete), etat::PORT_DEFAUT);
        assert_eq!((e.code_sortie, e.livraison), (Code::Usage, Livraison::NonEnvoye));
        assert!(forme::texte(&e).starts_with("✗ service arrêté"));
        let e = enveloppe_de("cliquer", Err(ErreurAppel::SansReponse("coupé".into())), 1);
        assert_eq!((e.code_sortie, e.livraison), (Code::Introuvable, Livraison::PeutEtreEnvoye));
        assert!(!e.rejouable() && forme::texte(&e).contains("⚠ peut-être parti"));
        let e = enveloppe_de("cliquer", Ok(ReponseHttp { code: 422, corps: b"corps illisible".to_vec() }), 1);
        assert_eq!((e.code_sortie, e.livraison), (Code::Usage, Livraison::NonEnvoye));
        let e = enveloppe_de("cliquer", Ok(ReponseHttp { code: 500, corps: vec![] }), 1);
        assert_eq!(e.livraison, Livraison::PeutEtreEnvoye);
        let corps = r#"{"ok":true,"geste":"cliquer","resume":"cliqué « Valider » (e3)","livraison":"envoye","effet":"verifie","code_sortie":0}"#;
        let e = enveloppe_de("cliquer", Ok(ReponseHttp { code: 200, corps: corps.as_bytes().to_vec() }), 1);
        assert_eq!(e.code_sortie, Code::Succes, "{e:?}");
        assert!(forme::texte(&e).starts_with("✓ cliqué « Valider » (e3)"));
        assert_eq!(avec_signe(Code::Succes, "écran réservé par « claude »"), "✓ écran réservé par « claude »");
        assert_eq!(avec_signe(Code::Reserve, "l'écran est à « codex »"), "⛔ l'écran est à « codex »");
        assert_eq!(avec_signe(Code::Stop, "⛔ ARRÊTÉ"), "⛔ ARRÊTÉ");
        assert_eq!(avec_signe(Code::Usage, "cadre absent\n"), "✗ cadre absent");
    }

    #[test]
    fn sorties_de_l_image() {
        let v: VueRecue = serde_json::from_value(json!({
            "png": "C:\\Users\\u\\AppData\\Local\\pilote-ecran\\ecran.png",
            "origine": {"x": 100, "y": 50, "w": 400, "h": 300},
            "lignes": [{"id": "t1", "texte": "Valider", "boite": {"x": 120, "y": 300, "w": 60, "h": 14}, "mots": []},
                       {"texte": "clics=1", "boite": {"x": 200, "y": 300, "w": 50, "h": 14}}]
        }))
        .expect("vue");
        let s = sortie_voir(&v, true);
        let l: Vec<&str> = s.lines().collect();
        assert_eq!(
            l[0],
            "Image : C:\\Users\\u\\AppData\\Local\\pilote-ecran\\ecran.png (400×300, origine 100,50, échelle 1) → écran = origine + point de l'image"
        );
        assert!(l[1].starts_with("Texte lu sur la capture (OCR) — 2 ligne(s)"));
        assert_eq!(l[2], "   t1  « Valider »  centre 150,307  60×14");
        assert_eq!(l[3], "   t2  « clics=1 »  centre 225,307  50×14");
        assert!(sortie_voir(&v, false).ends_with("Texte lu : non demandé (--sans-ocr)"));
        assert!(sortie_texte(&v).starts_with("Texte lu (zone 400×300 à 100,50) — 2 ligne(s)\n   t1"));
        let r: RechercheRecue =
            serde_json::from_value(json!({"origine": {"x": 0, "y": 0, "w": 1, "h": 1}, "resultats": {
                "Valider": [{"texte": "Valider", "boite": {"x": 120, "y": 300, "w": 60, "h": 14}, "mots": []}],
                "Absent": []
            }}))
            .expect("recherche");
        let (s, manque) = sortie_chercher(&r, &["Valider".into(), "Absent".into()]);
        assert_eq!(manque, 1);
        assert_eq!(
            s,
            "« Valider » : 1 occurrence(s)\n  @1  « Valider »  centre 150,307  boîte 120,300 60×14\n« Absent » : INTROUVABLE à l'écran"
        );
    }

    #[test]
    fn aide_de_chaque_commande() {
        for c in [
            "regard",
            "cliquer",
            "survoler",
            "souris",
            "taper",
            "touche",
            "remplir",
            "vider",
            "cocher",
            "decocher",
            "choisir",
            "regler",
            "defiler",
            "glisser",
            "montrer",
            "lire",
            "attendre",
            "champs",
            "fenetres",
            "fenetre",
            "lancer",
            "prendre",
            "rendre",
            "stop",
            "reprendre",
            "etat",
            "journal",
            "voir",
            "texte",
            "chercher",
            "copier",
            "coller",
            "presse-papiers",
            "installer",
            "desinstaller",
            "service",
            "aide",
        ] {
            let t = aide_de(c).unwrap_or_else(|e| panic!("{e}"));
            let attendu = if c == "souris" { "survoler" } else { c };
            assert!(t.starts_with(&format!("ecran {attendu}")), "{t}");
            for ancienne in ["tN", "id:", "--img", "--voir"] {
                assert!(!t.contains(ancienne), "{c} enseigne « {ancienne} »");
            }
        }
        assert!(aide_de("cliquer").expect("cliquer").contains("--dans"), "options communes");
        assert!(!aide_de("regard").expect("regard").contains("--verifier"));
        assert!(aide_de("cliqer").expect_err("faute").contains("commande inconnue « cliqer »"));
        // Le mode d'emploi n'a que des lignes courtes (lisibles dans une console de 120 colonnes).
        assert!(AIDE.lines().all(|l| l.chars().count() <= 118), "ligne trop longue dans AIDE");
    }

    #[test]
    fn valeur_de_la_cle_run() {
        assert_eq!(
            ligne_run(r"C:\Program Files\ecran\ecran.exe"),
            r#""C:\Program Files\ecran\ecran.exe" service --detache"#
        );
    }
}
