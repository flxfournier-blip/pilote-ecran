//! Une action portée : (geste, cible, options) → réservation (si l'écran est libre) → `POST /agir` → l'enveloppe,
//! imprimée en texte (ou en JSON avec `--json`), et son code de sortie.
//!
//! L'entrée standard (`--stdin`) n'est lue qu'ici, après la décision : intacte pour l'ancien outil si la ligne lui
//! est confiée. Une valeur lue n'est jamais imprimée ni journalisée ; elle part au service local dans le corps JSON.

use std::io::{IsTerminal, Read};
use std::time::Duration;

use ecran_commun::{forme, Code, Enveloppe, Geste, Requete, Saisie};

use crate::analyse::{Action, MAX_REMPLIR};
use crate::pilote::{self, Refus};
use crate::{client, identite};

/// Marge de lecture au-delà de l'échéance de l'action (le service répond toujours avant échéance + grâce).
const MARGE: Duration = Duration::from_secs(10);
/// Échéance par défaut du service (`echelle::DELAI_DEFAUT`).
const DELAI_DEFAUT: f64 = 15.0;
/// Plus long texte accepté sur l'entrée standard.
const STDIN_MAX: u64 = 1 << 20;

/// Lit l'entrée standard pour `--stdin` (jamais un terminal : la commande attendrait sans fin).
fn lire_stdin() -> Result<String, String> {
    let entree = std::io::stdin();
    if entree.is_terminal() {
        return Err(
            "--stdin attend le texte sur l'entrée standard (tube ou <<'EOF'), pas un terminal : la commande attendrait sans fin"
                .into(),
        );
    }
    let mut s = String::new();
    entree
        .lock()
        .take(STDIN_MAX + 1)
        .read_to_string(&mut s)
        .map_err(|e| format!("entrée standard illisible ({e})"))?;
    if s.len() as u64 > STDIN_MAX {
        return Err("entrée standard trop longue (1 Mo au plus)".into());
    }
    Ok(s)
}

/// Les règles de `remplir` sur une valeur lue (`ecran.py:cmd_remplir`) : un saut de ligne final ôté, aucun autre sans
/// `--multiligne`, 2 000 caractères au plus. Le message ne cite JAMAIS la valeur.
pub fn valeur_remplir(mut v: String, multiligne: bool) -> Result<String, String> {
    if v.ends_with('\n') {
        v.pop();
    }
    if v.contains('\n') && !multiligne {
        return Err("saut de ligne dans la valeur : ajoute --multiligne (zone de texte) ; dans un champ simple, Entrée validerait le formulaire".into());
    }
    let n = v.chars().count();
    if n > MAX_REMPLIR {
        return Err(format!(
            "valeur de {n} caractères (maximum {MAX_REMPLIR}) : `ecran taper --coller` pour un long texte"
        ));
    }
    Ok(v)
}

/// Les règles de `taper` sur un texte : un saut de ligne FINAL de `--stdin` ôté (`echo "$CODE" | ecran taper --stdin`),
/// aucun autre — au clavier il partirait comme une touche Entrée (formulaire validé, message envoyé en morceaux).
/// L'ancien outil COLLAIT un texte multiligne : avec `--coller` (porté le 12/11/2026) les sauts de ligne sont gardés.
/// Le message ne cite JAMAIS le texte.
pub fn valeur_taper(
    mut v: String,
    de_stdin: bool,
    multiligne: bool,
    coller: bool,
) -> Result<String, String> {
    if multiligne {
        return Ok(v);
    }
    if coller {
        // Collé, un texte garde ses sauts de ligne (ils ne partent pas comme des touches) ; seul le saut final de
        // `--stdin` est ôté (`echo "$MDP" | ecran taper --stdin --coller`).
        if de_stdin {
            if v.ends_with("\r\n") {
                v.truncate(v.len() - 2);
            } else if v.ends_with('\n') {
                v.pop();
            }
        }
        return Ok(v);
    }
    if de_stdin {
        if v.ends_with("\r\n") {
            v.truncate(v.len() - 2);
        } else if v.ends_with('\n') {
            v.pop();
        }
    }
    if v.contains('\n') || v.contains('\r') {
        return Err("saut de ligne dans le texte à taper : au clavier il partirait comme Entrée (formulaire validé, message envoyé) — rien n'est tapé ; `--multiligne` si les sauts de ligne sont voulus (éditeur, zone de texte : ils partent comme Entrée), `--entree` ou `touche Return` pour valider".into());
    }
    Ok(v)
}

