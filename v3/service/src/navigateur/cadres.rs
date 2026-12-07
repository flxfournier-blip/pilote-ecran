//! Les cadres (iframes) d'une AUTRE ORIGINE, lus et pilotés comme le reste de la page.
//!
//! Deux sortes, relevées au banc le 12/11/2026 (Chrome 154) :
//! - **autre site** (`localhost` dans `127.0.0.1`, un champ de paiement, un formulaire embarqué) : le cadre vit dans
//!   un autre processus ; c'est une cible DevTools à part (`type: iframe`, `parentId`), avec sa propre session
//!   ([`crate::devtools::Page::parent`]). Ses coordonnées sont celles de SA zone d'affichage ;
//! - **même site, autre origine** (autre port, autre sous-domaine) : même processus et même session que la page, mais
//!   son document est fermé au JavaScript de la page (`contentDocument` nul). On y entre par un monde isolé du cadre
//!   (`Page.createIsolatedWorld`), et `DOM.resolveNode` rend ses nœuds dans SON contexte.
//!
//! Dans les deux cas un clic part de l'onglet (`Input.dispatchMouseEvent` en coordonnées de la page de premier
//! niveau) : il faut donc le décalage du cadre, et la PREUVE qu'au point visé rien ne recouvre le cadre dans les
//! documents qui l'embarquent ([`point_au_sommet`]). Idée reprise (pas de code) : le contrôle de cible « cadre par
//! cadre » de Playwright (Apache-2.0), voir `NOTICE.md`.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::devtools::{Devtools, EchecCdp, Page};

/// La boîte de contenu d'un élément `<iframe>` dans la zone d'affichage de la session qui l'embarque (pixels CSS).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoiteCadre {
    pub x: f64,
    pub y: f64,
    pub l: f64,
    pub h: f64,
    /// `backendNodeId` de l'élément `<iframe>`.
    pub noeud: i64,
}

/// Un cadre du même processus que sa page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CadreLocal {
    pub id: String,
    pub loader: String,
    pub origine: String,
    /// L'origine du document qui l'embarque.
    pub origine_parent: String,
    pub url: String,
    /// Le cadre « de tête » : le plus proche cadre d'une autre origine en remontant (lui-même s'il l'est), vide pour
    /// le document principal. C'est le document depuis lequel le JavaScript atteint ce cadre, donc celui dont
    /// l'identité entre dans la clé de ses nœuds (une seule clé par nœud, qu'il soit lu ou cherché).
    pub tete: String,
}

impl CadreLocal {
    /// Fermé au JavaScript du document qui l'embarque (autre origine) ?
    pub fn etranger(&self) -> bool {
        self.origine != self.origine_parent
    }
}

/// Tous les cadres locaux d'un `Page.getFrameTree` (sans le cadre racine), dans l'ordre du document.
pub fn cadres_locaux(arbre: &Value) -> Vec<CadreLocal> {
    fn descendre(noeud: &Value, origine_parent: &str, tete_parent: &str, out: &mut Vec<CadreLocal>, niveau: u8) {
        if niveau > 8 {
            return;
        }
        for enfant in noeud["childFrames"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let f = &enfant["frame"];
            let s = |k: &str| f[k].as_str().unwrap_or("").to_string();
            let mut c = CadreLocal {
                id: s("id"),
                loader: s("loaderId"),
                origine: s("securityOrigin"),
                origine_parent: origine_parent.to_string(),
                url: s("url"),
                tete: tete_parent.to_string(),
            };
            if c.etranger() {
                c.tete = c.id.clone();
            }
            let (origine, tete) = (c.origine.clone(), c.tete.clone());
            if !c.id.is_empty() && !c.loader.is_empty() {
                out.push(c);
            }
            descendre(enfant, &origine, &tete, out, niveau + 1);
        }
    }
    let mut out = vec![];
    descendre(
        arbre,
        arbre["frame"]["securityOrigin"].as_str().unwrap_or(""),
        "",
        &mut out,
        0,
    );
    out
}

/// Le `loaderId` du cadre `frame` dans un `Page.getFrameTree` (racine comprise).
pub fn loader_du_cadre(arbre: &Value, frame: &str) -> Option<String> {
    if arbre["frame"]["id"].as_str() == Some(frame) {
        return arbre["frame"]["loaderId"].as_str().map(String::from);
    }
    cadres_locaux(arbre)
        .into_iter()
        .find(|c| c.id == frame)
        .map(|c| c.loader)
}

