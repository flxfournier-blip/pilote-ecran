//! L'analyse des arguments, compatible avec le contrat `docs/conception/cartes/05-contrat-de-compatibilite.md`
//! § 5.1 et § 5.2 : sous-commandes, options, cibles `eN`, `@"texte"`, `X Y`, et les formes anciennes `N`, `tN`, `id:…`.
//!
//! Elle ne décide de rien et ne lit jamais l'entrée standard : elle traduit une ligne en [`Commande`]. Toute option
//! inconnue, valeur illisible ou combinaison refusée par l'ancien outil donne `Err` : la commande confie alors la
//! ligne TELLE QUELLE à l'ancien outil, qui répond comme avant (`portees.rs`) — sauf pour un verbe que l'ancien
//! outil ne connaît pas (`survoler`, `vider`) : refus propre.

use ecran_commun::{Bouton, Cible, Geste, ModeRemplir, Options, Saisie, Sens, Zone, ZoneEcran};

/// Options reconnues qui ne changent pas le geste mais l'ancien comportement (elles décident de la délégation).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compat {
    /// `--img` : coordonnées dans l'image de la dernière `voir` (état implicite de l'ancien outil).
    pub img: bool,
    /// `--voir` : capture après l'action.
    pub voir: bool,
    /// `--attendre S` (0 à 30) : attente puis verdict par capture.
    pub attendre: Option<f64>,
    /// `--sans-capture` : sans objet dans la v3 (rien n'est capturé par défaut), accepté.
    pub sans_capture: bool,
    /// `--profil` : l'ancien outil affichait ses durées sur stderr ; accepté, sans effet (`--json` donne `duree_ms`).
    pub profil: bool,
}

/// Un verbe d'action traduit (→ `POST /agir`).
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    /// La sous-commande telle que tapée (`souris` reste `souris` même si le geste est `Survoler`).
    pub sous_commande: String,
    pub geste: Geste,
    pub cible: Option<Cible>,
    pub options: Options,
    pub compat: Compat,
}

/// `ecran regard …` (contrat § 5.1 n° 12).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Regard {
    pub fenetre: Option<String>,
    pub element: Option<String>,
    pub lignes: Option<u32>,
    pub lecteur: Option<String>,
    pub tout: bool,
    pub sans_memoire: bool,
    pub json: bool,
    pub oeil: bool,
    pub attendre: Option<String>,
    pub disparu: Option<String>,
    /// `--max S` (1 à 3 600, défaut 60).
    pub max: f64,
    /// `--pas MS` : accepté (50 à 5 000) ; sans effet, l'attente suit le flux de deltas.
    pub pas_ms: Option<u32>,
    /// `--zone barre|dock` (nouveau) : les éléments de la barre du haut ou du dock, pour les viser exprès.
    pub zone: Option<ZoneEcran>,
}

/// `ecran attendre S | --texte "…" | --disparu "…" | --stable S [--max S] [--pas MS]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attente {
    /// Simple pause (0 à 60 s).
    pub duree: Option<f64>,
    pub texte: Option<String>,
    pub disparu: Option<String>,
    pub stable: Option<f64>,
    /// `--max S` (1 à 600, défaut 60).
    pub max: f64,
}

/// Une ligne de commande analysée.
#[derive(Clone, Debug, PartialEq)]
pub enum Commande {
    Action(Action),
    Regard(Regard),
    /// `lire eN` : le texte complet d'une référence, par le service (`GET /texte`).
    Lire {
        id: String,
    },
    /// Une lecture par IMAGE (`voir`, `texte`, `chercher`, `diff`, `decrire`, `captcha`, `lire` hors `eN`,
    /// `attendre` sur des pixels) : les arguments partent tels quels au service, qui les analyse comme l'ancien
    /// outil (`POST /image/<sous-commande>`).
    Image {
        commande: String,
        args: Vec<String>,
    },
    Champs {
        fenetre: Option<String>,
        tout: bool,
        json: bool,
    },
    Fenetres,
    /// `fenetre MOTIF | 0xID` ; `--dans "Titre"` (nouveau) : seule levée de la règle des fenêtres de l'utilisateur.
    Fenetre {
        motif: String,
        dans: Option<String>,
    },
    /// `fenetre MOTIF | 0xID --deplacer DX DY` : activer, puis déplacer de (DX, DY) pixels (finitions).
    FenetreDeplacer {
        motif: String,
        dx: i32,
        dy: i32,
    },
    /// `lancer CMD [ARGS…]` : arguments transmis TELS QUELS ; `--sans-agrandir` (avant CMD) laisse la fenêtre telle.
    Lancer {
        args: Vec<String>,
        agrandir: bool,
    },
    Selection,
    Attendre(Attente),
    /// `veille …` : ses arguments tels quels (analysés par `veille.rs`, qui rend lui-même les refus de l'ancien outil).
    Veille(Vec<String>),
    /// `etat` : la ligne d'ecran v3, puis l'état du poste au format de l'ancien outil (`poste.rs`).
    Etat,
    /// `prendre [NOM]`, `rendre`, `stop [--forcer]`, `reprendre [--raison "…"]` (`poste.rs`).
    Poste(crate::poste::Demande),
    /// `ecran` seul, `ecran aide` : le mode d'emploi d'ecran v3 (une page, comme le README).
    Aide,
    /// Un verbe du navigateur de l'agent (`navigateur`, `aller`, `onglets`…, `attendre --url`) → `POST /navigateur`
    /// (en boîte : la demande porte toutes les options d'`ecran api`).
    Navigateur(Box<crate::navigateur::Demande>),
    /// `ecran aide COMMANDE` : l'usage d'une commande (finitions).
    AideDe {
        commande: String,
    },
    /// `ecran journal [N] [--stop]` : les arguments tels quels, jugés à l'exécution (messages de l'ancien outil).
    Journal {
        args: Vec<String>,
    },
    /// `ecran presse-papiers [--vider]`.
    PressePapiers {
        vider: bool,
    },
    /// `ecran copier [--dans "Titre"]` (ctrl+c puis lecture) · `ecran copier --texte "…" | --stdin`.
    Copier {
        source: crate::finitions::presse::Source,
        dans: Option<String>,
    },
    /// `ecran coller [--dans "Titre"]` : ctrl+v du presse-papiers actuel.
    Coller {
        dans: Option<String>,
        json: bool,
    },
}