/// La requête, `--stdin` résolu.
pub fn requete(mut a: Action) -> Result<Requete, String> {
    let multiligne = matches!(
        a.geste,
        Geste::Remplir {
            multiligne: true,
            ..
        }
    );
    let remplir = matches!(a.geste, Geste::Remplir { .. });
    let taper_multiligne = a.options.multiligne;
    let coller = a.options.coller;
    if let Some(s) = a.geste.saisie_mut() {
        if *s == Saisie::Stdin {
            let lu = lire_stdin()?;
            *s = Saisie::Texte(if remplir {
                valeur_remplir(lu, multiligne)?
            } else {
                valeur_taper(lu, true, taper_multiligne, coller)?
            });
        } else if !remplir {
            if let Saisie::Texte(t) = s {
                valeur_taper(t.clone(), false, taper_multiligne, coller)?;
            }
        }
    }
    if let Geste::Taper { texte } = &a.geste {
        if texte.longueur() == Some(0) {
            return Err("rien à taper (texte en argument, ou `--stdin`)".into());
        }
    }
    Ok(Requete {
        lecteur: identite::agent_courant(),
        geste: a.geste,
        cible: a.cible,
        options: a.options,
        etat: Some(identite::dossier_etat().to_string_lossy().to_string()),
    })
}

/// Une enveloppe de refus avant tout appel (rien n'est parti) : la même forme que les refus du service.
pub fn enveloppe_refus(verbe: &str, r: Refus) -> Enveloppe {
    let mut e = Enveloppe::usage(verbe, r.message);
    e.code_sortie = r.code;
    e.suite = r.suite;
    e
}

/// L'affichage du service (`/sante`), pour le cadre du poste réel : jamais un `DISPLAY` hérité peut-être périmé.
pub fn affichage_du_service(port: u16) -> Option<String> {
    sante(port)?
        .get("affichage")
        .and_then(|a| a.as_str())
        .map(String::from)
}

/// `/sante` du service, ou rien.
pub fn sante(port: u16) -> Option<serde_json::Value> {
    let r = client::obtenir(port, "/sante", Duration::from_secs(3)).ok()?;
    serde_json::from_slice(&r.corps).ok()
}

/// Le service visé tient-il le MÊME dossier d'état que la commande (et le même mode, essai ou poste) ? Contrôlé AVANT
/// toute réservation : une commande réelle (sans PILOTE_ETAT) qui viserait un service de banc écrirait la
/// réservation et relancerait le cadre RÉELS avant que le service ne refuse (relecture du 11/11). Rend l'affichage.
pub fn controler_service(port: u16) -> Result<Option<String>, String> {
    let Some(v) = sante(port) else {
        return Err(format!(
            "service injoignable sur 127.0.0.1:{port} : rien n'est parti"
        ));
    };
    juger_service(
        &v,
        port,
        identite::etat_est_reel(),
        &identite::dossier_etat(),
    )
}

/// Le jugement de [`controler_service`] sur un `/sante` lu (pur, testable sans toucher au dossier réel).
pub fn juger_service(
    v: &serde_json::Value,
    port: u16,
    reel: bool,
    dossier_commande: &std::path::Path,
) -> Result<Option<String>, String> {
    let essai_service = v.get("essai").and_then(|x| x.as_bool()).unwrap_or(false);
    let dossier = v
        .get("etat_pilote")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let meme = !dossier.is_empty()
        && identite::meme(std::path::Path::new(&dossier), dossier_commande);
    if essai_service == reel || !meme {
        return Err(format!(
            "le service sur 127.0.0.1:{port} est {} (dossier d'état {}), la commande {} (dossier {}) : rien n'est réservé ni envoyé",
            if essai_service { "un service d'ESSAI" } else { "le service du poste" },
            if dossier.is_empty() { "?" } else { &dossier },
            if reel { "vise l'écran RÉEL" } else { "est un essai" },
            dossier_commande.display()
        ));
    }
    Ok(v.get("affichage").and_then(|a| a.as_str()).map(String::from))
}

