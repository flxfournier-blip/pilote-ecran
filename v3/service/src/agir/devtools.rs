//! Barreaux DevTools : P1 (trouver dans la page d'un Chrome à port de débogage) et A2 (agir par CDP).
//!
//! PROPRIÉTAIRE : module « devtools » (avec `../devtools.rs`). Voir `docs/INTERFACES.md` § 4.2.
//!
//! **P1 — trouver** (`@"texte"`) : la page de la fenêtre active (ou des fenêtres de la `zone`), document principal ET
//! cadres de même origine (`iframe.contentDocument`, racines fantômes ouvertes comprises). Un élément répond par son
//! nom accessible approché (aria-label, aria-labelledby, `<label for>` ou libellé englobant, placeholder, title, alt,
//! valeur d'un bouton `input`, texte d'un bouton ou d'un lien) ou par son texte visible ; un texte dans un bouton, un
//! lien ou un libellé désigne le contrôle. Égalité après normalisation (casse, accents, espaces, « : » final) avant
//! inclusion par mots ; un contrôle avant un texte inerte ; seulement ce qui est visible. Clés
//! `devtools|port|page|connexion|frame|loader|racineDOM|backendNodeId` (même forme que le modèle : un `eN` et un
//! `@"texte"` sur le même nœud ont la même clé), boîtes en pixels ÉCRAN, fenêtre et application remplies (garde
//! « fenêtres de l'utilisateur »).
//!
//! **A2 — faire** : la clé redonne la page (port déclaré, même identifiant, MÊME connexion), le document (même frame,
//! même loader, même racine) et le nœud (`DOM.resolveNode`). Tout écart AVANT un envoi = `non_envoye`.
//! - cliquer (simple, double, triple, droit, milieu), survoler : `Input.dispatchMouseEvent` au point du nœud, après
//!   `DOM.scrollIntoViewIfNeeded` si besoin et une PREUVE que le point appartient au nœud (`elementFromPoint` en
//!   descendant dans les cadres et les racines fantômes). Recouvert = `non_envoye` avec le nom de ce qui recouvre ;
//!   JAMAIS de clic JavaScript à travers un voile ;
//! - remplir, vider, taper : focus (`DOM.focus`, focus relu), sélection du contenu, `Input.insertText` ; pour les
//!   champs que l'insertion ne sait pas écrire (date, heure, couleur, curseur) : valeur + événements `input`/`change`.
//!   Puis relecture de la valeur (égalité stricte, tolérances de la carte 04 L123), par la LONGUEUR seulement pour un
//!   secret ou un mot de passe : aucune valeur ne revient de la page ;
//! - cocher, décocher : idempotents (état relu avant : `deja_fait`), une radio ne se décoche pas ;
//! - choisir : `<select>` natif (option par libellé, événements `input`/`change`) ; liste maison (dérouler par un vrai
//!   clic, puis cliquer l'option) ;
//! - régler : curseur et compteur natifs (valeur + événements), curseur ARIA aux flèches ;
//! - défiler (molette au point du nœud), montrer (`DOM.scrollIntoViewIfNeeded`), touche (`Input.dispatchKeyEvent`
//!   après focus du nœud, STOP relu entre deux combinaisons), lire.
//!
//! **Vérifier** : sonde avant/après sur le nœud (valeur par empreinte et longueur, coché, sélection, déplié, adresse),
//! modifications du DOM (si la page était calme avant), navigation, nouvel onglet (`Page.windowOpen`) et boîte de
//! dialogue JavaScript (`Page.javascriptDialogOpening`) : rapportée dans `apparus`, jamais acceptée ni refusée.
//! Un geste à état absolu relu inchangé ne conclut « sans effet » qu'après `verifier::STABILITE` et
//! `verifier::LECTURES_EGALES` lectures égales.
//!
//! Chaque appel CDP part par `Page::appeler_suivi` (borné par l'échéance, et qui dit si la commande est partie).
//! Navigateurs du poste (9222-9229) : jamais en essai (`milieu.rs`), et une clé d'un port non scruté ne trouve aucune
//! page. À qui est un navigateur se juge sur sa provenance, par les gardes (`navigateur::registre`).
//!
//! **Cadres d'une autre origine** (module « navigateur », 12/11/2026) : P1 cherche aussi dans les cadres fermés au
//! JavaScript de la page — ceux du même processus par un monde isolé du cadre, ceux d'un autre site par leur propre
//! session (`navigateur::cadres`). A2 y agit comme ailleurs : la clé dit la session et le document du nœud, le point
//! est prouvé dans le cadre puis ramené dans l'onglet avec la preuve que rien ne recouvre le cadre, et les entrées
//! souris partent de l'onglet (`Ctx::sommet`).
//!
//! Le JavaScript est exécuté dans le monde principal de la page, comme les lectures existantes de `../devtools.rs`
//! (`Runtime.callFunctionOn`, `userGesture` faux) : aucune variable globale, aucun attribut posé, objets libérés par
//! groupe. Idées reprises (pas de code) : l'ordre mouseMoved/mousePressed/mouseReleased avec `clickCount` croissant et
//! la sélection + `Input.insertText` sont ceux de Puppeteer et Playwright (Apache-2.0) ; voir `NOTICE.md`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ecran_commun::{
    Apparu, Barreau, Bouton, Cible, Code, Effet, Geste, ModeRemplir, Options, Preuve, Saisie, Sens,
};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::gardes::Dossiers;
use super::verifier::{LECTURES_EGALES, PAS, STABILITE};
use super::{Agir, Boite, Candidat, Fut, Percevoir, Ressources, Tentative, Trouvaille};
use crate::devtools::{EchecCdp, Page};

/// Plus de candidats que ça : la liste rendue est tronquée (l'agent précise avec `--zone` ou `--n`).
const MAX_CANDIDATS: usize = 40;
/// Délai CDP court pour ce qui suit un geste (libérer des objets) : jamais au-delà de l'échéance.
const NETTOYAGE: Duration = Duration::from_millis(400);
/// Combien de temps on guette l'effet d'un clic au plus (ensuite : « envoyé, non vérifié »).
const GUET_CLIC: Duration = Duration::from_millis(800);
/// Fenêtre de calme mesurée avant un clic : des modifications du DOM n'y prouvent rien si la page bouge déjà seule.
const CALME: Duration = Duration::from_millis(120);
/// Temps propre de P1 au plus (le reste de l'échéance est pour les barreaux suivants).
const P1_MAX: Duration = Duration::from_secs(5);
/// Pixels CSS par cran de molette.
const PIXELS_PAR_CRAN: f64 = 100.0;

static GROUPES: AtomicU64 = AtomicU64::new(0);

pub struct BarreauDevtools {
    /// Les sessions DevTools du service (pages suivies, `Page::appeler_suivi`).
    pub devtools: Arc<crate::devtools::Devtools>,
    pub partage: crate::Partage,
    /// Pour relire STOP entre deux touches d'une suite (`None` dans les tests sans milieu).
    dossiers: Option<Dossiers>,
}