/// Le coin haut-gauche et la taille d'un quadrilatère DevTools `[x1, y1, x2, y2, x3, y3, x4, y4]`.
pub fn boite_du_quad(q: &Value) -> Option<(f64, f64, f64, f64)> {
    let v: Vec<f64> = q.as_array()?.iter().filter_map(|x| x.as_f64()).collect();
    if v.len() != 8 {
        return None;
    }
    let xs = [v[0], v[2], v[4], v[6]];
    let ys = [v[1], v[3], v[5], v[7]];
    let (x0, x1) = (xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max));
    let (y0, y1) = (ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max));
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// La boîte de contenu du cadre `frame` (identifiant de cadre, ou de cible pour un cadre hors processus) dans la
/// zone d'affichage de la session `page` qui l'embarque.
pub async fn boite_du_cadre(page: &Page, frame: &str, echeance: Instant) -> Result<BoiteCadre, EchecCdp> {
    let o = page
        .appeler_suivi("DOM.getFrameOwner", json!({"frameId": frame}), echeance)
        .await?;
    let Some(noeud) = o["backendNodeId"].as_i64() else {
        return Err(EchecCdp::Refuse("cadre sans élément propriétaire".into()));
    };
    let m = page
        .appeler_suivi("DOM.getBoxModel", json!({"backendNodeId": noeud}), echeance)
        .await?;
    let Some((x, y, l, h)) = boite_du_quad(&m["model"]["content"]) else {
        return Err(EchecCdp::Refuse("cadre sans boîte (caché)".into()));
    };
    if l < 1.0 || h < 1.0 {
        return Err(EchecCdp::Refuse("cadre de taille nulle".into()));
    }
    Ok(BoiteCadre { x, y, l, h, noeud })
}

/// L'identité du document d'un cadre LOCAL de la session `page` : (loader, racine DOM).
pub async fn identite_du_cadre(page: &Page, frame: &str, echeance: Instant) -> Result<(String, i64), EchecCdp> {
    let arbre = page.appeler_suivi("Page.getFrameTree", json!({}), echeance).await?;
    let Some(loader) = loader_du_cadre(&arbre["frameTree"], frame) else {
        return Err(EchecCdp::Refuse("cadre disparu de la page".into()));
    };
    let o = page
        .appeler_suivi("DOM.getFrameOwner", json!({"frameId": frame}), echeance)
        .await?;
    let Some(proprietaire) = o["backendNodeId"].as_i64() else {
        return Err(EchecCdp::Refuse("cadre sans élément propriétaire".into()));
    };
    let d = page
        .appeler_suivi(
            "DOM.describeNode",
            json!({"backendNodeId": proprietaire, "depth": 0, "pierce": true}),
            echeance,
        )
        .await?;
    match d["node"]["contentDocument"]["backendNodeId"].as_i64() {
        Some(racine) => Ok((loader, racine)),
        None => Err(EchecCdp::Refuse("document du cadre illisible".into())),
    }
}

/// Un contexte d'exécution À NOUS dans un cadre local fermé au JavaScript de la page (monde isolé : même DOM, aucune
/// variable de la page, rien n'y est laissé).
pub async fn contexte_du_cadre(page: &Page, frame: &str, echeance: Instant) -> Result<i64, EchecCdp> {
    let r = page
        .appeler_suivi(
            "Page.createIsolatedWorld",
            json!({"frameId": frame, "worldName": "ecran", "grantUniveralAccess": false}),
            echeance,
        )
        .await?;
    r["executionContextId"]
        .as_i64()
        .ok_or_else(|| EchecCdp::Refuse("pas de contexte pour ce cadre".into()))
}

/// Le nœud le plus profond au point (pixels CSS de la zone d'affichage de la session).
async fn noeud_au_point(page: &Page, x: f64, y: f64, echeance: Instant) -> Result<i64, EchecCdp> {
    let r = page
        .appeler_suivi(
            "DOM.getNodeForLocation",
            json!({"x": x.round() as i64, "y": y.round() as i64, "includeUserAgentShadowDOM": false,
                   "ignorePointerEventsNone": true}),
            echeance,
        )
        .await?;
    r["backendNodeId"]
        .as_i64()
        .ok_or_else(|| EchecCdp::Refuse("aucun nœud à ce point".into()))
}

