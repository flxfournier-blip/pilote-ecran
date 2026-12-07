//! Les trois zones de l'écran vues par le poste : zone de travail, barre du haut, dock (01-conception § 2 ter).
//!
//! Le calcul lui-même est dans `x11::calculer_zones` (`_NET_WORKAREA` : la bande du haut est la barre, l'autre bande
//! le dock, réduit à sa taille réelle lue dans l'arbre de gnome-shell) et le refus d'un point qui sort de la zone de
//! sa cible dans `agir/physique.rs`. Ici :
//!
//! - **viser exprès** la barre ou le dock : `ecran regard --zone barre|dock` ([`page`], [`json`]) liste leurs
//!   éléments (ceux de gnome-shell, et ceux d'une fenêtre cliente posée dans la zone : un dock comme plank), et
//!   `ecran cliquer @"Son" --zone barre` les cherche là et nulle part ailleurs ([`Percepteur`]) ;
//! - **le signal** : quand l'agent agit dans la barre ou le dock, leur cadre s'allume quelques secondes
//!   ([`signaler`], [`allumee`]) — lu par le fil du poste, qui tient les cadres.
//!
//! Rien n'est codé en dur : ni la hauteur de la barre, ni la place du dock, ni sa longueur.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ecran_commun::{Barreau, Cible, ZoneEcran};
use serde_json::{json, Value};

use crate::agir::{Boite, Fut, Percevoir, Trouvaille};
use crate::modele::{maintenant, Bureau, Element, Fenetre, Wid, SHELL};
use crate::x11::{Zone, Zones};

/// Le cadre d'une zone reste allumé ce temps-là après un geste de l'agent dans la zone.
pub const ALLUMAGE: Duration = Duration::from_secs(6);
/// Au plus ce nombre de lignes dans la page d'une zone.
const LIGNES_MAX: usize = 80;

fn signaux() -> &'static Mutex<[Option<Instant>; 2]> {
    static S: OnceLock<Mutex<[Option<Instant>; 2]>> = OnceLock::new();
    S.get_or_init(|| Mutex::new([None, None]))
}

fn rang(v: ZoneEcran) -> usize {
    match v {
        ZoneEcran::Barre => 0,
        ZoneEcran::Dock => 1,
    }
}

/// La zone visée correspondant à une zone de l'écran (rien pour la zone de travail, la marge, le hors-écran).
pub fn visee_de(z: Zone) -> Option<ZoneEcran> {
    match z {
        Zone::Barre => Some(ZoneEcran::Barre),
        Zone::Dock => Some(ZoneEcran::Dock),
        _ => None,
    }
}

/// L'agent agit dans cette zone (barre ou dock) : son cadre s'allume. Sans effet pour les autres zones.
pub fn signaler(z: Zone) {
    if let Some(v) = visee_de(z) {
        signaler_visee(v);
    }
}

/// Idem, par la zone visée (`--zone barre|dock`, ou un élément de gnome-shell).
pub fn signaler_visee(v: ZoneEcran) {
    signaux().lock().unwrap_or_else(|e| e.into_inner())[rang(v)] = Some(Instant::now());
}

/// Le cadre de cette zone doit-il être allumé maintenant ?
pub fn allumee(v: ZoneEcran) -> bool {
    allumee_a(v, Instant::now())
}

fn allumee_a(v: ZoneEcran, maintenant: Instant) -> bool {
    signaux().lock().unwrap_or_else(|e| e.into_inner())[rang(v)]
        .is_some_and(|t| maintenant.saturating_duration_since(t) < ALLUMAGE)
}

/// La boîte d'une zone visée : toute la bande du haut pour la barre ; le dock à sa taille réelle si elle est connue.
pub fn boite_de(z: &Zones, v: ZoneEcran) -> Option<Boite> {
    match v {
        ZoneEcran::Barre => z.barre,
        ZoneEcran::Dock => z.dock,
    }
}

fn dans(b: &Boite, x: i32, y: i32) -> bool {
    x >= b.x && x < b.x + b.w && y >= b.y && y < b.y + b.h
}

fn centre_de(e: &Element) -> (i32, i32) {
    (e.x + e.w / 2, e.y + e.h / 2)
}