/// Les sous-commandes d'action que cette analyse traduit en geste.
pub const VERBES: &[&str] = &[
    "cliquer", "survoler", "souris", "taper", "touche", "remplir", "vider", "cocher", "decocher",
    "choisir", "regler", "defiler", "glisser", "montrer",
];

const MODIFICATEURS: &[&str] = &["ctrl", "shift", "alt", "super"];

/// `remplir` : 2 000 caractères au plus (`ecran.py:MAX_REMPLIR`).
pub const MAX_REMPLIR: usize = 2000;

fn reel(v: &str, quoi: &str) -> Result<f64, String> {
    v.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|x| x.is_finite())
        .ok_or_else(|| format!("{quoi} : nombre attendu, pas « {v} »"))
}

/// Un entier borné, comme `ecran.py:entier` (les bornes de l'ancien outil font partie du contrat).
fn entier_borne(v: &str, quoi: &str, mini: i64, maxi: i64) -> Result<i64, String> {
    let n = v
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("{quoi} : un entier est attendu, reçu « {v} »"))?;
    if n < mini {
        return Err(format!("{quoi} : minimum {mini}, reçu {n}"));
    }
    if n > maxi {
        return Err(format!("{quoi} : maximum {maxi}, reçu {n}"));
    }
    Ok(n)
}

fn entier(v: &str, quoi: &str) -> Result<i32, String> {
    v.trim()
        .parse::<i32>()
        .map_err(|_| format!("{quoi} : entier attendu, pas « {v} »"))
}

/// `X Y` (deux entiers) ou une cible d'un mot ; rend la cible et le nombre de mots lus.
pub fn cible_depuis(mots: &[String]) -> Result<(Cible, usize), String> {
    if mots.len() >= 2 {
        if let (Ok(x), Ok(y)) = (mots[0].trim().parse::<i32>(), mots[1].trim().parse::<i32>()) {
            return Ok((Cible::Point { x, y }, 2));
        }
    }
    let Some(m) = mots.first() else {
        return Err("cible manquante (eN, @\"texte\" ou X Y)".into());
    };
    Cible::depuis_mot(m)
        .map(|c| (c, 1))
        .ok_or_else(|| format!("cible illisible : « {m} »"))
}

/// Une cible d'un seul mot (`eN`, `@texte`, formes anciennes), sans `X Y`.
fn cible_mot(mots: &[String]) -> Result<Cible, String> {
    match mots.first() {
        Some(m) => Cible::depuis_mot(m).ok_or_else(|| format!("cible illisible : « {m} »")),
        None => Err("cible manquante (eN ou @\"texte\")".into()),
    }
}

/// Analyse `ecran <sous-commande> [args…]` (`args` sans le nom du programme).
pub fn analyser(args: &[String]) -> Result<Commande, String> {
    let Some(nom) = args.first() else {
        return Ok(Commande::Aide);
    };
    let reste = &args[1..];
    match nom.as_str() {
        v if VERBES.contains(&v) => analyser_action(v, reste).map(Commande::Action),
        "regard" => analyser_regard(reste).map(Commande::Regard),
        "lire" => match reste {
            // `lire eN` : par les données (comme `ecran.py:cmd_lire`, qui ne regarde que le premier mot).
            [id, ..] if ecran_commun::cible::est_ref(id) => Ok(Commande::Lire { id: id.clone() }),
            // Numéro de `voir`, `tN`, `--zone`, `@"ancre"` : lectures par image.
            _ => Ok(image(nom, reste)),
        },
        // Les lectures par image (module image du service).
        "voir" | "texte" | "chercher" | "diff" | "decrire" | "captcha" => Ok(image(nom, reste)),
        "champs" => analyser_champs(reste),
        // L'ancien outil ignore tout argument de `fenetres` (`cmd_fenetres(_args)`).
        "fenetres" => Ok(Commande::Fenetres),
        "fenetre" => analyser_fenetre(reste),
        "lancer" => {
            let (agrandir, cmd) = match reste.first().map(String::as_str) {
                Some("--sans-agrandir") => (false, &reste[1..]),
                _ => (true, reste),
            };
            if cmd.is_empty() {
                return Err("usage : ecran lancer CMD [ARGS…]".into());
            }
            Ok(Commande::Lancer {
                args: cmd.to_vec(),
                agrandir,
            })
        }
        v if crate::navigateur::VERBES.contains(&v) => {
            crate::navigateur::analyser(v, reste).map(|d| Commande::Navigateur(Box::new(d)))
        }
        // `attendre --url | --chargement | --onglet` : un état du navigateur (les autres formes plus bas).
        "attendre" if crate::navigateur::attente_de_navigateur(reste) => {
            crate::navigateur::analyser("attendre", reste).map(|d| Commande::Navigateur(Box::new(d)))
        }
        "selection" if reste.is_empty() => Ok(Commande::Selection),
        "selection" => Err("selection : aucune option".into()),
        // Une attente sur une ZONE de pixels, ou plusieurs conditions à la fois : par l'image (capture, texte lu).
        "attendre" if attente_par_image(reste) => Ok(image(nom, reste)),
        "attendre" => analyser_attendre(reste).map(Commande::Attendre),
        "veille" => Ok(Commande::Veille(reste.to_vec())),
        "etat" => Ok(Commande::Etat),
        "prendre" | "rendre" | "stop" | "reprendre" => {
            Ok(Commande::Poste(crate::poste::analyser(nom, reste)))
        }
        "aide" | "-h" | "--help" => match reste {
            [] => Ok(Commande::Aide),
            [commande] => Ok(Commande::AideDe {
                commande: commande.clone(),
            }),
            _ => Err("usage : ecran aide [COMMANDE]".into()),
        },
        "journal" => Ok(Commande::Journal {
            args: reste.to_vec(),
        }),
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
                            "usage : ecran coller [--dans \"Titre\"] — « {autre} » en trop (pour coller un texte : `ecran taper --coller`)"
                        ))
                    }
                }
                i += 1;
            }
            Ok(Commande::Coller { dans, json })
        }
        // Sous-commande inconnue : refusée (plus aucune délégation à l'ancien outil).
        _ => Err("commande inconnue".into()),
    }
}

