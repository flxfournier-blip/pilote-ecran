//! Les actions : l'échelle des barreaux et la vérification (MODULE « gestes » — agent B). Signatures FIXÉES.
//!
//! Même contrat que la v3 Linux (`docs/INTERFACES.md` §§ 3-5) : une échéance unique (`--delai`, défaut 15 s, plafond
//! 120 s) ; trouver la cible (P2 UIA, puis P3 texte lu) puis agir (A1 UIA, puis A3 souris/clavier) ; `Livraison`
//! et `Effet` honnêtes (« peut-être parti » n'est JAMAIS rejoué) ; l'effet RELU après stabilité (800 ms, 3 lectures
//! égales) ; `--verifier "texte"` attendu après le geste ; enveloppe `ecran_commun::enveloppe::Enveloppe` remplie
//! (`resume`, `cible`, `chemin`, `preuves`, `apparus`, `suite`, `code_sortie`, `duree_ms`).
//!
//! Gardes, à CHAQUE action, avant tout envoi : `poste.controler(lecteur)` (STOP 3, autre agent 4, cadre absent 1) ;
//! la fenêtre visée doit être à l'agent (`Fenetre::a_agent`) ou nommée par `--dans "Titre"` (sous-chaîne du titre,
//! normalisée), sinon refus code 1 « fenêtre de l'utilisateur : lecture seule » ; fenêtre réduite → refus code 2
//! (`ecran fenetre "Titre"` d'abord) ; clic à la souris : hit-test `uia.au_point` → la cible (ou un descendant),
//! sinon refus « recouvert par … » ; un secret n'est jamais renvoyé ni journalisé (longueur seulement).
//!
//! Déroulé de `agir` (le seul endroit qui décide, comme `echelle.rs` de la v3) :
//! 1. forme de la requête ([`logique::valider`], code 1) et dossier d'état de la commande ;
//! 2. `poste.controler` (sauf lecture) ;
//! 3. la cible : `eN` → `cle_de` puis `uia.relire` À L'INSTANT (disparu → code 2) ; `@"texte"` → la carte de la
//!    fenêtre (`--dans`, sinon l'active), libellés notés par `modele::score_libelle` (nom, valeur des champs), les
//!    plus externes, n-ième occurrence ; à défaut P3, le texte lu sur la capture de la fenêtre (`image::chercher`) ;
//!    `X Y` → la fenêtre la plus en avant sous le point ; sans cible (`taper`, `touche`, `defiler`) → la fenêtre au
//!    premier plan ;
//! 4. les gardes de la fenêtre (propriété, réduite, élément désactivé, champ secret, destination d'un glisser) ;
//! 5. les barreaux permis par la source ([`logique::barreaux_action`]) : A1 UI Automation puis A3 souris/clavier,
//!    `poste.controler` relu avant CHAQUE barreau, la règle de descente [`logique::decider`] ;
//! 6. un succès est relu (fenêtres apparues, `--verifier`) ; tout est journalisé par `poste.journaliser` (jamais la
//!    valeur tapée : sa longueur).
//!
//! A3 : la fenêtre est activée et CONFIRMÉE ; un geste au pointeur vise le centre de la boîte relue à l'instant,
//! dans la fenêtre, après un hit-test ; une frappe va au champ mis au point (`uia` Focus, sinon un clic) et relu au
//! focus ; tout le geste tourne dans une tâche bloquante entre `poste.debut_geste()` et `poste.fin_geste()`, le STOP
//! (et l'échéance) relus entre chaque événement ; `--coller --secret` vide le presse-papiers après le collage.

#![allow(dead_code)]

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use ecran_commun::cible::Cible;
use ecran_commun::enveloppe::{Barreau, CibleVue, Code, Effet, Enveloppe, Livraison, Preuve, ResultatEtape};
use ecran_commun::geste::{Bouton, Geste, ModeRemplir, Sens};
use ecran_commun::requete::{Options, Requete};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::entrees::{self, ErreurEntree};
use crate::image;
use crate::modele::{normaliser, Boite, Fenetre, Hwnd, Noeud};
use crate::poste::Poste;
use crate::service::Etat;
use crate::uia::{ActionUia, ErreurUia};

use logique::{
    arreter, barreaux_action, choisir_rang, court, decider, delai_de, est_champ, etat_case, juger_saisie, valider,
    Attendu, Bilan, Candidat, Decision, Fin, Rang, Tentative, GRACE, LECTURES_EGALES, PAS, STABILITE,
};

// ---------------------------------------------------------------------------------------------------------------
// Logique pure : règles, enveloppes, choix. Sans appel système ni UIA : testée partout.

pub mod logique {
    //! Ce qui se décide sans toucher à l'écran : forme des requêtes, règle de descente, barreaux permis, choix des
    //! candidats, jugement d'une saisie, construction des enveloppes, garde des fenêtres de l'utilisateur.

    use std::collections::HashSet;
    use std::time::Duration;

    use ecran_commun::cible::{Cible, Zone};
    use ecran_commun::enveloppe::{
        Apparu, Barreau, CibleVue, Code, Effet, Enveloppe, EtapeChemin, Livraison, Preuve, ResultatEtape,
    };
    use ecran_commun::geste::{Geste, ModeRemplir, Saisie};
    use ecran_commun::requete::{Options, Requete};
    use tokio::time::Instant;

    use crate::entrees::logique::{analyser_combo, modificateurs_de};
    use crate::entrees::ErreurEntree;
    use crate::modele::{normaliser, score_libelle, Boite, Fenetre, Hwnd, Noeud};
    use crate::uia::ActionUia;

    /// Échéance par défaut d'une action, et son plafond.
    pub const DELAI_DEFAUT: Duration = Duration::from_secs(15);
    pub const DELAI_MAX: Duration = Duration::from_secs(120);
    /// Marge laissée à un barreau au-delà de l'échéance pour rendre lui-même « non envoyé » ; coupé après, il est
    /// « peut-être parti ».
    pub const GRACE: Duration = Duration::from_millis(300);
    /// « Relu inchangé » ne se conclut qu'après 800 ms et 3 lectures égales (pas de 100 ms).
    pub const STABILITE: Duration = Duration::from_millis(800);
    pub const LECTURES_EGALES: usize = 3;
    pub const PAS: Duration = Duration::from_millis(100);