/// Les fenêtres du modèle qui APPARTIENNENT à la zone : gnome-shell (la barre et le dock de GNOME n'ont pas de
/// fenêtre cliente), et toute fenêtre cliente affichée dont le centre est dans la zone (un dock ou un bandeau
/// client : plank, une barre de tâches). Une fenêtre d'appli qui dépasse sous le dock n'en fait PAS partie.
pub fn fenetres_de(b: &Bureau, z: &Zones, v: ZoneEcran) -> Vec<Wid> {
    let Some(boite) = boite_de(z, v) else {
        return vec![];
    };
    let mut wids: Vec<Wid> = b
        .fenetres
        .values()
        .filter(|f| f.wid != SHELL && f.visible != Some(false))
        .filter(|f| {
            f.boite_visible()
                .is_some_and(|(x, y, l, h)| dans(&boite, x + l / 2, y + h / 2))
        })
        .map(|f| f.wid)
        .collect();
    wids.sort_unstable();
    if b.fenetres.contains_key(&SHELL) {
        wids.insert(0, SHELL);
    }
    wids
}

/// Les éléments de la zone, de gauche à droite puis de haut en bas : ceux des fenêtres de la zone dont le centre y
/// tombe, nommés ou actionnables (un conteneur sans nom n'apprend rien à l'agent).
pub fn elements_de<'a>(b: &'a Bureau, z: &Zones, v: ZoneEcran) -> Vec<(&'a Fenetre, &'a Element)> {
    let Some(boite) = boite_de(z, v) else {
        return vec![];
    };
    let mut v_: Vec<(&Fenetre, &Element)> = vec![];
    for w in fenetres_de(b, z, v) {
        let Some(f) = b.fenetres.get(&w) else {
            continue;
        };
        for e in &f.elements {
            if e.w <= 0 || e.h <= 0 || e.hors_vue {
                continue;
            }
            let (cx, cy) = centre_de(e);
            if !dans(&boite, cx, cy) {
                continue;
            }
            if e.nom.trim().is_empty() && e.actions.is_empty() {
                continue;
            }
            v_.push((f, e));
        }
    }
    v_.sort_by_key(|(_, e)| (e.x, e.y, e.profondeur));
    v_
}

fn ligne(e: &Element) -> String {
    let mut l = e.role.clone();
    if !e.nom.is_empty() {
        let nom: String = e.nom.chars().take(80).collect();
        l += &format!(" « {nom} »");
    }
    if let Some(v) = &e.valeur {
        l += &format!(" = {v}");
    }
    if !e.etats.is_empty() {
        l += &format!(" ({})", e.etats.join(", "));
    }
    l += &format!("  {},{} {}×{}  {}", e.x, e.y, e.w, e.h, e.id);
    l
}

/// L'âge de la lecture de la zone (dernier passage du lecteur, qu'il ait changé quelque chose ou non) : celle de
/// gnome-shell s'il en fait partie, sinon la plus ancienne de ses fenêtres clientes.
fn age(b: &Bureau, wids: &[Wid]) -> Option<f64> {
    let wids: &[Wid] = if wids.contains(&SHELL) { &[SHELL] } else { wids };
    wids.iter()
        .filter_map(|w| {
            let essai = b.derniers_essais.get(w).copied();
            let vu = b.fenetres.get(w).and_then(|f| f.observe_a);
            match (essai, vu) {
                (Some(a), Some(c)) => Some(a.max(c)),
                (a, c) => a.or(c),
            }
        })
        .fold(None, |a: Option<f64>, t| Some(a.map_or(t, |x| x.min(t))))
        .map(|t| (maintenant() - t).max(0.0))
}

