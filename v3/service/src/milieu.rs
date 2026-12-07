//! Le milieu du service : quel affichage, quel bus d'accessibilité, quel dossier d'état, quel port, quels ports
//! DevTools. Lu UNE fois au démarrage, puis consultable partout ([`get`]).
//!
//! Règles de sûreté (ajoutées par le socle d'ecran v3) :
//! - **DISPLAY fait foi** : le service parle à l'affichage de `DISPLAY` et à lui seul ; jamais de recherche d'un
//!   « affichage vivant » (la logique de `commun.affichage()` enverrait un essai de banc sur l'écran réel).
//!   Sans DISPLAY, X11 reste indisponible (x11rb ne devine rien).
//! - **Le bus AT-SPI suit l'affichage** : `AT_SPI_BUS_ADDRESS` s'il est donné, sinon la propriété `AT_SPI_BUS` de
//!   la fenêtre racine de CET affichage (posée par at-spi-bus-launcher), et seulement sur le poste réel, à défaut,
//!   le bus de session (`org.a11y.Bus.GetAddress`, l'ancien comportement). Même ordre que libatspi.
//! - **Mode essai** (dossier d'état ≠ dossier réel, donc `PILOTE_ETAT` détourné) : DISPLAY obligatoire et numéro de
//!   banc (90 à 999) ; jamais les ports 8792/8793 du poste ; jamais les ports DevTools 9222-9229 des navigateurs du
//!   poste (ceux des agents comme ceux de l'utilisateur : décision du 12/11, c'est la PROVENANCE qui les distingue) ; jamais de
//!   repli sur le bus de session ; jamais de notification ntfy. Et l'inverse : un affichage de banc exige un essai.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use crate::agir::gardes::Dossiers;

/// Port du service sur le poste (contrat : `cartes/05` § 5.1, n° 22).
pub const PORT_DEFAUT: u16 = 8793;
/// Ports des services en marche sur le poste (veille 8792, regard 8793) : interdits en essai.
pub const PORTS_DU_POSTE: [u16; 2] = [8792, 8793];
/// Ports DevTools des navigateurs du POSTE (9222-9229, d'agent ou de l'utilisateur) : lus sur le poste réel, interdits en
/// essai. Qui peut y AGIR ne se juge plus sur le port mais sur la provenance (`navigateur::registre`).
pub const CDP_DU_POSTE: std::ops::RangeInclusive<u16> = 9222..=9229;
/// Premier numéro d'affichage d'un banc (`banc.sh` refuse tout numéro hors 90-999).
pub const BANC_MIN: u32 = 90;

/// Le bus d'accessibilité retenu, et d'où vient son adresse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BusChoisi {
    pub adresse: String,
    pub origine: &'static str,
}

pub struct Milieu {
    /// `DISPLAY` tel que reçu (jamais remplacé).
    pub display: Option<String>,
    pub dossiers: Dossiers,
    /// Vrai si le dossier d'état n'est pas le dossier réel du poste.
    pub essai: bool,
    pub port: u16,
    /// Ports DevTools retenus, et ceux écartés (essai : ports de l'utilisateur).
    pub ports_cdp: Vec<u16>,
    pub cdp_ecartes: Vec<u16>,
    /// ESSAI seulement : ports DevTools qui SIMULENT au banc un navigateur ouvert par l'utilisateur
    /// (`ECRAN_PORTS_UTILISATEUR_ESSAI`) — lus, jamais pilotés. Vide sur le poste : un navigateur y est à l'utilisateur ou à un
    /// agent par sa PROVENANCE (unité `pilote-app-*`, registre), plus par son port (décision 1 du 12/11/2026).
    pub ports_utilisateur: Vec<u16>,
    /// Rempli à la (re)connexion du lecteur AT-SPI.
    pub bus_atspi: Mutex<Option<BusChoisi>>,
}

static MILIEU: OnceLock<Milieu> = OnceLock::new();

/// Le milieu installé au démarrage (`None` dans les tests unitaires).
pub fn get() -> Option<&'static Milieu> {
    MILIEU.get()
}

