//! Le modèle de l'écran sous Windows (SOCLE, portable) : fenêtres, nœuds UI Automation, références `eN` stables et
//! mémoire « depuis ton dernier regard » par lecteur.
//!
//! Règles (mêmes que la v3 Linux) :
//! - un `eN` désigne le même objet tant qu'il vit et tant que le service vit (clé = fenêtre + RuntimeId UIA) ;
//! - un secret (champ mot de passe) n'a jamais de valeur : `valeur = None`, état « secret » ;
//! - coordonnées en pixels ÉCRAN physiques (le service est « Per-Monitor DPI aware v2 »).

#![allow(dead_code)]

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Poignée de fenêtre (HWND) en entier : sérialisable, comparable, envoyable entre fils.
pub type Hwnd = isize;

/// Un rectangle en pixels écran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    pub fn contient(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn vide(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    /// L'intersection (vide si elles ne se touchent pas).
    pub fn inter(&self, o: &Boite) -> Boite {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let x2 = (self.x + self.w).min(o.x + o.w);
        let y2 = (self.y + self.h).min(o.y + o.h);
        Boite { x, y, w: (x2 - x).max(0), h: (y2 - y).max(0) }
    }
}

/// Une fenêtre de premier niveau, visible dans la barre des tâches ou à l'écran.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Fenetre {
    pub hwnd: Hwnd,
    pub titre: String,
    /// Classe Win32 (`Notepad`, `Chrome_WidgetWin_1`, `ApplicationFrameWindow`…).
    pub classe: String,
    pub pid: u32,
    /// Nom de l'exécutable (`notepad.exe`), sans chemin.
    pub processus: String,
    pub boite: Boite,
    /// Fenêtre au premier plan (GetForegroundWindow).
    pub active: bool,
    pub reduite: bool,
    /// Rang dans l'ordre d'empilement : 0 = tout devant.
    pub z: u32,
    /// Lancée par un agent (`ecran lancer`) : à lui. Sinon : à l'utilisateur (lecture seule sauf `--dans`).
    pub a_agent: bool,
}

/// Un élément d'interface lu par UI Automation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Noeud {
    /// `e12` : attribué par le `Registre` (vide tant que la lecture est brute).
    #[serde(default)]
    pub id: String,
    /// Identité stable : `<hwnd en hexa>:<RuntimeId UIA en hexa séparé par des points>`, ex. `0x3a0b2c:2a.3a0b2c.4.1`.
    pub cle: String,
    /// Fenêtre de premier niveau qui le contient.
    pub hwnd: Hwnd,
    /// Rôle en français : bouton, champ, case, radio, liste déroulante, liste, élément de liste, menu, élément de
    /// menu, onglet, lien, texte, document, groupe, barre d'outils, curseur, compteur, arbre, élément d'arbre,
    /// tableau, cellule, en-tête, image, fenêtre, volet, barre de titre, barre de défilement, info-bulle, autre.
    pub role: String,
    pub nom: String,
    /// Valeur (champ, liste, curseur…) ; JAMAIS pour un secret.
    #[serde(default)]
    pub valeur: Option<String>,
    /// États en français : focalisé, désactivé, coché, décoché, mixte, déplié, replié, sélectionné, lecture seule,
    /// hors vue, secret, focalisable.
    #[serde(default)]
    pub etats: Vec<String>,
    #[serde(default)]
    pub boite: Option<Boite>,
    pub profondeur: u16,
    /// Motifs UIA disponibles : invoke, toggle, value, selection_item, expand, range, scroll, scroll_item, text,
    /// legacy.
    #[serde(default)]
    pub motifs: Vec<String>,
    #[serde(default)]
    pub automation_id: String,
    #[serde(default)]
    pub classe: String,
}

impl Noeud {
    pub fn a_etat(&self, e: &str) -> bool {
        self.etats.iter().any(|x| x == e)
    }
    pub fn est_secret(&self) -> bool {
        self.a_etat("secret")
    }
    pub fn a_motif(&self, m: &str) -> bool {
        self.motifs.iter().any(|x| x == m)
    }
    /// Ce qui, s'il change, fait dire « ✎ modifié ».
    pub fn empreinte(&self) -> String {
        format!("{}|{}|{}|{}", self.role, self.nom, self.valeur.as_deref().unwrap_or(""), self.etats.join(","))
    }
    /// Une ligne courte : `bouton « Valider »`.
    pub fn resume(&self) -> String {
        if self.nom.is_empty() {
            self.role.clone()
        } else {
            format!("{} « {} »", self.role, self.nom)
        }
    }
}

/// Ce qu'une lecture rend : toutes les fenêtres, et l'arbre d'UNE fenêtre (l'active, ou celle demandée).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Carte {
    pub rev: u64,
    pub ts: f64,
    pub fenetres: Vec<Fenetre>,
    /// La fenêtre au premier plan.
    pub active: Option<Hwnd>,
    /// La fenêtre dont `noeuds` est l'arbre.
    pub cible: Option<Hwnd>,
    pub noeuds: Vec<Noeud>,
    /// Arbre coupé (trop de nœuds ou échéance atteinte).
    pub tronque: bool,
    pub duree_ms: u64,
}

/// Les références `eN` : une par clé, jamais réattribuée tant que le service vit.
#[derive(Debug, Default)]
pub struct Registre {
    suivant: u32,
    par_cle: HashMap<String, String>,
    par_id: HashMap<String, (String, Hwnd)>,
}