/// La page de `ecran regard --zone barre|dock` : la zone, sa boîte, ses éléments et leurs `eN`. Lecture seule.
pub fn page(b: &Bureau, z: &Zones, v: ZoneEcran) -> String {
    let mut out: Vec<String> = vec![];
    let Some(boite) = boite_de(z, v) else {
        return format!(
            "{} : absent de cet écran (la zone de travail occupe {},{} {}×{} : rien n'est réservé de ce côté)\n",
            v.nom(),
            z.travail.x,
            z.travail.y,
            z.travail.w,
            z.travail.h
        );
    };
    let wids = fenetres_de(b, z, v);
    let els = elements_de(b, z, v);
    let mut tete = format!(
        "{} · {},{} {}×{}",
        v.nom(),
        boite.x,
        boite.y,
        boite.w,
        boite.h
    );
    if v == ZoneEcran::Dock {
        if let Some(s) = z.dock_source {
            tete += &format!(" ({s})");
        }
    }
    tete += &format!(" · {} élément(s)", els.len());
    if let Some(a) = age(b, &wids) {
        tete += &format!(" · lu il y a {a:.0} s");
    }
    out.push(tete);
    if let Some(raison) = crate::shell::suspendue() {
        out.push(format!("  ({raison})"));
    } else if els.is_empty() {
        let lisible = wids.iter().any(|w| {
            b.fenetres
                .get(w)
                .is_some_and(|f| f.etat != "indisponible" && !f.elements.is_empty())
        });
        out.push(if lisible {
            "  (aucun élément nommé dans cette zone)".into()
        } else {
            "  (zone muette : gnome-shell n'expose pas d'arbre lisible ici — un point se vise par `ecran cliquer X Y --zone …`)".into()
        });
    }
    for (f, e) in els.iter().take(LIGNES_MAX) {
        let ou = if f.wid == SHELL {
            String::new()
        } else {
            format!("  [{}]", f.titre.chars().take(30).collect::<String>())
        };
        out.push(format!("  {}{ou}", ligne(e)));
    }
    if els.len() > LIGNES_MAX {
        out.push(format!("  … {} de plus", els.len() - LIGNES_MAX));
    }
    out.push(format!(
        "→ viser exprès : `ecran cliquer eN`, `ecran cliquer @\"Nom\" --zone {m}` ou `ecran cliquer X Y --zone {m}` — un geste qui vise une appli n'atterrit jamais ici",
        m = v.mot()
    ));
    out.join("\n") + "\n"
}

fn tableau(b: &Boite) -> [i32; 4] {
    [b.x, b.y, b.w, b.h]
}

/// Les zones en JSON (`GET /zones`) ; avec `v`, les éléments de cette zone.
pub fn json(b: &Bureau, z: &Zones, v: Option<ZoneEcran>) -> Value {
    let allumees: Vec<&str> = [ZoneEcran::Barre, ZoneEcran::Dock]
        .iter()
        .filter(|v| allumee(**v))
        .map(|v| v.mot())
        .collect();
    let mut j = json!({
        "ecran": tableau(&z.ecran),
        "travail": tableau(&z.travail),
        "barre": z.barre.as_ref().map(tableau),
        "dock": z.dock.as_ref().map(tableau),
        "dock_source": z.dock_source,
        "allumees": allumees,
    });
    if let Some(v) = v {
        j["zone"] = json!(v.mot());
        let elements: Vec<Value> = elements_de(b, z, v)
            .iter()
            .map(|(f, e)| {
                json!({
                    "id": e.id, "role": e.role, "nom": e.nom, "etats": e.etats,
                    "x": e.x, "y": e.y, "w": e.w, "h": e.h, "actions": e.actions,
                    "fenetre": if f.wid == SHELL { "gnome-shell".to_string() } else { f.titre.clone() },
                })
            })
            .collect();
        j["elements"] = json!(elements);
    }
    j
}

/// Demande une relecture de gnome-shell et attend qu'elle ait eu lieu (2,6 s au plus — le lecteur ne relit pas une
/// fenêtre d'arrière-plan plus d'une fois toutes les 2 s —, jamais au-delà de l'échéance) : le dock change quand une
/// appli s'ouvre, et le modèle ne le relit sinon que toutes les 15 s.
pub(crate) async fn rafraichir_shell(partage: &crate::Partage, echeance: tokio::time::Instant) {
    let t0 = maintenant();
    {
        let mut b = partage.write().await;
        if !b.fenetres.contains_key(&SHELL) {
            return;
        }
        b.programmer(SHELL);
        // Pas d'attente de repos pour cette relecture-là : elle est demandée exprès.
        b.repos.insert(SHELL, 0.5);
    }
    let fin = (tokio::time::Instant::now() + Duration::from_millis(2600))
        .min(echeance.checked_sub(Duration::from_millis(400)).unwrap_or(echeance));
    while tokio::time::Instant::now() < fin {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let b = partage.read().await;
        let relu = b.derniers_essais.get(&SHELL).is_some_and(|t| *t >= t0) && !b.a_relire.contains_key(&SHELL);
        if relu || !b.fenetres.contains_key(&SHELL) {
            return;
        }
    }
}

/// La recherche d'un `@"texte"` dans une zone visée exprès (`--zone barre|dock`) : les données de la zone
/// (gnome-shell et les fenêtres clientes qui s'y trouvent), et rien d'autre. Tient la place de P1-P4 dans l'échelle
/// pour ce geste : jamais la fenêtre active, jamais une appli.
pub struct Percepteur {
    pub partage: crate::Partage,
    pub milieu: &'static crate::milieu::Milieu,
    pub zone: ZoneEcran,
}

