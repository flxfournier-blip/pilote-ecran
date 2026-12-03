//! L'enveloppe : la seule forme de réponse d'une action (01-conception § 2).
//!
//! Champs JSON : `ok`, `geste`, `resume`, `cible{ref,nom,role,source}`, `livraison`, `effet`, `rejouable`,
//! `chemin[]`, `preuves[]`, `apparus[]`, `suite`, `capture`, `code_sortie`, `duree_ms`, `lu` (texte lu, `lire`).
//! `ok` et `rejouable` sont DÉRIVÉS (du code et de la livraison) : ils n'existent pas comme champs Rust et sont
//! ignorés à la lecture, pour qu'ils ne puissent jamais contredire le reste.
//!
//! Inspiration (idées, pas de code) : l'enveloppe livraison / effet / chemin de Cua (MIT) et les « delivery
//! semantics » d'agent-desktop (Apache-2.0) — voir `NOTICE.md`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Ce qui est parti vers l'application. Ordre : `NonEnvoye` < `Envoye` < `PeutEtreEnvoye` (du plus sûr au moins
/// sûr) ; la livraison d'une action entière est la pire de ses tentatives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Livraison {
    /// Preuve que rien n'est parti : on peut descendre au barreau suivant, ou rejouer.
    NonEnvoye,
    /// Parti (l'application l'a reçu).
    Envoye,
    /// On ne sait pas (délai pendant le geste, erreur D-Bus `NoReply`…) : JAMAIS rejoué, jamais descendu.
    PeutEtreEnvoye,
}

/// Ce que le geste a produit, d'après une relecture (jamais d'après un `true` rendu par une API).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effet {
    /// Relu : l'effet attendu est là.
    Verifie,
    /// Envoyé, effet non relu (pas de moyen de relire, ou relecture pas encore écrite).
    EnvoyeNonVerifie,
    /// Relu inchangé (ou rien n'a pu partir) : le geste n'a probablement rien fait.
    SansEffetProbable,
    /// Une partie seulement (texte tronqué, frappe interrompue…).
    Partiel,
    /// Refusé : garde-fou (STOP, réservation, fenêtre de Félix), usage, ou cible impropre (désactivée…).
    Refuse,
    /// Déjà dans l'état voulu : aucun geste n'a été nécessaire.
    DejaFait,
}

/// Les barreaux de l'échelle (01-conception § 2) : P = percevoir (trouver la cible), A = agir (faire le geste).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Barreau {
    P1Devtools,
    P2Atspi,
    P3Texte,
    P4Qwen,
    P5Humain,
    A1Atspi,
    A2Devtools,
    A3Physique,
    A4PhysiqueTexte,
    A5PhysiqueQwen,
    A6Humain,
}

impl Barreau {
    /// Les barreaux de perception, dans l'ordre de l'échelle (P5 est le terminal humain).
    pub const PERCEPTION: [Barreau; 4] = [
        Barreau::P1Devtools,
        Barreau::P2Atspi,
        Barreau::P3Texte,
        Barreau::P4Qwen,
    ];

    /// Nom court lisible dans le chemin (« atspi », « devtools », « souris », « texte lu », « qwen », « Félix »).
    pub fn nom(self) -> &'static str {
        match self {
            Barreau::P1Devtools | Barreau::A2Devtools => "devtools",
            // Sous Windows, la lecture d'interface passe par UI Automation ; et la main passe à l'utilisateur du poste.
            Barreau::P2Atspi | Barreau::A1Atspi if cfg!(windows) => "uia",
            Barreau::P2Atspi | Barreau::A1Atspi => "atspi",
            Barreau::P3Texte => "texte lu",
            Barreau::P4Qwen => "qwen",
            Barreau::P5Humain | Barreau::A6Humain if cfg!(windows) => "l'utilisateur",
            Barreau::P5Humain | Barreau::A6Humain => "Félix",
            Barreau::A3Physique => "souris",
            Barreau::A4PhysiqueTexte => "souris (texte lu)",
            Barreau::A5PhysiqueQwen => "souris (qwen)",
        }
    }

    pub fn est_perception(self) -> bool {
        matches!(
            self,
            Barreau::P1Devtools
                | Barreau::P2Atspi
                | Barreau::P3Texte
                | Barreau::P4Qwen
                | Barreau::P5Humain
        )
    }

    pub fn est_humain(self) -> bool {
        matches!(self, Barreau::P5Humain | Barreau::A6Humain)
    }
}

