//! L'échelle : le SEUL endroit qui décide par où passe une action (01-conception § 2 et § 2 bis).
//!
//! 1. Forme de la requête (code 1 sinon).
//! 2. Garde-fous (STOP, réservation, identité, cadre) — sauf lecture pure.
//! 3. Trouver la cible : `eN` par le modèle ; `@"texte"` par P1 DevTools → P2 AT-SPI → P3 texte lu → P4 Qwen,
//!    arrêt au premier barreau qui la trouve DE FAÇON UNIQUE (ambiguïté = arrêt, liste numérotée) ; sinon P5 l'utilisateur ;
//!    `X Y` par le modèle (fenêtre sous le point) ; sans cible, la fenêtre de travail.
//! 4. Faire le geste : les barreaux permis SUIVENT LA SOURCE qui a trouvé la cible ([`barreaux_action`]) — une cible
//!    lue sur l'image ne peut pas être actionnée par AT-SPI ; garde-fous relus avant CHAQUE barreau.
//! 5. Règle de descente ([`decider`]) : on ne descend que sur `NonEnvoye`, ou sur « envoyé, relu inchangé » pour un
//!    geste idempotent ; JAMAIS sur `PeutEtreEnvoye` ; un refus arrête tout.
//! 6. Une échéance unique pour toute l'action ; un barreau qui la dépasse pendant le geste est « peut-être parti ».
//! 7. Tout est consigné dans le chemin ; l'enveloppe dit la livraison la PIRE, l'effet, les preuves, la suite.
//!
//! Inspiration (idées, pas de code) : `execute_chain` d'agent-desktop (Apache-2.0 : barreaux par action, échéance
//! unique) et la règle « never replay a dispatched command » de computer-use-linux (MIT) — voir `NOTICE.md`.

use std::sync::Arc;
use std::time::Duration;

use ecran_commun::{
    Barreau, Cible, CibleVue, Code, Effet, Enveloppe, EtapeChemin, Geste, Livraison, ModeRemplir,
    Preuve, Requete, ResultatEtape, Saisie,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{Agir, Candidat, Garde, Humain, Percevoir, Refus, Resoudre, Tentative, Verifier};

/// Échéance par défaut d'une action.
pub const DELAI_DEFAUT: Duration = Duration::from_secs(15);
/// Plafond de `--delai`.
pub const DELAI_MAX: Duration = Duration::from_secs(120);
/// Marge laissée à un barreau au-delà de l'échéance pour rendre lui-même « non envoyé » (annuler proprement) avant
/// que l'orchestrateur ne le coupe — coupé, il est « peut-être parti ».
pub const GRACE: Duration = Duration::from_millis(300);

/// Les barreaux d'action permis selon la source qui a trouvé la cible.
/// Une page web va d'abord à DevTools (A2 : AT-SPI ne sait pas écrire dans un champ Chrome, § 2 bis point 6).
pub fn barreaux_action(source: Option<Barreau>) -> &'static [Barreau] {
    match source {
        Some(Barreau::P1Devtools) | Some(Barreau::A2Devtools) => {
            &[Barreau::A2Devtools, Barreau::A3Physique]
        }
        Some(Barreau::P2Atspi) | Some(Barreau::A1Atspi) => &[Barreau::A1Atspi, Barreau::A3Physique],
        Some(Barreau::P3Texte) | Some(Barreau::A4PhysiqueTexte) => &[Barreau::A4PhysiqueTexte],
        Some(Barreau::P4Qwen) | Some(Barreau::A5PhysiqueQwen) => &[Barreau::A5PhysiqueQwen],
        // Point donné par l'agent, fenêtre de travail : seulement la vraie souris / le vrai clavier.
        _ => &[Barreau::A3Physique],
    }
}

/// Ce que l'orchestrateur fait d'une tentative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Fait (ou déjà fait) : on s'arrête, succès.
    Reussi,
    /// Rien n'est parti (ou envoyé-relu-inchangé d'un geste idempotent) : barreau suivant.
    Descendre,
    /// On s'arrête en échec avec ce code.
    Arreter(Code),
}

/// LA règle de descente (non négociable).
pub fn decider(geste: &Geste, t: &Tentative) -> Decision {
    if t.effet == Effet::Refuse {
        let code = t.code_refus.unwrap_or(Code::Introuvable);
        // Un arrêt de garde-fou ne peut pas suivre un envoi : ce serait un refus mal classé.
        let code = if code.est_arret() && t.livraison != Livraison::NonEnvoye {
            Code::Introuvable
        } else {
            code
        };
        return Decision::Arreter(code);
    }
    match t.livraison {
        Livraison::NonEnvoye => match t.effet {
            Effet::DejaFait | Effet::Verifie => Decision::Reussi,
            _ => Decision::Descendre,
        },
        Livraison::Envoye => match t.effet {
            Effet::Verifie | Effet::DejaFait => Decision::Reussi,
            // Un geste à état (remplir, cocher, choisir, régler) n'est un succès que RELU conforme : envoyé sans
            // relecture conforme, on s'arrête en code 2 sans descendre (le geste est parti).
            Effet::EnvoyeNonVerifie if geste.exige_relecture() => {
                Decision::Arreter(Code::Introuvable)
            }
            Effet::EnvoyeNonVerifie => Decision::Reussi,
            Effet::SansEffetProbable if geste.idempotent() => Decision::Descendre,
            _ => Decision::Arreter(Code::Introuvable),
        },
        Livraison::PeutEtreEnvoye => Decision::Arreter(Code::Introuvable),
    }
}

/// L'échelle et ses barreaux.
pub struct Echelle {
    /// Dans l'ordre : P1, P2, P3, P4.
    pub perception: Vec<Arc<dyn Percevoir>>,
    pub actions: Vec<Arc<dyn Agir>>,
    pub garde: Arc<dyn Garde>,
    pub resolveur: Arc<dyn Resoudre>,
    pub verificateur: Arc<dyn Verifier>,
    pub humain: Arc<dyn Humain>,
    pub delai_defaut: Duration,
    pub delai_max: Duration,
    pub grace: Duration,
}

/// Ce que l'action accumule en descendant l'échelle.
struct Bilan<'a> {
    req: &'a Requete,
    debut: Instant,
    chemin: Vec<EtapeChemin>,
    preuves: Vec<ecran_commun::Preuve>,
    apparus: Vec<ecran_commun::Apparu>,
    livraison: Livraison,
    cible: Option<CibleVue>,
    capture: Option<String>,
    lu: Option<String>,
    /// Pour une cible trouvée sur l'image (P3, P4) : où et comment, ajouté APRÈS les preuves du geste
    /// (`preuves[0]` sert de « vérifié : … »).
    trouve: Option<String>,
}

impl<'a> Bilan<'a> {
    fn nouveau(req: &'a Requete) -> Self {
        Bilan {
            req,
            debut: Instant::now(),
            chemin: vec![],
            preuves: vec![],
            apparus: vec![],
            livraison: Livraison::NonEnvoye,
            cible: None,
            capture: None,
            lu: None,
            trouve: None,
        }
    }

    /// Une raison de l'un des barreaux parle-t-elle d'un CAPTCHA ?
    fn captcha_vu(&self) -> bool {
        self.chemin
            .iter()
            .any(|e| e.raison.to_lowercase().contains("captcha"))
    }

    fn etape(&mut self, barreau: Barreau, resultat: ResultatEtape, raison: impl Into<String>) {
        self.chemin.push(EtapeChemin {
            barreau,
            resultat,
            raison: raison.into(),
            livraison: None,
            effet: None,
        });
    }

    fn etape_action(&mut self, barreau: Barreau, t: &Tentative) {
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
        self.apparus.extend(t.apparus.iter().cloned());
        if t.lu.is_some() {
            self.lu = t.lu.clone();
        }
    }

    /// « « Valider » (e12) », « @"OK" », « (100, 200) », ou rien (fenêtre de travail).
    fn desc(&self) -> String {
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
    fn quoi(&self) -> String {
        let d = self.desc();
        if d.is_empty() {
            self.req.geste.verbe().to_string()
        } else {
            format!("{} {d}", self.req.geste.verbe())
        }
    }

    fn finir(self, resume: String, effet: Effet, code: Code, suite: Option<String>) -> Enveloppe {
        let mut e = Enveloppe::pour(self.req.geste.verbe());
        e.resume = resume;
        e.cible = self.cible;
        e.livraison = self.livraison;
        e.effet = effet;
        e.chemin = self.chemin;
        e.preuves = self.preuves;
        if let Some(t) = self.trouve {
            e.preuves.push(Preuve::new("trouvé", t));
        }
        e.apparus = self.apparus;
        e.suite = suite;
        e.capture_repere = self.capture.as_deref().and_then(repere_de_capture);
        e.capture = self.capture;
        e.code_sortie = code;
        e.duree_ms = self.debut.elapsed().as_millis() as u64;
        e.lu = self.lu;
        debug_assert!(e.coherente().is_ok(), "{:?} : {:?}", e.coherente(), e);
        e
    }

    fn usage(self, message: String) -> Enveloppe {
        self.finir(message, Effet::Refuse, Code::Usage, None)
    }

    fn refus(self, r: Refus) -> Enveloppe {
        let code = if r.code.est_arret() && self.livraison != Livraison::NonEnvoye {
            Code::Introuvable
        } else {
            r.code
        };
        self.finir(r.message, Effet::Refuse, code, r.suite)
    }

    fn delai(mut self, barreau: Barreau, quand: &str, secs: f64) -> Enveloppe {
        self.etape(
            barreau,
            ResultatEtape::Delai,
            format!("échéance de {secs:.1} s atteinte {quand}"),
        );
        let parti = self.livraison != Livraison::NonEnvoye;
        let resume = format!(
            "{} : délai de {secs:.1} s dépassé{}",
            self.quoi(),
            if parti { "" } else { ", rien n'est parti" }
        );
        let effet = if parti {
            Effet::EnvoyeNonVerifie
        } else {
            Effet::SansEffetProbable
        };
        self.finir(
            resume,
            effet,
            Code::Introuvable,
            Some("relis l'écran (`ecran regard`) ; `--delai S` pour laisser plus de temps".into()),
        )
    }
}

/// Le repère d'une capture publiée (`ecran.json` à côté de `ecran.png`, écrit par `pixels::ecrire_capture`) :
/// « origine 60,117, échelle 0.75 : point écran = origine + point image ÷ échelle ». Rien si illisible.
fn repere_de_capture(chemin: &str) -> Option<String> {
    let p = std::path::Path::new(chemin);
    let json = p.with_file_name("ecran.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(json).ok()?).ok()?;
    let o = v.get("origine")?.as_array()?;
    let (ox, oy) = (o.first()?.as_i64()?, o.get(1)?.as_i64()?);
    let e = v.get("echelle")?.as_f64()?;
    Some(format!(
        "origine {ox},{oy}, échelle {} : point écran = origine + point image ÷ échelle",
        (e * 1000.0).round() / 1000.0
    ))
}

/// Prend le bilan accumulé (pour le finir) en laissant un bilan neuf à sa place.
fn prendre<'a>(b: &mut Bilan<'a>) -> Bilan<'a> {
    let req = b.req;
    std::mem::replace(b, Bilan::nouveau(req))
}

