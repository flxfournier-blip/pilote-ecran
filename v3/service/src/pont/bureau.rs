//! Le bureau vu par X11, pour les routes du pont : liste des fenêtres (format de `wmctrl -l`, titres COMPLETS),
//! activation d'une fenêtre CONFIRMÉE, pointeur, sélection primaire, agrandissement.
//!
//! PROPRIÉTAIRE : module « commande + gardes » (sous `pont.rs`). Une connexion X11 À PART, ouverte pour chaque
//! demande sur `milieu.display` seulement (jamais un autre affichage, jamais « l'affichage vivant ») : le fil de
//! `x11.rs` est à sens unique et ne doit pas être bloqué par une requête. Tout est bloquant ici ; l'appelant passe
//! par [`borne`] (tâche bloquante + échéance) pour qu'aucune requête X ne puisse retenir une réponse HTTP.
//!
//! Ménage du 12/11/2026 (finitions) : plus de primitives EWMH en double. La connexion est celle du barreau physique
//! (`entrees::ConnexionX`, chaque requête bornée) et les gestes EWMH — fenêtre active, titre, activation confirmée,
//! bureaux, agrandissement, message au gestionnaire — sont ceux de `x11.rs`, écrits une seule fois. Il ne reste ici
//! que ce qui est propre au pont : la liste au format F6, l'ordre des trois essais d'activation, le choix d'une
//! fenêtre par son motif, la lecture d'une sélection.
//!
//! Pourquoi pas le modèle (`Bureau`) : il tronque les titres à 100 caractères et ne garde pas `_NET_WM_STATE` ; le
//! contrat F6 (`ecran fenetres`, carte 05 § 3) veut le titre X11 complet et l'état « réduite ».

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::properties::WmClass;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Window, WindowClass};
use x11rb::protocol::Event;

use crate::entrees::ConnexionX;
use crate::x11;

/// Une fenêtre cliente, telle que `wmctrl -l` + `xprop` la décrivaient à l'ancien outil.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FenetreX {
    pub wid: u32,
    /// `0x0b600003` : le format de `wmctrl -l` (8 chiffres), celui que les scripts recopient (`aspirer.py`).
    pub id: String,
    pub titre: String,
    pub classe: String,
    pub active: bool,
    /// La plus haute de l'empilement parmi les fenêtres non réduites.
    pub dessus: bool,
    pub reduite: bool,
    /// `_NET_WM_DESKTOP` (`None` : absent ; `0xFFFFFFFF` : tous les bureaux).
    pub bureau: Option<u32>,
    /// Fenêtre « normale » (type NORMAL ou absent, pas transitoire) : une fenêtre d'appli, pas un dialogue.
    pub normale: bool,
}

/// L'état du bureau à un instant.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Liste {
    pub fenetres: Vec<FenetreX>,
    pub active: u32,
    pub bureau_courant: Option<u32>,
}

/// `0x%08x`, comme `wmctrl -l`.
pub fn id_wmctrl(wid: u32) -> String {
    format!("0x{wid:08x}")
}

/// Le cadre orange et l'icône du bureau ne sont pas des fenêtres pour l'agent (`ecran.py:fenetres_x`, `main.rs`).
pub fn est_ecartee(titre: &str) -> bool {
    titre.to_lowercase().contains("pilote l'écran") || titre.starts_with("Desktop Icons")
}

fn err(e: impl std::fmt::Display) -> String {
    format!("X11 : {e}")
}

/// La connexion bornée du barreau physique, sur CET affichage.
fn ouvrir(display: Option<&str>) -> Result<ConnexionX, String> {
    if display.is_none_or(|d| d.trim().is_empty()) {
        return Err("aucun affichage (DISPLAY absent) : X11 indisponible".into());
    }
    ConnexionX::ouvrir(display)
}

/// Les entiers d'une propriété (liste vide si elle manque ou si le serveur ne répond pas).
fn u32s(x: &ConnexionX, w: Window, nom: &'static str) -> Vec<u32> {
    x11::propriete_u32(x, w, nom).unwrap_or_default()
}