/// Appelle le service et rend l'enveloppe (une enveloppe d'erreur si le service ne répond pas comme il faut).
pub fn appeler(req: &Requete) -> Enveloppe {
    let verbe = req.geste.verbe();
    let port = match identite::port_service() {
        Ok(p) => p,
        Err(m) => return Enveloppe::usage(verbe, m),
    };
    let corps = match serde_json::to_vec(req) {
        Ok(c) => c,
        Err(e) => return Enveloppe::usage(verbe, format!("requête impossible à écrire ({e})")),
    };
    let delai = Duration::from_secs_f64(
        req.options
            .delai_max_s
            .unwrap_or(DELAI_DEFAUT)
            .clamp(0.1, 120.0),
    ) + MARGE;
    let r = match client::poster(port, "/agir", &corps, delai) {
        Ok(r) => r,
        Err(m) => {
            // Rien reçu : si la connexion a échoué, rien n'est parti ; si la RÉPONSE manque, on ne sait pas.
            let parti = !(m.starts_with("service injoignable")
                || m.starts_with("envoi au service impossible"));
            let mut e = Enveloppe::usage(
                verbe,
                if parti {
                    format!("{m} : effet inconnu")
                } else {
                    format!("{m} : rien n'est parti")
                },
            );
            if parti {
                e.livraison = ecran_commun::Livraison::PeutEtreEnvoye;
                e.effet = ecran_commun::Effet::EnvoyeNonVerifie;
                e.code_sortie = Code::Introuvable;
            }
            e.suite = Some(format!(
                "le service ecran écoute-t-il sur 127.0.0.1:{port} ? (PILOTE_REGARD_PORT pour un autre port)"
            ));
            return e;
        }
    };
    match serde_json::from_slice::<Enveloppe>(&r.corps) {
        Ok(e) if !e.geste.is_empty() || r.code == 200 => e,
        _ if r.code == 404 => {
            let mut e = Enveloppe::usage(
                verbe,
                format!("le service sur le port {port} ne connaît pas /agir (ancien regard ?) : rien n'est parti"),
            );
            e.suite = Some("PILOTE_REGARD_PORT doit viser ecran-service".into());
            e
        }
        _ => reponse_illisible(verbe, r.code),
    }
}

/// Une réponse du service qui n'est pas une enveloppe (service qui redémarre, corps tronqué) : la requête est PARTIE,
/// l'effet est inconnu — « peut-être parti », code 2, jamais « rien n'est parti » (rejouable) : un agent qui suit le
/// contrat rejouait un geste peut-être fait (relecture du 12/11).
pub fn reponse_illisible(verbe: &str, http: u16) -> Enveloppe {
    let mut e = Enveloppe::usage(verbe, format!("réponse illisible du service (HTTP {http}) : effet inconnu"));
    e.livraison = ecran_commun::Livraison::PeutEtreEnvoye;
    e.effet = ecran_commun::Effet::EnvoyeNonVerifie;
    e.code_sortie = Code::Introuvable;
    e.suite = Some("relis l'écran (`ecran regard`) avant de refaire : le geste est peut-être parti".into());
    e
}

/// Imprime l'enveloppe et rend le code de sortie.
pub fn rendre(e: &Enveloppe, json: bool) -> i32 {
    if json {
        match serde_json::to_string(e) {
            Ok(s) => println!("{s}"),
            Err(err) => eprintln!("✗ enveloppe impossible à écrire en JSON ({err})"),
        }
    } else {
        let t = forme::texte(e);
        if forme::vers_stderr(e) {
            eprintln!("{t}");
        } else {
            println!("{t}");
        }
    }
    i32::from(e.code_sortie.valeur())
}

/// `X Y --img` : des coordonnées relevées sur l'image de la dernière `voir`, converties en pixels écran par son
/// descripteur (`ecran.json`) — la conversion n'est jamais à la charge de l'agent (cartes/04 L078).
fn convertir_img(a: &mut Action) -> Result<(), String> {
    if !a.compat.img {
        return Ok(());
    }
    let Some(ecran_commun::Cible::Point { x, y }) = a.cible else {
        return Err("--img ne s'utilise qu'avec des coordonnées X Y".into());
    };
    let ((ex, ey), vieux) = crate::image::point_image(x, y)?;
    if let Some(avertissement) = vieux {
        eprintln!("{avertissement}");
    }
    a.cible = Some(ecran_commun::Cible::Point { x: ex, y: ey });
    Ok(())
}