/// La phrase d'un succès.
fn phrase_succes(req: &Requete, desc: &str, deja: bool) -> String {
    if deja {
        return format!(
            "{} : déjà fait, aucun geste envoyé",
            if desc.is_empty() {
                req.geste.verbe()
            } else {
                desc
            }
        );
    }
    let dans = if desc.is_empty() {
        String::new()
    } else {
        format!(" {desc}")
    };
    match &req.geste {
        Geste::Taper { texte } => {
            let n = texte.longueur().unwrap_or(0);
            let dans = if desc.is_empty() {
                String::new()
            } else {
                format!(" dans {desc}")
            };
            format!("tapé {n} caractère(s){dans}")
        }
        Geste::Touche { combos } => format!("touche envoyée : {}", combos.join(" ")),
        Geste::Remplir {
            valeur,
            secret,
            mode,
            ..
        } => {
            if *mode == ModeRemplir::Vider {
                return format!("vidé{dans}");
            }
            let n = valeur.longueur().unwrap_or(0);
            let s = if *secret { ", secret" } else { "" };
            format!("{}{dans} ({n} caractère(s){s})", req.geste.participe())
        }
        Geste::Choisir { option } => format!(
            "choisi « {option} »{}",
            if desc.is_empty() {
                String::new()
            } else {
                format!(" dans {desc}")
            }
        ),
        Geste::Regler { valeur } => format!("réglé{dans} à {valeur}"),
        Geste::Attendre {
            texte: Some(t),
            disparu,
            ..
        } => {
            if *disparu {
                format!("« {t} » a disparu")
            } else {
                format!("vu « {t} »")
            }
        }
        _ => format!("{}{dans}", req.geste.participe()),
    }
}

/// La forme de la requête, avant tout.
fn valider(req: &Requete) -> Result<(), String> {
    if let Geste::Attendre { .. } = req.geste {
        return Err(
            "attendre ne passe pas par /agir : `ecran attendre` (route /attendre, suivie par le flux)".into(),
        );
    }
    if let Some(Saisie::Stdin) = req.geste.saisie() {
        return Err(
            "le texte de --stdin doit être lu par la commande avant l'appel au service".into(),
        );
    }
    // Finitions : `--coller` est porté (presse-papiers chargé, relu, puis ctrl+v) — pour `taper` seulement.
    if req.options.coller && !matches!(req.geste, Geste::Taper { .. }) {
        return Err("--coller ne va qu'avec `taper` (le texte passe par le presse-papiers, puis ctrl+v)".into());
    }
    if req.options.secret && !req.options.coller {
        return Err("--secret sur `taper` ne va qu'avec --coller (le presse-papiers est vidé après le collage) ; pour un champ : `remplir eN --stdin --secret`".into());
    }
    if let Geste::Taper { texte } = &req.geste {
        // Un texte COLLÉ garde ses sauts de ligne (ils ne partent pas comme des touches Entrée).
        if !req.options.multiligne
            && !req.options.coller
            && texte
                .texte()
                .is_some_and(|t| t.contains('\n') || t.contains('\r'))
        {
            return Err(
                "saut de ligne dans `taper` : au clavier il partirait comme Entrée et validerait le formulaire (ou enverrait le message) — rien n'est tapé ; `taper --multiligne` dans un éditeur ou une zone de texte (les sauts de ligne partent alors comme Entrée, exprès), `--entree` ou `touche Return` pour valider"
                    .into(),
            );
        }
    }
    if req.geste.exige_cible() && req.cible.is_none() {
        return Err(format!(
            "{} demande une cible (eN, @\"texte\" ou X Y)",
            req.geste.verbe()
        ));
    }
    let ancienne = |c: &Cible| matches!(c, Cible::Ancienne { .. });
    if let Some(c) = &req.cible {
        if ancienne(c) {
            return Err(format!(
                "forme de cible ancienne « {} » : non portée dans le service (la commande la confie à l'ancien outil)",
                c.decrire()
            ));
        }
        if let Cible::Texte { n: Some(0), .. } = c {
            return Err("--n commence à 1".into());
        }
    }
    if let Geste::Glisser { vers } = &req.geste {
        if ancienne(vers) {
            return Err(format!(
                "destination ancienne « {} » non portée",
                vers.decrire()
            ));
        }
    }
    if let Geste::Cliquer { nombre, .. } = req.geste {
        if !(1..=3).contains(&nombre) {
            return Err(format!("nombre de clics invalide : {nombre} (1 à 3)"));
        }
    }
    if let Some(d) = req.options.delai_max_s {
        if !d.is_finite() || d <= 0.0 {
            return Err(format!("--delai invalide : {d}"));
        }
    }
    // `--zone barre|dock` : viser exprès la barre du haut ou le dock (01-conception § 2 ter).
    if let Some(z) = req.options.zone {
        if !matches!(
            req.geste,
            Geste::Cliquer { .. } | Geste::Survoler | Geste::Defiler { .. }
        ) {
            return Err(format!(
                "--zone {} : seulement cliquer, survoler, defiler (rien ne se tape dans {})",
                z.mot(),
                z.nom()
            ));
        }
        match &req.cible {
            Some(Cible::Texte { zone: Some(_), .. }) => {
                return Err(format!(
                    "--zone {} et --zone X Y L H ensemble : une seule zone",
                    z.mot()
                ))
            }
            Some(Cible::Texte { .. } | Cible::Point { .. }) => {}
            Some(Cible::Ref { id }) => {
                return Err(format!(
                    "--zone {} ne va pas avec un eN : un élément de {} se clique tel quel (`ecran cliquer {id}`)",
                    z.mot(),
                    z.nom()
                ))
            }
            _ => {
                return Err(format!(
                    "--zone {} demande une cible : @\"texte\" ou X Y",
                    z.mot()
                ))
            }
        }
    }
    Ok(())
}

impl Echelle {
    fn action(&self, b: Barreau) -> Option<&Arc<dyn Agir>> {
        self.actions.iter().find(|a| a.barreau() == b)
    }

    fn delai_de(&self, req: &Requete) -> Duration {
        req.options
            .delai_max_s
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(Duration::from_secs_f64)
            .unwrap_or(self.delai_defaut)
            .min(self.delai_max)
    }

    /// Une action entière : de la requête à l'enveloppe. Ne panique pas, ne bloque pas au-delà de l'échéance (+ grâce).
    #[allow(dead_code)] // point d'entrée sans attente préalable : tests et intégration
    pub async fn executer(&self, req: &Requete) -> Enveloppe {
        self.executer_depuis(req, Instant::now()).await
    }

    /// Idem, l'échéance comptée depuis `debut` (le moteur y inclut l'attente de son tour : échéance UNIQUE).
    pub async fn executer_depuis(&self, req: &Requete, debut: Instant) -> Enveloppe {
        let mut b = Bilan::nouveau(req);
        b.debut = debut;
        if let Err(m) = valider(req) {
            return b.usage(m);
        }
        let delai = self.delai_de(req);
        let secs = delai.as_secs_f64();
        let echeance = b.debut + delai;
        let lecture = req.geste.est_lecture();
        if !lecture {
            if let Err(r) = self.garde.controler(req, None).await {
                return b.refus(r);
            }
        }

        // 1. Trouver la cible.
        let borne = echeance + self.grace;
        let candidat = match &req.cible {
            None => match tokio::time::timeout_at(borne, self.resolveur.fenetre_de_travail()).await
            {
                Ok(c) => c,
                Err(_) => {
                    return b.delai(
                        Barreau::A3Physique,
                        "en cherchant la fenêtre de travail",
                        secs,
                    )
                }
            },
            Some(Cible::Point { x, y }) => {
                match tokio::time::timeout_at(borne, self.resolveur.au_point(*x, *y)).await {
                    Ok(c) => c,
                    Err(_) => {
                        return b.delai(
                            Barreau::A3Physique,
                            "en cherchant la fenêtre sous le point",
                            secs,
                        )
                    }
                }
            }
            Some(Cible::Ref { id }) => {
                match tokio::time::timeout_at(borne, self.resolveur.par_ref(id)).await {
                    // Un eN lu sur l'image par la lecture de fond (`ocr|…`) n'a pas de capture liée : on relit le
                    // texte À L'INSTANT sur sa boîte (P3), ce qui donne la capture liée qu'exige A4.
                    Ok(Ok(c)) if c.source == Some(Barreau::P3Texte) && !lecture => {
                        match self.relire_sur_image(&c, echeance, secs, &mut b).await {
                            Ok(c) => c,
                            Err(fin) => return *fin,
                        }
                    }
                    Ok(Ok(c)) => c,
                    Ok(Err(raison)) => {
                        if lecture {
                            b.etape(Barreau::P2Atspi, ResultatEtape::Introuvable, raison.clone());
                        } else {
                            self.main_a_l_utilisateur(&mut b, Barreau::P5Humain, &raison, None, echeance)
                                .await;
                        }
                        return b.finir(
                            format!("{id} introuvable"),
                            Effet::SansEffetProbable,
                            Code::Introuvable,
                            Some("relis l'écran (`ecran regard`) : les eN changent quand le service redémarre".into()),
                        );
                    }
                    Err(_) => return b.delai(Barreau::P2Atspi, "en cherchant la référence", secs),
                }
            }
            Some(c @ Cible::Texte { .. }) => {
                // Une zone visée exprès (`--zone barre|dock`) a SON barreau : les données de la zone, jamais la
                // fenêtre active ni une appli. Sans elle : P1 → P4.
                let liste: Vec<Arc<dyn Percevoir>> = match req.options.zone {
                    None => self.perception.clone(),
                    Some(z) => match self.resolveur.percepteur_de_zone(z) {
                        Some(p) => vec![p],
                        None => {
                            return b.usage(format!(
                                "--zone {} : les zones de l'écran ne sont pas connues de ce service",
                                z.mot()
                            ))
                        }
                    },
                };
                match self.percevoir(&liste, c, echeance, secs, &mut b).await {
                    Ok(c) => c,
                    Err(fin) => return *fin,
                }
            }
            Some(Cible::Ancienne { .. }) => unreachable!("refusée par valider()"),
        };
        b.cible = Some(CibleVue {
            reference: candidat.id.clone(),
            nom: candidat.nom.clone(),
            role: candidat.role.clone(),
            source: candidat
                .source
                .map(|s| s.nom().to_string())
                .unwrap_or_else(|| match &req.cible {
                    Some(Cible::Point { .. }) => "point".into(),
                    _ => "fenêtre de travail".into(),
                }),
        });

        // Un champ rempli en secret : sa clé est notée avant tout barreau (A1, A2 ou A3 peut écrire).
        if req.geste.secret() {
            if let Some(k) = candidat.cle.as_deref() {
                self.resolveur.marquer_secret(k).await;
            }
        }
        // Glisser : la DESTINATION est jugée comme une cible (fenêtres de l'utilisateur, `--dans`) avant tout appui.
        if let Geste::Glisser { vers } = &req.geste {
            let dest = match vers {
                Cible::Ref { id } => self.resolveur.par_ref(id).await.ok(),
                Cible::Point { x, y } => Some(self.resolveur.au_point(*x, *y).await),
                _ => None,
            };
            if let Some(d) = dest {
                if let Err(r) = self.garde.controler_fenetre(req, &d).await {
                    b.etape(Barreau::A3Physique, ResultatEtape::Refuse, format!("destination : {}", r.message));
                    return b.refus(Refus {
                        message: format!("destination du glisser : {}", r.message),
                        ..r
                    });
                }
            }
        }

        // La fenêtre active AVANT le geste (un clic peut la fermer : « pas la fenêtre active » se juge avant).
        let active_avant = if lecture {
            None
        } else {
            self.resolveur.fenetre_de_travail().await.wid
        };

        // 2. Faire le geste, en descendant les barreaux permis par la source.
        let photo = if lecture {
            super::Photo::default()
        } else {
            tokio::time::timeout_at(
                echeance,
                self.verificateur
                    .avant(&candidat, req.options.verifier.as_deref()),
            )
                .await
                .unwrap_or_default()
        };
        // Un élément de gnome-shell (barre du haut, dock) ne se touche qu'à la souris, dans sa zone : le geste est
        // visible de l'utilisateur (le cadre de la zone s'allume) et jamais une action invisible sur le bureau lui-même.
        let dans_le_shell = candidat.wid == Some(crate::modele::SHELL)
            && candidat.role != "point"
            && candidat.role != "fenêtre";
        for &barreau in barreaux_action(candidat.source) {
            if dans_le_shell && barreau == Barreau::A1Atspi && !lecture {
                b.etape(
                    barreau,
                    ResultatEtape::NonEnvoye,
                    "élément de gnome-shell : à la souris seulement (geste visible, dans sa zone)",
                );
                continue;
            }
            // Finitions : `--coller` passe par le presse-papiers et le vrai clavier (A3), jamais par l'insertion
            // DevTools (A2), qui n'écrirait pas dans le presse-papiers.
            if req.options.coller && barreau == Barreau::A2Devtools {
                b.etape(
                    barreau,
                    ResultatEtape::NonEnvoye,
                    "--coller : passe par le presse-papiers et le vrai clavier",
                );
                continue;
            }
            let Some(agent) = self.action(barreau) else {
                b.etape(
                    barreau,
                    ResultatEtape::NonEnvoye,
                    "barreau absent du service",
                );
                continue;
            };
            if Instant::now() >= echeance {
                return b.delai(barreau, "avant le geste", secs);
            }
            if !lecture {
                if let Err(r) = self.garde.controler(req, Some(&candidat)).await {
                    b.etape(barreau, ResultatEtape::Refuse, r.message.clone());
                    return b.refus(r);
                }
            }
            let t = match tokio::time::timeout_at(
                echeance + self.grace,
                agent.faire(&req.geste, &candidat, &req.options, echeance),
            )
            .await
            {
                Ok(t) => t,
                Err(_) => Tentative::peut_etre(format!(
                    "pas de réponse avant l'échéance de {secs:.1} s : geste peut-être parti"
                )),
            };
            b.etape_action(barreau, &t);
            let decision = decider(&req.geste, &t);
            // Ce qui est parti (ou relu « déjà fait ») désigne la fenêtre de travail ; un refus, un « rien n'est
            // parti », jamais (un clic refusé ne la déplace pas).
            if !lecture && (t.livraison != Livraison::NonEnvoye || decision == Decision::Reussi) {
                self.garde.apres_geste(req, &candidat);
            }
            match decision {
                Decision::Descendre => continue,
                Decision::Reussi => {
                    // Un geste réussi dans une zone visée exprès : son cadre s'allume (le barreau physique l'a
                    // déjà fait au moment du clic ; une action sémantique sur un dock client passe par ici).
                    if let Some(z) = req.options.zone {
                        crate::poste::zones::signaler_visee(z);
                    }
                    return self
                        .reussir(b, &t, &photo, &candidat, active_avant, echeance)
                        .await
                }
                Decision::Arreter(code) => return arreter(b, &t, code),
            }
        }

        // 3. Rien n'a pu agir : la main à l'utilisateur (une lecture ne dérange personne : elle rend seulement « illisible »).
        if lecture {
            let resume = format!("{} : rien de lisible par ces chemins", b.quoi());
            return b.finir(
                resume,
                Effet::SansEffetProbable,
                Code::Introuvable,
                Some("relis l'écran (`ecran regard`) : l'élément expose-t-il un texte ?".into()),
            );
        }
        let situation = format!("{} : aucun chemin n'a pu agir", b.quoi());
        self.main_a_l_utilisateur(&mut b, Barreau::A6Humain, &situation, candidat.wid, echeance)
            .await;
        let parti = b.livraison != Livraison::NonEnvoye;
        let resume = if parti {
            format!(
                "{} : envoyé sans effet relu, aucun autre chemin n'a abouti",
                b.quoi()
            )
        } else {
            format!("{} : non fait, rien n'est parti", b.quoi())
        };
        let suite = if parti {
            "relis l'écran (`ecran regard`) avant de refaire".to_string()
        } else {
            "rien n'est parti : relis l'écran (`ecran regard`) puis réessaie, ou demande à l'utilisateur"
                .to_string()
        };
        b.finir(
            resume,
            Effet::SansEffetProbable,
            Code::Introuvable,
            Some(suite),
        )
    }

