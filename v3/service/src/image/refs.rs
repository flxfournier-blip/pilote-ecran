//! La table de la dernière vue de chaque lecteur, et les ANCIENNES références qui s'y rapportent : un numéro de
//! `voir` (`12`), une ligne de texte lue (`t12`), un identifiant de la carte (`id:…`).
//!
//! Elles restent acceptées par tous les verbes d'action, sans être enseignées. Le service les RÉSOUT ici, juste
//! avant l'échelle, puis l'action suit le chemin normal :
//! - `12` → l'élément du modèle que `voir` avait numéroté (`eN`) : l'échelle le relit à l'instant (objet toujours
//!   vivant, non recouvert, confirmé sous le point) ; un élément disparu est dit, jamais cliqué à son ancienne place ;
//! - `id:…` → le même `eN` (identifiant, identité ou clé de la carte) ;
//! - `t12` → le centre de la ligne, APRÈS vérification que la fenêtre active est celle de la lecture et que les pixels
//!   de la ligne n'ont pas changé (zone recapturée, écart de 3 % au plus, comme `ecran.py:resoudre_texte`) ; lecture
//!   de plus de 60 s : refus. Pour les gestes au pointeur seulement (cliquer, survoler, défiler, glisser).
//!
//! Jamais un geste sur une vue périmée sans le dire : la réponse porte une ligne « référence : … » (âge de la vue,
//! ce qu'elle désignait), et un avertissement au-delà de 60 s.

use std::collections::HashMap;
use std::sync::Mutex;

use ecran_commun::{Cible, Code, Effet, Enveloppe, Geste, Preuve, Requete};

use crate::agir::gardes;
use crate::pixels::Image;
use crate::pont::Etat;

use super::{args, dessin, Zone, SEUIL_VIEUX};

/// Un élément numéroté par `voir`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementVu {
    pub numero: u32,
    /// Sa référence dans le modèle (`eN`).
    pub id: String,
    pub nom: String,
    pub role: String,
    pub wid: u32,
    pub boite: Zone,
}

/// La liste d'éléments de la dernière `voir` d'un lecteur.
#[derive(Clone, Debug, PartialEq)]
pub struct VueElements {
    /// Instant de la capture (époque Unix).
    pub ts: f64,
    pub wid_actif: Option<u32>,
    pub titre: String,
    pub elements: Vec<ElementVu>,
}

/// Une ligne de texte lue (`tN`).
#[derive(Clone, Debug)]
pub struct LigneVue {
    pub id: String,
    pub texte: String,
    pub boite: Zone,
    pub centre: (i32, i32),
    /// Les pixels de la ligne au moment de la lecture (4 px de marge) et leur origine écran : ce qui permet de
    /// vérifier, avant un geste, qu'elle est toujours là.
    pub temoin: Option<(Image, (i32, i32))>,
}

/// Les lignes de la dernière lecture de texte (`voir` avec OCR, ou `texte`) d'un lecteur.
#[derive(Clone, Debug)]
pub struct VueTexte {
    pub ts: f64,
    pub wid_actif: Option<u32>,
    pub titre: String,
    pub lignes: Vec<LigneVue>,
}

#[derive(Default)]
struct Vues {
    elements: Option<VueElements>,
    texte: Option<VueTexte>,
}

static VUES: Mutex<Option<HashMap<String, Vues>>> = Mutex::new(None);
/// Époque de la dernière action envoyée : une liste d'éléments d'avant ne vaut plus pour `chercher` (L082).
static DERNIERE_ACTION: Mutex<f64> = Mutex::new(0.0);
/// Au plus ce nombre de lecteurs gardés en mémoire (les noms d'agents sont libres).
const LECTEURS_MAX: usize = 32;
/// Au plus ce nombre de lignes gardent leurs pixels témoins.
pub const TEMOINS_MAX: usize = 600;
/// Écart de pixels (en %) au-delà duquel une ligne a « changé ou bougé » (`ecran.py:resoudre_texte`).
const ECART_LIGNE_PCT: f64 = 3.0;