impl Percevoir for Percepteur {
    fn barreau(&self) -> Barreau {
        Barreau::P2Atspi
    }

    fn trouver<'a>(&'a self, cible: &'a Cible, echeance: tokio::time::Instant) -> Fut<'a, Trouvaille> {
        Box::pin(async move {
            let Cible::Texte { motif, .. } = cible else {
                return Trouvaille::rien("une zone ne se fouille que pour un @\"texte\"");
            };
            let m = crate::pixels::normaliser(motif);
            if m.is_empty() {
                return Trouvaille::rien("motif vide");
            }
            let zones = match crate::agir::physique::zones(self.milieu, &self.partage, echeance).await {
                Ok(z) => z,
                Err(e) => return Trouvaille::rien(format!("zones de l'écran illisibles : {e}")),
            };
            if boite_de(&zones, self.zone).is_none() {
                return Trouvaille::rien(format!(
                    "{} : absent de cet écran (la zone de travail occupe tout ce côté)",
                    self.zone.nom()
                ));
            }
            rafraichir_shell(&self.partage, echeance).await;
            // Le dock a pu changer de taille avec la relecture : zones recalculées sur le modèle frais.
            let zones = crate::agir::physique::zones(self.milieu, &self.partage, echeance)
                .await
                .unwrap_or(zones);
            let Some(boite) = boite_de(&zones, self.zone) else {
                return Trouvaille::rien(format!("{} : absent de cet écran", self.zone.nom()));
            };
            let b = self.partage.read().await;
            let wids = fenetres_de(&b, &zones, self.zone);
            let z = ecran_commun::Zone {
                x: boite.x,
                y: boite.y,
                l: boite.w,
                h: boite.h,
            };
            let candidats = crate::agir::atspi::candidats_de_zone(&b, &m, &z, &wids);
            let n = candidats.len();
            if n == 0 {
                let lus = elements_de(&b, &zones, self.zone).len();
                return Trouvaille::rien(sans_correspondance(self.zone, lus, crate::shell::suspendue().as_deref()));
            }
            Trouvaille {
                candidats,
                raison: format!("{n} correspondance(s) dans {}", self.zone.nom()),
                capture: None,
            }
        })
    }
}

