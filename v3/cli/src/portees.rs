//! LA table unique des sous-commandes d'`ecran` ([`PORTEES`]) et la décision qui en découle ([`decider`]).
//!
//! DÉLÉGATION ZÉRO (12/11/2026) : plus rien ne passe par l'ancien outil Python. Le chemin de délégation
//! (`deleguer.rs`, `ECRAN_ANCIEN`, remplacement du processus) est retiré du produit ; une sous-commande inconnue ou
//! une ligne mal formée est refusée ici, code 1. Les statuts « partielle » et « déléguée » n'existent plus : la
//! table ne peut plus dire qu'une chose passe par l'ancien outil. `docs/PORTAGE.md` suit cette table
//! (`cli/tests/portage.rs`), et `cli/tests/delegation_zero.rs` garde la règle.

use crate::analyse::{analyser, Commande};

/// Où en est une sous-commande.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Statut {
    /// Entièrement en Rust (toute forme valide pour l'ancien outil passe par le service).
    Portee,
    /// Verbe annoncé mais pas encore écrit : refus propre, code 1 (jamais une délégation).
    #[allow(dead_code)] // aucun verbe « à venir » au 12/11/2026 ; gardé pour annoncer un verbe futur
    AVenir,
}

/// Une forme de cible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forme {
    /// `eN`
    Ref,
    /// `@"texte"`
    Texte,
    /// `X Y`
    Point,
    /// Sans cible (`taper`, `touche` dans la fenêtre de travail).
    Aucune,
    /// Ancienne référence (`12`, `t3`, `id:…`) : résolue par le service (table de la dernière vue du lecteur).
    Ancienne,
}

pub struct Portee {
    pub commande: &'static str,
    pub statut: Statut,
    /// Formes de cible acceptées (documentation de la table ; `analyse.rs` fait foi).
    #[allow(dead_code)]
    pub formes: &'static [Forme],
    /// Module du chantier qui la porte (voir `docs/INTERFACES.md`).
    pub module: &'static str,
}

const fn p(
    commande: &'static str,
    statut: Statut,
    formes: &'static [Forme],
    module: &'static str,
) -> Portee {
    Portee {
        commande,
        statut,
        formes,
        module,
    }
}

use Forme::*;
use Statut::*;

/// Toutes les sous-commandes du contrat (`cartes/05` § 5.1) et les verbes nouveaux de la conception.
/// Une entrée par ligne (lue telle quelle par `cli/tests/portage.rs`, qui la compare à `docs/PORTAGE.md`).
#[rustfmt::skip]
pub const PORTEES: &[Portee] = &[
    // Agir — le moteur du service (/agir).
    p("cliquer", Portee, &[Ref, Texte, Point, Ancienne], "commande (CLI) ; barreaux atspi, devtools, physique, vision ; image (anciennes références, --img, --voir, --attendre)"),
    p("survoler", Portee, &[Ref, Texte, Point], "commande ; physique"),
    p("souris", Portee, &[Ref, Texte, Point, Ancienne], "commande ; physique ; image (anciennes références, --img)"),
    p("taper", Portee, &[Aucune, Texte], "commande ; barreaux atspi (A1), devtools (A2), physique (A3) ; finitions (--coller)"),
    p("touche", Portee, &[Aucune], "commande ; physique ; image (--voir, --attendre)"),
    p("remplir", Portee, &[Ref, Texte], "commande ; atspi, devtools, physique"),
    p("vider", Portee, &[Ref, Texte], "commande ; atspi, devtools, physique"),
    p("cocher", Portee, &[Ref, Texte], "commande ; atspi, devtools, physique"),
    p("decocher", Portee, &[Ref, Texte], "commande ; atspi, devtools, physique"),
    p("choisir", Portee, &[Ref, Texte], "commande ; atspi, devtools, physique"),
    p("regler", Portee, &[Ref, Texte], "commande ; atspi, physique"),
    p("defiler", Portee, &[Aucune, Ref, Texte, Point, Ancienne], "commande ; physique (molette), atspi (ScrollTo) ; image (--a tN, --voir, --attendre)"),
    p("glisser", Portee, &[Ref, Texte, Point], "commande ; physique"),
    p("montrer", Portee, &[Ref, Texte], "commande ; atspi (ScrollTo), devtools"),
    // Lire et attendre — le modèle du service, sans réservation.
    p("lire", Portee, &[Ref], "commande (GET /texte) ; image (numéro, tN, --zone, @ancre : POST /image/lire)"),
    p("attendre", Portee, &[], "commande ; verifier (POST /attendre, flux de deltas) ; image (--zone, conditions cumulées : POST /image/attendre)"),
    p("selection", Portee, &[], "commande (GET /selection)"),
    // Le presse-papiers (finitions du 12/11/2026).
    p("copier", Portee, &[], "finitions (POST /agir ctrl+c, GET et POST /presse-papiers)"),
    p("coller", Portee, &[], "finitions (POST /agir ctrl+v)"),
    p("presse-papiers", Portee, &[], "finitions (GET et POST /presse-papiers)"),
    // Regarder.
    p("regard", Portee, &[], "commande (GET /regard, POST /attendre, POST /oeil)"),
    p("champs", Portee, &[], "commande (GET /carte)"),
    p("voir", Portee, &[], "image (POST /image/voir)"),
    p("texte", Portee, &[], "image (POST /image/texte)"),
    p("chercher", Portee, &[], "image (POST /image/chercher)"),
    p("diff", Portee, &[], "image (POST /image/diff)"),
    p("decrire", Portee, &[], "image (POST /image/decrire, Qwen local)"),
    p("captcha", Portee, &[], "image (POST /image/captcha, ntfy à l'utilisateur)"),
    p("veille", Portee, &[], "veille (service unique)"),
    // Fenêtres et applis.
    p("fenetres", Portee, &[], "commande (GET /fenetres)"),
    p("fenetre", Portee, &[], "commande (POST /fenetre) ; physique (EWMH) ; finitions (--deplacer)"),
    p("lancer", Portee, &[], "commande"),
    // Le navigateur de l'agent (module « navigateur ») — POST /navigateur ; le lancement est fait par la commande.
    p("navigateur", Portee, &[], "navigateur (lancement par la commande, registre ; POST /navigateur)"),
    p("aller", Portee, &[], "navigateur (POST /navigateur)"),
    p("onglets", Portee, &[], "navigateur (POST /navigateur)"),
    p("onglet", Portee, &[], "navigateur (POST /navigateur)"),
    p("retour", Portee, &[], "navigateur (POST /navigateur)"),
    p("avancer", Portee, &[], "navigateur (POST /navigateur)"),
    p("recharger", Portee, &[], "navigateur (POST /navigateur)"),
    p("envoyer", Portee, &[Ref, Texte], "navigateur (POST /navigateur)"),
    p("telecharger", Portee, &[Ref, Texte], "navigateur (POST /navigateur ; clic par l'échelle)"),
    p("dialogue", Portee, &[], "navigateur (POST /navigateur)"),
    p("page", Portee, &[], "navigateur (POST /navigateur)"),
    p("api", Portee, &[], "navigateur (POST /navigateur, verbe api : trafic DevTools capturé, rejoué dans la page)"),
    // Réserver, arrêter, savoir.
    p("prendre", Portee, &[], "poste (commande, cadre et vigie du service)"),
    p("rendre", Portee, &[], "poste"),
    p("stop", Portee, &[], "poste"),
    p("reprendre", Portee, &[], "poste"),
    p("etat", Portee, &[], "poste"),
    p("journal", Portee, &[], "finitions (lecture du journal)"),
    p("aide", Portee, &[], "commande (mode d'emploi v3) ; finitions (aide COMMANDE)"),
];