fn avec_vues<T>(lecteur: &str, f: impl FnOnce(&mut Vues) -> T) -> T {
    let mut g = VUES.lock().unwrap_or_else(|e| e.into_inner());
    let table = g.get_or_insert_with(HashMap::new);
    if !table.contains_key(lecteur) && table.len() >= LECTEURS_MAX {
        table.clear();
    }
    f(table.entry(lecteur.to_string()).or_default())
}

pub fn retenir_elements(lecteur: &str, v: VueElements) {
    avec_vues(lecteur, |t| t.elements = Some(v));
}

pub fn retenir_texte(lecteur: &str, v: VueTexte) {
    avec_vues(lecteur, |t| t.texte = Some(v));
}

/// `voir --rapide` : les anciens repères ne valent plus (`invalider_reperes`).
pub fn oublier(lecteur: &str) {
    avec_vues(lecteur, |t| *t = Vues::default());
}

pub fn elements(lecteur: &str) -> Option<VueElements> {
    avec_vues(lecteur, |t| t.elements.clone())
}

/// Le nombre de lignes de la dernière lecture, son âge, sa fenêtre — et la ligne demandée, si elle existe.
pub fn ligne(lecteur: &str, id: &str) -> Option<(VueTexte, Option<LigneVue>)> {
    avec_vues(lecteur, |t| {
        t.texte.as_ref().map(|v| {
            let l = v.lignes.iter().find(|l| l.id == id).cloned();
            // L'en-tête seulement : les pixels des autres lignes ne sont pas recopiés.
            let tete = VueTexte {
                ts: v.ts,
                wid_actif: v.wid_actif,
                titre: v.titre.clone(),
                lignes: v.lignes.iter().map(LigneVue::sans_temoin).collect(),
            };
            (tete, l)
        })
    })
}

impl LigneVue {
    fn sans_temoin(&self) -> LigneVue {
        LigneVue {
            id: self.id.clone(),
            texte: self.texte.clone(),
            boite: self.boite,
            centre: self.centre,
            temoin: None,
        }
    }
}

pub fn noter_action() {
    *DERNIERE_ACTION.lock().unwrap_or_else(|e| e.into_inner()) = super::maintenant();
}

pub fn derniere_action() -> f64 {
    *DERNIERE_ACTION.lock().unwrap_or_else(|e| e.into_inner())
}

/// Pourquoi une ancienne référence ne peut pas être suivie.
#[derive(Clone, Debug, PartialEq)]
pub struct Echec {
    pub code: Code,
    pub message: String,
    pub suite: Option<String>,
}

impl Echec {
    fn usage(message: impl Into<String>, suite: &str) -> Self {
        Echec {
            code: Code::Usage,
            message: message.into(),
            suite: Some(suite.into()),
        }
    }

    fn perimee(message: impl Into<String>, suite: &str) -> Self {
        Echec {
            code: Code::Introuvable,
            message: message.into(),
            suite: Some(suite.into()),
        }
    }
}

/// Un numéro de `voir` → l'élément numéroté et la note à joindre à la réponse.
pub fn resoudre_numero(
    lecteur: &str,
    brute: &str,
    maintenant: f64,
) -> Result<(ElementVu, String), Echec> {
    let Some(v) = elements(lecteur) else {
        return Err(Echec::usage(
            format!("{brute} : pas de liste d'éléments — lance d'abord `ecran voir`"),
            "`ecran regard` donne des références eN qui se passent de vue préalable",
        ));
    };
    let n: u32 = brute.parse().unwrap_or(0);
    let Some(e) = v.elements.iter().find(|e| e.numero == n) else {
        return Err(Echec::usage(
            format!("élément {brute} inconnu (1…{})", v.elements.len()),
            "refais `ecran voir` (ou `ecran regard` pour des références eN)",
        ));
    };
    let age = (maintenant - v.ts).max(0.0);
    let mut note = format!(
        "n° {brute} de la vue d'il y a {} s = {} « {} » ({})",
        age as i64, e.role, e.nom, e.id
    );
    if age > SEUIL_VIEUX {
        note.push_str(&format!(
            " — ⚠ vue vieille de {} s, l'écran a pu changer : l'élément est relu à l'instant, sinon refusé",
            age as i64
        ));
    }
    Ok((e.clone(), note))
}