fn image(nom: &str, reste: &[String]) -> Commande {
    Commande::Image {
        commande: nom.to_string(),
        args: reste.to_vec(),
    }
}

/// `attendre --zone …`, ou plusieurs conditions à la fois (`--texte`, `--disparu`, `--stable`) : l'attente porte sur
/// des pixels (`ecran.py:cmd_attendre`), pas sur le flux de données du service.
fn attente_par_image(args: &[String]) -> bool {
    let conditions = ["--texte", "--disparu", "--stable"]
        .iter()
        .filter(|c| args.iter().any(|a| a == *c))
        .count();
    conditions >= 1 && (conditions > 1 || args.iter().any(|a| a == "--zone"))
}

/// La valeur d'une option (`ecran.py:extraire_option` : une valeur qui commence par `--` est refusée).
fn valeur<'a>(args: &'a [String], i: usize, opt: &str) -> Result<&'a String, String> {
    match args.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok(v),
        _ => Err(format!("{opt} attend une valeur")),
    }
}

/// Les mots d'une option à plusieurs valeurs : `--zone X Y L H` en consomme quatre.
fn valeurs<'a>(args: &'a [String], i: usize, n: usize, opt: &str) -> Result<&'a [String], String> {
    match args.get(i + 1..i + 1 + n) {
        Some(v) if v.iter().all(|x| !x.starts_with("--")) => Ok(v),
        _ => Err(format!("{opt} attend {n} valeur(s)")),
    }
}

/// `ecran copier [--dans "Titre"]` · `ecran copier --texte "…" | --stdin` (jamais un secret en argument : `--stdin`).
fn analyser_copier(args: &[String]) -> Result<Commande, String> {
    use crate::finitions::presse::Source;
    let (mut source, mut dans) = (Source::Selection, None);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--texte" => {
                if source != Source::Selection {
                    return Err("--texte et --stdin sont exclusifs".into());
                }
                source = Source::Texte(valeur(args, i, "--texte")?.clone());
                i += 1;
            }
            "--stdin" => {
                if source != Source::Selection {
                    return Err("--texte et --stdin sont exclusifs".into());
                }
                source = Source::Stdin;
            }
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

fn analyser_regard(args: &[String]) -> Result<Regard, String> {
    let mut r = Regard {
        max: 60.0,
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Comme `cmd_regard` : la valeur est le mot suivant, quel qu'il soit.
        let suivant = args.get(i + 1).cloned();
        match (a, suivant) {
            ("--fenetre", Some(v)) => r.fenetre = Some(v),
            ("--element", Some(v)) => r.element = Some(v),
            ("--lecteur", Some(v)) => r.lecteur = Some(v),
            ("--lignes", Some(v)) => r.lignes = Some(entier_borne(&v, "N", 10, 2000)? as u32),
            ("--attendre", Some(v)) => r.attendre = Some(v),
            ("--disparu", Some(v)) => r.disparu = Some(v),
            ("--max", Some(v)) => r.max = entier_borne(&v, "S", 1, 3600)? as f64,
            ("--pas", Some(v)) => r.pas_ms = Some(entier_borne(&v, "MS", 50, 5000)? as u32),
            ("--zone", Some(v)) => {
                r.zone = Some(
                    ZoneEcran::depuis_mot(&v)
                        .ok_or_else(|| format!("regard --zone : barre ou dock, pas « {v} »"))?,
                )
            }
            ("--tout", _) => {
                r.tout = true;
                i += 1;
                continue;
            }
            ("--sans-memoire", _) => {
                r.sans_memoire = true;
                i += 1;
                continue;
            }
            ("--json", _) => {
                r.json = true;
                i += 1;
                continue;
            }
            ("--oeil", _) => {
                r.oeil = true;
                i += 1;
                continue;
            }
            _ => return Err(format!("regard : option inconnue {a}")),
        }
        i += 2;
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
            x if x.starts_with("--") => return Err(format!("option inconnue pour `champs` : {x}")),
            // `options_valides` ignore les mots libres.
            _ => {}
        }
        i += 1;
    }
    Ok(Commande::Champs {
        fenetre,
        tout,
        json,
    })
}