    /// P1 → P4 sur une cible texte : le premier barreau qui la trouve de façon unique l'emporte.
    async fn percevoir(
        &self,
        barreaux: &[Arc<dyn Percevoir>],
        cible: &Cible,
        echeance: Instant,
        secs: f64,
        b: &mut Bilan<'_>,
    ) -> Result<Candidat, Box<Enveloppe>> {
        let n = match cible {
            Cible::Texte { n, .. } => *n,
            _ => None,
        };
        for p in barreaux {
            let barreau = p.barreau();
            if Instant::now() >= echeance {
                let fin = prendre(b);
                return Err(Box::new(fin.delai(barreau, "avant ce barreau", secs)));
            }
            let t = match tokio::time::timeout_at(echeance + self.grace, p.trouver(cible, echeance))
                .await
            {
                Ok(t) => t,
                Err(_) => {
                    let fin = prendre(b);
                    return Err(Box::new(fin.delai(barreau, "pendant la recherche", secs)));
                }
            };
            if t.capture.is_some() {
                b.capture = t.capture.clone();
            }
            let mut candidats = t.candidats;
            let k = candidats.len();
            let choisi = match (k, n) {
                (0, _) => {
                    let raison = if t.raison.trim().is_empty() {
                        "0 correspondance".to_string()
                    } else {
                        t.raison
                    };
                    b.etape(barreau, ResultatEtape::Introuvable, raison);
                    continue;
                }
                (k, Some(rang)) if (rang as usize) > k => {
                    // Le rang K désigne la liste de CE barreau : le réinterpréter dans la liste d'une autre source
                    // (autre ordre, autres éléments) viserait un autre objet. On s'arrête avec la nouvelle liste.
                    b.etape(
                        barreau,
                        ResultatEtape::Ambigu,
                        format!("{k} occurrence(s), pas de n° {rang}"),
                    );
                    for (i, c) in candidats.iter().enumerate() {
                        b.preuves
                            .push(Preuve::new(format!("candidat {}", i + 1), c.ligne()));
                    }
                    let fin = prendre(b);
                    let resume = format!(
                        "{} : {k} occurrence(s) par {}, pas de n° {rang} — rien n'est parti",
                        fin.desc(),
                        barreau.nom()
                    );
                    return Err(Box::new(fin.finir(
                        resume,
                        Effet::SansEffetProbable,
                        Code::Introuvable,
                        Some(
                            "la liste a changé : relis l'écran (`ecran regard`) et choisis dans la liste ci-dessus (`--n K` ou un eN)"
                                .into(),
                        ),
                    )));
                }
                (_, Some(rang)) => candidats.remove(rang as usize - 1),
                (1, None) => candidats.remove(0),
                (k, None) => {
                    b.etape(barreau, ResultatEtape::Ambigu, format!("{k} candidats"));
                    for (i, c) in candidats.iter().enumerate() {
                        b.preuves
                            .push(Preuve::new(format!("candidat {}", i + 1), c.ligne()));
                    }
                    let fin = prendre(b);
                    let resume = format!("{} ambiguë : {k} candidats", fin.desc());
                    return Err(Box::new(fin.finir(
                        resume,
                        Effet::SansEffetProbable,
                        Code::Introuvable,
                        Some(
                            "choisis en un appel : `--n K` (rang ci-dessus), `--zone X Y L H`, ou un eN de la liste"
                                .into(),
                        ),
                    )));
                }
            };
            let mut c = choisi;
            // La source est le barreau qui l'a trouvée : c'est elle qui décide des barreaux d'action.
            c.source = Some(barreau);
            b.etape(
                barreau,
                ResultatEtape::Trouve,
                format!("{} « {} »", c.role, c.nom).trim().to_string(),
            );
            if matches!(barreau, Barreau::P3Texte | Barreau::P4Qwen) {
                b.trouve = Some(detail_image(barreau, &c, &t.raison));
            }
            return Ok(c);
        }
        let situation = format!("{} introuvable", b.desc());
        if !b.req.geste.est_lecture() {
            self.main_a_l_utilisateur(b, Barreau::P5Humain, &situation, None, echeance)
                .await;
        }
        let fin = prendre(b);
        let resume = format!("{} introuvable", fin.desc());
        let suite = if fin.captcha_vu() {
            "un CAPTCHA est à l'écran : un défi se rend à l'utilisateur (`ecran captcha X Y L H`), il n'est jamais résolu ici"
        } else if fin.req.options.zone == Some(ecran_commun::ZoneEcran::Barre) {
            "`ecran regard --zone barre` liste ce que la barre du haut expose : le libellé exact, ou un eN"
        } else if fin.req.options.zone == Some(ecran_commun::ZoneEcran::Dock) {
            "`ecran regard --zone dock` liste ce que le dock expose : le libellé exact, ou un eN"
        } else {
            "relis l'écran (`ecran regard`) : le libellé exact, ou un eN ; sinon regarde la capture"
        };
        Err(Box::new(fin.finir(
            resume,
            Effet::SansEffetProbable,
            Code::Introuvable,
            Some(suite.into()),
        )))
    }