    /// L'échéance d'une action : `--delai`, sinon 15 s, au plus 120 s.
    pub fn delai_de(o: &Options) -> Duration {
        o.delai_max_s
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| Duration::from_secs_f64(s.min(DELAI_MAX.as_secs_f64())))
            .unwrap_or(DELAI_DEFAUT)
            .min(DELAI_MAX)
    }

    /// Les 40 premiers caractères d'un titre (pour une suggestion de commande).
    pub fn court(titre: &str) -> String {
        titre.chars().take(40).collect()
    }

    // -----------------------------------------------------------------------------------------------------------
    // La cible.

    /// Une cible résolue.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Candidat {
        /// Qui l'a trouvée : P2 (UIA), P3 (texte lu) ; `None` : point donné, ou fenêtre de travail.
        pub source: Option<Barreau>,
        pub id: Option<String>,
        /// La clé UIA (`<hwnd>:<RuntimeId>`) : seulement pour une cible UIA.
        pub cle: Option<String>,
        pub fenetre: Option<Fenetre>,
        /// L'élément tel que relu (cible UIA).
        pub noeud: Option<Noeud>,
        pub boite: Option<Boite>,
        /// `point`, `fenêtre`, `texte lu` ou le rôle UIA.
        pub role: String,
        pub nom: String,
    }

    impl Candidat {
        /// Un élément UIA, avec sa fenêtre.
        pub fn de_noeud(n: &Noeud, fenetre: Option<Fenetre>) -> Self {
            Candidat {
                source: Some(Barreau::P2Atspi),
                id: (!n.id.is_empty()).then(|| n.id.clone()),
                cle: Some(n.cle.clone()),
                fenetre,
                noeud: Some(n.clone()),
                boite: n.boite,
                role: n.role.clone(),
                nom: n.nom.clone(),
            }
        }

        pub fn titre(&self) -> String {
            self.fenetre.as_ref().map(|f| f.titre.clone()).unwrap_or_default()
        }

        pub fn hwnd(&self) -> Option<Hwnd> {
            self.fenetre.as_ref().map(|f| f.hwnd)
        }

        /// Une ligne pour la liste des jumeaux d'une ambiguïté.
        pub fn ligne(&self) -> String {
            let mut s = format!("{} « {} »", if self.role.is_empty() { "?" } else { &self.role }, self.nom);
            if let Some(id) = &self.id {
                s.push_str(&format!(" ({id})"));
            }
            if let Some(b) = &self.boite {
                let (x, y) = b.centre();
                s.push_str(&format!(" — centre {x},{y}"));
            }
            s
        }

        /// Le nom de la source, pour l'enveloppe.
        pub fn source_lisible(&self) -> String {
            match self.source {
                Some(Barreau::P2Atspi) => "uia".into(),
                Some(b) => b.nom().into(),
                None if self.role == "point" => "point".into(),
                None => "fenêtre de travail".into(),
            }
        }
    }

    /// Le parent de chaque nœud (ordre de document et profondeur, comme les rend `uia::arbre`).
    pub fn parents(noeuds: &[Noeud]) -> Vec<Option<usize>> {
        let mut pile: Vec<usize> = vec![];
        let mut v = Vec::with_capacity(noeuds.len());
        for (i, n) in noeuds.iter().enumerate() {
            while pile.last().is_some_and(|&j| noeuds[j].profondeur >= n.profondeur) {
                pile.pop();
            }
            v.push(pile.last().copied());
            pile.push(i);
        }
        v
    }

    fn dans_zone(b: Option<Boite>, z: &Zone) -> bool {
        match b {
            Some(b) => {
                let (cx, cy) = b.centre();
                cx >= z.x && cy >= z.y && cx < z.x + z.l && cy < z.y + z.h
            }
            None => false,
        }
    }

    /// La valeur d'un champ peut-elle servir de libellé (`@"texte"`) ? Jamais celle d'un secret.
    fn valeur_libelle(n: &Noeud) -> Option<&str> {
        if n.est_secret() || !matches!(n.role.as_str(), "champ" | "document" | "liste déroulante" | "compteur") {
            return None;
        }
        n.valeur.as_deref()
    }

    /// Le score d'un nœud pour un libellé : son nom, ou la valeur d'un champ (jamais d'un secret).
    pub fn score_noeud(n: &Noeud, motif: &str) -> f64 {
        let s = score_libelle(&n.nom, motif);
        match valeur_libelle(n) {
            Some(v) => s.max(score_libelle(v, motif)),
            None => s,
        }
    }

    /// Les candidats d'un `@"texte"` dans un arbre : les nœuds au MEILLEUR score (exact > commence par > contient),
    /// dans la zone s'il y en a une ; un nœud dont un ancêtre est aussi candidat est écarté (le bouton « OK » plutôt
    /// que son texte « OK ») ; les éléments visibles avant ceux qui sont hors vue ; la racine (la fenêtre) jamais.
    /// Rend les indices, dans l'ordre du document.
    pub fn candidats_texte(noeuds: &[Noeud], motif: &str, zone: Option<&Zone>) -> Vec<usize> {
        let scores: Vec<f64> = noeuds
            .iter()
            .map(|n| {
                if n.profondeur == 0 || zone.is_some_and(|z| !dans_zone(n.boite, z)) {
                    0.0
                } else {
                    score_noeud(n, motif)
                }
            })
            .collect();
        let max = scores.iter().copied().fold(0.0, f64::max);
        if max <= 0.0 {
            return vec![];
        }
        let parents = parents(noeuds);
        let mut garde: Vec<usize> = (0..noeuds.len())
            .filter(|&i| scores[i] == max)
            .filter(|&i| {
                let mut p = parents[i];
                while let Some(j) = p {
                    if scores[j] == max {
                        return false;
                    }
                    p = parents[j];
                }
                true
            })
            .collect();
        if garde.iter().any(|&i| !noeuds[i].a_etat("hors vue")) {
            garde.retain(|&i| !noeuds[i].a_etat("hors vue"));
        }
        garde
    }

    /// Le choix parmi `k` candidats avec le rang `--n` (1 = le premier).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Rang {
        Aucun,
        Indice(usize),
        Ambigu,
        Hors(u32),
    }

    pub fn choisir_rang(k: usize, n: Option<u32>) -> Rang {
        match (k, n) {
            (0, _) => Rang::Aucun,
            (k, Some(r)) if r as usize > k || r == 0 => Rang::Hors(r),
            (_, Some(r)) => Rang::Indice(r as usize - 1),
            (1, None) => Rang::Indice(0),
            _ => Rang::Ambigu,
        }
    }

    /// La fenêtre la plus en avant, non réduite, dont la boîte contient le point.
    pub fn fenetre_au_point(fenetres: &[Fenetre], x: i32, y: i32) -> Option<&Fenetre> {
        fenetres.iter().filter(|f| !f.reduite && f.boite.contient(x, y)).min_by_key(|f| f.z)
    }

    // -----------------------------------------------------------------------------------------------------------
    // Les rôles et états.

    /// Un champ où l'on peut taper.
    pub fn est_champ(n: &Noeud) -> bool {
        if n.a_etat("lecture seule") || n.a_etat("désactivé") {
            return false;
        }
        match n.role.as_str() {
            "champ" | "document" => true,
            "liste déroulante" | "compteur" | "cellule" => n.a_motif("value"),
            _ => false,
        }
    }

    /// Un élément qu'une frappe ACTIONNERAIT (l'espace presse un bouton, coche une case…).
    pub fn role_actionnable(role: &str) -> bool {
        matches!(
            role,
            "bouton" | "case" | "radio" | "interrupteur" | "lien" | "élément de menu" | "menu" | "onglet"
                | "élément de liste" | "élément d'arbre"
        )
    }

    /// `remplir` sur un contrôle qui a son propre verbe.
    pub fn conseil_remplir(role: &str) -> Option<&'static str> {
        match role {
            "case" | "radio" | "interrupteur" => Some("cocher / decocher"),
            "curseur" => Some("regler"),
            "liste" => Some("choisir"),
            _ => None,
        }
    }

    /// Une case (ou ce qui se coche).
    pub fn role_cochable(n: &Noeud) -> bool {
        n.a_motif("toggle")
            || n.a_motif("selection_item")
            || matches!(n.role.as_str(), "case" | "radio" | "interrupteur" | "bouton" | "élément de menu")
    }

    /// L'état d'une case : « coché », « décoché », « mixte » ; un radio ou un élément sélectionnable : coché ⇔
    /// sélectionné. `None` : l'élément ne le dit pas.
    pub fn etat_case(n: &Noeud) -> Option<&'static str> {
        if n.a_etat("coché") {
            Some("coché")
        } else if n.a_etat("mixte") {
            Some("mixte")
        } else if n.a_etat("décoché") {
            Some("décoché")
        } else if n.a_motif("selection_item") {
            Some(if n.a_etat("sélectionné") { "coché" } else { "décoché" })
        } else {
            None
        }
    }

    /// Les primitives UIA d'un clic gauche simple, dans l'ordre d'essai.
    pub fn primitives_clic(n: &Noeud) -> Vec<ActionUia> {
        let mut v = vec![];
        if n.a_motif("invoke") {
            v.push(ActionUia::Invoquer);
        } else if n.a_motif("toggle") {
            v.push(ActionUia::Basculer);
        } else if n.a_motif("selection_item") {
            v.push(ActionUia::Selectionner);
        } else if n.a_motif("expand") {
            v.push(if n.a_etat("déplié") { ActionUia::Replier } else { ActionUia::Deplier });
        }
        if n.a_motif("legacy") {
            v.push(ActionUia::ActionParDefaut);
        }
        v
    }

    /// Un nombre lu dans une valeur (`85`, `85,5 %`, `-3`).
    pub fn nombre_de(s: &str) -> Option<f64> {
        let t: String = s
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | ',' | '.' | ' ' | '\u{a0}' | '\u{202f}'))
            .filter(|c| !c.is_whitespace() && *c != '\u{202f}')
            .map(|c| if c == ',' { '.' } else { c })
            .collect();
        t.parse().ok()
    }

    /// Une valeur réglée est-elle conforme ? (tolérance d'arrondi : 0,5 %)
    pub fn regle_conforme(lu: f64, voulu: f64) -> bool {
        (lu - voulu).abs() <= (voulu.abs() * 0.005).max(1e-6)
    }

    /// Comparaison de saisie : espaces insécables et fins de ligne unifiés, espaces de bord ignorés.
    pub fn normaliser_saisie(s: &str) -> String {
        s.replace(['\u{a0}', '\u{202f}'], " ").replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
    }

    // -----------------------------------------------------------------------------------------------------------
    // Les gardes.

    /// `--dans "Titre"` désigne-t-il cette fenêtre ? (sous-chaîne du titre, normalisée)
    pub fn dans_correspond(titre: &str, dans: &str) -> bool {
        let d = normaliser(dans);
        !d.is_empty() && normaliser(titre).contains(&d)
    }

    /// La règle des fenêtres de l'utilisateur : la fenêtre est à l'agent (`ecran lancer`), ou nommée par `--dans`.
    /// `--dans` qui ne désigne pas la fenêtre de la cible est un refus, même pour une fenêtre de l'agent.
    pub fn garde_propriete(f: &Fenetre, dans: Option<&str>) -> Result<(), Fin> {
        match dans.map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) if dans_correspond(&f.titre, d) => Ok(()),
            Some(d) => Err(Fin::usage(format!("fenêtre « {} » ≠ « {d} » (--dans) : rien n'est envoyé", f.titre))
                .avec_suite(format!("`ecran fenetre \"{d}\"` d'abord, ou vise une cible de cette fenêtre"))),
            None if f.a_agent => Ok(()),
            None => Err(Fin::usage(format!(
                "« {} » est une fenêtre de l'utilisateur : lecture seule — `--dans \"{}\"` à sa demande",
                f.titre,
                court(&f.titre)
            ))
            .avec_suite(
                "`ecran lancer …` ouvre une fenêtre à toi ; `--dans` seulement si l'utilisateur te l'a demandé",
            )),
        }
    }

    /// La suite d'un refus du poste.
    pub fn suite_refus_poste(code: Code) -> Option<String> {
        match code {
            Code::Stop => Some(
                "l'utilisateur a repris la main (STOP) : arrête-toi et parle-lui ; `ecran reprendre` seulement à sa demande"
                    .into(),
            ),
            Code::Reserve => Some("attends qu'il fasse `ecran stop`, ou demande à l'utilisateur d'arbitrer".into()),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // La forme de la requête.

    /// La forme de la requête, avant tout (code 1 sinon) : rien n'est parti.
    pub fn valider(req: &Requete) -> Result<(), String> {
        let o = &req.options;
        let g = &req.geste;
        if let Geste::Attendre { .. } = g {
            return Err("attendre ne passe pas par /agir : `ecran attendre` (route /attendre)".into());
        }
        if let Some(Saisie::Stdin) = g.saisie() {
            return Err("le texte de --stdin doit être lu par la commande avant l'appel au service".into());
        }
        if o.coller && !matches!(g, Geste::Taper { .. }) {
            return Err("--coller ne va qu'avec `taper` (le texte passe par le presse-papiers, puis ctrl+v)".into());
        }
        if o.secret && !o.coller {
            return Err("--secret sur `taper` ne va qu'avec --coller (le presse-papiers est vidé après le collage) ; pour un champ : `remplir eN --stdin --secret`".into());
        }
        if let Geste::Taper { texte } = g {
            if !o.multiligne && !o.coller && texte.texte().is_some_and(|t| t.contains('\n') || t.contains('\r')) {
                return Err("saut de ligne dans `taper` : au clavier il partirait comme Entrée et validerait le formulaire (ou enverrait le message) — rien n'est tapé ; `taper --multiligne` dans un éditeur ou une zone de texte (les sauts de ligne partent alors comme Entrée, exprès), `--entree` ou `touche Return` pour valider".into());
            }
        }
        if let Some(z) = o.zone {
            return Err(format!("--zone {} : il n'y a ni barre du haut ni dock à viser sous Windows (non porté)", z.mot()));
        }
        if g.exige_cible() && req.cible.is_none() {
            return Err(format!("{} demande une cible (eN, @\"texte\" ou X Y)", g.verbe()));
        }
        match &req.cible {
            Some(Cible::Ancienne { brute }) => {
                return Err(format!(
                    "forme de cible ancienne « {brute} » : non portée sous Windows — vise un eN, @\"texte\" ou X Y"
                ))
            }
            Some(Cible::Texte { n: Some(0), .. }) => return Err("--n commence à 1".into()),
            Some(Cible::Texte { motif, .. }) if motif.trim().is_empty() => return Err("@\"texte\" vide".into()),
            _ => {}
        }
        match g {
            Geste::Glisser { vers: Cible::Ancienne { brute } } => {
                return Err(format!("destination ancienne « {brute} » non portée"))
            }
            Geste::Glisser { vers: Cible::Texte { .. } } => {
                return Err("glisser vers @\"texte\" : vise la destination par un eN ou X Y".into())
            }
            Geste::Cliquer { nombre, .. } if !(1..=3).contains(nombre) => {
                return Err(format!("nombre de clics invalide : {nombre} (1 à 3)"))
            }
            Geste::Defiler { quantite, .. } if !(1..=50).contains(quantite) => {
                return Err(format!("defiler : {quantite} cran(s), de 1 à 50"))
            }
            Geste::Regler { valeur } if !valeur.is_finite() => return Err(format!("regler : valeur invalide {valeur}")),
            Geste::Touche { combos } => {
                if combos.is_empty() {
                    return Err("aucune touche donnée".into());
                }
                for c in combos {
                    analyser_combo(c).map_err(|e| format!("touche : {e} — rien n'est parti"))?;
                }
            }
            _ => {}
        }
        if let Some(d) = o.delai_max_s {
            if !d.is_finite() || d <= 0.0 {
                return Err(format!("--delai invalide : {d}"));
            }
        }
        if !o.avec.is_empty() {
            if !matches!(g, Geste::Cliquer { .. }) {
                return Err("--avec ne va qu'avec `cliquer` (modificateurs tenus pendant le clic)".into());
            }
            modificateurs_de(&o.avec)?;
        }
        if let Some(p) = &o.puis {
            if !matches!(g, Geste::Taper { .. } | Geste::Remplir { .. }) {
                return Err("--entree / --tab ne vont qu'avec `taper` et `remplir`".into());
            }
            analyser_combo(p).map_err(|e| format!("--entree / --tab : {e}"))?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------------------------
    // Tentatives et règle de descente.

    /// Le résultat d'un essai de geste par un barreau d'action.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Tentative {
        pub livraison: Livraison,
        pub effet: Effet,
        pub raison: String,
        pub preuves: Vec<Preuve>,
        /// Pour `effet == Refuse` : le code à rendre (3 STOP, 1 usage ; 2 par défaut).
        pub code_refus: Option<Code>,
        /// Texte lu (`lire`), jamais une valeur secrète.
        pub lu: Option<String>,
    }

    impl Tentative {
        fn base(livraison: Livraison, effet: Effet, raison: String) -> Self {
            Tentative { livraison, effet, raison, preuves: vec![], code_refus: None, lu: None }
        }

        /// Rien n'est parti (preuve) : l'échelle peut descendre.
        pub fn non_envoye(raison: impl Into<String>) -> Self {
            Tentative::base(Livraison::NonEnvoye, Effet::SansEffetProbable, raison.into())
        }

        /// Envoyé ; `effet` d'après la relecture.
        pub fn envoye(effet: Effet, raison: impl Into<String>) -> Self {
            Tentative::base(Livraison::Envoye, effet, raison.into())
        }

        /// Peut-être parti : l'échelle s'arrête, rien n'est rejoué.
        pub fn peut_etre(raison: impl Into<String>) -> Self {
            Tentative::base(Livraison::PeutEtreEnvoye, Effet::EnvoyeNonVerifie, raison.into())
        }

        /// Déjà dans l'état voulu (relu AVANT d'agir) : aucun geste.
        pub fn deja_fait(raison: impl Into<String>) -> Self {
            Tentative::base(Livraison::NonEnvoye, Effet::DejaFait, raison.into())
        }

        /// Refus (rien n'est parti) : l'échelle s'arrête.
        pub fn refus(code: Code, raison: impl Into<String>) -> Self {
            let mut t = Tentative::base(Livraison::NonEnvoye, Effet::Refuse, raison.into());
            t.code_refus = Some(code);
            t
        }

        /// Une lecture réussie (`lire`) : rien n'est parti, le texte est là.
        pub fn lu(texte: String, raison: impl Into<String>) -> Self {
            let n = texte.chars().count();
            let mut t = Tentative::base(Livraison::NonEnvoye, Effet::Verifie, raison.into());
            t.preuves.push(Preuve::new("relu", format!("{n} caractère(s) lus")));
            t.lu = Some(texte);
            t
        }

        pub fn avec_preuve(mut self, quoi: &str, detail: impl Into<String>) -> Self {
            self.preuves.push(Preuve::new(quoi, detail));
            self
        }

        /// Place des preuves d'AVANT le geste (fenêtre activée, hit-test…) après celles qui jugent l'effet : la
        /// première preuve d'un « vérifié » reste celle de la relecture.
        pub fn avec_contexte(mut self, contexte: Vec<Preuve>) -> Self {
            if self.effet == Effet::Verifie && !self.preuves.is_empty() {
                self.preuves.extend(contexte);
            } else {
                let mut p = contexte;
                p.append(&mut self.preuves);
                self.preuves = p;
            }
            self
        }
    }

    /// Ce que l'orchestrateur fait d'une tentative.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Decision {
        Reussi,
        Descendre,
        Arreter(Code),
    }

    /// LA règle de descente (celle de la v3) : on ne descend que sur `NonEnvoye`, ou sur « envoyé, relu inchangé »
    /// d'un geste idempotent ; jamais sur `PeutEtreEnvoye` ; un refus arrête tout ; un geste à état n'est un succès
    /// que relu conforme.
    pub fn decider(geste: &Geste, t: &Tentative) -> Decision {
        if t.effet == Effet::Refuse {
            let code = t.code_refus.unwrap_or(Code::Introuvable);
            let code = if code.est_arret() && t.livraison != Livraison::NonEnvoye { Code::Introuvable } else { code };
            return Decision::Arreter(code);
        }
        match t.livraison {
            Livraison::NonEnvoye => match t.effet {
                Effet::DejaFait | Effet::Verifie => Decision::Reussi,
                _ => Decision::Descendre,
            },
            Livraison::Envoye => match t.effet {
                Effet::Verifie | Effet::DejaFait => Decision::Reussi,
                Effet::EnvoyeNonVerifie if geste.exige_relecture() => Decision::Arreter(Code::Introuvable),
                Effet::EnvoyeNonVerifie => Decision::Reussi,
                Effet::SansEffetProbable if geste.idempotent() => Decision::Descendre,
                _ => Decision::Arreter(Code::Introuvable),
            },
            Livraison::PeutEtreEnvoye => Decision::Arreter(Code::Introuvable),
        }
    }

    /// Les barreaux d'action permis selon la source qui a trouvé la cible : une cible lue sur l'image ne s'actionne
    /// qu'à la souris ; un point, ou la fenêtre de travail, qu'au vrai clavier / à la vraie souris.
    pub fn barreaux_action(source: Option<Barreau>) -> &'static [Barreau] {
        match source {
            Some(Barreau::P2Atspi) | Some(Barreau::A1Atspi) => &[Barreau::A1Atspi, Barreau::A3Physique],
            Some(Barreau::P3Texte) | Some(Barreau::A4PhysiqueTexte) => &[Barreau::A4PhysiqueTexte],
            _ => &[Barreau::A3Physique],
        }
    }

    /// Un geste d'`entrees` arrêté ou refusé, dit honnêtement. `arret` : le STOP du poste était posé ; `unite` :
    /// « caractère(s) », « événement(s) »…
    pub fn tentative_de_entree(e: &ErreurEntree, arret: bool, unite: &str) -> Tentative {
        let cause = if arret { "STOP posé par l'utilisateur" } else { "échéance atteinte" };
        match e {
            ErreurEntree::Refuse(r) => Tentative::refus(Code::Introuvable, r.clone()),
            ErreurEntree::Arrete { envoyes: 0, .. } if arret => {
                Tentative::refus(Code::Stop, "STOP posé par l'utilisateur : rien n'est parti")
            }
            ErreurEntree::Arrete { envoyes: 0, .. } => {
                Tentative::non_envoye("échéance atteinte avant le geste : rien n'est parti")
            }
            ErreurEntree::Arrete { envoyes, total } => {
                Tentative::envoye(Effet::Partiel, format!("{cause} en route : {envoyes} {unite} sur {total} partis"))
            }
            ErreurEntree::Bloque { envoyes: 0, raison, .. } => {
                Tentative::non_envoye(format!("{raison} : rien n'est parti"))
            }
            ErreurEntree::Bloque { envoyes, total, raison } => {
                Tentative::envoye(Effet::Partiel, format!("{envoyes} {unite} sur {total} partis, puis : {raison}"))
            }
        }
    }

    /// Ce qu'une saisie doit donner dans le champ.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Attendu<'a> {
        /// Le champ contient exactement ce texte (remplir).
        Exact(&'a str),
        /// Le champ contient ce texte, et a changé (taper).
        Contient(&'a str),
    }

    /// Juge une frappe d'après le champ relu avant / après, SANS jamais recopier ce qui a été tapé ni ce qui est lu
    /// (des comptes seulement). `stable` : la relecture d'après est stable (800 ms, 3 lectures égales).
    pub fn juger_saisie(
        mut t: Tentative,
        attendu: Attendu<'_>,
        avant: Option<&str>,
        apres: Option<&str>,
        stable: bool,
    ) -> Tentative {
        let Some(apres) = apres else {
            return t.avec_preuve("relu", "contenu du champ non relu (l'application ne l'expose pas)");
        };
        let tape = match attendu {
            Attendu::Exact(s) | Attendu::Contient(s) => s,
        };
        let n_tape = tape.chars().count();
        let n_apres = apres.chars().count();
        let (a, s) = (normaliser_saisie(apres), normaliser_saisie(tape));
        let conforme = match attendu {
            Attendu::Exact(_) => a == s,
            Attendu::Contient(_) => a.contains(&s) && avant.map(normaliser_saisie).as_deref() != Some(a.as_str()),
        };
        let preuves = std::mem::take(&mut t.preuves);
        let avec = |v: Tentative, quoi: &str, detail: String| {
            let mut v = v.avec_preuve(quoi, detail);
            v.preuves.extend(preuves.iter().cloned());
            v
        };
        if conforme {
            let detail = if n_tape == 0 {
                "champ relu vide".to_string()
            } else {
                format!("champ relu : les {n_tape} caractère(s) y sont")
            };
            return avec(Tentative::envoye(Effet::Verifie, "saisie relue conforme"), "relu", detail);
        }
        if !stable {
            return avec(
                Tentative::envoye(Effet::EnvoyeNonVerifie, "saisie envoyée ; relecture du champ pas encore stable à l'échéance"),
                "relu",
                format!("{n_apres} caractère(s) relus, en mouvement"),
            );
        }
        if avant.map(normaliser_saisie) == Some(a.clone()) {
            return avec(
                Tentative::envoye(Effet::SansEffetProbable, "saisie envoyée, champ relu inchangé"),
                "relu",
                "le champ n'a pas changé".into(),
            );
        }
        let base = match attendu {
            Attendu::Exact(_) => 0,
            Attendu::Contient(_) => avant.map(|x| x.chars().count()).unwrap_or(0),
        };
        let arrives = n_apres.saturating_sub(base);
        if arrives < n_tape {
            return avec(
                Tentative::envoye(Effet::Partiel, format!("relu : environ {arrives} caractère(s) arrivés sur {n_tape}")),
                "relu",
                format!("{arrives} caractère(s) sur {n_tape} retrouvés dans le champ"),
            );
        }
        avec(
            Tentative::envoye(
                Effet::EnvoyeNonVerifie,
                "saisie envoyée, champ relu différent de ce qui a été tapé (l'application transforme ?)",
            ),
            "relu",
            format!("{n_apres} caractère(s) relus, {n_tape} tapés"),
        )
    }

    // -----------------------------------------------------------------------------------------------------------
    // L'enveloppe.

    /// Une fin anticipée (avant ou pendant la recherche de la cible, ou sur une garde).
    #[derive(Clone, Debug, PartialEq)]
    pub enum Fin {
        Finir { resume: String, effet: Effet, code: Code, suite: Option<String> },
        Delai { barreau: Barreau, quand: String },
    }

    impl Fin {
        /// Erreur d'usage (code 1), rien n'est parti.
        pub fn usage(resume: impl Into<String>) -> Fin {
            Fin::Finir { resume: resume.into(), effet: Effet::Refuse, code: Code::Usage, suite: None }
        }

        /// Introuvable, ambigu, disparu (code 2), rien n'est parti.
        pub fn introuvable(resume: impl Into<String>, suite: Option<String>) -> Fin {
            Fin::Finir { resume: resume.into(), effet: Effet::SansEffetProbable, code: Code::Introuvable, suite }
        }

        /// Refus d'un garde-fou ou d'une cible impropre.
        pub fn refus(code: Code, resume: impl Into<String>, suite: Option<String>) -> Fin {
            Fin::Finir { resume: resume.into(), effet: Effet::Refuse, code, suite }
        }

        pub fn avec_suite(self, s: impl Into<String>) -> Fin {
            match self {
                Fin::Finir { resume, effet, code, .. } => Fin::Finir { resume, effet, code, suite: Some(s.into()) },
                d => d,
            }
        }

        /// Pour les routes qui rendent `(code, message)` : le message, puis la suite.
        pub fn en_reponse(self) -> (Code, String) {
            match self {
                Fin::Finir { resume, code, suite, .. } => match suite {
                    Some(s) => (code, format!("{resume}\n  → {s}")),
                    None => (code, resume),
                },
                Fin::Delai { quand, .. } => (Code::Introuvable, format!("délai dépassé {quand}")),
            }
        }
    }

    /// Ce que l'action accumule en descendant l'échelle.
    pub struct Bilan<'a> {
        pub req: &'a Requete,
        pub debut: Instant,
        pub secs: f64,
        pub chemin: Vec<EtapeChemin>,
        pub preuves: Vec<Preuve>,
        pub apparus: Vec<Apparu>,
        pub livraison: Livraison,
        pub cible: Option<CibleVue>,
        pub capture: Option<String>,
        pub lu: Option<String>,
    }

    impl<'a> Bilan<'a> {
        pub fn nouveau(req: &'a Requete, debut: Instant) -> Self {
            Bilan {
                req,
                debut,
                secs: delai_de(&req.options).as_secs_f64(),
                chemin: vec![],
                preuves: vec![],
                apparus: vec![],
                livraison: Livraison::NonEnvoye,
                cible: None,
                capture: None,
                lu: None,
            }
        }

        pub fn etape(&mut self, barreau: Barreau, resultat: ResultatEtape, raison: impl Into<String>) {
            self.chemin.push(EtapeChemin { barreau, resultat, raison: raison.into(), livraison: None, effet: None });
        }

        pub fn etape_action(&mut self, barreau: Barreau, t: &Tentative) {
            let resultat = match (t.livraison, t.effet) {
                (_, Effet::Refuse) => ResultatEtape::Refuse,
                (Livraison::PeutEtreEnvoye, _) => ResultatEtape::PeutEtreEnvoye,
                (Livraison::NonEnvoye, Effet::DejaFait | Effet::Verifie) => ResultatEtape::Reussi,
                (Livraison::NonEnvoye, _) => ResultatEtape::NonEnvoye,
                (Livraison::Envoye, Effet::SansEffetProbable) => ResultatEtape::SansEffet,
                (Livraison::Envoye, Effet::Partiel) => ResultatEtape::Partiel,
                (Livraison::Envoye, _) => ResultatEtape::Reussi,
            };
            self.livraison = self.livraison.max(t.livraison);
            self.chemin.push(EtapeChemin {
                barreau,
                resultat,
                raison: t.raison.clone(),
                livraison: Some(t.livraison),
                effet: Some(t.effet),
            });
            self.preuves.extend(t.preuves.iter().cloned());
            if t.lu.is_some() {
                self.lu = t.lu.clone();
            }
        }

        /// « « Valider » (e12) », « « OK » », « (100, 200) », ou rien (fenêtre de travail).
        pub fn desc(&self) -> String {
            if let Some(c) = &self.cible {
                if !c.nom.trim().is_empty() && c.role != "point" && c.role != "fenêtre" {
                    return match &c.reference {
                        Some(r) => format!("« {} » ({r})", c.nom),
                        None => format!("« {} »", c.nom),
                    };
                }
            }
            match &self.req.cible {
                Some(Cible::Texte { motif, .. }) => format!("« {motif} »"),
                Some(c) => c.decrire(),
                None => String::new(),
            }
        }

        /// « cliquer e12 », « taper » : le verbe et la cible, pour les phrases d'échec.
        pub fn quoi(&self) -> String {
            let d = self.desc();
            if d.is_empty() {
                self.req.geste.verbe().to_string()
            } else {
                format!("{} {d}", self.req.geste.verbe())
            }
        }

        pub fn finir(self, resume: String, effet: Effet, code: Code, suite: Option<String>) -> Enveloppe {
            let mut e = Enveloppe::pour(self.req.geste.verbe());
            e.resume = resume;
            e.cible = self.cible;
            e.livraison = self.livraison;
            e.effet = effet;
            e.chemin = self.chemin;
            e.preuves = self.preuves;
            e.apparus = self.apparus;
            e.suite = suite;
            e.capture = self.capture;
            e.code_sortie = code;
            e.duree_ms = self.debut.elapsed().as_millis() as u64;
            e.lu = self.lu;
            debug_assert!(e.coherente().is_ok(), "{:?} : {:?}", e.coherente(), e);
            e
        }

        /// Une fin anticipée ; un arrêt de garde-fou après un envoi devient un code 2 (jamais ⛔ après un envoi).
        pub fn conclure(self, fin: Fin) -> Enveloppe {
            match fin {
                Fin::Finir { resume, effet, code, suite } => {
                    let code =
                        if code.est_arret() && self.livraison != Livraison::NonEnvoye { Code::Introuvable } else { code };
                    self.finir(resume, effet, code, suite)
                }
                Fin::Delai { barreau, quand } => self.delai(barreau, &quand),
            }
        }

        pub fn delai(mut self, barreau: Barreau, quand: &str) -> Enveloppe {
            let secs = self.secs;
            self.etape(barreau, ResultatEtape::Delai, format!("échéance de {secs:.1} s atteinte {quand}"));
            let parti = self.livraison != Livraison::NonEnvoye;
            let resume = format!(
                "{} : délai de {secs:.1} s dépassé{}",
                self.quoi(),
                if parti { "" } else { ", rien n'est parti" }
            );
            let effet = if parti { Effet::EnvoyeNonVerifie } else { Effet::SansEffetProbable };
            self.finir(
                resume,
                effet,
                Code::Introuvable,
                Some("relis l'écran (`ecran regard`) ; `--delai S` pour laisser plus de temps".into()),
            )
        }
    }

    /// La phrase d'un succès (jamais la valeur tapée : sa longueur).
    pub fn phrase_succes(req: &Requete, desc: &str, deja: bool) -> String {
        if deja {
            return format!("{} : déjà fait, aucun geste envoyé", if desc.is_empty() { req.geste.verbe() } else { desc });
        }
        let dans = if desc.is_empty() { String::new() } else { format!(" {desc}") };
        match &req.geste {
            Geste::Taper { texte } => {
                let n = texte.longueur().unwrap_or(0);
                let dans = if desc.is_empty() { String::new() } else { format!(" dans {desc}") };
                let colle = if req.options.coller { " (collés)" } else { "" };
                format!("tapé {n} caractère(s){colle}{dans}")
            }
            Geste::Touche { combos } => format!("touche envoyée : {}", combos.join(" ")),
            Geste::Remplir { valeur, secret, mode, .. } => {
                if *mode == ModeRemplir::Vider {
                    return format!("vidé{dans}");
                }
                let n = valeur.longueur().unwrap_or(0);
                let s = if *secret { ", secret" } else { "" };
                format!("{}{dans} ({n} caractère(s){s})", req.geste.participe())
            }
            Geste::Choisir { option } => {
                format!("choisi « {option} »{}", if desc.is_empty() { String::new() } else { format!(" dans {desc}") })
            }
            Geste::Regler { valeur } => format!("réglé{dans} à {valeur}"),
            Geste::Attendre { texte: Some(t), disparu, .. } => {
                if *disparu {
                    format!("« {t} » a disparu")
                } else {
                    format!("vu « {t} »")
                }
            }
            _ => format!("{}{dans}", req.geste.participe()),
        }
    }

    /// L'arrêt de l'échelle sur une tentative (refus, peut-être parti, sans effet non idempotent, partiel).
    pub fn arreter(b: Bilan<'_>, t: &Tentative, code: Code) -> Enveloppe {
        let quoi = b.quoi();
        let (resume, suite) = match (t.effet, t.livraison) {
            (Effet::Refuse, _) if code == Code::Stop => (format!("{quoi} : {}", t.raison), suite_refus_poste(code)),
            (Effet::Refuse, _) => (
                format!("{quoi} refusé : {}", t.raison),
                Some("relis l'écran (`ecran regard`) : l'élément n'accepte pas ce geste".to_string()),
            ),
            (_, Livraison::PeutEtreEnvoye) => (
                format!("{quoi} : peut-être parti, effet inconnu ({})", t.raison),
                Some("relis l'écran (`ecran regard`) avant de refaire : le geste est peut-être parti".to_string()),
            ),
            (Effet::Partiel, _) => (
                format!("{quoi} : fait en partie seulement ({})", t.raison),
                Some("relis la valeur (`ecran lire eN`) avant de compléter".to_string()),
            ),
            (Effet::EnvoyeNonVerifie, Livraison::Envoye) => (
                format!("{quoi} : envoyé, NON relu conforme ({})", t.raison),
                Some(
                    "relis ce qui est réellement affiché (`ecran lire eN` ou `ecran regard`) avant de continuer : le geste est parti"
                        .to_string(),
                ),
            ),
            _ => (
                format!("{quoi} : envoyé, sans effet relu ({})", t.raison),
                Some("relis l'écran (`ecran regard`) avant de refaire : le geste est parti".to_string()),
            ),
        };
        b.finir(resume, t.effet, code, suite)
    }

    // -----------------------------------------------------------------------------------------------------------
    // Vérification : occurrences d'un texte, fenêtres apparues.

    /// Le nœud montre-t-il ce texte ? (nom, ou valeur d'un champ qui n'est pas un secret)
    pub fn montre(n: &Noeud, motif: &str) -> bool {
        let m = normaliser(motif);
        if m.is_empty() {
            return false;
        }
        normaliser(&n.nom).contains(&m)
            || (!n.est_secret() && n.valeur.as_deref().is_some_and(|v| normaliser(v).contains(&m)))
    }

    /// Le premier nœud qui montre ce texte (ordre du document).
    pub fn trouver_texte<'n>(noeuds: &'n [Noeud], motif: &str) -> Option<&'n Noeud> {
        noeuds.iter().find(|n| montre(n, motif))
    }

    fn signature(hwnd: Hwnd, n: &Noeud) -> String {
        let valeur = if n.est_secret() { "" } else { n.valeur.as_deref().unwrap_or("") };
        format!("{hwnd}|{}|{}|{valeur}", n.cle, n.nom)
    }

    /// Les occurrences d'un texte (élément et contenu) : une occurrence d'AVANT le geste ne prouve rien.
    pub fn occurrences(noeuds: &[Noeud], motif: &str, hwnd: Hwnd) -> HashSet<String> {
        noeuds.iter().filter(|n| montre(n, motif)).map(|n| signature(hwnd, n)).collect()
    }

    /// La première occurrence qui n'était pas là avant le geste.
    pub fn premiere_nouvelle<'n>(
        noeuds: &'n [Noeud],
        motif: &str,
        deja: &HashSet<String>,
        hwnd: Hwnd,
    ) -> Option<&'n Noeud> {
        noeuds.iter().find(|n| montre(n, motif) && !deja.contains(&signature(hwnd, n)))
    }

    /// Les fenêtres apparues depuis la photo d'avant (rien si la photo n'a pas pu être prise).
    pub fn apparus(avant: &HashSet<Hwnd>, apres: &[Fenetre]) -> Vec<Apparu> {
        if avant.is_empty() {
            return vec![];
        }
        apres
            .iter()
            .filter(|f| !avant.contains(&f.hwnd))
            .map(|f| Apparu {
                genre: if f.classe == "#32770" { "dialogue".into() } else { "fenêtre".into() },
                titre: f.titre.clone(),
                id: Some(format!("0x{:08X}", f.hwnd)),
            })
            .collect()
    }

    // -----------------------------------------------------------------------------------------------------------
    // Lancer.

    /// Un argument cité selon les règles de `CommandLineToArgvW` (espaces, guillemets, barres obliques inverses).
    pub fn citer_argument(a: &str) -> String {
        if !a.is_empty() && !a.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\u{0b}' | '"')) {
            return a.to_string();
        }
        let mut s = String::from('"');
        let mut barres = 0usize;
        for c in a.chars() {
            match c {
                '\\' => barres += 1,
                '"' => {
                    s.push_str(&"\\".repeat(barres * 2 + 1));
                    s.push('"');
                    barres = 0;
                }
                c => {
                    s.push_str(&"\\".repeat(barres));
                    s.push(c);
                    barres = 0;
                }
            }
        }
        s.push_str(&"\\".repeat(barres * 2));
        s.push('"');
        s
    }

    /// La ligne de paramètres d'un lancement.
    pub fn ligne_de_commande(args: &[String]) -> String {
        args.iter().map(|a| citer_argument(a)).collect::<Vec<_>>().join(" ")
    }

    /// Les processus qui portent les fenêtres de bien d'autres programmes (l'explorateur, l'hôte des applis du
    /// Store…) : retenir leur pid donnerait à l'agent des fenêtres de l'utilisateur.
    pub fn processus_partage(processus: &str) -> bool {
        matches!(
            processus.to_lowercase().as_str(),
            "explorer.exe"
                | "applicationframehost.exe"
                | "svchost.exe"
                | "dllhost.exe"
                | "runtimebroker.exe"
                | "shellexperiencehost.exe"
                | "startmenuexperiencehost.exe"
                | "searchhost.exe"
                | "searchapp.exe"
                | "textinputhost.exe"
                | "sihost.exe"
                | "conhost.exe"
                | "lockapp.exe"
                | "ctfmon.exe"
        )
    }

    /// Une fenêtre née d'un lancement peut-elle être retenue comme « à l'agent » ? Pas si son processus est partagé,
    /// ni s'il avait déjà des fenêtres AVANT le lancement (Edge, l'explorateur, Bloc-notes à onglets : le
    /// programme a ouvert une fenêtre de plus dans le processus de l'utilisateur).
    pub fn retenable(f: &Fenetre, pids_avant: &HashSet<u32>) -> Result<(), String> {
        if processus_partage(&f.processus) {
            return Err(format!("processus partagé ({})", f.processus));
        }
        if pids_avant.contains(&f.pid) {
            return Err(format!("processus déjà ouvert avant le lancement ({}) : il est à l'utilisateur", f.processus));
        }
        Ok(())
    }

    /// Les fenêtres nées depuis la photo d'avant (titrées, ou du processus lancé).
    pub fn nouvelles_fenetres(avant: &HashSet<Hwnd>, apres: &[Fenetre], pid: Option<u32>) -> Vec<Fenetre> {
        let mut v: Vec<Fenetre> = apres
            .iter()
            .filter(|f| !avant.contains(&f.hwnd) && (!f.titre.trim().is_empty() || Some(f.pid) == pid))
            .cloned()
            .collect();
        v.sort_by_key(|f| (Some(f.pid) != pid, f.z));
        v
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Appels au poste, à UIA, aux entrées.

/// Un geste en cours pour la vigie : `debut_geste` maintenant, `fin_geste` au `Drop` (même sur panique).
struct GesteEnCours<'a>(&'a Poste);