impl BarreauDevtools {
    pub fn nouveau(r: &Ressources) -> Self {
        BarreauDevtools {
            devtools: r.devtools.clone(),
            partage: r.partage.clone(),
            dossiers: Some(r.milieu.dossiers.clone()),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// La clé d'un nœud de page.

/// `devtools|port|page|connexion|frame|loader|racineDOM|backendNodeId` (même forme que `devtools.rs::lire_page`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cle {
    pub port: u16,
    pub page: String,
    pub connexion: String,
    pub frame: String,
    pub loader: String,
    pub racine: i64,
    pub noeud: i64,
}

impl Cle {
    pub fn lire(s: &str) -> Option<Cle> {
        let m: Vec<&str> = s.split('|').collect();
        if m.len() != 8 || m[0] != "devtools" || m[2..6].iter().any(|x| x.is_empty()) {
            return None;
        }
        Some(Cle {
            port: m[1].parse().ok()?,
            page: m[2].to_string(),
            connexion: m[3].to_string(),
            frame: m[4].to_string(),
            loader: m[5].to_string(),
            racine: m[6].parse().ok()?,
            noeud: m[7].parse().ok()?,
        })
    }

    pub fn ecrire(&self) -> String {
        format!(
            "devtools|{}|{}|{}|{}|{}|{}|{}",
            self.port, self.page, self.connexion, self.frame, self.loader, self.racine, self.noeud
        )
    }
}

/// L'identité du document principal d'une page : frame, chargement, racine DOM.
async fn identite_document(
    page: &Page,
    echeance: Instant,
) -> Result<(String, String, i64), EchecCdp> {
    let f = page
        .appeler_suivi("Page.getFrameTree", json!({}), echeance)
        .await?;
    let fr = &f["frameTree"]["frame"];
    let (frame, loader) = (
        fr["id"].as_str().unwrap_or("").to_string(),
        fr["loaderId"].as_str().unwrap_or("").to_string(),
    );
    let d = page
        .appeler_suivi("DOM.getDocument", json!({"depth": 0}), echeance)
        .await?;
    let racine = d["root"]["backendNodeId"].as_i64().unwrap_or(0);
    if frame.is_empty() || loader.is_empty() || racine == 0 {
        return Err(EchecCdp::Refuse(
            "document sans identifiant de chargement".into(),
        ));
    }
    Ok((frame, loader, racine))
}

// ---------------------------------------------------------------------------------------------------------------
// Le JavaScript exécuté dans la page. `BIB` : les outils communs, inclus dans chaque fonction (rien n'est laissé dans
// la page). Tout ce qui revient au service est un descriptif, une longueur ou une empreinte : jamais une valeur saisie.

const BIB: &str = r###"
const N = s => String(s == null ? '' : s).normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase()
  .replace(/[\u2018\u2019\u02bc`]/g, "'").replace(/\s+/g, ' ').trim().replace(/[\s:*]+$/, '').trim();
const longueur = s => [...String(s == null ? '' : s)].length;
const elemDe = n => !n ? null : (n.nodeType === 1 ? n : n.parentElement);
const styleDe = e => e.ownerDocument.defaultView.getComputedStyle(e);
const hote = a => { const r = a.getRootNode && a.getRootNode(); return r && r.host ? r.host : null; };
const cadresDe = w => { const l = []; try { for (let v = w; v && v !== v.top; v = v.parent) { const f = v.frameElement; if (!f) break; l.push(f); } } catch (z) {} return l; };
const sommetDe = w => { let v = w; try { while (v !== v.top && v.frameElement) v = v.parent; } catch (z) {} return v; };
const decalage = w => { const cs = cadresDe(w); if (cs === null) return null; let x = 0, y = 0;
  for (const f of cs) { const r = f.getBoundingClientRect(), s = styleDe(f); x += r.left + f.clientLeft + (parseFloat(s.paddingLeft) || 0); y += r.top + f.clientTop + (parseFloat(s.paddingTop) || 0); }
  return [x, y]; };
const rectsDe = n => { if (n.nodeType === 1) return Array.from(n.getClientRects()); const r = n.ownerDocument.createRange(); r.selectNodeContents(n); return Array.from(r.getClientRects()); };
const visible = n => { const e = elemDe(n); if (!e || !e.isConnected) return false; const s = styleDe(e);
  if (s.visibility === 'hidden' || s.visibility === 'collapse') return false;
  for (let a = e; a; a = a.parentElement || hote(a)) { if (Number(styleDe(a).opacity) === 0) return false; }
  const cs = cadresDe(e.ownerDocument.defaultView); if (cs) { for (const f of cs) if (!visible(f)) return false; }
  return rectsDe(n).some(r => r.width > 0 && r.height > 0); };
const inactif = n => { const e = elemDe(n); return !!e && (e.matches(':disabled') || !!e.closest('[inert],[aria-disabled="true"]')); };
const controleDe = e => (e && e.tagName === 'LABEL' && e.control) ? e.control : e;
const decrire = e => { if (!e) return 'rien (hors de la page)'; let s = e.tagName.toLowerCase(); if (e.id) s += '#' + e.id;
  const c = String(e.getAttribute('class') || '').trim().split(/\s+/).filter(Boolean).slice(0, 2); if (c.length) s += '.' + c.join('.');
  const t = String(e.getAttribute('aria-label') || e.getAttribute('title') || e.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 50);
  return t ? s + ' « ' + t + ' »' : s; };
const contient = (n, h) => { for (let a = h; a; a = a.parentNode || a.host) { if (a === n) return true; } return false; };
const toucheEn = (T, x, y) => { let d = T.document, ox = 0, oy = 0;
  for (let k = 0; k < 12; k++) { let h = d.elementFromPoint(x - ox, y - oy);
    while (h && h.shadowRoot) { const p = h.shadowRoot.elementFromPoint(x - ox, y - oy); if (!p || p === h) break; h = p; }
    if (h && (h.tagName === 'IFRAME' || h.tagName === 'FRAME')) { let cd = null; try { cd = h.contentDocument; } catch (z) {}
      if (cd) { const r = h.getBoundingClientRect(), s = styleDe(h); ox += r.left + h.clientLeft + (parseFloat(s.paddingLeft) || 0); oy += r.top + h.clientTop + (parseFloat(s.paddingTop) || 0); d = cd; continue; } }
    return h; }
  return null; };
const pointDe = n => { const e = elemDe(n); if (!e || !e.isConnected) return {ok: false, raison: 'nœud détaché du document'};
  const w = e.ownerDocument.defaultView, T = sommetDe(w), d = decalage(w);
  if (!d) return {ok: false, raison: "dans un cadre d'une autre origine"};
  let etr = false; try { etr = T !== T.top; } catch (z) { etr = true; }
  const q0 = e.getClientRects()[0], r0 = q0 ? [q0.left + d[0], q0.top + d[1]] : null;
  if (inactif(e)) return {ok: false, inactif: true, raison: 'inactif (désactivé)'};
  if (!visible(n)) return {ok: false, raison: 'invisible (display, visibility ou opacité nulle)'};
  const W = T.innerWidth, H = T.innerHeight;
  const rs = rectsDe(n).map(r => [Math.max(r.left + d[0], 0), Math.max(r.top + d[1], 0), Math.min(r.right + d[0], W), Math.min(r.bottom + d[1], H)])
    .filter(r => r[2] - r[0] >= 1 && r[3] - r[1] >= 1);
  if (!rs.length) return {ok: false, hors: true, raison: 'hors de la vue'};
  let premier = null;
  for (const [g, h, dr, b] of rs) { const pts = [[(g + dr) / 2, (h + b) / 2]];
    for (const fx of [0.25, 0.75]) for (const fy of [0.3, 0.7]) pts.push([g + (dr - g) * fx, h + (b - h) * fy]);
    for (const [x, y] of pts) { const hit = toucheEn(T, x, y); if (hit && contient(e, hit)) return {ok: true, x, y, centre: premier === null, etr, r0};
      if (premier === null) premier = decrire(hit); } }
  return {ok: false, recouvert: premier, raison: 'recouvert par ' + premier}; };
const pointClic = n => { const p = pointDe(n); if (p.ok || p.inactif || p.hors) return p; const e = elemDe(n);
  if (e && e.labels) { for (const l of e.labels) { const q = pointDe(l); if (q.ok || q.hors) { q.par_libelle = true; return q; } } } return p; };
const conforme = (v, a, type) => { v = String(v); a = String(a); if (v === a) return true;
  if (type === 'number' || type === 'range') { const x = Number(v), y = Number(a.replace(',', '.')); return v !== '' && Number.isFinite(x) && x === y; }
  if (type === 'date') { const m = a.match(/^(\d{1,2})[\/.-](\d{1,2})[\/.-](\d{4})$/); if (m) return v === m[3] + '-' + m[2].padStart(2, '0') + '-' + m[1].padStart(2, '0'); }
  if (type === 'time') return v.replace(/:00$/, '') === a.replace(/:00$/, '');
  if (type === 'color') return v.toLowerCase() === a.toLowerCase();
  return false; };
const motDePasse = e => !!e && e.tagName === 'INPUT' && e.type === 'password';
const empreinte = s => { s = String(s); let x = 2166136261; for (let i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619) >>> 0; } return x; };
const valeurDe = e => { if (!e) return null; if (typeof e.value === 'string' && e.tagName !== 'BUTTON' && e.tagName !== 'LI' && e.tagName !== 'OPTION') return e.value;
  if (e.isContentEditable) return String(e.innerText || '').replace(/\n$/, ''); return null; };
const ROLES = {button: 'bouton', link: 'lien', checkbox: 'case', radio: 'radio', switch: 'interrupteur', tab: 'onglet', menuitem: 'menu',
  menuitemcheckbox: 'menu', menuitemradio: 'menu', option: 'élément', combobox: 'liste', listbox: 'liste', slider: 'curseur',
  spinbutton: 'compteur', textbox: 'champ', searchbox: 'champ', treeitem: 'élément', heading: 'titre', status: 'barre-état', dialog: 'dialogue', alert: 'alerte'};
const roleDe = e => { const r = (e.getAttribute('role') || '').toLowerCase(); if (ROLES[r]) return ROLES[r]; const t = e.tagName;
  if (t === 'A') return 'lien'; if (t === 'BUTTON' || t === 'SUMMARY') return 'bouton'; if (t === 'SELECT') return 'liste';
  if (t === 'TEXTAREA') return 'champ'; if (t === 'LABEL') return 'libellé';
  if (t === 'INPUT') return ({checkbox: 'case', radio: 'radio', range: 'curseur', number: 'compteur', button: 'bouton', submit: 'bouton', reset: 'bouton', image: 'bouton', file: 'fichier'})[e.type] || 'champ';
  if (e.isContentEditable) return 'champ'; if (/^H[1-6]$/.test(t)) return 'titre'; if (t === 'IMG') return 'image'; return 'texte'; };
const etatsDe = e => { const s = [], c = controleDe(e); if (inactif(c)) s.push('inactif');
  if (c.checked === true || c.getAttribute('aria-checked') === 'true') s.push('coché'); if (c.readOnly) s.push('lecture seule');
  if (c.required) s.push('requis'); const x = c.getAttribute('aria-expanded'); if (x === 'true') s.push('déplié'); else if (x === 'false') s.push('replié');
  if (c.ownerDocument.activeElement === c) s.push('focus'); return s; };
const sansControles = l => { const c = l.cloneNode(true); for (const x of c.querySelectorAll('input,select,textarea,button,option')) x.remove(); return c.textContent || ''; };
const contexteDe = e => { const l = [], cs = cadresDe(e.ownerDocument.defaultView);
  if (cs && cs.length) { const f = cs[0]; l.push('cadre « ' + String(f.title || f.name || f.id || 'sans nom').slice(0, 40) + ' »'); }
  const fs = e.closest('fieldset'), lg = fs && fs.querySelector('legend'); if (lg && lg.innerText.trim()) l.push(lg.innerText.trim().slice(0, 40));
  const ligne = e.closest('tr,li,[role=row],[role=listitem]');
  if (ligne && ligne !== e) { const t = String(ligne.innerText || '').replace(String(e.innerText || ''), '').replace(/\s+/g, ' ').trim().slice(0, 40); if (t) l.push('ligne « ' + t + ' »'); }
  const z = e.closest('dialog,[role=dialog],form[aria-label],section[aria-label],nav,[aria-label]:not(button):not(a):not(input)');
  if (z && z !== e) { const n = z.getAttribute('aria-label'); if (n) l.push(String(n).trim().slice(0, 40)); }
  return l.join(' — '); };
const INTER = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable=""],[contenteditable="true"],[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=menuitemcheckbox],[role=menuitemradio],[role=option],[role=combobox],[role=slider],[role=spinbutton],[role=textbox],[role=searchbox],[role=treeitem]';
"###;

/// Le repère d'une page à l'écran : `(geometrie) → [ox, oy, dpr]` (même calcul que `CHERCHER`).
const REPERE: &str = r###"(geo) => { const T = window, dpr = T.devicePixelRatio || 1, dl = T.outerWidth - T.innerWidth, dh = T.outerHeight - T.innerHeight;
  const ox = geo ? geo[0] + geo[2] + Math.floor((dl - geo[2] - geo[3]) / 2) : T.screenX + Math.floor(dl / 2);
  const oy = geo ? geo[1] + geo[4] + (dh - geo[4] - geo[5]) : T.screenY + dh; return [ox, oy, dpr]; }"###;

/// P1 : chercher un libellé dans un document et ses cadres de même origine. Évaluée dans la page (ou dans un cadre
/// d'une autre origine, avec `abs` = pixels écran du coin de SA zone d'affichage) :
/// `(motif, geometrie, abs) → {infos: JSON, els: [éléments], etrangers, docs}`.
const CHERCHER: &str = r###"(m0, geo, abs) => {
  const m = N(m0); if (!m) return {infos: '[]', els: [], etrangers: 0, docs: 0};
  const esc = s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp('(^|[^\\p{L}\\p{N}])' + esc(m) + '($|[^\\p{L}\\p{N}])', 'u');
  const bord = /[^\p{L}\p{N}]/u;
  // Égal : rang 0. Contenu par mots dans un texte court, ou en tête d'une ligne (« résultat : … ») : rang 1.
  const rang = t => { if (!t) return -1; if (t === m) return 0; if (!re.test(t)) return -1;
    if (t.length <= m.length + 40 && t.length <= 4 * m.length + 12) return 1;
    if (t.length <= 240 && t.startsWith(m) && bord.test(t.charAt(m.length))) return 1; return -1; };
  const EXCLUS = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'TITLE', 'OPTION', 'OPTGROUP', 'SELECT', 'TEXTAREA', 'HEAD']);
  const texteDirect = e => { for (const c of e.childNodes) if (c.nodeType === 3 && c.nodeValue.trim()) return true; return false; };
  const textesDe = e => { const t = [], al = e.getAttribute('aria-label'); if (al) t.push(al);
    const lb = e.getAttribute('aria-labelledby');
    if (lb) { const d = e.ownerDocument; const s = lb.split(/\s+/).map(i => d.getElementById(i)).filter(Boolean).map(x => x.innerText || x.textContent || '').join(' '); if (s.trim()) t.push(s); }
    if (e.labels) for (const l of e.labels) t.push(sansControles(l));
    for (const a of ['placeholder', 'title', 'alt']) { const v = e.getAttribute(a); if (v) t.push(v); }
    if (e.tagName === 'INPUT' && ['submit', 'button', 'reset'].includes(e.type) && e.value) t.push(e.value);
    if (!['INPUT', 'SELECT', 'TEXTAREA'].includes(e.tagName) && !e.isContentEditable) t.push(e.innerText || e.textContent || '');
    return t; };
  const docs = []; let etrangers = 0;
  const voirDoc = (d, k) => { docs.push(d); if (k > 6) return;
    for (const f of d.querySelectorAll('iframe,frame')) { let cd = null; try { cd = f.contentDocument; } catch (z) {} if (cd) voirDoc(cd, k + 1); else etrangers++; } };
  voirDoc(document, 0);
  const tous = []; const marcher = r => { for (const e of r.querySelectorAll('*')) { tous.push(e); if (e.shadowRoot) marcher(e.shadowRoot); } };
  for (const d of docs) marcher(d);
  const notes = new Map();
  const noter = (c, r, t) => { const p = notes.get(c); if (!p || r < p.r) notes.set(c, {r, t: String(t).replace(/\s+/g, ' ').trim().slice(0, 120)}); };
  for (const e of tous) {
    if (EXCLUS.has(e.tagName)) continue;
    if (e.matches(INTER) || e.hasAttribute('aria-label')) { for (const t of textesDe(e)) { const r = rang(N(t)); if (r >= 0) noter(e, r, t); } }
    if (texteDirect(e)) { const t = e.tagName === 'LABEL' ? sansControles(e) : (e.innerText || e.textContent || ''); const r = rang(N(t));
      if (r >= 0) { let c = e.closest(INTER);
        if (!c) { const l = e.closest('label'); c = l ? ((l.control && visible(l.control)) ? l.control : l) : e; }
        noter(c, r, t); } }
  }
  let liste = Array.from(notes.entries()).filter(([c]) => visible(c));
  if (!liste.length) return {infos: '[]', els: [], etrangers, docs: docs.length};
  const meilleur = Math.min(...liste.map(([, v]) => v.r)); liste = liste.filter(([, v]) => v.r === meilleur);
  const actif = c => c.matches(INTER) || c.tagName === 'LABEL';
  if (liste.some(([c]) => actif(c))) liste = liste.filter(([c]) => actif(c));
  liste = liste.filter(([c]) => !liste.some(([o]) => o !== c && contient(c, o)));
  const T = window, dpr = T.devicePixelRatio || 1, dl = T.outerWidth - T.innerWidth, dh = T.outerHeight - T.innerHeight;
  const ox = abs ? abs[0] : geo ? geo[0] + geo[2] + Math.floor((dl - geo[2] - geo[3]) / 2) : T.screenX + Math.floor(dl / 2);
  const oy = abs ? abs[1] : geo ? geo[1] + geo[4] + (dh - geo[4] - geo[5]) : T.screenY + dh;
  const paires = [];
  for (const [c, v] of liste) { const d = decalage(c.ownerDocument.defaultView) || [0, 0];
    let g = Infinity, h = Infinity, dr = -Infinity, b = -Infinity;
    for (const r of rectsDe(c)) { if (r.width <= 0 || r.height <= 0) continue; g = Math.min(g, r.left); h = Math.min(h, r.top); dr = Math.max(dr, r.right); b = Math.max(b, r.bottom); }
    const x = g + d[0], y = h + d[1], w = dr - g, hh = b - h, etats = etatsDe(c);
    if (x + w <= 0 || y + hh <= 0 || x >= T.innerWidth || y >= T.innerHeight) etats.push('hors vue');
    paires.push([{nom: v.t, role: roleDe(c), etats, contexte: contexteDe(c), exact: v.r === 0, cadre: !!abs || c.ownerDocument !== document,
      boite: [Math.round(x * dpr + ox), Math.round(y * dpr + oy), Math.max(1, Math.round(w * dpr)), Math.max(1, Math.round(hh * dpr))]}, c]); }
  paires.sort((a, b) => (a[0].boite[1] - b[0].boite[1]) || (a[0].boite[0] - b[0].boite[0]));
  const garder = paires.slice(0, 40);
  return {infos: JSON.stringify(garder.map(p => p[0])), els: garder.map(p => p[1]), etrangers, docs: docs.length};
}"###;

/// Le point où cliquer le nœud (`this`), avec la preuve qu'il est à lui (ou à son libellé).
const POINT: &str = r###"function() { return pointClic(this); }"###;

/// Ce qu'on relit avant et après un geste, sans valeur : empreinte et longueur de la valeur, états, adresse.
const SONDE: &str = r###"function() { const e = elemDe(this); const c = controleDe(e); if (!e || !e.isConnected) return JSON.stringify({co: false});
  const T = e.ownerDocument.defaultView.top; const v = valeurDe(c); let url = ''; try { url = T.location.href; } catch (z) {}
  const att = a => c.getAttribute ? c.getAttribute(a) : null;
  return JSON.stringify({co: true, v: v == null || motDePasse(c) ? null : empreinte(v), lv: v == null ? null : longueur(v), ch: typeof c.checked === 'boolean' ? c.checked : null,
    ac: att('aria-checked'), ap: att('aria-pressed'), ax: att('aria-expanded'), as: att('aria-selected'), si: typeof c.selectedIndex === 'number' ? c.selectedIndex : null,
    url, f: c.ownerDocument.activeElement === c, hv: e.matches(':hover')}); }"###;

/// Observateur des modifications du DOM (document principal et cadres de même origine), gardé par le service le
/// temps d'un geste (objet distant du groupe : aucune variable globale dans la page).
const OBSERVER: &str = r###"(() => { const o = {n: 0, mos: []}; const voir = d => { const mo = new MutationObserver(l => { o.n += l.length; });
  mo.observe(d, {subtree: true, childList: true, characterData: true, attributes: true}); o.mos.push(mo);
  for (const f of d.querySelectorAll('iframe,frame')) { let cd = null; try { cd = f.contentDocument; } catch (z) {} if (cd) voir(cd); } };
  voir(document); return o; })()"###;
const COMPTER: &str = r###"function(fin) { let n = this.n; for (const mo of this.mos) n += mo.takeRecords().length; this.n = n;
  if (fin) for (const mo of this.mos) mo.disconnect(); return n; }"###;

/// Ce qu'est le champ (`this`) et si sa valeur est déjà conforme. `mode` : remplacer | ajouter | longueur | vider.
const CHAMP: &str = r###"function(attendu, mode, avant) { const e = controleDe(elemDe(this)); if (!e || !e.isConnected) return {genre: 'absent'};
  const t = e.tagName; let genre = 'autre', type = '';
  if (t === 'TEXTAREA') genre = 'zone'; else if (t === 'SELECT') genre = 'liste';
  else if (t === 'INPUT') { type = String(e.type || 'text').toLowerCase();
    genre = ({checkbox: 'case', radio: 'case', password: 'mdp', number: 'nombre', range: 'valeur', date: 'valeur', time: 'valeur', 'datetime-local': 'valeur',
      month: 'valeur', week: 'valeur', color: 'valeur', file: 'fichier', submit: 'autre', button: 'autre', reset: 'autre', image: 'autre', hidden: 'autre'})[type] || 'texte'; }
  else if (e.isContentEditable) genre = 'editable';
  const v = valeurDe(e) || ''; let egal = null;
  if (mode === 'remplacer' && attendu != null) egal = conforme(v, attendu, type);
  else if (mode === 'ajouter' && attendu != null) egal = v.endsWith(String(attendu)) && longueur(v) === Number(avant) + longueur(attendu);
  else if (mode === 'longueur') egal = longueur(v) === Number(attendu);
  else if (mode === 'vider') egal = v === '';
  // Un mot de passe ou un secret : sa longueur seulement, jamais d'empreinte (I10).
  return {genre, type, ro: !!e.readOnly, inactif: inactif(e), lv: longueur(v), h: (motDePasse(e) || mode === 'longueur') ? null : empreinte(v), egal, focus: e.ownerDocument.activeElement === e,
    max: e.maxLength > 0 ? e.maxLength : null}; }"###;

/// Sélection du contenu du champ qui a le focus (remplacer, vider) ou curseur à la fin (ajouter, taper).
const SELECTIONNER: &str = r###"function(mode) { const e = controleDe(elemDe(this)); const d = e.ownerDocument;
  if (d.activeElement !== e) return {ok: false, raison: 'le champ ne prend pas le focus'};
  try { if (e.isContentEditable && typeof e.value !== 'string') { const s = d.defaultView.getSelection(), r = d.createRange(); r.selectNodeContents(e); if (mode === 'ajouter') r.collapse(false); s.removeAllRanges(); s.addRange(r); }
    else if (mode === 'ajouter') { const n = e.value.length; try { e.setSelectionRange(n, n); } catch (z) {} }
    else { e.select(); } } catch (z) { return {ok: false, raison: 'sélection impossible'}; }
  return {ok: true}; }"###;

/// Valeur + événements `input`/`change`, pour les champs que l'insertion de texte ne sait pas écrire (date, heure,
/// couleur, curseur) et pour un `<input type=number>` réglé. `etape` dit jusqu'où c'est allé (0 : rien de changé).
const DONNER_VALEUR: &str = r###"function(v, type) { const e = controleDe(elemDe(this)); const W = e.ownerDocument.defaultView; let etape = 0;
  try { if (type === 'date') { const m = String(v).match(/^(\d{1,2})[\/.-](\d{1,2})[\/.-](\d{4})$/); if (m) v = m[3] + '-' + m[2].padStart(2, '0') + '-' + m[1].padStart(2, '0'); }
    const proto = e.tagName === 'TEXTAREA' ? W.HTMLTextAreaElement.prototype : W.HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, String(v)); etape = 1;
    e.dispatchEvent(new W.Event('input', {bubbles: true, composed: true})); etape = 2;
    e.dispatchEvent(new W.Event('change', {bubbles: true})); etape = 3; return {ok: true, etape};
  } catch (z) { return {ok: false, etape, raison: String(z).slice(0, 80)}; } }"###;

/// État coché d'une case ou d'une radio (`this` : le contrôle, ou son libellé).
const COCHE: &str = r###"function() { const e = controleDe(elemDe(this)); if (!e || !e.isConnected) return {genre: 'absent'};
  const r = (e.getAttribute('role') || '').toLowerCase();
  if (e.tagName === 'INPUT' && (e.type === 'checkbox' || e.type === 'radio')) return {genre: e.type === 'radio' ? 'radio' : 'case', coche: e.checked, inactif: inactif(e)};
  if (['checkbox', 'switch', 'menuitemcheckbox'].includes(r)) return {genre: 'case', coche: e.getAttribute('aria-checked') === 'true', inactif: inactif(e)};
  if (['radio', 'menuitemradio'].includes(r)) return {genre: 'radio', coche: e.getAttribute('aria-checked') === 'true', inactif: inactif(e)};
  return {genre: 'autre'}; }"###;

/// Liste : natif (`<select>`) ou maison ; l'option voulue, ou ce qui est proposé.
const LISTE: &str = r###"function(option) { const e = controleDe(elemDe(this)); if (!e || !e.isConnected) return {genre: 'absent'}; const n = N(option);
  if (e.tagName === 'SELECT') { const os = Array.from(e.options), lib = o => o.label || o.text;
    let i = os.findIndex(o => N(lib(o)) === n); if (i < 0) i = os.findIndex(o => N(o.value) === n);
    if (i < 0) { const p = os.filter(o => N(lib(o)).includes(n)); if (p.length === 1) i = os.indexOf(p[0]);
      else return {genre: 'natif', err: p.length ? 'ambigu' : 'absente', liste: (p.length ? p : os).map(lib).slice(0, 30)}; }
    if (os[i].disabled) return {genre: 'natif', err: 'inactive', liste: []};
    return {genre: 'natif', i, deja: e.selectedIndex === i && os[i].selected, inactif: inactif(e)}; }
  const courant = N(valeurDe(e) != null ? valeurDe(e) : (e.innerText || e.textContent || ''));
  return {genre: 'maison', deja: courant === n, deplie: e.getAttribute('aria-expanded') === 'true', inactif: inactif(e)}; }"###;
const CHOISIR_NATIF: &str = r###"function(i) { const e = controleDe(elemDe(this)); const W = e.ownerDocument.defaultView; let etape = 0;
  try { e.focus(); e.selectedIndex = i; etape = 1; e.dispatchEvent(new W.Event('input', {bubbles: true, composed: true})); etape = 2;
    e.dispatchEvent(new W.Event('change', {bubbles: true})); etape = 3; return {ok: true, etape};
  } catch (z) { return {ok: false, etape, raison: String(z).slice(0, 80)}; } }"###;
/// Les options visibles d'une liste maison dépliée : celles que la liste désigne (aria-controls, aria-owns), sinon
/// celles du document. Rend `{n, liste, trouve, ambigu}` ; avec `rendre`, l'élément de l'option trouvée.
const OPTIONS: &str = r###"function(option, rendre) { const e = controleDe(elemDe(this)); const d = e.ownerDocument; const n = N(option);
  const ids = String((e.getAttribute('aria-controls') || '') + ' ' + (e.getAttribute('aria-owns') || '')).split(/\s+/).filter(Boolean);
  const portees = ids.map(i => d.getElementById(i)).filter(Boolean); if (!portees.length) portees.push(d);
  const SEL = '[role=option],[role=menuitem],[role=menuitemradio],[role=menuitemcheckbox],[role=treeitem]';
  const os = []; for (const p of portees) for (const o of p.querySelectorAll(SEL)) if (visible(o) && !os.includes(o)) os.push(o);
  const lib = o => o.getAttribute('aria-label') || o.innerText || o.textContent || '';
  let t = os.filter(o => N(lib(o)) === n); if (!t.length) t = os.filter(o => N(lib(o)).includes(n));
  if (rendre) return t.length === 1 ? t[0] : null;
  return {n: os.length, liste: os.map(o => String(lib(o)).replace(/\s+/g, ' ').trim().slice(0, 40)).slice(0, 30), trouve: t.length === 1, ambigu: t.length > 1}; }"###;

/// Curseur ou compteur : bornes, pas, valeur courante, cible arrondie au pas.
const REGLAGE: &str = r###"function(v) { const e = controleDe(elemDe(this)); if (!e || !e.isConnected) return {genre: 'absent'};
  if (e.tagName === 'INPUT' && (e.type === 'range' || e.type === 'number')) {
    const min = e.min !== '' ? Number(e.min) : (e.type === 'range' ? 0 : -Infinity), max = e.max !== '' ? Number(e.max) : (e.type === 'range' ? 100 : Infinity);
    const pas = e.step === 'any' ? 0 : (e.step !== '' ? Number(e.step) : 1);
    let c = Number(v); if (pas > 0) c = Math.round((c - (Number.isFinite(min) ? min : 0)) / pas) * pas + (Number.isFinite(min) ? min : 0);
    c = Number(c.toFixed(10));
    return {genre: e.type, min: Number.isFinite(min) ? min : null, max: Number.isFinite(max) ? max : null, hors: Number(v) < min || Number(v) > max, courant: e.value === '' ? null : Number(e.value), cible: c, inactif: inactif(e), ro: !!e.readOnly}; }
  const r = (e.getAttribute('role') || '').toLowerCase();
  if (r === 'slider' || r === 'spinbutton') { const g = a => e.getAttribute(a) === null ? null : Number(e.getAttribute(a));
    const min = g('aria-valuemin'), max = g('aria-valuemax');
    return {genre: 'aria', min, max, hors: (min !== null && Number(v) < min) || (max !== null && Number(v) > max), courant: g('aria-valuenow'), cible: Number(v), inactif: inactif(e)}; }
  return {genre: 'autre'}; }"###;

/// La position de défilement du conteneur qui défile sous le nœud (ou du document).
const DEFILEMENT: &str = r###"function(vertical) { const e = elemDe(this); if (!e || !e.isConnected) return null;
  for (let a = e; a; a = a.parentElement || hote(a)) { const s = styleDe(a);
    const ok = vertical ? (a.scrollHeight > a.clientHeight + 1 && /(auto|scroll)/.test(s.overflowY)) : (a.scrollWidth > a.clientWidth + 1 && /(auto|scroll)/.test(s.overflowX));
    if (ok) return [a.scrollLeft, a.scrollTop]; }
  const sc = e.ownerDocument.scrollingElement; return sc ? [sc.scrollLeft, sc.scrollTop] : null; }"###;

/// Amener l'élément du nœud (ou son libellé, pour un contrôle invisible) au milieu de la vue.
const AMENER: &str = r###"function() { const e = elemDe(this); if (!e) return false; const l = (!visible(e) && e.labels && e.labels[0]) || e;
  l.scrollIntoView({block: 'center', inline: 'center'}); return true; }"###;

/// Le nœud est-il dans la vue (au moins un morceau à l'écran) ?
const EN_VUE: &str = r###"function() { const p = pointDe(this); return !p.hors && !/détaché/.test(p.raison || ''); }"###;

/// Le texte d'un nœud (valeur d'un champ, sinon `innerText`) ; un mot de passe sort en puces.
const TEXTE: &str = r###"function(max) { const e = elemDe(this); if (!e) return [0, ''];
  if (e.tagName === 'INPUT' && e.type === 'password') { const k = longueur(e.value); return [k, '•'.repeat(Math.min(k, max))]; }
  const v = valeurDe(e) != null ? valeurDe(e) : (e.innerText || this.textContent || ''); const t = String(v); return [longueur(t), [...t].slice(0, max).join('')]; }"###;

/// Le contrôle du nœud (le champ d'un libellé, l'élément d'un texte) : rendu comme objet distant.
const CONTROLE: &str = r###"function() { return controleDe(elemDe(this)); }"###;

/// Le focus est-il sur le contrôle du nœud ?
const A_LE_FOCUS: &str = r###"function() { const e = controleDe(elemDe(this)); return !!e && e.ownerDocument.activeElement === e; }"###;
/// Le pointeur est-il sur le nœud ?
const SURVOLE: &str =
    r###"function() { const e = elemDe(this); return !!e && e.matches(':hover'); }"###;

/// Une fonction appelée sur un nœud (`this`), avec la bibliothèque.
fn fonction(corps: &str) -> String {
    format!("function(a, b, c) {{ 'use strict';\n{BIB}\nreturn ({corps}).call(this, a, b, c); }}")
}

// ---------------------------------------------------------------------------------------------------------------
// Petits outils sans page (testés seuls).

/// Le texte d'un échec CDP, et ce qu'il dit de la livraison.
fn non_parti(e: &EchecCdp) -> bool {
    matches!(e, EchecCdp::NonEnvoye(_) | EchecCdp::Refuse(_))
}

/// Les modificateurs CDP (`Alt=1, Ctrl=2, Meta=4, Shift=8`) d'une liste `--avec` ou des préfixes d'une combinaison.
fn bit_modificateur(nom: &str) -> Option<i64> {
    match nom.trim().to_lowercase().as_str() {
        "alt" | "alt_l" | "alt_r" | "meta_l" => Some(1),
        "ctrl" | "control" | "control_l" | "control_r" | "ctl" => Some(2),
        "super" | "super_l" | "super_r" | "meta" | "win" | "cmd" => Some(4),
        "shift" | "shift_l" | "shift_r" | "maj" => Some(8),
        _ => None,
    }
}

fn modificateurs(avec: &[String]) -> Result<i64, String> {
    let mut m = 0;
    for a in avec {
        m |= bit_modificateur(a).ok_or_else(|| format!("modificateur inconnu : « {a} »"))?;
    }
    Ok(m)
}

/// Une touche pour `Input.dispatchKeyEvent`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ToucheCdp {
    key: String,
    code: String,
    vk: i64,
    texte: Option<String>,
}

fn t(key: &str, code: &str, vk: i64, texte: Option<&str>) -> ToucheCdp {
    ToucheCdp {
        key: key.into(),
        code: code.into(),
        vk,
        texte: texte.map(|s| s.to_string()),
    }
}

/// Un nom de touche xdotool (`Return`, `BackSpace`, `a`, `F5`, `comma`…) en touche CDP ; `maj` : Maj tenue.
fn touche_cdp(nom: &str, maj: bool) -> Option<ToucheCdp> {
    let n = nom.trim();
    let speciale = match n.to_lowercase().as_str() {
        "return" | "enter" | "kp_enter" | "entree" => Some(t("Enter", "Enter", 13, Some("\r"))),
        "tab" => Some(t("Tab", "Tab", 9, None)),
        "escape" | "esc" | "echap" => Some(t("Escape", "Escape", 27, None)),
        "backspace" => Some(t("Backspace", "Backspace", 8, None)),
        "delete" | "suppr" => Some(t("Delete", "Delete", 46, None)),
        "insert" => Some(t("Insert", "Insert", 45, None)),
        "home" => Some(t("Home", "Home", 36, None)),
        "end" => Some(t("End", "End", 35, None)),
        "prior" | "page_up" | "pageup" => Some(t("PageUp", "PageUp", 33, None)),
        "next" | "page_down" | "pagedown" => Some(t("PageDown", "PageDown", 34, None)),
        "up" => Some(t("ArrowUp", "ArrowUp", 38, None)),
        "down" => Some(t("ArrowDown", "ArrowDown", 40, None)),
        "left" => Some(t("ArrowLeft", "ArrowLeft", 37, None)),
        "right" => Some(t("ArrowRight", "ArrowRight", 39, None)),
        "space" => Some(t(" ", "Space", 32, Some(" "))),
        "menu" => Some(t("ContextMenu", "ContextMenu", 93, None)),
        _ => None,
    };
    if speciale.is_some() {
        return speciale;
    }
    if let Some(k) = n
        .strip_prefix('F')
        .or_else(|| n.strip_prefix('f'))
        .and_then(|x| x.parse::<i64>().ok())
    {
        if (1..=12).contains(&k) {
            let nom = format!("F{k}");
            return Some(ToucheCdp {
                key: nom.clone(),
                code: nom,
                vk: 111 + k,
                texte: None,
            });
        }
    }
    let signe = match n {
        "comma" => Some(','),
        "period" => Some('.'),
        "minus" => Some('-'),
        "plus" => Some('+'),
        "equal" => Some('='),
        "slash" => Some('/'),
        "backslash" => Some('\\'),
        "semicolon" => Some(';'),
        "colon" => Some(':'),
        "apostrophe" => Some('\''),
        "quotedbl" => Some('"'),
        "underscore" => Some('_'),
        "at" => Some('@'),
        "exclam" => Some('!'),
        "question" => Some('?'),
        "parenleft" => Some('('),
        "parenright" => Some(')'),
        "asterisk" => Some('*'),
        "numbersign" => Some('#'),
        "percent" => Some('%'),
        "ampersand" => Some('&'),
        "less" => Some('<'),
        "greater" => Some('>'),
        _ => None,
    };
    let mut cs = n.chars();
    let c = match (signe, cs.next(), cs.next()) {
        (Some(s), _, _) => s,
        (None, Some(c), None) => c,
        _ => return None,
    };
    let (key, code, vk) = if c.is_ascii_alphabetic() {
        let k = if maj {
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        };
        (
            k.to_string(),
            format!("Key{}", c.to_ascii_uppercase()),
            c.to_ascii_uppercase() as i64,
        )
    } else if c.is_ascii_digit() {
        (c.to_string(), format!("Digit{c}"), c as i64)
    } else {
        (c.to_string(), String::new(), 0)
    };
    Some(ToucheCdp {
        texte: Some(key.clone()),
        key,
        code,
        vk,
    })
}

/// Une combinaison (`ctrl+shift+a`) : modificateurs (bits, et leurs touches dans l'ordre) puis la touche.
fn combinaison(s: &str) -> Result<(i64, Vec<ToucheCdp>, ToucheCdp), String> {
    let morceaux: Vec<&str> = s.split('+').filter(|x| !x.is_empty()).collect();
    let Some((dernier, mods)) = morceaux.split_last() else {
        return Err(format!("touche vide : « {s} »"));
    };
    let mut bits = 0;
    let mut touches = vec![];
    for m in mods {
        let b = bit_modificateur(m).ok_or_else(|| format!("modificateur inconnu : « {m} »"))?;
        bits |= b;
        touches.push(match b {
            1 => t("Alt", "AltLeft", 18, None),
            2 => t("Control", "ControlLeft", 17, None),
            4 => t("Meta", "MetaLeft", 91, None),
            _ => t("Shift", "ShiftLeft", 16, None),
        });
    }
    let mut touche = touche_cdp(dernier, bits & 8 != 0)
        .ok_or_else(|| format!("touche inconnue : « {dernier} »"))?;
    // Avec Ctrl, Alt ou Meta, la touche ne produit pas de texte (raccourci).
    if bits & 7 != 0 {
        touche.texte = None;
    }
    Ok((bits, touches, touche))
}

/// La suite d'événements souris d'un clic : déplacement, puis appui et relâchement pour chaque clic (`clickCount`
/// croissant : le navigateur en tire `dblclick` au deuxième).
fn evenements_clic(x: f64, y: f64, bouton: Bouton, nombre: u8, modifs: i64) -> Vec<Value> {
    let (nom, bit) = match bouton {
        Bouton::Gauche => ("left", 1),
        Bouton::Droit => ("right", 2),
        Bouton::Milieu => ("middle", 4),
    };
    let mut v = vec![
        json!({"type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0, "modifiers": modifs, "pointerType": "mouse"}),
    ];
    for k in 1..=nombre.max(1) {
        v.push(json!({"type": "mousePressed", "x": x, "y": y, "button": nom, "buttons": bit, "clickCount": k, "modifiers": modifs, "pointerType": "mouse"}));
        v.push(json!({"type": "mouseReleased", "x": x, "y": y, "button": nom, "buttons": 0, "clickCount": k, "modifiers": modifs, "pointerType": "mouse"}));
    }
    v
}

/// Ce qui a changé entre deux sondes du nœud (sans valeur : seulement la nature du changement).
fn differences(avant: &Value, apres: &Value) -> Vec<String> {
    let mut d = vec![];
    if avant["co"] == json!(true) && apres["co"] != json!(true) {
        d.push("le nœud a quitté la page".to_string());
        return d;
    }
    if avant["url"] != apres["url"] && apres["url"].is_string() {
        d.push("adresse de la page changée".into());
    }
    if avant["v"] != apres["v"] || avant["lv"] != apres["lv"] {
        d.push(format!(
            "valeur modifiée ({} → {} caractère(s))",
            avant["lv"].as_u64().unwrap_or(0),
            apres["lv"].as_u64().unwrap_or(0)
        ));
    }
    if avant["ch"] != apres["ch"] {
        d.push(
            if apres["ch"] == json!(true) {
                "coché"
            } else {
                "décoché"
            }
            .into(),
        );
    }
    for (k, quoi) in [
        ("ac", "aria-checked"),
        ("ap", "aria-pressed"),
        ("ax", "aria-expanded"),
        ("as", "aria-selected"),
    ] {
        if avant[k] != apres[k] {
            d.push(format!(
                "{quoi} : {} → {}",
                avant[k].as_str().unwrap_or("—"),
                apres[k].as_str().unwrap_or("—")
            ));
        }
    }
    if avant["si"] != apres["si"] {
        d.push("option choisie changée".into());
    }
    d
}

/// Une adresse sans requête ni fragment (une adresse peut porter un jeton), raccourcie.
fn adresse_courte(u: &str) -> String {
    let sans = u.split(['?', '#']).next().unwrap_or("");
    let mut s: String = sans.chars().take(80).collect();
    if sans.chars().count() > 80 {
        s.push('…');
    }
    s
}

/// Ce qu'on a vu passer sur la page pendant un geste.
#[derive(Clone, Debug, Default, PartialEq)]
struct Vu {
    dialogue: Option<String>,
    onglets: Vec<String>,
    navigation: Option<String>,
}

impl Vu {
    fn relever(&mut self, rx: &mut broadcast::Receiver<Value>) {
        loop {
            match rx.try_recv() {
                Ok(v) => self.noter(&v),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }

    fn noter(&mut self, v: &Value) {
        let p = &v["params"];
        match v["method"].as_str().unwrap_or("") {
            "Page.javascriptDialogOpening" => {
                let message: String = p["message"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect();
                self.dialogue = Some(format!(
                    "{} « {message} »",
                    p["type"].as_str().unwrap_or("dialogue")
                ));
            }
            "Page.windowOpen" => self
                .onglets
                .push(adresse_courte(p["url"].as_str().unwrap_or(""))),
            "Page.frameNavigated" if p["frame"]["parentId"].is_null() => {
                self.navigation = Some(adresse_courte(p["frame"]["url"].as_str().unwrap_or("")))
            }
            "Page.navigatedWithinDocument" => {
                self.navigation = Some(adresse_courte(p["url"].as_str().unwrap_or("")))
            }
            _ => {}
        }
    }

    fn rien(&self) -> bool {
        self.dialogue.is_none() && self.onglets.is_empty() && self.navigation.is_none()
    }

    /// Les preuves et apparitions à joindre à une tentative ; ce qui est apparu passe EN TÊTE des preuves (c'est
    /// l'effet le plus parlant : la commande affiche la première preuve en « vérifié : … »).
    fn joindre(&self, mut t: Tentative) -> Tentative {
        let mut devant = vec![];
        if let Some(d) = &self.dialogue {
            t.apparus.push(Apparu {
                genre: "dialogue".into(),
                titre: d.clone(),
                id: None,
            });
            devant.push(Preuve::new(
                "dialogue",
                format!("boîte de dialogue JavaScript ouverte : {d} — ni acceptée ni refusée"),
            ));
        }
        for o in &self.onglets {
            t.apparus.push(Apparu {
                genre: "onglet".into(),
                titre: o.clone(),
                id: None,
            });
            devant.push(Preuve::new(
                "onglet",
                format!("nouvel onglet demandé : {o}"),
            ));
        }
        if let Some(n) = &self.navigation {
            devant.push(Preuve::new("navigation", format!("page chargée : {n}")));
        }
        devant.append(&mut t.preuves);
        t.preuves = devant;
        t
    }
}

/// Une trouvaille P1 lue dans la page → les candidats, filtrés par la zone (pixels écran).
fn candidats_depuis(
    infos: &[Value],
    cles: &[Option<String>],
    fenetre: (u32, &str, &str),
    zone: Option<ecran_commun::Zone>,
) -> Vec<Candidat> {
    let mut v = vec![];
    for (i, info) in infos.iter().enumerate() {
        let Some(Some(cle)) = cles.get(i) else {
            continue;
        };
        let b = |k: usize| info["boite"].get(k).and_then(|x| x.as_i64()).unwrap_or(0) as i32;
        let boite = Boite {
            x: b(0),
            y: b(1),
            w: b(2).max(1),
            h: b(3).max(1),
        };
        if let Some(z) = zone {
            let (cx, cy) = boite.centre();
            if cx < z.x || cy < z.y || cx >= z.x + z.l || cy >= z.y + z.h {
                continue;
            }
        }
        let mut c = Candidat::vide();
        c.source = Some(Barreau::P1Devtools);
        c.cle = Some(cle.clone());
        c.wid = Some(fenetre.0);
        c.fenetre = Some(fenetre.1.to_string());
        c.app = Some(fenetre.2.to_string());
        c.boite = Some(boite);
        c.role = info["role"].as_str().unwrap_or("texte").to_string();
        c.nom = info["nom"].as_str().unwrap_or("").to_string();
        c.etats = info["etats"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        c.score = if info["exact"] == json!(true) {
            1.0
        } else {
            0.7
        };
        c.contexte = info["contexte"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        v.push(c);
    }
    v
}

// ---------------------------------------------------------------------------------------------------------------
// P1 — trouver.

impl BarreauDevtools {
    /// Les fenêtres où chercher : l'active, puis (avec une zone) les fenêtres visibles qui la touchent, du dessus.
    async fn fenetres_ou_chercher(
        &self,
        zone: Option<ecran_commun::Zone>,
    ) -> Vec<(u32, String, String, Option<crate::x11::Geo>)> {
        let b = self.partage.read().await;
        let mut v = vec![];
        if let Some(f) = b.fenetre_active() {
            if f.wid != crate::modele::SHELL {
                v.push((f.wid, f.titre.clone(), f.app.clone(), f.geo));
            }
        }
        if let Some(z) = zone {
            for w in b.empilement.iter().rev() {
                let Some(f) = b.fenetres.get(w) else { continue };
                if f.visible == Some(false) || v.iter().any(|x| x.0 == f.wid) {
                    continue;
                }
                if let Some((x, y, l, h)) = f.boite_visible() {
                    if x < z.x + z.l && z.x < x + l && y < z.y + z.h && z.y < y + h {
                        v.push((f.wid, f.titre.clone(), f.app.clone(), f.geo));
                    }
                }
            }
        }
        v
    }

    /// `eN` du modèle qui porte cette clé dans cette fenêtre (même nœud lu par le regard), s'il y en a un.
    async fn reference_du_modele(&self, wid: u32, cle: &str) -> Option<String> {
        let b = self.partage.read().await;
        b.fenetres
            .get(&wid)?
            .elements
            .iter()
            .find(|e| e.cle_source == cle)
            .map(|e| e.id.clone())
    }

    async fn chercher_dans(
        &self,
        page: &Page,
        motif: &str,
        fenetre: (u32, &str, &str),
        geo: Option<crate::x11::Geo>,
        zone: Option<ecran_commun::Zone>,
        echeance: Instant,
    ) -> Result<(Vec<Candidat>, String), String> {
        if let Some(d) = page.dialogue.lock().await.clone() {
            return Err(format!(
                "boîte de dialogue JavaScript ouverte ({d}) : page bloquée, non lue"
            ));
        }
        let (frame, loader, racine) = identite_document(page, echeance)
            .await
            .map_err(|e| e.to_string())?;
        let groupe = nouveau_groupe("p1");
        let g = geo
            .map(|g| json!([g.x, g.y, g.marges.0, g.marges.1, g.marges.2, g.marges.3]))
            .unwrap_or(Value::Null);
        let expression = format!(
            "(function() {{ 'use strict';\n{BIB}\nreturn ({CHERCHER})({}, {}); }})()",
            json!(motif),
            g
        );
        let r = self
            .chercher_brut(
                page,
                &expression,
                &groupe,
                (&frame, &loader, racine),
                None,
                echeance,
            )
            .await;
        liberer(page, &groupe, echeance).await;
        let (mut infos, mut cles, mut etrangers, mut docs) = r?;
        // Les cadres fermés au JavaScript de la page (autre origine) : cherchés chacun chez lui.
        let hors_processus = !self.devtools.cadres_de(&page.id).await.is_empty();
        if etrangers > 0 || hors_processus {
            let repere = page
                .appeler_suivi(
                    "Runtime.evaluate",
                    json!({"expression": format!("JSON.stringify(({REPERE})({g}))"), "returnByValue": true, "silent": true}),
                    echeance,
                )
                .await
                .ok()
                .and_then(|v| v["result"]["value"].as_str().and_then(|s| serde_json::from_str::<Vec<f64>>(s).ok()))
                .filter(|v| v.len() == 3 && v[2] > 0.0);
            if let Some(rp) = repere {
                let (mut i2, mut c2, mut lus, mut d2) = self
                    .chercher_dans_les_cadres(page, motif, (rp[0], rp[1], rp[2]), echeance, 0)
                    .await;
                // Un cadre d'un autre site tout juste chargé n'est peut-être pas encore suivi par le service (sa
                // cible n'apparaît qu'à son chargement) : un balayage, un court répit, et une seconde lecture s'il
                // est arrivé. Borné à 600 ms, seulement quand un cadre reste non lu.
                if etrangers > lus {
                    let avant = self.devtools.cadres_de(&page.id).await.len();
                    let fin = (Instant::now() + Duration::from_millis(600)).min(echeance);
                    self.devtools.balayer();
                    while Instant::now() < fin {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if self.devtools.cadres_de(&page.id).await.len() > avant {
                            (i2, c2, lus, d2) = self
                                .chercher_dans_les_cadres(page, motif, (rp[0], rp[1], rp[2]), echeance, 0)
                                .await;
                            break;
                        }
                    }
                }
                infos.extend(i2);
                cles.extend(c2);
                etrangers = etrangers.saturating_sub(lus);
                docs += d2;
            }
        }
        let mut candidats = candidats_depuis(&infos, &cles, fenetre, zone);
        for c in candidats.iter_mut() {
            if let Some(cle) = &c.cle {
                c.id = self.reference_du_modele(fenetre.0, cle).await;
            }
        }
        let mut raison = format!(
            "{} correspondance(s) dans {} document(s)",
            candidats.len(),
            docs
        );
        if etrangers > 0 {
            raison.push_str(&format!(
                " ; {etrangers} cadre(s) d'une autre origine non lu(s)"
            ));
        }
        if candidats.is_empty() && !infos.is_empty() && zone.is_some() {
            raison.push_str(&format!(" ({} hors de la zone)", infos.len()));
        }
        Ok((candidats, raison))
    }

    /// Cherche dans les cadres d'une autre origine de `page` : ceux du même processus (monde isolé du cadre), puis
    /// ceux d'un autre site (leur session), et les leurs (3 niveaux). `repere` : (ox, oy, dpr) de la zone d'affichage
    /// de `page` en pixels écran. Rend (infos, clés, cadres lus, documents lus) ; un cadre illisible est sauté.
    fn chercher_dans_les_cadres<'a>(
        &'a self,
        page: &'a Page,
        motif: &'a str,
        repere: (f64, f64, f64),
        echeance: Instant,
        niveau: u8,
    ) -> Fut<'a, Trouves> {
        Box::pin(async move {
            use crate::navigateur::cadres;
            let (ox, oy, dpr) = repere;
            let (mut infos, mut cles, mut lus, mut docs) = (vec![], vec![], 0u64, 0u64);
            if niveau >= 3 {
                return (infos, cles, lus, docs);
            }
            let expression = |abs: (f64, f64)| {
                format!(
                    "(function() {{ 'use strict';\n{BIB}\nreturn ({CHERCHER})({}, null, {}); }})()",
                    json!(motif),
                    json!([abs.0, abs.1])
                )
            };
            // Même processus, autre origine.
            if let Ok(arbre) = page.appeler_suivi("Page.getFrameTree", json!({}), echeance).await {
                for c in cadres::cadres_locaux(&arbre["frameTree"]).into_iter().filter(|c| c.etranger()) {
                    let Ok(b) = cadres::boite_du_cadre(page, &c.id, echeance).await else { continue };
                    let Ok((loader, racine)) = cadres::identite_du_cadre(page, &c.id, echeance).await else { continue };
                    let Ok(contexte) = cadres::contexte_du_cadre(page, &c.id, echeance).await else { continue };
                    let groupe = nouveau_groupe("p1c");
                    let r = self
                        .chercher_brut(
                            page,
                            &expression((ox + b.x * dpr, oy + b.y * dpr)),
                            &groupe,
                            (&c.id, &loader, racine),
                            Some(contexte),
                            echeance,
                        )
                        .await;
                    liberer(page, &groupe, echeance).await;
                    if let Ok((i, k, _, d)) = r {
                        infos.extend(i);
                        cles.extend(k);
                        lus += 1;
                        docs += d;
                    }
                }
            }
            // Autre site : une cible à part, sa session.
            for cadre in self.devtools.cadres_de(&page.id).await {
                let Ok(b) = cadres::boite_du_cadre(page, &cadre.id, echeance).await else { continue };
                let Ok((frame, loader, racine)) = identite_document(&cadre, echeance).await else { continue };
                let abs = (ox + b.x * dpr, oy + b.y * dpr);
                let groupe = nouveau_groupe("p1c");
                let r = self
                    .chercher_brut(&cadre, &expression(abs), &groupe, (&frame, &loader, racine), None, echeance)
                    .await;
                liberer(&cadre, &groupe, echeance).await;
                if let Ok((i, k, _, d)) = r {
                    infos.extend(i);
                    cles.extend(k);
                    lus += 1;
                    docs += d;
                }
                let (i2, k2, _, d2) = self
                    .chercher_dans_les_cadres(&cadre, motif, (abs.0, abs.1, dpr), echeance, niveau + 1)
                    .await;
                infos.extend(i2);
                cles.extend(k2);
                docs += d2;
            }
            (infos, cles, lus, docs)
        })
    }

    /// `identite` : (cadre, chargement, racine DOM) du document où l'on cherche ; `contexte` : le contexte
    /// d'exécution d'un cadre local d'une autre origine (sinon : le contexte principal de la session).
    async fn chercher_brut(
        &self,
        page: &Page,
        expression: &str,
        groupe: &str,
        identite: (&str, &str, i64),
        contexte: Option<i64>,
        echeance: Instant,
    ) -> Result<Trouves, String> {
        let (frame, loader, racine) = identite;
        let mut params =
            json!({"expression": expression, "objectGroup": groupe, "returnByValue": false, "silent": true});
        if let Some(c) = contexte {
            params["contextId"] = json!(c);
        }
        let r = page
            .appeler_suivi("Runtime.evaluate", params, echeance)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(x) = r.get("exceptionDetails") {
            return Err(format!(
                "recherche dans la page impossible ({})",
                x["exception"]["description"]
                    .as_str()
                    .or(x["text"].as_str())
                    .unwrap_or("exception")
                    .chars()
                    .take(120)
                    .collect::<String>()
            ));
        }
        let Some(obj) = r["result"]["objectId"].as_str() else {
            return Err("recherche sans résultat lisible".into());
        };
        let props = proprietes(page, obj, echeance).await?;
        let mut infos = vec![];
        let mut els = None;
        let (mut etrangers, mut docs) = (0, 0);
        for p in &props {
            match p["name"].as_str().unwrap_or("") {
                "infos" => {
                    infos = p["value"]["value"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
                        .unwrap_or_default()
                }
                "els" => els = p["value"]["objectId"].as_str().map(|s| s.to_string()),
                "etrangers" => etrangers = p["value"]["value"].as_u64().unwrap_or(0),
                "docs" => docs = p["value"]["value"].as_u64().unwrap_or(0),
                _ => {}
            }
        }
        let mut cles = vec![None; infos.len()];
        if let Some(els) = els {
            for p in proprietes(page, &els, echeance).await? {
                let Some(i) = p["name"].as_str().and_then(|s| s.parse::<usize>().ok()) else {
                    continue;
                };
                let Some(o) = p["value"]["objectId"].as_str() else {
                    continue;
                };
                if i >= cles.len() {
                    continue;
                }
                let d = page
                    .appeler_suivi("DOM.describeNode", json!({"objectId": o}), echeance)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(bid) = d["node"]["backendNodeId"].as_i64() {
                    cles[i] = Some(
                        Cle {
                            port: page.port,
                            page: page.id.clone(),
                            connexion: page.connexion.clone(),
                            frame: frame.to_string(),
                            loader: loader.to_string(),
                            racine,
                            noeud: bid,
                        }
                        .ecrire(),
                    );
                }
            }
        }
        // Le document ne doit pas avoir changé pendant la recherche (sinon les clés seraient fausses).
        let inchange = if contexte.is_some() {
            crate::navigateur::cadres::identite_du_cadre(page, frame, echeance)
                .await
                .map(|(l2, r2)| l2 == loader && r2 == racine)
        } else {
            identite_document(page, echeance)
                .await
                .map(|(f2, l2, r2)| f2 == frame && l2 == loader && r2 == racine)
        };
        if !inchange.map_err(|e| e.to_string())? {
            return Err("document changé pendant la recherche ; réessayer".into());
        }
        Ok((infos, cles, etrangers, docs))
    }
}

/// Ce qu'une recherche rend : descriptifs, clés (dans le même ordre), cadres non lus, documents lus.
type Trouves = (Vec<Value>, Vec<Option<String>>, u64, u64);

fn nouveau_groupe(quoi: &str) -> String {
    format!("ecran-{quoi}-{}", GROUPES.fetch_add(1, Ordering::Relaxed))
}

/// Les propriétés propres d'un objet distant.
async fn proprietes(page: &Page, objet: &str, echeance: Instant) -> Result<Vec<Value>, String> {
    let r = page
        .appeler_suivi(
            "Runtime.getProperties",
            json!({"objectId": objet, "ownProperties": true}),
            echeance,
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(r["result"].as_array().cloned().unwrap_or_default())
}

/// Libère les objets distants d'un groupe (au mieux, en peu de temps, jamais au-delà de l'échéance + grâce).
async fn liberer(page: &Page, groupe: &str, echeance: Instant) {
    let fin = (Instant::now() + NETTOYAGE).min(echeance + super::echelle::GRACE / 2);
    let _ = page
        .appeler_suivi(
            "Runtime.releaseObjectGroup",
            json!({"objectGroup": groupe}),
            fin,
        )
        .await;
}

impl Percevoir for BarreauDevtools {
    fn barreau(&self) -> Barreau {
        Barreau::P1Devtools
    }

    /// P1 : `@"texte"` dans la page de la fenêtre active (et des fenêtres de la zone). Sans page DevTools pour ces
    /// fenêtres : `Trouvaille::rien("pas de page …")`.
    fn trouver<'a>(&'a self, cible: &'a Cible, echeance: Instant) -> Fut<'a, Trouvaille> {
        Box::pin(async move {
            let Cible::Texte { motif, zone, .. } = cible else {
                return Trouvaille::rien("DevTools ne cherche que des libellés (@\"texte\")");
            };
            if self.devtools.ports_actifs().is_empty() {
                return Trouvaille::rien("aucun port DevTools déclaré au service");
            }
            // Une page qui ne répond pas ne doit pas manger l'échéance des barreaux suivants (lecture : rien n'est parti).
            let echeance = echeance.min(Instant::now() + P1_MAX);
            let fenetres = self.fenetres_ou_chercher(*zone).await;
            if fenetres.is_empty() {
                return Trouvaille::rien("pas de fenêtre active");
            }
            let mut raisons = vec![];
            let mut tous = vec![];
            for (wid, titre, app, geo) in &fenetres {
                let mut page = self.devtools.page_pour(titre, *geo).await;
                let navigateur = {
                    let t = titre.trim_end();
                    t.ends_with("Google Chrome") || t.ends_with("Chromium")
                };
                if page.is_none()
                    && navigateur
                    && Instant::now() + Duration::from_millis(400) < echeance
                {
                    // Titre de page peut-être en retard : `page_pour` relit les titres vivants au plus toutes les
                    // 300 ms ; une seconde chance après cette fenêtre.
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    page = self.devtools.page_pour(titre, *geo).await;
                }
                let Some(page) = page else {
                    raisons.push(format!(
                        "pas de page DevTools pour « {} »",
                        titre.chars().take(50).collect::<String>()
                    ));
                    continue;
                };
                match self
                    .chercher_dans(&page, motif, (*wid, titre, app), *geo, *zone, echeance)
                    .await
                {
                    Ok((c, r)) => {
                        let trouve = !c.is_empty();
                        tous.extend(c);
                        raisons.push(r);
                        // La fenêtre active d'abord : si elle répond, on ne va pas chercher derrière.
                        if trouve {
                            break;
                        }
                    }
                    Err(r) => raisons.push(r),
                }
            }
            tous.truncate(MAX_CANDIDATS);
            Trouvaille {
                candidats: tous,
                raison: raisons.join(" ; "),
                capture: None,
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// A2 — faire.

/// Ce qu'une action garde ouvert : la page, le nœud résolu, le groupe d'objets à libérer.
struct Ctx {
    page: Arc<Page>,
    /// L'onglet qui porte la page (elle-même, sauf pour un cadre hors processus) : les entrées souris en partent.
    sommet: Arc<Page>,
    /// Le nœud est dans un cadre local d'une autre origine que la page (clé d'un autre cadre que le principal).
    cadre_local: bool,
    cle: Cle,
    objet: String,
    groupe: String,
    echeance: Instant,
}

/// Une action qui s'arrête avant son terme rend sa tentative telle quelle.
type Etape<T> = Result<T, Tentative>;

impl Ctx {
    async fn cdp(&self, methode: &str, params: Value) -> Result<Value, EchecCdp> {
        self.page
            .appeler_suivi(methode, params, self.echeance)
            .await
    }

    /// Une fonction sur un objet distant (le nœud par défaut), valeur rendue par valeur.
    async fn sur(&self, objet: &str, corps: &str, args: &[Value]) -> Result<Value, EchecCdp> {
        let arguments: Vec<Value> = args.iter().map(|a| json!({"value": a})).collect();
        let r = self
            .cdp(
                "Runtime.callFunctionOn",
                json!({"objectId": objet, "functionDeclaration": fonction(corps), "arguments": arguments,
                       "returnByValue": true, "silent": true, "objectGroup": self.groupe}),
            )
            .await?;
        if let Some(x) = r.get("exceptionDetails") {
            return Err(EchecCdp::Refuse(format!(
                "exception dans la page ({})",
                x["exception"]["description"]
                    .as_str()
                    .or(x["text"].as_str())
                    .unwrap_or("?")
                    .chars()
                    .take(100)
                    .collect::<String>()
            )));
        }
        Ok(r["result"]["value"].clone())
    }

    async fn noeud(&self, corps: &str, args: &[Value]) -> Result<Value, EchecCdp> {
        self.sur(&self.objet, corps, args).await
    }

    /// Une lecture avant tout geste : un échec est une raison de ne rien envoyer.
    async fn lire_avant(&self, corps: &str, args: &[Value], quoi: &str) -> Etape<Value> {
        self.noeud(corps, args)
            .await
            .map_err(|e| Tentative::non_envoye(format!("{quoi} illisible avant le geste : {e}")))
    }

    /// La sonde du nœud (JSON) ; `None` si illisible.
    async fn sonde(&self) -> Option<Value> {
        let s = self.noeud(SONDE, &[]).await.ok()?;
        s.as_str().and_then(|s| serde_json::from_str(s).ok())
    }

    fn reste(&self) -> Duration {
        self.echeance.saturating_duration_since(Instant::now())
    }
}

/// Pour une saisie secrète, l'échec garde sa nature (parti ou non) mais perd son texte : un message d'erreur de Chrome
/// ou de la page pourrait citer la valeur (S5).
fn masquer(e: EchecCdp, secret: bool) -> EchecCdp {
    if !secret {
        return e;
    }
    let m = "erreur DevTools (détail masqué : saisie secrète)".to_string();
    match e {
        EchecCdp::NonEnvoye(_) => EchecCdp::NonEnvoye(m),
        EchecCdp::Refuse(_) => EchecCdp::Refuse(m),
        EchecCdp::Inconnu(_) => EchecCdp::Inconnu(m),
    }
}

/// Un échec CDP d'un appel qui est le geste lui-même : pas parti → `non_envoye`, sinon `peut_etre`.
fn echec_du_geste(e: &EchecCdp, quoi: &str, deja_parti: bool) -> Tentative {
    if non_parti(e) && !deja_parti {
        Tentative::non_envoye(format!("{quoi} : {e} (rien n'est parti)"))
    } else if non_parti(e) {
        Tentative::peut_etre(format!("{quoi} : {e}, après un premier envoi"))
    } else {
        Tentative::peut_etre(format!("{quoi} : {e}"))
    }
}

impl BarreauDevtools {
    /// Clé → page (même connexion) → même document → nœud résolu. Tout échec ici : rien n'est parti.
    async fn ouvrir(&self, c: &Candidat, echeance: Instant) -> Etape<Ctx> {
        let Some(cle) = c.cle.as_deref().and_then(Cle::lire) else {
            return Err(Tentative::non_envoye(
                "cible sans clé DevTools : pas un nœud de page",
            ));
        };
        let Some(page) = self.devtools.page_par_id(cle.port, &cle.page).await else {
            return Err(Tentative::non_envoye(format!(
                "page DevTools fermée ou port {} non déclaré",
                cle.port
            )));
        };
        if page.connexion != cle.connexion {
            return Err(Tentative::non_envoye(
                "session DevTools renouvelée depuis la lecture : relis l'écran",
            ));
        }
        if let Some(d) = page.dialogue.lock().await.clone() {
            return Err(Tentative::refus(
                Code::Introuvable,
                format!(
                    "une boîte de dialogue JavaScript est ouverte ({d}) : la page est bloquée, rien n'est envoyé"
                ),
            ));
        }
        let mut cadre_local = false;
        match identite_document(&page, echeance).await {
            Ok((f, l, r)) if f == cle.frame && l == cle.loader && r == cle.racine => {}
            // Un nœud d'un cadre local (même processus) : la clé porte l'identité de SON document.
            Ok((f, _, _)) if f != cle.frame => {
                match crate::navigateur::cadres::identite_du_cadre(&page, &cle.frame, echeance).await {
                    Ok((l, r)) if l == cle.loader && r == cle.racine => cadre_local = true,
                    Ok(_) => {
                        return Err(Tentative::non_envoye(
                            "document du cadre changé depuis la lecture (navigation) : relis l'écran",
                        ))
                    }
                    Err(e) => return Err(Tentative::non_envoye(format!("cadre illisible : {e}"))),
                }
            }
            Ok(_) => {
                return Err(Tentative::non_envoye(
                    "document changé depuis la lecture (navigation) : relis l'écran",
                ))
            }
            Err(e) => return Err(Tentative::non_envoye(format!("document illisible : {e}"))),
        }
        let Some(sommet) = self.devtools.sommet_de(&page).await else {
            return Err(Tentative::non_envoye(
                "la page qui embarque ce cadre n'est plus suivie : relis l'écran",
            ));
        };
        let groupe = nouveau_groupe("a2");
        let r = page
            .appeler_suivi(
                "DOM.resolveNode",
                json!({"backendNodeId": cle.noeud, "objectGroup": groupe}),
                echeance,
            )
            .await;
        let objet = match r {
            Ok(v) => match v["object"]["objectId"].as_str() {
                Some(o) => o.to_string(),
                None => return Err(Tentative::non_envoye("nœud introuvable dans la page")),
            },
            Err(e) => {
                return Err(Tentative::non_envoye(format!(
                    "nœud disparu de la page : {e}"
                )))
            }
        };
        Ok(Ctx {
            page,
            sommet,
            cadre_local,
            cle,
            objet,
            groupe,
            echeance,
        })
    }

    /// STOP posé (dossier d'état ou dossier réel) ?
    fn stop(&self) -> Option<String> {
        let d = self.dossiers.as_ref()?;
        // STOP, ou réservation rendue pendant le geste (commande tuée puis `ecran stop`) : rien ne part.
        super::gardes::arret_du_geste(d)
    }

    /// Le `backendNodeId` du contrôle du nœud (le champ d'un libellé, l'élément parent d'un texte), pour `DOM.focus` :
    /// un `eN` lu sur le texte « Prénom » désigne le champ qu'il étiquette. À défaut, le nœud lui-même.
    async fn noeud_du_controle(&self, ctx: &Ctx) -> i64 {
        let r = ctx
            .cdp(
                "Runtime.callFunctionOn",
                json!({"objectId": ctx.objet, "functionDeclaration": fonction(CONTROLE), "returnByValue": false,
                       "silent": true, "objectGroup": ctx.groupe}),
            )
            .await;
        if let Some(o) = r
            .ok()
            .and_then(|v| v["result"]["objectId"].as_str().map(|s| s.to_string()))
        {
            if let Ok(d) = ctx.cdp("DOM.describeNode", json!({"objectId": o})).await {
                if let Some(b) = d["node"]["backendNodeId"].as_i64() {
                    return b;
                }
            }
        }
        ctx.cle.noeud
    }

    /// Le point de clic du nœud, prouvé à lui : amené en vue si besoin. `Err` : rien n'est parti.
    async fn point(&self, ctx: &Ctx) -> Etape<(f64, f64, Vec<Preuve>)> {
        let mut preuves = vec![];
        let mut p = ctx.lire_avant(POINT, &[], "position du nœud").await?;
        if p["hors"] == json!(true) {
            let r = ctx
                .cdp(
                    "DOM.scrollIntoViewIfNeeded",
                    json!({"backendNodeId": ctx.cle.noeud}),
                )
                .await;
            if r.is_err() {
                // Un nœud texte, par exemple : on amène son élément.
                let _ = ctx.noeud(AMENER, &[]).await;
            }
            preuves.push(Preuve::new("défilé", "nœud amené en vue avant le geste"));
            p = ctx.lire_avant(POINT, &[], "position du nœud").await?;
        }
        if p["inactif"] == json!(true) {
            return Err(Tentative::refus(
                Code::Introuvable,
                "élément inactif (désactivé) : rien n'est envoyé",
            ));
        }
        if p["ok"] != json!(true) {
            let raison = p["raison"].as_str().unwrap_or("point non confirmé");
            return Err(Tentative::non_envoye(format!(
                "{raison} : aucun clic envoyé (jamais de clic JavaScript à travers un voile)"
            )));
        }
        let (x, y) = (
            p["x"].as_f64().unwrap_or(-1.0),
            p["y"].as_f64().unwrap_or(-1.0),
        );
        if x < 0.0 || y < 0.0 {
            return Err(Tentative::non_envoye("point de clic illisible"));
        }
        let mut detail = format!(
            "le point ({x:.0}, {y:.0}) de la page appartient au nœud (elementFromPoint{})",
            if p["centre"] == json!(true) {
                ", au centre"
            } else {
                ", hors du centre recouvert"
            }
        );
        if p["par_libelle"] == json!(true) {
            detail.push_str(" — par son libellé visible");
        }
        preuves.push(Preuve::new("hit-test", detail));
        // Dans un cadre d'une autre origine : le point est celui du cadre. On le ramène dans l'onglet, avec la preuve
        // que rien ne recouvre le cadre dans les documents qui l'embarquent ; sinon rien n'est envoyé.
        if p["etr"] == json!(true) || ctx.page.parent.is_some() {
            let r0 = p["r0"]
                .as_array()
                .filter(|a| a.len() == 2)
                .and_then(|a| Some((a[0].as_f64()?, a[1].as_f64()?)));
            match crate::navigateur::cadres::point_au_sommet(
                &self.devtools,
                &ctx.page,
                &ctx.objet,
                (x, y),
                r0,
                ctx.echeance,
            )
            .await
            {
                Ok((xs, ys, sommet, preuve)) => {
                    if !Arc::ptr_eq(&sommet, &ctx.sommet) {
                        return Err(Tentative::non_envoye(
                            "l'onglet du cadre a changé pendant le geste : relis l'écran",
                        ));
                    }
                    preuves.push(Preuve::new("cadre", preuve));
                    return Ok((xs, ys, preuves));
                }
                Err(raison) => {
                    return Err(Tentative::non_envoye(format!(
                        "{raison} : aucun clic envoyé (jamais de clic JavaScript à travers un voile)"
                    )))
                }
            }
        }
        Ok((x, y, preuves))
    }

    /// Envoie la suite d'événements souris. `Ok(dialogue)` : tout est parti (et peut-être une boîte de dialogue s'est
    /// ouverte, qui bloque la réponse du dernier événement) ; `Err` : la tentative (non parti ou peut-être parti).
    async fn souris(
        &self,
        ctx: &Ctx,
        evenements: Vec<Value>,
        rx: &mut broadcast::Receiver<Value>,
        vu: &mut Vu,
    ) -> Etape<()> {
        let mut parti = false;
        for ev in evenements {
            let genre = ev["type"].as_str().unwrap_or("").to_string();
            // STOP relu juste avant l'appui (le premier événement qui est un geste) : rien n'est encore parti.
            if genre != "mouseMoved" && !parti {
                if let Some(s) = self.stop() {
                    return Err(Tentative::refus(
                        Code::Stop,
                        format!("ARRÊTÉ : {s} — rien n'est exécuté (STOP relu au moment du geste)"),
                    ));
                }
            }
            // Les coordonnées sont celles de l'onglet : c'est lui qui distribue (cadres hors processus compris).
            let appel = ctx.sommet.appeler_suivi("Input.dispatchMouseEvent", ev, ctx.echeance);
            tokio::pin!(appel);
            // Une boîte de dialogue JavaScript ouverte par le geste bloque la réponse : on la guette en parallèle.
            let r = loop {
                tokio::select! {
                    r = &mut appel => break Some(r),
                    m = rx.recv() => match m {
                        Ok(v) => { vu.noter(&v); if vu.dialogue.is_some() { break None; } }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => {
                            let r = (&mut appel).await;
                            break Some(r);
                        }
                    },
                }
            };
            match r {
                None => return Ok(()),
                Some(Ok(_)) => {
                    // Le déplacement seul n'est pas le geste : un appui l'est.
                    if genre != "mouseMoved" {
                        parti = true;
                    }
                }
                Some(Err(e)) => {
                    return Err(echec_du_geste(&e, &format!("souris ({genre})"), parti))
                }
            }
        }
        Ok(())
    }

    /// Guette l'effet d'un geste : sonde du nœud, événements de page, modifications du DOM (si la page était calme).
    /// Rend l'effet et les preuves ; s'arrête au premier changement, ou après `GUET_CLIC`.
    async fn guetter(
        &self,
        ctx: &Ctx,
        avant: Option<&Value>,
        obs: Option<(&str, u64)>,
        rx: &mut broadcast::Receiver<Value>,
        vu: &mut Vu,
    ) -> (Effet, Vec<Preuve>) {
        let debut = Instant::now();
        let fin = (debut + GUET_CLIC).min(ctx.echeance);
        let mut preuves = vec![];
        loop {
            vu.relever(rx);
            if vu.dialogue.is_some() {
                // Le JavaScript de la page est bloqué : aucune autre lecture n'aboutirait.
                return (Effet::Verifie, preuves);
            }
            if !vu.rien() {
                return (Effet::Verifie, preuves);
            }
            if let Some(a) = avant {
                if let Some(b) = ctx.sonde().await {
                    let d = differences(a, &b);
                    if !d.is_empty() {
                        preuves.push(Preuve::new("relu", d.join(", ")));
                        return (Effet::Verifie, preuves);
                    }
                }
            }
            if let Some((o, calme)) = obs {
                if let Ok(n) = ctx.sur(o, COMPTER, &[json!(false)]).await {
                    let n = n.as_u64().unwrap_or(0);
                    if n > calme {
                        let k = n - calme;
                        if calme == 0 {
                            preuves.push(Preuve::new(
                                "page",
                                format!("la page a réagi : {k} modification(s) du DOM (calme avant le geste)"),
                            ));
                            if Instant::now() >= debut + Duration::from_millis(150) {
                                return (Effet::Verifie, preuves);
                            }
                            // Laisser une chance à un changement d'état du nœud, plus parlant.
                        } else {
                            preuves.retain(|p| p.quoi != "page");
                            preuves.push(Preuve::new(
                                "page",
                                format!("{k} modification(s) du DOM, mais la page bougeait déjà seule : non probant"),
                            ));
                        }
                    }
                }
            }
            if Instant::now() + PAS >= fin {
                break;
            }
            tokio::time::sleep(PAS).await;
        }
        let probant = preuves
            .iter()
            .any(|p| p.quoi == "page" && p.detail.starts_with("la page a réagi"));
        if probant {
            (Effet::Verifie, preuves)
        } else {
            if preuves.is_empty() {
                preuves.push(Preuve::new(
                    "relu",
                    "aucun changement observé sur le nœud ni dans la page",
                ));
            }
            (Effet::EnvoyeNonVerifie, preuves)
        }
    }

    /// Un observateur de modifications du DOM, et ce qu'il compte pendant `CALME` avant le geste.
    async fn observer(&self, ctx: &Ctx) -> Option<(String, u64)> {
        let r = if ctx.cadre_local {
            // Le document du nœud est fermé au contexte principal de la page : l'observateur est créé chez lui.
            ctx.cdp(
                "Runtime.callFunctionOn",
                json!({"objectId": ctx.objet, "objectGroup": ctx.groupe, "returnByValue": false, "silent": true,
                       "functionDeclaration": format!("function() {{ const document = this.ownerDocument; return {OBSERVER}; }}")}),
            )
            .await
            .ok()?
        } else {
            ctx.cdp(
                "Runtime.evaluate",
                json!({"expression": OBSERVER, "objectGroup": ctx.groupe, "returnByValue": false, "silent": true}),
            )
            .await
            .ok()?
        };
        let o = r["result"]["objectId"].as_str()?.to_string();
        if ctx.reste() > CALME + Duration::from_secs(2) {
            tokio::time::sleep(CALME).await;
        }
        let n = ctx.sur(&o, COMPTER, &[json!(false)]).await.ok()?.as_u64()?;
        Some((o, n))
    }

    /// Un vrai clic (ou un survol) sur le nœud, et son effet guetté.
    async fn clic(
        &self,
        ctx: &Ctx,
        bouton: Bouton,
        nombre: u8,
        options: &Options,
        survol: bool,
    ) -> Tentative {
        if options.lent {
            return Tentative::non_envoye(
                "--lent demande le trajet du vrai pointeur : pas par DevTools",
            );
        }
        let modifs = match modificateurs(&options.avec) {
            Ok(m) => m,
            Err(m) => return Tentative::refus(Code::Usage, m),
        };
        let (x, y, preuves) = match self.point(ctx).await {
            Ok(p) => p,
            Err(t) => return t,
        };
        let avant = ctx.sonde().await;
        let obs = if survol {
            None
        } else {
            self.observer(ctx).await
        };
        // Le point a pu bouger pendant la fenêtre de calme : on le reprouve juste avant d'envoyer.
        let (x, y) = if obs.is_some() {
            match self.point(ctx).await {
                Ok((x2, y2, _)) => (x2, y2),
                Err(t) => return t,
            }
        } else {
            (x, y)
        };
        let mut rx = ctx.page.ecouter();
        let mut vu = Vu::default();
        let evenements = if survol {
            vec![
                json!({"type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0, "modifiers": modifs, "pointerType": "mouse"}),
            ]
        } else {
            evenements_clic(x, y, bouton, nombre, modifs)
        };
        if let Err(t) = self.souris(ctx, evenements, &mut rx, &mut vu).await {
            let mut t = t;
            t.preuves.extend(preuves);
            return vu.joindre(t);
        }
        let quoi = if survol {
            "survol".to_string()
        } else {
            format!(
                "clic{} {} (Input.dispatchMouseEvent)",
                match nombre {
                    2 => " double",
                    3 => " triple",
                    _ => "",
                },
                match bouton {
                    Bouton::Gauche => "gauche",
                    Bouton::Droit => "droit",
                    Bouton::Milieu => "milieu",
                }
            )
        };
        let (effet, p2) = if survol {
            let h = ctx.noeud(SURVOLE, &[]).await;
            if h.as_ref().ok() == Some(&json!(true)) {
                (
                    Effet::Verifie,
                    vec![Preuve::new("relu", "le pointeur est sur le nœud (:hover)")],
                )
            } else {
                (Effet::EnvoyeNonVerifie, vec![])
            }
        } else {
            self.guetter(
                ctx,
                avant.as_ref(),
                obs.as_ref().map(|(o, n)| (o.as_str(), *n)),
                &mut rx,
                &mut vu,
            )
            .await
        };
        if let Some((o, _)) = &obs {
            if vu.dialogue.is_none() {
                let _ = ctx.sur(o, COMPTER, &[json!(true)]).await;
            }
        }
        // L'effet relu d'abord (la commande l'affiche en « vérifié : … »), les conditions préalables ensuite.
        let mut t = Tentative::envoye(effet, quoi);
        t.preuves = p2;
        t.preuves.extend(preuves);
        vu.joindre(t)
    }

    async fn cocher(&self, ctx: &Ctx, voulu: bool, options: &Options) -> Tentative {
        let etat = match ctx.lire_avant(COCHE, &[], "état de la case").await {
            Ok(v) => v,
            Err(t) => return t,
        };
        let genre = etat["genre"].as_str().unwrap_or("autre");
        if genre == "autre" || genre == "absent" {
            return Tentative::refus(
                Code::Usage,
                "ce n'est ni une case ni une radio : `cliquer` si c'est un bouton",
            );
        }
        if etat["inactif"] == json!(true) {
            return Tentative::refus(Code::Introuvable, "case inactive (désactivée)");
        }
        let coche = etat["coche"] == json!(true);
        if coche == voulu {
            return Tentative::deja_fait(if voulu {
                "relu coché avant le geste"
            } else {
                "relu décoché avant le geste"
            });
        }
        if genre == "radio" && !voulu {
            return Tentative::refus(
                Code::Usage,
                "une radio ne se décoche pas : choisis une autre option du groupe",
            );
        }
        let t = self.clic(ctx, Bouton::Gauche, 1, options, false).await;
        if t.livraison != ecran_commun::Livraison::Envoye
            || t.apparus.iter().any(|a| a.genre == "dialogue")
        {
            return t;
        }
        // Relecture : l'état voulu, ou inchangé après stabilité.
        let (v, stable) = attendre_etat(
            || async move {
                ctx.noeud(COCHE, &[])
                    .await
                    .ok()
                    .map(|v| v["coche"] == json!(true))
            },
            |c| *c == voulu,
            ctx.echeance,
        )
        .await;
        let mut r = match (v, stable) {
            (Some(c), _) if c == voulu => Tentative::envoye(
                Effet::Verifie,
                format!(
                    "{} par un vrai clic",
                    if voulu { "coché" } else { "décoché" }
                ),
            )
            .avec_preuve(
                "relu",
                if voulu {
                    "relu coché"
                } else {
                    "relu décoché"
                },
            ),
            (Some(_), true) => Tentative::envoye(
                Effet::SansEffetProbable,
                "clic envoyé, état relu inchangé après stabilité",
            ),
            _ => Tentative::envoye(Effet::EnvoyeNonVerifie, "clic envoyé, état non relu"),
        };
        r.preuves.extend(t.preuves);
        r.apparus = t.apparus;
        r
    }

    #[allow(clippy::too_many_arguments)] // toutes les formes de remplir (mode, secret, multiligne, puis…) en un point
    async fn remplir(
        &self,
        ctx: &Ctx,
        texte: &str,
        secret: bool,
        mode: ModeRemplir,
        multiligne: bool,
        options: &Options,
        taper: bool,
    ) -> Tentative {
        let valeur = if mode == ModeRemplir::Vider {
            ""
        } else {
            texte
        };
        if !multiligne && !taper && valeur.contains('\n') {
            return Tentative::refus(
                Code::Usage,
                "valeur sur plusieurs lignes : ajoute --multiligne",
            );
        }
        let n_voulu = valeur.chars().count();
        let ajout = taper || mode == ModeRemplir::Ajouter;
        // Première lecture : la nature du champ, sa longueur, et (remplacer, non secret) s'il est déjà conforme.
        let (mode0, attendu0): (&str, Value) = if mode == ModeRemplir::Vider {
            ("vider", Value::Null)
        } else if secret {
            ("longueur", json!(n_voulu))
        } else if ajout {
            ("ajouter", json!(valeur))
        } else {
            ("remplacer", json!(valeur))
        };
        let info0 = match ctx
            .lire_avant(CHAMP, &[attendu0, json!(mode0), json!(0)], "champ")
            .await
        {
            Ok(v) => v,
            Err(t) => return t,
        };
        let genre = info0["genre"].as_str().unwrap_or("autre").to_string();
        let type_ = info0["type"].as_str().unwrap_or("").to_string();
        match genre.as_str() {
            "liste" => return Tentative::refus(Code::Usage, "c'est une liste : `choisir`"),
            "case" => {
                return Tentative::refus(Code::Usage, "c'est une case : `cocher` ou `decocher`")
            }
            "fichier" => {
                return Tentative::refus(Code::Usage, "champ de fichier : pas de saisie de texte")
            }
            "autre" | "absent" if taper => {
                return Tentative::non_envoye(
                    "pas un champ de saisie web : la frappe passe par le vrai clavier",
                )
            }
            "autre" | "absent" => {
                return Tentative::refus(Code::Usage, "ce n'est pas un champ de saisie")
            }
            _ => {}
        }
        if info0["inactif"] == json!(true) {
            return Tentative::refus(Code::Introuvable, "champ inactif (désactivé)");
        }
        if info0["ro"] == json!(true) {
            return Tentative::refus(Code::Introuvable, "champ en lecture seule");
        }
        let lv0 = info0["lv"].as_u64().unwrap_or(0);
        let h0 = info0["h"].clone();
        // L'état voulu déjà là, relu AVANT d'agir (jamais pour un secret : une longueur égale ne prouve rien).
        if mode == ModeRemplir::Remplacer && !ajout && !secret && info0["egal"] == json!(true) {
            return Tentative::deja_fait(format!(
                "valeur déjà conforme ({lv0} caractère(s)), aucun geste"
            ));
        }
        if mode == ModeRemplir::Vider && lv0 == 0 {
            return Tentative::deja_fait("champ déjà vide, aucun geste");
        }
        // La relecture d'après : conformité stricte, ou longueur seule pour un secret.
        let n_attendu = if mode == ModeRemplir::Vider {
            0
        } else if ajout {
            lv0 as usize + n_voulu
        } else {
            n_voulu
        };
        let (mode_js, attendu): (&str, Value) = if mode == ModeRemplir::Vider {
            ("vider", Value::Null)
        } else if secret {
            ("longueur", json!(n_attendu))
        } else if ajout {
            ("ajouter", json!(valeur))
        } else {
            ("remplacer", json!(valeur))
        };
        let mut preuves = vec![];
        let par_valeur = genre == "valeur" && !taper;
        if let Some(s) = self.stop() {
            return Tentative::refus(
                Code::Stop,
                format!("ARRÊTÉ : {s} — rien n'est saisi (STOP relu au moment du geste)"),
            );
        }
        if par_valeur {
            // Date, heure, couleur, curseur : valeur + événements (l'insertion de texte n'y écrit pas).
            match ctx
                .noeud(DONNER_VALEUR, &[json!(valeur), json!(type_)])
                .await
            {
                Ok(r) if r["ok"] == json!(true) => {}
                Ok(r) if r["etape"].as_u64() == Some(0) => {
                    // Pour un secret, aucun texte venu de la page (il pourrait citer la valeur).
                    let pourquoi = if secret {
                        "?"
                    } else {
                        r["raison"].as_str().unwrap_or("?")
                    };
                    return Tentative::non_envoye(format!(
                        "valeur refusée par le champ ({pourquoi})"
                    ));
                }
                Ok(_) => {
                    return Tentative::envoye(Effet::Partiel, "valeur posée, événements incomplets")
                }
                Err(e) => return echec_du_geste(&masquer(e, secret), "valeur du champ", false),
            }
            preuves.push(Preuve::new(
                "valeur",
                format!("valeur {type_} posée, événements input et change émis"),
            ));
        } else {
            if let Err(e) = ctx
                .cdp(
                    "DOM.focus",
                    json!({"backendNodeId": self.noeud_du_controle(ctx).await}),
                )
                .await
            {
                return Tentative::non_envoye(format!("le champ ne prend pas le focus : {e}"));
            }
            let sel_mode = if ajout { "ajouter" } else { "remplacer" };
            match ctx.noeud(SELECTIONNER, &[json!(sel_mode)]).await {
                Ok(r) if r["ok"] == json!(true) => {}
                Ok(r) => {
                    return Tentative::non_envoye(format!(
                        "{} : rien n'est tapé",
                        r["raison"].as_str().unwrap_or("champ non prêt")
                    ))
                }
                Err(e) => return Tentative::non_envoye(format!("sélection impossible : {e}")),
            }
            preuves.push(Preuve::new(
                "focus",
                "focus relu sur le champ avant la saisie",
            ));
            let r = if valeur.is_empty() {
                // Vider : la touche Suppr sur la sélection.
                self.touches(ctx, &["Delete".to_string()]).await
            } else if let Some(s) = self.stop() {
                Err(Tentative::refus(
                    Code::Stop,
                    format!("ARRÊTÉ : {s} — rien n'est saisi (STOP relu au moment du geste)"),
                ))
            } else {
                match ctx.cdp("Input.insertText", json!({"text": valeur})).await {
                    Ok(_) => Ok(()),
                    Err(e) => Err(echec_du_geste(
                        &masquer(e, secret),
                        "insertion du texte",
                        false,
                    )),
                }
            };
            if let Err(t) = r {
                return t;
            }
        }
        // Relecture : conforme, ou inchangée après stabilité, ou autre chose (partiel).
        let (v, stable) = attendre_etat(
            || {
                let a = attendu.clone();
                async move {
                    ctx.noeud(CHAMP, &[a, json!(mode_js), json!(lv0)])
                        .await
                        .ok()
                        .map(|v| {
                            (
                                v["egal"] == json!(true),
                                v["lv"].as_u64().unwrap_or(0),
                                v["h"].clone(),
                            )
                        })
                }
            },
            |(egal, _, _)| *egal,
            ctx.echeance,
        )
        .await;
        let comment = if par_valeur {
            "valeur posée"
        } else {
            "Input.insertText"
        };
        let mut t = match v {
            Some((true, lv, _)) => {
                let detail = if secret {
                    format!("longueur relue conforme ({lv} caractère(s)), valeur jamais relue")
                } else {
                    format!("valeur relue conforme ({lv} caractère(s))")
                };
                Tentative::envoye(Effet::Verifie, comment).avec_preuve("relu", detail)
            }
            Some((false, lv, h)) if stable && lv == lv0 && h == h0 => Tentative::envoye(
                Effet::SansEffetProbable,
                format!("{comment} : valeur relue inchangée après stabilité"),
            ),
            Some((false, lv, _)) if stable => Tentative::envoye(
                Effet::Partiel,
                format!("{comment} : valeur relue non conforme ({lv} caractère(s) au lieu de {n_attendu})"),
            ),
            _ => Tentative::envoye(Effet::EnvoyeNonVerifie, format!("{comment} : valeur non relue avant l'échéance")),
        };
        t.preuves.extend(preuves);
        // La touche de validation ne part que sur une saisie conforme (carte 04 L121).
        if let (Some(k), Effet::Verifie) = (options.puis.as_deref(), t.effet) {
            match self.touches(ctx, &[k.to_string()]).await {
                Ok(()) => t.preuves.push(Preuve::new(
                    "puis",
                    format!("touche {k} envoyée après la saisie conforme"),
                )),
                Err(e) => {
                    t.effet = Effet::Partiel;
                    t.raison = format!("{comment}, mais la touche {k} : {}", e.raison);
                    if e.livraison == ecran_commun::Livraison::PeutEtreEnvoye {
                        t.livraison = e.livraison;
                    }
                }
            }
        }
        t
    }

    /// Envoie des combinaisons de touches à la page (le focus est déjà là où il faut). STOP relu entre deux.
    async fn touches(&self, ctx: &Ctx, combos: &[String]) -> Result<(), Tentative> {
        let mut parti = false;
        for (i, c) in combos.iter().enumerate() {
            // STOP relu avant CHAQUE combinaison, la première comprise : la touche finale d'un `remplir --entree` ne
            // part jamais après un STOP tombé pendant la saisie ou la relecture (L012).
            if let Some(s) = self.stop() {
                if i == 0 {
                    return Err(Tentative::refus(
                        Code::Stop,
                        format!("ARRÊTÉ : {s} — touche NON envoyée"),
                    ));
                }
                return Err(Tentative::envoye(
                    Effet::Partiel,
                    format!(
                        "STOP vu après {i} combinaison(s) sur {} ({s})",
                        combos.len()
                    ),
                ));
            }
            let (bits, mods, touche) = match combinaison(c) {
                Ok(x) => x,
                Err(m) if !parti => return Err(Tentative::refus(Code::Usage, m)),
                Err(m) => return Err(Tentative::envoye(Effet::Partiel, m)),
            };
            let bit_de = |k: &str| match k {
                "Alt" => 1,
                "Control" => 2,
                "Meta" => 4,
                _ => 8,
            };
            let mut evs = vec![];
            let mut cumul = 0;
            for m in &mods {
                cumul |= bit_de(&m.key);
                evs.push(json!({"type": "rawKeyDown", "key": m.key, "code": m.code, "windowsVirtualKeyCode": m.vk, "nativeVirtualKeyCode": m.vk, "modifiers": cumul}));
            }
            match &touche.texte {
                Some(tx) => evs.push(json!({"type": "keyDown", "key": touche.key, "code": touche.code, "windowsVirtualKeyCode": touche.vk, "nativeVirtualKeyCode": touche.vk, "modifiers": bits, "text": tx, "unmodifiedText": tx})),
                None => evs.push(json!({"type": "rawKeyDown", "key": touche.key, "code": touche.code, "windowsVirtualKeyCode": touche.vk, "nativeVirtualKeyCode": touche.vk, "modifiers": bits})),
            }
            evs.push(json!({"type": "keyUp", "key": touche.key, "code": touche.code, "windowsVirtualKeyCode": touche.vk, "nativeVirtualKeyCode": touche.vk, "modifiers": bits}));
            for m in mods.iter().rev() {
                cumul &= !bit_de(&m.key);
                evs.push(json!({"type": "keyUp", "key": m.key, "code": m.code, "windowsVirtualKeyCode": m.vk, "nativeVirtualKeyCode": m.vk, "modifiers": cumul}));
            }
            for ev in evs {
                if let Err(e) = ctx.cdp("Input.dispatchKeyEvent", ev).await {
                    return Err(echec_du_geste(&e, &format!("touche {c}"), parti));
                }
                parti = true;
            }
        }
        Ok(())
    }

    async fn touche(&self, ctx: &Ctx, combos: &[String]) -> Tentative {
        if combos.is_empty() {
            return Tentative::refus(Code::Usage, "aucune touche");
        }
        for c in combos {
            if let Err(m) = combinaison(c) {
                return Tentative::refus(Code::Usage, m);
            }
        }
        if let Err(e) = ctx
            .cdp(
                "DOM.focus",
                json!({"backendNodeId": self.noeud_du_controle(ctx).await}),
            )
            .await
        {
            return Tentative::non_envoye(format!("le nœud ne prend pas le focus : {e}"));
        }
        if ctx.noeud(A_LE_FOCUS, &[]).await.ok() != Some(json!(true)) {
            return Tentative::non_envoye("focus non relu sur le nœud : aucune touche envoyée (jamais « là où est le focus »)");
        }
        let avant = ctx.sonde().await;
        let mut rx = ctx.page.ecouter();
        let mut vu = Vu::default();
        if let Err(t) = self.touches(ctx, combos).await {
            return vu.joindre(t);
        }
        let (effet, preuves) = self
            .guetter(ctx, avant.as_ref(), None, &mut rx, &mut vu)
            .await;
        let mut t = Tentative::envoye(
            effet,
            format!("touche(s) {} (Input.dispatchKeyEvent)", combos.join(" ")),
        );
        t.preuves = preuves;
        t.preuves.push(Preuve::new(
            "focus",
            "focus relu sur le nœud avant les touches",
        ));
        vu.joindre(t)
    }

    async fn choisir(&self, ctx: &Ctx, option: &str, options: &Options) -> Tentative {
        let l = match ctx.lire_avant(LISTE, &[json!(option)], "liste").await {
            Ok(v) => v,
            Err(t) => return t,
        };
        if l["inactif"] == json!(true) {
            return Tentative::refus(Code::Introuvable, "liste inactive (désactivée)");
        }
        match l["genre"].as_str().unwrap_or("") {
            "natif" => {
                if let Some(err) = l["err"].as_str() {
                    let liste: Vec<String> = l["liste"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(|s| format!("« {s} »")))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut t = Tentative::refus(
                        Code::Introuvable,
                        match err {
                            "ambigu" => format!("option « {option} » ambiguë dans la liste"),
                            "inactive" => format!("option « {option} » inactive"),
                            _ => format!("option « {option} » absente de la liste"),
                        },
                    );
                    if !liste.is_empty() {
                        t = t.avec_preuve("options", liste.join(", "));
                    }
                    return t;
                }
                let Some(i) = l["i"].as_u64() else {
                    return Tentative::non_envoye("rang de l'option illisible");
                };
                if l["deja"] == json!(true) {
                    return Tentative::deja_fait(format!("« {option} » déjà choisie, aucun geste"));
                }
                match ctx.noeud(CHOISIR_NATIF, &[json!(i)]).await {
                    Ok(r) if r["ok"] == json!(true) => {}
                    Ok(r) if r["etape"].as_u64() == Some(0) => {
                        return Tentative::non_envoye("la liste a refusé l'option (rien de changé)")
                    }
                    Ok(_) => {
                        return Tentative::envoye(
                            Effet::Partiel,
                            "option posée, événements incomplets",
                        )
                    }
                    Err(e) => return echec_du_geste(&e, "choix de l'option", false),
                }
                let (v, stable) = attendre_etat(
                    || async move {
                        ctx.noeud(LISTE, &[json!(option)])
                            .await
                            .ok()
                            .map(|v| v["deja"] == json!(true))
                    },
                    |d| *d,
                    ctx.echeance,
                )
                .await;
                match (v, stable) {
                    (Some(true), _) => Tentative::envoye(
                        Effet::Verifie,
                        "option choisie par le DOM (événements input et change)",
                    )
                    .avec_preuve("relu", format!("« {option} » relue choisie")),
                    (Some(false), true) => Tentative::envoye(
                        Effet::SansEffetProbable,
                        "option posée, relue non choisie après stabilité",
                    ),
                    _ => Tentative::envoye(Effet::EnvoyeNonVerifie, "option posée, non relue"),
                }
            }
            "maison" => self.choisir_maison(ctx, option, &l, options).await,
            _ => Tentative::refus(Code::Usage, "ce n'est pas une liste"),
        }
    }

    /// Liste maison : la dérouler par un vrai clic (si repliée), puis cliquer l'option, puis relire la liste.
    async fn choisir_maison(
        &self,
        ctx: &Ctx,
        option: &str,
        l: &Value,
        options: &Options,
    ) -> Tentative {
        if l["deja"] == json!(true) {
            return Tentative::deja_fait(format!(
                "« {option} » déjà affichée par la liste, aucun geste"
            ));
        }
        let mut preuves = vec![];
        let mut apparus = vec![];
        let mut ouverte_par_nous = false;
        if l["deplie"] != json!(true) {
            let t = self.clic(ctx, Bouton::Gauche, 1, options, false).await;
            if t.livraison != ecran_commun::Livraison::Envoye {
                return t;
            }
            ouverte_par_nous = true;
            preuves.push(Preuve::new("liste", "liste dépliée par un vrai clic"));
            apparus.extend(t.apparus);
        }
        // L'option apparaît (popover, animation) : on la guette jusqu'à 1,5 s.
        let fin = (Instant::now() + Duration::from_millis(1500)).min(ctx.echeance);
        let mut derniere = Value::Null;
        loop {
            if let Ok(v) = ctx.noeud(OPTIONS, &[json!(option), json!(false)]).await {
                if v["trouve"] == json!(true) {
                    derniere = v;
                    break;
                }
                derniere = v;
            }
            if Instant::now() + PAS >= fin {
                break;
            }
            tokio::time::sleep(PAS).await;
        }
        if derniere["trouve"] != json!(true) {
            let liste: Vec<String> = derniere["liste"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| format!("« {s} »")))
                        .collect()
                })
                .unwrap_or_default();
            if ouverte_par_nous {
                let _ = self.touches(ctx, &["Escape".to_string()]).await;
                preuves.push(Preuve::new("liste", "refermée par Échap"));
            }
            let raison = if derniere["ambigu"] == json!(true) {
                format!("option « {option} » ambiguë dans la liste")
            } else {
                format!(
                    "option « {option} » introuvable parmi {} option(s) visibles",
                    derniere["n"].as_u64().unwrap_or(0)
                )
            };
            let mut t = if ouverte_par_nous {
                Tentative::envoye(Effet::Partiel, raison)
            } else {
                Tentative::refus(Code::Introuvable, raison)
            };
            if !liste.is_empty() {
                preuves.push(Preuve::new("options", liste.join(", ")));
            }
            t.preuves = preuves;
            t.apparus = apparus;
            return t;
        }
        // L'option elle-même : un objet distant du même groupe, cliqué comme tout nœud.
        let r = ctx
            .cdp(
                "Runtime.callFunctionOn",
                json!({"objectId": ctx.objet, "functionDeclaration": fonction(OPTIONS), "arguments": [{"value": option}, {"value": true}],
                       "returnByValue": false, "silent": true, "objectGroup": ctx.groupe}),
            )
            .await;
        let Some(o) = r
            .ok()
            .and_then(|v| v["result"]["objectId"].as_str().map(|s| s.to_string()))
        else {
            return Tentative::envoye(
                Effet::Partiel,
                format!("liste dépliée, option « {option} » perdue avant le clic"),
            );
        };
        let bid = ctx
            .cdp("DOM.describeNode", json!({"objectId": o}))
            .await
            .ok()
            .and_then(|d| d["node"]["backendNodeId"].as_i64());
        let Some(bid) = bid else {
            return Tentative::envoye(Effet::Partiel, "liste dépliée, option illisible");
        };
        let sous = Ctx {
            page: ctx.page.clone(),
            sommet: ctx.sommet.clone(),
            cadre_local: ctx.cadre_local,
            cle: Cle {
                noeud: bid,
                ..ctx.cle.clone()
            },
            objet: o,
            groupe: ctx.groupe.clone(),
            echeance: ctx.echeance,
        };
        let t = self.clic(&sous, Bouton::Gauche, 1, options, false).await;
        preuves.extend(t.preuves.clone());
        apparus.extend(t.apparus.clone());
        if t.livraison != ecran_commun::Livraison::Envoye {
            // Le premier clic (dérouler) est parti : jamais « rien n'est parti ».
            let mut r = if ouverte_par_nous && t.livraison == ecran_commun::Livraison::NonEnvoye {
                Tentative::envoye(
                    Effet::Partiel,
                    format!("liste dépliée, mais l'option : {}", t.raison),
                )
            } else {
                t
            };
            r.preuves = preuves;
            r.apparus = apparus;
            return r;
        }
        let (v, stable) = attendre_etat(
            || async move {
                ctx.noeud(LISTE, &[json!(option)])
                    .await
                    .ok()
                    .map(|v| v["deja"] == json!(true))
            },
            |d| *d,
            ctx.echeance,
        )
        .await;
        let mut r = match (v, stable) {
            (Some(true), _) => {
                Tentative::envoye(Effet::Verifie, "option cliquée dans la liste maison")
                    .avec_preuve("relu", format!("la liste affiche « {option} »"))
            }
            (Some(false), true) => Tentative::envoye(
                Effet::SansEffetProbable,
                "option cliquée, la liste n'affiche pas le choix après stabilité",
            ),
            _ => Tentative::envoye(Effet::EnvoyeNonVerifie, "option cliquée, liste non relue"),
        };
        r.preuves.extend(preuves);
        r.apparus = apparus;
        r
    }

    async fn regler(&self, ctx: &Ctx, valeur: f64) -> Tentative {
        if !valeur.is_finite() {
            return Tentative::refus(Code::Usage, "valeur invalide");
        }
        let r = match ctx.lire_avant(REGLAGE, &[json!(valeur)], "curseur").await {
            Ok(v) => v,
            Err(t) => return t,
        };
        let genre = r["genre"].as_str().unwrap_or("autre").to_string();
        if genre == "autre" || genre == "absent" {
            return Tentative::refus(Code::Usage, "ce n'est ni un curseur ni un compteur");
        }
        if r["inactif"] == json!(true) || r["ro"] == json!(true) {
            return Tentative::refus(Code::Introuvable, "curseur inactif ou en lecture seule");
        }
        if r["hors"] == json!(true) {
            return Tentative::refus(
                Code::Usage,
                format!(
                    "{valeur} hors des bornes [{}, {}]",
                    r["min"]
                        .as_f64()
                        .map(|x| x.to_string())
                        .unwrap_or("—".into()),
                    r["max"]
                        .as_f64()
                        .map(|x| x.to_string())
                        .unwrap_or("—".into())
                ),
            );
        }
        let cible = r["cible"].as_f64().unwrap_or(valeur);
        let courant = r["courant"].as_f64();
        if courant.map(|c| (c - cible).abs() < 1e-9).unwrap_or(false) {
            return Tentative::deja_fait(format!("déjà à {cible}, aucun geste"));
        }
        let lire = || async move {
            ctx.noeud(REGLAGE, &[json!(valeur)])
                .await
                .ok()
                .and_then(|v| v["courant"].as_f64())
        };
        if genre == "aria" {
            return self.regler_aux_fleches(ctx, cible, courant).await;
        }
        match ctx
            .noeud(DONNER_VALEUR, &[json!(cible.to_string()), json!(genre)])
            .await
        {
            Ok(x) if x["ok"] == json!(true) => {}
            Ok(x) if x["etape"].as_u64() == Some(0) => {
                return Tentative::non_envoye("valeur refusée par le curseur (rien de changé)")
            }
            Ok(_) => {
                return Tentative::envoye(Effet::Partiel, "valeur posée, événements incomplets")
            }
            Err(e) => return echec_du_geste(&e, "valeur du curseur", false),
        }
        let (v, stable) =
            attendre_etat(lire, |c: &f64| (c - cible).abs() < 1e-9, ctx.echeance).await;
        match (v, stable) {
            (Some(c), _) if (c - cible).abs() < 1e-9 => Tentative::envoye(
                Effet::Verifie,
                "valeur posée, événements input et change émis",
            )
            .avec_preuve("relu", format!("relu à {c}")),
            (Some(c), true) if courant == Some(c) => Tentative::envoye(
                Effet::SansEffetProbable,
                "valeur posée, relue inchangée après stabilité",
            ),
            (Some(c), true) => {
                Tentative::envoye(Effet::Partiel, format!("relu à {c} au lieu de {cible}"))
            }
            _ => Tentative::envoye(Effet::EnvoyeNonVerifie, "valeur posée, non relue"),
        }
    }

    /// Curseur ARIA (maison) : focus, puis flèches une à une en relisant `aria-valuenow`, jusqu'à la cible.
    async fn regler_aux_fleches(&self, ctx: &Ctx, cible: f64, courant: Option<f64>) -> Tentative {
        let Some(mut c) = courant else {
            return Tentative::non_envoye("curseur sans valeur lisible (aria-valuenow)");
        };
        if let Err(e) = ctx
            .cdp(
                "DOM.focus",
                json!({"backendNodeId": self.noeud_du_controle(ctx).await}),
            )
            .await
        {
            return Tentative::non_envoye(format!("le curseur ne prend pas le focus : {e}"));
        }
        if ctx.noeud(A_LE_FOCUS, &[]).await.ok() != Some(json!(true)) {
            return Tentative::non_envoye("focus non relu sur le curseur : aucune flèche envoyée");
        }
        let mut envoyees = 0;
        let mut immobiles = 0;
        while (c - cible).abs() > 1e-9 && envoyees < 200 {
            if envoyees % 10 == 9 {
                if let Some(s) = self.stop() {
                    return Tentative::envoye(
                        Effet::Partiel,
                        format!("STOP vu après {envoyees} flèche(s) ({s})"),
                    );
                }
            }
            let fleche = if c < cible { "Right" } else { "Left" };
            if let Err(t) = self.touches(ctx, &[fleche.to_string()]).await {
                return if envoyees == 0 {
                    t
                } else {
                    Tentative::envoye(
                        Effet::Partiel,
                        format!("après {envoyees} flèche(s) : {}", t.raison),
                    )
                };
            }
            envoyees += 1;
            tokio::time::sleep(Duration::from_millis(30)).await;
            let n = ctx
                .noeud(REGLAGE, &[json!(cible)])
                .await
                .ok()
                .and_then(|v| v["courant"].as_f64())
                .unwrap_or(c);
            if (n - c).abs() < 1e-9 {
                immobiles += 1;
                if immobiles >= 3 {
                    break;
                }
            } else {
                immobiles = 0;
            }
            // Dépassement : le pas ne tombe pas sur la cible.
            if (c < cible && n > cible) || (c > cible && n < cible) {
                return Tentative::envoye(
                    Effet::Partiel,
                    format!("le pas du curseur saute la cible : relu à {n} au lieu de {cible}"),
                );
            }
            c = n;
        }
        if (c - cible).abs() < 1e-9 {
            Tentative::envoye(Effet::Verifie, format!("{envoyees} flèche(s) envoyée(s)"))
                .avec_preuve("relu", format!("relu à {c}"))
        } else if courant == Some(c) {
            Tentative::envoye(
                Effet::SansEffetProbable,
                format!("{envoyees} flèche(s) envoyée(s), valeur inchangée"),
            )
        } else {
            Tentative::envoye(
                Effet::Partiel,
                format!("{envoyees} flèche(s) : relu à {c} au lieu de {cible}"),
            )
        }
    }

    async fn defiler(&self, ctx: &Ctx, sens: Sens, quantite: u32) -> Tentative {
        let q = quantite.clamp(1, 50) as f64;
        let vertical = matches!(sens, Sens::Haut | Sens::Bas);
        let (dx, dy) = match sens {
            Sens::Haut => (0.0, -q * PIXELS_PAR_CRAN),
            Sens::Bas => (0.0, q * PIXELS_PAR_CRAN),
            Sens::Gauche => (-q * PIXELS_PAR_CRAN, 0.0),
            Sens::Droite => (q * PIXELS_PAR_CRAN, 0.0),
        };
        let (x, y, preuves) = match self.point(ctx).await {
            Ok(p) => p,
            Err(t) => return t,
        };
        let avant = ctx.noeud(DEFILEMENT, &[json!(vertical)]).await.ok();
        let ev = json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": 0, "pointerType": "mouse"});
        if let Err(e) = ctx
            .sommet
            .appeler_suivi("Input.dispatchMouseEvent", ev, ctx.echeance)
            .await
        {
            return echec_du_geste(&e, "molette", false);
        }
        let (v, stable) = attendre_etat(
            || async move {
                ctx.noeud(DEFILEMENT, &[json!(vertical)])
                    .await
                    .ok()
                    .filter(|v| !v.is_null())
            },
            |v| avant.as_ref().map(|a| a != v).unwrap_or(false),
            ctx.echeance,
        )
        .await;
        let mut t = match (v, avant.as_ref()) {
            (Some(b), Some(a)) if &b != a => {
                let d = |v: &Value, i: usize| v.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
                Tentative::envoye(Effet::Verifie, format!("molette : {q} cran(s)")).avec_preuve(
                    "relu",
                    format!(
                        "défilé de {:.0} px",
                        (d(&b, 0) - d(a, 0)).abs() + (d(&b, 1) - d(a, 1)).abs()
                    ),
                )
            }
            (Some(_), Some(_)) if stable => Tentative::envoye(
                Effet::SansEffetProbable,
                "molette envoyée : rien n'a défilé (déjà au bout ?)",
            ),
            _ => Tentative::envoye(
                Effet::EnvoyeNonVerifie,
                format!("molette : {q} cran(s), défilement non relu"),
            ),
        };
        t.preuves.extend(preuves);
        t
    }

    async fn montrer(&self, ctx: &Ctx) -> Tentative {
        match ctx.noeud(EN_VUE, &[]).await {
            Ok(Value::Bool(true)) => return Tentative::deja_fait("déjà dans la vue, aucun geste"),
            Ok(_) => {}
            Err(e) => return Tentative::non_envoye(format!("position illisible : {e}")),
        }
        if let Err(e) = ctx
            .cdp(
                "DOM.scrollIntoViewIfNeeded",
                json!({"backendNodeId": ctx.cle.noeud}),
            )
            .await
        {
            return echec_du_geste(&e, "DOM.scrollIntoViewIfNeeded", false);
        }
        let (v, _) = attendre_etat(
            || async move { ctx.noeud(EN_VUE, &[]).await.ok().map(|v| v == json!(true)) },
            |v| *v,
            ctx.echeance,
        )
        .await;
        if v == Some(true) {
            Tentative::envoye(Effet::Verifie, "DOM.scrollIntoViewIfNeeded")
                .avec_preuve("relu", "le nœud est dans la vue")
        } else {
            Tentative::envoye(
                Effet::SansEffetProbable,
                "défilement demandé, nœud toujours hors de la vue",
            )
        }
    }

    async fn lire(&self, ctx: &Ctx) -> Tentative {
        match ctx.noeud(TEXTE, &[json!(4000)]).await {
            Ok(v) => {
                let n = v[0].as_u64().unwrap_or(0);
                let texte = v[1].as_str().unwrap_or("").to_string();
                let mut t = lecture_reussie(format!("lu par DevTools ({n} caractère(s))"));
                t.lu = Some(texte);
                t
            }
            Err(e) => Tentative::non_envoye(format!("texte illisible : {e}")),
        }
    }

    async fn faire_sur(&self, ctx: &Ctx, geste: &Geste, options: &Options) -> Tentative {
        match geste {
            Geste::Cliquer { bouton, nombre } => {
                self.clic(ctx, *bouton, *nombre, options, false).await
            }
            Geste::Survoler => self.clic(ctx, Bouton::Gauche, 0, options, true).await,
            Geste::Remplir {
                valeur,
                secret,
                mode,
                multiligne,
            } => {
                let Some(v) = valeur.texte() else {
                    return Tentative::refus(Code::Usage, "valeur non lue (--stdin)");
                };
                self.remplir(ctx, v, *secret, *mode, *multiligne, options, false)
                    .await
            }
            Geste::Taper { texte } => match texte {
                Saisie::Texte(v) => {
                    self.remplir(ctx, v, false, ModeRemplir::Ajouter, true, options, true)
                        .await
                }
                Saisie::Stdin => Tentative::refus(Code::Usage, "texte non lu (--stdin)"),
            },
            Geste::Cocher => self.cocher(ctx, true, options).await,
            Geste::Decocher => self.cocher(ctx, false, options).await,
            Geste::Choisir { option } => self.choisir(ctx, option, options).await,
            Geste::Regler { valeur } => self.regler(ctx, *valeur).await,
            Geste::Defiler { sens, quantite } => self.defiler(ctx, *sens, *quantite).await,
            Geste::Montrer => self.montrer(ctx).await,
            Geste::Touche { combos } => self.touche(ctx, combos).await,
            Geste::Lire => self.lire(ctx).await,
            Geste::Glisser { .. } => Tentative::non_envoye("glisser passe par la vraie souris"),
            Geste::Attendre { .. } => Tentative::non_envoye("attendre n'est pas un geste DevTools"),
        }
    }
}

/// Une lecture réussie : rien n'est envoyé à l'application, le texte est relu.
fn lecture_reussie(raison: String) -> Tentative {
    let mut t = Tentative::non_envoye(raison);
    t.effet = Effet::Verifie;
    t
}

/// Relit `lire()` jusqu'à ce que `voulu` soit vrai (rend aussitôt : un changement relu est une preuve), ou jusqu'à
/// `LECTURES_EGALES` lectures égales couvrant `STABILITE` (alors `stable` vrai : « inchangé » peut se conclure), ou
/// jusqu'à l'échéance (alors `stable` faux : rien ne se conclut).
async fn attendre_etat<T, F, Fu, P>(mut lire: F, voulu: P, echeance: Instant) -> (Option<T>, bool)
where
    T: PartialEq + Clone,
    F: FnMut() -> Fu,
    Fu: std::future::Future<Output = Option<T>>,
    P: Fn(&T) -> bool,
{
    let debut = Instant::now();
    let mut derniere: Option<T> = None;
    let mut egales = 0usize;
    loop {
        let v = match tokio::time::timeout_at(echeance, lire()).await {
            Ok(v) => v,
            Err(_) => return (derniere, false),
        };
        if let Some(x) = &v {
            if voulu(x) {
                return (v, true);
            }
        }
        if v.is_some() && v == derniere {
            egales += 1;
        } else {
            egales = 1;
            derniere = v;
        }
        if derniere.is_some() && egales >= LECTURES_EGALES && debut.elapsed() >= STABILITE {
            return (derniere, true);
        }
        if Instant::now() + PAS >= echeance {
            return (derniere, false);
        }
        tokio::time::sleep(PAS).await;
    }
}

impl Agir for BarreauDevtools {
    fn barreau(&self) -> Barreau {
        Barreau::A2Devtools
    }

    /// A2. Clé non `devtools|…`, page fermée, connexion ou document changés, nœud disparu : `non_envoye` (rien n'est
    /// parti). Les objets distants du geste sont libérés à la fin.
    fn faire<'a>(
        &'a self,
        geste: &'a Geste,
        cible: &'a Candidat,
        options: &'a Options,
        echeance: Instant,
    ) -> Fut<'a, Tentative> {
        Box::pin(async move {
            if let Geste::Glisser { .. } = geste {
                return Tentative::non_envoye("glisser passe par la vraie souris");
            }
            // Un champ rempli en secret (par n'importe quel barreau), ou dont le nom dit qu'il est secret : son texte
            // n'est jamais rendu, seulement des puces de la même longueur (comme un `type=password`).
            let masquer = if let Geste::Lire = geste {
                let note = match cible.cle.as_deref() {
                    Some(k) => self.partage.read().await.secrets.contains(k),
                    None => false,
                };
                note || crate::arbre::nom_de_secret(&cible.nom)
            } else {
                false
            };
            let ctx = match self.ouvrir(cible, echeance).await {
                Ok(c) => c,
                Err(t) => return t,
            };
            let mut t = self.faire_sur(&ctx, geste, options).await;
            if masquer {
                t.lu = t.lu.map(|v| "•".repeat(v.chars().count()));
            }
            liberer(&ctx.page, &ctx.groupe, echeance).await;
            t
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cle_aller_retour() {
        let s = "devtools|9350|ABC|c0ffee|F1|L1|7|42";
        let c = Cle::lire(s).expect("clé");
        assert_eq!(c.port, 9350);
        assert_eq!(c.noeud, 42);
        assert_eq!(c.racine, 7);
        assert_eq!(c.ecrire(), s);
        for mauvaise in [
            ":1.42/org/a11y/atspi/accessible/1",
            "devtools|9350|ABC|c|F|L|7",
            "devtools|x|ABC|c|F|L|7|42",
            "devtools|9350||c|F|L|7|42",
            "ocr|1|2|3|4|5|6|7",
        ] {
            assert_eq!(Cle::lire(mauvaise), None, "{mauvaise}");
        }
    }

    #[test]
    fn modificateurs_et_combinaisons() {
        assert_eq!(modificateurs(&["ctrl".into(), "shift".into()]), Ok(10));
        assert!(modificateurs(&["hyper".into()]).is_err());
        let (bits, mods, k) = combinaison("ctrl+a").expect("ctrl+a");
        assert_eq!(bits, 2);
        assert_eq!(mods.len(), 1);
        assert_eq!(k.key, "a");
        assert_eq!(k.texte, None, "un raccourci ne tape pas de texte");
        let (_, _, k) = combinaison("shift+a").expect("shift+a");
        assert_eq!(k.key, "A");
        assert_eq!(k.texte.as_deref(), Some("A"));
        let (_, _, k) = combinaison("Return").expect("Return");
        assert_eq!(
            (k.key.as_str(), k.vk, k.texte.as_deref()),
            ("Enter", 13, Some("\r"))
        );
        let (_, _, k) = combinaison("BackSpace").expect("BackSpace");
        assert_eq!(k.vk, 8);
        let (_, _, k) = combinaison("F5").expect("F5");
        assert_eq!((k.key.as_str(), k.vk), ("F5", 116));
        let (_, _, k) = combinaison("comma").expect("comma");
        assert_eq!(k.key, ",");
        assert!(combinaison("ctrl+").is_err());
        assert!(combinaison("ctrl+Bidule").is_err());
        assert!(combinaison("hyper+a").is_err());
    }

    #[test]
    fn suite_d_evenements_d_un_double_clic() {
        let v = evenements_clic(10.0, 20.0, Bouton::Gauche, 2, 0);
        let types: Vec<&str> = v.iter().map(|e| e["type"].as_str().unwrap_or("")).collect();
        assert_eq!(
            types,
            [
                "mouseMoved",
                "mousePressed",
                "mouseReleased",
                "mousePressed",
                "mouseReleased"
            ]
        );
        assert_eq!(v[3]["clickCount"], json!(2));
        let d = evenements_clic(1.0, 1.0, Bouton::Droit, 1, 2);
        assert_eq!(d[1]["button"], json!("right"));
        assert_eq!(d[1]["buttons"], json!(2));
        assert_eq!(d[1]["modifiers"], json!(2));
    }

    #[test]
    fn differences_sans_valeur() {
        let a = json!({"co": true, "v": 1, "lv": 0, "ch": false, "url": "file:///a", "si": null, "ac": null, "ap": null, "ax": "false", "as": null});
        let mut b = a.clone();
        assert!(differences(&a, &b).is_empty());
        b["ch"] = json!(true);
        b["v"] = json!(99);
        b["lv"] = json!(6);
        b["ax"] = json!("true");
        let d = differences(&a, &b).join(" | ");
        assert!(d.contains("coché"), "{d}");
        assert!(d.contains("0 → 6 caractère"), "{d}");
        assert!(d.contains("aria-expanded : false → true"), "{d}");
        let parti = json!({"co": false});
        assert_eq!(
            differences(&a, &parti),
            vec!["le nœud a quitté la page".to_string()]
        );
    }

    #[test]
    fn adresse_sans_requete() {
        assert_eq!(
            adresse_courte("https://x.fr/a/b?jeton=SECRET#f"),
            "https://x.fr/a/b"
        );
        let longue = format!("https://x.fr/{}", "a".repeat(200));
        assert!(adresse_courte(&longue).ends_with('…'));
    }

    #[test]
    fn evenements_de_page_relevés() {
        let mut vu = Vu::default();
        assert!(vu.rien());
        vu.noter(&json!({"method": "Page.javascriptDialogOpening", "params": {"type": "confirm", "message": "Sûr ?"}}));
        vu.noter(&json!({"method": "Page.windowOpen", "params": {"url": "file:///b.html?x=1"}}));
        vu.noter(&json!({"method": "Page.frameNavigated", "params": {"frame": {"id": "f2", "parentId": "f1", "url": "about:blank"}}}));
        assert_eq!(
            vu.navigation, None,
            "un cadre qui navigue n'est pas la page"
        );
        let t = vu.joindre(Tentative::envoye(Effet::Verifie, "clic"));
        assert_eq!(t.apparus.len(), 2);
        assert_eq!(t.apparus[0].genre, "dialogue");
        assert!(t.apparus[0].titre.contains("Sûr ?"));
        assert_eq!(t.apparus[1].titre, "file:///b.html");
        assert!(t
            .preuves
            .iter()
            .any(|p| p.detail.contains("ni acceptée ni refusée")));
    }

    #[test]
    fn candidats_de_la_page_avec_zone_et_fenetre() {
        let infos = vec![
            json!({"nom": "Valider", "role": "bouton", "etats": [], "contexte": "", "exact": true, "boite": [100, 200, 80, 30]}),
            json!({"nom": "Valider la commande", "role": "bouton", "etats": ["hors vue"], "contexte": "ligne « A »", "exact": false, "boite": [900, 900, 80, 30]}),
        ];
        let cles = vec![
            Some("devtools|9350|P|c|F|L|1|5".to_string()),
            Some("devtools|9350|P|c|F|L|1|6".to_string()),
        ];
        let c = candidats_depuis(
            &infos,
            &cles,
            (0x42, "Banc - Google Chrome", "google-chrome"),
            None,
        );
        assert_eq!(c.len(), 2);
        assert_eq!(
            c[0].fenetre.as_deref(),
            Some("Banc - Google Chrome"),
            "fenêtre remplie : garde des fenêtres de l'utilisateur"
        );
        assert_eq!(c[0].wid, Some(0x42));
        assert_eq!(c[0].score, 1.0);
        assert_eq!(c[1].contexte.as_deref(), Some("ligne « A »"));
        assert_eq!(c[0].contexte, None);
        let zone = ecran_commun::Zone {
            x: 0,
            y: 0,
            l: 500,
            h: 500,
        };
        let c = candidats_depuis(&infos, &cles, (1, "t", "a"), Some(zone));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].nom, "Valider");
        // Un élément sans clé (nœud non décrit) n'est jamais rendu.
        let c = candidats_depuis(&infos, &[None, None], (1, "t", "a"), None);
        assert!(c.is_empty());
    }

    #[test]
    fn echec_cdp_et_livraison() {
        let t = echec_du_geste(&EchecCdp::NonEnvoye("x".into()), "clic", false);
        assert_eq!(t.livraison, ecran_commun::Livraison::NonEnvoye);
        let t = echec_du_geste(&EchecCdp::Refuse("x".into()), "clic", false);
        assert_eq!(t.livraison, ecran_commun::Livraison::NonEnvoye);
        let t = echec_du_geste(&EchecCdp::Refuse("x".into()), "clic", true);
        assert_eq!(
            t.livraison,
            ecran_commun::Livraison::PeutEtreEnvoye,
            "après un appui : jamais « rien n'est parti »"
        );
        let t = echec_du_geste(&EchecCdp::Inconnu("délai".into()), "clic", false);
        assert_eq!(t.livraison, ecran_commun::Livraison::PeutEtreEnvoye);
    }

    #[test]
    fn un_secret_ne_laisse_aucun_texte_dans_l_echec() {
        let e = masquer(
            EchecCdp::Refuse("valeur « motdepasse » refusée".into()),
            true,
        );
        assert!(
            matches!(e, EchecCdp::Refuse(_)),
            "la nature de l'échec est gardée"
        );
        assert!(!e.message().contains("motdepasse"));
        let t = echec_du_geste(
            &masquer(EchecCdp::Inconnu("x motdepasse".into()), true),
            "insertion",
            false,
        );
        assert_eq!(t.livraison, ecran_commun::Livraison::PeutEtreEnvoye);
        assert!(!t.raison.contains("motdepasse"));
        let clair = masquer(EchecCdp::Refuse("détail".into()), false);
        assert_eq!(clair.message(), "détail");
    }

    #[tokio::test]
    async fn attendre_etat_rend_aussitot_l_etat_voulu() {
        let debut = Instant::now();
        let (v, ok) = attendre_etat(
            || async { Some(true) },
            |x| *x,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!((v, ok), (Some(true), true));
        assert!(
            debut.elapsed() < STABILITE,
            "un état voulu relu est une preuve, sans attendre"
        );
        let debut = Instant::now();
        let (v, stable) = attendre_etat(
            || async { Some(false) },
            |x| *x,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!((v, stable), (Some(false), true));
        assert!(
            debut.elapsed() >= STABILITE,
            "« inchangé » seulement après stabilité"
        );
        let (_, stable) = attendre_etat(
            || async { Some(false) },
            |x| *x,
            Instant::now() + Duration::from_millis(300),
        )
        .await;
        assert!(!stable, "échéance avant la stabilité : rien ne se conclut");
    }

    #[test]
    fn bibliotheque_js_sans_variable_globale_ni_valeur_rendue() {
        // Le JavaScript ne pose rien dans la page : ni `window.x =`, ni attribut.
        for js in [
            BIB,
            CHERCHER,
            SONDE,
            CHAMP,
            OBSERVER,
            DONNER_VALEUR,
            LISTE,
            OPTIONS,
            REGLAGE,
            TEXTE,
        ] {
            assert!(!js.contains("window.__"), "variable globale");
            assert!(!js.contains("setAttribute"), "attribut posé dans la page");
        }
        // La relecture d'un champ ne rend que longueur, empreinte et booléens ; pas d'empreinte d'un mot de passe.
        assert!(!CHAMP.contains("valeur: v") && !CHAMP.contains("value: v"));
        assert!(CHAMP.contains("motDePasse(e) || mode === 'longueur') ? null"));
        assert!(SONDE.contains("motDePasse(c) ? null : empreinte(v)"));
    }
}