    /// Le succès d'un barreau : relecture d'après (apparitions, `--verifier`), puis l'enveloppe.
    async fn reussir(
        &self,
        mut b: Bilan<'_>,
        t: &Tentative,
        photo: &super::Photo,
        candidat: &Candidat,
        active_avant: Option<u32>,
        echeance: Instant,
    ) -> Enveloppe {
        // « Déjà fait » relu par ce barreau alors qu'un barreau PRÉCÉDENT a envoyé le geste : l'effet est arrivé après
        // l'envoi, c'est un succès vérifié, pas « aucun geste envoyé ».
        let apres_envoi = t.effet == Effet::DejaFait && b.livraison != Livraison::NonEnvoye;
        let deja = t.effet == Effet::DejaFait && !apres_envoi;
        let mut effet = if apres_envoi { Effet::Verifie } else { t.effet };
        if apres_envoi {
            b.preuves.insert(
                0,
                Preuve::new(
                    "relu",
                    "état voulu relu après l'envoi d'un barreau précédent (effet arrivé en retard)",
                ),
            );
        }
        let mut code = Code::Succes;
        let mut suite = None;
        let desc = b.desc();
        let mut resume = phrase_succes(b.req, &desc, deja);
        // La fenêtre touchée, quand ce n'est pas la fenêtre active (action sémantique en arrière-plan).
        if let (Some(w), Some(titre), Some(active)) =
            (candidat.wid, candidat.fenetre.as_deref(), active_avant)
        {
            if active != w && !titre.trim().is_empty() {
                resume.push_str(&format!(" — dans « {titre} » (pas la fenêtre active)"));
            }
        }
        let attendu = b.req.options.verifier.as_deref();
        if t.livraison == Livraison::Envoye || attendu.is_some() {
            let v = match tokio::time::timeout_at(
                echeance + self.grace,
                self.verificateur.apres(photo, attendu, echeance),
            )
            .await
            {
                Ok(v) => v,
                Err(_) => super::Verification {
                    raison: "relecture trop longue".into(),
                    ..Default::default()
                },
            };
            b.preuves.extend(v.preuves);
            b.apparus.extend(v.apparus);
            if let Some(a) = attendu {
                if v.attendu_vu == Some(true) {
                    effet = Effet::Verifie;
                    b.preuves
                        .insert(0, Preuve::new("relu", format!("« {a} » visible")));
                } else {
                    code = Code::Introuvable;
                    if effet == Effet::Verifie {
                        effet = Effet::EnvoyeNonVerifie;
                    }
                    let pourquoi = if v.raison.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", v.raison)
                    };
                    resume = format!("{resume}, mais « {a} » n'est pas vu{pourquoi}");
                    suite = Some(
                        "relis l'écran (`ecran regard`) avant de refaire : le geste est parti"
                            .into(),
                    );
                }
            }
        }
        b.finir(resume, effet, code, suite)
    }

    /// Un `eN` lu sur l'image par la lecture de fond : P3 relit son texte sur sa boîte (élargie de 12 px), à
    /// l'instant, et rend le candidat frais (capture liée, usage unique) le plus proche de l'ancienne boîte.
    async fn relire_sur_image(
        &self,
        c: &Candidat,
        echeance: Instant,
        secs: f64,
        b: &mut Bilan<'_>,
    ) -> Result<Candidat, Box<Enveloppe>> {
        let id = c.id.clone().unwrap_or_default();
        let (Some(p3), Some(bx)) = (
            self.perception
                .iter()
                .find(|p| p.barreau() == Barreau::P3Texte),
            c.boite,
        ) else {
            b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, "pas de lecture d'image possible ici");
            let fin = prendre(b);
            let resume = format!("{id} : texte lu sur l'image, non relisible ici — rien n'est parti");
            return Err(Box::new(fin.finir(
                resume,
                Effet::SansEffetProbable,
                Code::Introuvable,
                Some(format!("vise-le par son texte : `@\"{}\"`", c.nom)),
            )));
        };
        let m = 12;
        let cible = Cible::Texte {
            motif: c.nom.clone(),
            n: None,
            zone: Some(ecran_commun::Zone {
                x: (bx.x - m).max(0),
                y: (bx.y - m).max(0),
                l: bx.w + 2 * m,
                h: bx.h + 2 * m,
            }),
        };
        if Instant::now() >= echeance {
            let fin = prendre(b);
            return Err(Box::new(fin.delai(Barreau::P3Texte, "avant la relecture sur l'image", secs)));
        }
        let t = match tokio::time::timeout_at(echeance + self.grace, p3.trouver(&cible, echeance)).await {
            Ok(t) => t,
            Err(_) => {
                let fin = prendre(b);
                return Err(Box::new(fin.delai(Barreau::P3Texte, "pendant la relecture sur l'image", secs)));
            }
        };
        if t.capture.is_some() {
            b.capture = t.capture.clone();
        }
        let (cx, cy) = bx.centre();
        let plus_proche = t.candidats.into_iter().min_by_key(|k| {
            k.boite
                .map(|kb| {
                    let (x, y) = kb.centre();
                    (x - cx).abs() + (y - cy).abs()
                })
                .unwrap_or(i32::MAX)
        });
        match plus_proche {
            Some(mut k) => {
                k.source = Some(Barreau::P3Texte);
                k.id = c.id.clone();
                b.etape(
                    Barreau::P3Texte,
                    ResultatEtape::Trouve,
                    format!("{id} « {} » relu à l'instant sur sa boîte", k.nom),
                );
                b.trouve = Some(detail_image(Barreau::P3Texte, &k, &t.raison));
                Ok(k)
            }
            None => {
                let raison = if t.raison.trim().is_empty() {
                    "0 correspondance".to_string()
                } else {
                    t.raison
                };
                b.etape(Barreau::P3Texte, ResultatEtape::Introuvable, raison);
                let fin = prendre(b);
                let resume = format!(
                    "{id} « {} » n'est plus lu à cet endroit — rien n'est parti",
                    c.nom
                );
                Err(Box::new(fin.finir(
                    resume,
                    Effet::SansEffetProbable,
                    Code::Introuvable,
                    Some("relis l'écran (`ecran regard`) : le texte a bougé ou changé".into()),
                )))
            }
        }
    }

    /// `/trouver` : chaque barreau de perception, sans s'arrêter au premier (diagnostic, lecture seule).
    pub async fn trouver(&self, cible: &Cible, delai: Duration) -> Value {
        let echeance = Instant::now() + delai.min(self.delai_max);
        if let Cible::Ref { id } = cible {
            return match tokio::time::timeout_at(echeance, self.resolveur.par_ref(id)).await {
                Ok(Ok(c)) => json!({"cible": cible, "unique": c, "par_barreau": []}),
                Ok(Err(raison)) => {
                    json!({"cible": cible, "unique": null, "raison": raison, "par_barreau": []})
                }
                Err(_) => {
                    json!({"cible": cible, "unique": null, "raison": "délai", "par_barreau": []})
                }
            };
        }
        let mut par = vec![];
        let mut unique = Value::Null;
        for p in &self.perception {
            let barreau = p.barreau();
            let r =
                tokio::time::timeout_at(echeance + self.grace, p.trouver(cible, echeance)).await;
            let (candidats, raison) = match r {
                Ok(t) => (t.candidats, t.raison),
                Err(_) => (vec![], "délai".to_string()),
            };
            if unique.is_null() && candidats.len() == 1 {
                let mut c = candidats[0].clone();
                c.source = Some(barreau);
                unique = serde_json::to_value(c).unwrap_or(Value::Null);
            }
            par.push(json!({"barreau": barreau, "nom": barreau.nom(), "candidats": candidats, "raison": raison}));
        }
        json!({"cible": cible, "unique": unique, "par_barreau": par})
    }
}

/// Ce qu'un barreau image a vu : la boîte, la confiance, le témoin, la raison du barreau (abrégée).
fn detail_image(barreau: Barreau, c: &Candidat, raison: &str) -> String {
    let mut d = format!("par {}", barreau.nom());
    if let Some(bx) = &c.boite {
        d.push_str(&format!(" — boîte {},{} {}×{}", bx.x, bx.y, bx.w, bx.h));
    }
    if c.score > 0.0 {
        d.push_str(&format!(" — confiance {:.0} %", (c.score * 100.0).min(100.0)));
    }
    match c.temoin.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => d.push_str(&format!(" — témoin : {t}")),
        None if barreau == Barreau::P4Qwen => d.push_str(" — sans témoin"),
        None => {}
    }
    let r: String = raison.split_whitespace().collect::<Vec<_>>().join(" ");
    if !r.is_empty() {
        let court: String = r.chars().take(160).collect();
        let suite = if r.chars().count() > 160 { "…" } else { "" };
        d.push_str(&format!(" ({court}{suite})"));
    }
    d
}

impl Echelle {
    /// P5 / A6 : la main à l'utilisateur. Une capture est prise si aucun barreau image n'en a laissé (bornée par l'échéance
    /// et la grâce), puis l'utilisateur est prévenu avec elle (`Humain::prevenir` : ntfy sur le poste, un fichier en essai),
    /// et le chemin dit ce qui a été fait.
    async fn main_a_l_utilisateur(
        &self,
        b: &mut Bilan<'_>,
        barreau: Barreau,
        situation: &str,
        wid: Option<u32>,
        echeance: Instant,
    ) {
        // La capture D'ABORD (finitions, décision 3 du 12/11) : la notification à l'utilisateur la porte.
        let mut sans_capture = String::new();
        if b.capture.is_none() {
            let borne = echeance + self.grace;
            if Instant::now() + Duration::from_millis(100) < borne {
                match tokio::time::timeout_at(borne, self.humain.capturer(wid, borne)).await {
                    Ok(Ok(chemin)) => b.capture = Some(chemin),
                    Ok(Err(e)) => sans_capture = format!(" ; pas de capture ({e})"),
                    Err(_) => sans_capture = " ; pas de capture (échéance)".into(),
                }
            } else {
                sans_capture = " ; pas de capture (échéance atteinte)".into();
            }
        }
        let mut raison = self
            .humain
            .prevenir(b.req, situation, b.capture.as_deref(), wid)
            .await;
        raison.push_str(&sans_capture);
        if b.capture.is_some() {
            raison.push_str(" ; capture prise pour lui");
        }
        b.etape(barreau, ResultatEtape::Humain, raison);
    }
}