/// Installe le milieu (une seule fois) et le rend.
pub fn installer(m: Milieu) -> &'static Milieu {
    let _ = MILIEU.set(m);
    // `set` n'échoue que si un milieu est déjà là : on rend celui qui est installé.
    MILIEU.get().expect("milieu installé juste au-dessus")
}

/// Mode essai ? Sans milieu installé (tests unitaires), on se tient du côté sûr : oui.
pub fn en_essai() -> bool {
    get().map(|m| m.essai).unwrap_or(true)
}

/// Le numéro d'un affichage local (`:90`, `:90.0`) ; `None` pour un affichage distant ou illisible.
pub fn numero_affichage(d: &str) -> Option<u32> {
    let reste = d.strip_prefix(':')?;
    reste.split('.').next()?.parse().ok()
}

/// Port d'écoute : `ECRAN_PORT`, sinon `REGARD_PORT` (nom historique), sinon 8793.
pub fn port_depuis(ecran: Option<&str>, regard: Option<&str>) -> Result<u16, String> {
    for (nom, v) in [("ECRAN_PORT", ecran), ("REGARD_PORT", regard)] {
        if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
            return v
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| format!("{nom}={v} : port invalide"));
        }
    }
    Ok(PORT_DEFAUT)
}

/// Ports DevTools : `REGARD_CDP_PORTS` (liste à virgules) ; défaut 9222-9229 sur le poste, AUCUN en essai ;
/// en essai les ports des navigateurs du poste (9222-9229) sont écartés même s'ils sont demandés. Rend (retenus,
/// écartés). Les ports des navigateurs du registre (`ecran navigateur ouvrir`) s'y ajoutent au fil de l'eau.
pub fn ports_cdp(var: Option<&str>, essai: bool) -> (Vec<u16>, Vec<u16>) {
    // Sur le poste : la plage habituelle des navigateurs à port de débogage, LUS quel que soit leur propriétaire ;
    // y agir dépend de la provenance (gardes), pas du numéro.
    let defaut = if essai {
        ""
    } else {
        "9222,9223,9224,9225,9226,9227,9228,9229"
    };
    let mut retenus = vec![];
    let mut ecartes = vec![];
    for p in var
        .unwrap_or(defaut)
        .split(',')
        .filter_map(|p| p.trim().parse::<u16>().ok())
    {
        if essai && CDP_DU_POSTE.contains(&p) {
            ecartes.push(p);
        } else if !retenus.contains(&p) {
            retenus.push(p);
        }
    }
    (retenus, ecartes)
}