/// L'issue d'une étape du chemin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultatEtape {
    /// Perception : cible trouvée de façon unique.
    Trouve,
    /// Perception : plusieurs candidats, rien ne permet de choisir.
    Ambigu,
    /// Perception : rien (ou source indisponible : la raison le dit).
    Introuvable,
    /// Action : faite (envoyée et jugée bonne, ou déjà faite).
    Reussi,
    /// Action : preuve que rien n'est parti.
    NonEnvoye,
    /// Action : peut-être partie — arrêt de l'échelle.
    PeutEtreEnvoye,
    /// Action : envoyée, relue inchangée.
    SansEffet,
    /// Action : partielle.
    Partiel,
    /// Refus (garde-fou, usage, cible impropre) — arrêt de l'échelle.
    Refuse,
    /// Échéance de l'action atteinte.
    Delai,
    /// Barreau humain : la main passe à Félix.
    Humain,
}

impl ResultatEtape {
    /// Étape réussie (affichée « nom (raison) » plutôt que « nom : raison »).
    pub fn reussie(self) -> bool {
        matches!(self, ResultatEtape::Trouve | ResultatEtape::Reussi)
    }
}

/// Une étape du chemin : quel barreau, quelle issue, pourquoi.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EtapeChemin {
    pub barreau: Barreau,
    pub resultat: ResultatEtape,
    pub raison: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub livraison: Option<Livraison>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effet: Option<Effet>,
}

/// Une preuve : ce qui a été relu, vu, comparé. Ne contient JAMAIS une valeur saisie secrète.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preuve {
    /// Nature : `relu`, `apparu`, `hit-test`, `pixels`, `candidat`, `etat`…
    pub quoi: String,
    pub detail: String,
}

impl Preuve {
    pub fn new(quoi: impl Into<String>, detail: impl Into<String>) -> Self {
        Preuve {
            quoi: quoi.into(),
            detail: detail.into(),
        }
    }
}

/// Une fenêtre ou une boîte apparue pendant l'action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Apparu {
    /// `fenetre`, `dialogue`, `alerte`, `menu`…
    pub genre: String,
    pub titre: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// La cible telle qu'elle a été résolue.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CibleVue {
    /// `eN` si la cible est un élément du modèle.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub nom: String,
    pub role: String,
    /// Nom court de la source qui l'a trouvée (« atspi », « devtools », « texte lu », « qwen », « point »…).
    pub source: String,
}

/// Les codes de sortie du contrat (`cartes/05` § 5.1, n° 16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// 0 : réussi.
    Succes,
    /// 1 : erreur d'usage (arguments, service injoignable, forme non portée…).
    Usage,
    /// 2 : introuvable, ambigu, non conforme, délai, sans effet, peut-être parti.
    Introuvable,
    /// 3 : STOP (Félix a bougé la souris) — seul `ecran reprendre` lève.
    Stop,
    /// 4 : écran réservé par un autre agent.
    Reserve,
}

impl Code {
    pub fn valeur(self) -> u8 {
        match self {
            Code::Succes => 0,
            Code::Usage => 1,
            Code::Introuvable => 2,
            Code::Stop => 3,
            Code::Reserve => 4,
        }
    }

    /// Un code inconnu est lu comme une erreur d'usage (jamais comme un succès).
    pub fn depuis(v: u8) -> Code {
        match v {
            0 => Code::Succes,
            2 => Code::Introuvable,
            3 => Code::Stop,
            4 => Code::Reserve,
            _ => Code::Usage,
        }
    }