/// Une ligne `tN` → son centre, après vérification qu'elle est toujours là.
pub async fn resoudre_ligne(
    e: &Etat,
    lecteur: &str,
    id: &str,
) -> Result<((i32, i32), String), Echec> {
    const RELIS: &str =
        "relis (`ecran texte` ou `ecran voir`), ou vise le libellé : `ecran cliquer @\"texte\"`";
    let Some((vue, ligne)) = ligne(lecteur, id) else {
        return Err(Echec::usage(
            format!("{id} : pas de lignes lues — lance d'abord `ecran texte` ou `ecran voir`"),
            "`ecran cliquer @\"texte\"` cherche le libellé à l'instant, sans lecture préalable",
        ));
    };
    let age = (super::maintenant() - vue.ts).max(0.0);
    if age > SEUIL_VIEUX {
        return Err(Echec::usage(
            format!(
                "lignes lues il y a {} s : la vue est périmée, rien n'est envoyé",
                age as i64
            ),
            RELIS,
        ));
    }
    let Some(l) = ligne else {
        return Err(Echec::usage(
            format!("ligne {id} inconnue (t1…t{})", vue.lignes.len()),
            RELIS,
        ));
    };
    let active = super::fenetre_active(e).await;
    if vue.wid_actif.is_some() && active.wid != vue.wid_actif {
        return Err(Echec::perimee(
            format!(
                "la fenêtre active a changé depuis la lecture (« {} » → « {} ») : la ligne {id} ne vaut plus, rien n'est envoyé",
                vue.titre, active.titre
            ),
            RELIS,
        ));
    }
    let Some((temoin, (ox, oy))) = l.temoin else {
        return Err(Echec::perimee(
            format!(
                "ligne {id} « {} » sans image de référence : rien n'est envoyé",
                l.texte
            ),
            RELIS,
        ));
    };
    let fraiche = super::capturer(e, (ox, oy, temoin.w as i32, temoin.h as i32))
        .await
        .map_err(|m| {
            Echec::perimee(
                format!("ligne {id} non revérifiée ({m}) : rien n'est envoyé"),
                RELIS,
            )
        })?;
    let pareille = fraiche.1 == ox
        && fraiche.2 == oy
        && dessin::comparer(&temoin, &fraiche.0, &[], (0, 0))
            .map(|d| d.pct <= ECART_LIGNE_PCT)
            .unwrap_or(false);
    if !pareille {
        return Err(Echec::perimee(
            format!(
                "la ligne {id} « {} » a changé ou bougé depuis la lecture : rien n'est envoyé",
                l.texte
            ),
            RELIS,
        ));
    }
    Ok((
        l.centre,
        format!(
            "ligne {id} « {} » lue il y a {} s, pixels inchangés, même fenêtre active",
            l.texte, age as i64
        ),
    ))
}

/// `id:…` → la référence `eN` du modèle : l'identifiant lui-même, sinon l'identité ou la clé de la carte.
pub async fn resoudre_id(e: &Etat, brute: &str) -> Result<(String, String), Echec> {
    let voulu = brute.strip_prefix("id:").unwrap_or(brute);
    let b = e.partage.read().await;
    if ecran_commun::cible::est_ref(voulu) {
        return Ok((voulu.to_string(), format!("{brute} = {voulu}")));
    }
    for f in b.fenetres.values() {
        if let Some(x) = f
            .elements
            .iter()
            .find(|x| x.identite == voulu || x.cle_source == voulu)
        {
            return Ok((
                x.id.clone(),
                format!("{brute} = {} « {} » ({})", x.role, x.nom, x.id),
            ));
        }
    }
    Err(Echec::usage(
        format!("{brute} : identifiant inconnu de la carte"),
        "relis l'écran (`ecran regard`) : les références sont les eN",
    ))
}