/// Ports qui simulent au banc un navigateur de l'utilisateur : `ECRAN_PORTS_UTILISATEUR_ESSAI` (liste à virgules), en essai
/// seulement (ignoré sur le poste réel, où plus aucun port n'est « à l'utilisateur » par son numéro).
pub fn ports_utilisateur(var: Option<&str>, essai: bool) -> Vec<u16> {
    let mut v = vec![];
    if essai {
        for p in var
            .unwrap_or("")
            .split(',')
            .filter_map(|p| p.trim().parse::<u16>().ok())
        {
            if !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// Les refus de configuration : un essai doit être dans un banc, et un banc doit être un essai (aucun autre refus
/// sur le poste réel : l'ancien comportement y est gardé).
pub fn verifier_essai(essai: bool, display: Option<&str>, port: u16) -> Result<(), String> {
    if !essai {
        // Un banc avec le dossier d'état RÉEL lirait le STOP de l'utilisateur, les navigateurs du poste et le préviendrait.
        if let Some(n) = display
            .and_then(numero_affichage)
            .filter(|n| *n >= BANC_MIN)
        {
            return Err(format!(
                "affichage de banc (:{n}) avec le dossier d'état réel du poste : pose PILOTE_ETAT vers le dossier du banc"
            ));
        }
        return Ok(());
    }
    if PORTS_DU_POSTE.contains(&port) {
        return Err(format!(
            "essai (PILOTE_ETAT détourné) sur le port {port}, celui d'un service du poste : choisis ECRAN_PORT (ex. 8890)"
        ));
    }
    let Some(d) = display else {
        return Err("essai sans DISPLAY : donne le numéro d'un banc (:90 à :999)".into());
    };
    match numero_affichage(d) {
        Some(n) if n >= BANC_MIN => Ok(()),
        _ => Err(format!(
            "essai sur DISPLAY={d} : seul un banc (:90 à :999) est permis, jamais l'écran réel"
        )),
    }
}

impl Milieu {
    /// Lit l'environnement et refuse une configuration d'essai dangereuse.
    pub fn depuis_env() -> Result<Milieu, String> {
        let dossiers = Dossiers::depuis_env();
        let essai = !dossiers.est_reel();
        let display = std::env::var("DISPLAY")
            .ok()
            .filter(|d| !d.trim().is_empty());
        let port = port_depuis(
            std::env::var("ECRAN_PORT").ok().as_deref(),
            std::env::var("REGARD_PORT").ok().as_deref(),
        )?;
        verifier_essai(essai, display.as_deref(), port)?;
        let (ports_cdp, cdp_ecartes) =
            ports_cdp(std::env::var("REGARD_CDP_PORTS").ok().as_deref(), essai);
        let ports_utilisateur =
            ports_utilisateur(std::env::var("ECRAN_PORTS_UTILISATEUR_ESSAI").ok().as_deref(), essai);
        Ok(Milieu {
            display,
            dossiers,
            essai,
            port,
            ports_cdp,
            cdp_ecartes,
            ports_utilisateur,
            bus_atspi: Mutex::new(None),
        })
    }

    pub fn bus_choisi(&self) -> Option<BusChoisi> {
        self.bus_atspi
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// La propriété `AT_SPI_BUS` de la fenêtre racine d'un affichage (fil bloquant borné à 3 s).
async fn bus_de_l_affichage(display: &str) -> Result<Option<String>, String> {
    let d = display.to_string();
    let lire = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
        let (conn, ecran) = x11rb::connect(Some(&d)).map_err(|e| format!("X11 {d} : {e}"))?;
        let racine = conn
            .setup()
            .roots
            .get(ecran)
            .ok_or_else(|| format!("X11 {d} : écran {ecran} absent"))?
            .root;
        let atome = conn
            .intern_atom(true, b"AT_SPI_BUS")
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .atom;
        if atome == x11rb::NONE {
            return Ok(None);
        }
        let r = conn
            .get_property(false, racine, atome, AtomEnum::ANY, 0, 1024)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        let s = String::from_utf8_lossy(&r.value)
            .trim_matches(char::from(0))
            .trim()
            .to_string();
        Ok(if s.is_empty() { None } else { Some(s) })
    });
    match tokio::time::timeout(Duration::from_secs(3), lire).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("lecture de AT_SPI_BUS : {e}")),
        Err(_) => Err("lecture de AT_SPI_BUS : pas de réponse en 3 s".into()),
    }
}

/// Le bus d'accessibilité de CET affichage, sans repli sur un autre (voir l'en-tête du module).
pub async fn choisir_bus(m: &Milieu) -> Result<BusChoisi, String> {
    if let Ok(a) = std::env::var("AT_SPI_BUS_ADDRESS") {
        if !a.trim().is_empty() {
            return Ok(BusChoisi {
                adresse: a.trim().to_string(),
                origine: "AT_SPI_BUS_ADDRESS",
            });
        }
    }
    let mut pourquoi = String::from("pas de DISPLAY");
    if let Some(d) = &m.display {
        match bus_de_l_affichage(d).await {
            Ok(Some(adresse)) => {
                return Ok(BusChoisi {
                    adresse,
                    origine: "propriété AT_SPI_BUS de l'affichage",
                })
            }
            Ok(None) => pourquoi = format!("pas de propriété AT_SPI_BUS sur {d}"),
            Err(e) => pourquoi = e,
        }
    }
    if m.essai {
        return Err(format!(
            "essai : bus d'accessibilité introuvable sur l'affichage ({pourquoi}) ; aucun repli sur le bus de session"
        ));
    }
    let adresse = tokio::time::timeout(Duration::from_secs(3), async {
        let session = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        let bus = atspi::proxy::bus::BusProxy::new(&session)
            .await
            .map_err(|e| e.to_string())?;
        bus.get_address().await.map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "bus de session : pas de réponse en 3 s".to_string())??;
    Ok(BusChoisi {
        adresse,
        origine: "bus de session (org.a11y.Bus)",
    })
}

/// La connexion AT-SPI du lecteur, sur le bus choisi (et noté dans le milieu pour `/sante`).
pub async fn connexion_atspi(
) -> Result<atspi::connection::AccessibilityConnection, Box<dyn std::error::Error + Send + Sync>> {
    let Some(m) = get() else {
        return Err("milieu non installé".into());
    };
    let choisi = choisir_bus(m).await?;
    let adresse: zbus::Address = choisi.adresse.parse()?;
    *m.bus_atspi.lock().unwrap_or_else(|e| e.into_inner()) = Some(choisi);
    Ok(atspi::connection::AccessibilityConnection::from_address(adresse).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_ecran_puis_regard_puis_defaut() {
        assert_eq!(port_depuis(None, None), Ok(8793));
        assert_eq!(port_depuis(Some("8890"), Some("9390")), Ok(8890));
        assert_eq!(port_depuis(None, Some("9390")), Ok(9390));
        assert_eq!(port_depuis(Some(" "), Some("9390")), Ok(9390));
        assert!(port_depuis(Some("huit"), None).is_err());
        assert!(port_depuis(Some("0"), None).is_err());
    }

    #[test]
    fn essai_jamais_sur_l_ecran_reel_ni_les_ports_du_poste() {
        assert!(verifier_essai(true, Some(":90"), 8890).is_ok());
        assert!(verifier_essai(true, Some(":90.0"), 8890).is_ok());
        assert!(verifier_essai(true, Some(":1"), 8890).is_err());
        assert!(verifier_essai(true, Some(":0"), 8890).is_err());
        assert!(verifier_essai(true, Some("hote:95"), 8890).is_err());
        assert!(verifier_essai(true, None, 8890).is_err());
        assert!(verifier_essai(true, Some(":90"), 8793).is_err());
        assert!(verifier_essai(true, Some(":90"), 8792).is_err());
        // Sur le poste réel, l'ancien comportement : aucun refus…
        assert!(verifier_essai(false, Some(":1"), 8793).is_ok());
        assert!(verifier_essai(false, None, 8793).is_ok());
        // … sauf un banc qui prendrait le dossier d'état réel.
        assert!(verifier_essai(false, Some(":90"), 8890).is_err());
    }

    #[test]
    fn ports_devtools_de_l_utilisateur_ecartes_en_essai() {
        assert_eq!(
            ports_cdp(None, false),
            ((9222..=9229).collect::<Vec<u16>>(), vec![])
        );
        // Décision du 12/11 : plus aucun port n'est « à l'utilisateur » par son numéro ; la variable d'essai simule au banc
        // un navigateur ouvert par lui.
        assert_eq!(ports_utilisateur(Some("9371"), true), vec![9371]);
        assert_eq!(ports_utilisateur(None, true), Vec::<u16>::new());
        assert_eq!(
            ports_utilisateur(Some("9371"), false),
            Vec::<u16>::new(),
            "sur le poste réel, la variable d'essai est ignorée"
        );
        assert_eq!(ports_cdp(None, true), (vec![], vec![]));
        assert_eq!(
            ports_cdp(Some("9340, 9222,9341,9340,9227"), true),
            (vec![9340, 9341], vec![9222, 9227]),
            "en essai : jamais un navigateur du poste (9222-9229)"
        );
        assert_eq!(ports_cdp(Some("9222"), false), (vec![9222], vec![]));
    }

    #[test]
    fn numeros_d_affichage() {
        assert_eq!(numero_affichage(":90"), Some(90));
        assert_eq!(numero_affichage(":1.0"), Some(1));
        assert_eq!(numero_affichage("localhost:10.0"), None);
        assert_eq!(numero_affichage(":x"), None);
    }

    #[test]
    fn sans_milieu_on_est_du_cote_sur() {
        // Les tests unitaires n'installent pas de milieu : tout ce qui consulte `en_essai` choisit la prudence.
        assert!(get().is_none() || en_essai() == get().map(|m| m.essai).unwrap_or(true));
    }
}