/// Le tout : entrée standard, réservation (verrou tenu pendant l'action), appel, impression.
pub fn executer(mut a: Action) -> i32 {
    let json = a.options.json;
    let verbe = a.geste.verbe();
    // `X Y --img` : converti ici, avant toute réservation (module image). Les anciennes références (`12`, `tN`,
    // `id:…`) sont résolues par le service, juste avant l'échelle.
    if let Err(m) = convertir_img(&mut a) {
        return rendre(&Enveloppe::usage(verbe, m), json);
    }
    let (e, verdict) = jouer_avec_verdict(a);
    let code = rendre(&e, json);
    if let Some(v) = verdict {
        // Le verdict suit la réponse (jamais en JSON : l'enveloppe reste le seul objet imprimé).
        if !json {
            print!("{}", v.stdout);
        }
        eprint!("{}", v.stderr);
    }
    code
}

/// L'action sans l'impression : rend l'enveloppe (un refus d'avant l'appel a la même forme).
pub fn jouer(a: Action) -> Enveloppe {
    jouer_avec_verdict(a).0
}

/// L'action, et le verdict par capture de l'ancien outil quand `--attendre S` ou `--voir` le demandent (module
/// image ; avec `--sans-capture`, aucune image : `--attendre S` n'est plus qu'une pause).
///
/// `en-cours` (« taper <pid> ») n'est plus écrit ici : c'est le barreau physique du service qui le pose, le temps
/// exact de la vraie frappe et sous SON pid (ménage du 12/11/2026 — écrit des deux côtés, celui de la commande
/// restait avec un pid mort quand elle était tuée en pleine frappe, alors que le service continuait).
fn jouer_avec_verdict(a: Action) -> (Enveloppe, Option<crate::image::Sortie>) {
    let verbe = a.geste.verbe();
    let compat = a.compat.clone();
    let verdict_par_capture = (compat.voir || compat.attendre.is_some()) && !compat.sans_capture;
    // Le port d'abord : une commande d'essai sans service d'essai s'arrête avant de réserver quoi que ce soit.
    let port = match identite::port_service() {
        Ok(p) => p,
        Err(m) => return (Enveloppe::usage(verbe, m), None),
    };
    let req = match requete(a) {
        Ok(r) => r,
        Err(m) => return (Enveloppe::usage(verbe, m), None),
    };
    let etat = pilote::Etat::depuis_env();
    // Sur le poste réel, le cadre s'affiche sur l'écran DU SERVICE : sans service, ou avec un service d'un autre
    // dossier d'état (un banc), rien n'est réservé ni envoyé.
    let affichage = if etat.est_reel() {
        match controler_service(port) {
            Ok(a) => a,
            Err(m) => {
                let mut e = Enveloppe::usage(verbe, m);
                e.suite = Some(
                    "le service ecran tourne-t-il ? (`systemctl --user status pilote-ecran`) ; pour un banc : PILOTE_ETAT vers le dossier du banc"
                        .into(),
                );
                return (e, None);
            }
        }
    } else {
        None
    };
    let verrou = match pilote::preparer_action(&etat, &req.lecteur, affichage.as_deref()) {
        Ok(v) => v,
        Err(r) => return (enveloppe_refus(verbe, r), None),
    };
    if verdict_par_capture {
        crate::image::avant_action(port);
    }
    let e = appeler(&req);
    let parti = e.livraison != ecran_commun::Livraison::NonEnvoye;
    let verdict = verdict_par_capture
        .then(|| crate::image::verdict_action(port, compat.attendre, compat.voir, parti));
    if let (false, true, Some(s)) = (verdict_par_capture, parti, compat.attendre) {
        std::thread::sleep(Duration::from_secs_f64(s.clamp(0.0, 30.0)));
    }
    drop(verrou);
    debug_assert!(e.code_sortie != Code::Succes || e.ok());
    (e, verdict)
}