impl<'a> GesteEnCours<'a> {
    fn ouvrir(p: &'a Poste) -> Self {
        p.debut_geste();
        GesteEnCours(p)
    }
}

impl Drop for GesteEnCours<'_> {
    fn drop(&mut self) {
        self.0.fin_geste();
    }
}

/// `poste.controler` (peut afficher le cadre d'une réservation implicite : dans une tâche bloquante).
async fn controler(etat: &Etat, lecteur: &str) -> Result<(), (Code, String)> {
    let p = etat.poste.clone();
    let l = lecteur.to_string();
    match tokio::task::spawn_blocking(move || p.controler(&l)).await {
        Ok(r) => r,
        Err(e) => Err((Code::Usage, format!("contrôle du poste impossible : {e}"))),
    }
}

/// L'élément à l'instant (`None` : disparu, illisible, ou échéance).
async fn relire(etat: &Etat, cle: &str, echeance: Instant) -> Option<Noeud> {
    match tokio::time::timeout_at(echeance, etat.uia.relire(cle)).await {
        Ok(Ok(n)) => n,
        _ => None,
    }
}

/// Relit jusqu'à `LECTURES_EGALES` lectures égales couvrant au moins `STABILITE` (4 s au plus, échéance comprise).
/// Rend la dernière valeur et `true` si elle est stable ; `false` : ne PAS conclure « sans effet ».
async fn stable<T, F>(etat: &Etat, cle: &str, echeance: Instant, extraire: F) -> (Option<T>, bool)
where
    T: PartialEq + Clone + Send,
    F: Fn(&Noeud) -> Option<T> + Send,
{
    let debut = Instant::now();
    let fin = echeance.min(debut + Duration::from_secs(4));
    let mut derniere: Option<T> = None;
    let mut egales = 0usize;
    loop {
        let v = relire(etat, cle, fin).await.and_then(|n| extraire(&n));
        if v.is_some() && v == derniere {
            egales += 1;
        } else {
            egales = 1;
            derniere = v;
        }
        if derniere.is_some() && egales >= LECTURES_EGALES && debut.elapsed() >= STABILITE {
            return (derniere, true);
        }
        if Instant::now() + PAS >= fin {
            return (derniere, false);
        }
        tokio::time::sleep(PAS).await;
    }
}

/// L'issue d'une primitive UIA.
enum Issue {
    Fait(String),
    Rien(String),
    PeutEtre(String),
}

async fn uia_agir(etat: &Etat, cle: &str, action: ActionUia, echeance: Instant) -> Issue {
    match tokio::time::timeout_at(echeance, etat.uia.agir(cle, action)).await {
        Ok(Ok(s)) => Issue::Fait(s),
        Ok(Err(ErreurUia::RienParti(r))) => Issue::Rien(r),
        Ok(Err(ErreurUia::PeutEtre(r))) => Issue::PeutEtre(r),
        Err(_) => Issue::PeutEtre("UI Automation n'a pas répondu avant l'échéance : action peut-être partie".into()),
    }
}

/// Active une fenêtre (confirmé) ; `Ok(true)` si elle l'était déjà.
async fn activer(etat: &Etat, hwnd: Hwnd) -> Result<bool, String> {
    if entrees::fenetre_active() == hwnd {
        return Ok(true);
    }
    let p = etat.poste.clone();
    match tokio::task::spawn_blocking(move || {
        let _g = GesteEnCours::ouvrir(&p);
        entrees::activer(hwnd)
    })
    .await
    {
        Ok(r) => r.map(|_| false),
        Err(e) => Err(format!("activation interrompue ({e})")),
    }
}

/// La fenêtre (relue) d'un hwnd.
async fn fenetre_de(etat: &Etat, hwnd: Hwnd) -> Option<Fenetre> {
    etat.fenetres().await.ok()?.into_iter().find(|f| f.hwnd == hwnd)
}

/// Un geste d'entrées, décrit par des données possédées (il part dans une tâche bloquante).
enum Operation {
    Cliquer { x: i32, y: i32, bouton: Bouton, nombre: u8, avec: Vec<String>, lent: bool },
    Survoler { x: i32, y: i32, lent: bool },
    Molette { x: i32, y: i32, sens: Sens, crans: u32 },
    Glisser { de: (i32, i32), vers: (i32, i32), lent: bool },
    /// Touches préalables (`ctrl+a`…), puis le texte (frappé, ou collé par le presse-papiers).
    Frappe { hwnd: Hwnd, avant: Vec<String>, texte: String, coller: bool, secret: bool },
    Touches { hwnd: Hwnd, combos: Vec<String> },
}

/// Ce que le geste a fait.
struct Compte {
    resultat: Result<(), ErreurEntree>,
    /// Frappe : caractères partis, sur combien.
    caracteres: Option<(usize, usize)>,
    /// Touches préalables parties (une frappe interrompue après elles est partielle).
    prealables: usize,
    /// L'arrêt est venu PENDANT les touches préalables (`ctrl+a`…), avant tout caractère.
    arret_prealables: bool,
    /// Ce qui est arrivé au presse-papiers (`--coller`).
    presse: Option<String>,
    /// Le STOP du poste était posé à la fin (STOP plutôt qu'échéance).
    arret: bool,
}

impl Compte {
    fn de(resultat: Result<(), ErreurEntree>) -> Self {
        Compte { resultat, caracteres: None, prealables: 0, arret_prealables: false, presse: None, arret: false }
    }
}

/// Vide le presse-papiers au `Drop` tant qu'il porte un secret (collage interrompu, erreur, panique).
struct Purge {
    actif: bool,
}

impl Drop for Purge {
    fn drop(&mut self) {
        if self.actif {
            let _ = entrees::presse_papiers_ecrire("");
        }
    }
}

fn frappe(hwnd: Hwnd, avant: &[String], texte: &str, coller: bool, secret: bool, stop: &dyn Fn() -> bool) -> Compte {
    let total = texte.chars().count();
    let mut c = Compte::de(Ok(()));
    if entrees::fenetre_active() != hwnd {
        c.resultat = Err(ErreurEntree::Refuse("la fenêtre active a changé juste avant la frappe : rien n'est parti".into()));
        return c;
    }
    if !avant.is_empty() {
        if let Err(e) = entrees::touches(avant, stop) {
            c.arret_prealables = true;
            c.resultat = Err(e);
            return c;
        }
        c.prealables = avant.len();
    }
    if coller {
        let mut purge = Purge { actif: secret };
        let ecrit =
            if secret { entrees::presse_papiers_ecrire_secret(texte) } else { entrees::presse_papiers_ecrire(texte) };
        if let Err(m) = ecrit {
            c.resultat = Err(ErreurEntree::Refuse(format!("{m} — rien n'a été collé")));
            c.presse = Some(if secret { "chargement raté ; vidé".into() } else { "chargement raté".into() });
            return c;
        }
        let r = entrees::touches(&["ctrl+v".to_string()], stop);
        c.caracteres = Some((if r.is_ok() { total } else { 0 }, total));
        let mut note = "chargé et relu conforme avant ctrl+v (le contenu précédent du presse-papiers est remplacé)".to_string();
        if secret {
            // Le temps que l'application lise le presse-papiers, puis il est vidé et relu.
            std::thread::sleep(Duration::from_millis(500));
            purge.actif = false;
            note.push_str(&match entrees::presse_papiers_ecrire("") {
                Ok(()) => " ; vidé après le collage (relu vide)".to_string(),
                Err(e) => format!(" ; NON vidé ({e}) — `ecran presse-papiers --vider`"),
            });
        }
        c.presse = Some(note);
        c.resultat = r;
        return c;
    }
    match entrees::taper(texte, stop) {
        Ok(n) => c.caracteres = Some((n, total)),
        Err(e) => {
            let n = match &e {
                ErreurEntree::Arrete { envoyes, .. } | ErreurEntree::Bloque { envoyes, .. } => *envoyes,
                ErreurEntree::Refuse(_) => 0,
            };
            c.caracteres = Some((n, total));
            c.resultat = Err(e);
        }
    }
    c
}

fn executer_operation(op: Operation, stop: &dyn Fn() -> bool) -> Compte {
    match op {
        Operation::Cliquer { x, y, bouton, nombre, avec, lent } => {
            Compte::de(entrees::cliquer(x, y, bouton, nombre, &avec, lent, stop))
        }
        Operation::Survoler { x, y, lent } => Compte::de(entrees::deplacer(x, y, lent, stop)),
        Operation::Molette { x, y, sens, crans } => Compte::de(entrees::molette(x, y, sens, crans, stop)),
        Operation::Glisser { de, vers, lent } => Compte::de(entrees::glisser(de, vers, lent, stop)),
        Operation::Touches { hwnd, combos } => {
            if entrees::fenetre_active() != hwnd {
                return Compte::de(Err(ErreurEntree::Refuse(
                    "la fenêtre active a changé juste avant les touches : rien n'est parti".into(),
                )));
            }
            Compte::de(entrees::touches(&combos, stop))
        }
        Operation::Frappe { hwnd, avant, texte, coller, secret } => frappe(hwnd, &avant, &texte, coller, secret, stop),
    }
}

/// Le geste, dans une tâche bloquante, entre `debut_geste` et `fin_geste` ; STOP et échéance relus entre chaque
/// événement. `Err` : la tâche a paniqué (peut-être parti).
async fn geste(etat: &Etat, op: Operation, echeance: Instant) -> Result<Compte, String> {
    let poste = etat.poste.clone();
    let limite = echeance.into_std();
    tokio::task::spawn_blocking(move || {
        let mut c = {
            let _g = GesteEnCours::ouvrir(&poste);
            let stop = || poste.arret() || std::time::Instant::now() >= limite;
            executer_operation(op, &stop)
        };
        c.arret = poste.arret();
        c
    })
    .await
    .map_err(|e| format!("geste interrompu ({e}) : peut-être parti"))
}

/// Le compte d'un geste dit en tentative (`ok` : la raison d'un geste entièrement parti).
fn tentative_du_compte(c: &Compte, unite: &str, ok: String) -> Tentative {
    let mut t = match &c.resultat {
        Ok(()) => Tentative::envoye(Effet::EnvoyeNonVerifie, ok),
        Err(e) if c.prealables > 0 && matches!(e, ErreurEntree::Refuse(_)) => Tentative::envoye(
            Effet::Partiel,
            format!("touches préalables parties ({}), puis refus : {}", c.prealables, logique::tentative_de_entree(e, c.arret, unite).raison),
        ),
        Err(ErreurEntree::Arrete { envoyes: 0, total }) if c.prealables > 0 => {
            logique::tentative_de_entree(&ErreurEntree::Arrete { envoyes: c.prealables, total: c.prealables + total }, c.arret, "touche(s) ou caractère(s)")
        }
        Err(ErreurEntree::Bloque { envoyes: 0, total, raison }) if c.prealables > 0 => logique::tentative_de_entree(
            &ErreurEntree::Bloque { envoyes: c.prealables, total: c.prealables + total, raison: raison.clone() },
            c.arret,
            "touche(s) ou caractère(s)",
        ),
        Err(e) if c.arret_prealables => logique::tentative_de_entree(e, c.arret, "touche(s) préalable(s) (ctrl+a…)"),
        Err(e) => logique::tentative_de_entree(e, c.arret, unite),
    };
    if let Some((n, m)) = c.caracteres {
        t = t.avec_preuve("caractères envoyés", format!("{n} sur {m}"));
    }
    if let Some(p) = &c.presse {
        t = t.avec_preuve("presse-papiers", p.clone());
    }
    t
}

// ---------------------------------------------------------------------------------------------------------------
// POST /agir

/// `POST /agir` : exécute la requête et rend l'enveloppe (toujours ; le code dit le résultat).
pub async fn agir(etat: &Etat, req: Requete) -> Enveloppe {
    let debut = Instant::now();
    let (e, fenetre) = executer(etat, &req, debut).await;
    journaliser(etat, &req, &e, &fenetre);
    e
}

/// Le dossier d'état de la commande est-il celui du service ? (une commande d'essai ne pilote jamais le poste)
fn meme_dossier(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    n(a) == n(b)
}

async fn executer(etat: &Etat, req: &Requete, debut: Instant) -> (Enveloppe, String) {
    let mut b = Bilan::nouveau(req, debut);
    if let Some(p) = &req.etat {
        if !meme_dossier(Path::new(p), &etat.dossier) {
            let fin = Fin::usage(format!(
                "dossier d'état de la commande ({p}) ≠ celui du service ({}) : rien n'est envoyé",
                etat.dossier.display()
            ))
            .avec_suite("vérifie PILOTE_ETAT et PILOTE_REGARD_PORT : la commande vise un autre service");
            return (b.conclure(fin), String::new());
        }
    }
    if let Err(m) = valider(req) {
        return (b.conclure(Fin::usage(m)), String::new());
    }
    let echeance = debut + delai_de(&req.options);
    let secs = b.secs;
    let lecture = req.geste.est_lecture();
    if !lecture {
        if let Err((code, m)) = controler(etat, &req.lecteur).await {
            return (b.conclure(Fin::refus(code, m, logique::suite_refus_poste(code))), String::new());
        }
    }

    // 1. La cible.
    let c = match trouver(etat, req, echeance, &mut b).await {
        Ok(c) => c,
        Err(fin) => return (b.conclure(fin), String::new()),
    };
    // Un champ visé par `remplir --secret` est un secret pour de bon, même si l'appli ne le déclare pas mot de passe :
    // `regard`, `champs` et `lire` ne montreront plus jamais sa valeur.
    if let (Geste::Remplir { secret: true, .. }, Some(cle)) = (&req.geste, &c.cle) {
        etat.marquer_secret(cle);
    }
    let titre = c.titre();
    b.cible = Some(CibleVue {
        reference: c.id.clone(),
        nom: c.nom.clone(),
        role: c.role.clone(),
        source: c.source_lisible(),
    });

    // 2. Les gardes de la fenêtre.
    if !lecture {
        if let Err(fin) = gardes(etat, req, &c, echeance).await {
            return (b.conclure(fin), titre);
        }
    }

    // 3. Les barreaux permis par la source.
    let active_avant = entrees::fenetre_active();
    let photo = if lecture {
        Photo::default()
    } else {
        tokio::time::timeout_at(echeance, photo_avant(etat, &c, req.options.verifier.as_deref()))
            .await
            .unwrap_or_default()
    };
    for &barreau in barreaux_action(c.source) {
        if Instant::now() >= echeance {
            return (b.delai(barreau, "avant le geste"), titre);
        }
        if !lecture {
            if let Err((code, m)) = controler(etat, &req.lecteur).await {
                b.etape(barreau, ResultatEtape::Refuse, m.clone());
                return (b.conclure(Fin::refus(code, m, logique::suite_refus_poste(code))), titre);
            }
        }
        let t = match tokio::time::timeout_at(echeance + GRACE, faire(etat, barreau, req, &c, echeance)).await {
            Ok(t) => t,
            Err(_) => Tentative::peut_etre(format!(
                "pas de réponse avant l'échéance de {secs:.1} s : geste peut-être parti"
            )),
        };
        b.etape_action(barreau, &t);
        match decider(&req.geste, &t) {
            Decision::Descendre => continue,
            Decision::Reussi => return (reussir(etat, b, &t, &photo, &c, active_avant, echeance).await, titre),
            Decision::Arreter(code) => return (arreter(b, &t, code), titre),
        }
    }

    // 4. Rien n'a pu agir.
    if lecture {
        let resume = format!("{} : rien de lisible par ces chemins", b.quoi());
        let suite = Some("relis l'écran (`ecran regard`) : l'élément expose-t-il un texte ? sinon `ecran voir`".into());
        return (b.finir(resume, Effet::SansEffetProbable, Code::Introuvable, suite), titre);
    }
    b.etape(
        Barreau::A6Humain,
        ResultatEtape::Humain,
        "non prévenu (pas de notification sous Windows) : à toi de lui demander",
    );
    let parti = b.livraison != Livraison::NonEnvoye;
    let (resume, suite) = if parti {
        (
            format!("{} : envoyé sans effet relu, aucun autre chemin n'a abouti", b.quoi()),
            "relis l'écran (`ecran regard`) avant de refaire",
        )
    } else {
        (
            format!("{} : non fait, rien n'est parti", b.quoi()),
            "rien n'est parti : relis l'écran (`ecran regard`) puis réessaie, ou demande à l'utilisateur",
        )
    };
    (b.finir(resume, Effet::SansEffetProbable, Code::Introuvable, Some(suite.into())), titre)
}

