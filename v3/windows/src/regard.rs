//! La page `ecran regard` (MODULE « lecture » — agent A ; PORTABLE, testé sous Linux aussi). Signatures FIXÉES.
//!
//! Même page que la v3 Linux (`service/src/regard.rs`, `cli/src/regarder.rs`), sans ce qui n'existe pas ici
//! (DevTools, annonces, zones barre/dock) : une scène d'une ligne, « depuis ton dernier regard : ✚ N nouveaux ✎ N
//! modifiés ✖ N disparus » (détaillés, bornés), la fenêtre cible en plan (une ligne par nœud, indentée par
//! profondeur : `rôle « nom » : valeur (états) eN`, les nœuds sans nom ni valeur et sans enfant nommé repliés), puis
//! les autres fenêtres en une ligne chacune. Une fenêtre de l'utilisateur est marquée « (à l'utilisateur : lecture
//! seule, --dans pour agir) ». Un secret s'affiche `••••` (jamais sa valeur).
//!
//! Choix de rendu (au plus près de la v3 Linux) :
//! - le plan suit l'ordre du document ; l'indentation compte les ancêtres MONTRÉS (un groupe anonyme replié ne
//!   décale pas ses enfants) ; un contrôle (bouton, champ, case…) est toujours montré, même sans nom ;
//! - au-delà du budget de lignes (`--lignes`, 150 par défaut), on garde par priorité (fenêtres internes et
//!   info-bulles, focus, contrôles, documents, textes) avec leurs ancêtres, et on dit ce qui manque par rôle ;
//! - `--tout` : aucun repli, aucune coupe ; `--element eN` : ce nœud et son sous-arbre seulement ;
//! - `--fenetre MOTIF` limite la page à la fenêtre choisie (les autres sont comptées, pas listées).

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use crate::modele::{Carte, Delta, Fenetre, Noeud};

/// Les options de `GET /regard`.
#[derive(Clone, Debug, Default)]
pub struct OptionsRegard {
    pub lecteur: String,
    /// `--fenetre MOTIF` : la fenêtre lue (sinon l'active).
    pub fenetre: Option<String>,
    /// `--element eN` : seulement ce nœud et son sous-arbre.
    pub element: Option<String>,
    /// `--tout` : aucun repli, aucune coupe.
    pub tout: bool,
    /// `--lignes N` : plafond de lignes du plan (défaut 150).
    pub lignes: usize,
    pub sans_memoire: bool,
}

/// Plafond de lignes du plan quand `lignes` vaut 0.
const LIGNES_DEFAUT: usize = 150;
/// Au plus tant d'éléments détaillés par sorte de changement (✚, ✎, ✖).
const DETAIL_MAX: usize = 8;
/// Indentation maximale du plan (en niveaux).
const INDENTATION_MAX: usize = 12;

/// Les contrôles de saisie (`ecran champs`).
const ROLES_SAISIE: &[&str] = &["champ", "case", "radio", "liste déroulante", "curseur", "compteur"];
/// Ce que `ecran champs --tout` ajoute.
const ROLES_ACTIONS: &[&str] = &["bouton", "lien", "onglet", "élément de menu"];
/// Leur « valeur » est coché / non coché.
const ROLES_COCHABLES: &[&str] = &["case", "radio"];
/// Toujours montrés dans le plan, même sans nom : on agit dessus.
const ROLES_CONTROLES: &[&str] = &[
    "bouton",
    "champ",
    "case",
    "radio",
    "liste déroulante",
    "lien",
    "onglet",
    "élément de menu",
    "curseur",
    "compteur",
    "document",
    "fenêtre",
];
/// Classes Win32 de la barre des tâches : jamais « au-dessus » (elle l'est toujours).
const CLASSES_BARRE: &[&str] = &["Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
/// Caractères d'un champ masqué par l'appli elle-même.
const PUCES: &[char] = &['•', '●', '*', '∙', '·'];

// ---------------------------------------------------------------------------------------------------------------
// Petits outils de texte

/// Une seule ligne : retours à la ligne rendus `⏎`, espaces réduits.
fn une_ligne(s: &str) -> String {
    s.split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ⏎ ")
}

/// Une ligne d'au plus `n` caractères (`…` si coupée).
fn couper(s: &str, n: usize) -> String {
    // On ne transforme qu'un début raisonnable : une valeur peut faire des milliers de caractères.
    let limite = n.saturating_mul(4).max(64);
    let debut: String = s.chars().take(limite).collect();
    let reste = s.chars().nth(limite).is_some();
    let l = une_ligne(&debut);
    if l.chars().count() > n || reste {
        format!("{}…", l.chars().take(n).collect::<String>())
    } else {
        l
    }
}

/// `ecran.py:abrege` : espaces réduits, `max` caractères au plus, `…` compris.
fn abrege(t: &str, max: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max {
        t
    } else {
        let mut c: String = t.chars().take(max.saturating_sub(1)).collect();
        c.push('…');
        c
    }
}

/// Le début du titre à donner à `--dans` : sans guillemet (il casserait la ligne de commande), 40 caractères au
/// plus, SANS `…` (`--dans` cherche une sous-chaîne : un préfixe exact suffit).
fn titre_pour_dans(titre: &str) -> String {
    let t: String = titre.split('"').next().unwrap_or("").chars().take(40).collect();
    let t = t.trim();
    if t.is_empty() {
        "Titre".into()
    } else {
        t.to_string()
    }
}

fn pluriel(n: usize) -> &'static str {
    if n > 1 {
        "s"
    } else {
        ""
    }
}