fn analyser_fenetre(args: &[String]) -> Result<Commande, String> {
    // `--deplacer DX DY` (`ecran.py:cmd_fenetre`) : déplacement relatif, en pixels, après l'activation.
    if let Some(i) = args.iter().position(|a| a == "--deplacer") {
        let (Some(dx), Some(dy)) = (args.get(i + 1), args.get(i + 2)) else {
            return Err("--deplacer attend DX DY (pixels, relatifs)".into());
        };
        let dx = entier_borne(dx, "DX", -5000, 5000)? as i32;
        let dy = entier_borne(dy, "DY", -5000, 5000)? as i32;
        let motif = [&args[..i], &args[i + 3..]].concat().join(" ");
        if motif.trim().is_empty() {
            return Err("usage : ecran fenetre MOTIF | 0xID [--deplacer DX DY]".into());
        }
        return Ok(Commande::FenetreDeplacer { motif, dx, dy });
    }
    let mut mots = vec![];
    let mut dans = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--dans" {
            dans = Some(valeur(args, i, "--dans")?.clone());
            i += 2;
            continue;
        }
        mots.push(args[i].clone());
        i += 1;
    }
    // `ecran.py:cmd_fenetre` : le motif est la jonction des mots.
    let motif = mots.join(" ");
    if motif.trim().is_empty() {
        return Err("usage : ecran fenetre MOTIF | 0xID".into());
    }
    Ok(Commande::Fenetre { motif, dans })
}