/// Ce que dit une recherche par nom restée sans candidat dans la barre ou le dock. Sous la garde de GNOME Shell (un
/// bureau retiré : son arbre n'est plus lu), renvoyer à `regard --zone`, qui ne listerait rien, ne disait pas
/// pourquoi (relecture finale du 04/12, C30) : la raison de la suspension est dite, avec son repli par un point.
fn sans_correspondance(zone: ZoneEcran, lus: usize, suspension: Option<&str>) -> String {
    match suspension {
        Some(raison) => format!("0 correspondance dans {} : {raison}", zone.nom()),
        None => format!(
            "0 correspondance dans {} ({lus} élément(s) lus) — `ecran regard --zone {}` les liste",
            zone.nom(),
            zone.mot()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modele::{Lecture, Lu};

    #[test]
    fn sans_candidat_sous_garde_la_suspension_est_dite() {
        let raison = "lecture de GNOME Shell suspendue depuis 10:36 : un bureau a été retiré (4 → 3) ; `ecran cliquer X Y --zone barre|dock`";
        let dit = sans_correspondance(ZoneEcran::Barre, 0, Some(raison));
        assert!(dit.starts_with("0 correspondance dans la barre du haut : lecture de GNOME Shell suspendue"), "{dit}");
        assert!(dit.contains("X Y --zone barre"), "le repli par un point : {dit}");
        assert!(!dit.contains("regard --zone"), "regard --zone ne listerait rien : {dit}");
        // Hors suspension : le message d'avant, qui renvoie à ce que la zone expose.
        let dit = sans_correspondance(ZoneEcran::Dock, 4, None);
        assert_eq!(dit, "0 correspondance dans le dock (4 élément(s) lus) — `ecran regard --zone dock` les liste");
    }

    fn boite(x: i32, y: i32, w: i32, h: i32) -> Boite {
        Boite { x, y, w, h }
    }

    fn lu(cle: &str, role: &str, nom: &str, b: (i32, i32, i32, i32)) -> Lu {
        Lu {
            cle_source: cle.into(),
            role: role.into(),
            role_atspi: role.into(),
            nom: nom.into(),
            texte: None,
            valeur: None,
            etats: vec![],
            x: b.0,
            y: b.1,
            w: b.2,
            h: b.3,
            parent_cle: None,
            profondeur: 1,
            enfants: 0,
            source: None,
        }
    }

    fn lecture(els: Vec<Lu>) -> Lecture {
        Lecture {
            elements: Some(els),
            source: "atspi".into(),
            voie: "",
            tronquee: false,
            lecture_ms: 1,
            observe_a: maintenant(),
            lisible: true,
            scene: None,
        }
    }

    /// Le poste de l'utilisateur : barre de 32 px, dock de 600 px au milieu d'une bande de 67 px, une appli agrandie.
    fn bureau() -> (Bureau, Zones) {
        let mut b = Bureau::nouveau();
        b.largeur = 2560;
        b.hauteur = 1440;
        b.fenetres.insert(
            SHELL,
            Fenetre::nouvelle(SHELL, "barre du haut, dock, notifications".into(), "gnome-shell".into(), None, None),
        );
        b.enregistrer(
            SHELL,
            lecture(vec![
                lu(":1.5/a", "bouton", "Activités", (4, 2, 90, 28)),
                lu(":1.5/b", "bouton", "Son", (2400, 2, 40, 28)),
                lu(":1.5/c", "panneau", "", (0, 0, 2560, 32)),
                lu(":1.5/d", "bouton", "Fichiers", (990, 1380, 56, 56)),
                lu(":1.5/e", "bouton", "Firefox", (1050, 1380, 56, 56)),
                lu(":1.5/f", "notif", "Mise à jour disponible", (900, 60, 700, 80)),
            ]),
        );
        let geo = crate::x11::Geo {
            x: 0,
            y: 32,
            l: 2560,
            h: 1341,
            marges: (0, 0, 0, 0),
        };
        let mut f = Fenetre::nouvelle(0x40, "Appli".into(), "appli".into(), Some(7), Some(geo));
        f.visible = Some(true);
        b.fenetres.insert(0x40, f);
        b.enregistrer(0x40, lecture(vec![lu(":1.9/a", "bouton", "Son", (300, 400, 80, 30))]));
        let z = crate::x11::calculer_zones(2560, 1440, Some(boite(0, 32, 2560, 1341)), Some(boite(980, 1376, 600, 60)));
        (b, z)
    }

    #[test]
    fn les_elements_d_une_zone_sont_ceux_du_shell_qui_y_tombent() {
        let (b, z) = bureau();
        let barre: Vec<&str> = elements_de(&b, &z, ZoneEcran::Barre).iter().map(|(_, e)| e.nom.as_str()).collect();
        assert_eq!(barre, vec!["Activités", "Son"], "ni le panneau sans nom, ni la notification, ni l'appli");
        let dock: Vec<&str> = elements_de(&b, &z, ZoneEcran::Dock).iter().map(|(_, e)| e.nom.as_str()).collect();
        assert_eq!(dock, vec!["Fichiers", "Firefox"]);
        // L'appli agrandie n'est pas une fenêtre de la barre ni du dock.
        assert_eq!(fenetres_de(&b, &z, ZoneEcran::Barre), vec![SHELL]);
        assert_eq!(fenetres_de(&b, &z, ZoneEcran::Dock), vec![SHELL]);
    }

    #[test]
    fn un_dock_client_appartient_a_la_zone_une_appli_qui_depasse_non() {
        let (mut b, z) = bureau();
        // plank : une fenêtre cliente posée dans la bande du dock.
        let geo = crate::x11::Geo { x: 1000, y: 1380, l: 400, h: 56, marges: (0, 0, 0, 0) };
        let mut f = Fenetre::nouvelle(0x50, "plank".into(), "plank".into(), Some(8), Some(geo));
        f.visible = Some(true);
        b.fenetres.insert(0x50, f);
        // Une appli plus haute que la zone de travail : elle dépasse sous le dock, son centre est dans la zone de travail.
        let geo = crate::x11::Geo { x: 1000, y: 69, l: 500, h: 1364, marges: (0, 0, 0, 0) };
        let mut f = Fenetre::nouvelle(0x60, "Haute".into(), "haute".into(), Some(9), Some(geo));
        f.visible = Some(true);
        b.fenetres.insert(0x60, f);
        b.enregistrer(0x60, lecture(vec![lu(":1.7/a", "texte", "Pied de page", (1100, 1393, 300, 40))]));
        assert_eq!(fenetres_de(&b, &z, ZoneEcran::Dock), vec![SHELL, 0x50]);
        let dock: Vec<&str> = elements_de(&b, &z, ZoneEcran::Dock).iter().map(|(_, e)| e.nom.as_str()).collect();
        assert!(!dock.contains(&"Pied de page"), "un élément d'appli sous le dock n'est pas un élément du dock : {dock:?}");
        // Une fenêtre sur un autre bureau (non affichée) n'en fait pas partie non plus.
        if let Some(f) = b.fenetres.get_mut(&0x50) {
            f.visible = Some(false);
        }
        assert_eq!(fenetres_de(&b, &z, ZoneEcran::Dock), vec![SHELL]);
    }

    #[test]
    fn la_recherche_dans_la_barre_ne_voit_pas_l_appli() {
        let (b, z) = bureau();
        let barre = boite_de(&z, ZoneEcran::Barre).expect("barre");
        let zone = ecran_commun::Zone { x: barre.x, y: barre.y, l: barre.w, h: barre.h };
        let wids = fenetres_de(&b, &z, ZoneEcran::Barre);
        let son = crate::pixels::normaliser("Son");
        let c = crate::agir::atspi::candidats_de_zone(&b, &son, &zone, &wids);
        assert_eq!(c.len(), 1, "le « Son » de l'appli (300, 400) n'est pas dans la barre");
        assert_eq!(c[0].wid, Some(SHELL));
        assert_eq!(c[0].boite, Some(boite(2400, 2, 40, 28)));
        // Une recherche ordinaire ne voit JAMAIS le shell : ni sans liste, ni quand la liste est « la fenêtre active »
        // et qu'il n'y en a pas (0 = aucune fenêtre = le numéro du shell : vécu au banc le 12/11, la barre était
        // cliquée par un @"Son" sans --zone), ni avec une zone en pixels.
        let c = crate::agir::atspi::candidats(&b, &son, None, None);
        assert_eq!(c.iter().map(|k| k.wid).collect::<Vec<_>>(), vec![Some(0x40)]);
        assert!(crate::agir::atspi::candidats(&b, &son, None, Some(&[0])).is_empty());
        assert!(crate::agir::atspi::candidats(&b, &son, Some(&zone), Some(&[SHELL])).is_empty());
        assert!(crate::agir::atspi::candidats(&b, &son, Some(&zone), None).is_empty());
    }

    #[test]
    fn page_d_une_zone() {
        let (b, z) = bureau();
        let p = page(&b, &z, ZoneEcran::Dock);
        assert!(p.starts_with("le dock · 980,1376 600×60 (arbre de gnome-shell) · 2 élément(s)"), "{p}");
        assert!(p.contains("bouton « Fichiers »  990,1380 56×56  e"), "{p}");
        assert!(p.contains("--zone dock"), "{p}");
        assert!(!p.contains("Activités"), "{p}");
        // Un écran sans barre (un banc nu) : dit tel quel, sans rien inventer.
        let nu = crate::x11::calculer_zones(2560, 1440, None, None);
        let p = page(&b, &nu, ZoneEcran::Barre);
        assert!(p.starts_with("la barre du haut : absent de cet écran"), "{p}");
        let j = json(&b, &z, Some(ZoneEcran::Barre));
        assert_eq!(j["barre"], json!([0, 0, 2560, 32]));
        assert_eq!(j["dock"], json!([980, 1376, 600, 60]));
        assert_eq!(j["elements"].as_array().map(|a| a.len()), Some(2));
        assert_eq!(j["elements"][1]["nom"], "Son");
    }

    #[test]
    fn le_cadre_d_une_zone_s_allume_puis_s_eteint() {
        // Un seul test touche aux signaux (état partagé du processus).
        let t = Instant::now();
        signaler(Zone::Travail);
        signaler(Zone::Marge);
        assert!(!allumee_a(ZoneEcran::Dock, t + Duration::from_millis(1)), "seuls la barre et le dock s'allument");
        signaler(Zone::Dock);
        assert!(allumee(ZoneEcran::Dock));
        assert!(!allumee_a(ZoneEcran::Dock, Instant::now() + ALLUMAGE + Duration::from_millis(50)));
        signaler_visee(ZoneEcran::Barre);
        assert!(allumee(ZoneEcran::Barre));
        assert_eq!(visee_de(Zone::Barre), Some(ZoneEcran::Barre));
        assert_eq!(visee_de(Zone::Hors), None);
    }
}