fn est_masque(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| PUCES.contains(&c))
}

// ---------------------------------------------------------------------------------------------------------------
// Lignes

/// `rôle « nom » : valeur (états) eN` — un secret ne montre jamais sa valeur.
fn ligne_noeud(n: &Noeud, marque: &str) -> String {
    let mut l = String::from(marque);
    l += &n.role;
    let nom = n.nom.trim();
    if !nom.is_empty() {
        l += &format!(" « {} »", couper(nom, 90));
    }
    if n.est_secret() {
        l += " : ••••";
    } else if let Some(v) = &n.valeur {
        let v = couper(v, 110);
        if v.is_empty() {
            if ROLES_SAISIE.contains(&n.role.as_str()) {
                l += " : (vide)";
            }
        } else if v != couper(nom, 110) {
            l += &format!(" : {v}");
        }
    }
    let etats: Vec<&str> = n.etats.iter().map(String::as_str).filter(|e| *e != "focalisable").collect();
    if !etats.is_empty() {
        l += &format!(" ({})", etats.join(", "));
    }
    if !n.id.is_empty() {
        l += " ";
        l += &n.id;
    }
    l
}

/// `rôle « nom » eN` (une mention courte, pour la scène).
fn mention(n: &Noeud) -> String {
    let mut l = n.role.clone();
    if !n.nom.trim().is_empty() {
        l += &format!(" « {} »", couper(n.nom.trim(), 60));
    }
    if !n.id.is_empty() {
        l += " ";
        l += &n.id;
    }
    l
}

fn processus(f: &Fenetre) -> &str {
    if f.processus.is_empty() {
        "?"
    } else {
        &f.processus
    }
}

/// `▶ notepad.exe — « Titre » · 0x1a2b · 120,80 1200×800` (○ si elle n'est pas au premier plan).
fn entete_fenetre(f: &Fenetre, active: bool) -> String {
    let puce = if active { "▶" } else { "○" };
    let mut l = format!("{puce} {} — « {} » · 0x{:x}", processus(f), couper(&f.titre, 100), f.hwnd);
    if f.reduite {
        l += " · réduite";
    } else {
        let b = f.boite;
        l += &format!(" · {},{} {}×{}", b.x, b.y, b.w, b.h);
    }
    l
}

/// La marque d'une fenêtre qui n'est pas à l'agent.
fn marque_utilisateur(f: &Fenetre) -> String {
    format!("à l'utilisateur : lecture seule, --dans \"{}\" pour agir", titre_pour_dans(&f.titre))
}

fn liste_bornee(items: Vec<String>) -> String {
    let n = items.len();
    let mut t = items.into_iter().take(DETAIL_MAX).collect::<Vec<_>>().join(" ; ");
    if n > DETAIL_MAX {
        t += &format!(" … (+{})", n - DETAIL_MAX);
    }
    t
}

// ---------------------------------------------------------------------------------------------------------------
// Page

fn lignes_delta(carte: &Carte, delta: Option<&Delta>, o: &OptionsRegard) -> Vec<String> {
    let d = match delta {
        None if o.sans_memoire => return vec!["sans mémoire : ce regard ne compte pas comme ton dernier regard".into()],
        None => return vec!["mémoire indisponible : ce regard n'est comparé à rien".into()],
        Some(d) if d.premier => {
            return vec!["premier regard de ce lecteur sur cette fenêtre : tout est nouveau".into()];
        }
        Some(d) => d,
    };
    let mut parts = vec![];
    if !d.nouveaux.is_empty() {
        parts.push(format!("✚ {} nouveaux", d.nouveaux.len()));
    }
    if !d.modifies.is_empty() {
        parts.push(format!("✎ {} modifiés", d.modifies.len()));
    }
    if !d.disparus.is_empty() {
        parts.push(format!("✖ {} disparus", d.disparus.len()));
    }
    if parts.is_empty() {
        return vec!["depuis ton dernier regard : rien n'a changé dans ce qui est lisible".into()];
    }
    let mut v = vec![format!("depuis ton dernier regard : {}", parts.join(" · "))];
    let par_id: HashMap<&str, &Noeud> = carte.noeuds.iter().map(|n| (n.id.as_str(), n)).collect();
    let decrire = |ids: &[String]| -> Vec<String> {
        ids.iter()
            .map(|id| match par_id.get(id.as_str()) {
                Some(n) => ligne_noeud(n, ""),
                None => id.clone(),
            })
            .collect()
    };
    if !d.nouveaux.is_empty() {
        v.push(format!("  ✚ {}", liste_bornee(decrire(&d.nouveaux))));
    }
    if !d.modifies.is_empty() {
        v.push(format!("  ✎ {}", liste_bornee(decrire(&d.modifies))));
    }
    if !d.disparus.is_empty() {
        let t = d.disparus.iter().map(|(id, resume)| format!("{} {id}", couper(resume, 100))).collect();
        v.push(format!("  ✖ {}", liste_bornee(t)));
    }
    v
}

