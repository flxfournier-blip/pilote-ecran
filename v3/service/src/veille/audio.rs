//! Les sources `audio` et `micro` de la veille (`veille.py:Audio`) : quelle application joue, se met en pause,
//! finit ; qui prend et rend le micro. `pactl subscribe` dit QUAND quelque chose change, `pactl list sink-inputs` et
//! `source-outputs` (en `LC_ALL=C`, bornés à 10 s) disent quoi ; les changements sont regroupés sur 0,4 s.
//!
//! `pactl list` ne fait que LISTER les flux : rien n'est écouté ni enregistré, aucun son n'est produit. La source
//! est facultative (sans `pactl` : une ligne `audio/erreur`) ; en essai elle ne tourne que sur une doublure.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::{couper, Veille};

const DELAI: Duration = Duration::from_secs(10);
const REGROUPER: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bloc {
    pub index: u64,
    pub app: String,
    pub media: String,
    pub binaire: String,
    pub corked: bool,
}

/// `LC_ALL=C pactl list sink-inputs|source-outputs` → les flux.
pub fn parse_pactl(texte: &str) -> Vec<Bloc> {
    let mut blocs: Vec<Bloc> = vec![];
    for ligne in texte.lines() {
        let debut = ["Sink Input #", "Source Output #"].iter().find_map(|p| ligne.strip_prefix(p));
        if let Some(reste) = debut {
            let chiffres: String = reste.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(index) = chiffres.parse() {
                blocs.push(Bloc { index, ..Default::default() });
                continue;
            }
        }
        let Some(b) = blocs.last_mut() else { continue };
        let l = ligne.trim();
        let valeur = |cle: &str| -> Option<String> {
            l.strip_prefix(cle).map(|v| v.trim().trim_matches('"').to_string())
        };
        if let Some(v) = l.strip_prefix("Corked:") {
            b.corked = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = valeur("application.name =") {
            b.app = v;
        } else if let Some(v) = valeur("application.process.binary =") {
            b.binaire = v;
        } else if let Some(v) = valeur("media.name =") {
            b.media = v;
        }
    }
    blocs
}

/// La clé d'un flux : (application, nom du flux, index) ; sans `application.name` (parec, pw-cat…), le binaire puis
/// le nom du flux. La valeur : en pause ?
pub type Flux = BTreeMap<(String, String, u64), bool>;

pub fn etat_audio(blocs: &[Bloc]) -> Flux {
    blocs
        .iter()
        .map(|b| {
            let qui = [&b.app, &b.binaire, &b.media].into_iter().find(|s| !s.is_empty()).cloned();
            ((qui.unwrap_or_else(|| "?".into()), b.media.clone(), b.index), b.corked)
        })
        .collect()
}

/// → [(type, application, flux)] : joue / pret (nouveau mais en pause) / pause / reprise / fin.
pub fn diff_audio(avant: &Flux, apres: &Flux) -> Vec<(&'static str, String, String)> {
    let mut evts = vec![];
    for (cle, corked) in apres {
        match avant.get(cle) {
            None => evts.push((if *corked { "pret" } else { "joue" }, cle.0.clone(), cle.1.clone())),
            Some(a) if a != corked => {
                evts.push((if *corked { "pause" } else { "reprise" }, cle.0.clone(), cle.1.clone()))
            }
            _ => {}
        }
    }
    for cle in avant.keys() {
        if !apres.contains_key(cle) {
            evts.push(("fin", cle.0.clone(), cle.1.clone()));
        }
    }
    evts
}

fn message(src: &str, t: &str, app: &str) -> String {
    match (src, t) {
        ("audio", "joue") => format!("audio : {app} joue"),
        ("audio", "pret") => format!("audio : {app} ouvre un flux (en pause)"),
        ("audio", "pause") => format!("audio : {app} en pause"),
        ("audio", "reprise") => format!("audio : {app} reprend"),
        ("audio", _) => format!("audio : fin {app}"),
        (_, "joue") => format!("micro : pris par {app}"),
        (_, "pret") => format!("micro : ouvert par {app} (en pause)"),
        (_, "pause") => format!("micro : {app} en pause"),
        (_, "reprise") => format!("micro : {app} reprend"),
        _ => format!("micro : rendu par {app}"),
    }
}

/// Regroupe par (type, application) : « (2 flux) » au-delà d'un, sinon le nom du flux (audio seulement).
pub fn annoncer(evts: &[(&'static str, String, String)], src: &'static str) -> Vec<(&'static str, String, Value)> {
    let mut groupes: Vec<((&'static str, String), u32, String)> = vec![];
    for (t, app, media) in evts {
        match groupes.iter_mut().find(|(k, _, _)| k.0 == *t && k.1 == *app) {
            Some(g) => {
                g.1 += 1;
                g.2 = media.clone();
            }
            None => groupes.push(((*t, app.clone()), 1, media.clone())),
        }
    }
    groupes
        .into_iter()
        .map(|((t, app), n, media)| {
            let mut msg = message(src, t, &app);
            if n > 1 {
                msg.push_str(&format!(" ({n} flux)"));
            } else if !media.is_empty() && src == "audio" {
                msg.push_str(&format!(" « {media} »"));
            }
            (t, msg, json!({"app": app, "flux": n}))
        })
        .collect()
}

async fn lister(cmd: &str, quoi: &str) -> Result<Flux, String> {
    let enfant = tokio::process::Command::new(cmd)
        .args(["list", quoi])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{cmd} : {e}"))?;
    match tokio::time::timeout(DELAI, enfant.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(etat_audio(&parse_pactl(&String::from_utf8_lossy(&o.stdout)))),
        Ok(Ok(o)) => Err(format!("{cmd} list {quoi} : code {}", o.status.code().unwrap_or(-1))),
        Ok(Err(e)) => Err(format!("{cmd} : {e}")),
        Err(_) => Err(format!("{cmd} list {quoi} : pas de réponse en {} s", DELAI.as_secs())),
    }
}

struct Audio {
    v: Arc<Veille>,
    cmd: String,
    sorties: Flux,
    entrees: Flux,
}

impl Audio {
    /// Relit les flux et publie ce qui a changé (l'état de départ passe par les mêmes événements : l'état
    /// instantané en vit).
    async fn rafraichir(&mut self) -> Result<(), String> {
        let (s, e) = (lister(&self.cmd, "sink-inputs").await?, lister(&self.cmd, "source-outputs").await?);
        for (ev, msg, champs) in annoncer(&diff_audio(&self.sorties, &s), "audio") {
            self.v.emettre("audio", ev, &msg, champs);
        }
        for (ev, msg, champs) in annoncer(&diff_audio(&self.entrees, &e), "micro") {
            self.v.emettre("micro", ev, &msg, champs);
        }
        self.sorties = s;
        self.entrees = e;
        Ok(())
    }

    /// Suit `pactl subscribe` jusqu'à sa fin ; chaque changement de flux programme une relecture 0,4 s plus tard.
    async fn suivre(&mut self) -> Result<(), String> {
        self.rafraichir().await?;
        let mut enfant = tokio::process::Command::new(&self.cmd)
            .arg("subscribe")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("{} subscribe : {e}", self.cmd))?;
        let sortie = enfant.stdout.take().ok_or("pactl subscribe : pas de sortie")?;
        let mut lignes = BufReader::new(sortie).lines();
        let mut echeance: Option<tokio::time::Instant> = None;
        loop {
            let attente = async {
                match echeance {
                    Some(e) => tokio::time::sleep_until(e).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                l = lignes.next_line() => match l {
                    Ok(Some(l)) => {
                        if (l.contains("sink-input") || l.contains("source-output")) && echeance.is_none() {
                            echeance = Some(tokio::time::Instant::now() + REGROUPER);
                        }
                    }
                    _ => return Ok(()),
                },
                _ = attente => {
                    echeance = None;
                    // Un relevé manqué n'arrête pas le suivi : le prochain changement relira.
                    let _ = self.rafraichir().await;
                }
            }
        }
    }
}

/// La tâche de la source : ne rend jamais la main ; une erreur n'est dite qu'une fois tant qu'elle se répète.
pub async fn boucle(v: Arc<Veille>, cmd: String) {
    let mut a = Audio { v: v.clone(), cmd, sorties: Flux::new(), entrees: Flux::new() };
    let mut dite = String::new();
    loop {
        match a.suivre().await {
            Ok(()) => {
                dite.clear();
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Err(e) => {
                let m = couper(&format!("audio : {e}"), 160);
                if m != dite {
                    v.emettre("audio", "erreur", &m, json!({}));
                    dite = m;
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACTL: &str = "Sink Input #57\n\tDriver: PipeWire\n\tCorked: no\n\tProperties:\n\t\tapplication.name = \"Firefox\"\n\
                         \t\tmedia.name = \"AudioStream\"\nSink Input #58\n\tCorked: yes\n\tProperties:\n\
                         \t\tmedia.name = \"audio stream #1\"\n\t\tapplication.name = \"Jeu Exemple\"\n";

    fn cle(app: &str, media: &str, i: u64) -> (String, String, u64) {
        (app.into(), media.into(), i)
    }

    /// Port de `test_veille.py:AudioTest.test_parse_pactl`.
    #[test]
    fn lire_la_sortie_de_pactl() {
        let b = parse_pactl(PACTL);
        assert_eq!(
            b.iter().map(|x| (x.index, x.app.as_str(), x.media.as_str(), x.corked)).collect::<Vec<_>>(),
            [(57, "Firefox", "AudioStream", false), (58, "Jeu Exemple", "audio stream #1", true)]
        );
    }

    /// Port de `test_veille.py:AudioTest.test_sans_nom_d_application_le_binaire_puis_le_flux`.
    #[test]
    fn sans_nom_d_application_le_binaire_puis_le_flux() {
        let texte = "Source Output #9\n\tCorked: no\n\tProperties:\n\t\tapplication.process.binary = \"parec\"\n\
                     Source Output #10\n\tCorked: no\n\tProperties:\n\t\tmedia.name = \"Monitor\"\n";
        let e = etat_audio(&parse_pactl(texte));
        assert_eq!(e.keys().cloned().collect::<Vec<_>>(), [cle("Monitor", "Monitor", 10), cle("parec", "", 9)]);
    }

    /// Port de `test_veille.py:AudioTest.test_diff_audio`.
    #[test]
    fn ce_qui_change_entre_deux_releves() {
        let avant = etat_audio(&parse_pactl(PACTL));
        let mut apres = avant.clone();
        apres.insert(cle("Firefox", "AudioStream", 57), true); // pause
        apres.insert(cle("Jeu Exemple", "audio stream #1", 58), false); // reprise
        apres.insert(cle("Spotify", "Nova", 60), false); // nouveau flux qui joue
        let evts = diff_audio(&avant, &apres);
        assert!(evts.contains(&("pause", "Firefox".into(), "AudioStream".into())));
        assert!(evts.contains(&("reprise", "Jeu Exemple".into(), "audio stream #1".into())));
        assert!(evts.contains(&("joue", "Spotify".into(), "Nova".into())));
        assert_eq!(
            diff_audio(&apres, &avant),
            vec![
                ("reprise", "Firefox".to_string(), "AudioStream".to_string()),
                ("pause", "Jeu Exemple".to_string(), "audio stream #1".to_string()),
                ("fin", "Spotify".to_string(), "Nova".to_string()),
            ]
        );
    }

    /// Port de `test_veille.py:AudioTest.test_annonce_regroupe_par_application`.
    #[test]
    fn annonce_regroupee_par_application() {
        let evts = vec![
            ("joue", "Jeu Exemple".to_string(), "audio stream #1".to_string()),
            ("joue", "Jeu Exemple".to_string(), "audio stream #2".to_string()),
            ("fin", "Firefox".to_string(), "AudioStream".to_string()),
        ];
        let a = annoncer(&evts, "audio");
        assert_eq!(
            a.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
            ["audio : Jeu Exemple joue (2 flux)", "audio : fin Firefox « AudioStream »"]
        );
        assert_eq!(a[0].2, json!({"app": "Jeu Exemple", "flux": 2}));
        // Le micro ne cite jamais le nom du flux.
        let m = annoncer(&[("joue", "Zoom".to_string(), "Capture".to_string())], "micro");
        assert_eq!(m[0].1, "micro : pris par Zoom");
        let m = annoncer(&[("fin", "Zoom".to_string(), "Capture".to_string())], "micro");
        assert_eq!(m[0].1, "micro : rendu par Zoom");
    }
}