pub fn portee(commande: &str) -> Option<&'static Portee> {
    PORTEES.iter().find(|p| p.commande == commande)
}

/// Ce que la commande fait d'une ligne.
#[derive(Debug, PartialEq)]
pub enum Decision {
    /// En Rust, par le service.
    Natif(Box<Commande>),
    /// Refus propre (sous-commande inconnue, ligne mal formée, verbe pas encore écrit) : code 1.
    Refuser(String),
}

/// Décide, d'après [`PORTEES`], sans jamais lire l'entrée standard.
pub fn decider(args: &[String]) -> Decision {
    let nom = args.first().map(String::as_str).unwrap_or("aide");
    let nom = if matches!(nom, "-h" | "--help") { "aide" } else { nom };
    let Some(p) = portee(nom) else {
        // Le refus de l'ancien outil, dit ici (plus aucune délégation).
        return Decision::Refuser(format!("commande inconnue : {nom}\n\n{}", crate::AIDE.trim_end()));
    };
    if p.statut == AVenir {
        return Decision::Refuser(format!("{nom} : pas encore écrit (module : {})", p.module));
    }
    match analyser(args) {
        Ok(c) => Decision::Natif(Box::new(c)),
        Err(raison) => Decision::Refuser(format!("{nom} : {raison}")),
    }
}