/// Trouve la cible (P2 UIA, P3 texte lu, point, fenêtre de travail).
async fn trouver(etat: &Etat, req: &Requete, echeance: Instant, b: &mut Bilan<'_>) -> Result<Candidat, Fin> {
    let relis = || Some("relis l'écran (`ecran regard`)".to_string());
    match &req.cible {
        None => {
            let fenetres = match tokio::time::timeout_at(echeance, etat.fenetres()).await {
                Ok(Ok(f)) => f,
                Ok(Err(e)) => return Err(Fin::introuvable(format!("fenêtres illisibles : {e}"), relis())),
                Err(_) => return Err(Fin::Delai { barreau: Barreau::A3Physique, quand: "en cherchant la fenêtre de travail".into() }),
            };
            let active = entrees::fenetre_active();
            match fenetres.into_iter().find(|f| f.hwnd == active) {
                Some(f) => Ok(Candidat {
                    role: "fenêtre".into(),
                    nom: f.titre.clone(),
                    boite: Some(f.boite),
                    fenetre: Some(f),
                    ..Default::default()
                }),
                None => Err(Fin::usage(format!("{} : aucune fenêtre au premier plan, rien n'est parti", req.geste.verbe()))
                    .avec_suite("`ecran fenetre \"Titre\"` d'abord")),
            }
        }
        Some(Cible::Point { x, y }) => {
            let fenetres = match tokio::time::timeout_at(echeance, etat.fenetres()).await {
                Ok(Ok(f)) => f,
                Ok(Err(e)) => return Err(Fin::introuvable(format!("fenêtres illisibles : {e}"), relis())),
                Err(_) => return Err(Fin::Delai { barreau: Barreau::A3Physique, quand: "en cherchant la fenêtre sous le point".into() }),
            };
            match logique::fenetre_au_point(&fenetres, *x, *y) {
                Some(f) => Ok(Candidat {
                    role: "point".into(),
                    nom: format!("({x}, {y})"),
                    boite: Some(Boite { x: *x, y: *y, w: 1, h: 1 }),
                    fenetre: Some(f.clone()),
                    ..Default::default()
                }),
                None => Err(Fin::introuvable(format!("aucune fenêtre sous ({x}, {y}) : rien n'est parti"), relis())),
            }
        }
        Some(Cible::Ref { id }) => {
            let Some((cle, hwnd)) = etat.cle_de(id) else {
                b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, format!("{id} inconnu du service"));
                return Err(Fin::introuvable(
                    format!("{id} introuvable"),
                    Some("relis l'écran (`ecran regard`) : les eN changent quand le service redémarre".into()),
                ));
            };
            let n = match tokio::time::timeout_at(echeance, etat.uia.relire(&cle)).await {
                Ok(Ok(Some(n))) => n,
                Ok(Ok(None)) => {
                    b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, format!("{id} n'existe plus"));
                    return Err(Fin::introuvable(format!("{id} a disparu : rien n'est parti"), relis()));
                }
                Ok(Err(e)) => {
                    b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, e.clone());
                    return Err(Fin::introuvable(format!("{id} : relecture impossible ({e}), rien n'est parti"), relis()));
                }
                Err(_) => return Err(Fin::Delai { barreau: Barreau::P2Atspi, quand: format!("en relisant {id}") }),
            };
            let h = if n.hwnd != 0 { n.hwnd } else { hwnd };
            let Some(f) = fenetre_de(etat, h).await else {
                b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, "fenêtre disparue");
                return Err(Fin::introuvable(format!("la fenêtre de {id} a disparu : rien n'est parti"), relis()));
            };
            let mut n = n;
            n.id = id.clone();
            Ok(Candidat::de_noeud(&n, Some(f)))
        }
        Some(Cible::Texte { motif, n, zone }) => trouver_texte(etat, req, motif, *n, zone.as_ref(), echeance, b).await,
        Some(Cible::Ancienne { brute }) => Err(Fin::usage(format!("forme de cible ancienne « {brute} » non portée"))),
    }
}

/// `@"texte"` : P2 (l'arbre UIA de la fenêtre), puis P3 (le texte lu sur sa capture).
async fn trouver_texte(
    etat: &Etat,
    req: &Requete,
    motif: &str,
    n: Option<u32>,
    zone: Option<&ecran_commun::cible::Zone>,
    echeance: Instant,
    b: &mut Bilan<'_>,
) -> Result<Candidat, Fin> {
    let desc = format!("« {motif} »");
    let carte = match tokio::time::timeout_at(echeance, etat.carte(req.options.dans.as_deref(), 4000)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, e.clone());
            return Err(Fin::introuvable(format!("{desc} introuvable ({e})"), Some("`ecran fenetres` liste les fenêtres".into())));
        }
        Err(_) => return Err(Fin::Delai { barreau: Barreau::P2Atspi, quand: "pendant la lecture de la fenêtre".into() }),
    };
    let fenetre = carte.cible.and_then(|h| carte.fenetres.iter().find(|f| f.hwnd == h).cloned());
    let indices = logique::candidats_texte(&carte.noeuds, motif, zone);
    let liste: Vec<Candidat> =
        indices.iter().map(|&i| Candidat::de_noeud(&carte.noeuds[i], fenetre.clone())).collect();
    match choisir_avec_rang(b, Barreau::P2Atspi, liste, n, &desc)? {
        Some(c) => {
            b.etape(Barreau::P2Atspi, ResultatEtape::Trouve, format!("{} « {} »", c.role, c.nom));
            return Ok(c);
        }
        None => {
            let raison = if carte.tronque { "0 correspondance (arbre coupé)" } else { "0 correspondance" };
            b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, raison);
        }
    }

    // P3 : le texte lu sur la capture de la fenêtre (bornée à la zone).
    let Some(f) = fenetre else {
        b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, "aucune fenêtre à capturer");
        return Err(introuvable_fin(b, &desc));
    };
    let mut boite = f.boite;
    if let Some(z) = zone {
        boite = boite.inter(&Boite { x: z.x, y: z.y, w: z.l, h: z.h });
    }
    if boite.vide() || f.reduite {
        b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, "fenêtre réduite ou zone vide : rien à lire");
        return Err(introuvable_fin(b, &desc));
    }
    let m = motif.to_string();
    let lu = tokio::time::timeout_at(
        echeance,
        tokio::task::spawn_blocking(move || -> Result<Vec<image::LigneLue>, String> {
            let cap = image::capturer(boite)?;
            image::chercher(&cap, &m)
        }),
    )
    .await;
    let lignes = match lu {
        Ok(Ok(Ok(l))) => l,
        Ok(Ok(Err(e))) => {
            b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, e);
            return Err(introuvable_fin(b, &desc));
        }
        Ok(Err(e)) => {
            b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, format!("lecture interrompue ({e})"));
            return Err(introuvable_fin(b, &desc));
        }
        Err(_) => return Err(Fin::Delai { barreau: Barreau::P3Texte, quand: "pendant la lecture de l'image".into() }),
    };
    let liste: Vec<Candidat> = lignes
        .iter()
        .map(|l| Candidat {
            source: Some(Barreau::P3Texte),
            fenetre: Some(f.clone()),
            boite: Some(l.boite),
            role: "texte lu".into(),
            nom: l.texte.clone(),
            ..Default::default()
        })
        .collect();
    match choisir_avec_rang(b, Barreau::P3Texte, liste, n, &desc)? {
        Some(c) => {
            let bx = c.boite.unwrap_or_default();
            b.etape(Barreau::P3Texte, ResultatEtape::Trouve, format!("« {} » lu en {},{} {}×{}", c.nom, bx.x, bx.y, bx.w, bx.h));
            Ok(c)
        }
        None => {
            b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, "0 correspondance");
            Err(introuvable_fin(b, &desc))
        }
    }
}

fn introuvable_fin(b: &mut Bilan<'_>, desc: &str) -> Fin {
    b.etape(Barreau::P5Humain, ResultatEtape::Humain, "non prévenu (pas de notification sous Windows)");
    Fin::introuvable(
        format!("{desc} introuvable"),
        Some("relis l'écran (`ecran regard`) : le libellé exact, ou un eN ; sinon `ecran voir`".into()),
    )
}

/// Le choix par rang parmi les candidats d'un barreau ; `Ok(None)` : aucun ; `Err` : ambigu ou rang hors liste.
fn choisir_avec_rang(
    b: &mut Bilan<'_>,
    barreau: Barreau,
    mut liste: Vec<Candidat>,
    n: Option<u32>,
    desc: &str,
) -> Result<Option<Candidat>, Fin> {
    let k = liste.len();
    match choisir_rang(k, n) {
        Rang::Aucun => Ok(None),
        Rang::Indice(i) => Ok(Some(liste.swap_remove(i))),
        Rang::Hors(r) => {
            b.etape(barreau, ResultatEtape::Ambigu, format!("{k} occurrence(s), pas de n° {r}"));
            for (i, c) in liste.iter().enumerate() {
                b.preuves.push(Preuve::new(format!("candidat {}", i + 1), c.ligne()));
            }
            Err(Fin::introuvable(
                format!("{desc} : {k} occurrence(s) par {}, pas de n° {r} — rien n'est parti", barreau.nom()),
                Some("la liste a changé : relis l'écran (`ecran regard`) et choisis dans la liste ci-dessus (`--n K` ou un eN)".into()),
            ))
        }
        Rang::Ambigu => {
            b.etape(barreau, ResultatEtape::Ambigu, format!("{k} candidats"));
            for (i, c) in liste.iter().enumerate() {
                b.preuves.push(Preuve::new(format!("candidat {}", i + 1), c.ligne()));
            }
            Err(Fin::introuvable(
                format!("{desc} ambiguë : {k} candidats"),
                Some("choisis en un appel : `--n K` (rang ci-dessus), `--zone X Y L H`, ou un eN de la liste".into()),
            ))
        }
    }
}

/// La destination d'un glisser : son point et sa fenêtre.
async fn destination(etat: &Etat, vers: &Cible, echeance: Instant) -> Result<((i32, i32), Fenetre), String> {
    match vers {
        Cible::Ref { id } => {
            let (cle, hwnd) = etat.cle_de(id).ok_or_else(|| format!("destination {id} inconnue : relis l'écran"))?;
            let n = relire(etat, &cle, echeance).await.ok_or_else(|| format!("destination {id} disparue"))?;
            if n.a_etat("hors vue") {
                return Err(format!("destination {id} hors vue : `ecran montrer {id}` d'abord"));
            }
            let bx = n.boite.filter(|b| !b.vide()).ok_or_else(|| format!("destination {id} sans boîte à l'écran"))?;
            let h = if n.hwnd != 0 { n.hwnd } else { hwnd };
            let f = fenetre_de(etat, h).await.ok_or_else(|| format!("fenêtre de la destination {id} disparue"))?;
            Ok((bx.centre(), f))
        }
        Cible::Point { x, y } => {
            let fenetres = etat.fenetres().await?;
            let f = logique::fenetre_au_point(&fenetres, *x, *y)
                .cloned()
                .ok_or_else(|| format!("aucune fenêtre sous la destination ({x}, {y})"))?;
            Ok(((*x, *y), f))
        }
        c => Err(format!("destination {} : vise un eN ou X Y", c.decrire())),
    }
}

/// Les gardes de la fenêtre de la cible (et de la destination d'un glisser), avant tout barreau.
async fn gardes(etat: &Etat, req: &Requete, c: &Candidat, echeance: Instant) -> Result<(), Fin> {
    let Some(f) = &c.fenetre else {
        return Err(Fin::introuvable("cible sans fenêtre connue : rien n'est parti", Some("relis l'écran (`ecran regard`)".into())));
    };
    logique::garde_propriete(f, req.options.dans.as_deref())?;
    if f.reduite {
        return Err(Fin::refus(
            Code::Introuvable,
            format!("fenêtre « {} » réduite : rien n'est parti", f.titre),
            Some(format!("`ecran fenetre \"{}\"` d'abord", court(&f.titre))),
        ));
    }
    if let Some(n) = &c.noeud {
        let geste_actif = !matches!(req.geste, Geste::Survoler | Geste::Montrer | Geste::Defiler { .. });
        if geste_actif && n.a_etat("désactivé") {
            return Err(Fin::refus(
                Code::Introuvable,
                format!("{} est désactivé : rien n'est parti", n.resume()),
                Some("relis l'écran (`ecran regard`) : une étape manque peut-être avant".into()),
            ));
        }
        let ecrit_en_clair = match &req.geste {
            Geste::Taper { .. } => true,
            Geste::Remplir { secret, mode, .. } => !*secret && *mode != ModeRemplir::Vider,
            _ => false,
        };
        if n.est_secret() && ecrit_en_clair {
            return Err(Fin::usage(format!(
                "{} est un champ secret : `remplir {} --stdin --secret` (jamais taper, jamais la valeur en argument)",
                n.resume(),
                c.id.as_deref().unwrap_or("eN")
            )));
        }
    }
    if let Geste::Glisser { vers } = &req.geste {
        match destination(etat, vers, echeance).await {
            Ok((_, fd)) => {
                if let Err(fin) = logique::garde_propriete(&fd, req.options.dans.as_deref()) {
                    let (code, m) = fin.en_reponse();
                    return Err(Fin::refus(code, format!("destination du glisser : {m}"), None));
                }
            }
            Err(e) => return Err(Fin::introuvable(format!("glisser : {e} — rien n'est parti"), Some("relis l'écran (`ecran regard`)".into()))),
        }
    }
    Ok(())
}