#[cfg(test)]
mod tests {

    /// Relecture du 12/11 : une réponse illisible n'est jamais « rien n'est parti ».
    #[test]
    fn reponse_illisible_peut_etre_partie() {
        let e = reponse_illisible("cliquer", 502);
        assert_eq!(e.livraison, ecran_commun::Livraison::PeutEtreEnvoye);
        assert_eq!(e.code_sortie, Code::Introuvable);
        assert!(!e.rejouable(), "jamais rejouable");
        assert!(e.resume.contains("effet inconnu"));
    }

    use super::*;

    #[test]
    fn valeur_remplir_comme_l_ancien_outil_sans_jamais_la_citer() {
        assert_eq!(
            valeur_remplir("DUPONT\n".into(), false),
            Ok("DUPONT".into())
        );
        let e = valeur_remplir("ligne-un\nligne-deux".into(), false).expect_err("saut de ligne");
        assert!(!e.contains("ligne-un"), "{e}");
        assert_eq!(valeur_remplir("a\nb\n".into(), true), Ok("a\nb".into()));
        let long = "x".repeat(2001);
        let e = valeur_remplir(long, false).expect_err("trop long");
        assert!(e.starts_with("valeur de 2001 caractères"), "{e}");
    }

    /// Relecture du 11/11 : une commande réelle (sans PILOTE_ETAT) qui visait un service de banc écrivait la
    /// réservation et relançait le cadre RÉELS avant que le service ne refuse. Jugé avant toute réservation.
    #[test]
    fn commande_reelle_vers_un_service_de_banc_refusee_avant_de_reserver() {
        let t = tempfile::tempdir().expect("tmp");
        let banc = t.path().join("b96/etat");
        std::fs::create_dir_all(&banc).expect("banc");
        let reel = t.path().join("reel");
        std::fs::create_dir_all(&reel).expect("reel");
        let sante_banc = serde_json::json!({"affichage": ":96", "essai": true,
                                            "etat_pilote": banc.to_string_lossy()});
        let e = juger_service(&sante_banc, 8896, true, &reel).expect_err("réel → banc");
        assert!(e.contains("service d'ESSAI") && e.contains("rien n'est réservé"), "{e}");
        // Le bon couple passe, et rend l'affichage du service.
        assert_eq!(
            juger_service(&sante_banc, 8896, false, &banc),
            Ok(Some(":96".into()))
        );
        // Un essai qui viserait le service du poste : refusé aussi.
        let sante_poste = serde_json::json!({"affichage": ":1", "essai": false,
                                             "etat_pilote": reel.to_string_lossy()});
        assert!(juger_service(&sante_poste, 8793, false, &banc).is_err());
        assert_eq!(juger_service(&sante_poste, 8793, true, &reel), Ok(Some(":1".into())));
    }

    /// Relecture du 11/11 : `printf 'ab\ncd' | ecran taper --stdin` envoyait « ab », Entrée, « cd ».
    #[test]
    fn taper_un_saut_de_ligne_final_ote_aucun_autre() {
        assert_eq!(valeur_taper("123456\n".into(), true, false, false), Ok("123456".into()));
        assert_eq!(valeur_taper("123456\r\n".into(), true, false, false), Ok("123456".into()));
        let e = valeur_taper("code-1\ncode-2".into(), true, false, false).expect_err("saut de ligne");
        assert!(e.contains("Entrée") && !e.contains("code-1"), "{e}");
        assert!(valeur_taper("a\n".into(), false, false, false).is_err(), "en argument : aucun ôté");
        assert_eq!(valeur_taper("é à ç".into(), false, false, false), Ok("é à ç".into()));
        // `--coller` : les sauts de ligne sont gardés (collés, pas frappés) ; seul le saut final de --stdin est ôté.
        assert_eq!(valeur_taper("l1\nl2\n".into(), true, false, true), Ok("l1\nl2".into()));
        assert_eq!(valeur_taper("l1\nl2\n".into(), false, false, true), Ok("l1\nl2\n".into()));
        // `--multiligne` : voulu, gardé tel quel (éditeur).
        assert_eq!(valeur_taper("a\nb\n".into(), true, true, false), Ok("a\nb\n".into()));
    }
}