/// Une ancienne référence → une cible que l'échelle connaît. `pointeur` : le geste se fait-il au pointeur ?
async fn resoudre(
    e: &Etat,
    lecteur: &str,
    brute: &str,
    pointeur: bool,
    verbe: &str,
    notes: &mut Vec<String>,
) -> Result<Cible, Echec> {
    if args::est_ligne(brute) {
        if !pointeur {
            return Err(Echec::usage(
                format!(
                    "{brute} est une ligne lue sur l'image : elle ne convient qu'aux gestes au pointeur (cliquer, souris, defiler --a, glisser), pas à {verbe}"
                ),
                "une référence eN (`ecran regard`) ou un libellé @\"texte\"",
            ));
        }
        let ((x, y), note) = resoudre_ligne(e, lecteur, brute).await?;
        notes.push(format!("{note} → point {x},{y}"));
        return Ok(Cible::Point { x, y });
    }
    if brute.starts_with("id:") {
        let (id, note) = resoudre_id(e, brute).await?;
        notes.push(note);
        return Ok(Cible::Ref { id });
    }
    if args::est_numero(brute) {
        let (el, note) = resoudre_numero(lecteur, brute, super::maintenant())?;
        // L'objet doit toujours vivre dans le modèle : sinon on le dit, au lieu de laisser « eN introuvable ».
        if e.partage.read().await.trouver(&el.id).is_none() {
            return Err(Echec::perimee(
                format!(
                    "l'élément {brute} ({} « {} ») de ta dernière vue n'existe plus à l'écran : rien n'est envoyé",
                    el.role, el.nom
                ),
                "refais `ecran voir` (ou `ecran regard`)",
            ));
        }
        notes.push(note);
        return Ok(Cible::Ref { id: el.id });
    }
    Err(Echec::usage(
        format!("référence illisible : « {brute} »"),
        "eN, @\"texte\" ou X Y",
    ))
}

fn enveloppe(verbe: &str, x: Echec) -> Box<Enveloppe> {
    let mut env = Enveloppe::usage(verbe, x.message);
    env.code_sortie = x.code;
    if x.code == Code::Introuvable {
        env.effet = Effet::SansEffetProbable;
    }
    env.suite = x.suite;
    Box::new(env)
}

/// Avant l'échelle : remplace les anciennes références de la requête (cible, destination d'un glisser) par des
/// cibles que l'échelle connaît. Rend les notes à joindre à la réponse, ou l'enveloppe du refus (rien n'est parti).
pub async fn traduire(e: &Etat, req: &mut Requete) -> Result<Vec<String>, Box<Enveloppe>> {
    let mut notes = vec![];
    let verbe = req.geste.verbe();
    let pointeur = matches!(
        req.geste,
        Geste::Cliquer { .. } | Geste::Survoler | Geste::Defiler { .. } | Geste::Glisser { .. }
    );
    if let Some(Cible::Ancienne { brute }) = req.cible.clone() {
        let c = resoudre(e, &req.lecteur, &brute, pointeur, verbe, &mut notes)
            .await
            .map_err(|x| enveloppe(verbe, x))?;
        req.cible = Some(c);
    }
    if let Geste::Glisser {
        vers: Cible::Ancienne { brute },
    } = req.geste.clone()
    {
        let c = resoudre(e, &req.lecteur, &brute, true, verbe, &mut notes)
            .await
            .map_err(|x| enveloppe(verbe, x))?;
        req.geste = Geste::Glisser { vers: c };
    }
    Ok(notes)
}

/// Le point d'entrée du pont, AVANT l'échelle (`POST /agir`) : si la requête porte une ancienne référence, les
/// garde-fous d'état d'abord (un STOP ou la réservation d'un autre prime sur une vue périmée), puis la traduction.
/// Une requête d'un autre dossier d'état n'est pas traduite : le moteur la refuse lui-même.
pub async fn avant_agir(e: &Etat, req: &mut Requete) -> Result<Vec<String>, Box<Enveloppe>> {
    let ancienne = matches!(req.cible, Some(Cible::Ancienne { .. }))
        || matches!(
            req.geste,
            Geste::Glisser {
                vers: Cible::Ancienne { .. }
            }
        );
    if !ancienne {
        return Ok(vec![]);
    }
    let d = &e.milieu.dossiers;
    if let Some(p) = req.etat.as_deref() {
        if !gardes::meme_dossier(std::path::Path::new(p), &d.etat) {
            return Ok(vec![]);
        }
    }
    let verbe = req.geste.verbe();
    let brute = match &req.cible {
        Some(c @ Cible::Ancienne { .. }) => c.decrire(),
        _ => String::new(),
    };
    let agent = req.lecteur.clone();
    let journal = |code: Code| {
        gardes::journaliser(
            d,
            &serde_json::json!({
                "ts": gardes::horodatage_local(std::time::SystemTime::now()), "agent": agent,
                "commande": verbe, "args": [brute], "sortie": code.valeur(), "fenetre": "",
                "par": "ecran-service",
            }),
        );
    };
    if !req.geste.est_lecture() {
        if let Err(r) = gardes::controler(&gardes::lire(d), &req.lecteur, false) {
            let mut env = Enveloppe::usage(verbe, r.message);
            env.code_sortie = r.code;
            env.suite = r.suite;
            journal(r.code);
            return Err(Box::new(env));
        }
    }
    match traduire(e, req).await {
        Ok(notes) => Ok(notes),
        Err(env) => {
            journal(env.code_sortie);
            Err(env)
        }
    }
}