/// Pour `ecran etat` : les sous-commandes, toutes en Rust.
pub fn en_rust() -> Vec<&'static str> {
    PORTEES.iter().filter(|p| p.statut == Portee).map(|p| p.commande).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyse::{Action, Attente, Regard};
    use ecran_commun::{Bouton, Cible, Geste, Saisie};

    fn d(s: &[&str]) -> Decision {
        decider(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    fn natif(s: &[&str]) -> Commande {
        match d(s) {
            Decision::Natif(c) => *c,
            autre => panic!("{s:?} devrait être porté : {autre:?}"),
        }
    }

    fn action(s: &[&str]) -> Action {
        match natif(s) {
            Commande::Action(a) => a,
            autre => panic!("{s:?} : {autre:?}"),
        }
    }

    /// N = porté (service Rust), R = refus propre (ligne mal formée). Il n'y a plus de troisième issue : rien n'est
    /// confié à l'ancien outil (délégation zéro, 12/11/2026).
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Attendu {
        N,
        R,
    }
    use Attendu::*;

    fn juger(s: &[&str]) -> Attendu {
        match d(s) {
            Decision::Natif(_) => N,
            Decision::Refuser(_) => R,
        }
    }

    /// TOUTES les invocations réelles relevées par la carte 05 (§ 2 appelants, § 3 formats, § 5 contrat) : chacune est
    /// portée — jamais perdue, jamais réinterprétée, jamais confiée à l'ancien outil. Les valeurs entre chevrons des
    /// scripts sont remplacées par des valeurs plausibles ; aucune donnée réelle (le texte de la recette est fictif).
    #[test]
    fn invocations_reelles_de_la_carte_05() {
        let table: &[(&[&str], Attendu, &str)] = &[
            // § 2.1 B — une recette de messagerie (script)
            (&["prendre"], N, "recette :19"),
            (&["fenetres"], N, "recette :13,20…"),
            (&["fenetre", "authentification"], N, "recette :20,23"),
            (
                &[
                    "lancer",
                    "google-chrome",
                    "--user-data-dir=/maison/x/.local/share/pilote-web",
                    "--remote-debugging-port=9223",
                    "--force-renderer-accessibility",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--new-window",
                    "https://exemple.invalid/",
                ],
                N,
                "recette :21",
            ),
            (
                &["cliquer", "1200", "640", "--sans-capture"],
                N,
                "recette :26…",
            ),
            (
                &[
                    "taper",
                    "TEXTE-FICTIF",
                    "--sans-capture",
                    "--dans",
                    "authentification",
                ],
                N,
                "recette :27",
            ),
            (
                &[
                    "taper",
                    "--stdin",
                    "--coller",
                    "--sans-capture",
                    "--dans",
                    "authentification",
                ],
                N,
                "recette :34 (--coller porté : presse-papiers puis ctrl+v)",
            ),
            (
                &[
                    "taper",
                    "--stdin",
                    "--sans-capture",
                    "--dans",
                    "authentification",
                ],
                N,
                "recette :76",
            ),
            (
                &[
                    "touche",
                    "Return",
                    "--sans-capture",
                    "--dans",
                    "authentification",
                ],
                N,
                "recette :20…",
            ),
            (
                &[
                    "touche",
                    "ctrl+w",
                    "--sans-capture",
                    "--dans",
                    "authentification",
                ],
                N,
                "recette :123",
            ),
            (
                &["regard", "--lignes", "120", "--sans-memoire"],
                N,
                "recette :13",
            ),
            (&["lire", "e42"], N, "recette :118"),
            (&["stop"], N, "recette :119,124"),
            // § 2.1 C — aspirer.py
            (&["fenetre", "0x0b600003"], N, "aspirer.py:60"),
            (&["touche", "ctrl+l"], N, "aspirer.py"),
            (
                &["taper", "https://www.exemple.fr/"],
                N,
                "aspirer.py",
            ),
            (&["touche", "Return"], N, "aspirer.py"),
            // § 2.1 D — jeu-gel.sh
            (&["veille", "--etat"], N, "jeu-gel.sh:12"),
            // § 2.1 E — outils/README.md (Chrome pilote)
            (
                &[
                    "lancer",
                    "google-chrome",
                    "--user-data-dir=/maison/x/.local/share/pilote-chrome",
                    "--remote-debugging-port=9222",
                ],
                N,
                "outils/README.md:20",
            ),
            // § 2.2 — usage de novembre (formes et options)
            (&["cliquer", "1400", "900"], N, "X Y"),
            (
                &["cliquer", "1400", "900", "--img"],
                N,
                "X Y --img (image de la dernière voir)",
            ),
            (&["cliquer", "12"], N, "numéro de voir"),
            (&["cliquer", "@Nouveau passage"], N, "@texte"),
            (&["cliquer", "e39"], N, "eN"),
            (&["cliquer", "t19"], N, "tN"),
            (&["cliquer", "id:e4"], N, "id:"),
            (&["cliquer", "e3", "--lent"], N, "--lent"),
            (&["cliquer", "@OK", "--n", "2"], N, "--n"),
            (&["cliquer", "e3", "--droit"], N, "--droit"),
            (
                &["defiler", "bas", "--a", "1200", "800"],
                N,
                "defiler --a X Y",
            ),
            (
                &["taper", "--stdin", "--entree"],
                N,
                "taper --stdin --entree",
            ),
            // § 2.3 F — campagne d'essais (historique, rejouable)
            (&["voir", "--sans-ocr"], N, "campagne"),
            (
                &[
                    "voir",
                    "--sans-ocr",
                    "--sans-marques",
                    "--fenetre",
                    "Logiciel métier V2",
                ],
                N,
                "campagne",
            ),
            (
                &[
                    "cliquer",
                    "@Télétransmission",
                    "--zone",
                    "0",
                    "69",
                    "2560",
                    "80",
                    "--attendre",
                    "2",
                ],
                N,
                "campagne",
            ),
            (&["cliquer", "17", "--attendre", "1"], N, "campagne"),
            (&["cliquer", "699", "512", "--attendre", "1"], N, "campagne"),
            (
                &[
                    "touche",
                    "F5",
                    "--dans",
                    "Logiciel métier V2 — Accueil",
                    "--attendre",
                    "3",
                ],
                N,
                "campagne",
            ),
            (
                &[
                    "taper",
                    "/tmp/x.pdf",
                    "--coller",
                    "--dans",
                    "Ouvrir les fichiers",
                    "--attendre",
                    "1",
                ],
                N,
                "campagne",
            ),
            (
                &[
                    "taper",
                    "bonjour",
                    "--dans",
                    "@Message à Charli",
                    "--entree",
                    "--attendre",
                    "3",
                ],
                N,
                "campagne",
            ),
            (&["chercher", "Valider"], N, "campagne"),
            (
                &["chercher", "Valider", "--zone", "0", "0", "100", "100"],
                N,
                "campagne",
            ),
            (&["texte", "--zone", "0", "0", "100", "100"], N, "campagne"),
            (&["texte", "--fenetre-active"], N, "campagne"),
            (
                &["defiler", "bas", "15", "--a", "2090", "800"],
                N,
                "campagne",
            ),
            (&["attendre", "6"], N, "campagne"),
            (
                &[
                    "attendre", "--stable", "6", "--max", "120", "--zone", "1690", "100", "800",
                    "1150",
                ],
                N,
                "campagne (attente sur une zone de pixels)",
            ),
            // § 2.3 G — filmer_cas.py
            (&["reprendre"], N, "filmer_cas.py:54"),
            (&["fenetre", "Logiciel métier v3"], N, "filmer_cas.py:55"),
            (
                &[
                    "lancer",
                    "firefox",
                    "--new-window",
                    "http://127.0.0.1:8034/",
                ],
                N,
                "filmer_cas.py:57",
            ),
            (&["rendre"], N, "filmer_cas.py:71"),
            // § 2.3 H — outils de reprise du 25/09
            (
                &["voir", "--zone", "10", "20", "300", "200", "--sans-marques"],
                N,
                "ocr.sh",
            ),
            (&["cliquer", "1400", "900"], N, "dire.sh ($P = X Y)"),
            (&["cliquer", "12"], N, "dire.sh ($P = numéro)"),
            // § 3 — formats analysés
            (&["captcha", "10", "20", "300", "80"], N, "F11/captcha"),
            (&["diff"], N, "diff"),
            (
                &["decrire", "--question", "Y a-t-il une erreur ?"],
                N,
                "decrire",
            ),
            // § 5.1 — le contrat indispensable
            (&["prendre", "codex"], N, "5"),
            (&["stop", "--forcer"], N, "5"),
            (&["etat"], N, "5 (ligne v3 puis l'état du poste)"),
            (&["reprendre", "--raison", "GO de l'utilisateur"], N, "5"),
            // Une ligne mal formée de la réservation est refusée par la commande elle-même (jamais déléguée).
            (&["stop", "--force"], N, "poste : refus propre"),
            (&["journal", "50", "--stop"], N, "5"),
            (&["cliquer", "e5", "--double"], N, "8"),
            (&["cliquer", "e5", "--triple"], N, "8"),
            (&["cliquer", "e5", "--milieu"], N, "8"),
            (&["cliquer", "e5", "--avec", "ctrl"], N, "8"),
            (&["cliquer", "e5", "--verifier", "Enregistré"], N, "8"),
            (
                &["cliquer", "@OK", "--zone", "0", "0", "100", "100"],
                N,
                "8",
            ),
            (&["touche", "Escape", "Tab", "alt+F4"], N, "10"),
            (&["defiler", "haut", "3", "--a", "e12"], N, "11"),
            (&["defiler", "gauche"], N, "11"),
            (&["defiler", "droite", "2", "--a", "t4"], N, "11 (tN)"),
            (&["souris", "1400", "900"], N, "11"),
            (&["souris", "e12", "--lent"], N, "11"),
            (&["souris", "10", "20", "--img"], N, "11 (--img)"),
            (&["souris", "t3"], N, "11 (tN)"),
            (&["regard"], N, "12"),
            (
                &[
                    "regard",
                    "--fenetre",
                    "Accueil",
                    "--element",
                    "e3",
                    "--tout",
                    "--lignes",
                    "200",
                    "--json",
                ],
                N,
                "12",
            ),
            (&["regard", "--lecteur", "codex", "--sans-memoire"], N, "12"),
            (&["regard", "--attendre", "Facture", "--max", "30"], N, "12"),
            (
                &[
                    "regard",
                    "--disparu",
                    "Chargement",
                    "--fenetre",
                    "Accueil",
                    "--pas",
                    "300",
                ],
                N,
                "12",
            ),
            (&["regard", "--oeil", "--fenetre", "TPE"], N, "12"),
            (&["champs"], N, "12"),
            (
                &["champs", "--fenetre", "Accueil", "--tout", "--json"],
                N,
                "12",
            ),
            (&["remplir", "e12", "MARCHAND", "--tab"], N, "12"),
            (&["remplir", "e14", "--stdin", "--secret"], N, "12"),
            (&["remplir", "e14", "--vider"], N, "12"),
            (
                &["remplir", "e14", "suite", "--ajouter", "--entree"],
                N,
                "12",
            ),
            (&["remplir", "e15", "--stdin", "--multiligne"], N, "12"),
            (&["cocher", "e20"], N, "12"),
            (&["decocher", "e21"], N, "12"),
            (&["choisir", "e25", "Canada"], N, "12"),
            (&["regler", "e30", "85"], N, "12"),
            (&["montrer", "e40"], N, "12"),
            (&["glisser", "e50", "e51"], N, "12"),
            (&["glisser", "e50", "300", "900"], N, "12"),
            (&["selection"], N, "12"),
            (&["voir"], N, "13"),
            (
                &[
                    "voir",
                    "--zone",
                    "1",
                    "2",
                    "3",
                    "4",
                    "--sans-marques",
                    "--sans-ocr",
                    "--fenetre",
                    "X",
                    "--tout",
                    "--plein",
                ],
                N,
                "13",
            ),
            (&["attendre", "--texte", "Enregistré"], N, "13"),
            (
                &["attendre", "--disparu", "Chargement", "--max", "20"],
                N,
                "13",
            ),
            (&["veille", "30", "--src", "gpu,ecran"], N, "14"),
            // § 5.2 — par prudence
            (
                &["attendre", "--texte", "x", "--zone", "1", "2", "3", "4"],
                N,
                "5.2-2 (attente sur une zone de pixels)",
            ),
            (&["attendre", "--stable", "6", "--pas", "500"], N, "5.2-2"),
            (
                &[
                    "texte", "--zone", "0", "0", "10", "10", "--conf", "70", "--json",
                ],
                N,
                "5.2-2",
            ),
            (&["chercher", "OK", "--exact", "--json"], N, "5.2-2"),
            (&["lire", "t3"], N, "5.2-3"),
            (&["lire", "12"], N, "5.2-3"),
            (&["lire", "@Total", "--autour", "400x200"], N, "5.2-3"),
            (&["lire", "--zone", "0", "0", "10", "10"], N, "5.2-3"),
            (&["voir", "--rapide"], N, "5.2-4"),
            (&["voir", "--autour", "t3"], N, "5.2-4"),
            (&["voir", "--profil"], N, "5.2-4 (--profil sur une lecture par image)"),
            (&["diff", "--texte", "--zone", "0", "0", "100", "100", "--json"], N, "5.2-4"),
            (&["decrire", "--fenetre-active", "--reflechir"], N, "5.2-4"),
            (
                &["attendre", "--texte", "Facture", "--stable", "2"],
                N,
                "5.2-2 (conditions cumulées)",
            ),
            (&["glisser", "12", "t3"], N, "anciennes références, source et destination"),
            (&["remplir", "12", "MARCHAND"], N, "ancienne référence sur un verbe à état"),
            (&["fenetre", "Témoin", "--deplacer", "10", "0"], N, "5.2-4 (--deplacer porté)"),
            (&["fenetre", "Témoin", "--deplacer", "10"], R, "--deplacer attend DX DY"),
            (&["cliquer", "e5", "--profil"], N, "5.2-4 (--profil : accepté, sans effet)"),
            (&["cliquer", "e5", "--voir"], N, "5.2-4 (--voir)"),
            (
                &[
                    "veille",
                    "--carte",
                    "--fenetre",
                    "X",
                    "--suivre",
                    "30",
                    "--json",
                ],
                N,
                "5.2-5",
            ),
            // Hors contrat : sans argument, aide, inconnue, verbes nouveaux.
            (&[], N, "aide (mode d'emploi v3)"),
            (&["aide"], N, "aide (mode d'emploi v3)"),
            (
                &["sous-commande-inconnue"],
                R,
                "« commande inconnue », dit par la commande elle-même",
            ),
            // Le navigateur de l'agent (vague 2) : verbes nouveaux, jamais confiés à l'ancien outil.
            (&["navigateur", "ouvrir", "https://exemple.invalid/"], N, "navigateur"),
            (&["navigateur", "liste"], N, "navigateur"),
            (&["navigateur", "detruire"], R, "navigateur mal formé"),
            (&["aller", "https://exemple.invalid/", "--onglet", "nouveau"], N, "navigateur"),
            (&["aller"], R, "navigateur mal formé"),
            (&["onglets"], N, "navigateur"),
            (&["onglet", "2"], N, "navigateur"),
            (&["retour"], N, "navigateur"),
            (&["avancer"], N, "navigateur"),
            (&["recharger"], N, "navigateur"),
            (&["envoyer", "e12", "/tmp/x.pdf"], N, "navigateur"),
            (&["envoyer", "12", "/tmp/x.pdf"], R, "navigateur, forme ancienne"),
            (&["telecharger", "e7", "--vers", "/tmp"], N, "navigateur"),
            (&["dialogue", "accepter"], N, "navigateur"),
            (&["dialogue"], R, "navigateur mal formé"),
            (&["page"], N, "navigateur"),
            (&["api", "capturer", "recherche"], N, "api"),
            (&["api", "capturer", "a b"], R, "api : nom illisible"),
            (&["api", "arreter"], N, "api"),
            (&["api", "liste"], N, "api"),
            (&["api", "voir"], N, "api"),
            (&["api", "voir", "20261203-214500", "3", "--valeurs"], N, "api"),
            (&["api", "appeler", "3", "--param", "q=doliprane", "--brut"], N, "api"),
            (&["api", "appeler", "20261203-214500", "3", "--ecrire"], N, "api"),
            (&["api", "appeler"], R, "api : numéro manquant"),
            (&["api", "appeler", "3", "--param", "sans-egal"], R, "api : --param NOM=VALEUR"),
            (&["api", "voir", "--ecrire"], R, "api : --ecrire va avec appeler"),
            (&["api", "detruire"], R, "api : sous-verbe inconnu"),
            // Garder un appel, le relancer quand on veut, l'oublier (03/12/2026).
            (&["api", "garder", "stock", "3"], N, "api garder NOM N"),
            (&["api", "garder", "stock", "20261203-214500", "3", "--param", "q=ibuprofene", "--remplacer"], N, "api garder NOM ID N"),
            (&["api", "garder", "stock"], R, "api garder : numéro manquant"),
            (&["api", "garder", "a b", "3"], R, "api garder : nom illisible"),
            (&["api", "garder", "stock", "3", "--ecrire"], R, "api garder : --ecrire ne se garde pas"),
            (&["api", "relancer", "stock"], N, "api relancer"),
            (&["api", "relancer", "stock", "--param", "q=aspirine", "--ecrire", "--brut", "--delai", "30"], N, "api relancer"),
            (&["api", "relancer"], R, "api relancer : nom manquant"),
            (&["api", "relancer", "stock", "--remplacer"], R, "api relancer : --remplacer va avec garder"),
            (&["api", "oublier", "stock"], N, "api oublier"),
            (&["api", "oublier", "stock", "autre"], R, "api oublier : un seul nom"),
            // Le chantier `ecran api` du 03/12/2026 (lots L1 à L8), relu par L9 : chaque forme nouvelle, et ses refus.
            (&["api", "liste", "--json"], N, "api liste --json"),
            (&["api", "politesse"], N, "L1 : api politesse"),
            (&["api", "politesse", "exemple.fr", "--reprendre"], N, "L1 : politesse SITE --reprendre (jugé à l'exécution)"),
            (&["api", "politesse", "--reprendre"], R, "L1 : --reprendre nomme UN site"),
            (&["api", "politesse", "a.fr", "b.fr"], R, "L1 : un seul site"),
            (&["api", "relancer", "stock", "--rendre"], N, "L0a : --rendre"),
            (&["api", "garder", "stock", "3", "--rendre"], R, "L0a : --rendre va avec appeler et relancer"),
            (&["api", "capturer", "boutique", "--site", "exemple.fr", "--site", "autre.fr:8443"], N, "L2 : --site répété"),
            (&["api", "capturer", "--site", "https://exemple.fr,exemple.org"], N, "L2 : --site a,b"),
            (&["api", "capturer", "--site", "fr"], R, "L2 : --site sur tout un domaine"),
            (&["api", "voir", "--site", "exemple.fr"], R, "L2 : --site va avec capturer"),
            (&["api", "relancer", "stock", "--champ", "paiements.0.{date,montant}"], N, "L3 : --champ"),
            (&["api", "relancer", "stock", "--champ", ""], N, "L3 : --champ '' (la réponse entière)"),
            (&["api", "garder", "stock", "3", "--champ", "resultats.*.nom"], N, "L3 : garder --champ"),
            (&["api", "garder", "stock", "3", "--champ", ""], R, "L3 : --champ '' sur garder"),
            (&["api", "relancer", "stock", "--csv", "resultats.*:{cip,nom}"], N, "L3 : --csv sur la sortie"),
            (&["api", "relancer", "stock", "--brut", "--champ", "a"], R, "L3 : --brut avec --champ"),
            (&["api", "relancer", "stock", "--champ", "a", "--csv", "l.*"], R, "L3 : --champ avec --csv"),
            (&["api", "garder", "stock", "3", "--csv", "l.*"], R, "L3 : --csv va avec appeler et relancer"),
            (&["api", "relancer", "stock", "--vers", "/tmp"], R, "L3 : --vers jamais dans /tmp"),
            (&["api", "relancer", "stock", "--pour", "mois=2024-12..2026-11"], N, "L4 : --pour mois"),
            (&["api", "relancer", "stock", "--pour", "cip=a,b,c", "--pause", "3"], N, "L4 : --pour liste, --pause"),
            (&["api", "appeler", "3", "--toutes-pages", "--max-pages", "30", "--liste", "resultats"], N, "L4 : --toutes-pages"),
            (&["api", "relancer", "stock", "--param", "mois=1", "--pour", "mois=1..3"], R, "L4 : --param et --pour sur le même nom"),
            (&["api", "relancer", "stock", "--pour", "n=5..1"], R, "L4 : bornes inversées"),
            (&["api", "relancer", "stock", "--pour", "n=1..3", "--toutes-pages"], R, "L4 : une série à la fois"),
            (&["api", "garder", "stock", "3", "--pour", "n=1..3"], R, "L4 : --pour va avec appeler et relancer"),
            (&["api", "relancer", "stock", "--max-pages", "500", "--toutes-pages"], R, "L4 : 100 pages au plus"),
            (&["api", "relancer", "stock", "--comparer"], N, "L5 : relancer --comparer"),
            (&["api", "relancer", "stock", "--comparer", "--valeurs"], N, "L5 : --comparer --valeurs"),
            (&["api", "relancer", "stock", "--comparer", "--brut"], R, "L5 : --comparer avec --brut"),
            (&["api", "appeler", "3", "--comparer"], R, "L5 : --comparer va avec relancer"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--heures", "8-20", "--quand", "evenements.0.code == LIV", "--etiquette", "colis"], N, "L5 : surveiller --toutes"),
            (&["api", "surveiller", "versements", "--a", "9h,14h30", "--jours", "lun-ven", "--champ", "versements.0.montant", "--volatil", "genere_a"], N, "L5 : surveiller --a"),
            (&["api", "surveiller", "colis", "--pause"], N, "L5 : surveiller --pause"),
            (&["api", "surveiller", "colis", "--reprendre"], N, "L5 : surveiller --reprendre"),
            (&["api", "surveiller", "colis", "--arreter"], N, "L5 : surveiller --arreter"),
            (&["api", "surveiller", "colis", "--toutes", "5min"], R, "L5 : un rythme sous 15 min"),
            (&["api", "surveiller", "colis"], R, "L5 : ni --toutes ni --a"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--etiquette", "Colis du Jour"], R, "L5 : étiquette mal formée"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--quand", "a.b ~ 3"], R, "L5 : --quand illisible"),
            (&["api", "surveiller", "colis", "--toutes", "1h", "--ecrire"], R, "L5 : jamais d'écriture surveillée"),
            (&["api", "surveillances"], N, "L5 : surveillances"),
            (&["api", "surveillances", "--json"], N, "L5 : surveillances --json"),
            (&["api", "surveillances", "--tour"], N, "L5 : le tour de la minuterie"),
            (&["api", "connexion", "colis"], N, "L5 : connexion NOM"),
            (&["api", "connexion"], R, "L5 : connexion sans nom"),
            (&["api", "dossier"], N, "L6 : dossier"),
            (&["api", "dossier", "20261203-214500"], N, "L6 : dossier ID"),
            (&["api", "dossier", "a", "b"], R, "L6 : une seule capture"),
            (&["api", "dossier", "--param", "q=1"], R, "L6 : aucune autre option"),
            (&["api", "mcp"], N, "L7 : le serveur MCP"),
            (&["api", "mcp", "--json"], R, "L7 : ni argument ni option"),
            (&["api", "mcp", "outil"], R, "L7 : ni argument ni option"),
            (&["api", "proposer", "panier", "--param", "cip=3400930000042", "--param", "quantite=2"], N, "L8 : proposer"),
            (&["api", "proposer", "panier", "--ecrire"], R, "L8 : c'est le feu vert qui fait partir"),
            (&["api", "proposer", "panier", "--pour", "q=1..3"], R, "L8 : jamais en série"),
            (&["api", "proposer"], R, "L8 : proposer sans nom"),
            (&["api", "bons"], N, "L8 : bons"),
            (&["api", "bons", "--json"], N, "L8 : bons --json"),
            (&["api", "bon", "voir", "b1a2b3c4d"], N, "L8 : bon voir BON"),
            (&["api", "bon", "b1a2b3c4d"], R, "L8 : bon voir BON"),
            (&["api", "executer", "b1a2b3c4d"], N, "L8 : executer BON (refusé à un agent : à l'exécution)"),
            (&["api", "executer"], R, "L8 : executer sans bon"),
            (&["api", "executer", "b1a2b3c4d", "--json"], R, "L8 : executer n'a pas de --json"),
            (&["api", "compacter", "20261203-214500"], N, "L9 : compacter ID (refusé à un agent : à l'exécution)"),
            (&["api", "compacter", "--avant", "90j", "--json"], N, "L9 : compacter --avant"),
            (&["api", "effacer", "20261203-214500", "--avec-appels"], N, "L9 : effacer ID --avec-appels"),
            (&["api", "effacer", "--avant", "30j"], N, "L9 : effacer --avant"),
            (&["api", "effacer"], R, "L9 : effacer sans capture"),
            (&["api", "effacer", "a", "--avant", "30j"], R, "L9 : une capture OU --avant"),
            (&["api", "compacter", "--avant", "90"], R, "L9 : un âge en jours (90j)"),
            (&["api", "compacter", "a", "--avec-appels"], R, "L9 : --avec-appels va avec effacer"),
            (&["api", "effacer", "../a"], R, "L9 : une capture, pas un chemin"),
            (&["attendre", "--url", "/compte", "--max", "20"], N, "navigateur"),
            (&["attendre", "--chargement"], N, "navigateur"),
            (&["attendre", "--url"], R, "navigateur mal formé (jamais confié à l'ancien outil)"),
            (&["aide", "cliquer"], N, "aide COMMANDE"),
            (&["--help"], N, "aide"),
            (&["journal"], N, "journal"),
            (&["journal", "--inconnue"], N, "journal : option jugée à l'exécution (message de l'ancien outil)"),
            (&["copier"], N, "copier (ctrl+c puis presse-papiers)"),
            (&["copier", "--texte", "abc"], N, "copier un texte"),
            (&["copier", "--stdin", "--texte", "abc"], R, "copier : sources exclusives"),
            (&["coller", "--dans", "Éditeur"], N, "coller (ctrl+v)"),
            (&["coller", "texte"], R, "coller : pas de texte (taper --coller)"),
            (&["presse-papiers"], N, "presse-papiers"),
            (&["presse-papiers", "--vider"], N, "presse-papiers --vider"),
            (&["presse-papiers", "--autre"], R, "presse-papiers : option inconnue"),
            (&["taper", "--stdin", "--coller", "--secret"], N, "collage d'un secret, presse-papiers vidé"),
            (&["taper", "abc", "--coller", "--secret"], R, "jamais un secret en argument"),
            (&["taper", "--stdin", "--secret"], R, "--secret sans --coller"),
            (&["cliquer", "e5", "--option-inconnue"], R, "cliquer est porté : plus rien n'est confié"),
            (&["survoler", "e1"], N, "verbe nouveau"),
            (&["survoler", "12"], N, "verbe nouveau, ancienne référence (résolue par le service)"),
            (&["survoler"], R, "verbe nouveau mal formé"),
            (&["vider", "e1"], N, "verbe nouveau"),
            (&["vider", "e1", "x"], R, "verbe nouveau mal formé"),
        ];
        let mut ecarts = vec![];
        for (args, attendu, source) in table {
            let vu = juger(args);
            if vu != *attendu {
                ecarts.push(format!(
                    "{args:?} ({source}) : attendu {attendu:?}, décidé {vu:?} — {:?}",
                    d(args)
                ));
            }
        }
        assert!(
            ecarts.is_empty(),
            "{} écart(s) :\n{}",
            ecarts.len(),
            ecarts.join("\n")
        );
        assert!(table.len() >= 120, "table : {} invocations", table.len());
    }

    #[test]
    fn traduction_des_formes_portees() {
        let a = action(&["cliquer", "1200", "640", "--sans-capture"]);
        assert_eq!(a.cible, Some(Cible::Point { x: 1200, y: 640 }));
        assert_eq!(
            a.geste,
            Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 1
            }
        );
        // `--coller` est porté (finitions du 12/11) : le texte passe par le presse-papiers, puis ctrl+v.
        let a = action(&["taper", "--stdin", "--coller", "--sans-capture", "--dans", "authentification"]);
        assert!(a.options.coller && !a.options.secret);
        assert_eq!(a.options.dans.as_deref(), Some("authentification"));
        let a = action(&[
            "taper",
            "--stdin",
            "--sans-capture",
            "--dans",
            "authentification",
        ]);
        assert_eq!(
            a.geste,
            Geste::Taper {
                texte: Saisie::Stdin
            }
        );
        assert!(!a.options.coller);
        assert_eq!(a.options.dans.as_deref(), Some("authentification"));
        assert_eq!(a.cible, None, "frappe dans la fenêtre désignée par --dans");
        let a = action(&["souris", "e12", "--lent"]);
        assert_eq!((a.geste, a.options.lent), (Geste::Survoler, true));
        match natif(&["lancer", "google-chrome", "--remote-debugging-port=9222"]) {
            Commande::Lancer { args, agrandir } => {
                assert_eq!(
                    args,
                    vec!["google-chrome", "--remote-debugging-port=9222"],
                    "tels quels"
                );
                assert!(agrandir);
            }
            autre => panic!("{autre:?}"),
        }
        match natif(&["regard", "--oeil", "--fenetre", "TPE"]) {
            Commande::Regard(Regard { oeil, fenetre, .. }) => {
                assert!(oeil && fenetre.as_deref() == Some("TPE"))
            }
            autre => panic!("{autre:?}"),
        }
        match natif(&["attendre", "6"]) {
            Commande::Attendre(Attente { duree, .. }) => assert_eq!(duree, Some(6.0)),
            autre => panic!("{autre:?}"),
        }
    }

    /// Une ligne de shell en mots : apostrophes, guillemets, barre oblique inverse ; un `#` en début de mot ouvre le
    /// commentaire.
    fn mots_shell(l: &str) -> Vec<String> {
        let (mut mots, mut cur, mut dans_mot) = (vec![], String::new(), false);
        let mut it = l.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '#' if !dans_mot => break,
                c if c.is_whitespace() => {
                    if dans_mot {
                        mots.push(std::mem::take(&mut cur));
                        dans_mot = false;
                    }
                }
                '\'' => {
                    dans_mot = true;
                    for x in it.by_ref() {
                        if x == '\'' {
                            break;
                        }
                        cur.push(x);
                    }
                }
                '"' => {
                    dans_mot = true;
                    while let Some(x) = it.next() {
                        match x {
                            '"' => break,
                            '\\' => cur.extend(it.next()),
                            x => cur.push(x),
                        }
                    }
                }
                '\\' => {
                    dans_mot = true;
                    cur.extend(it.next());
                }
                c => {
                    dans_mot = true;
                    cur.push(c);
                }
            }
        }
        if dans_mot {
            mots.push(cur);
        }
        mots
    }

    /// Lot L9 : le savoir des agents (`docs/agents/ecran-api.md`, et ses copies de `docs/bascule/` pour les lignes
    /// `ecran api …`) n'enseigne aucune commande fausse — chaque ligne `ecran …` d'un bloc de code est COMPRISE par la
    /// commande (les noms d'exemple en capitales remplacés) ; et il ne porte aucune valeur (balayage).
    #[test]
    #[ignore = "lit docs/, qui n'est pas publié"]
    fn la_doc_des_agents_n_enseigne_que_des_commandes_comprises() {
        let racine = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        let sources = [
            ("docs/agents/ecran-api.md", false),
            ("docs/bascule/AGENTS-pilotage.md", true),
            ("docs/bascule/skill-claude/SKILL.md", true),
            ("docs/bascule/skill-codex/SKILL.md", true),
            ("docs/bascule/skill-charli/SKILL.md", true),
        ];
        let (mut vues, mut ecarts) = (0, vec![]);
        for (fichier, copie) in sources {
            let texte = std::fs::read_to_string(format!("{racine}/{fichier}")).unwrap_or_else(|e| panic!("{fichier} : {e}"));
            // Aucune valeur : ni un long numéro (CIP, compte, dossier), ni un jeton, ni une adresse électronique.
            let chiffres = texte.split(|c: char| !c.is_ascii_digit()).map(str::len).max().unwrap_or(0);
            assert!(chiffres < 9, "{fichier} : un numéro de {chiffres} chiffres (une valeur ?)");
            assert!(!texte.contains("eyJ") && !texte.contains("Bearer "), "{fichier} : un jeton");
            let courriel = texte.char_indices().any(|(i, c)| {
                c == '@'
                    && texte[..i].chars().last().is_some_and(|p| p.is_alphanumeric())
                    && texte[i + 1..].split(|x: char| !(x.is_alphanumeric() || x == '.' || x == '-')).next().is_some_and(|d| d.contains('.'))
            });
            assert!(!courriel, "{fichier} : une adresse électronique");
            let mut dans_bloc = false;
            for (n, l) in texte.lines().enumerate() {
                let t = l.trim();
                if t.starts_with("```") {
                    dans_bloc = !dans_bloc && t.trim_start_matches('`').trim() == "bash";
                    continue;
                }
                if !dans_bloc || !t.starts_with("ecran ") {
                    continue;
                }
                let mots: Vec<String> = mots_shell(t)
                    .into_iter()
                    .skip(1)
                    .map(|m| match m.as_str() {
                        "NOM" => "produits".into(),
                        "ID" => "20261203-214500".into(),
                        "N" => "3".into(),
                        "BON" => "b1a2b3c4d".into(),
                        _ if m.starts_with("~/") => home.clone(),
                        _ => m,
                    })
                    .collect();
                if copie && mots.first().map(String::as_str) != Some("api") {
                    continue;
                }
                vues += 1;
                if let Decision::Refuser(m) = decider(&mots) {
                    ecarts.push(format!("{fichier}:{} « {t} » : {m}", n + 1));
                }
            }
            assert!(!dans_bloc, "{fichier} : un bloc de code non fermé");
        }
        assert!(ecarts.is_empty(), "{} commande(s) fausse(s) :\n{}", ecarts.len(), ecarts.join("\n"));
        assert!(vues >= 20, "{vues} lignes seulement : les blocs sont-ils lus ?");
        assert_eq!(mots_shell("ecran api relancer x --champ 'a.*.{b,c}' # commentaire"), ["ecran", "api", "relancer", "x", "--champ", "a.*.{b,c}"]);
        assert_eq!(mots_shell(r#"ecran a "b c" d\ e#f"#), ["ecran", "a", "b c", "d e#f"]);
    }

    /// Relecture finale du 04/12 (C37) : la référence dit la limite des gardes de `ecran api` là où elle les dit « pas
    /// une serrure » — la route HTTP du service elle-même (POST /navigateur avec le jeton du dossier d'état, lisible
    /// par tout agent du même compte) ne juge ni qui écrit ni qui lit —, et la règle 7 ne promet plus sans réserve
    /// qu'un `curl` direct est refusé.
    #[test]
    #[ignore = "lit docs/, qui n'est pas publié"]
    fn la_reference_dit_la_limite_de_la_route_http() {
        let texte = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/REFERENCE.md")).expect("REFERENCE.md");
        let lignes: Vec<&str> = texte.lines().collect();
        let autour = |i: usize| lignes[i.saturating_sub(3)..(i + 7).min(lignes.len())].join(" ");
        let serrures: Vec<usize> = (0..lignes.len()).filter(|i| lignes[*i].contains("pas une serrure")).collect();
        assert!(serrures.len() >= 4, "{} « pas une serrure » : le texte a-t-il changé ?", serrures.len());
        for i in serrures {
            assert!(autour(i).contains("route HTTP"), "REFERENCE.md:{} : « pas une serrure » sans la route HTTP du service", i + 1);
        }
        let limite = (0..lignes.len()).find(|i| lignes[*i].contains("POST /navigateur")).map(autour).unwrap_or_default();
        for mot in ["jeton", "même compte", "sans_valeurs", "ecrire"] {
            assert!(limite.contains(mot), "la limite de la route HTTP ne dit pas « {mot} » : {limite}");
        }
        let plat = texte.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(!plat.contains("un `curl` direct est refusé (401)."), "la règle 7 promet trop : refusé SANS le jeton seulement");
        assert!(plat.contains("un `curl` direct sans ce jeton est refusé (401)"), "la règle 7 : « sans ce jeton »");
    }

    #[test]
    fn table_complete_et_sans_doublon() {
        let mut vus = std::collections::HashSet::new();
        for p in PORTEES {
            assert!(vus.insert(p.commande), "doublon : {}", p.commande);
        }
        for v in crate::analyse::VERBES {
            assert!(portee(v).is_some(), "{v} absent de PORTEES");
        }
        // Les sous-commandes du contrat (cartes/05 § 2.2) : toutes présentes.
        for c in [
            "regard",
            "lire",
            "champs",
            "remplir",
            "cocher",
            "decocher",
            "choisir",
            "regler",
            "montrer",
            "glisser",
            "selection",
            "voir",
            "texte",
            "chercher",
            "cliquer",
            "taper",
            "touche",
            "captcha",
            "defiler",
            "souris",
            "attendre",
            "diff",
            "decrire",
            "fenetres",
            "fenetre",
            "lancer",
            "prendre",
            "rendre",
            "etat",
            "stop",
            "reprendre",
            "journal",
            "veille",
        ] {
            assert!(portee(c).is_some(), "{c} absent de PORTEES");
        }
        // Délégation zéro : toute la table est portée, et rien ne peut plus être dit « délégué ».
        for p in PORTEES {
            assert_eq!(p.statut, Portee, "{} doit être porté (plus aucune délégation)", p.commande);
        }
        assert_eq!(en_rust().len(), PORTEES.len());
    }
}