fn classe(x: &ConnexionX, w: Window) -> String {
    WmClass::get(x.conn(), w)
        .ok()
        .and_then(|c| c.reply().ok())
        .flatten()
        .map(|c| {
            let cl = String::from_utf8_lossy(c.class()).to_string();
            if cl.is_empty() {
                String::from_utf8_lossy(c.instance()).to_string()
            } else {
                cl
            }
        })
        .unwrap_or_default()
}

fn normale(x: &ConnexionX, w: Window) -> bool {
    let types = u32s(x, w, "_NET_WM_WINDOW_TYPE");
    let transitoire = x
        .conn()
        .get_property(false, w, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::ANY, 0, 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.value_len > 0);
    let type_normal = x.atome("_NET_WM_WINDOW_TYPE_NORMAL").unwrap_or(0);
    !transitoire && (types.is_empty() || types.contains(&type_normal))
}

fn lister_sur(x: &ConnexionX) -> Liste {
    let active = x11::fenetre_active(x).unwrap_or(0);
    let pile = u32s(x, x.racine, "_NET_CLIENT_LIST_STACKING");
    let cachee = x.atome("_NET_WM_STATE_HIDDEN").unwrap_or(0);
    let mut fenetres = vec![];
    for w in u32s(x, x.racine, "_NET_CLIENT_LIST") {
        let titre = x11::titre_complet(x, w);
        if est_ecartee(&titre) {
            continue;
        }
        let reduite = u32s(x, w, "_NET_WM_STATE").contains(&cachee);
        fenetres.push(FenetreX {
            wid: w,
            id: id_wmctrl(w),
            classe: classe(x, w),
            titre,
            active: w == active && active != 0,
            dessus: false,
            reduite,
            bureau: x11::bureau_de(x, w).ok().flatten(),
            normale: normale(x, w),
        });
    }
    // « au-dessus » : la plus haute de la pile parmi les fenêtres listées NON réduites (`ecran.py:cmd_fenetres`).
    if let Some(haut) = pile
        .iter()
        .rev()
        .find(|w| fenetres.iter().any(|f| f.wid == **w && !f.reduite))
    {
        for f in fenetres.iter_mut() {
            f.dessus = f.wid == *haut;
        }
    }
    Liste {
        fenetres,
        active,
        bureau_courant: x11::bureaux(x).ok().and_then(|b| b.0),
    }
}

/// Le résultat d'une activation : réussie ou non, et la fenêtre active À LA FIN (relue, jamais supposée).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Activation {
    pub ok: bool,
    pub active: u32,
    pub titre_actif: String,
    /// Les méthodes essayées, dans l'ordre.
    pub essais: Vec<String>,
}

/// Toutes les fenêtres clientes.
pub fn lister(display: Option<&str>) -> Result<Liste, String> {
    Ok(lister_sur(&ouvrir(display)?))
}

/// Donne le focus à `wid` et le VÉRIFIE (`ecran.py:activer_fenetre` : trois méthodes, chacune relue par
/// `x11::activer_et_confirmer`) :
/// 1. `_NET_ACTIVE_WINDOW` (source « pager », toujours honorée par mutter) ;
/// 2. bascule sur le bureau de la fenêtre (`_NET_CURRENT_DESKTOP`, comme `wmctrl -a`), puis de nouveau 1 ;
/// 3. la fenêtre amenée sur le bureau courant (`_NET_WM_DESKTOP`, comme `wmctrl -R`), puis de nouveau 1 —
///    seulement si `deplacer` le permet : une fenêtre de l'utilisateur n'est JAMAIS déplacée (01-conception § 2 ter).
pub fn activer(display: Option<&str>, wid: u32, deplacer: bool) -> Result<Activation, String> {
    let x = ouvrir(display)?;
    let confirmer = |x: &ConnexionX| {
        x11::activer_et_confirmer(x, wid, Instant::now() + Duration::from_millis(1000)).is_ok()
    };
    let mut essais = vec!["_NET_ACTIVE_WINDOW".to_string()];
    let mut ok = confirmer(&x);
    if !ok {
        let bureau = x11::bureau_de(&x, wid).ok().flatten();
        let courant = x11::bureaux(&x).ok().and_then(|b| b.0);
        if let (Some(b), Some(c)) = (bureau, courant) {
            if b != c && b != u32::MAX {
                let _ = x11::aller_au_bureau(&x, b);
                essais.push(format!("bureau {b} puis _NET_ACTIVE_WINDOW"));
                ok = confirmer(&x);
            }
        }
    }
    if !ok && deplacer {
        if let Some(c) = x11::bureaux(&x).ok().and_then(|b| b.0) {
            let _ = x11::deplacer_vers_bureau(&x, wid, c);
            essais.push("fenêtre amenée sur le bureau courant puis _NET_ACTIVE_WINDOW".to_string());
            ok = confirmer(&x);
        }
    }
    let active = x11::fenetre_active(&x)?;
    let titre_actif = if active == 0 {
        String::new()
    } else {
        x11::titre_complet(&x, active)
    };
    Ok(Activation {
        ok: ok && active == wid,
        active,
        titre_actif,
        essais,
    })
}