/// Le point d'entrée du pont, APRÈS l'échelle : les notes des références anciennes, et l'instant de l'action (une
/// liste d'éléments d'avant ne vaut plus pour `chercher` dès que quelque chose est parti, L082).
pub fn apres_agir(env: &mut Enveloppe, notes: &[String]) {
    if env.livraison != ecran_commun::Livraison::NonEnvoye {
        noter_action();
    }
    annoter(env, notes);
}

/// Après l'échelle : la réponse dit par quelle référence ancienne la cible a été désignée (et l'âge de la vue).
pub fn annoter(env: &mut Enveloppe, notes: &[String]) {
    for n in notes {
        // Une ligne tN devient un point : le résumé garde le nom de la ligne (« cliqué t3 « Valider » (1400, 900) »).
        if let (Some(tete), Some((_, point))) =
            (n.strip_prefix("ligne "), n.rsplit_once(" → point "))
        {
            let nom: String = tete.split(" lue il y a ").next().unwrap_or("").to_string();
            let (x, y) = point.split_once(',').unwrap_or(("", ""));
            let brut = format!("({x}, {y})");
            if !nom.is_empty() && env.resume.contains(&brut) {
                env.resume = env.resume.replacen(&brut, &format!("{nom} {brut}"), 1);
            }
            if let Some(c) = env.cible.as_mut() {
                if c.role == "point" {
                    c.source = "ligne lue sur l'image".into();
                }
            }
        }
        env.preuves.push(Preuve::new("référence", n.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecran_commun::{CibleVue, Livraison};

    fn vue(ts: f64) -> VueElements {
        VueElements {
            ts,
            wid_actif: Some(7),
            titre: "Témoin".into(),
            elements: vec![
                ElementVu {
                    numero: 1,
                    id: "e100".into(),
                    nom: "Annuler".into(),
                    role: "bouton".into(),
                    wid: 7,
                    boite: (10, 10, 80, 30),
                },
                ElementVu {
                    numero: 2,
                    id: "e101".into(),
                    nom: "Valider".into(),
                    role: "bouton".into(),
                    wid: 7,
                    boite: (100, 10, 80, 30),
                },
            ],
        }
    }

    #[test]
    fn numero_de_voir_resolu_par_la_table_du_lecteur() {
        retenir_elements("lecteur-numero", vue(1000.0));
        let (e, note) = resoudre_numero("lecteur-numero", "2", 1008.0).expect("connu");
        assert_eq!(e.id, "e101");
        assert_eq!(
            note,
            "n° 2 de la vue d'il y a 8 s = bouton « Valider » (e101)"
        );
        // Une vue de plus de 60 s : résolue quand même (l'échelle relit l'objet), mais on le DIT.
        let (_, note) = resoudre_numero("lecteur-numero", "1", 1075.0).expect("connu");
        assert!(note.contains("⚠ vue vieille de 75 s"), "{note}");
        // Numéro hors de la liste, lecteur sans vue : refus d'usage, avec quoi faire.
        let x = resoudre_numero("lecteur-numero", "9", 1008.0).expect_err("inconnu");
        assert_eq!(
            (x.code, x.message.as_str()),
            (Code::Usage, "élément 9 inconnu (1…2)")
        );
        let x = resoudre_numero("lecteur-sans-vue", "1", 1008.0).expect_err("pas de vue");
        assert!(
            x.message.contains("lance d'abord `ecran voir`"),
            "{}",
            x.message
        );
        // Chaque lecteur a SA table.
        retenir_elements(
            "lecteur-autre",
            VueElements {
                elements: vec![],
                ..vue(1000.0)
            },
        );
        assert!(resoudre_numero("lecteur-autre", "2", 1008.0).is_err());
        assert!(resoudre_numero("lecteur-numero", "2", 1008.0).is_ok());
        // `voir --rapide` invalide les repères.
        oublier("lecteur-numero");
        assert!(resoudre_numero("lecteur-numero", "2", 1008.0).is_err());
    }

    #[test]
    fn ligne_rendue_sans_recopier_les_pixels_des_autres() {
        let img = Image {
            w: 10,
            h: 10,
            rgb: vec![0; 300],
        };
        retenir_texte(
            "lecteur-ligne",
            VueTexte {
                ts: 5.0,
                wid_actif: Some(3),
                titre: "Muette".into(),
                lignes: vec![
                    LigneVue {
                        id: "t1".into(),
                        texte: "Valider".into(),
                        boite: (10, 20, 60, 14),
                        centre: (40, 27),
                        temoin: Some((img.clone(), (6, 16))),
                    },
                    LigneVue {
                        id: "t2".into(),
                        texte: "Annuler".into(),
                        boite: (100, 20, 60, 14),
                        centre: (130, 27),
                        temoin: Some((img, (96, 16))),
                    },
                ],
            },
        );
        let (tete, l) = ligne("lecteur-ligne", "t2").expect("vue");
        assert_eq!(tete.lignes.len(), 2);
        assert!(tete.lignes.iter().all(|l| l.temoin.is_none()));
        let l = l.expect("t2");
        assert_eq!((l.texte.as_str(), l.centre), ("Annuler", (130, 27)));
        assert!(l.temoin.is_some());
        assert!(ligne("lecteur-ligne", "t9").expect("vue").1.is_none());
        assert!(ligne("lecteur-sans-texte", "t1").is_none());
    }

    #[test]
    fn la_reponse_dit_la_reference_ancienne() {
        let mut env = Enveloppe::pour("cliquer");
        env.resume = "cliqué (1400, 900)".into();
        env.livraison = Livraison::Envoye;
        env.effet = Effet::EnvoyeNonVerifie;
        env.code_sortie = Code::Succes;
        env.cible = Some(CibleVue {
            reference: None,
            nom: "(1400, 900)".into(),
            role: "point".into(),
            source: "point".into(),
        });
        env.preuves.push(Preuve::new("pixels", "zone changée"));
        annoter(
            &mut env,
            &["ligne t3 « Valider » lue il y a 4 s, pixels inchangés, même fenêtre active → point 1400,900".into()],
        );
        assert_eq!(env.resume, "cliqué t3 « Valider » (1400, 900)");
        assert_eq!(env.preuves.len(), 2);
        assert_eq!(
            env.preuves[0].quoi, "pixels",
            "la preuve du geste reste la première"
        );
        assert_eq!(env.preuves[1].quoi, "référence");
        assert_eq!(
            env.cible.as_ref().map(|c| c.source.as_str()),
            Some("ligne lue sur l'image")
        );
        assert!(env.coherente().is_ok());
        // Un numéro : la note seulement.
        let mut env = Enveloppe::pour("cliquer");
        env.resume = "cliqué « Valider » (e101)".into();
        annoter(
            &mut env,
            &["n° 2 de la vue d'il y a 8 s = bouton « Valider » (e101)".into()],
        );
        assert_eq!(env.resume, "cliqué « Valider » (e101)");
        assert_eq!(env.preuves.len(), 1);
    }

    #[test]
    fn refus_d_une_reference_rien_n_est_parti() {
        let e = enveloppe(
            "cliquer",
            Echec::perimee(
                "la ligne t3 « Valider » a changé ou bougé depuis la lecture : rien n'est envoyé",
                "relis",
            ),
        );
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.livraison, Livraison::NonEnvoye);
        assert!(e.rejouable() && e.coherente().is_ok());
        let e = enveloppe(
            "cliquer",
            Echec::usage("élément 9 inconnu (1…2)", "refais `ecran voir`"),
        );
        assert_eq!(e.code_sortie, Code::Usage);
        assert_eq!(e.suite.as_deref(), Some("refais `ecran voir`"));
    }
}