fn scene(carte: &Carte) -> String {
    let n = carte.fenetres.len();
    let reduites = carte.fenetres.iter().filter(|f| f.reduite).count();
    let mut l = format!("scène : {n} fenêtre{}", pluriel(n));
    if reduites > 0 {
        l += &format!(" dont {reduites} réduite{}", pluriel(reduites));
    }
    match carte.active.and_then(|h| carte.fenetres.iter().find(|f| f.hwnd == h)) {
        Some(f) => l += &format!(" · active : « {} » ({})", couper(&f.titre, 60), processus(f)),
        None => l += " · aucune fenêtre active (bureau, menu Démarrer ou écran verrouillé)",
    }
    l += &format!(" · lu en {} ms", carte.duree_ms);
    l
}

/// Priorité d'un nœud quand le budget de lignes ne suffit pas (même barème que la v3 Linux).
fn score(n: &Noeud, changes: &HashSet<&str>) -> i32 {
    let mut s = match n.role.as_str() {
        "fenêtre" | "info-bulle" => 100,
        "bouton" | "lien" | "champ" | "case" | "radio" | "liste déroulante" | "onglet" | "menu" | "élément de menu"
        | "liste" | "curseur" | "compteur" => 60,
        "document" | "en-tête" => 50,
        "élément de liste" | "élément d'arbre" | "cellule" => 45,
        "texte" => 25,
        "image" => 12,
        "barre d'outils" | "barre de défilement" | "barre de titre" => 8,
        _ => 20,
    };
    if n.a_etat("focalisé") {
        s += 40;
    }
    if n.a_etat("hors vue") {
        s -= 35;
    }
    if changes.contains(n.id.as_str()) {
        s += 30;
    }
    s
}

/// Un nœud qui dit quelque chose par lui-même.
fn nomme(n: &Noeud) -> bool {
    !n.nom.trim().is_empty() || n.valeur.as_deref().is_some_and(|v| !v.trim().is_empty()) || n.est_secret()
}

/// Le plan d'une fenêtre (lignes déjà indentées de deux espaces).
fn plan(noeuds: &[Noeud], delta: Option<&Delta>, o: &OptionsRegard, titre: &str, tronque: bool, out: &mut Vec<String>) {
    // `--element eN` : ce nœud et son sous-arbre.
    let els: &[Noeud] = match o.element.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        None => noeuds,
        Some(id) => match noeuds.iter().position(|n| n.id == id) {
            None => {
                out.push(format!(
                    "  {id} n'est pas dans cette lecture : relis sans --element (ou avec --tout si la lecture est coupée)"
                ));
                return;
            }
            Some(i) => {
                let p = noeuds[i].profondeur;
                let fin =
                    noeuds[i + 1..].iter().position(|n| n.profondeur <= p).map(|k| i + 1 + k).unwrap_or(noeuds.len());
                &noeuds[i..fin]
            }
        },
    };
    let n = els.len();
    if n == 0 {
        return;
    }
    let (nouveaux, modifies): (HashSet<&str>, HashSet<&str>) = match delta {
        Some(d) if !d.premier => {
            (d.nouveaux.iter().map(String::as_str).collect(), d.modifies.iter().map(String::as_str).collect())
        }
        _ => (HashSet::new(), HashSet::new()),
    };
    let changes: HashSet<&str> = nouveaux.union(&modifies).copied().collect();

    // Parents (ordre du document + profondeur).
    let mut parent: Vec<Option<usize>> = vec![None; n];
    let mut pile: Vec<usize> = vec![];
    for (i, e) in els.iter().enumerate() {
        while let Some(&p) = pile.last() {
            if els[p].profondeur < e.profondeur {
                break;
            }
            pile.pop();
        }
        parent[i] = pile.last().copied();
        pile.push(i);
    }
    // Repli : un nœud sans nom ni valeur n'est montré que s'il est un contrôle, focalisé, changé, ou s'il a un
    // enfant direct nommé (il donne alors le contexte : le groupe des boutons radio).
    let mut enfant_nomme = vec![false; n];
    for i in 0..n {
        if let Some(p) = parent[i] {
            if nomme(&els[i]) {
                enfant_nomme[p] = true;
            }
        }
    }
    let montre: Vec<bool> = (0..n)
        .map(|i| {
            let e = &els[i];
            o.tout
                || i == 0
                || nomme(e)
                || ROLES_CONTROLES.contains(&e.role.as_str())
                || e.a_etat("focalisé")
                || changes.contains(e.id.as_str())
                || enfant_nomme[i]
        })
        .collect();
    let replies = montre.iter().filter(|m| !**m).count();
    // L'ancêtre montré le plus proche, et la profondeur d'affichage (nombre d'ancêtres montrés).
    let mut ancetre_montre: Vec<Option<usize>> = vec![None; n];
    let mut prof_aff: Vec<usize> = vec![0; n];
    for i in 0..n {
        if let Some(p) = parent[i] {
            ancetre_montre[i] = if montre[p] { Some(p) } else { ancetre_montre[p] };
            prof_aff[i] = prof_aff[p] + usize::from(montre[p]);
        }
    }
    // Budget : par priorité, avec les ancêtres montrés (6 niveaux) pour le contexte.
    let visibles: Vec<usize> = (0..n).filter(|&i| montre[i]).collect();
    let budget = if o.lignes == 0 { LIGNES_DEFAUT } else { o.lignes };
    let mut omis: HashMap<String, usize> = HashMap::new();
    let gardes: HashSet<usize> = if o.tout || visibles.len() <= budget {
        visibles.iter().copied().collect()
    } else {
        let mut notes: Vec<(i32, usize)> = visibles.iter().map(|&i| (score(&els[i], &changes), i)).collect();
        notes.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut g: HashSet<usize> = HashSet::new();
        for (_, i) in notes {
            if g.len() >= budget {
                break;
            }
            g.insert(i);
            let mut a = ancetre_montre[i];
            let mut k = 0;
            while let Some(j) = a {
                if k >= 6 {
                    break;
                }
                g.insert(j);
                a = ancetre_montre[j];
                k += 1;
            }
        }
        for &i in &visibles {
            if !g.contains(&i) {
                *omis.entry(els[i].role.clone()).or_insert(0) += 1;
            }
        }
        g
    };
    for i in 0..n {
        if !gardes.contains(&i) {
            continue;
        }
        let e = &els[i];
        let marque = if nouveaux.contains(e.id.as_str()) {
            "✚ "
        } else if modifies.contains(e.id.as_str()) {
            "✎ "
        } else {
            ""
        };
        out.push(format!("  {}{}", "  ".repeat(prof_aff[i].min(INDENTATION_MAX)), ligne_noeud(e, marque)));
    }
    if replies > 0 {
        out.push(format!(
            "  … {replies} nœud{} sans nom ni valeur replié{} (`--tout` les montre)",
            pluriel(replies),
            pluriel(replies)
        ));
    }
    if !omis.is_empty() {
        let mut v: Vec<(String, usize)> = omis.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let t: Vec<String> = v.iter().take(6).map(|(r, k)| format!("{k} {r}")).collect();
        out.push(format!(
            "  … non montrés : {} (`ecran regard --fenetre \"{}\" --lignes N`, `--element eN` pour descendre, `--tout` pour tout)",
            t.join(", "),
            titre_pour_dans(titre)
        ));
    }
    if tronque {
        out.push("  … lecture coupée (trop de nœuds, ou appli lente à répondre) : `--tout` lit plus loin".into());
    }
}