/// L'arrêt de l'échelle sur une tentative (refus, peut-être parti, sans effet non idempotent, partiel).
fn arreter(b: Bilan<'_>, t: &Tentative, code: Code) -> Enveloppe {
    let quoi = b.quoi();
    let (resume, suite) = match (t.effet, t.livraison) {
        (Effet::Refuse, _) => (
            format!("{quoi} refusé : {}", t.raison),
            Some("relis l'écran (`ecran regard`) : l'élément n'accepte pas ce geste".to_string()),
        ),
        (_, Livraison::PeutEtreEnvoye) => (
            format!("{quoi} : peut-être parti, effet inconnu"),
            Some(
                "relis l'écran (`ecran regard`) avant de refaire : le geste est peut-être parti"
                    .to_string(),
            ),
        ),
        (Effet::Partiel, _) => (
            format!("{quoi} : fait en partie seulement"),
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
            format!("{quoi} : envoyé, sans effet relu"),
            Some(
                "relis l'écran (`ecran regard`) avant de refaire : le geste est parti".to_string(),
            ),
        ),
    };
    b.finir(resume, t.effet, code, suite)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agir::{Fut, Photo, Verification};
    use ecran_commun::{Bouton, Options};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Un barreau factice : rend ce qu'on lui a dit, compte ses appels, peut traîner.
    struct Factice {
        barreau: Barreau,
        trouvaille: Mutex<Option<super::super::Trouvaille>>,
        tentative: Mutex<Option<Tentative>>,
        attente: Duration,
        appels: AtomicUsize,
    }

    impl Factice {
        fn p(barreau: Barreau, t: super::super::Trouvaille) -> Arc<Self> {
            Arc::new(Factice {
                barreau,
                trouvaille: Mutex::new(Some(t)),
                tentative: Mutex::new(None),
                attente: Duration::ZERO,
                appels: AtomicUsize::new(0),
            })
        }
        fn a(barreau: Barreau, t: Tentative) -> Arc<Self> {
            Arc::new(Factice {
                barreau,
                trouvaille: Mutex::new(None),
                tentative: Mutex::new(Some(t)),
                attente: Duration::ZERO,
                appels: AtomicUsize::new(0),
            })
        }
        fn lent(barreau: Barreau, t: Tentative, attente: Duration) -> Arc<Self> {
            Arc::new(Factice {
                barreau,
                trouvaille: Mutex::new(None),
                tentative: Mutex::new(Some(t)),
                attente,
                appels: AtomicUsize::new(0),
            })
        }
        fn appels(&self) -> usize {
            self.appels.load(Ordering::SeqCst)
        }
    }

    impl Percevoir for Factice {
        fn barreau(&self) -> Barreau {
            self.barreau
        }
        fn trouver<'a>(&'a self, _c: &'a Cible, _e: Instant) -> Fut<'a, super::super::Trouvaille> {
            Box::pin(async move {
                self.appels.fetch_add(1, Ordering::SeqCst);
                if !self.attente.is_zero() {
                    tokio::time::sleep(self.attente).await;
                }
                self.trouvaille
                    .lock()
                    .expect("verrou")
                    .clone()
                    .unwrap_or_else(super::super::Trouvaille::pas_ecrit)
            })
        }
    }

    impl Agir for Factice {
        fn barreau(&self) -> Barreau {
            self.barreau
        }
        fn faire<'a>(
            &'a self,
            _g: &'a Geste,
            _c: &'a Candidat,
            _o: &'a Options,
            _e: Instant,
        ) -> Fut<'a, Tentative> {
            Box::pin(async move {
                self.appels.fetch_add(1, Ordering::SeqCst);
                if !self.attente.is_zero() {
                    tokio::time::sleep(self.attente).await;
                }
                self.tentative
                    .lock()
                    .expect("verrou")
                    .clone()
                    .unwrap_or_else(Tentative::pas_ecrit)
            })
        }
    }

    /// Garde factice : refuse à partir du n-ième contrôle (0 = jamais) ; compte les gestes partis (`apres_geste`).
    struct GardeFactice {
        refuser_au: usize,
        code: Code,
        vus: AtomicUsize,
        partis: AtomicUsize,
    }
    impl Garde for GardeFactice {
        fn apres_geste(&self, _r: &Requete, _c: &Candidat) {
            self.partis.fetch_add(1, Ordering::SeqCst);
        }

        fn controler<'a>(
            &'a self,
            _r: &'a Requete,
            _c: Option<&'a Candidat>,
        ) -> Fut<'a, Result<(), Refus>> {
            Box::pin(async move {
                let n = self.vus.fetch_add(1, Ordering::SeqCst) + 1;
                if self.refuser_au != 0 && n >= self.refuser_au {
                    return Err(Refus {
                        code: self.code,
                        message: "ARRÊTÉ : [cadre] souris bougée par l'utilisateur — rien n'est exécuté"
                            .into(),
                        suite: Some("attends le GO de l'utilisateur".into()),
                    });
                }
                Ok(())
            })
        }
    }

    struct ResolveurFactice;
    impl Resoudre for ResolveurFactice {
        fn par_ref<'a>(&'a self, id: &'a str) -> Fut<'a, Result<Candidat, String>> {
            Box::pin(async move {
                let mut c = Candidat::vide();
                c.id = Some(id.to_string());
                c.nom = "Valider".into();
                c.role = "bouton".into();
                c.source = Some(match id {
                    "e1" => Barreau::P2Atspi,
                    "e2" => Barreau::P1Devtools,
                    "e3" => Barreau::P3Texte,
                    "e4" => Barreau::P4Qwen,
                    _ => return Err(format!("{id} inconnu du modèle")),
                });
                Ok(c)
            })
        }
        fn au_point(&self, x: i32, y: i32) -> Fut<'_, Candidat> {
            Box::pin(async move {
                let mut c = Candidat::vide();
                c.role = "point".into();
                c.nom = format!("({x}, {y})");
                c
            })
        }
        fn fenetre_de_travail(&self) -> Fut<'_, Candidat> {
            Box::pin(async { Candidat::vide() })
        }
    }

    struct VerifFactice(Option<bool>);
    impl Verifier for VerifFactice {
        fn avant<'a>(&'a self, _c: &'a Candidat, _a: Option<&'a str>) -> Fut<'a, Photo> {
            Box::pin(async { Photo::default() })
        }
        fn apres<'a>(
            &'a self,
            _p: &'a Photo,
            _a: Option<&'a str>,
            _e: Instant,
        ) -> Fut<'a, Verification> {
            let vu = self.0;
            Box::pin(async move {
                Verification {
                    attendu_vu: vu,
                    ..Default::default()
                }
            })
        }
    }

    struct HumainFactice {
        capture: Option<String>,
        appels: AtomicUsize,
    }
    impl Humain for HumainFactice {
        fn passer_la_main<'a>(&'a self, _r: &'a Requete, _s: &'a str) -> Fut<'a, String> {
            self.appels.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { "non prévenu (essai)".to_string() })
        }
        fn capturer<'a>(
            &'a self,
            _w: Option<u32>,
            _e: Instant,
        ) -> Fut<'a, Result<String, String>> {
            let c = self.capture.clone();
            Box::pin(async move { c.ok_or_else(|| "pas d'affichage".to_string()) })
        }
    }

    struct Banc {
        p: Vec<Arc<Factice>>,
        a: Vec<Arc<Factice>>,
        garde: Arc<GardeFactice>,
        verif: Option<bool>,
        delai: Duration,
        humain: Arc<HumainFactice>,
    }

    impl Banc {
        fn nouveau() -> Self {
            Banc {
                p: vec![],
                a: vec![],
                garde: Arc::new(GardeFactice {
                    refuser_au: 0,
                    code: Code::Stop,
                    vus: AtomicUsize::new(0),
                    partis: AtomicUsize::new(0),
                }),
                verif: None,
                delai: Duration::from_secs(5),
                humain: Arc::new(HumainFactice {
                    capture: None,
                    appels: AtomicUsize::new(0),
                }),
            }
        }
        fn echelle(&self) -> Echelle {
            Echelle {
                perception: self
                    .p
                    .iter()
                    .map(|f| f.clone() as Arc<dyn Percevoir>)
                    .collect(),
                actions: self.a.iter().map(|f| f.clone() as Arc<dyn Agir>).collect(),
                garde: self.garde.clone(),
                resolveur: Arc::new(ResolveurFactice),
                verificateur: Arc::new(VerifFactice(self.verif)),
                humain: self.humain.clone(),
                delai_defaut: self.delai,
                delai_max: DELAI_MAX,
                grace: Duration::from_millis(50),
            }
        }
    }

    fn clic(cible: Cible) -> Requete {
        Requete {
            lecteur: "claude".into(),
            geste: Geste::Cliquer {
                bouton: Bouton::Gauche,
                nombre: 1,
            },
            cible: Some(cible),
            options: Options::default(),
            etat: None,
        }
    }

    fn eref(id: &str) -> Cible {
        Cible::Ref { id: id.into() }
    }

    fn texte(m: &str) -> Cible {
        Cible::Texte {
            motif: m.into(),
            n: None,
            zone: None,
        }
    }

    fn candidat(nom: &str) -> Candidat {
        let mut c = Candidat::vide();
        c.nom = nom.into();
        c.role = "bouton".into();
        c
    }

    fn verifier_coherence(e: &Enveloppe) {
        assert!(e.coherente().is_ok(), "{:?} : {e:#?}", e.coherente());
    }

    fn requete(geste: Geste, cible: Option<Cible>) -> Requete {
        Requete {
            lecteur: "claude".into(),
            geste,
            cible,
            options: Options::default(),
            etat: None,
        }
    }

    fn remplir_geste(v: &str) -> Geste {
        Geste::Remplir {
            valeur: Saisie::Texte(v.into()),
            secret: false,
            mode: ModeRemplir::Remplacer,
            multiligne: false,
        }
    }

    /// Relecture du 11/11 : `remplir e7 "12,50"` relu « 1250 » sortait « ✓ … non vérifié », code 0. Un geste à état
    /// n'est un succès que RELU conforme ; envoyé sans relecture conforme = code 2, sans descendre.
    #[tokio::test]
    async fn geste_a_etat_non_relu_conforme_rend_code_2_sans_descendre() {
        for geste in [remplir_geste("12,50"), Geste::Cocher, Geste::Choisir { option: "Canada".into() }] {
            let mut banc = Banc::nouveau();
            let a1 = Factice::a(
                Barreau::A1Atspi,
                Tentative::envoye(
                    Effet::EnvoyeNonVerifie,
                    "SetTextContents : relu une autre valeur (4 caractère(s) au lieu de 5)",
                ),
            );
            let a3 = Factice::a(Barreau::A3Physique, Tentative::envoye(Effet::Verifie, "x"));
            banc.a = vec![a1.clone(), a3.clone()];
            let e = banc
                .echelle()
                .executer(&requete(geste.clone(), Some(eref("e1"))))
                .await;
            verifier_coherence(&e);
            assert!(!e.ok(), "{geste:?} : {e:#?}");
            assert_eq!(e.code_sortie, Code::Introuvable, "{geste:?}");
            assert!(e.resume.contains("NON relu conforme"), "{}", e.resume);
            assert_eq!((a1.appels(), a3.appels()), (1, 0), "le geste est parti : jamais rejoué");
        }
        // Un clic envoyé sans relecture possible reste « ✓ non vérifié » (code 0).
        assert_eq!(
            decider(
                &Geste::Cliquer { bouton: Bouton::Gauche, nombre: 1 },
                &Tentative::envoye(Effet::EnvoyeNonVerifie, "x")
            ),
            Decision::Reussi
        );
    }

    /// « Déjà fait » relu par A3 après un envoi d'A1 : c'est un succès vérifié, pas « aucun geste envoyé ».
    #[tokio::test]
    async fn deja_fait_apres_un_envoi_n_est_pas_aucun_geste() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::SansEffetProbable, "toggle, inchangé après stabilité"),
        );
        let a3 = Factice::a(Barreau::A3Physique, Tentative::deja_fait("relu coché avant d'agir"));
        banc.a = vec![a1, a3];
        let e = banc
            .echelle()
            .executer(&requete(Geste::Cocher, Some(eref("e1"))))
            .await;
        verifier_coherence(&e);
        assert!(e.ok(), "{e:#?}");
        assert_eq!(e.effet, Effet::Verifie);
        assert!(!e.resume.contains("aucun geste"), "{}", e.resume);
    }

    /// `--n K` : le rang désigne la liste du PREMIER barreau qui trouve ; moins de K là = arrêt, jamais le K-ième d'une
    /// autre source.
    #[tokio::test]
    async fn n_jamais_reinterprete_par_un_barreau_suivant() {
        let mut banc = Banc::nouveau();
        let p1 = Factice::p(
            Barreau::P1Devtools,
            super::super::Trouvaille::un(candidat("Supprimer"), ""),
        );
        let p2 = Factice::p(
            Barreau::P2Atspi,
            super::super::Trouvaille {
                candidats: vec![candidat("Supprimer"), candidat("Supprimer le dossier")],
                raison: String::new(),
                capture: None,
            },
        );
        let a2 = Factice::a(Barreau::A2Devtools, Tentative::envoye(Effet::Verifie, "x"));
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "x"));
        banc.p = vec![p1.clone(), p2.clone()];
        banc.a = vec![a1.clone(), a2.clone()];
        let mut r = clic(Cible::Texte {
            motif: "Supprimer".into(),
            n: Some(2),
            zone: None,
        });
        r.options = Options::default();
        let e = banc.echelle().executer(&r).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(p2.appels(), 0, "P2 n'est pas interrogé pour le n° 2");
        assert_eq!((a1.appels(), a2.appels()), (0, 0), "rien n'est parti");
        assert_eq!(e.livraison, Livraison::NonEnvoye);
    }

    /// `--coller` hors de `taper`, `--secret` sans `--coller`, et un saut de ligne dans `taper` (il partirait comme
    /// Entrée) : refus d'usage, code 1, rien n'est parti. Un texte COLLÉ garde ses sauts de ligne (finitions du 12/11).
    #[tokio::test]
    async fn coller_et_saut_de_ligne_refuses_en_code_1() {
        let banc = Banc::nouveau();
        let mut r = requete(Geste::Cocher, None);
        r.options.coller = true;
        let e = banc.echelle().executer(&r).await;
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("--coller"), "{}", e.resume);
        let mut r = requete(
            Geste::Taper {
                texte: Saisie::Texte("abc".into()),
            },
            None,
        );
        r.options.secret = true;
        let e = banc.echelle().executer(&r).await;
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("--secret"), "{}", e.resume);
        let r = requete(
            Geste::Taper {
                texte: Saisie::Texte("ab\ncd".into()),
            },
            None,
        );
        let e = banc.echelle().executer(&r).await;
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("Entrée"), "{}", e.resume);
        // Collé, le même texte n'est pas refusé pour son saut de ligne (il ne part pas comme une touche).
        let mut r = requete(
            Geste::Taper {
                texte: Saisie::Texte("ab\ncd".into()),
            },
            None,
        );
        r.options.coller = true;
        let e = banc.echelle().executer(&r).await;
        assert!(!e.resume.contains("Entrée"), "{}", e.resume);
    }

    /// Un eN lu sur l'image par la lecture de fond : P3 relit à l'instant sur sa boîte (capture liée), puis A4.
    #[tokio::test]
    async fn en_lu_sur_l_image_est_relu_a_l_instant_avant_a4() {
        struct ResolveurOcr;
        impl Resoudre for ResolveurOcr {
            fn par_ref<'a>(&'a self, id: &'a str) -> Fut<'a, Result<Candidat, String>> {
                Box::pin(async move {
                    let mut c = candidat("Valider");
                    c.id = Some(id.to_string());
                    c.source = Some(Barreau::P3Texte);
                    c.cle = Some("ocr|5|100|100|60|20|Valider".into());
                    c.boite = Some(crate::agir::Boite { x: 100, y: 100, w: 60, h: 20 });
                    Ok(c)
                })
            }
            fn au_point(&self, _x: i32, _y: i32) -> Fut<'_, Candidat> {
                Box::pin(async { Candidat::vide() })
            }
            fn fenetre_de_travail(&self) -> Fut<'_, Candidat> {
                Box::pin(async { Candidat::vide() })
            }
        }
        let mut banc = Banc::nouveau();
        let mut frais = candidat("Valider");
        frais.cle = Some("ocr|5|101|100|60|20|Valider".into());
        frais.boite = Some(crate::agir::Boite { x: 101, y: 100, w: 60, h: 20 });
        let p3 = Factice::p(Barreau::P3Texte, super::super::Trouvaille::un(frais, "lu"));
        let a4 = Factice::a(
            Barreau::A4PhysiqueTexte,
            Tentative::envoye(Effet::EnvoyeNonVerifie, "clic"),
        );
        banc.p = vec![p3.clone()];
        banc.a = vec![a4.clone()];
        let mut ech = banc.echelle();
        ech.resolveur = Arc::new(ResolveurOcr);
        let e = ech.executer(&clic(eref("e8"))).await;
        verifier_coherence(&e);
        assert!(e.ok(), "{e:#?}");
        assert_eq!((p3.appels(), a4.appels()), (1, 1));
        assert_eq!(e.cible.as_ref().and_then(|c| c.reference.clone()), Some("e8".into()));
    }

    /// Relecture du 11/11 : la capture remise à l'agent n'était pas en coordonnées écran, et rien ne le disait.
    #[test]
    fn la_capture_dit_son_origine_et_son_echelle() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::write(
            t.path().join("ecran.json"),
            r#"{"ts":1,"origine":[60,117],"echelle":0.75,"taille":[960,660],"mode":"écran"}"#,
        )
        .expect("json");
        let png = t.path().join("ecran.png");
        let r = repere_de_capture(&png.to_string_lossy()).expect("repère");
        assert_eq!(
            r,
            "origine 60,117, échelle 0.75 : point écran = origine + point image ÷ échelle"
        );
        let mut e = Enveloppe::pour("cliquer");
        e.resume = "« OK » ambiguë".into();
        e.code_sortie = Code::Introuvable;
        e.effet = Effet::SansEffetProbable;
        e.capture = Some(png.to_string_lossy().to_string());
        e.capture_repere = Some(r);
        let texte = ecran_commun::forme::texte(&e);
        assert!(texte.contains("(origine 60,117, échelle 0.75"), "{texte}");
    }

    /// Un résolveur qui connaît les zones de l'écran : `e5` est un bouton de gnome-shell, et la zone visée a son
    /// barreau de recherche.
    struct ResolveurZones {
        zone: Arc<Factice>,
    }
    impl Resoudre for ResolveurZones {
        fn par_ref<'a>(&'a self, id: &'a str) -> Fut<'a, Result<Candidat, String>> {
            Box::pin(async move {
                let mut c = candidat("Son");
                c.id = Some(id.to_string());
                c.source = Some(Barreau::P2Atspi);
                c.wid = Some(crate::modele::SHELL);
                Ok(c)
            })
        }
        fn au_point(&self, x: i32, y: i32) -> Fut<'_, Candidat> {
            ResolveurFactice.au_point(x, y)
        }
        fn fenetre_de_travail(&self) -> Fut<'_, Candidat> {
            Box::pin(async { Candidat::vide() })
        }
        fn percepteur_de_zone(&self, _z: ecran_commun::ZoneEcran) -> Option<Arc<dyn Percevoir>> {
            Some(self.zone.clone() as Arc<dyn Percevoir>)
        }
    }

    fn clic_zone(cible: Cible, zone: ecran_commun::ZoneEcran) -> Requete {
        let mut r = clic(cible);
        r.options.zone = Some(zone);
        r
    }

    /// 01-conception § 2 ter : `--zone barre|dock` a SON barreau de recherche — jamais P1 à P4 (la fenêtre active,
    /// une page, le texte lu) — et un élément de gnome-shell ne reçoit jamais d'action invisible : la souris, seule.
    #[tokio::test]
    async fn zone_visee_expres_son_propre_barreau_et_la_souris_seule() {
        use ecran_commun::ZoneEcran;
        let mut banc = Banc::nouveau();
        let p1 = Factice::p(Barreau::P1Devtools, super::super::Trouvaille::un(candidat("Son"), "dans la page"));
        let p2 = Factice::p(Barreau::P2Atspi, super::super::Trouvaille::un(candidat("Son"), "dans l'appli"));
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "action « click »"));
        let a3 = Factice::a(Barreau::A3Physique, Tentative::envoye(Effet::EnvoyeNonVerifie, "clic XTest"));
        banc.p = vec![p1.clone(), p2.clone()];
        banc.a = vec![a1.clone(), a3.clone()];
        let mut dans_la_barre = candidat("Son");
        dans_la_barre.wid = Some(crate::modele::SHELL);
        let zone = Factice::p(Barreau::P2Atspi, super::super::Trouvaille::un(dans_la_barre, "1 correspondance dans la barre du haut"));
        let mut ech = banc.echelle();
        ech.resolveur = Arc::new(ResolveurZones { zone: zone.clone() });
        let e = ech.executer(&clic_zone(texte("Son"), ZoneEcran::Barre)).await;
        verifier_coherence(&e);
        assert!(e.ok(), "{e:#?}");
        assert_eq!((p1.appels(), p2.appels(), zone.appels()), (0, 0, 1), "seul le barreau de la zone a cherché");
        assert_eq!((a1.appels(), a3.appels()), (0, 1), "gnome-shell : à la souris, jamais par une action AT-SPI");
        let a1_dit = e.chemin.iter().find(|c| c.barreau == Barreau::A1Atspi).expect("étape A1");
        assert!(a1_dit.raison.contains("à la souris seulement"), "{a1_dit:?}");
        // Un eN de gnome-shell (lu dans `regard --zone barre`), sans --zone : même règle, la souris seule.
        let e = ech.executer(&clic(eref("e5"))).await;
        assert!(e.ok(), "{e:#?}");
        assert_eq!((a1.appels(), a3.appels()), (0, 2));
        // Rien trouvé dans la zone : code 2, P1-P4 ne sont PAS appelés à la rescousse, la suite nomme la zone.
        *zone.trouvaille.lock().expect("verrou") = Some(super::super::Trouvaille::rien("0 correspondance dans le dock"));
        let e = ech.executer(&clic_zone(texte("Son"), ZoneEcran::Dock)).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.livraison, Livraison::NonEnvoye);
        assert_eq!((p1.appels(), p2.appels()), (0, 0));
        assert!(e.suite.as_deref().unwrap_or("").contains("ecran regard --zone dock"), "{:?}", e.suite);
        assert_eq!((a1.appels(), a3.appels()), (0, 2), "rien n'est parti");
    }

    #[tokio::test]
    async fn zone_visee_usages_refuses_avant_tout() {
        use ecran_commun::ZoneEcran;
        let mut banc = Banc::nouveau();
        let p2 = Factice::p(Barreau::P2Atspi, super::super::Trouvaille::un(candidat("Son"), "dans l'appli"));
        let a3 = Factice::a(Barreau::A3Physique, Tentative::envoye(Effet::Verifie, "clic"));
        banc.p = vec![p2.clone()];
        banc.a = vec![a3.clone()];
        let ech = banc.echelle();
        // Un eN se clique tel quel : `--zone` avec lui est une erreur d'usage.
        let e = ech.executer(&clic_zone(eref("e1"), ZoneEcran::Barre)).await;
        assert_eq!(e.code_sortie, Code::Usage, "{e:#?}");
        assert!(e.resume.contains("ne va pas avec un eN"), "{}", e.resume);
        // Deux zones à la fois.
        let deux = Cible::Texte {
            motif: "Son".into(),
            n: None,
            zone: Some(ecran_commun::Zone { x: 0, y: 0, l: 10, h: 10 }),
        };
        let e = ech.executer(&clic_zone(deux, ZoneEcran::Barre)).await;
        assert_eq!(e.code_sortie, Code::Usage);
        // Rien ne se tape dans la barre ni le dock.
        let mut r = requete(
            Geste::Taper {
                texte: Saisie::Texte("x".into()),
            },
            Some(texte("Son")),
        );
        r.options.zone = Some(ZoneEcran::Dock);
        let e = ech.executer(&r).await;
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("seulement cliquer, survoler, defiler"), "{}", e.resume);
        // Un service qui ne connaît pas les zones (résolveur sans milieu) : refus net, jamais un repli sur P1-P4.
        let e = ech.executer(&clic_zone(texte("Son"), ZoneEcran::Barre)).await;
        assert_eq!(e.code_sortie, Code::Usage, "{e:#?}");
        assert_eq!((p2.appels(), a3.appels()), (0, 0), "rien n'a cherché ni agi");
        // Un point visé exprès passe au barreau physique (qui juge la zone).
        let e = ech.executer(&clic_zone(Cible::Point { x: 2000, y: 16 }, ZoneEcran::Barre)).await;
        assert!(e.ok(), "{e:#?}");
        assert_eq!(a3.appels(), 1);
    }

    #[tokio::test]
    async fn succes_au_premier_barreau() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::Verifie, "action « click »"),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic XTest"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert!(e.ok(), "{e:#?}");
        assert_eq!(e.livraison, Livraison::Envoye);
        assert_eq!(e.chemin.len(), 1);
        assert_eq!(e.chemin[0].barreau, Barreau::A1Atspi);
        assert_eq!((a1.appels(), a3.appels()), (1, 0));
        assert_eq!(e.resume, "cliqué « Valider » (e1)");
        assert!(!e.rejouable());
    }

    #[tokio::test]
    async fn descente_sur_non_envoye() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::non_envoye("pas d'interface Action"),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::EnvoyeNonVerifie, "clic XTest"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert!(e.ok());
        assert_eq!(e.effet, Effet::EnvoyeNonVerifie);
        assert_eq!((a1.appels(), a3.appels()), (1, 1));
        let barreaux: Vec<_> = e.chemin.iter().map(|s| (s.barreau, s.resultat)).collect();
        assert_eq!(
            barreaux,
            vec![
                (Barreau::A1Atspi, ResultatEtape::NonEnvoye),
                (Barreau::A3Physique, ResultatEtape::Reussi)
            ]
        );
    }

    #[tokio::test]
    async fn arret_sur_peut_etre_envoye() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::peut_etre("NoReply de l'application"),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert!(!e.ok());
        assert_eq!(
            a3.appels(),
            0,
            "JAMAIS de barreau suivant après un geste peut-être parti"
        );
        assert_eq!(e.livraison, Livraison::PeutEtreEnvoye);
        assert!(!e.rejouable());
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert!(e.suite.as_deref().unwrap_or("").contains("relis"));
    }

    /// La fenêtre de travail n'est notée que pour un geste PARTI (ou relu « déjà fait ») : un clic refusé par le barreau
    /// (point hors de la zone de sa cible) ne la déplace plus (défaut 2 de l'écran réel, 12/11).
    #[tokio::test]
    async fn apres_geste_seulement_quand_le_geste_est_parti() {
        let cas: Vec<(Vec<Tentative>, usize)> = vec![
            (vec![Tentative::refus(Code::Introuvable, "le point tombe dans la zone « dock »")], 0),
            (vec![Tentative::non_envoye("pas d'action"), Tentative::non_envoye("fenêtre non activée")], 0),
            (vec![Tentative::non_envoye("pas d'action"), Tentative::envoye(Effet::EnvoyeNonVerifie, "clic")], 1),
            (vec![Tentative::peut_etre("échéance pendant le clic")], 1),
            (vec![Tentative::deja_fait("relu coché avant d'agir")], 1),
        ];
        for (tentatives, partis) in cas {
            let mut banc = Banc::nouveau();
            let barreaux = [Barreau::A1Atspi, Barreau::A3Physique];
            banc.a = tentatives
                .iter()
                .zip(barreaux)
                .map(|(t, b)| Factice::a(b, t.clone()))
                .collect();
            let garde = banc.garde.clone();
            let e = banc.echelle().executer(&requete(Geste::Cocher, Some(eref("e1")))).await;
            verifier_coherence(&e);
            assert_eq!(garde.partis.load(Ordering::SeqCst), partis, "{tentatives:?} → {e:#?}");
        }
    }

    #[tokio::test]
    async fn arret_sur_refus_de_garde_fou_au_depart() {
        let mut banc = Banc::nouveau();
        banc.garde = Arc::new(GardeFactice {
            refuser_au: 1,
            code: Code::Stop,
            vus: AtomicUsize::new(0),
            partis: AtomicUsize::new(0),
        });
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "click"));
        banc.a = vec![a1.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Stop);
        assert_eq!(a1.appels(), 0);
        assert_eq!(e.livraison, Livraison::NonEnvoye);
        assert!(ecran_commun::forme::texte(&e).starts_with("⛔ ARRÊTÉ"));
    }

    #[tokio::test]
    async fn refus_de_garde_fou_entre_deux_barreaux_n_est_pas_contourne() {
        let mut banc = Banc::nouveau();
        // 1er contrôle (départ) et 2e (avant A1) passent ; le 3e (avant A3) refuse : réservé par un autre.
        banc.garde = Arc::new(GardeFactice {
            refuser_au: 3,
            code: Code::Reserve,
            vus: AtomicUsize::new(0),
            partis: AtomicUsize::new(0),
        });
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::non_envoye("pas d'action"));
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Reserve);
        assert_eq!((a1.appels(), a3.appels()), (1, 0));
        assert_eq!(
            e.chemin.last().map(|s| s.resultat),
            Some(ResultatEtape::Refuse)
        );
    }

    #[tokio::test]
    async fn refus_d_un_barreau_arrete_l_echelle() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::refus(Code::Introuvable, "élément désactivé"),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert_eq!(a3.appels(), 0);
        assert_eq!(e.effet, Effet::Refuse);
        assert_eq!(e.code_sortie, Code::Introuvable);
    }

    #[tokio::test]
    async fn echeance_depassee_pendant_le_geste_est_peut_etre_partie() {
        let mut banc = Banc::nouveau();
        banc.delai = Duration::from_millis(80);
        let a1 = Factice::lent(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::Verifie, "trop tard"),
            Duration::from_millis(600),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let debut = Instant::now();
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert!(
            debut.elapsed() < Duration::from_millis(400),
            "échéance + grâce tenues"
        );
        assert_eq!(e.livraison, Livraison::PeutEtreEnvoye);
        assert_eq!(a3.appels(), 0);
        assert_eq!(e.code_sortie, Code::Introuvable);
    }

    #[tokio::test]
    async fn echeance_depassee_avant_le_geste_rien_n_est_parti() {
        let mut banc = Banc::nouveau();
        banc.delai = Duration::from_millis(60);
        // P1 traîne au-delà de l'échéance : P2 n'est pas essayé, aucun geste.
        let p1 = Arc::new(Factice {
            barreau: Barreau::P1Devtools,
            trouvaille: Mutex::new(Some(super::super::Trouvaille::rien("pas de page"))),
            tentative: Mutex::new(None),
            attente: Duration::from_millis(500),
            appels: AtomicUsize::new(0),
        });
        let p2 = Factice::p(
            Barreau::P2Atspi,
            super::super::Trouvaille::un(candidat("OK"), ""),
        );
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "click"));
        banc.p = vec![p1.clone(), p2.clone()];
        banc.a = vec![a1.clone()];
        let e = banc.echelle().executer(&clic(texte("OK"))).await;
        verifier_coherence(&e);
        assert_eq!((p2.appels(), a1.appels()), (0, 0));
        assert_eq!(e.livraison, Livraison::NonEnvoye);
        assert!(e.rejouable());
        assert_eq!(
            e.chemin.last().map(|s| s.resultat),
            Some(ResultatEtape::Delai)
        );
        assert!(e.resume.contains("délai"), "{}", e.resume);
    }

    #[tokio::test]
    async fn introuvable_partout_rend_p5_avec_la_raison_de_chaque_barreau() {
        let mut banc = Banc::nouveau();
        banc.p = vec![
            Factice::p(
                Barreau::P1Devtools,
                super::super::Trouvaille::rien("pas de page"),
            ),
            Factice::p(
                Barreau::P2Atspi,
                super::super::Trouvaille::rien("0 correspondance"),
            ),
            Factice::p(Barreau::P3Texte, super::super::Trouvaille::rien("")),
            Factice::p(
                Barreau::P4Qwen,
                super::super::Trouvaille::rien("témoin en désaccord"),
            ),
        ];
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "click"));
        banc.a = vec![a1.clone()];
        let e = banc.echelle().executer(&clic(texte("Envoyer"))).await;
        verifier_coherence(&e);
        assert_eq!(a1.appels(), 0);
        assert_eq!(e.code_sortie, Code::Introuvable);
        let etapes: Vec<_> = e
            .chemin
            .iter()
            .map(|s| (s.barreau, s.raison.as_str()))
            .collect();
        assert_eq!(etapes.len(), 5);
        assert_eq!(etapes[0], (Barreau::P1Devtools, "pas de page"));
        assert_eq!(etapes[1], (Barreau::P2Atspi, "0 correspondance"));
        assert_eq!(etapes[2], (Barreau::P3Texte, "0 correspondance"));
        assert_eq!(etapes[3], (Barreau::P4Qwen, "témoin en désaccord"));
        assert_eq!(etapes[4].0, Barreau::P5Humain);
        let t = ecran_commun::forme::texte(&e);
        assert!(
            t.starts_with("✗ « Envoyer » introuvable — chemin : devtools : pas de page · atspi : 0 correspondance"),
            "{t}"
        );
    }

    #[tokio::test]
    async fn idempotent_relu_inchange_descend_mais_pas_un_clic() {
        // Cocher : A1 envoie, relit inchangé → A3 essaie (et relit l'état avant d'agir : déjà fait).
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(
                Effet::SansEffetProbable,
                "action « toggle », relu décoché (3 lectures, 800 ms)",
            ),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::deja_fait("relu coché avant d'agir"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let mut req = clic(eref("e1"));
        req.geste = Geste::Cocher;
        let e = banc.echelle().executer(&req).await;
        verifier_coherence(&e);
        assert!(e.ok(), "{e:#?}");
        assert_eq!(a3.appels(), 1);
        // L'effet d'A1 est arrivé en retard, relu par A3 : vérifié (pas « déjà fait, aucun geste envoyé »).
        assert_eq!(e.effet, Effet::Verifie);
        assert_eq!(
            e.livraison,
            Livraison::Envoye,
            "la pire livraison : A1 avait envoyé"
        );
        assert!(!e.rejouable());
        // Le même « relu inchangé » sur un CLIC arrête tout : refaire un clic peut doubler l'effet.
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::SansEffetProbable, "relu inchangé"),
        );
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        banc.a = vec![a1.clone(), a3.clone()];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert_eq!(a3.appels(), 0);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.effet, Effet::SansEffetProbable);
    }

    #[tokio::test]
    async fn le_barreau_d_action_suit_la_source() {
        // Trouvée par le texte lu (P3) : seul A4 peut agir ; A1 et A3 ne sont jamais appelés.
        let mut banc = Banc::nouveau();
        banc.p = vec![
            Factice::p(
                Barreau::P1Devtools,
                super::super::Trouvaille::rien("pas de page"),
            ),
            Factice::p(
                Barreau::P2Atspi,
                super::super::Trouvaille::rien("0 correspondance"),
            ),
            Factice::p(
                Barreau::P3Texte,
                super::super::Trouvaille::un(candidat("Envoyer"), ""),
            ),
        ];
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "click"));
        let a3 = Factice::a(
            Barreau::A3Physique,
            Tentative::envoye(Effet::Verifie, "clic"),
        );
        let a4 = Factice::a(
            Barreau::A4PhysiqueTexte,
            Tentative::envoye(Effet::EnvoyeNonVerifie, "clic sur la ligne lue"),
        );
        banc.a = vec![a1.clone(), a3.clone(), a4.clone()];
        let e = banc.echelle().executer(&clic(texte("Envoyer"))).await;
        verifier_coherence(&e);
        assert!(e.ok());
        assert_eq!((a1.appels(), a3.appels(), a4.appels()), (0, 0, 1));
        assert_eq!(
            e.cible.as_ref().map(|c| c.source.as_str()),
            Some("texte lu")
        );
        // Et un eN venu de DevTools va à A2 d'abord.
        assert_eq!(
            barreaux_action(Some(Barreau::P1Devtools))[0],
            Barreau::A2Devtools
        );
        assert_eq!(barreaux_action(None), &[Barreau::A3Physique]);
    }

    #[tokio::test]
    async fn ambigu_arrete_avec_la_liste_et_n_choisit() {
        let mut banc = Banc::nouveau();
        let mut deux = super::super::Trouvaille::rien("");
        let mut c1 = candidat("OK");
        c1.id = Some("e7".into());
        c1.contexte = Some("« Confirmation »".into());
        let mut c2 = candidat("OK");
        c2.id = Some("e9".into());
        deux.candidats = vec![c1, c2];
        banc.p = vec![Factice::p(Barreau::P2Atspi, deux)];
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "click"));
        banc.a = vec![a1.clone()];
        let e = banc.echelle().executer(&clic(texte("OK"))).await;
        verifier_coherence(&e);
        assert_eq!(a1.appels(), 0);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.preuves.len(), 2);
        assert!(
            e.preuves[0].detail.contains("(e7)") && e.preuves[0].detail.contains("Confirmation")
        );
        // Avec --n 2 : le second.
        let e = banc
            .echelle()
            .executer(&clic(Cible::Texte {
                motif: "OK".into(),
                n: Some(2),
                zone: None,
            }))
            .await;
        assert!(e.ok(), "{e:#?}");
        assert_eq!(
            e.cible.as_ref().and_then(|c| c.reference.clone()),
            Some("e9".into())
        );
    }

    #[tokio::test]
    async fn barreaux_vides_rendent_le_chemin_pas_encore_ecrit() {
        // Le critère d'acceptation du socle, sans écran : tous les barreaux rendent « pas encore écrit ».
        let mut banc = Banc::nouveau();
        banc.a = vec![
            Factice::a(Barreau::A1Atspi, Tentative::pas_ecrit()),
            Factice::a(Barreau::A3Physique, Tentative::pas_ecrit()),
        ];
        let e = banc.echelle().executer(&clic(eref("e1"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert!(e.rejouable());
        let t = ecran_commun::forme::texte(&e);
        assert!(t.starts_with("✗ cliquer « Valider » (e1) : non fait, rien n'est parti — chemin : atspi : pas encore écrit · souris : pas encore écrit · Félix"), "{t}");
    }

    #[tokio::test]
    async fn eref_inconnu_et_usages() {
        let banc = Banc::nouveau();
        let e = banc.echelle().executer(&clic(eref("e999"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.chemin[0].barreau, Barreau::P5Humain);
        let e = banc
            .echelle()
            .executer(&clic(Cible::Ancienne { brute: "12".into() }))
            .await;
        assert_eq!(e.code_sortie, Code::Usage);
        let mut r = clic(eref("e1"));
        r.geste = Geste::Taper {
            texte: Saisie::Stdin,
        };
        assert_eq!(banc.echelle().executer(&r).await.code_sortie, Code::Usage);
        let mut r = clic(eref("e1"));
        r.cible = None;
        assert_eq!(
            banc.echelle().executer(&r).await.code_sortie,
            Code::Usage,
            "cliquer sans cible"
        );
    }

    #[tokio::test]
    async fn verifier_demande_et_non_vu_donne_code_2() {
        let mut banc = Banc::nouveau();
        banc.verif = Some(false);
        banc.a = vec![Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::EnvoyeNonVerifie, "click"),
        )];
        let mut r = clic(eref("e1"));
        r.options.verifier = Some("Confirmation".into());
        let e = banc.echelle().executer(&r).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.livraison, Livraison::Envoye);
        let mut banc = Banc::nouveau();
        banc.verif = Some(true);
        banc.a = vec![Factice::a(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::EnvoyeNonVerifie, "click"),
        )];
        let e = banc.echelle().executer(&r).await;
        assert!(e.ok());
        assert_eq!(e.effet, Effet::Verifie);
        assert!(ecran_commun::forme::texte(&e).contains("vérifié : « Confirmation » visible"));
    }

    #[test]
    fn regle_de_descente() {
        let clic = Geste::Cliquer {
            bouton: Bouton::Gauche,
            nombre: 1,
        };
        assert_eq!(
            decider(&clic, &Tentative::non_envoye("x")),
            Decision::Descendre
        );
        assert_eq!(
            decider(&clic, &Tentative::peut_etre("x")),
            Decision::Arreter(Code::Introuvable)
        );
        assert_eq!(
            decider(&clic, &Tentative::envoye(Effet::SansEffetProbable, "x")),
            Decision::Arreter(Code::Introuvable)
        );
        assert_eq!(
            decider(
                &Geste::Cocher,
                &Tentative::envoye(Effet::SansEffetProbable, "x")
            ),
            Decision::Descendre
        );
        assert_eq!(decider(&clic, &Tentative::deja_fait("x")), Decision::Reussi);
        assert_eq!(
            decider(&clic, &Tentative::refus(Code::Stop, "x")),
            Decision::Arreter(Code::Stop)
        );
        let mut t = Tentative::refus(Code::Stop, "x");
        t.livraison = Livraison::Envoye;
        assert_eq!(
            decider(&clic, &t),
            Decision::Arreter(Code::Introuvable),
            "pas d'arrêt de garde après envoi"
        );
    }

    #[tokio::test]
    async fn p5_laisse_une_capture_pour_utilisateur() {
        let mut banc = Banc::nouveau();
        banc.humain = Arc::new(HumainFactice {
            capture: Some("/banc/etat/ecran.png".into()),
            appels: AtomicUsize::new(0),
        });
        banc.p = vec![Factice::p(
            Barreau::P2Atspi,
            super::super::Trouvaille::rien("0 correspondance"),
        )];
        let e = banc.echelle().executer(&clic(texte("Absent"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(e.capture.as_deref(), Some("/banc/etat/ecran.png"));
        let fin = e.chemin.last().expect("P5");
        assert_eq!(fin.barreau, Barreau::P5Humain);
        assert!(fin.raison.contains("capture prise"), "{}", fin.raison);
        assert!(ecran_commun::forme::texte(&e).contains("→ capture : /banc/etat/ecran.png"));
    }

    #[tokio::test]
    async fn une_lecture_ne_passe_jamais_la_main_a_l_utilisateur() {
        let mut banc = Banc::nouveau();
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::non_envoye("pas de texte"));
        let a3 = Factice::a(Barreau::A3Physique, Tentative::non_envoye("lecture"));
        banc.a = vec![a1, a3];
        let mut r = clic(eref("e1"));
        r.geste = Geste::Lire;
        let e = banc.echelle().executer(&r).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert_eq!(banc.humain.appels.load(Ordering::SeqCst), 0);
        assert!(e.chemin.iter().all(|s| s.barreau != Barreau::A6Humain));
    }

    #[tokio::test]
    async fn attendre_ne_passe_pas_par_agir() {
        let banc = Banc::nouveau();
        let mut r = clic(texte("Enregistré"));
        r.geste = Geste::Attendre {
            texte: Some("Enregistré".into()),
            disparu: false,
            delai_s: 5.0,
        };
        let e = banc.echelle().executer(&r).await;
        assert_eq!(e.code_sortie, Code::Usage);
        assert!(e.resume.contains("/attendre"), "{}", e.resume);
    }

    #[tokio::test]
    async fn cible_lue_sur_l_image_dit_ou_elle_a_ete_trouvee_apres_la_preuve_du_geste() {
        let mut banc = Banc::nouveau();
        let mut c = candidat("Valider");
        c.boite = Some(crate::agir::Boite {
            x: 337,
            y: 180,
            w: 59,
            h: 28,
        });
        c.score = 0.97;
        banc.p = vec![
            Factice::p(Barreau::P2Atspi, super::super::Trouvaille::rien("fenêtre muette")),
            Factice::p(
                Barreau::P3Texte,
                super::super::Trouvaille::un(c, "1 correspondance(s) : « Valider »"),
            ),
        ];
        let a4 = Factice::a(
            Barreau::A4PhysiqueTexte,
            Tentative::envoye(Effet::Verifie, "clic").avec_preuve("relu", "boîte « Merci » apparue"),
        );
        banc.a = vec![a4.clone()];
        let e = banc.echelle().executer(&clic(texte("Valider"))).await;
        verifier_coherence(&e);
        assert_eq!(e.code_sortie, Code::Succes);
        assert_eq!(a4.appels(), 1);
        assert_eq!(e.preuves[0].quoi, "relu", "la preuve du geste reste en tête");
        let t = e.preuves.last().expect("trouvé");
        assert_eq!(t.quoi, "trouvé");
        assert!(t.detail.contains("boîte 337,180 59×28"), "{}", t.detail);
        assert!(t.detail.contains("confiance 97 %"), "{}", t.detail);
    }

    /// Relecture du 12/11 (commande tuée puis rejouée) : pendant qu'un geste détaché est en cours, un second geste
    /// est refusé AUSSITÔT (code 2, rien n'est parti) au lieu d'attendre son tour puis de partir — un seul clic
    /// reçu pour une seule intention. Une lecture, elle, attend son tour.
    #[tokio::test]
    async fn second_geste_refuse_pendant_le_premier() {
        let mut b = Banc::nouveau();
        let a1 = Factice::lent(
            Barreau::A1Atspi,
            Tentative::envoye(Effet::Verifie, "clic"),
            Duration::from_millis(900),
        );
        b.a = vec![a1.clone()];
        let t = tempfile::tempdir().expect("tmp");
        let d = super::super::gardes::Dossiers {
            etat: t.path().join("etat"),
            reel: t.path().join("reel"),
        };
        let moteur = Arc::new(super::super::Moteur::avec(b.echelle(), d.clone()));
        let m1 = moteur.clone();
        let premier = tokio::spawn(async move { m1.agir(clic(eref("e1"))).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let vue = super::super::action_courante(&d.etat).expect("action décrite pendant le geste");
        assert_eq!((vue.agent.as_str(), vue.verbe.as_str(), vue.cible.as_str()), ("claude", "cliquer", "e1"));
        assert!(!vue.lecture);
        let t0 = std::time::Instant::now();
        let second = moteur.agir(clic(eref("e1"))).await;
        assert!(t0.elapsed() < Duration::from_millis(600), "refusé sans attendre : {:?}", t0.elapsed());
        assert_eq!(second.code_sortie, Code::Introuvable);
        assert_eq!(second.livraison, Livraison::NonEnvoye, "{second:#?}");
        assert!(second.resume.contains("l'action précédente (cliquer e1"), "{}", second.resume);
        assert!(second.suite.as_deref().unwrap_or("").contains("ne rejoue pas"));
        let p = premier.await.expect("premier");
        assert_eq!(p.effet, Effet::Verifie);
        assert_eq!(a1.appels.load(Ordering::SeqCst), 1, "UN seul geste envoyé pour deux demandes");
        assert!(super::super::action_courante(&d.etat).is_none(), "plus rien en cours");
        // Une lecture derrière un geste attend son tour (elle ne double rien).
        let m2 = moteur.clone();
        let troisieme = tokio::spawn(async move { m2.agir(clic(eref("e1"))).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let lecture = moteur.agir(requete(Geste::Lire, Some(eref("e1")))).await;
        assert!(!lecture.resume.contains("l'action précédente"), "{}", lecture.resume);
        let _ = troisieme.await;
    }

    /// Relecture du 12/11 : une cible vérifiée sur l'image AVANT l'attente du tour (ancienne référence `tN`) ne part
    /// plus si le tour s'est fait attendre — rien n'est envoyé, le barreau n'est jamais appelé.
    #[tokio::test]
    async fn cible_verifiee_avant_une_longue_attente_ne_part_pas() {
        let mut b = Banc::nouveau();
        let a1 = Factice::a(Barreau::A1Atspi, Tentative::envoye(Effet::Verifie, "clic"));
        b.a = vec![a1.clone()];
        let t = tempfile::tempdir().expect("tmp");
        let d = super::super::gardes::Dossiers { etat: t.path().join("etat"), reel: t.path().join("reel") };
        let moteur = super::super::Moteur::avec(b.echelle(), d);
        let vieille = std::time::Instant::now() - Duration::from_millis(900);
        let e = moteur.agir_verifie(clic(eref("e1")), Some(vieille)).await;
        assert_eq!(e.livraison, Livraison::NonEnvoye, "{e:#?}");
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert!(e.resume.contains("vérifiée sur l'image il y a"), "{}", e.resume);
        assert_eq!(a1.appels.load(Ordering::SeqCst), 0);
        let e = moteur.agir_verifie(clic(eref("e1")), Some(std::time::Instant::now())).await;
        assert_eq!(e.effet, Effet::Verifie, "vérification fraîche : le geste part");
        assert_eq!(a1.appels.load(Ordering::SeqCst), 1);
    }
}