impl Registre {
    /// Pose `id` sur chaque nœud (même clé = même `eN`).
    pub fn attribuer(&mut self, noeuds: &mut [Noeud]) {
        for n in noeuds.iter_mut() {
            if n.cle.is_empty() {
                continue;
            }
            let id = match self.par_cle.get(&n.cle) {
                Some(id) => id.clone(),
                None => {
                    self.suivant += 1;
                    let id = format!("e{}", self.suivant);
                    self.par_cle.insert(n.cle.clone(), id.clone());
                    self.par_id.insert(id.clone(), (n.cle.clone(), n.hwnd));
                    id
                }
            };
            n.id = id;
        }
    }

    /// La clé UIA et la fenêtre d'un `eN` déjà vu.
    pub fn cle_de(&self, id: &str) -> Option<(String, Hwnd)> {
        self.par_id.get(id).cloned()
    }

    /// L'`eN` d'une clé déjà vue.
    pub fn id_de(&self, cle: &str) -> Option<String> {
        self.par_cle.get(cle).cloned()
    }
}

/// Ce qui a changé pour un lecteur depuis son dernier regard.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Delta {
    pub premier: bool,
    pub nouveaux: Vec<String>,
    pub modifies: Vec<String>,
    /// `(eN, résumé)` : le nœud n'est plus là, on dit ce qu'il était.
    pub disparus: Vec<(String, String)>,
}

/// La mémoire d'UN lecteur (claude, codex…), pour UNE fenêtre à la fois.
#[derive(Debug, Default)]
pub struct Memoire {
    fenetre: Option<Hwnd>,
    vus: HashMap<String, (String, String)>,
}

impl Memoire {
    /// Compare à la lecture précédente du même lecteur, puis retient celle-ci.
    pub fn comparer(&mut self, fenetre: Option<Hwnd>, noeuds: &[Noeud]) -> Delta {
        let premier = self.fenetre != fenetre || self.vus.is_empty();
        let mut d = Delta { premier, ..Default::default() };
        let mut nouveaux_vus = HashMap::new();
        for n in noeuds.iter().filter(|n| !n.id.is_empty()) {
            let e = n.empreinte();
            if !premier {
                match self.vus.get(&n.id) {
                    None => d.nouveaux.push(n.id.clone()),
                    Some((avant, _)) if *avant != e => d.modifies.push(n.id.clone()),
                    _ => {}
                }
            }
            nouveaux_vus.insert(n.id.clone(), (e, n.resume()));
        }
        if !premier {
            let mut disparus: Vec<(String, String)> = self
                .vus
                .iter()
                .filter(|(id, _)| !nouveaux_vus.contains_key(*id))
                .map(|(id, (_, r))| (id.clone(), r.clone()))
                .collect();
            disparus.sort_by_key(|(id, _)| id[1..].parse::<u32>().unwrap_or(0));
            d.disparus = disparus;
        }
        self.fenetre = fenetre;
        self.vus = nouveaux_vus;
        d
    }
}

/// Minuscules sans accents, espaces réduits : pour comparer un libellé tapé par l'agent à ce qui est affiché.
pub fn normaliser(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'à' | 'â' | 'ä' | 'á' | 'ã' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' | 'ì' => 'i',
            'ô' | 'ö' | 'ó' | 'ò' | 'õ' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ÿ' => 'y',
            'ñ' => 'n',
            '\u{a0}' | '\u{202f}' | '\t' | '\n' | '\r' => ' ',
            '’' => '\'',
            c => c,
        };
        if c == ' ' && o.ends_with(' ') {
            continue;
        }
        o.push(c);
    }
    o.trim().to_string()
}

/// Score d'un libellé pour un motif (0 = rien) : exact 1.0 > commence par 0.8 > contient 0.6.
pub fn score_libelle(libelle: &str, motif: &str) -> f64 {
    let (l, m) = (normaliser(libelle), normaliser(motif));
    if m.is_empty() || l.is_empty() {
        0.0
    } else if l == m {
        1.0
    } else if l.starts_with(&m) {
        0.8
    } else if l.contains(&m) {
        0.6
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(cle: &str, nom: &str) -> Noeud {
        Noeud { cle: cle.into(), nom: nom.into(), role: "bouton".into(), hwnd: 1, ..Default::default() }
    }

    #[test]
    fn references_stables() {
        let mut r = Registre::default();
        let mut a = vec![n("k1", "A"), n("k2", "B")];
        r.attribuer(&mut a);
        assert_eq!((a[0].id.as_str(), a[1].id.as_str()), ("e1", "e2"));
        let mut b = vec![n("k2", "B"), n("k3", "C")];
        r.attribuer(&mut b);
        assert_eq!((b[0].id.as_str(), b[1].id.as_str()), ("e2", "e3"));
        assert_eq!(r.cle_de("e3"), Some(("k3".into(), 1)));
    }

    #[test]
    fn memoire_par_lecteur() {
        let mut r = Registre::default();
        let mut m = Memoire::default();
        let mut a = vec![n("k1", "A"), n("k2", "B")];
        r.attribuer(&mut a);
        assert!(m.comparer(Some(1), &a).premier);
        let mut b = vec![n("k1", "A modifié"), n("k3", "C")];
        r.attribuer(&mut b);
        let d = m.comparer(Some(1), &b);
        assert!(!d.premier);
        assert_eq!(d.nouveaux, vec!["e3"]);
        assert_eq!(d.modifies, vec!["e1"]);
        assert_eq!(d.disparus, vec![("e2".to_string(), "bouton « B »".to_string())]);
    }

    #[test]
    fn libelles() {
        assert_eq!(normaliser("  Éléments  À\u{a0}VOIR "), "elements a voir");
        assert_eq!(score_libelle("Valider", "valider"), 1.0);
        assert!(score_libelle("Valider la commande", "valider") > score_libelle("Tout valider", "valider"));
        assert_eq!(score_libelle("Annuler", "valider"), 0.0);
    }
}