/// `function(h) → bool` sur le nœud visé : le nœud touché `h` est-il lui, en lui, ou dans l'un de ses libellés ?
const TOUCHE_LE_NOEUD: &str = "function(h) { const e = this.nodeType === 1 ? this : this.parentElement; \
    const dans = (n, x) => { for (let a = x; a; a = a.parentNode || a.host) { if (a === n) return true; } return false; }; \
    if (!e || !h) return false; if (dans(e, h)) return true; \
    if (e.labels) { for (const l of e.labels) if (dans(l, h)) return true; } \
    return false; }";

/// `function() → élément` : l'élément du nœud (lui-même, ou le parent d'un nœud texte).
const ELEMENT: &str = "function() { return this.nodeType === 1 ? this : this.parentElement; }";

/// Le point de clic d'un nœud d'un cadre d'une autre origine, ramené dans la page de premier niveau.
///
/// Entrée : la session du nœud (`page`), son objet distant, le point `(x, y)` prouvé à lui dans la zone d'affichage
/// de SON document de tête (le plus haut document de même origine : ce que le JavaScript du cadre peut vérifier),
/// et `r0`, le coin haut-gauche de son élément dans ce même repère.
///
/// Ce qui est fait, chaque étape bornée par l'échéance, AUCUNE n'envoyant d'entrée :
/// 1. décalage du document de tête dans la zone d'affichage de la session : boîte DevTools de l'élément
///    (`DOM.getContentQuads`) moins `r0` ;
/// 2. preuve dans la session : le nœud le plus profond au point (`DOM.getNodeForLocation`) est le nœud visé ou l'un
///    de ses descendants (rien, dans un document qui embarque le cadre, ne le recouvre) ;
/// 3. pour chaque session parente (cadre hors processus) : boîte de contenu de l'`<iframe>`, puis preuve que le
///    nœud au point EST cet `<iframe>` (pas un voile posé dessus).
///
/// Rend le point dans l'onglet, l'onglet, et la phrase de preuve. `Err` : la raison (rien n'est parti).
pub async fn point_au_sommet(
    devtools: &Devtools,
    page: &Arc<Page>,
    objet: &str,
    point: (f64, f64),
    r0: Option<(f64, f64)>,
    echeance: Instant,
) -> Result<(f64, f64, Arc<Page>, String), String> {
    let texte = |e: EchecCdp| e.to_string();
    // 1. Le décalage local.
    let (mut x, mut y) = point;
    let mut decal = (0.0, 0.0);
    if let Some((rx, ry)) = r0 {
        let el = page
            .appeler_suivi(
                "Runtime.callFunctionOn",
                json!({"objectId": objet, "functionDeclaration": ELEMENT, "returnByValue": false, "silent": true}),
                echeance,
            )
            .await
            .map_err(texte)?;
        let Some(oid) = el["result"]["objectId"].as_str() else {
            return Err("élément du nœud illisible".into());
        };
        let q = page
            .appeler_suivi("DOM.getContentQuads", json!({"objectId": oid}), echeance)
            .await;
        let _ = page
            .appeler_suivi("Runtime.releaseObject", json!({"objectId": oid}), echeance)
            .await;
        let q = q.map_err(texte)?;
        let Some((qx, qy, _, _)) = q["quads"].get(0).and_then(boite_du_quad) else {
            return Err("boîte du nœud illisible dans la page".into());
        };
        decal = (qx - rx, qy - ry);
        x += decal.0;
        y += decal.1;
    }
    // 2. Dans la session du nœud : rien ne le recouvre dans les documents qui embarquent son cadre.
    let touche = noeud_au_point(page, x, y, echeance).await.map_err(texte)?;
    let h = page
        .appeler_suivi("DOM.resolveNode", json!({"backendNodeId": touche}), echeance)
        .await
        .map_err(texte)?;
    let Some(hid) = h["object"]["objectId"].as_str() else {
        return Err("nœud touché illisible".into());
    };
    let r = page
        .appeler_suivi(
            "Runtime.callFunctionOn",
            json!({"objectId": objet, "functionDeclaration": TOUCHE_LE_NOEUD, "arguments": [{"objectId": hid}],
                   "returnByValue": true, "silent": true}),
            echeance,
        )
        .await;
    let _ = page
        .appeler_suivi("Runtime.releaseObject", json!({"objectId": hid}), echeance)
        .await;
    // Deux mondes différents (nœud du monde principal, nœud touché d'un autre cadre) ne se comparent pas : faux.
    if r.map_err(texte)?["result"]["value"] != json!(true) {
        return Err("recouvert dans un document qui embarque le cadre".into());
    }
    // 3. Les sessions parentes (cadres hors processus), jusqu'à l'onglet.
    let mut courant = page.clone();
    let mut niveaux = 0;
    while courant.parent.is_some() {
        let Some(parent) = devtools.parent_de(&courant).await else {
            return Err("la page qui embarque ce cadre n'est plus suivie".into());
        };
        let b = boite_du_cadre(&parent, &courant.id, echeance).await.map_err(texte)?;
        if x < 0.0 || y < 0.0 || x >= b.l || y >= b.h {
            return Err("point hors de la partie affichée du cadre".into());
        }
        x += b.x;
        y += b.y;
        decal = (decal.0 + b.x, decal.1 + b.y);
        let touche = noeud_au_point(&parent, x, y, echeance).await.map_err(texte)?;
        if touche != b.noeud {
            return Err("le cadre est recouvert dans la page qui l'embarque".into());
        }
        courant = parent;
        niveaux += 1;
        if niveaux > 6 {
            return Err("cadres emboîtés trop profonds".into());
        }
    }
    Ok((
        x,
        y,
        courant,
        format!(
            "cadre d'une autre origine : décalage ({:.0}, {:.0}) dans l'onglet, {} — le nœud au point est bien la cible, \
             aucun voile sur le cadre (DOM.getNodeForLocation)",
            decal.0,
            decal.1,
            if niveaux == 0 {
                "même processus".to_string()
            } else {
                format!("{niveaux} cadre(s) hors processus")
            }
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'arbre relevé au banc le 12/11 : la page hôte (127.0.0.1:45489) embarque un cadre du même site sur un autre
    /// port (même processus, autre origine) ; le cadre `localhost` (autre site) n'y figure PAS : c'est une cible.
    fn arbre() -> Value {
        json!({"frame": {"id": "PAGE", "loaderId": "L0", "url": "http://127.0.0.1:45489/cadres.html",
                          "securityOrigin": "http://127.0.0.1:45489"},
               "childFrames": [
                 {"frame": {"id": "F1", "parentId": "PAGE", "loaderId": "L1",
                            "url": "http://127.0.0.1:40311/cadre.html?nom=port", "securityOrigin": "http://127.0.0.1:40311"},
                  "childFrames": [
                    {"frame": {"id": "F2", "parentId": "F1", "loaderId": "L2", "url": "http://127.0.0.1:40311/x.html",
                               "securityOrigin": "http://127.0.0.1:40311"}}]},
                 {"frame": {"id": "F3", "parentId": "PAGE", "loaderId": "L3", "url": "http://127.0.0.1:45489/meme.html",
                            "securityOrigin": "http://127.0.0.1:45489"}}]})
    }

    #[test]
    fn cadres_locaux_et_leur_origine() {
        let c = cadres_locaux(&arbre());
        assert_eq!(c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["F1", "F2", "F3"]);
        assert!(c[0].etranger(), "autre port : fermé au JavaScript de la page");
        assert!(!c[1].etranger(), "même origine que le cadre qui l'embarque : lu avec lui");
        assert!(!c[2].etranger(), "même origine que la page");
        // Le cadre de tête : celui dont l'identité entre dans la clé des nœuds (une seule clé par nœud).
        assert_eq!(c[0].tete, "F1", "un cadre d'une autre origine est sa propre tête");
        assert_eq!(c[1].tete, "F1", "atteint depuis F1 par le JavaScript : clés de F1");
        assert_eq!(c[2].tete, "", "atteint depuis la page : clés de la page");
        assert_eq!(loader_du_cadre(&arbre(), "PAGE").as_deref(), Some("L0"));
        assert_eq!(loader_du_cadre(&arbre(), "F2").as_deref(), Some("L2"));
        assert_eq!(loader_du_cadre(&arbre(), "ABSENT"), None);
        assert!(cadres_locaux(&json!({"frame": {"id": "P"}})).is_empty());
    }

    #[test]
    fn boite_d_un_quad() {
        // La boîte de contenu du cadre « autre site » relevée au banc (bordure de 3 px déjà retirée).
        let q = json!([31, 116.875, 551, 116.875, 551, 306.875, 31, 306.875]);
        assert_eq!(boite_du_quad(&q), Some((31.0, 116.875, 520.0, 190.0)));
        assert_eq!(boite_du_quad(&json!([1, 2, 3])), None);
        assert_eq!(boite_du_quad(&json!(null)), None);
    }
}