/// La fenêtre cible en détail.
fn detail(f: &Fenetre, carte: &Carte, delta: Option<&Delta>, o: &OptionsRegard, out: &mut Vec<String>) {
    let mut l = entete_fenetre(f, carte.active == Some(f.hwnd));
    l += &format!(" · {} élément{}", carte.noeuds.len(), pluriel(carte.noeuds.len()));
    if carte.tronque {
        l += " (tronqué)";
    }
    out.push(l);
    if !f.a_agent {
        out.push(format!("  ({})", marque_utilisateur(f)));
    }
    if f.reduite {
        out.push(format!(
            "  → réduite : `ecran fenetre \"{}\"` la rouvre (lire et agir demandent qu'elle soit à l'écran)",
            titre_pour_dans(&f.titre)
        ));
    }
    if carte.noeuds.is_empty() {
        out.push(
            "  → rien d'exposé par UI Automation (appli muette, ou Chromium/Electron pas encore éveillé) : \
             `ecran regard` une seconde fois, sinon `ecran voir` (capture + texte lu sur l'image)"
                .into(),
        );
        return;
    }
    plan(&carte.noeuds, delta, o, &f.titre, carte.tronque, out);
}

/// La page lue par l'agent.
pub fn rendre_page(carte: &Carte, delta: Option<&Delta>, o: &OptionsRegard) -> String {
    let mut out: Vec<String> = vec![];
    let lecteur = if o.lecteur.trim().is_empty() { "inconnu" } else { o.lecteur.trim() };
    out.push(format!("regard · révision {} · lecteur {lecteur}", carte.rev));
    out.extend(lignes_delta(carte, delta, o));
    out.push(scene(carte));
    if let Some(n) = carte.noeuds.iter().rev().find(|n| n.a_etat("focalisé")) {
        out.push(format!("focus clavier : {}", mention(n)));
    }
    out.push(String::new());

    let cible = carte.cible.and_then(|h| carte.fenetres.iter().find(|f| f.hwnd == h));
    match (carte.cible, cible) {
        (Some(_), Some(f)) => detail(f, carte, delta, o, &mut out),
        (Some(h), None) => {
            out.push(format!("○ 0x{h:x} — fenêtre lue mais absente de la liste (fermée entre-temps ?)"));
            plan(&carte.noeuds, delta, o, "", carte.tronque, &mut out);
        }
        (None, _) => out.push("(aucune fenêtre détaillée : `--fenetre MOTIF` pour en choisir une)".into()),
    }
    out.push(String::new());

    let mut autres: Vec<&Fenetre> = carte.fenetres.iter().filter(|f| Some(f.hwnd) != carte.cible).collect();
    autres.sort_by_key(|f| f.z);
    if o.fenetre.as_deref().is_some_and(|m| !m.trim().is_empty()) && carte.cible.is_some() {
        if !autres.is_empty() {
            out.push(format!(
                "({} autre{} fenêtre{} non montrée{} : `ecran fenetres`)",
                autres.len(),
                pluriel(autres.len()),
                pluriel(autres.len()),
                pluriel(autres.len())
            ));
        }
    } else {
        for f in autres {
            let mut l = entete_fenetre(f, carte.active == Some(f.hwnd));
            if !f.a_agent {
                l += " · à l'utilisateur (lecture seule)";
            }
            out.push(l);
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// `ecran fenetres` : `▶ 0x000A1B2C  TITRE (au-dessus) (réduite) [processus.exe]`, une par ligne, la plus en avant
/// d'abord ; ▶ = active.
pub fn rendre_fenetres(fenetres: &[Fenetre]) -> String {
    if fenetres.is_empty() {
        return "(aucune fenêtre visible)\n".into();
    }
    let mut v: Vec<&Fenetre> = fenetres.iter().collect();
    v.sort_by_key(|f| f.z);
    // « au-dessus » : la plus en avant des fenêtres affichées (la barre des tâches, toujours devant, ne compte pas).
    let dessus = v.iter().find(|f| !f.reduite && !CLASSES_BARRE.contains(&f.classe.as_str())).map(|f| f.hwnd);
    let mut s = String::new();
    for f in v {
        s += &format!(
            "{} 0x{:08X}  {}{}{} [{}]\n",
            if f.active { "▶" } else { " " },
            f.hwnd,
            f.titre,
            if Some(f.hwnd) == dessus { " (au-dessus)" } else { "" },
            if f.reduite { " (réduite)" } else { "" },
            processus(f)
        );
    }
    s
}

// ---------------------------------------------------------------------------------------------------------------
// champs (`ecran.py:cmd_champs`, comme `cli/src/regarder.rs` de la v3 Linux)

/// Un champ sans nom : le texte le plus proche à gauche sur la même ligne, sinon juste au-dessus.
fn libelle_deduit(e: &Noeud, tous: &[Noeud]) -> String {
    let Some(b) = e.boite else { return String::new() };
    let (x, y, w, h) = (b.x as f64, b.y as f64, b.w as f64, b.h as f64);
    let mut meilleur: Option<(f64, String)> = None;
    for t in tous {
        let libelle = t.nom.trim();
        if std::ptr::eq(t, e) || !matches!(t.role.as_str(), "texte" | "en-tête") || libelle.is_empty() {
            continue;
        }
        let Some(tb) = t.boite else { continue };
        let (tx, ty, tw, th) = (tb.x as f64, tb.y as f64, tb.w as f64, tb.h as f64);
        let d = if tx + tw <= x + 4.0
            && x - (tx + tw) <= 400.0
            && ((ty + th / 2.0) - (y + h / 2.0)).abs() <= h.max(th) / 2.0
        {
            x - (tx + tw)
        } else if ty + th <= y + 4.0 && y - (ty + th) <= 60.0 && tx < x + w && tx + tw > x {
            1000.0 + y - (ty + th)
        } else {
            continue;
        };
        if meilleur.as_ref().is_none_or(|(m, _)| d < *m) {
            meilleur = Some((d, libelle.to_string()));
        }
    }
    meilleur.map(|m| m.1).unwrap_or_default()
}

fn nom_champ(e: &Noeud, tous: &[Noeud]) -> String {
    let nom = e.nom.trim();
    if !nom.is_empty() {
        return nom.to_string();
    }
    let d = libelle_deduit(e, tous);
    if d.is_empty() {
        String::new()
    } else {
        format!("~{d}")
    }
}

/// La valeur affichable : jamais un secret, jamais plus de 60 caractères.
fn contenu_champ(e: &Noeud) -> String {
    if ROLES_COCHABLES.contains(&e.role.as_str()) {
        return if e.a_etat("coché") {
            "coché".into()
        } else if e.a_etat("mixte") {
            "mixte".into()
        } else {
            "non coché".into()
        };
    }
    if e.est_secret() {
        return "•••• (masqué)".into();
    }
    match e.valeur.as_deref() {
        None | Some("") => "vide".into(),
        Some(v) if est_masque(v) => format!("•••• ({} car., masqué)", v.chars().count()),
        Some(v) => format!("« {} »", abrege(v, 60)),
    }
}

fn ligne_champ(e: &Noeud, tous: &[Noeud]) -> String {
    let id = if e.id.is_empty() { "?" } else { e.id.as_str() };
    let role = if e.role.is_empty() { "?" } else { e.role.as_str() };
    let mut l = format!("{id:<5} {role} « {} »", abrege(&nom_champ(e, tous), 60));
    if ROLES_SAISIE.contains(&role) {
        l += &format!(" = {}", contenu_champ(e));
    }
    let et: Vec<&str> = e
        .etats
        .iter()
        .map(String::as_str)
        .filter(|x| !matches!(*x, "coché" | "décoché" | "mixte" | "focalisable" | "hors vue" | "secret"))
        .collect();
    if !et.is_empty() {
        l += &format!(" ({})", et.join(", "));
    }
    if e.a_etat("hors vue") {
        l += &format!(" — hors vue : ecran montrer {id}");
    }
    l
}

/// Les contrôles retenus, de haut en bas puis de gauche à droite (sans boîte : à la fin, dans l'ordre lu).
fn controles(noeuds: &[Noeud], tout: bool) -> Vec<&Noeud> {
    let mut v: Vec<&Noeud> = noeuds
        .iter()
        .filter(|e| {
            let r = e.role.as_str();
            ROLES_SAISIE.contains(&r) || (tout && ROLES_ACTIONS.contains(&r))
        })
        .collect();
    v.sort_by_key(|e| match e.boite {
        Some(b) => (0, b.y, b.x),
        None => (1, 0, 0),
    });
    v
}

/// `ecran champs` : les contrôles de saisie de la fenêtre (champ, case, radio, liste déroulante, curseur, compteur) :
/// `eN  rôle « libellé » = valeur (états)` ; `tout` ajoute boutons, liens, onglets, éléments de menu.
pub fn rendre_champs(carte: &Carte, tout: bool) -> String {
    let Some(h) = carte.cible else {
        return "aucune fenêtre lue : `ecran champs --fenetre MOTIF`\n".into();
    };
    let f = carte.fenetres.iter().find(|f| f.hwnd == h);
    let retenus = controles(&carte.noeuds, tout);
    let k = retenus.len();
    let mut out = vec![format!(
        "Fenêtre : « {} » ({}) — source UI Automation — {k} contrôle{}",
        abrege(f.map(|f| f.titre.as_str()).unwrap_or("?"), 80),
        f.map(processus).unwrap_or("?"),
        pluriel(k)
    )];
    if let Some(f) = f.filter(|f| !f.a_agent) {
        out.push(format!("   ({})", marque_utilisateur(f)));
    }
    if carte.noeuds.is_empty() {
        out.push("   fenêtre muette : rien d'exposé par UI Automation (`ecran voir` pour une image)".into());
    } else if retenus.is_empty() {
        out.push(format!(
            "   aucun contrôle de saisie exposé{}",
            if tout { "" } else { " (--tout ajoute boutons, liens, onglets, éléments de menu)" }
        ));
    }
    for e in &retenus {
        out.push(ligne_champ(e, &carte.noeuds));
    }
    if carte.tronque {
        out.push("   (lecture coupée : des contrôles peuvent manquer)".into());
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::{Boite, Memoire, Registre};

    fn fen(hwnd: isize, titre: &str, z: u32) -> Fenetre {
        Fenetre {
            hwnd,
            titre: titre.into(),
            classe: "Notepad".into(),
            pid: 10 + hwnd as u32,
            processus: "notepad.exe".into(),
            boite: Boite { x: 10, y: 20, w: 800, h: 600 },
            z,
            ..Default::default()
        }
    }

    fn noeud(cle: &str, role: &str, nom: &str, prof: u16) -> Noeud {
        Noeud {
            cle: cle.into(),
            hwnd: 0x1a,
            role: role.into(),
            nom: nom.into(),
            profondeur: prof,
            ..Default::default()
        }
    }

    fn carte_bloc_notes() -> Carte {
        let mut champ = noeud("k3", "champ", "Recherche", 2);
        champ.valeur = Some("ordonnance".into());
        champ.etats = vec!["focalisé".into(), "focalisable".into()];
        champ.boite = Some(Boite { x: 100, y: 50, w: 200, h: 24 });
        let mut secret = noeud("k4", "champ", "Mot de passe", 2);
        secret.valeur = Some("motdepasse-essai".into());
        secret.etats = vec!["secret".into()];
        let mut noeuds = vec![
            noeud("k1", "fenêtre", "Sans titre - Bloc-notes", 0),
            noeud("k2", "groupe", "", 1),
            champ,
            secret,
            noeud("k5", "groupe", "", 1),
            noeud("k6", "groupe", "", 2),
            noeud("k7", "bouton", "Enregistrer", 1),
        ];
        Registre::default().attribuer(&mut noeuds);
        let mut a = fen(0x1a, "Sans titre - Bloc-notes", 0);
        a.active = true;
        let mut b = fen(0x2b, "Facture \"mars\" — Edge", 1);
        b.processus = "msedge.exe".into();
        b.a_agent = true;
        let mut c = fen(0x3c, "Calculatrice", 2);
        c.reduite = true;
        Carte {
            rev: 7,
            fenetres: vec![a, b, c],
            active: Some(0x1a),
            cible: Some(0x1a),
            noeuds,
            duree_ms: 42,
            ..Default::default()
        }
    }

    fn options() -> OptionsRegard {
        OptionsRegard { lecteur: "claude".into(), ..Default::default() }
    }

    #[test]
    fn fenetres_au_format_f6() {
        let mut a = fen(0x000A_1B2C, "Sans titre - Bloc-notes", 1);
        a.active = true;
        let mut barre = fen(0x10, "Barre des tâches", 0);
        barre.classe = "Shell_TrayWnd".into();
        barre.processus = "explorer.exe".into();
        let mut c = fen(0xc00001, "Calculatrice", 2);
        c.reduite = true;
        c.processus = String::new();
        let t = rendre_fenetres(&[c, a, barre]);
        let lignes: Vec<&str> = t.lines().collect();
        assert_eq!(
            lignes,
            vec![
                "  0x00000010  Barre des tâches [explorer.exe]",
                "▶ 0x000A1B2C  Sans titre - Bloc-notes (au-dessus) [notepad.exe]",
                "  0x00C00001  Calculatrice (réduite) [?]",
            ]
        );
        assert_eq!(rendre_fenetres(&[]), "(aucune fenêtre visible)\n");
    }

    #[test]
    fn premier_regard_plan_et_secret() {
        let carte = carte_bloc_notes();
        let mut m = Memoire::default();
        let d = m.comparer(carte.cible, &carte.noeuds);
        let p = rendre_page(&carte, Some(&d), &options());
        assert!(p.starts_with("regard · révision 7 · lecteur claude\n"), "{p}");
        assert!(p.contains("premier regard de ce lecteur sur cette fenêtre : tout est nouveau"), "{p}");
        assert!(p.contains(
            "scène : 3 fenêtres dont 1 réduite · active : « Sans titre - Bloc-notes » (notepad.exe) · lu en 42 ms"
        ));
        assert!(p.contains("focus clavier : champ « Recherche » e3"), "{p}");
        assert!(p.contains("▶ notepad.exe — « Sans titre - Bloc-notes » · 0x1a · 10,20 800×600 · 7 éléments"), "{p}");
        assert!(p.contains("  (à l'utilisateur : lecture seule, --dans \"Sans titre - Bloc-notes\" pour agir)"), "{p}");
        // Plan : le groupe qui contient des nœuds nommés est montré, l'enfilade anonyme (e5 > e6) est repliée.
        assert!(p.contains("\n  fenêtre « Sans titre - Bloc-notes » e1\n    groupe e2\n      champ « Recherche » : ordonnance (focalisé) e3\n"), "{p}");
        assert!(p.contains("      champ « Mot de passe » : •••• (secret) e4\n    bouton « Enregistrer » e7\n"), "{p}");
        assert!(!p.contains("e5") && !p.contains("e6"), "{p}");
        assert!(p.contains("  … 2 nœuds sans nom ni valeur repliés (`--tout` les montre)"), "{p}");
        assert!(!p.contains("motdepasse"), "jamais la valeur d'un secret : {p}");
        assert!(!p.contains("focalisable"), "{p}");
        // Autres fenêtres : une ligne chacune, la plus en avant d'abord ; celle de l'agent n'est pas marquée.
        assert!(p.contains("\n○ msedge.exe — « Facture \"mars\" — Edge » · 0x2b · 10,20 800×600\n"), "{p}");
        assert!(
            p.contains("\n○ notepad.exe — « Calculatrice » · 0x3c · réduite · à l'utilisateur (lecture seule)\n"),
            "{p}"
        );
        assert!(p.ends_with('\n') && !p.ends_with("\n\n"));
    }

    #[test]
    fn depuis_ton_dernier_regard_detaille() {
        let mut carte = carte_bloc_notes();
        let mut r = Registre::default();
        r.attribuer(&mut carte.noeuds);
        let mut m = Memoire::default();
        m.comparer(carte.cible, &carte.noeuds);
        // Le champ change, le bouton disparaît, une case apparaît.
        carte.noeuds[2].valeur = Some("Doliprane".into());
        carte.noeuds.pop();
        let mut case = noeud("k8", "case", "Tiers payant", 1);
        case.etats = vec!["coché".into()];
        carte.noeuds.push(case);
        r.attribuer(&mut carte.noeuds);
        let d = m.comparer(carte.cible, &carte.noeuds);
        let p = rendre_page(&carte, Some(&d), &options());
        assert!(p.contains("depuis ton dernier regard : ✚ 1 nouveaux · ✎ 1 modifiés · ✖ 1 disparus\n"), "{p}");
        assert!(p.contains("  ✚ case « Tiers payant » (coché) e8\n"), "{p}");
        assert!(p.contains("  ✎ champ « Recherche » : Doliprane (focalisé) e3\n"), "{p}");
        assert!(p.contains("  ✖ bouton « Enregistrer » e7\n"), "{p}");
        assert!(p.contains("      ✎ champ « Recherche » : Doliprane (focalisé) e3"), "marque dans le plan : {p}");
        assert!(p.contains("    ✚ case « Tiers payant » (coché) e8"), "{p}");
        // Rien de neuf : on le dit.
        let d = m.comparer(carte.cible, &carte.noeuds);
        let p = rendre_page(&carte, Some(&d), &options());
        assert!(p.contains("depuis ton dernier regard : rien n'a changé dans ce qui est lisible"), "{p}");
        // Sans mémoire.
        let o = OptionsRegard { sans_memoire: true, ..options() };
        assert!(rendre_page(&carte, None, &o).contains("sans mémoire : ce regard ne compte pas"));
    }

    #[test]
    fn tout_element_et_fenetre() {
        let carte = carte_bloc_notes();
        // --tout : rien de replié, profondeurs réelles.
        let o = OptionsRegard { tout: true, ..options() };
        let p = rendre_page(&carte, None, &o);
        assert!(p.contains("\n    groupe e5\n      groupe e6\n"), "{p}");
        assert!(!p.contains("replié"), "{p}");
        // --element e2 : le sous-arbre seulement.
        let o = OptionsRegard { element: Some("e2".into()), ..options() };
        let p = rendre_page(&carte, None, &o);
        assert!(p.contains("\n  groupe e2\n    champ « Recherche »"), "{p}");
        assert!(!p.contains("bouton « Enregistrer »"), "{p}");
        let o = OptionsRegard { element: Some("e99".into()), ..options() };
        assert!(rendre_page(&carte, None, &o).contains("e99 n'est pas dans cette lecture"));
        // --fenetre : les autres fenêtres sont comptées, pas listées.
        let o = OptionsRegard { fenetre: Some("bloc".into()), ..options() };
        let p = rendre_page(&carte, None, &o);
        assert!(p.contains("(2 autres fenêtres non montrées : `ecran fenetres`)"), "{p}");
        assert!(!p.contains("msedge.exe"), "{p}");
    }

    #[test]
    fn budget_de_lignes_et_coupe() {
        let mut carte = carte_bloc_notes();
        let mut noeuds = vec![noeud("r", "fenêtre", "Liste", 0)];
        for i in 0..30 {
            noeuds.push(noeud(&format!("t{i}"), "texte", &format!("ligne {i}"), 1));
        }
        noeuds.push(noeud("ok", "bouton", "Valider", 1));
        Registre::default().attribuer(&mut noeuds);
        carte.noeuds = noeuds;
        carte.tronque = true;
        let o = OptionsRegard { lignes: 5, ..options() };
        let p = rendre_page(&carte, None, &o);
        assert!(p.contains("bouton « Valider »"), "le contrôle passe avant les textes : {p}");
        assert!(
            p.contains("… non montrés : 27 texte (`ecran regard --fenetre \"Sans titre - Bloc-notes\" --lignes N`"),
            "{p}"
        );
        assert!(p.contains("… lecture coupée"), "{p}");
        assert!(p.contains(" · 32 éléments (tronqué)"), "{p}");
    }

    #[test]
    fn fenetre_muette_reduite_ou_absente() {
        let mut carte = carte_bloc_notes();
        carte.noeuds.clear();
        carte.cible = Some(0x3c);
        let p = rendre_page(&carte, None, &options());
        assert!(p.contains("→ réduite : `ecran fenetre \"Calculatrice\"` la rouvre"), "{p}");
        assert!(p.contains("→ rien d'exposé par UI Automation"), "{p}");
        carte.cible = None;
        carte.active = None;
        let p = rendre_page(&carte, None, &options());
        assert!(p.contains("(aucune fenêtre détaillée : `--fenetre MOTIF` pour en choisir une)"), "{p}");
        assert!(p.contains("aucune fenêtre active"), "{p}");
        assert!(rendre_champs(&carte, false).starts_with("aucune fenêtre lue"));
    }

    #[test]
    fn champs_comme_la_v3_et_jamais_un_secret() {
        let mut libelle = noeud("l", "texte", "Nom du client fictif :", 1);
        libelle.boite = Some(Boite { x: 10, y: 100, w: 150, h: 20 });
        let mut nom = noeud("n", "champ", "", 1);
        nom.valeur = Some("DUPONT".into());
        nom.etats = vec!["focalisé".into(), "focalisable".into()];
        nom.boite = Some(Boite { x: 170, y: 98, w: 200, h: 24 });
        let mut mdp = noeud("m", "champ", "Mot de passe", 1);
        mdp.valeur = Some("motdepasse-essai".into());
        mdp.etats = vec!["secret".into()];
        mdp.boite = Some(Boite { x: 170, y: 140, w: 200, h: 24 });
        let mut case = noeud("c", "case", "Tiers payant", 1);
        case.etats = vec!["coché".into()];
        case.boite = Some(Boite { x: 10, y: 180, w: 100, h: 20 });
        let mut bouton = noeud("b", "bouton", "Valider", 1);
        bouton.boite = Some(Boite { x: 10, y: 220, w: 80, h: 30 });
        let mut hors = noeud("h", "champ", "Hors", 1);
        hors.etats = vec!["hors vue".into()];
        hors.boite = Some(Boite { x: 0, y: 2000, w: 10, h: 10 });
        let mut liste = noeud("d", "liste déroulante", "Régime", 1);
        liste.valeur = Some("".into());
        liste.boite = Some(Boite { x: 10, y: 60, w: 100, h: 20 });
        let mut noeuds = vec![noeud("f", "fenêtre", "Témoin", 0), libelle, nom, mdp, case, bouton, hors, liste];
        Registre::default().attribuer(&mut noeuds);
        let mut carte = carte_bloc_notes();
        carte.noeuds = noeuds;
        let t = rendre_champs(&carte, false);
        let lignes: Vec<&str> = t.lines().collect();
        assert_eq!(
            lignes,
            vec![
                "Fenêtre : « Sans titre - Bloc-notes » (notepad.exe) — source UI Automation — 5 contrôles",
                "   (à l'utilisateur : lecture seule, --dans \"Sans titre - Bloc-notes\" pour agir)",
                "e8    liste déroulante « Régime » = vide",
                "e3    champ « ~Nom du client fictif : » = « DUPONT » (focalisé)",
                "e4    champ « Mot de passe » = •••• (masqué)",
                "e5    case « Tiers payant » = coché",
                "e7    champ « Hors » = vide — hors vue : ecran montrer e7",
            ]
        );
        assert!(!t.contains("motdepasse"));
        let t = rendre_champs(&carte, true);
        assert!(t.contains("e6    bouton « Valider »\n"), "{t}");
        assert!(t.contains("6 contrôles"), "{t}");
    }

    #[test]
    fn outils_de_texte() {
        assert_eq!(couper("un\n  deux\r\n\ttrois", 60), "un ⏎ deux ⏎ trois");
        assert_eq!(couper("abcdef", 4), "abcd…");
        assert_eq!(couper(&"x".repeat(5000), 10), format!("{}…", "x".repeat(10)));
        assert_eq!(abrege("un  deux\ttrois", 60), "un deux trois");
        assert_eq!(abrege("abcdef", 4), "abc…");
        assert_eq!(titre_pour_dans("Facture \"mars\" — Edge"), "Facture");
        assert_eq!(titre_pour_dans(&"é".repeat(50)), "é".repeat(40));
        assert_eq!(titre_pour_dans(""), "Titre");
        assert!(est_masque("•••••") && !est_masque("") && !est_masque("a•"));
    }
}