    /// Arrêt ou refus de garde-fou : seuls ceux-là portent `⛔` (aspirer.py prend tout `⛔` pour un arrêt).
    pub fn est_arret(self) -> bool {
        matches!(self, Code::Stop | Code::Reserve)
    }
}

impl Serialize for Code {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(self.valeur())
    }
}

impl<'de> Deserialize<'de> for Code {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Code::depuis(u8::deserialize(d)?))
    }
}

fn par_defaut_code() -> Code {
    Code::Usage
}
fn par_defaut_livraison() -> Livraison {
    Livraison::NonEnvoye
}
fn par_defaut_effet() -> Effet {
    Effet::Refuse
}

/// La réponse d'une action.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Enveloppe {
    /// Le verbe (`cliquer`, `remplir`…) ; jamais la valeur saisie.
    #[serde(default)]
    pub geste: String,
    /// La phrase de la première ligne, sans le signe ni le chemin (« cliqué « Valider » (e12) »).
    #[serde(default)]
    pub resume: String,
    #[serde(default)]
    pub cible: Option<CibleVue>,
    #[serde(default = "par_defaut_livraison")]
    pub livraison: Livraison,
    #[serde(default = "par_defaut_effet")]
    pub effet: Effet,
    #[serde(default)]
    pub chemin: Vec<EtapeChemin>,
    #[serde(default)]
    pub preuves: Vec<Preuve>,
    #[serde(default)]
    pub apparus: Vec<Apparu>,
    /// L'appel suivant conseillé, toujours sûr à lancer tel quel (une lecture, jamais une montée en autorité).
    #[serde(default)]
    pub suite: Option<String>,
    /// Chemin d'une capture à regarder (repli image), s'il y en a une.
    #[serde(default)]
    pub capture: Option<String>,
    /// Le repère de cette capture : son origine à l'écran et son échelle (une capture de fenêtre ne commence pas en
    /// 0,0, et une grande image est réduite) — « point écran = origine + point image ÷ échelle ».
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_repere: Option<String>,
    #[serde(default = "par_defaut_code")]
    pub code_sortie: Code,
    #[serde(default)]
    pub duree_ms: u64,
    /// Le texte lu (`lire eN`) ; jamais une valeur secrète (un mot de passe sort en puces ou pas du tout).
    #[serde(default)]
    pub lu: Option<String>,
}

impl Enveloppe {
    /// Une enveloppe vide pour un verbe (rien n'est parti, refus d'usage par défaut) : à compléter.
    pub fn pour(geste: &str) -> Self {
        Enveloppe {
            geste: geste.to_string(),
            resume: String::new(),
            cible: None,
            livraison: Livraison::NonEnvoye,
            effet: Effet::Refuse,
            chemin: vec![],
            preuves: vec![],
            apparus: vec![],
            suite: None,
            capture: None,
            capture_repere: None,
            code_sortie: Code::Usage,
            duree_ms: 0,
            lu: None,
        }
    }

    /// Erreur d'usage (code 1) : rien n'est parti.
    pub fn usage(geste: &str, message: impl Into<String>) -> Self {
        let mut e = Enveloppe::pour(geste);
        e.resume = message.into();
        e
    }

    /// DÉRIVÉ : succès ⇔ code 0.
    pub fn ok(&self) -> bool {
        self.code_sortie == Code::Succes
    }

    /// DÉRIVÉ : rejouer est sûr seulement si rien n'est parti.
    pub fn rejouable(&self) -> bool {
        self.livraison == Livraison::NonEnvoye
    }