/// Agrandit une fenêtre (`x11::agrandir`) ; rend vrai si l'état relu le dit.
pub fn agrandir(display: Option<&str>, wid: u32) -> Result<bool, String> {
    let x = ouvrir(display)?;
    Ok(x11::agrandir(&x, wid).is_ok())
}

/// La position du pointeur, lue à l'instant sur le serveur X (pas le relevé du modèle, en retard de 250 ms).
pub fn pointeur(display: Option<&str>) -> Result<(i32, i32), String> {
    ouvrir(display)?.pointeur()
}

/// Le texte de la sélection PRIMAIRE (ce qui est surligné), comme `xclip -o -selection primary` ; `None` s'il n'y a
/// pas de sélection.
pub fn selection_primaire(display: Option<&str>, delai: Duration) -> Result<Option<String>, String> {
    selection(display, "PRIMARY", delai)
}

/// Le texte d'une sélection X11 (`PRIMARY` : ce qui est surligné ; `CLIPBOARD` : le presse-papiers) ; `None` si
/// personne ne la détient. Une grande sélection en plusieurs morceaux (INCR) est refusée plutôt que tronquée.
pub fn selection(
    display: Option<&str>,
    nom: &'static str,
    delai: Duration,
) -> Result<Option<String>, String> {
    let x = ouvrir(display)?;
    let quelle = x.atome(nom)?;
    let utf8 = x.atome("UTF8_STRING")?;
    let propriete = x.atome("ECRAN_SELECTION")?;
    let incr = x.atome("INCR")?;
    let conn = x.conn();
    let w = conn.generate_id().map_err(err)?;
    conn.create_window(
        0,
        w,
        x.racine,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(err)?;
    let fin = Instant::now() + delai;
    let resultat = (|| {
        conn.convert_selection(w, quelle, utf8, propriete, x11rb::CURRENT_TIME)
            .map_err(err)?;
        conn.flush().map_err(err)?;
        loop {
            match conn.poll_for_event().map_err(err)? {
                Some(Event::SelectionNotify(e)) if e.requestor == w => {
                    if e.property == x11rb::NONE {
                        return Ok(None);
                    }
                    let r = conn
                        .get_property(true, w, propriete, AtomEnum::ANY, 0, u32::MAX)
                        .map_err(err)?
                        .reply()
                        .map_err(err)?;
                    if r.type_ == incr {
                        return Err(
                            "sélection trop grande (transfert en morceaux non pris en charge)"
                                .to_string(),
                        );
                    }
                    return Ok(Some(String::from_utf8_lossy(&r.value).to_string()));
                }
                Some(_) => continue,
                None => {
                    if Instant::now() >= fin {
                        return Err("pas de réponse du propriétaire de la sélection".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    })();
    let _ = conn.destroy_window(w);
    let _ = conn.flush();
    resultat
}

/// Exécute une fonction X11 bloquante dans une tâche à part, bornée par `delai` : au-delà, l'appelant reçoit une
/// erreur (la tâche finit seule, sans retenir la réponse HTTP).
pub async fn borne<T, F>(delai: Duration, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::time::timeout(delai, tokio::task::spawn_blocking(f)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("tâche X11 interrompue ({e})")),
        Err(_) => Err(format!("X11 sans réponse en {:.1} s", delai.as_secs_f64())),
    }
}

/// Le choix d'une fenêtre par `ecran fenetre MOTIF | 0xID` (`ecran.py:cmd_fenetre`) : id exact > titre exact (sans
/// casse) > titre qui contient le motif ; parmi plusieurs, la plus haute de l'empilement — avec un avertissement.
pub fn choisir<'a>(
    fenetres: &'a [FenetreX],
    pile: &[u32],
    motif: &str,
) -> Result<(&'a FenetreX, Option<String>), String> {
    let m = motif.trim();
    if m.to_lowercase().starts_with("0x") {
        let id = u32::from_str_radix(m[2..].trim(), 16)
            .map_err(|_| format!("id de fenêtre illisible : {m}"))?;
        return fenetres
            .iter()
            .find(|f| f.wid == id)
            .map(|f| (f, None))
            .ok_or_else(|| format!("aucune fenêtre d'id {m} (voir `ecran fenetres`)"));
    }
    let bas = m.to_lowercase();
    let exact: Vec<&FenetreX> = fenetres
        .iter()
        .filter(|f| f.titre.to_lowercase() == bas)
        .collect();
    let contient: Vec<&FenetreX> = fenetres
        .iter()
        .filter(|f| f.titre.to_lowercase().contains(&bas))
        .collect();
    let mut cands = if exact.is_empty() { contient } else { exact };
    match cands.len() {
        0 => Err(format!(
            "aucune fenêtre ne contient « {m} » (voir `ecran fenetres`)"
        )),
        1 => Ok((cands[0], None)),
        n => {
            let rang = |f: &FenetreX| {
                pile.iter()
                    .position(|w| *w == f.wid)
                    .map(|p| p as i64)
                    .unwrap_or(-1)
            };
            cands.sort_by_key(|f| rang(f));
            let liste = cands
                .iter()
                .map(|f| format!("{} « {} »", f.id, f.titre))
                .collect::<Vec<_>>()
                .join(", ");
            let haute = cands[n - 1];
            Ok((
                haute,
                Some(format!(
                    "{n} fenêtres correspondent ({liste}) — la plus haute est activée ; précise un id 0x… si ce n'est pas la bonne"
                )),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(wid: u32, titre: &str) -> FenetreX {
        FenetreX {
            wid,
            id: id_wmctrl(wid),
            titre: titre.into(),
            classe: String::new(),
            active: false,
            dessus: false,
            reduite: false,
            bureau: Some(0),
            normale: true,
        }
    }

    #[test]
    fn id_au_format_de_wmctrl() {
        assert_eq!(id_wmctrl(0x0b60_0003), "0x0b600003");
        assert_eq!(id_wmctrl(0x1), "0x00000001");
    }

    #[test]
    fn choix_comme_l_ancien_outil() {
        let fs = vec![
            f(0x10, "Témoin 95"),
            f(0x20, "Témoin 95 — copie"),
            f(0x30, "Calculatrice"),
        ];
        let pile = vec![0x30, 0x20, 0x10];
        // Titre exact prioritaire sur « contient ».
        let (c, avert) = choisir(&fs, &pile, "témoin 95").expect("exact");
        assert_eq!((c.wid, avert), (0x10, None));
        // Plusieurs « contient » : la plus haute de la pile, avec avertissement.
        let (c, avert) = choisir(&fs, &pile, "Témoin").expect("contient");
        assert_eq!(c.wid, 0x10);
        assert!(avert
            .expect("avertissement")
            .starts_with("2 fenêtres correspondent"));
        // Id exact, en hexadécimal, avec ou sans zéros.
        assert_eq!(choisir(&fs, &pile, "0x00000030").expect("id").0.wid, 0x30);
        assert_eq!(choisir(&fs, &pile, "0x30").expect("id").0.wid, 0x30);
        assert!(choisir(&fs, &pile, "0x99").is_err());
        assert!(choisir(&fs, &pile, "0xZZ").is_err());
        assert!(choisir(&fs, &pile, "Geary")
            .expect_err("absente")
            .contains("aucune fenêtre ne contient « Geary »"));
    }

    #[test]
    fn cadre_et_icones_ecartes() {
        assert!(est_ecartee("Claude pilote l'écran"));
        assert!(est_ecartee("Desktop Icons 1"));
        assert!(!est_ecartee("Témoin 95"));
    }
}