fn analyser_attendre(args: &[String]) -> Result<Attente, String> {
    let mut a = Attente {
        max: 60.0,
        ..Default::default()
    };
    let (mut max, mut pas, mut libres) = (None, None, vec![]);
    let mut i = 0;
    while i < args.len() {
        let x = args[i].as_str();
        match x {
            "--texte" => a.texte = Some(valeur(args, i, x)?.clone()),
            "--disparu" => a.disparu = Some(valeur(args, i, x)?.clone()),
            "--stable" => {
                a.stable = Some(entier_borne(valeur(args, i, x)?, "--stable (s)", 1, 60)? as f64)
            }
            "--max" => max = Some(entier_borne(valeur(args, i, x)?, "--max (s)", 1, 600)? as f64),
            "--pas" => {
                pas = Some(entier_borne(
                    valeur(args, i, x)?,
                    "--pas (ms)",
                    200,
                    10_000,
                )?)
            }
            // `--zone` avec une condition part à l'image ([`attente_par_image`]) ; sans condition, c'est un refus.
            "--zone" => return Err("--zone/--max/--pas vont avec --texte, --disparu ou --stable".into()),
            y if y.starts_with("--") => {
                return Err(format!("option inconnue pour `attendre` : {y}"))
            }
            _ => {
                libres.push(args[i].clone());
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    let conditions = [a.texte.is_some(), a.disparu.is_some(), a.stable.is_some()]
        .iter()
        .filter(|c| **c)
        .count();
    if conditions == 0 {
        if max.is_some() || pas.is_some() {
            return Err("--zone/--max/--pas vont avec --texte, --disparu ou --stable".into());
        }
        a.duree = Some(match libres.first() {
            Some(s) => entier_borne(s, "durée (s)", 0, 60)? as f64,
            None => 1.0,
        });
        return Ok(a);
    }
    if !libres.is_empty() {
        return Err("durée ET condition : la durée maximale se donne par --max S".into());
    }
    if conditions > 1 {
        return Err("plusieurs conditions à la fois : non porté".into());
    }
    a.max = max.unwrap_or(60.0);
    Ok(a)
}

fn analyser_action(verbe: &str, args: &[String]) -> Result<Action, String> {
    let mut o = Options::default();
    let mut c = Compat::default();
    let mut mots: Vec<String> = vec![];
    let (mut n, mut zone): (Option<u32>, Option<Zone>) = (None, None);
    let (mut droit, mut milieu, mut double, mut triple) = (false, false, false, false);
    let (mut stdin, mut secret, mut vider, mut ajouter, mut multiligne) =
        (false, false, false, false, false);
    let mut dans_champ: Option<Cible> = None;
    let mut a_cible: Option<Cible> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut pris = 0;
        match (verbe, a) {
            // Communes aux actions (`ecran.py:options_action`) et nouvelles (`--json`, `--delai`).
            (_, "--json") => o.json = true,
            (_, "--sans-capture") => c.sans_capture = true,
            (_, "--profil") => c.profil = true,
            ("cliquer" | "taper" | "touche" | "defiler", "--voir") => c.voir = true,
            (_, "--delai") => {
                let v = reel(valeur(args, i, a)?, "--delai")?;
                if v <= 0.0 {
                    return Err("--delai doit être positif".into());
                }
                o.delai_max_s = Some(v);
                pris = 1;
            }
            ("cliquer" | "taper" | "touche" | "defiler", "--attendre") => {
                c.attendre =
                    Some(entier_borne(valeur(args, i, a)?, "--attendre (s)", 0, 30)? as f64);
                pris = 1;
            }
            (
                "cliquer" | "taper" | "touche" | "defiler" | "survoler" | "souris" | "glisser"
                | "cocher" | "decocher" | "choisir" | "regler" | "remplir" | "vider" | "montrer",
                "--verifier",
            ) => {
                o.verifier = Some(valeur(args, i, a)?.clone());
                pris = 1;
            }
            (
                "cliquer" | "survoler" | "souris" | "remplir" | "vider" | "glisser" | "cocher"
                | "decocher" | "choisir" | "defiler",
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
                    return Err(format!(
                        "--avec : {v} (attendu : ctrl, shift, alt, super, ou ctrl+shift…)"
                    ));
                }
                o.avec.extend(mods);
                pris = 1;
            }
            ("cliquer" | "survoler" | "souris", "--img") => c.img = true,
            ("cliquer" | "survoler" | "souris", "--n") => {
                let k = entier(valeur(args, i, a)?, "--n")?;
                if k < 1 {
                    return Err("--n commence à 1".into());
                }
                n = Some(k as u32);
                pris = 1;
            }
            // `--zone barre|dock` (nouveau) : viser EXPRÈS la barre du haut ou le dock (01-conception § 2 ter).
            ("cliquer" | "survoler" | "souris", "--zone")
                if args
                    .get(i + 1)
                    .is_some_and(|v| ZoneEcran::depuis_mot(v).is_some()) =>
            {
                o.zone = args.get(i + 1).and_then(|v| ZoneEcran::depuis_mot(v));
                pris = 1;
            }
            ("cliquer" | "survoler" | "souris", "--zone") => {
                let v = valeurs(args, i, 4, a)?;
                zone = Some(Zone {
                    x: entier(&v[0], "--zone X")?,
                    y: entier(&v[1], "--zone Y")?,
                    l: entier(&v[2], "--zone L")?,
                    h: entier(&v[3], "--zone H")?,
                });
                pris = 4;
            }
            // `--dans "Titre"` sur TOUS les verbes d'action : c'est la seule levée de la règle des fenêtres de l'utilisateur
            // (sur sa demande explicite), et le refus la propose pour un clic aussi.
            (
                "taper" | "touche" | "remplir" | "vider" | "cliquer" | "survoler" | "souris"
                | "glisser" | "cocher" | "decocher" | "choisir" | "regler" | "defiler" | "montrer",
                "--dans",
            ) => {
                let v = valeur(args, i, a)?.clone();
                if verbe == "taper" && v.starts_with('@') {
                    // `--dans @"champ"` : taper DANS ce champ (trouvé, puis visé) ; `--dans "Titre"` : la fenêtre.
                    dans_champ = Some(cible_mot(std::slice::from_ref(&v))?);
                } else {
                    o.dans = Some(v);
                }
                pris = 1;
            }
            ("taper" | "remplir", "--stdin") => stdin = true,
            ("taper", "--coller") => o.coller = true,
            // `taper --coller --secret` : le presse-papiers est vidé après le collage (finitions).
            ("taper", "--secret") => o.secret = true,
            ("taper" | "remplir", "--entree") => o.puis = Some("Return".into()),
            ("remplir", "--tab") => o.puis = Some("Tab".into()),
            ("remplir", "--secret") => secret = true,
            ("remplir", "--vider") => vider = true,
            ("remplir", "--ajouter") => ajouter = true,
            ("remplir", "--multiligne") => multiligne = true,
            // `taper --multiligne` : les sauts de ligne sont voulus (éditeur) et partent comme Entrée.
            ("taper", "--multiligne") => o.multiligne = true,
            ("defiler", "--a") => {
                let reste = &args[i + 1..];
                let (cible, k) = cible_depuis(reste)?;
                a_cible = Some(cible);
                pris = k;
            }
            (_, x) if x.starts_with("--") => {
                return Err(format!("option non reconnue pour {verbe} : {x}"))
            }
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
    if c.sans_capture && (c.voir || o.verifier.is_some()) {
        return Err("--sans-capture est incompatible avec --voir et --verifier".into());
    }
    let refuser_si = |cond: bool, m: &str| if cond { Err(m.to_string()) } else { Ok(()) };
    let (geste, cible) = match verbe {
        "cliquer" | "survoler" | "souris" => {
            let (mut cible, k) = cible_depuis(&mots)?;
            refuser_si(mots.len() > k, "mots en trop après la cible")?;
            if n.is_some() || zone.is_some() {
                match &mut cible {
                    Cible::Texte {
                        n: cn, zone: cz, ..
                    } => {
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
                refuser_si(
                    t.is_empty(),
                    "rien à taper (texte en argument, ou `--stdin`)",
                )?;
                Saisie::Texte(t)
            };
            (Geste::Taper { texte }, dans_champ)
        }
        "touche" => {
            refuser_si(
                mots.is_empty(),
                "touche : au moins une touche (Return, ctrl+l…)",
            )?;
            // `ecran.py:cmd_touche` : xdotool prendrait « -x » pour une option.
            refuser_si(
                mots.iter().any(|k| k.starts_with('-')),
                "une touche ne commence pas par « - »",
            )?;
            (Geste::Touche { combos: mots }, None)
        }
        "remplir" | "vider" => {
            let cible = cible_mot(&mots)?;
            let reste = &mots[1..];
            let mode = if verbe == "vider" || vider {
                ModeRemplir::Vider
            } else if ajouter {
                ModeRemplir::Ajouter
            } else {
                ModeRemplir::Remplacer
            };
            refuser_si(vider && ajouter, "--vider et --ajouter se contredisent")?;
            let valeur = if mode == ModeRemplir::Vider {
                refuser_si(!reste.is_empty() || stdin, "vider : pas de valeur")?;
                Saisie::Texte(String::new())
            } else if stdin {
                refuser_si(!reste.is_empty(), "valeur en argument ET --stdin")?;
                Saisie::Stdin
            } else {
                refuser_si(
                    reste.len() != 1,
                    "remplir eN \"valeur\" (une seule valeur, entre guillemets)",
                )?;
                refuser_si(
                    secret,
                    "--secret exige --stdin : jamais un secret en argument",
                )?;
                let v = &reste[0];
                refuser_si(
                    v.contains('\n') && !multiligne,
                    "saut de ligne dans la valeur : ajoute --multiligne",
                )?;
                refuser_si(
                    v.chars().count() > MAX_REMPLIR,
                    "valeur de plus de 2 000 caractères",
                )?;
                Saisie::Texte(v.clone())
            };
            (
                Geste::Remplir {
                    valeur,
                    secret,
                    mode,
                    multiligne,
                },
                Some(cible),
            )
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
            (
                Geste::Choisir {
                    option: mots[1].clone(),
                },
                Some(cible),
            )
        }
        "regler" => {
            let cible = cible_mot(&mots)?;
            refuser_si(mots.len() != 2, "regler eN VALEUR")?;
            (
                Geste::Regler {
                    valeur: reel(&mots[1], "valeur")?,
                },
                Some(cible),
            )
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
            // `glisser eN|X Y  eN|X Y` (`ecran.py:cmd_glisser`).
            let (source, k) = cible_depuis(&mots)?;
            let (vers, k2) = cible_depuis(&mots[k..])?;
            refuser_si(mots.len() != k + k2, "glisser eN|X Y  eN|X Y")?;
            (Geste::Glisser { vers }, Some(source))
        }
        v => return Err(format!("verbe non traduit : {v}")),
    };
    Ok(Action {
        sous_commande: verbe.to_string(),
        geste,
        cible,
        options: o,
        compat: c,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Result<Commande, String> {
        analyser(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    fn action(s: &[&str]) -> Action {
        match a(s) {
            Ok(Commande::Action(x)) => x,
            autre => panic!("{s:?} → {autre:?}"),
        }
    }

    #[test]
    fn zone_de_l_ecran_visee_expres() {
        // `--zone barre|dock` : un mot, porté dans les options ; la zone en pixels reste à quatre nombres.
        let x = action(&["cliquer", "@Son", "--zone", "barre"]);
        assert_eq!(x.options.zone, Some(ZoneEcran::Barre));
        assert_eq!(
            x.cible,
            Some(Cible::Texte {
                motif: "Son".into(),
                n: None,
                zone: None
            })
        );
        let x = action(&["cliquer", "1280", "1400", "--zone", "dock", "--lent"]);
        assert_eq!(x.options.zone, Some(ZoneEcran::Dock));
        assert_eq!(x.cible, Some(Cible::Point { x: 1280, y: 1400 }));
        assert!(x.options.lent);
        assert_eq!(action(&["survoler", "@Fichiers", "--zone", "dock"]).options.zone, Some(ZoneEcran::Dock));
        // Sans elle : rien dans les options (une ancienne ligne se traduit comme avant).
        let x = action(&["cliquer", "@OK", "--zone", "0", "0", "100", "100"]);
        assert_eq!(x.options.zone, None);
        // Un mot inconnu n'est pas une zone : l'option attend alors ses quatre nombres.
        assert!(a(&["cliquer", "@OK", "--zone", "travail"]).is_err());
        // `regard --zone barre|dock` : lire la zone pour la viser.
        match a(&["regard", "--zone", "dock"]) {
            Ok(Commande::Regard(r)) => assert_eq!(r.zone, Some(ZoneEcran::Dock)),
            autre => panic!("{autre:?}"),
        }
        assert!(a(&["regard", "--zone", "cote"]).is_err());
        // Seulement pour le pointeur : rien ne se tape dans la barre.
        assert!(a(&["taper", "x", "--zone", "barre"]).is_err());
    }

    #[test]
    fn cliquer_les_trois_formes_enseignees() {
        assert_eq!(
            action(&["cliquer", "e12"]).cible,
            Some(Cible::Ref { id: "e12".into() })
        );
        assert_eq!(
            action(&["cliquer", "1400", "900"]).cible,
            Some(Cible::Point { x: 1400, y: 900 })
        );
        let x = action(&[
            "cliquer",
            "@Nouveau passage",
            "--n",
            "2",
            "--zone",
            "0",
            "69",
            "2560",
            "80",
        ]);
        assert_eq!(
            x.cible,
            Some(Cible::Texte {
                motif: "Nouveau passage".into(),
                n: Some(2),
                zone: Some(Zone {
                    x: 0,
                    y: 69,
                    l: 2560,
                    h: 80
                })
            })
        );
    }

    #[test]
    fn cliquer_options_du_contrat() {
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
        ]);
        assert_eq!(
            x.geste,
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 2
            }
        );
        assert!(x.options.lent && x.options.json && !x.compat.sans_capture);
        assert_eq!(x.options.verifier.as_deref(), Some("Confirmation"));
        assert!(
            action(&["cliquer", "e3", "--sans-capture"])
                .compat
                .sans_capture
        );
        assert_eq!(
            x.options.avec,
            vec!["ctrl".to_string(), "shift".to_string()]
        );
        assert_eq!(x.options.delai_max_s, Some(4.0));
        let x = action(&["cliquer", "10", "20", "--droit", "--img", "--attendre", "1"]);
        assert_eq!(
            x.geste,
            Geste::Cliquer {
                bouton: Bouton::Droit,
                nombre: 1
            }
        );
        assert!(x.compat.img);
        assert_eq!(x.compat.attendre, Some(1.0));
        assert_eq!(
            action(&["cliquer", "e1", "--triple"]).geste,
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 3
            }
        );
    }

    #[test]
    fn formes_anciennes_reconnues() {
        assert_eq!(
            action(&["cliquer", "12"]).cible,
            Some(Cible::Ancienne { brute: "12".into() })
        );
        assert_eq!(
            action(&["cliquer", "t4"]).cible,
            Some(Cible::Ancienne { brute: "t4".into() })
        );
        assert_eq!(
            action(&["cliquer", "id:e9"]).cible,
            Some(Cible::Ancienne {
                brute: "id:e9".into()
            })
        );
    }

    /// Finitions du 12/11 : `fenetre --deplacer DX DY` est porté (le motif est ce qui reste de la ligne).
    #[test]
    fn fenetre_deplacer() {
        assert_eq!(
            a(&["fenetre", "Témoin", "95", "--deplacer", "10", "-20"]),
            Ok(Commande::FenetreDeplacer {
                motif: "Témoin 95".into(),
                dx: 10,
                dy: -20
            })
        );
    }

    #[test]
    fn refus_comme_l_ancien_outil() {
        for s in [
            vec!["cliquer"],
            vec!["cliquer", "e1", "--droit", "--milieu"],
            vec!["cliquer", "e1", "--double", "--triple"],
            vec!["cliquer", "e1", "--avec", "hyper"],
            vec!["cliquer", "e1", "--n", "2"],
            vec!["cliquer", "e1", "--option-inconnue"],
            vec!["cliquer", "e1", "--sans-capture", "--verifier", "x"],
            vec!["cliquer", "e1", "--verifier", "--json"],
            vec!["cliquer", "e1", "e2"],
            vec!["cliquer", "--zone", "1", "2"],
            vec!["cliquer", "e1", "--attendre", "31"],
            vec!["taper"],
            vec!["taper", "x", "--stdin"],
            vec!["touche", "-x"],
            vec!["remplir", "e1", "--secret", "valeur"],
            vec!["remplir", "e1", "deux\nlignes"],
            vec!["defiler", "travers"],
            vec!["defiler", "bas", "99"],
            vec!["attendre", "--zone", "1", "2", "3", "4"],
            vec!["attendre", "1.5"],
            vec!["attendre", "--max", "5"],
            vec!["attendre", "5", "--texte", "x"],
            vec!["regard", "--lignes", "5"],
            vec!["regard", "--inconnue"],
            vec!["champs", "--fenetre"],
            vec!["champs", "--inconnue"],
            vec!["fenetre"],
            vec!["fenetre", "Témoin", "--deplacer", "10"],
            vec!["fenetre", "--deplacer", "10", "0"],
            vec!["fenetre", "Témoin", "--deplacer", "9999", "0"],
            vec!["lancer"],
            vec!["selection", "--x"],
        ] {
            assert!(
                a(&s).is_err(),
                "{s:?} devrait être refusé (donc confié à l'ancien outil)"
            );
        }
    }

    #[test]
    fn autres_sous_commandes_nommees() {
        // Une sous-commande inconnue est refusée : plus rien n'est confié à l'ancien outil.
        assert!(a(&["inconnue", "--x"]).is_err());
        // La réservation est portée (module « poste ») : jamais `Autre`, même mal formée (refus propre, pas de
        // délégation).
        for s in ["prendre", "rendre", "stop", "reprendre"] {
            assert!(matches!(a(&[s, "--x"]), Ok(Commande::Poste(_))), "{s}");
        }
        // Les lectures par image : nommées, arguments TELS QUELS (c'est le service qui les analyse et les refuse).
        for s in ["voir", "texte", "chercher", "diff", "decrire", "captcha"] {
            assert_eq!(
                a(&[s, "--x", "mot"]),
                Ok(Commande::Image {
                    commande: s.into(),
                    args: vec!["--x".into(), "mot".into()]
                })
            );
        }
        // `lire` : `eN` par les données, tout le reste par l'image ; `attendre` : une zone de pixels ou des
        // conditions cumulées par l'image, une condition seule par le flux du service.
        assert_eq!(a(&["lire", "e42"]), Ok(Commande::Lire { id: "e42".into() }));
        assert_eq!(a(&["lire", "e42", "en trop"]), Ok(Commande::Lire { id: "e42".into() }));
        for s in [
            vec!["lire", "t3"],
            vec!["lire", "12"],
            vec!["lire", "--zone", "1", "2", "3", "4"],
            vec!["lire", "@Total", "--autour", "400x200"],
            vec!["attendre", "--stable", "6", "--zone", "1", "2", "3", "4"],
            vec!["attendre", "--texte", "x", "--disparu", "y"],
        ] {
            assert!(
                matches!(a(&s), Ok(Commande::Image { ref commande, ref args }) if commande == s[0] && args.len() == s.len() - 1),
                "{s:?} : {:?}",
                a(&s)
            );
        }
        assert!(matches!(a(&["attendre", "--texte", "x"]), Ok(Commande::Attendre(_))));
        assert!(matches!(a(&["attendre", "--stable", "2", "--max", "9"]), Ok(Commande::Attendre(_))));
        // Finitions du 12/11 : `journal` et `aide COMMANDE` sont portés (arguments jugés à l'exécution).
        assert_eq!(
            a(&["journal", "50", "--stop"]),
            Ok(Commande::Journal {
                args: vec!["50".into(), "--stop".into()]
            })
        );
        assert_eq!(
            a(&["aide", "cliquer"]),
            Ok(Commande::AideDe {
                commande: "cliquer".into()
            })
        );
        assert_eq!(a(&["--help"]), Ok(Commande::Aide));
        assert!(a(&["aide", "cliquer", "taper"]).is_err());
        // `ecran` seul et `ecran aide` : le mode d'emploi v3 (relecture du 11/11 : l'aide de l'ancien outil
        // enseignait ses formes anciennes).
        assert_eq!(a(&[]), Ok(Commande::Aide));
        assert_eq!(a(&["aide"]), Ok(Commande::Aide));
        // `veille` est portée : ses arguments passent tels quels à `veille.rs` (jamais confiés à l'ancien outil).
        assert_eq!(a(&["veille", "--x"]), Ok(Commande::Veille(vec!["--x".into()])));
    }

    #[test]
    fn taper_touche_remplir() {
        let x = action(&[
            "taper",
            "bonjour",
            "toi",
            "--dans",
            "Calculatrice",
            "--entree",
        ]);
        assert_eq!(
            x.geste,
            Geste::Taper {
                texte: Saisie::Texte("bonjour toi".into())
            }
        );
        assert_eq!(x.options.dans.as_deref(), Some("Calculatrice"));
        assert_eq!(x.options.puis.as_deref(), Some("Return"));
        let x = action(&[
            "taper",
            "--stdin",
            "--coller",
            "--dans",
            "@Message à Charli",
        ]);
        assert_eq!(
            x.geste,
            Geste::Taper {
                texte: Saisie::Stdin
            }
        );
        assert_eq!(
            x.cible,
            Some(Cible::Texte {
                motif: "Message à Charli".into(),
                n: None,
                zone: None
            })
        );
        let x = action(&["touche", "ctrl+l", "Return", "--dans", "Chrome"]);
        assert_eq!(
            x.geste,
            Geste::Touche {
                combos: vec!["ctrl+l".into(), "Return".into()]
            }
        );
        let x = action(&["remplir", "e14", "--stdin", "--secret", "--tab"]);
        assert!(x.geste.secret());
        assert_eq!(x.geste.saisie(), Some(&Saisie::Stdin));
        let x = action(&["vider", "e14"]);
        assert_eq!(x.geste.verbe(), "vider");
        let x = action(&["remplir", "e14", "--vider"]);
        assert_eq!(x.geste.verbe(), "vider");
    }

    #[test]
    fn defiler_glisser() {
        let x = action(&["defiler", "bas", "15", "--a", "2090", "800"]);
        assert_eq!(
            x.geste,
            Geste::Defiler {
                sens: Sens::Bas,
                quantite: 15
            }
        );
        assert_eq!(x.cible, Some(Cible::Point { x: 2090, y: 800 }));
        assert_eq!(
            action(&["defiler"]).geste,
            Geste::Defiler {
                sens: Sens::Bas,
                quantite: 5
            }
        );
        let x = action(&["glisser", "e50", "300", "900"]);
        assert_eq!(
            x.geste,
            Geste::Glisser {
                vers: Cible::Point { x: 300, y: 900 }
            }
        );
        let x = action(&["glisser", "10", "20", "e51"]);
        assert_eq!(x.cible, Some(Cible::Point { x: 10, y: 20 }));
        assert_eq!(
            x.geste,
            Geste::Glisser {
                vers: Cible::Ref { id: "e51".into() }
            }
        );
    }

    #[test]
    fn lectures_et_bureau() {
        assert_eq!(a(&["lire", "e42"]), Ok(Commande::Lire { id: "e42".into() }));
        assert_eq!(a(&["fenetres", "--ignore"]), Ok(Commande::Fenetres));
        assert_eq!(
            a(&["fenetre", "Logiciel métier", "v3"]),
            Ok(Commande::Fenetre {
                motif: "Logiciel métier v3".into(),
                dans: None
            })
        );
        assert_eq!(
            a(&["champs", "--fenetre", "Témoin", "--json"]),
            Ok(Commande::Champs {
                fenetre: Some("Témoin".into()),
                tout: false,
                json: true
            })
        );
        assert_eq!(a(&["selection"]), Ok(Commande::Selection));
        assert_eq!(a(&["etat", "--x"]), Ok(Commande::Etat));
        assert_eq!(
            a(&["lancer", "google-chrome", "--new-window", "https://exemple"]),
            Ok(Commande::Lancer {
                args: vec![
                    "google-chrome".into(),
                    "--new-window".into(),
                    "https://exemple".into()
                ],
                agrandir: true
            })
        );
        assert_eq!(
            a(&["lancer", "--sans-agrandir", "xterm"]),
            Ok(Commande::Lancer {
                args: vec!["xterm".into()],
                agrandir: false
            })
        );
    }

    #[test]
    fn regard_et_attendre() {
        let Ok(Commande::Regard(r)) = a(&["regard", "--lignes", "120", "--sans-memoire"]) else {
            panic!("regard")
        };
        assert_eq!((r.lignes, r.sans_memoire, r.max), (Some(120), true, 60.0));
        let Ok(Commande::Regard(r)) = a(&[
            "regard",
            "--attendre",
            "Facture",
            "--max",
            "20",
            "--fenetre",
            "Accueil",
        ]) else {
            panic!("regard --attendre")
        };
        assert_eq!(r.attendre.as_deref(), Some("Facture"));
        assert_eq!((r.max, r.fenetre.as_deref()), (20.0, Some("Accueil")));
        assert_eq!(
            a(&["attendre", "6"]),
            Ok(Commande::Attendre(Attente {
                duree: Some(6.0),
                max: 60.0,
                ..Default::default()
            }))
        );
        assert_eq!(
            a(&["attendre", "--texte", "Enregistré", "--max", "20"]),
            Ok(Commande::Attendre(Attente {
                texte: Some("Enregistré".into()),
                max: 20.0,
                ..Default::default()
            }))
        );
        assert_eq!(
            a(&["attendre", "--stable", "6", "--max", "120"]),
            Ok(Commande::Attendre(Attente {
                stable: Some(6.0),
                max: 120.0,
                ..Default::default()
            }))
        );
    }
}