/// Un barreau d'action.
async fn faire(etat: &Etat, barreau: Barreau, req: &Requete, c: &Candidat, echeance: Instant) -> Tentative {
    match barreau {
        Barreau::A1Atspi => a1(etat, req, c, echeance).await,
        Barreau::A3Physique => a3(etat, req, c, echeance, false).await,
        Barreau::A4PhysiqueTexte => a3(etat, req, c, echeance, true).await,
        b => Tentative::non_envoye(format!("barreau {} absent sous Windows", b.nom())),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// A1 : UI Automation.

async fn a1(etat: &Etat, req: &Requete, c: &Candidat, echeance: Instant) -> Tentative {
    let (Some(cle), Some(n)) = (c.cle.clone(), c.noeud.clone()) else {
        return Tentative::non_envoye("pas d'élément UI Automation");
    };
    let o = &req.options;
    match &req.geste {
        Geste::Lire => {
            if n.est_secret() {
                return Tentative::refus(Code::Usage, format!("{} est un secret : jamais lu", n.resume()));
            }
            match tokio::time::timeout_at(echeance, etat.uia.texte(&cle, 200_000)).await {
                Ok(Ok(t)) => Tentative::lu(t, "texte UI Automation"),
                Ok(Err(e)) => Tentative::non_envoye(e),
                Err(_) => Tentative::non_envoye("texte : pas de réponse avant l'échéance"),
            }
        }
        Geste::Cliquer { bouton: Bouton::Gauche, nombre: 1 } if o.avec.is_empty() && !o.lent => {
            clic_uia(etat, &cle, &n, echeance).await
        }
        Geste::Cliquer { .. } => Tentative::non_envoye("clic droit, milieu, multiple, --avec ou --lent : à la souris"),
        Geste::Survoler | Geste::Glisser { .. } => Tentative::non_envoye(format!("{} : à la souris", req.geste.verbe())),
        Geste::Touche { .. } => Tentative::non_envoye("touche : par le vrai clavier"),
        Geste::Taper { texte } => {
            if o.coller || o.puis.is_some() {
                return Tentative::non_envoye("--coller / --entree / --tab : par le vrai clavier");
            }
            if !n.a_motif("value") || !est_champ(&n) {
                return Tentative::non_envoye("pas de motif Value modifiable : au clavier");
            }
            let avant = n.valeur.clone().unwrap_or_default();
            let ajout = texte.texte().unwrap_or_default();
            let voulu = format!("{avant}{ajout}");
            poser_valeur(etat, req, &cle, &n, &voulu, Attendu::Contient(ajout), echeance).await
        }
        Geste::Remplir { valeur, mode, multiligne, .. } => {
            if let Some(v) = logique::conseil_remplir(&n.role) {
                return Tentative::refus(Code::Usage, format!("{} : utilise `{v}`", n.resume()));
            }
            if n.a_etat("lecture seule") {
                return Tentative::refus(Code::Introuvable, format!("{} est en lecture seule : rien n'est parti", n.resume()));
            }
            if !n.a_motif("value") {
                return Tentative::non_envoye("pas de motif Value : au clavier");
            }
            let v = valeur.texte().unwrap_or_default();
            if !*multiligne && (v.contains('\n') || v.contains('\r')) && n.role != "document" {
                return Tentative::refus(
                    Code::Usage,
                    "saut de ligne dans la valeur d'un champ d'une ligne : `--multiligne` pour une zone de texte",
                );
            }
            let avant = n.valeur.clone();
            let voulu = match mode {
                ModeRemplir::Remplacer => v.to_string(),
                ModeRemplir::Vider => String::new(),
                ModeRemplir::Ajouter => match (&avant, n.est_secret()) {
                    (Some(a), false) => format!("{a}{v}"),
                    _ => return Tentative::non_envoye("ajouter : la valeur actuelle n'est pas lisible ici, au clavier"),
                },
            };
            if !n.est_secret()
                && *mode != ModeRemplir::Ajouter
                && avant.as_deref().map(logique::normaliser_saisie) == Some(logique::normaliser_saisie(&voulu))
            {
                return Tentative::deja_fait("valeur relue avant d'agir : déjà celle demandée")
                    .avec_preuve("relu", "contenu du champ déjà conforme, aucune saisie");
            }
            poser_valeur(etat, req, &cle, &n, &voulu, Attendu::Exact(&voulu), echeance).await
        }
        Geste::Cocher | Geste::Decocher => cocher_uia(etat, req, &cle, &n, echeance).await,
        Geste::Choisir { option } => {
            if n.valeur.as_deref().is_some_and(|v| crate::modele::score_libelle(v, option) == 1.0) {
                return Tentative::deja_fait("option relue avant d'agir : déjà choisie").avec_preuve("relu", format!("« {option} » déjà affichée"));
            }
            match uia_agir(etat, &cle, ActionUia::ChoisirOption(option.clone()), echeance).await {
                Issue::Rien(r) => Tentative::non_envoye(r),
                Issue::PeutEtre(r) => Tentative::peut_etre(r),
                Issue::Fait(fait) => {
                    let avant = n.valeur.clone();
                    let (lu, est_stable) = stable(etat, &cle, echeance, |n| n.valeur.clone()).await;
                    match lu {
                        Some(v) if crate::modele::score_libelle(&v, option) == 1.0 => Tentative::envoye(Effet::Verifie, fait)
                            .avec_preuve("relu", format!("« {option} » affichée")),
                        Some(v) if est_stable && Some(&v) == avant.as_ref() => {
                            Tentative::envoye(Effet::SansEffetProbable, format!("{fait} ; valeur relue inchangée"))
                        }
                        Some(_) => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{fait} ; valeur relue différente de l'option"))
                            .avec_preuve("relu", "la liste affiche une autre valeur"),
                        None => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{fait} ; valeur non relue")),
                    }
                }
            }
        }
        Geste::Regler { valeur } => {
            let voulu = *valeur;
            if n.valeur.as_deref().and_then(logique::nombre_de).is_some_and(|v| logique::regle_conforme(v, voulu)) {
                return Tentative::deja_fait("valeur relue avant d'agir : déjà celle demandée").avec_preuve("relu", format!("{voulu}"));
            }
            match uia_agir(etat, &cle, ActionUia::Regler(voulu), echeance).await {
                Issue::Rien(r) => Tentative::non_envoye(r),
                Issue::PeutEtre(r) => Tentative::peut_etre(r),
                Issue::Fait(fait) => {
                    let avant = n.valeur.as_deref().and_then(logique::nombre_de);
                    let (lu, est_stable) =
                        stable(etat, &cle, echeance, |n| n.valeur.as_deref().and_then(logique::nombre_de)).await;
                    match lu {
                        Some(v) if logique::regle_conforme(v, voulu) => {
                            Tentative::envoye(Effet::Verifie, fait).avec_preuve("relu", format!("valeur {v}"))
                        }
                        Some(v) if est_stable && Some(v) == avant => {
                            Tentative::envoye(Effet::SansEffetProbable, format!("{fait} ; valeur relue inchangée ({v})"))
                        }
                        Some(v) => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{fait} ; valeur relue {v} (pas du curseur ?)")),
                        None => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{fait} ; valeur non relue")),
                    }
                }
            }
        }
        Geste::Defiler { sens, quantite } => {
            let horizontal = matches!(sens, Sens::Gauche | Sens::Droite);
            let q = (*quantite).min(50) as i32;
            let pas = if matches!(sens, Sens::Haut | Sens::Gauche) { -q } else { q };
            match uia_agir(etat, &cle, ActionUia::Defiler { horizontal, pas }, echeance).await {
                Issue::Fait(f) => Tentative::envoye(Effet::EnvoyeNonVerifie, f),
                Issue::Rien(r) => Tentative::non_envoye(r),
                Issue::PeutEtre(r) => Tentative::peut_etre(r),
            }
        }
        Geste::Montrer => match uia_agir(etat, &cle, ActionUia::MontrerDansVue, echeance).await {
            Issue::Fait(f) => match relire(etat, &cle, echeance).await {
                Some(m) if !m.a_etat("hors vue") => {
                    Tentative::envoye(Effet::Verifie, f).avec_preuve("relu", "l'élément n'est plus hors vue")
                }
                _ => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{f} ; position non relue")),
            },
            Issue::Rien(r) => Tentative::non_envoye(r),
            Issue::PeutEtre(r) => Tentative::peut_etre(r),
        },
        Geste::Attendre { .. } => Tentative::non_envoye("attendre : route /attendre"),
    }
}

/// Un clic gauche simple par UIA : Invoke / Toggle / Select / Expand selon les motifs, puis l'action par défaut.
async fn clic_uia(etat: &Etat, cle: &str, n: &Noeud, echeance: Instant) -> Tentative {
    let primitives = logique::primitives_clic(n);
    if primitives.is_empty() {
        return Tentative::non_envoye("aucun motif d'action UIA (invoke, toggle, selection, expand, legacy)");
    }
    let mut raisons = vec![];
    for p in primitives {
        let relire_etat = matches!(p, ActionUia::Basculer | ActionUia::Selectionner | ActionUia::Deplier | ActionUia::Replier);
        match uia_agir(etat, cle, p, echeance).await {
            Issue::Fait(fait) => {
                if !relire_etat {
                    return Tentative::envoye(Effet::EnvoyeNonVerifie, fait);
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
                return match relire(etat, cle, echeance).await {
                    Some(m) if m.empreinte() != n.empreinte() => Tentative::envoye(Effet::Verifie, fait.clone())
                        .avec_preuve("relu", format!("état relu : {}", if m.etats.is_empty() { "—".into() } else { m.etats.join(", ") })),
                    _ => Tentative::envoye(Effet::EnvoyeNonVerifie, fait),
                };
            }
            Issue::Rien(r) => raisons.push(r),
            Issue::PeutEtre(r) => return Tentative::peut_etre(r),
        }
    }
    Tentative::non_envoye(raisons.join(" ; "))
}

/// `Value.SetValue` puis relecture stable (jamais la valeur dans un message) ; `--entree` / `--tab` après une saisie
/// conforme.
async fn poser_valeur(
    etat: &Etat,
    req: &Requete,
    cle: &str,
    n: &Noeud,
    voulu: &str,
    attendu: Attendu<'_>,
    echeance: Instant,
) -> Tentative {
    let avant = n.valeur.clone();
    let fait = match uia_agir(etat, cle, ActionUia::Valeur(voulu.to_string()), echeance).await {
        Issue::Fait(f) => f,
        Issue::Rien(r) => return Tentative::non_envoye(r),
        Issue::PeutEtre(r) => return Tentative::peut_etre(r),
    };
    if n.est_secret() {
        // Un secret ne se relit jamais ; sa LONGUEUR si (champ natif, WM_GETTEXTLENGTH), comme sous Linux.
        let attendue = voulu.encode_utf16().count();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let t = match etat.uia.longueur_secret(cle).await {
            Ok(Some(l)) if l == attendue => Tentative::envoye(Effet::Verifie, "valeur posée (Value)")
                .avec_preuve("relu", format!("longueur du secret : {l} caractère(s), conforme (le texte n'est jamais lu)")),
            Ok(Some(l)) => Tentative::envoye(
                Effet::EnvoyeNonVerifie,
                format!("valeur posée (Value), mais le champ compte {l} caractère(s) au lieu de {attendue}"),
            ),
            _ => Tentative::envoye(
                Effet::EnvoyeNonVerifie,
                "valeur posée (Value) ; ce champ secret ne donne pas sa longueur (pas de fenêtre native) : non relu",
            ),
        };
        return puis_si_conforme(etat, req, cle, n.hwnd, t, echeance).await;
    }
    let (apres, est_stable) = stable(etat, cle, echeance, |n| n.valeur.clone()).await;
    let t = juger_saisie(Tentative::envoye(Effet::EnvoyeNonVerifie, fait), attendu, avant.as_deref(), apres.as_deref(), est_stable);
    puis_si_conforme(etat, req, cle, n.hwnd, t, echeance).await
}

/// `--entree` / `--tab` : seulement après une saisie relue conforme (ou non vérifiable pour `taper`), au vrai
/// clavier, dans la fenêtre activée, l'élément remis au point.
async fn puis_si_conforme(etat: &Etat, req: &Requete, cle: &str, hwnd: Hwnd, t: Tentative, echeance: Instant) -> Tentative {
    let Some(p) = req.options.puis.clone() else {
        return t;
    };
    let conforme = t.effet == Effet::Verifie
        || (matches!(req.geste, Geste::Taper { .. }) && t.effet == Effet::EnvoyeNonVerifie && t.livraison == Livraison::Envoye);
    if !conforme {
        return t.avec_preuve("puis", format!("{p} NON envoyée : saisie non relue conforme"));
    }
    if let Err(e) = activer(etat, hwnd).await {
        return t.avec_preuve("puis", format!("{p} NON envoyée : fenêtre non activée ({e})"));
    }
    if !cle.is_empty() {
        let _ = uia_agir(etat, cle, ActionUia::Focus, echeance).await;
    }
    match geste(etat, Operation::Touches { hwnd, combos: vec![p.clone()] }, echeance).await {
        Ok(Compte { resultat: Ok(()), .. }) => t.avec_preuve("puis", format!("{p} envoyée après la saisie conforme")),
        Ok(Compte { resultat: Err(e), .. }) => {
            let r = logique::tentative_de_entree(&e, etat.poste.arret(), "touche(s)").raison;
            t.avec_preuve("puis", format!("{p} NON envoyée ({r})"))
        }
        Err(e) => t.avec_preuve("puis", format!("{p} peut-être envoyée ({e})")),
    }
}

/// Cocher / décocher par UIA : état relu avant (déjà fait), Toggle (jusqu'à trois fois pour une case à trois états),
/// Select pour un radio, relecture stable.
async fn cocher_uia(etat: &Etat, req: &Requete, cle: &str, n: &Noeud, echeance: Instant) -> Tentative {
    let voulu = if matches!(req.geste, Geste::Cocher) { "coché" } else { "décoché" };
    if let Some(t) = prealables_case(req, n) {
        return t;
    }
    let mut courant = etat_case(n);
    if courant == Some(voulu) {
        return Tentative::deja_fait(format!("relu {voulu} avant d'agir")).avec_preuve("relu", "état avant le geste : déjà celui demandé");
    }
    let action = if n.a_motif("toggle") {
        ActionUia::Basculer
    } else if n.a_motif("selection_item") && voulu == "coché" {
        ActionUia::Selectionner
    } else if n.a_motif("invoke") {
        ActionUia::Invoquer
    } else {
        return Tentative::non_envoye("ni Toggle, ni Selection, ni Invoke : à la souris");
    };
    let mut faits = vec![];
    for _ in 0..3 {
        match uia_agir(etat, cle, action.clone(), echeance).await {
            Issue::Fait(f) => faits.push(f),
            Issue::Rien(r) if faits.is_empty() => return Tentative::non_envoye(r),
            Issue::Rien(r) => return Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{} ; puis : {r}", faits.join(" ; "))),
            Issue::PeutEtre(r) => return Tentative::peut_etre(r),
        }
        let (lu, est_stable) = stable(etat, cle, echeance, etat_case).await;
        match lu {
            Some(e) if e == voulu => {
                return Tentative::envoye(Effet::Verifie, faits.join(" ; ")).avec_preuve("relu", voulu);
            }
            _ if !est_stable => {
                return Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{} ; état non relu de façon stable", faits.join(" ; ")));
            }
            Some(e) if Some(e) == courant || action != ActionUia::Basculer => {
                return Tentative::envoye(Effet::SansEffetProbable, format!("{} ; état relu inchangé ({e}) après stabilité", faits.join(" ; ")));
            }
            Some(e) => courant = Some(e),
            None => return Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{} ; état non lisible", faits.join(" ; "))),
        }
    }
    Tentative::envoye(Effet::SansEffetProbable, format!("{} ; état voulu non atteint", faits.join(" ; ")))
}

/// Refus d'usage d'une case : un radio ne se décoche pas ; ce qui ne se coche pas.
fn prealables_case(req: &Requete, n: &Noeud) -> Option<Tentative> {
    if matches!(req.geste, Geste::Decocher) && n.role == "radio" {
        return Some(Tentative::refus(Code::Usage, "un bouton radio ne se décoche pas : coche l'autre option"));
    }
    if !logique::role_cochable(n) {
        return Some(Tentative::refus(Code::Usage, format!("{} n'est pas une case à cocher", n.resume())));
    }
    None
}

/// La valeur affichée d'un élément, relue à l'instant.
async fn valeur_relue(etat: &Etat, cle: &str) -> Option<String> {
    etat.uia.relire(cle).await.ok().flatten().and_then(|n| n.valeur).map(|v| v.trim().to_string())
}

/// Touches envoyées au vrai clavier ; `Err` = la tentative à rendre (STOP, frappe bloquée, peut-être parti).
async fn touches_au_clavier(etat: &Etat, f: &Fenetre, combos: &[&str], echeance: Instant) -> Result<(), Tentative> {
    let combos: Vec<String> = combos.iter().map(|c| c.to_string()).collect();
    let quoi = format!("touches : {}", combos.join(" "));
    match geste(etat, Operation::Touches { hwnd: f.hwnd, combos }, echeance).await {
        Ok(compte) => {
            let t = tentative_du_compte(&compte, "combinaison(s)", quoi);
            if t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie {
                Ok(())
            } else {
                Err(t)
            }
        }
        Err(e) => Err(Tentative::peut_etre(e)),
    }
}

/// `choisir` au clavier (liste native qui ne livre pas ses options à UI Automation, ex. WinForms) : l'élément au
/// point, le libellé tapé (recherche par préfixe des listes Win32), valeur relue ; sinon Début puis Bas, valeur
/// relue à CHAQUE pas, jusqu'à l'option ou la fin de la liste. Jamais validé par Entrée.
async fn choisir_au_clavier(etat: &Etat, cle: &str, f: &Fenetre, option: &str, echeance: Instant) -> Tentative {
    let voulu = normaliser(option);
    let conforme = |v: &Option<String>| v.as_deref().is_some_and(|v| normaliser(v) == voulu);
    let frappe = Operation::Frappe { hwnd: f.hwnd, avant: vec![], texte: option.to_string(), coller: false, secret: false };
    match geste(etat, frappe, echeance).await {
        Ok(compte) => {
            let t = tentative_du_compte(&compte, "caractère(s)", "libellé tapé".into());
            if !(t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie) {
                return t;
            }
        }
        Err(e) => return Tentative::peut_etre(e),
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    let mut v = valeur_relue(etat, cle).await;
    if conforme(&v) {
        return Tentative::envoye(Effet::Verifie, "option choisie au clavier (libellé tapé)")
            .avec_preuve("relu", format!("valeur : « {} »", v.unwrap_or_default()));
    }
    if let Err(t) = touches_au_clavier(etat, f, &["Home"], echeance).await {
        return t;
    }
    let mut precedente: Option<String> = None;
    for pas in 0..300 {
        if Instant::now() >= echeance {
            break;
        }
        tokio::time::sleep(Duration::from_millis(90)).await;
        v = valeur_relue(etat, cle).await;
        if conforme(&v) {
            return Tentative::envoye(Effet::Verifie, format!("option choisie au clavier (Début, puis Bas ×{pas})"))
                .avec_preuve("relu", format!("valeur : « {} »", v.unwrap_or_default()));
        }
        if v.is_none() || (pas > 0 && v == precedente) {
            break;
        }
        precedente = v.clone();
        if let Err(t) = touches_au_clavier(etat, f, &["Down"], echeance).await {
            return t;
        }
    }
    Tentative::envoye(
        Effet::EnvoyeNonVerifie,
        match v {
            Some(v) => format!("option « {option} » non atteinte au clavier ; la liste montre « {v} »"),
            None => format!("option « {option} » : valeur de la liste illisible après les touches"),
        },
    )
}

/// `regler` au clavier (curseur sans RangeValue, ex. WinForms) : la valeur relue doit être un nombre ; Droite ou
/// Gauche, valeur relue à chaque pas, jusqu'à la valeur voulue (ou plus de mouvement).
async fn regler_au_clavier(etat: &Etat, cle: &str, n: &Noeud, f: &Fenetre, voulu: f64, echeance: Instant) -> Tentative {
    let nombre = |v: &Option<String>| -> Option<f64> {
        let t: String = v.as_deref()?.chars().filter(|c| c.is_ascii_digit() || matches!(c, '-' | ',' | '.')).collect();
        t.replace(',', ".").parse().ok()
    };
    // Un curseur Win32 natif donne sa vraie position par ses messages (UIA n'en montre parfois qu'un pourcentage).
    let natif = etat.uia.position_curseur(cle).await.ok().flatten();
    if let Some((min, max, _)) = natif {
        if voulu < min as f64 || voulu > max as f64 {
            return Tentative::refus(Code::Usage, format!("{voulu} hors des bornes du curseur ({min} à {max}) : rien n'est parti"));
        }
    }
    let depart = match natif.map(|(_, _, p)| p as f64).or(nombre(&n.valeur)).or(nombre(&valeur_relue(etat, cle).await)) {
        Some(x) => x,
        None => return Tentative::non_envoye("valeur du curseur illisible (ni RangeValue ni nombre affiché) : rien n'est parti"),
    };
    if (depart - voulu).abs() < 1e-9 {
        return Tentative::deja_fait(format!("relu {depart} avant d'agir"));
    }
    let touche = if voulu > depart { "Right" } else { "Left" };
    let mut courant = depart;
    for pas in 1..=1000 {
        if Instant::now() >= echeance {
            break;
        }
        if let Err(t) = touches_au_clavier(etat, f, &[touche], echeance).await {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        let lu = if natif.is_some() {
            etat.uia.position_curseur(cle).await.ok().flatten().map(|(_, _, p)| p as f64)
        } else {
            nombre(&valeur_relue(etat, cle).await)
        };
        match lu {
            Some(x) if (x - voulu).abs() < 1e-9 => {
                return Tentative::envoye(Effet::Verifie, format!("réglé au clavier ({touche} ×{pas})")).avec_preuve("relu", format!("{x}"));
            }
            Some(x) if (x - courant).abs() < 1e-9 || (x - voulu).signum() != (courant - voulu).signum() => {
                return Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{voulu} non atteint au clavier : relu {x} après {pas} touche(s)"));
            }
            Some(x) => courant = x,
            None => return Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{pas} touche(s) envoyée(s) ; valeur illisible ensuite")),
        }
    }
    Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{voulu} non atteint au clavier : relu {courant}"))
}

// ---------------------------------------------------------------------------------------------------------------
// A3 / A4 : la vraie souris, le vrai clavier.

async fn a3(etat: &Etat, req: &Requete, c: &Candidat, echeance: Instant, sur_image: bool) -> Tentative {
    let g = &req.geste;
    let o = &req.options;
    match g {
        Geste::Lire => return lire_a3(etat, c, sur_image, echeance).await,
        Geste::Montrer | Geste::Attendre { .. } => {
            return Tentative::non_envoye(format!("{} : pas de chemin souris/clavier sous Windows (UI Automation seulement)", g.verbe()))
        }
        Geste::Choisir { .. } | Geste::Regler { .. } if c.cle.is_none() || sur_image => {
            return Tentative::non_envoye(format!(
                "{} au clavier : il faut un élément lu par UI Automation (pas un point ni un texte lu sur l'image) : rien n'est parti",
                g.verbe()
            ))
        }
        Geste::Taper { .. } | Geste::Remplir { .. } if sur_image => {
            return Tentative::non_envoye(format!(
                "{} sur une cible lue sur l'image : rien ne prouve que c'est un champ (rien n'est tapé) — clique le champ, puis `taper` sans cible",
                g.verbe()
            ))
        }
        _ => {}
    }
    let Some(f) = c.fenetre.clone() else {
        return Tentative::non_envoye("cible sans fenêtre connue : rien n'est parti");
    };

    // Préalables sans envoi : état relu avant (gestes idempotents), forme de la cible.
    if let Some(t) = prealables_a3(etat, req, c, echeance).await {
        return t;
    }

    // 1. La fenêtre activée et confirmée.
    let mut contexte = vec![];
    match activer(etat, f.hwnd).await {
        Ok(true) => contexte.push(Preuve::new("fenêtre", format!("« {} » déjà active", f.titre))),
        Ok(false) => contexte.push(Preuve::new("fenêtre", format!("« {} » activée et confirmée", f.titre))),
        Err(e) => return Tentative::non_envoye(format!("fenêtre « {} » non activée ({e}) : rien n'est parti", f.titre)),
    }

    // 2. Le geste.
    let t = match g {
        Geste::Cliquer { .. } | Geste::Survoler | Geste::Defiler { .. } | Geste::Glisser { .. } | Geste::Cocher | Geste::Decocher => {
            let (x, y) = match point_de(etat, c, &f, echeance).await {
                Ok(p) => p,
                Err(t) => return t.avec_contexte(contexte),
            };
            match hit_test(etat, c, &f, x, y, echeance).await {
                Ok(p) => contexte.push(p),
                Err(t) => return t.avec_contexte(contexte),
            }
            let op = match g {
                Geste::Cliquer { bouton, nombre } => {
                    Operation::Cliquer { x, y, bouton: *bouton, nombre: *nombre, avec: o.avec.clone(), lent: o.lent }
                }
                Geste::Cocher | Geste::Decocher => {
                    Operation::Cliquer { x, y, bouton: Bouton::Gauche, nombre: 1, avec: vec![], lent: o.lent }
                }
                Geste::Survoler => Operation::Survoler { x, y, lent: o.lent },
                Geste::Defiler { sens, quantite } => Operation::Molette { x, y, sens: *sens, crans: (*quantite).clamp(1, 50) },
                Geste::Glisser { vers } => {
                    let (v, fd) = match destination(etat, vers, echeance).await {
                        Ok(d) => d,
                        Err(e) => return Tentative::non_envoye(format!("{e} : rien n'est parti")).avec_contexte(contexte),
                    };
                    let dest = Candidat { role: "point".into(), fenetre: Some(fd.clone()), ..Default::default() };
                    match hit_test(etat, &dest, &fd, v.0, v.1, echeance).await {
                        Ok(p) => contexte.push(Preuve::new("destination", p.detail)),
                        Err(t) => return t.avec_contexte(contexte),
                    }
                    Operation::Glisser { de: (x, y), vers: v, lent: o.lent }
                }
                _ => return Tentative::non_envoye("geste non pris en charge"),
            };
            let quoi = match &op {
                Operation::Cliquer { bouton, nombre, .. } => format!("clic {} ×{nombre} en ({x}, {y})", nom_bouton(*bouton)),
                Operation::Survoler { .. } => format!("pointeur amené en ({x}, {y})"),
                Operation::Molette { sens, crans, .. } => format!("{crans} cran(s) de molette vers {} en ({x}, {y})", nom_sens(*sens)),
                Operation::Glisser { vers, .. } => format!("glissé de ({x}, {y}) à ({}, {})", vers.0, vers.1),
                _ => String::new(),
            };
            let unite = if matches!(op, Operation::Molette { .. }) { "cran(s)" } else { "événement(s) de bouton" };
            let t = match geste(etat, op, echeance).await {
                Ok(compte) => tentative_du_compte(&compte, unite, quoi),
                Err(e) => Tentative::peut_etre(e),
            };
            if t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie && matches!(g, Geste::Cocher | Geste::Decocher) {
                relire_case(etat, req, c, t, echeance).await
            } else {
                t
            }
        }
        Geste::Taper { .. } | Geste::Remplir { .. } => frappe_a3(etat, req, c, &f, echeance).await,
        Geste::Choisir { .. } | Geste::Regler { .. } if c.cle.is_some() && c.noeud.is_some() => {
            let (Some(cle), Some(n)) = (&c.cle, &c.noeud) else {
                return Tentative::non_envoye("élément UIA absent : rien n'est parti").avec_contexte(contexte);
            };
            match mettre_au_point(etat, c, cle, n, &f, true, echeance).await {
                Ok((p, _)) => contexte.extend(p),
                Err(t) => return t.avec_contexte(contexte),
            }
            match g {
                Geste::Regler { valeur } => regler_au_clavier(etat, cle, n, &f, *valeur, echeance).await,
                Geste::Choisir { option } => choisir_au_clavier(etat, cle, &f, option, echeance).await,
                _ => Tentative::non_envoye("geste non pris en charge"),
            }
        }
        Geste::Touche { combos } => {
            if let (Some(cle), Some(n)) = (&c.cle, &c.noeud) {
                match mettre_au_point(etat, c, cle, n, &f, false, echeance).await {
                    Ok((p, _)) => contexte.extend(p),
                    Err(t) => return t.avec_contexte(contexte),
                }
            }
            match geste(etat, Operation::Touches { hwnd: f.hwnd, combos: combos.clone() }, echeance).await {
                Ok(compte) => tentative_du_compte(&compte, "combinaison(s)", format!("touches : {}", combos.join(" "))),
                Err(e) => Tentative::peut_etre(e),
            }
        }
        _ => Tentative::non_envoye("geste non pris en charge"),
    };
    t.avec_contexte(contexte)
}

fn nom_bouton(b: Bouton) -> &'static str {
    match b {
        Bouton::Gauche => "gauche",
        Bouton::Milieu => "milieu",
        Bouton::Droit => "droit",
    }
}

fn nom_sens(s: Sens) -> &'static str {
    match s {
        Sens::Haut => "le haut",
        Sens::Bas => "le bas",
        Sens::Gauche => "la gauche",
        Sens::Droite => "la droite",
    }
}

/// `lire` hors UIA : le texte lu sur l'image (A4), ou l'élément sous un point.
async fn lire_a3(etat: &Etat, c: &Candidat, sur_image: bool, echeance: Instant) -> Tentative {
    if sur_image {
        return Tentative::lu(c.nom.clone(), "texte lu sur l'image");
    }
    if c.role != "point" {
        return Tentative::non_envoye("lire : pas un geste de souris ni de clavier");
    }
    let Some(b) = c.boite else {
        return Tentative::non_envoye("lire : point inconnu");
    };
    match tokio::time::timeout_at(echeance, etat.uia.au_point(b.x, b.y)).await {
        Ok(Ok(Some(n))) if n.est_secret() => Tentative::refus(Code::Usage, format!("{} est un secret : jamais lu", n.resume())),
        Ok(Ok(Some(n))) => match tokio::time::timeout_at(echeance, etat.uia.texte(&n.cle, 200_000)).await {
            Ok(Ok(t)) => Tentative::lu(t, format!("texte de {} sous le point", n.resume())),
            Ok(Err(e)) => Tentative::non_envoye(e),
            Err(_) => Tentative::non_envoye("texte : pas de réponse avant l'échéance"),
        },
        Ok(Ok(None)) => Tentative::non_envoye("rien sous le point"),
        Ok(Err(e)) => Tentative::non_envoye(e),
        Err(_) => Tentative::non_envoye("lecture sous le point : pas de réponse avant l'échéance"),
    }
}

/// Avant A3, sans rien envoyer : refus d'usage (case, champ), et « déjà fait » relu à l'instant pour un geste
/// idempotent (le barreau d'une descente « relu inchangé » relit avant d'agir).
async fn prealables_a3(etat: &Etat, req: &Requete, c: &Candidat, echeance: Instant) -> Option<Tentative> {
    let frais = match &c.cle {
        Some(k) => relire(etat, k, echeance).await,
        None => None,
    };
    let n = frais.as_ref().or(c.noeud.as_ref());
    match &req.geste {
        Geste::Cocher | Geste::Decocher => {
            let n = n?;
            if let Some(t) = prealables_case(req, n) {
                return Some(t);
            }
            let voulu = if matches!(req.geste, Geste::Cocher) { "coché" } else { "décoché" };
            (frais.is_some() && etat_case(n) == Some(voulu)).then(|| {
                Tentative::deja_fait(format!("relu {voulu} avant d'agir")).avec_preuve("relu", "état avant le geste : déjà celui demandé")
            })
        }
        Geste::Remplir { valeur, mode, secret, multiligne } => {
            let v = valeur.texte().unwrap_or_default();
            if !*multiligne && (v.contains('\n') || v.contains('\r')) {
                return Some(Tentative::non_envoye(
                    "saut de ligne dans la valeur : au clavier il partirait comme Entrée — `--multiligne` dans une zone de texte",
                ));
            }
            let n = n?;
            if let Some(cv) = logique::conseil_remplir(&n.role) {
                return Some(Tentative::refus(Code::Usage, format!("{} : utilise `{cv}`", n.resume())));
            }
            if !est_champ(n) {
                return Some(Tentative::non_envoye(format!("{} n'est pas un champ de saisie : rien n'est tapé", n.resume())));
            }
            let voulu = match mode {
                ModeRemplir::Remplacer => v,
                ModeRemplir::Vider => "",
                ModeRemplir::Ajouter => return None,
            };
            let conforme = frais.is_some()
                && !*secret
                && !n.est_secret()
                && n.valeur.as_deref().map(logique::normaliser_saisie) == Some(logique::normaliser_saisie(voulu));
            conforme.then(|| {
                Tentative::deja_fait("valeur relue avant d'agir : déjà celle demandée")
                    .avec_preuve("relu", "contenu du champ déjà conforme, aucune frappe")
            })
        }
        Geste::Taper { .. } => {
            let n = n?;
            (!est_champ(n)).then(|| Tentative::non_envoye(format!("{} n'est pas un champ de saisie : rien n'est tapé", n.resume())))
        }
        _ => None,
    }
}

/// Le point d'un geste au pointeur : le centre de la boîte relue À L'INSTANT (cible UIA), de la boîte lue sur
/// l'image, le point donné ; sans cible, le pointeur s'il est dans la fenêtre, sinon son centre. Il doit tomber dans
/// la fenêtre (relue) et sur un écran.
async fn point_de(etat: &Etat, c: &Candidat, f: &Fenetre, echeance: Instant) -> Result<(i32, i32), Tentative> {
    let fraiche = fenetre_de(etat, f.hwnd).await.ok_or_else(|| Tentative::non_envoye(format!("fenêtre « {} » disparue : rien n'est parti", f.titre)))?;
    let (x, y) = if let Some(k) = &c.cle {
        let n = relire(etat, k, echeance).await.ok_or_else(|| Tentative::non_envoye(format!("« {} » a disparu juste avant le geste : rien n'est parti", c.nom)))?;
        if n.a_etat("hors vue") {
            return Err(Tentative::non_envoye(format!(
                "{} est hors vue : `ecran montrer {}` d'abord — rien n'est parti",
                n.resume(),
                c.id.as_deref().unwrap_or("eN")
            )));
        }
        match n.boite.filter(|b| !b.vide()) {
            Some(b) => b.centre(),
            None => return Err(Tentative::non_envoye(format!("{} n'a pas de boîte à l'écran : rien n'est parti", n.resume()))),
        }
    } else if c.role == "fenêtre" {
        let p = entrees::position_souris();
        if fraiche.boite.contient(p.0, p.1) {
            p
        } else {
            fraiche.boite.centre()
        }
    } else {
        match c.boite {
            Some(b) => b.centre(),
            None => return Err(Tentative::non_envoye("cible sans boîte : rien n'est parti")),
        }
    };
    if !fraiche.boite.contient(x, y) {
        let b = fraiche.boite;
        return Err(Tentative::non_envoye(format!(
            "le point ({x}, {y}) sort de la fenêtre « {} » ({},{} {}×{}) : rien n'est parti",
            f.titre, b.x, b.y, b.w, b.h
        )));
    }
    if !entrees::sur_un_ecran(x, y) {
        return Err(Tentative::non_envoye(format!("le point ({x}, {y}) n'est sur aucun écran : rien n'est parti")));
    }
    Ok((x, y))
}

/// Le hit-test d'un geste au pointeur : l'élément sous le point (UIA) doit être la cible ou l'un de ses descendants ;
/// pour un point ou un texte lu, il doit être dans la fenêtre visée. Sinon : refus, rien n'est parti.
async fn hit_test(etat: &Etat, c: &Candidat, f: &Fenetre, x: i32, y: i32, echeance: Instant) -> Result<Preuve, Tentative> {
    let n = match tokio::time::timeout_at(echeance, etat.uia.au_point(x, y)).await {
        Ok(Ok(Some(n))) => n,
        Ok(Ok(None)) => return Err(Tentative::non_envoye(format!("hit-test : aucun élément sous ({x}, {y}) — rien n'est parti"))),
        Ok(Err(e)) => return Err(Tentative::non_envoye(format!("hit-test impossible ({e}) : rien n'est parti"))),
        Err(_) => return Err(Tentative::non_envoye("hit-test : pas de réponse avant l'échéance — rien n'est parti")),
    };
    match &c.cle {
        Some(k) => {
            if &n.cle == k {
                return Ok(Preuve::new("hit-test", format!("({x}, {y}) : la cible elle-même")));
            }
            match tokio::time::timeout_at(echeance, etat.uia.contient(k, &n.cle)).await {
                Ok(Ok(true)) => Ok(Preuve::new("hit-test", format!("({x}, {y}) : {} dans la cible", n.resume()))),
                Ok(Ok(false)) => Err(Tentative::refus(
                    Code::Introuvable,
                    format!(
                        "le point ({x}, {y}) est recouvert par {} (fenêtre 0x{:08X}) : rien n'est parti",
                        n.resume(),
                        n.hwnd
                    ),
                )),
                Ok(Err(e)) => Err(Tentative::non_envoye(format!("hit-test : appartenance non vérifiée ({e}) — rien n'est parti"))),
                Err(_) => Err(Tentative::non_envoye("hit-test : pas de réponse avant l'échéance — rien n'est parti")),
            }
        }
        None if n.hwnd == f.hwnd => Ok(Preuve::new("hit-test", format!("({x}, {y}) : {} dans « {} »", n.resume(), f.titre))),
        None => Err(Tentative::refus(
            Code::Introuvable,
            format!(
                "le point ({x}, {y}) est recouvert par {} d'une autre fenêtre (0x{:08X}) : rien n'est parti",
                n.resume(),
                n.hwnd
            ),
        )),
    }
}

/// Met le champ au point : `uia` Focus, sinon (si permis) un clic au centre après hit-test ; puis le focus RELU.
/// `Ok` : preuves, et vrai si un clic est parti ; `Err` : la tentative à rendre (rien n'est tapé).
async fn mettre_au_point(
    etat: &Etat,
    c: &Candidat,
    cle: &str,
    n: &Noeud,
    f: &Fenetre,
    cliquer_si_besoin: bool,
    echeance: Instant,
) -> Result<(Vec<Preuve>, bool), Tentative> {
    let mut preuves = vec![];
    let mut clic = false;
    match uia_agir(etat, cle, ActionUia::Focus, echeance).await {
        Issue::Fait(_) => preuves.push(Preuve::new("mise au point", "focus UI Automation")),
        Issue::PeutEtre(r) => return Err(Tentative::peut_etre(r)),
        Issue::Rien(r) if cliquer_si_besoin => {
            let (x, y) = point_de(etat, c, f, echeance).await?;
            preuves.push(hit_test(etat, c, f, x, y, echeance).await?);
            let op = Operation::Cliquer { x, y, bouton: Bouton::Gauche, nombre: 1, avec: vec![], lent: false };
            let t = match geste(etat, op, echeance).await {
                Ok(compte) => tentative_du_compte(&compte, "événement(s) de bouton", format!("clic de mise au point en ({x}, {y})")),
                Err(e) => Tentative::peut_etre(e),
            };
            if !(t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie) {
                return Err(t);
            }
            clic = true;
            preuves.push(Preuve::new("mise au point", format!("focus UIA refusé ({r}) ; clic en ({x}, {y})")));
        }
        Issue::Rien(r) => preuves.push(Preuve::new("mise au point", format!("focus UIA refusé ({r})"))),
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    let focus = tokio::time::timeout_at(echeance, etat.uia.focus()).await;
    let Ok(Ok(Some(fo))) = focus else {
        preuves.push(Preuve::new("focus", "non relu (l'application ne l'annonce pas)"));
        return Ok((preuves, clic));
    };
    let dedans = fo.cle == cle
        || matches!(tokio::time::timeout_at(echeance, etat.uia.contient(cle, &fo.cle)).await, Ok(Ok(true)));
    if dedans {
        preuves.push(Preuve::new("focus", "relu sur le champ"));
        return Ok((preuves, clic));
    }
    let raison = format!("focus NON pris par {} (il est sur {}) : rien n'est tapé", n.resume(), fo.resume());
    let mut t = if clic { Tentative::envoye(Effet::SansEffetProbable, format!("clic de mise au point envoyé, {raison}")) } else { Tentative::non_envoye(raison) };
    t.preuves = preuves;
    Err(t)
}

/// `taper` / `remplir` au vrai clavier : champ mis au point et relu au focus (ou, sans cible, le focus de la fenêtre
/// de travail vérifié), touches préalables, texte (ou collage), relecture stable, `--entree` / `--tab`.
async fn frappe_a3(etat: &Etat, req: &Requete, c: &Candidat, f: &Fenetre, echeance: Instant) -> Tentative {
    let o = &req.options;
    let mut contexte = vec![];
    // Le champ relu ensuite (sa clé, sa valeur d'avant), s'il est connu.
    let mut champ: Option<(String, Option<String>, bool)> = None;
    // Un clic de mise au point est parti : la livraison n'est plus « rien », quoi qu'il arrive ensuite.
    let mut clic_envoye = false;
    match (&c.cle, &c.noeud) {
        (Some(cle), Some(n)) => {
            match mettre_au_point(etat, c, cle, n, f, true, echeance).await {
                Ok((p, clic)) => {
                    contexte.extend(p);
                    clic_envoye = clic;
                }
                Err(t) => return t,
            }
            let avant = relire(etat, cle, echeance).await.and_then(|m| m.valeur).or_else(|| n.valeur.clone());
            champ = Some((cle.clone(), avant, n.est_secret()));
        }
        _ => {
            // Un point `X Y` : le clic de mise au point d'abord (hit-test : la fenêtre visée).
            if c.role == "point" {
                let (x, y) = match point_de(etat, c, f, echeance).await {
                    Ok(p) => p,
                    Err(t) => return t,
                };
                match hit_test(etat, c, f, x, y, echeance).await {
                    Ok(p) => contexte.push(p),
                    Err(t) => return t,
                }
                let op = Operation::Cliquer { x, y, bouton: Bouton::Gauche, nombre: 1, avec: vec![], lent: o.lent };
                let t = match geste(etat, op, echeance).await {
                    Ok(compte) => tentative_du_compte(&compte, "événement(s) de bouton", format!("clic de mise au point en ({x}, {y})")),
                    Err(e) => Tentative::peut_etre(e),
                };
                if !(t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie) {
                    return t.avec_contexte(contexte);
                }
                clic_envoye = true;
                contexte.push(Preuve::new("mise au point", format!("clic en ({x}, {y})")));
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            // Sans cible : le focus de la fenêtre de travail ne doit pas être un bouton (une frappe l'actionnerait).
            if let Ok(Ok(Some(fo))) = tokio::time::timeout_at(echeance, etat.uia.focus()).await {
                if fo.hwnd == f.hwnd {
                    if logique::role_actionnable(&fo.role) {
                        return Tentative::refus(
                            Code::Introuvable,
                            format!(
                                "le focus est sur {} ({}), pas sur un champ : une frappe l'actionnerait, rien n'est tapé — vise le champ par son eN (`ecran regard`)",
                                fo.resume(),
                                fo.role
                            ),
                        );
                    }
                    if est_champ(&fo) {
                        contexte.push(Preuve::new("champ au focus", fo.resume()));
                        champ = Some((fo.cle.clone(), fo.valeur.clone(), fo.est_secret()));
                    }
                }
            }
        }
    }
    let (texte, avant_touches, attendu_exact): (String, Vec<String>, bool) = match &req.geste {
        Geste::Taper { texte } => {
            let t = texte.texte().unwrap_or_default().to_string();
            let avant = if c.cle.is_some() { vec!["ctrl+End".to_string()] } else { vec![] };
            (t, avant, false)
        }
        Geste::Remplir { valeur, mode, multiligne, .. } => {
            let v = valeur.texte().unwrap_or_default().to_string();
            match mode {
                ModeRemplir::Vider => (String::new(), vec!["ctrl+a".into(), "BackSpace".into()], true),
                ModeRemplir::Remplacer if v.is_empty() => (String::new(), vec!["ctrl+a".into(), "BackSpace".into()], true),
                ModeRemplir::Remplacer => (v, vec!["ctrl+a".into()], true),
                ModeRemplir::Ajouter => (v, vec![if *multiligne { "ctrl+End".into() } else { "End".into() }], false),
            }
        }
        _ => return Tentative::non_envoye("geste non pris en charge"),
    };
    let op = Operation::Frappe {
        hwnd: f.hwnd,
        avant: avant_touches,
        texte: texte.clone(),
        coller: o.coller,
        secret: o.coller && o.secret,
    };
    let quoi = if o.coller { "collé par ctrl+v".to_string() } else { "frappe envoyée".to_string() };
    let t = match geste(etat, op, echeance).await {
        Ok(compte) => tentative_du_compte(&compte, "caractère(s)", quoi),
        Err(e) => Tentative::peut_etre(e),
    };
    if clic_envoye && t.livraison == Livraison::NonEnvoye {
        // Rien n'est tapé, mais le clic de mise au point est parti (jamais un « rien n'est parti » ni un ⛔ ici).
        let mut p = Tentative::envoye(Effet::Partiel, format!("clic de mise au point envoyé, puis rien de tapé : {}", t.raison));
        p.preuves = t.preuves;
        return p.avec_contexte(contexte);
    }
    if !(t.livraison == Livraison::Envoye && t.effet == Effet::EnvoyeNonVerifie) {
        return t.avec_contexte(contexte);
    }

    // Relecture du champ.
    let secret_geste = req.geste.secret() || (o.coller && o.secret);
    let t = match champ {
        Some((_, _, true)) => t.avec_preuve("relu", "champ secret : jamais relu (ni valeur ni longueur sous Windows)"),
        Some(_) if secret_geste => t.avec_preuve("relu", "saisie secrète : jamais relue"),
        Some((cle, avant, false)) => {
            let (apres, est_stable) = stable(etat, &cle, echeance, |n| n.valeur.clone()).await;
            let voulu_exact = match (&req.geste, attendu_exact) {
                (Geste::Remplir { .. }, true) => Some(texte.clone()),
                (Geste::Remplir { mode: ModeRemplir::Ajouter, .. }, _) => avant.as_ref().map(|a| format!("{a}{texte}")),
                _ => None,
            };
            let attendu = match &voulu_exact {
                Some(v) => Attendu::Exact(v),
                None => Attendu::Contient(&texte),
            };
            let t = juger_saisie(t, attendu, avant.as_deref(), apres.as_deref(), est_stable);
            puis_si_conforme(etat, req, &cle, f.hwnd, t, echeance).await
        }
        None => {
            let t = t.avec_preuve("relu", "contenu du champ non relu (aucun champ connu au focus)");
            puis_si_conforme(etat, req, "", f.hwnd, t, echeance).await
        }
    };
    t.avec_contexte(contexte)
}

/// Après un clic sur une case : l'état relu après stabilité.
async fn relire_case(etat: &Etat, req: &Requete, c: &Candidat, t: Tentative, echeance: Instant) -> Tentative {
    let Some(cle) = &c.cle else {
        return t.avec_preuve("relu", "case lue sur l'image : état non relisible");
    };
    let voulu = if matches!(req.geste, Geste::Cocher) { "coché" } else { "décoché" };
    let avant = c.noeud.as_ref().and_then(etat_case);
    let (lu, est_stable) = stable(etat, cle, echeance, etat_case).await;
    let mut v = match lu {
        Some(e) if e == voulu => Tentative::envoye(Effet::Verifie, "clic, état relu conforme").avec_preuve("relu", voulu),
        Some(e) if est_stable && Some(e) == avant => {
            Tentative::envoye(Effet::SansEffetProbable, format!("clic envoyé, état relu inchangé ({e}) après stabilité"))
        }
        _ => return t.avec_preuve("relu", "état non relu de façon stable"),
    };
    v.preuves.extend(t.preuves);
    v
}

// ---------------------------------------------------------------------------------------------------------------
// Après le geste : vérification.

/// Ce qu'on retient avant le geste pour juger après.
#[derive(Clone, Debug, Default)]
struct Photo {
    fenetres: HashSet<Hwnd>,
    /// `--verifier` : les occurrences déjà là avant le geste (elles ne prouvent rien).
    attendu_deja: HashSet<String>,
}

fn motif_hwnd(h: Hwnd) -> String {
    format!("0x{h:X}")
}

async fn photo_avant(etat: &Etat, c: &Candidat, attendu: Option<&str>) -> Photo {
    let mut p = Photo::default();
    if let Ok(f) = etat.fenetres().await {
        p.fenetres = f.iter().map(|w| w.hwnd).collect();
    }
    if let Some(a) = attendu.map(str::trim).filter(|a| !a.is_empty()) {
        let mut vues: Vec<Hwnd> = vec![];
        for h in c.hwnd().into_iter().chain(std::iter::once(entrees::fenetre_active())) {
            if h == 0 || vues.contains(&h) {
                continue;
            }
            vues.push(h);
            if let Ok(carte) = etat.carte(Some(&motif_hwnd(h)), 4000).await {
                p.attendu_deja.extend(logique::occurrences(&carte.noeuds, a, h));
            }
        }
    }
    p
}

struct Verification {
    preuves: Vec<Preuve>,
    apparus: Vec<ecran_commun::enveloppe::Apparu>,
    /// `--verifier` : vu (`Some(true)`), pas vu (`Some(false)`), pas demandé (`None`).
    vu: Option<bool>,
    preuve_vu: Option<Preuve>,
    raison: String,
}

/// Après un geste parti : `--verifier "texte"` attendu jusqu'à l'échéance dans la fenêtre de la cible, l'active et
/// les fenêtres apparues (seule une occurrence NOUVELLE compte) ; sinon un court temps de calme ; puis les fenêtres
/// apparues.
async fn verifier_apres(etat: &Etat, photo: &Photo, attendu: Option<&str>, c: &Candidat, echeance: Instant) -> Verification {
    let mut v = Verification { preuves: vec![], apparus: vec![], vu: None, preuve_vu: None, raison: String::new() };
    let debut = Instant::now();
    match attendu {
        Some(a) => {
            let mut vu = false;
            'attente: loop {
                let fenetres = etat.fenetres().await.unwrap_or_default();
                let mut hwnds: Vec<Hwnd> = c.hwnd().into_iter().collect();
                hwnds.push(entrees::fenetre_active());
                hwnds.extend(fenetres.iter().filter(|f| !photo.fenetres.is_empty() && !photo.fenetres.contains(&f.hwnd)).map(|f| f.hwnd));
                let mut vues: Vec<Hwnd> = vec![];
                for h in hwnds {
                    if h == 0 || vues.contains(&h) || vues.len() >= 4 {
                        continue;
                    }
                    vues.push(h);
                    let Ok(carte) = etat.carte(Some(&motif_hwnd(h)), 4000).await else { continue };
                    if let Some(n) = logique::premiere_nouvelle(&carte.noeuds, a, &photo.attendu_deja, h) {
                        let titre = fenetres.iter().find(|f| f.hwnd == h).map(|f| f.titre.clone()).unwrap_or_default();
                        let id = if n.id.is_empty() { String::new() } else { format!(" {}", n.id) };
                        v.preuve_vu = Some(Preuve::new("relu", format!("« {a} » visible : {}{id} dans « {titre} »", n.resume())));
                        vu = true;
                        break 'attente;
                    }
                }
                if Instant::now() + Duration::from_millis(300) >= echeance {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            if !vu && !photo.attendu_deja.is_empty() {
                v.preuves.push(Preuve::new("relu", format!("« {a} » était déjà affiché avant le geste : cette occurrence ne prouve rien")));
            }
            if !vu {
                v.raison = format!("pas lu en {:.1} s", debut.elapsed().as_secs_f64());
            }
            v.vu = Some(vu);
        }
        None => {
            let fin = (Instant::now() + Duration::from_millis(500)).min(echeance);
            tokio::time::sleep_until(fin).await;
        }
    }
    if let Ok(f) = etat.fenetres().await {
        v.apparus = logique::apparus(&photo.fenetres, &f);
    }
    v
}

/// Le succès d'un barreau : relecture d'après (apparitions, `--verifier`), puis l'enveloppe.
async fn reussir(
    etat: &Etat,
    mut b: Bilan<'_>,
    t: &Tentative,
    photo: &Photo,
    c: &Candidat,
    active_avant: Hwnd,
    echeance: Instant,
) -> Enveloppe {
    // « Déjà fait » relu par ce barreau alors qu'un barreau PRÉCÉDENT a envoyé le geste : l'effet est arrivé après
    // l'envoi, c'est un succès vérifié, pas « aucun geste envoyé ».
    let apres_envoi = t.effet == Effet::DejaFait && b.livraison != Livraison::NonEnvoye;
    let deja = t.effet == Effet::DejaFait && !apres_envoi;
    let mut effet = if apres_envoi { Effet::Verifie } else { t.effet };
    if apres_envoi {
        b.preuves.insert(0, Preuve::new("relu", "état voulu relu après l'envoi d'un barreau précédent (effet arrivé en retard)"));
    }
    let desc = b.desc();
    let mut resume = logique::phrase_succes(b.req, &desc, deja);
    let par_uia = b.chemin.last().is_some_and(|e| e.barreau == Barreau::A1Atspi);
    if let Some(f) = &c.fenetre {
        if par_uia && f.hwnd != active_avant && !b.req.geste.est_lecture() {
            resume.push_str(&format!(" — dans « {} » (pas la fenêtre active)", f.titre));
        }
    }
    let mut code = Code::Succes;
    let mut suite = None;
    let attendu = b.req.options.verifier.as_deref().map(str::trim).filter(|a| !a.is_empty());
    if !b.req.geste.est_lecture() && (t.livraison == Livraison::Envoye || attendu.is_some()) {
        let v = match tokio::time::timeout_at(echeance + GRACE, verifier_apres(etat, photo, attendu, c, echeance)).await {
            Ok(v) => v,
            Err(_) => Verification { preuves: vec![], apparus: vec![], vu: attendu.map(|_| false), preuve_vu: None, raison: "relecture trop longue".into() },
        };
        b.preuves.extend(v.preuves);
        b.apparus.extend(v.apparus);
        if let Some(a) = attendu {
            if v.vu == Some(true) {
                effet = Effet::Verifie;
                if let Some(p) = v.preuve_vu {
                    b.preuves.insert(0, p);
                }
            } else {
                code = Code::Introuvable;
                if effet == Effet::Verifie {
                    effet = Effet::EnvoyeNonVerifie;
                }
                let pourquoi = if v.raison.is_empty() { String::new() } else { format!(" ({})", v.raison) };
                resume = format!("{resume}, mais « {a} » n'est pas vu{pourquoi}");
                suite = Some(if b.livraison == Livraison::NonEnvoye {
                    "rien n'est parti : relis l'écran (`ecran regard`)".to_string()
                } else {
                    "relis l'écran (`ecran regard`) avant de refaire : le geste est parti".to_string()
                });
            }
        }
    }
    b.finir(resume, effet, code, suite)
}

// ---------------------------------------------------------------------------------------------------------------
// Journal.

/// Une ligne de journal : JAMAIS une valeur saisie (seulement sa longueur), jamais le corps de la requête.
fn journaliser(etat: &Etat, req: &Requete, e: &Enveloppe, fenetre: &str) {
    let mut args = serde_json::Map::new();
    if let Some(c) = &req.cible {
        args.insert("cible".into(), Value::String(c.decrire()));
    }
    if let Some(n) = req.geste.saisie().and_then(|s| s.longueur()) {
        args.insert("caracteres".into(), json!(n));
    }
    if let Geste::Touche { combos } = &req.geste {
        args.insert("touches".into(), json!(combos));
    }
    if let Some(d) = &req.options.dans {
        args.insert("dans".into(), Value::String(d.clone()));
    }
    args.insert("livraison".into(), json!(e.livraison));
    args.insert("effet".into(), json!(e.effet));
    args.insert(
        "chemin".into(),
        json!(e.chemin.iter().map(|s| format!("{}:{:?}", s.barreau.nom(), s.resultat)).collect::<Vec<_>>()),
    );
    args.insert("duree_ms".into(), json!(e.duree_ms));
    etat.poste.journaliser(&req.lecteur, req.geste.verbe(), Value::Object(args), &e.code_sortie.valeur().to_string(), fenetre);
}

// ---------------------------------------------------------------------------------------------------------------
// POST /attendre

/// `POST /attendre` : attend qu'un texte apparaisse (ou disparaisse si `disparu`) dans la fenêtre (motif) ou
/// l'active, relue toutes les 300 ms, au plus `max_s` secondes. Lecture : ni réservation ni garde.
pub async fn attendre(etat: &Etat, lecteur: &str, texte: &str, disparu: bool, fenetre: Option<&str>, max_s: f64) -> Enveloppe {
    let debut = Instant::now();
    let max_s = if max_s.is_finite() { max_s.clamp(0.1, 600.0) } else { 10.0 };
    let req = Requete {
        lecteur: lecteur.to_string(),
        geste: Geste::Attendre { texte: Some(texte.to_string()), disparu, delai_s: max_s },
        cible: None,
        options: Options::default(),
        etat: None,
    };
    let mut b = Bilan::nouveau(&req, debut);
    b.secs = max_s;
    if texte.trim().is_empty() {
        return b.conclure(Fin::usage("attendre : texte vide"));
    }
    let fin = debut + Duration::from_secs_f64(max_s);
    let mut lectures = 0usize;
    let mut derniere_erreur: Option<String> = None;
    loop {
        match tokio::time::timeout_at(fin.max(Instant::now() + Duration::from_millis(500)), etat.carte(fenetre, 4000)).await {
            Ok(Ok(carte)) => {
                lectures += 1;
                let titre = carte
                    .cible
                    .and_then(|h| carte.fenetres.iter().find(|f| f.hwnd == h))
                    .map(|f| f.titre.clone())
                    .unwrap_or_default();
                match (logique::trouver_texte(&carte.noeuds, texte), disparu) {
                    (Some(n), false) => {
                        let id = if n.id.is_empty() { String::new() } else { format!(" {}", n.id) };
                        b.etape(Barreau::P2Atspi, ResultatEtape::Trouve, format!("{lectures} lecture(s)"));
                        b.preuves.push(Preuve::new("relu", format!("« {texte} » visible : {}{id} dans « {titre} »", n.resume())));
                        b.cible = Some(CibleVue {
                            reference: (!n.id.is_empty()).then(|| n.id.clone()),
                            nom: n.nom.clone(),
                            role: n.role.clone(),
                            source: "uia".into(),
                        });
                        let resume = logique::phrase_succes(&req, "", false);
                        return b.finir(resume, Effet::Verifie, Code::Succes, None);
                    }
                    (None, true) => {
                        b.etape(Barreau::P2Atspi, ResultatEtape::Trouve, format!("absent à la lecture {lectures}"));
                        b.preuves.push(Preuve::new("relu", format!("« {texte} » n'est plus affiché dans « {titre} »")));
                        let resume = logique::phrase_succes(&req, "", false);
                        return b.finir(resume, Effet::Verifie, Code::Succes, None);
                    }
                    _ => {}
                }
            }
            Ok(Err(e)) => derniere_erreur = Some(e),
            Err(_) => derniere_erreur = Some("lecture trop longue".into()),
        }
        if Instant::now() + Duration::from_millis(300) >= fin {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let raison = match &derniere_erreur {
        Some(e) if lectures == 0 => e.clone(),
        _ => format!("{lectures} lecture(s)"),
    };
    b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, raison);
    let resume = if disparu {
        format!("« {texte} » toujours affiché après {max_s:.1} s")
    } else {
        format!("« {texte} » pas vu en {max_s:.1} s")
    };
    b.finir(resume, Effet::SansEffetProbable, Code::Introuvable, Some("relis l'écran (`ecran regard`)".into()))
}

// ---------------------------------------------------------------------------------------------------------------
// POST /fenetre

/// `POST /fenetre` : met au premier plan la fenêtre (`0xHWND` > titre exact > contient > la plus en avant),
/// CONFIRMÉ. Une fenêtre de l'utilisateur seulement avec `dans` (son titre). Rend le message ou (code, message).
pub async fn fenetre(etat: &Etat, lecteur: &str, motif: &str, dans: Option<&str>) -> Result<String, (Code, String)> {
    let m = motif.trim();
    if m.is_empty() {
        return Err((Code::Usage, "fenetre : motif vide (titre, processus ou 0xHWND)".into()));
    }
    controler(etat, lecteur).await?;
    let fenetres = etat.fenetres().await.map_err(|e| (Code::Introuvable, format!("fenêtres illisibles : {e}")))?;
    let Some(f) = Etat::choisir(&fenetres, Some(m)).cloned() else {
        return Err((Code::Introuvable, format!("aucune fenêtre ne correspond à « {m} » — `ecran fenetres` les liste")));
    };
    let r = match logique::garde_propriete(&f, dans) {
        Err(fin) => Err(fin.en_reponse()),
        Ok(()) => match activer(etat, f.hwnd).await {
            Ok(_) => Ok(format!("✓ fenêtre activée : « {} » (0x{:08X})", f.titre, f.hwnd)),
            Err(e) => Err((Code::Introuvable, format!("fenêtre « {} » (0x{:08X}) non activée : {e}", f.titre, f.hwnd))),
        },
    };
    let mut args = serde_json::Map::new();
    args.insert("motif".into(), Value::String(m.to_string()));
    if let Some(d) = dans {
        args.insert("dans".into(), Value::String(d.to_string()));
    }
    let sortie = match &r {
        Ok(_) => "0".to_string(),
        Err((c, _)) => c.valeur().to_string(),
    };
    etat.poste.journaliser(lecteur, "fenetre", Value::Object(args), &sortie, &f.titre);
    r
}

// ---------------------------------------------------------------------------------------------------------------
// POST /lancer

/// `ShellExecuteExW` (verbe « open ») : un nom (`notepad`, `calc`, `msedge`, `outlook` — chemins d'applis du
/// registre), un chemin, un raccourci `.lnk`, une URL. Rend le pid du processus lancé quand Windows le donne (pas
/// pour une appli déjà ouverte qui reçoit la demande) ; le handle est TOUJOURS refermé.
fn lancer_shell(programme: &str, parametres: &str) -> Result<Option<u32>, String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::System::Threading::GetProcessId;
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let fichier: Vec<u16> = programme.encode_utf16().chain(std::iter::once(0)).collect();
    let params: Vec<u16> = parametres.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY : COM pour ce fil (associations de fichiers, raccourcis) ; défait plus bas s'il a réussi.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(fichier.as_ptr()),
        lpParameters: if parametres.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY : `info` est initialisée, sa taille posée ; `fichier` et `params` (UTF-16 terminés par NUL) vivent
    // jusqu'à la fin de la fonction.
    let r = unsafe { ShellExecuteExW(&mut info) };
    let pid = if info.hProcess.is_invalid() {
        None
    } else {
        // SAFETY : `hProcess` vient d'être rendu par ShellExecuteExW (SEE_MASK_NOCLOSEPROCESS) : il est à nous, lu
        // puis refermé une seule fois.
        let p = unsafe { GetProcessId(info.hProcess) };
        // SAFETY : idem.
        let _ = unsafe { CloseHandle(info.hProcess) };
        (p != 0).then_some(p)
    };
    if com.is_ok() {
        // SAFETY : équilibre le CoInitializeEx réussi de ce fil.
        unsafe { CoUninitialize() };
    }
    r.map(|_| pid).map_err(|e| e.message())
}

/// `POST /lancer` : lance un programme (CreateProcess / ShellExecute pour un nom comme `notepad`, `calc`,
/// `msedge`, `outlook`), retient son pid comme « à l'agent », attend sa fenêtre (15 s), l'active et la dit.
pub async fn lancer(etat: &Etat, lecteur: &str, programme: &str, args: &[String]) -> Result<String, (Code, String)> {
    lancer_suivi(etat, lecteur, programme, args).await.map(|(t, _)| t)
}

/// `lancer`, et le pid du processus lancé (s'il est connu) : `ecran navigateur ouvrir` en fait la preuve qu'un
/// navigateur est à l'agent (le pid du port de débogage doit être le sien).
pub async fn lancer_suivi(
    etat: &Etat,
    lecteur: &str,
    programme: &str,
    args: &[String],
) -> Result<(String, Option<u32>), (Code, String)> {
    let programme = programme.trim();
    if programme.is_empty() {
        return Err((Code::Usage, "lancer : programme vide".into()));
    }
    controler(etat, lecteur).await?;
    let avant = etat.fenetres().await.map_err(|e| (Code::Introuvable, format!("fenêtres illisibles avant le lancement : {e}")))?;
    let hwnds_avant: HashSet<Hwnd> = avant.iter().map(|f| f.hwnd).collect();
    let pids_avant: HashSet<u32> = avant.iter().map(|f| f.pid).collect();
    let parametres = logique::ligne_de_commande(args);
    let (p, a) = (programme.to_string(), parametres.clone());
    let lance = tokio::task::spawn_blocking(move || lancer_shell(&p, &a)).await;
    let journal = |sortie: &str, fenetre: &str| {
        etat.poste.journaliser(lecteur, "lancer", json!({"programme": programme, "arguments": args.len()}), sortie, fenetre);
    };
    let pid = match lance {
        Ok(Ok(pid)) => pid,
        Ok(Err(e)) => {
            journal("2", "");
            return Err((Code::Introuvable, format!("« {programme} » non lancé : {e}")));
        }
        Err(e) => {
            journal("1", "");
            return Err((Code::Usage, format!("lancement interrompu ({e})")));
        }
    };
    let mut lignes = vec![format!(
        "✓ lancé : {programme}{}{}  [{}]",
        if parametres.is_empty() { "" } else { " " },
        parametres,
        pid.map(|p| format!("processus {p}")).unwrap_or_else(|| "pas de processus rendu (appli déjà ouverte ?)".into())
    )];

    // Le processus lancé par l'agent est à lui : toute fenêtre qu'il ouvrira, même tard (un script qui ouvre sa
    // fenêtre après sa console), aussi.
    if let Some(p) = pid {
        etat.retenir_lance(p);
    }

    // Les NOUVELLES fenêtres : au plus 15 s ; une seconde de plus après la première (écran d'accueil → fenêtre).
    // Quand le processus lancé est connu, on attend SA fenêtre (sous Windows 11, une console naît d'abord dans le
    // Terminal, la vraie fenêtre ensuite) ; d'autres fenêtres nouvelles seules suffisent après 4 s.
    let fin = Instant::now() + Duration::from_secs(15);
    let mut premiere: Option<Instant> = None;
    let mut nouvelles: Vec<Fenetre> = vec![];
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(f) = etat.fenetres().await {
            nouvelles = logique::nouvelles_fenetres(&hwnds_avant, &f, pid);
        }
        let maintenant = Instant::now();
        let la_sienne = pid.is_some_and(|p| nouvelles.iter().any(|f| f.pid == p));
        let attente = if pid.is_none() || la_sienne { Duration::from_secs(1) } else { Duration::from_secs(4) };
        if !nouvelles.is_empty() && maintenant >= *premiere.get_or_insert(maintenant) + attente {
            break;
        }
        if maintenant >= fin {
            break;
        }
    }
    if nouvelles.is_empty() {
        lignes.push("  ⚠ aucune fenêtre nouvelle après 15 s — `ecran fenetres` pour vérifier".into());
        journal("0", "");
        return Ok((lignes.join("\n"), pid));
    }
    lignes.push(format!(
        "  nouvelle(s) fenêtre(s) : {}",
        nouvelles.iter().map(|f| format!("« {} » (0x{:08X})", f.titre, f.hwnd)).collect::<Vec<_>>().join(", ")
    ));
    let mut retenues: Vec<&Fenetre> = vec![];
    for f in &nouvelles {
        match logique::retenable(f, &pids_avant) {
            Ok(()) => {
                etat.retenir_lance(f.pid);
                retenues.push(f);
            }
            Err(pourquoi) => {
                // Processus partagé (ApplicationFrameHost, l'Edge de l'utilisateur…) : seule CETTE fenêtre, née du
                // lancement, devient tienne — jamais les autres fenêtres du même processus.
                etat.retenir_fenetre(f.hwnd);
                retenues.push(f);
                lignes.push(format!("  · « {} » : {pourquoi} — retenue comme tienne, elle seule", f.titre));
            }
        }
    }
    // La fenêtre du processus lancé d'abord, sinon la première retenue.
    let choisie = pid
        .and_then(|p| retenues.iter().copied().find(|f| f.pid == p))
        .or_else(|| retenues.first().copied())
        .unwrap_or(&nouvelles[0]);
    // L'attente a pu durer : STOP et réservation relus avant d'activer (l'appli reste ouverte, rien d'autre n'est fait).
    if let Err((code, m)) = controler(etat, lecteur).await {
        lignes[0] = lignes[0].replacen("✓ lancé", "⛔ lancé, mais arrêté", 1);
        lignes.push(format!("  ⛔ activation arrêtée ({m}) : rien d'autre n'est fait"));
        journal(&code.valeur().to_string(), &choisie.titre);
        return Err((code, lignes.join("\n")));
    }
    match activer(etat, choisie.hwnd).await {
        Ok(_) => lignes.push(format!(
            "  fenêtre activée : « {} » (0x{:08X}){}",
            choisie.titre,
            choisie.hwnd,
            if retenues.iter().any(|f| f.hwnd == choisie.hwnd) { " — à toi" } else { "" }
        )),
        Err(e) => lignes.push(format!(
            "  → `ecran fenetre \"{}\"` avant d'agir (activation non confirmée : {e})",
            court(&choisie.titre)
        )),
    }
    journal("0", &choisie.titre);
    Ok((lignes.join("\n"), pid))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use ecran_commun::cible::{Cible, Zone};
    use ecran_commun::enveloppe::{Barreau, Code, Effet, Livraison, ResultatEtape};
    use ecran_commun::geste::{Bouton, Geste, ModeRemplir, Saisie, Sens};
    use ecran_commun::requete::{Options, Requete, ZoneEcran};
    use tokio::time::Instant;

    use super::logique::*;
    use crate::entrees::ErreurEntree;
    use crate::modele::{Boite, Fenetre, Noeud};
    use crate::uia::ActionUia;

    fn req(geste: Geste, cible: Option<Cible>) -> Requete {
        Requete { lecteur: "claude".into(), geste, cible, options: Options::default(), etat: None }
    }

    fn eref(id: &str) -> Option<Cible> {
        Some(Cible::Ref { id: id.into() })
    }

    fn clic() -> Geste {
        Geste::Cliquer { bouton: Bouton::Gauche, nombre: 1 }
    }

    fn remplir(v: &str, secret: bool) -> Geste {
        Geste::Remplir { valeur: Saisie::Texte(v.into()), secret, mode: ModeRemplir::Remplacer, multiligne: false }
    }

    fn noeud(cle: &str, role: &str, nom: &str, profondeur: u16) -> Noeud {
        Noeud {
            cle: cle.into(),
            role: role.into(),
            nom: nom.into(),
            profondeur,
            boite: Some(Boite { x: 10, y: 10, w: 20, h: 10 }),
            ..Default::default()
        }
    }

    fn fenetre(titre: &str, a_agent: bool) -> Fenetre {
        Fenetre {
            hwnd: 0x1234,
            titre: titre.into(),
            boite: Boite { x: 0, y: 0, w: 800, h: 600 },
            a_agent,
            ..Default::default()
        }
    }

    #[test]
    fn forme_des_requetes() {
        assert!(valider(&req(clic(), eref("e1"))).is_ok());
        assert!(valider(&req(clic(), None)).is_err(), "cliquer demande une cible");
        assert!(valider(&req(Geste::Taper { texte: Saisie::Texte("x".into()) }, None)).is_ok(), "taper sans cible");
        assert!(valider(&req(Geste::Taper { texte: Saisie::Stdin }, None)).is_err());
        let e = valider(&req(Geste::Taper { texte: Saisie::Texte("a\nb".into()) }, None)).expect_err("saut de ligne");
        assert!(e.contains("--multiligne"), "{e}");
        let mut r = req(Geste::Taper { texte: Saisie::Texte("a\nb".into()) }, None);
        r.options.multiligne = true;
        assert!(valider(&r).is_ok());
        let mut r = req(Geste::Taper { texte: Saisie::Texte("a\nb".into()) }, None);
        r.options.coller = true;
        assert!(valider(&r).is_ok(), "collé : les sauts de ligne ne partent pas comme Entrée");
        let mut r = req(clic(), eref("e1"));
        r.options.coller = true;
        assert!(valider(&r).is_err(), "--coller seulement avec taper");
        let mut r = req(Geste::Taper { texte: Saisie::Texte("x".into()) }, None);
        r.options.secret = true;
        assert!(valider(&r).is_err(), "--secret sans --coller");
        assert!(valider(&req(Geste::Touche { combos: vec!["ctrl+s".into(), "Return".into()] }, None)).is_ok());
        let e = valider(&req(Geste::Touche { combos: vec!["ctrl+inconnue".into()] }, None)).expect_err("nom inconnu");
        assert!(e.contains("inconnu") && e.contains("rien n'est parti"), "{e}");
        assert!(valider(&req(Geste::Touche { combos: vec!["Caps_Lock".into()] }, None)).is_err());
        assert!(valider(&req(Geste::Touche { combos: vec![] }, None)).is_err());
        assert!(valider(&req(Geste::Cliquer { bouton: Bouton::Gauche, nombre: 4 }, eref("e1"))).is_err());
        assert!(valider(&req(clic(), Some(Cible::Ancienne { brute: "12".into() }))).is_err());
        assert!(valider(&req(clic(), Some(Cible::Texte { motif: "OK".into(), n: Some(0), zone: None }))).is_err());
        assert!(valider(&req(Geste::Attendre { texte: None, disparu: false, delai_s: 1.0 }, None)).is_err());
        let mut r = req(clic(), eref("e1"));
        r.options.zone = Some(ZoneEcran::Barre);
        assert!(valider(&r).is_err(), "--zone non porté");
        let mut r = req(clic(), eref("e1"));
        r.options.avec = vec!["ctrl".into()];
        assert!(valider(&r).is_ok());
        r.options.avec = vec!["Return".into()];
        assert!(valider(&r).is_err());
        let mut r = req(Geste::Survoler, eref("e1"));
        r.options.avec = vec!["ctrl".into()];
        assert!(valider(&r).is_err(), "--avec seulement avec cliquer");
        let mut r = req(remplir("x", false), eref("e1"));
        r.options.puis = Some("Return".into());
        assert!(valider(&r).is_ok());
        let mut r = req(clic(), eref("e1"));
        r.options.puis = Some("Return".into());
        assert!(valider(&r).is_err());
        let mut r = req(clic(), eref("e1"));
        r.options.delai_max_s = Some(-1.0);
        assert!(valider(&r).is_err());
        assert!(valider(&req(Geste::Glisser { vers: Cible::Texte { motif: "x".into(), n: None, zone: None } }, eref("e1"))).is_err());
        assert!(valider(&req(Geste::Defiler { sens: Sens::Bas, quantite: 0 }, None)).is_err());
        assert!(valider(&req(Geste::Defiler { sens: Sens::Bas, quantite: 5 }, None)).is_ok());
    }

    #[test]
    fn echeance_bornee() {
        let mut o = Options::default();
        assert_eq!(delai_de(&o).as_secs(), 15);
        o.delai_max_s = Some(1e30);
        assert_eq!(delai_de(&o).as_secs(), 120, "plafond, sans paniquer");
        o.delai_max_s = Some(2.5);
        assert_eq!(delai_de(&o).as_millis(), 2500);
        o.delai_max_s = Some(f64::NAN);
        assert_eq!(delai_de(&o).as_secs(), 15);
    }

    #[test]
    fn regle_de_descente() {
        let c = clic();
        let coche = Geste::Cocher;
        assert_eq!(decider(&c, &Tentative::non_envoye("x")), Decision::Descendre);
        assert_eq!(decider(&c, &Tentative::envoye(Effet::EnvoyeNonVerifie, "x")), Decision::Reussi);
        assert_eq!(decider(&coche, &Tentative::envoye(Effet::EnvoyeNonVerifie, "x")), Decision::Arreter(Code::Introuvable), "un geste à état exige la relecture");
        assert_eq!(decider(&c, &Tentative::envoye(Effet::SansEffetProbable, "x")), Decision::Arreter(Code::Introuvable), "un clic ne se rejoue pas");
        assert_eq!(decider(&coche, &Tentative::envoye(Effet::SansEffetProbable, "x")), Decision::Descendre, "idempotent relu inchangé");
        assert_eq!(decider(&coche, &Tentative::peut_etre("x")), Decision::Arreter(Code::Introuvable), "jamais rejoué");
        assert_eq!(decider(&c, &Tentative::refus(Code::Stop, "x")), Decision::Arreter(Code::Stop));
        assert_eq!(decider(&coche, &Tentative::deja_fait("x")), Decision::Reussi);
        assert_eq!(decider(&c, &Tentative::envoye(Effet::Partiel, "x")), Decision::Arreter(Code::Introuvable));
        let mut t = Tentative::refus(Code::Stop, "x");
        t.livraison = Livraison::Envoye;
        assert_eq!(decider(&c, &t), Decision::Arreter(Code::Introuvable), "jamais ⛔ après un envoi");
        assert_eq!(decider(&Geste::Lire, &Tentative::lu("abc".into(), "x")), Decision::Reussi);
    }

    #[test]
    fn choix_des_barreaux() {
        assert_eq!(barreaux_action(Some(Barreau::P2Atspi)), &[Barreau::A1Atspi, Barreau::A3Physique]);
        assert_eq!(barreaux_action(Some(Barreau::P3Texte)), &[Barreau::A4PhysiqueTexte]);
        assert_eq!(barreaux_action(None), &[Barreau::A3Physique]);
    }

    #[test]
    fn candidats_d_un_libelle() {
        let n = vec![
            noeud("r", "fenêtre", "Valider", 0),
            noeud("a", "bouton", "Valider", 1),
            noeud("a1", "texte", "Valider", 2),
            noeud("b", "bouton", "Valider la commande", 1),
            noeud("c", "texte", "Tout valider", 1),
        ];
        // L'exact l'emporte ; le texte du bouton et la racine sont écartés.
        assert_eq!(candidats_texte(&n, "valider", None), vec![1]);
        // Commence par > contient.
        assert_eq!(candidats_texte(&n, "valider la", None), vec![3]);
        assert!(candidats_texte(&n, "annuler", None).is_empty());
        // Jumeaux : deux boutons au même score.
        let mut j = n.clone();
        j.push(noeud("d", "bouton", "Valider", 1));
        assert_eq!(candidats_texte(&j, "Valider", None), vec![1, 5]);
        // Zone : seul celui dont le centre y tombe.
        j[5].boite = Some(Boite { x: 400, y: 400, w: 20, h: 10 });
        let z = Zone { x: 300, y: 300, l: 200, h: 200 };
        assert_eq!(candidats_texte(&j, "Valider", Some(&z)), vec![5]);
        // Visibles d'abord.
        j[1].etats = vec!["hors vue".into()];
        assert_eq!(candidats_texte(&j, "Valider", None), vec![5]);
        // La valeur d'un champ compte, jamais celle d'un secret.
        let mut champ = noeud("f", "champ", "Nom", 1);
        champ.valeur = Some("DUPONT".into());
        let mut mdp = noeud("g", "champ", "Mot de passe", 1);
        mdp.valeur = Some("DUPONT".into());
        mdp.etats = vec!["secret".into()];
        assert_eq!(candidats_texte(&[noeud("r", "fenêtre", "x", 0), champ, mdp], "dupont", None), vec![1]);
    }

    #[test]
    fn rang_des_occurrences() {
        assert_eq!(choisir_rang(0, None), Rang::Aucun);
        assert_eq!(choisir_rang(1, None), Rang::Indice(0));
        assert_eq!(choisir_rang(3, None), Rang::Ambigu);
        assert_eq!(choisir_rang(3, Some(2)), Rang::Indice(1));
        assert_eq!(choisir_rang(3, Some(4)), Rang::Hors(4));
    }

    #[test]
    fn fenetres_de_l_utilisateur_en_lecture_seule() {
        let felix = fenetre("Boîte de réception — Outlook", false);
        let e = garde_propriete(&felix, None).expect_err("lecture seule");
        let (code, m) = e.en_reponse();
        assert_eq!(code, Code::Usage);
        assert!(m.contains("lecture seule") && m.contains("--dans"), "{m}");
        assert!(garde_propriete(&felix, Some("boite de reception")).is_ok(), "--dans, normalisé");
        assert!(garde_propriete(&felix, Some("Excel")).is_err(), "--dans d'une autre fenêtre");
        let agent = fenetre("Sans titre - Bloc-notes", true);
        assert!(garde_propriete(&agent, None).is_ok());
        assert!(garde_propriete(&agent, Some("Excel")).is_err(), "--dans ≠ la fenêtre de la cible");
        assert!(garde_propriete(&agent, Some("  ")).is_ok(), "--dans vide = absent");
    }

    #[test]
    fn fenetre_sous_un_point() {
        let mut a = fenetre("A", true);
        a.z = 1;
        let mut b = fenetre("B", false);
        b.hwnd = 2;
        b.z = 0;
        b.boite = Boite { x: 100, y: 100, w: 100, h: 100 };
        let mut c = fenetre("C", false);
        c.hwnd = 3;
        c.reduite = true;
        let f = [a, b, c];
        assert_eq!(fenetre_au_point(&f, 150, 150).map(|f| f.titre.as_str()), Some("B"));
        assert_eq!(fenetre_au_point(&f, 10, 10).map(|f| f.titre.as_str()), Some("A"));
        assert!(fenetre_au_point(&f, 5000, 10).is_none());
    }

    #[test]
    fn primitives_et_etats() {
        let mut b = noeud("a", "bouton", "OK", 1);
        b.motifs = vec!["invoke".into(), "legacy".into()];
        assert_eq!(primitives_clic(&b), vec![ActionUia::Invoquer, ActionUia::ActionParDefaut]);
        let mut c = noeud("c", "case", "Option", 1);
        c.motifs = vec!["toggle".into()];
        c.etats = vec!["décoché".into()];
        assert_eq!(primitives_clic(&c), vec![ActionUia::Basculer]);
        assert_eq!(etat_case(&c), Some("décoché"));
        c.etats = vec!["mixte".into()];
        assert_eq!(etat_case(&c), Some("mixte"));
        let mut r = noeud("r", "radio", "Oui", 1);
        r.motifs = vec!["selection_item".into()];
        assert_eq!(etat_case(&r), Some("décoché"));
        r.etats = vec!["sélectionné".into()];
        assert_eq!(etat_case(&r), Some("coché"));
        let mut l = noeud("l", "liste déroulante", "Pays", 1);
        l.motifs = vec!["expand".into()];
        l.etats = vec!["replié".into()];
        assert_eq!(primitives_clic(&l), vec![ActionUia::Deplier]);
        assert!(primitives_clic(&noeud("t", "texte", "x", 1)).is_empty());
        let mut champ = noeud("f", "champ", "Nom", 1);
        assert!(est_champ(&champ));
        champ.etats = vec!["lecture seule".into()];
        assert!(!est_champ(&champ));
        assert!(!est_champ(&b));
        assert!(role_actionnable("bouton") && !role_actionnable("champ"));
        assert_eq!(conseil_remplir("case"), Some("cocher / decocher"));
        assert_eq!(nombre_de("85,5 %"), Some(85.5));
        assert_eq!(nombre_de("-3"), Some(-3.0));
        assert_eq!(nombre_de("1 000"), Some(1000.0));
        assert_eq!(nombre_de("abc"), None);
        assert!(regle_conforme(85.0, 85.2) && !regle_conforme(80.0, 85.0));
    }

    #[test]
    fn jugement_d_une_saisie() {
        let t = || Tentative::envoye(Effet::EnvoyeNonVerifie, "frappe");
        let v = juger_saisie(t(), Attendu::Exact("DUPONT"), Some(""), Some("DUPONT"), true);
        assert_eq!(v.effet, Effet::Verifie);
        assert_eq!(v.preuves[0].quoi, "relu", "la relecture en tête (« vérifié : … »)");
        assert_eq!(juger_saisie(t(), Attendu::Exact("DUPONT"), Some("X"), Some("X"), true).effet, Effet::SansEffetProbable);
        assert_eq!(juger_saisie(t(), Attendu::Exact("DUPONT"), Some(""), Some("DUP"), true).effet, Effet::Partiel);
        assert_eq!(juger_saisie(t(), Attendu::Exact("DUPONT"), Some(""), Some("DUP"), false).effet, Effet::EnvoyeNonVerifie, "instable : pas de conclusion");
        assert_eq!(juger_saisie(t(), Attendu::Exact("DUPONT"), Some(""), None, true).effet, Effet::EnvoyeNonVerifie);
        assert_eq!(juger_saisie(t(), Attendu::Contient("lo"), Some("hel"), Some("hello"), true).effet, Effet::Verifie);
        assert_eq!(juger_saisie(t(), Attendu::Contient("lo"), Some("hello"), Some("hello"), true).effet, Effet::SansEffetProbable, "déjà là avant : rien ne prouve la frappe");
        // Jamais le texte tapé ni le texte lu dans une preuve.
        let v = juger_saisie(t(), Attendu::Exact("motdepasse42"), Some(""), Some("motdepasse4"), true);
        assert!(v.preuves.iter().all(|p| !p.detail.contains("motdepasse")), "{:?}", v.preuves);
        assert!(!v.raison.contains("motdepasse"));
    }

    #[test]
    fn gestes_interrompus_dits_honnetement() {
        let stop = tentative_de_entree(&ErreurEntree::Arrete { envoyes: 0, total: 4 }, true, "x");
        assert_eq!((stop.effet, stop.livraison, stop.code_refus), (Effet::Refuse, Livraison::NonEnvoye, Some(Code::Stop)));
        let echeance = tentative_de_entree(&ErreurEntree::Arrete { envoyes: 0, total: 4 }, false, "x");
        assert_eq!((echeance.effet, echeance.livraison), (Effet::SansEffetProbable, Livraison::NonEnvoye));
        let partiel = tentative_de_entree(&ErreurEntree::Arrete { envoyes: 3, total: 10 }, true, "caractère(s)");
        assert_eq!((partiel.effet, partiel.livraison), (Effet::Partiel, Livraison::Envoye));
        assert!(partiel.raison.contains("3 caractère(s) sur 10"), "{}", partiel.raison);
        let bloque = tentative_de_entree(&ErreurEntree::Bloque { envoyes: 0, total: 2, raison: "UIPI".into() }, false, "x");
        assert_eq!(bloque.livraison, Livraison::NonEnvoye);
        let refuse = tentative_de_entree(&ErreurEntree::Refuse("touche tenue".into()), false, "x");
        assert_eq!((refuse.effet, refuse.code_refus), (Effet::Refuse, Some(Code::Introuvable)));
    }

    #[test]
    fn construction_des_enveloppes() {
        let r = req(clic(), eref("e5"));
        // Refus de garde-fou : ⛔ code 3, rien n'est parti, cohérent.
        let e = Bilan::nouveau(&r, Instant::now()).conclure(Fin::refus(Code::Stop, "STOP", suite_refus_poste(Code::Stop)));
        assert_eq!(e.code_sortie, Code::Stop);
        assert!(e.coherente().is_ok());
        assert!(e.suite.is_some());
        // Un arrêt de garde-fou après un envoi devient un code 2.
        let mut b = Bilan::nouveau(&r, Instant::now());
        b.etape_action(Barreau::A1Atspi, &Tentative::envoye(Effet::SansEffetProbable, "x"));
        let e = b.conclure(Fin::refus(Code::Stop, "STOP", None));
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert!(e.coherente().is_ok());
        // Peut-être parti : jamais rejouable, code 2.
        let mut b = Bilan::nouveau(&r, Instant::now());
        let t = Tentative::peut_etre("pas de réponse");
        b.etape_action(Barreau::A1Atspi, &t);
        let e = arreter(b, &t, Code::Introuvable);
        assert!(!e.rejouable() && !e.ok());
        assert_eq!(e.livraison, Livraison::PeutEtreEnvoye);
        assert!(e.resume.contains("peut-être parti"), "{}", e.resume);
        assert_eq!(e.chemin[0].resultat, ResultatEtape::PeutEtreEnvoye);
        // Délai avant tout envoi.
        let e = Bilan::nouveau(&r, Instant::now()).delai(Barreau::A3Physique, "avant le geste");
        assert_eq!((e.code_sortie, e.livraison, e.effet), (Code::Introuvable, Livraison::NonEnvoye, Effet::SansEffetProbable));
        assert!(e.resume.contains("rien n'est parti"));
        // Succès : la phrase ne contient jamais la valeur tapée.
        let r = req(remplir("motdepasse42", true), eref("e7"));
        let phrase = phrase_succes(&r, "« Mot de passe » (e7)", false);
        assert!(!phrase.contains("motdepasse42") && phrase.contains("12 caractère(s), secret"), "{phrase}");
        let r = req(Geste::Taper { texte: Saisie::Texte("bonjour".into()) }, None);
        assert_eq!(phrase_succes(&r, "", false), "tapé 7 caractère(s)");
        // Le JSON de l'enveloppe ne porte pas la valeur.
        let mut b = Bilan::nouveau(&r, Instant::now());
        b.etape_action(Barreau::A3Physique, &Tentative::envoye(Effet::EnvoyeNonVerifie, "frappe envoyée"));
        let e = b.finir(phrase_succes(&r, "", false), Effet::EnvoyeNonVerifie, Code::Succes, None);
        assert!(e.ok() && e.coherente().is_ok());
        assert!(!serde_json::to_string(&e).expect("json").contains("bonjour"));
    }

    #[test]
    fn verification_d_un_texte_et_apparitions() {
        let mut n = vec![noeud("a", "texte", "Enregistré", 1), noeud("b", "champ", "Mot de passe", 1)];
        n[1].valeur = Some("Enregistré".into());
        n[1].etats = vec!["secret".into()];
        let deja = occurrences(&n, "enregistré", 7);
        assert_eq!(deja.len(), 1, "jamais la valeur d'un secret");
        assert!(premiere_nouvelle(&n, "enregistré", &deja, 7).is_none(), "une occurrence d'avant ne prouve rien");
        n.push(noeud("c", "texte", "Enregistré le 03/12", 1));
        assert_eq!(premiere_nouvelle(&n, "enregistré", &deja, 7).map(|x| x.cle.as_str()), Some("c"));
        assert!(trouver_texte(&n, "03/12").is_some());
        let avant: HashSet<isize> = [1, 2].into_iter().collect();
        let mut d = fenetre("Enregistrer sous", true);
        d.hwnd = 3;
        d.classe = "#32770".into();
        let ap = apparus(&avant, &[fenetre("x", true), d]);
        assert_eq!(ap.len(), 2);
        assert_eq!(ap[1].genre, "dialogue");
        assert!(apparus(&HashSet::new(), &[fenetre("x", true)]).is_empty(), "sans photo : rien");
    }

    #[test]
    fn lancer_ligne_et_fenetres_retenues() {
        assert_eq!(citer_argument("simple"), "simple");
        assert_eq!(citer_argument("avec espace"), "\"avec espace\"");
        assert_eq!(citer_argument(""), "\"\"");
        assert_eq!(citer_argument(r#"a"b"#), r#""a\"b""#);
        assert_eq!(citer_argument(r"C:\Program Files\"), r#""C:\Program Files\\""#);
        assert_eq!(ligne_de_commande(&["--new-window".into(), "https://exemple.fr/a b".into()]), "--new-window \"https://exemple.fr/a b\"");
        let mut f = fenetre("Sans titre - Bloc-notes", false);
        f.pid = 42;
        f.processus = "Notepad.exe".into();
        assert!(retenable(&f, &HashSet::new()).is_ok());
        assert!(retenable(&f, &[42].into_iter().collect()).is_err(), "processus de l'utilisateur");
        f.processus = "ApplicationFrameHost.exe".into();
        assert!(retenable(&f, &HashSet::new()).is_err(), "processus partagé");
        let avant: HashSet<isize> = [0x1234].into_iter().collect();
        let mut n1 = fenetre("Nouvelle", false);
        n1.hwnd = 5;
        n1.pid = 9;
        n1.z = 0;
        let mut n2 = fenetre("", false);
        n2.hwnd = 6;
        n2.pid = 42;
        n2.z = 1;
        let mut n3 = fenetre("", false);
        n3.hwnd = 7;
        n3.pid = 8;
        let v = nouvelles_fenetres(&avant, &[fenetre("vieille", false), n1, n2, n3], Some(42));
        assert_eq!(v.iter().map(|f| f.hwnd).collect::<Vec<_>>(), vec![6, 5], "celle du pid lancé d'abord ; sans titre d'un autre : écartée");
    }
}