    /// Contrôle de cohérence (tests et assertions de l'orchestrateur) : un succès a un effet de succès, un refus de
    /// garde-fou n'a rien envoyé, un « peut-être parti » n'est jamais un succès.
    pub fn coherente(&self) -> Result<(), String> {
        if self.ok()
            && !matches!(
                self.effet,
                Effet::Verifie | Effet::EnvoyeNonVerifie | Effet::DejaFait
            )
        {
            return Err(format!("succès avec l'effet {:?}", self.effet));
        }
        if self.ok() && self.livraison == Livraison::PeutEtreEnvoye {
            return Err("succès alors que le geste est peut-être parti".into());
        }
        if self.code_sortie.est_arret() && self.livraison != Livraison::NonEnvoye {
            return Err("arrêt de garde-fou après envoi".into());
        }
        if self.effet == Effet::Refuse && self.ok() {
            return Err("refus marqué réussi".into());
        }
        Ok(())
    }
}

/// Vue sérialisée : l'ordre des champs est celui du contrat, avec les champs dérivés.
#[derive(Serialize)]
struct Vue<'a> {
    ok: bool,
    geste: &'a str,
    resume: &'a str,
    cible: &'a Option<CibleVue>,
    livraison: Livraison,
    effet: Effet,
    rejouable: bool,
    chemin: &'a [EtapeChemin],
    preuves: &'a [Preuve],
    apparus: &'a [Apparu],
    suite: &'a Option<String>,
    capture: &'a Option<String>,
    code_sortie: Code,
    duree_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    lu: &'a Option<String>,
}

impl Serialize for Enveloppe {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Vue {
            ok: self.ok(),
            geste: &self.geste,
            resume: &self.resume,
            cible: &self.cible,
            livraison: self.livraison,
            effet: self.effet,
            rejouable: self.rejouable(),
            chemin: &self.chemin,
            preuves: &self.preuves,
            apparus: &self.apparus,
            suite: &self.suite,
            capture: &self.capture,
            code_sortie: self.code_sortie,
            duree_ms: self.duree_ms,
            lu: &self.lu,
        }
        .serialize(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejouable_et_ok_sont_derives() {
        let mut e = Enveloppe::pour("cliquer");
        e.livraison = Livraison::Envoye;
        e.effet = Effet::Verifie;
        e.code_sortie = Code::Succes;
        let v = serde_json::to_value(&e).expect("json");
        assert_eq!(v["ok"], true);
        assert_eq!(v["rejouable"], false);
        assert_eq!(v["code_sortie"], 0);
        assert_eq!(v["livraison"], "envoye");
        // Un JSON qui ment sur `ok` ou `rejouable` est ignoré à la lecture : ils sont recalculés.
        let mut faux = v.clone();
        faux["ok"] = false.into();
        faux["rejouable"] = true.into();
        let relu: Enveloppe = serde_json::from_value(faux).expect("relu");
        assert!(relu.ok());
        assert!(!relu.rejouable());
        assert_eq!(relu, e);
    }

    #[test]
    fn noms_des_barreaux() {
        assert_eq!(Barreau::A1Atspi.nom(), "atspi");
        assert_eq!(Barreau::P3Texte.nom(), "texte lu");
        assert_eq!(Barreau::A6Humain.nom(), "Félix");
        assert_eq!(
            serde_json::to_string(&Barreau::A4PhysiqueTexte).expect("json"),
            "\"a4_physique_texte\""
        );
        assert!(Barreau::P4Qwen.est_perception());
        assert!(!Barreau::A3Physique.est_perception());
    }

    #[test]
    fn codes() {
        for c in [
            Code::Succes,
            Code::Usage,
            Code::Introuvable,
            Code::Stop,
            Code::Reserve,
        ] {
            assert_eq!(Code::depuis(c.valeur()), c);
        }
        assert_eq!(Code::depuis(42), Code::Usage);
        assert!(
            Code::Stop.est_arret() && Code::Reserve.est_arret() && !Code::Introuvable.est_arret()
        );
    }

    #[test]
    fn coherence() {
        let mut e = Enveloppe::pour("cliquer");
        assert!(e.coherente().is_ok());
        e.code_sortie = Code::Succes;
        assert!(e.coherente().is_err(), "succès avec effet Refuse");
        e.effet = Effet::Verifie;
        e.livraison = Livraison::PeutEtreEnvoye;
        assert!(e.coherente().is_err());
    }
}
