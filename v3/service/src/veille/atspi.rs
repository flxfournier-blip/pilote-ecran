//! La source `atspi` de la veille (`veille.py:Accessibilite`) : focus, texte modifié par champ, alertes et
//! dialogues, pages chargées — sur une connexion au bus d'accessibilité À PART de celle du lecteur du service.
//!
//! Garde-fous repris tels quels, et tenus ici :
//! - jamais le contenu d'un champ éditable (seulement « +N/−M caractères ») ; un extrait (≤ 120 caractères)
//!   seulement pour un texte NON éditable, ou un terminal ; un champ mot de passe (rôle `password text`, ou nom de
//!   secret : GTK 4 expose ses champs de mot de passe en rôle `text`) est ignoré entièrement, comptes compris ;
//! - au plus 50 événements de texte détaillés par seconde, le reste compté (`flot`) ; un événement par champ
//!   toutes les 2 s, pas un par caractère ; une réécriture à l'identique tue, puis résumée toutes les 30 (`repete`) ;
//! - chaque appel à une application borné à 400 ms : une appli figée ne bloque pas la veille.
//!
//! Deux tâches : l'une vide le flux d'événements sans jamais attendre une application (sinon la file de la
//! connexion se remplit et les réponses n'arrivent plus) ; l'autre interroge les objets, à son rythme.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atspi::events::{DocumentEvents, Event, ObjectEvents};
use atspi::proxy::accessible::ObjectRefExt;
use atspi::{ObjectRefOwned, State};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::fenetres::REPETITIONS_RESUME;
use super::{couper, libelle, nettoyer, Veille};

/// Événements de texte détaillés par seconde ; au-delà, comptés seulement (un terminal qui compile).
pub const MAX_TEXTE_PAR_S: u32 = 50;
/// Enfants ajoutés examinés par seconde (une liste qui se remplit n'est pas une alerte).
const MAX_ENFANTS_PAR_S: u32 = 30;
const PERIODE_TEXTE: Duration = Duration::from_secs(2);
const DELAI_APPEL: Duration = Duration::from_millis(400);
const ROLES_ALERTE: [&str; 4] = ["alert", "dialog", "notification", "alert dialog"];
const ROLES_FOCUS_IGNORES: [&str; 19] = [
    "frame", "window", "panel", "filler", "application", "desktop frame", "section", "unknown", "invalid",
    "scroll pane", "viewport", "document web", "document frame", "internal frame", "canvas", "embedded",
    "redundant object", "group", "generic",
];

/// La clé d'un seau : (application, rôle, nom, éditable).
pub type Cle = (String, String, String, bool);

#[derive(Default, Clone, PartialEq, Debug)]
struct Seau {
    ins: u64,
    sup: u64,
    extrait: String,
}

/// Un événement à publier : (type, message, champs).
pub type Publication = (&'static str, String, Value);

/// Les modifications de texte, regroupées par champ entre deux vidages.
#[derive(Default)]
pub struct Seaux {
    seaux: Vec<(Cle, Seau)>,
    ignores: u64,
    precedents: HashMap<Cle, Seau>,
    repetes: HashMap<Cle, u32>,
}

impl Seaux {
    pub fn compter(&mut self, cle: Cle, ins: u64, sup: u64, extrait: &str) {
        let s = match self.seaux.iter_mut().find(|(k, _)| *k == cle) {
            Some((_, s)) => s,
            None => {
                self.seaux.push((cle, Seau::default()));
                let Some((_, s)) = self.seaux.last_mut() else { return };
                s
            }
        };
        s.ins += ins;
        s.sup += sup;
        if !extrait.is_empty() {
            s.extrait = extrait.to_string();
        }
    }

    pub fn ignorer(&mut self) {
        self.ignores += 1;
    }

    /// Toutes les 2 s : un événement par champ modifié, pas un par caractère.
    pub fn vider(&mut self) -> Vec<Publication> {
        let seaux = std::mem::take(&mut self.seaux);
        let ignores = std::mem::take(&mut self.ignores);
        let mut sortie = vec![];
        for (cle, s) in seaux {
            let (app, role, nom, editable) = &cle;
            let nomme = if nom.is_empty() { String::new() } else { format!(" « {nom} »") };
            if self.precedents.get(&cle) == Some(&s) {
                let n = self.repetes.entry(cle.clone()).or_insert(0);
                *n += 1;
                if (*n).is_multiple_of(REPETITIONS_RESUME) {
                    sortie.push((
                        "repete",
                        format!("texte : {app} {}{nomme} réécrit à l'identique ×{n}", libelle(role)),
                        json!({"app": app, "role": role, "nom": nom, "repetitions": *n}),
                    ));
                }
                continue;
            }
            let mut msg = format!("texte : +{}/−{} car. dans {app} {}{nomme}", s.ins, s.sup, libelle(role));
            if !s.extrait.is_empty() {
                msg.push_str(&format!(" : « {} »", s.extrait));
            }
            sortie.push((
                "texte",
                msg,
                json!({"app": app, "role": role, "nom": nom, "ins": s.ins, "sup": s.sup, "extrait": s.extrait,
                       "editable": editable}),
            ));
            self.repetes.insert(cle.clone(), 0);
            self.precedents.insert(cle, s);
        }
        if self.precedents.len() > 500 {
            self.precedents.clear();
            self.repetes.clear();
        }
        if ignores > 0 {
            sortie.push((
                "flot",
                format!("texte : {ignores} événements non détaillés (flot > {MAX_TEXTE_PAR_S}/s)"),
                json!({"ignores": ignores}),
            ));
        }
        sortie
    }
}

/// Ce qu'une modification de texte laisse entrer au journal : `None` pour un champ secret (rien, pas même un
/// compte), sinon la clé du seau, les caractères insérés et retirés, et l'extrait permis (vide pour un champ
/// éditable qui n'est pas un terminal). `secret` : ce que le modèle du service sait du champ (rempli en secret,
/// ou libellé « Mot de passe » : GTK 4 n'a pas de rôle pour un champ de mot de passe).
#[allow(clippy::too_many_arguments)]
pub fn retenir_texte(
    app: &str,
    role: &str,
    nom: &str,
    editable: bool,
    secret: bool,
    insertion: bool,
    longueur: i32,
    texte: &str,
) -> Option<(Cle, u64, u64, String)> {
    if secret || role == "password text" || crate::arbre::nom_de_secret(nom) {
        return None;
    }
    let n = longueur.max(0) as u64;
    let extrait = if insertion && (!editable || role == "terminal") {
        nettoyer(texte, 120)
    } else {
        String::new()
    };
    let cle = (app.to_string(), role.to_string(), nettoyer(nom, 60), editable);
    Some(if insertion { (cle, n, 0, extrait) } else { (cle, 0, n, extrait) })
}

/// L'état « éditable » d'un objet à partir de sa lecture (`None` : illisible) : (éditable, lecture complète).
/// Défaut fermé : un état illisible vaut éditable (pas d'extrait du texte) et n'est pas complet (pas de cache).
pub fn editable_selon(lu: Option<bool>) -> (bool, bool) {
    match lu {
        Some(e) => (e, true),
        None => (true, false),
    }
}

/// Un compteur par seconde : vrai tant que le plafond n'est pas dépassé dans la seconde en cours.
struct Plafond {
    max: u32,
    debut: Instant,
    n: u32,
}

impl Plafond {
    fn nouveau(max: u32) -> Self {
        Plafond { max, debut: Instant::now(), n: 0 }
    }

    fn passe(&mut self) -> bool {
        if self.debut.elapsed() >= Duration::from_secs(1) {
            self.debut = Instant::now();
            self.n = 0;
        }
        self.n += 1;
        self.n <= self.max
    }
}

enum Travail {
    Texte { item: ObjectRefOwned, insertion: bool, longueur: i32, texte: String },
    Focus { item: ObjectRefOwned },
    Enfant { parent: ObjectRefOwned, enfant: ObjectRefOwned },
    Page { item: ObjectRefOwned },
}

#[derive(Clone)]
struct Infos {
    app: String,
    role: String,
    nom: String,
    editable: bool,
    /// Le modèle du service tient ce champ pour secret.
    secret: bool,
}

/// Ce que le modèle sait d'un objet : `Some(vrai)` s'il est secret (rempli par `--secret`, ou champ dont le rôle,
/// le nom ou le libellé associé dit « mot de passe »), `None` s'il ne le connaît pas (pas encore lu).
async fn secret_selon_le_modele(v: &Veille, cle: &str) -> Option<bool> {
    let b = v.partage.read().await;
    if b.secrets.contains(cle) {
        return Some(true);
    }
    b.fenetres
        .values()
        .flat_map(|f| f.elements.iter())
        .find(|e| e.cle_source == cle)
        .map(|e| crate::arbre::champ_secret(&e.role_atspi, &e.nom, e.libelle.as_deref()))
}

fn cle_objet(o: &ObjectRefOwned) -> String {
    format!("{}{}", o.name_as_str().unwrap_or(""), o.path_as_str())
}

async fn borne<T, E>(f: impl std::future::Future<Output = Result<T, E>>) -> Option<T> {
    tokio::time::timeout(DELAI_APPEL, f).await.ok().and_then(|r| r.ok())
}

/// Celui qui interroge les objets : rôle, nom, état, application — avec une petite mémoire (5 s par objet) pour ne
/// pas reposer quatre questions à chaque caractère tapé.
struct Enqueteur {
    v: Arc<Veille>,
    bus: zbus::Connection,
    seaux: Arc<Mutex<Seaux>>,
    infos: HashMap<String, (Instant, Infos)>,
    apps: HashMap<String, String>,
    /// Le pid d'un nom de bus (un nom unique ne change jamais de processus).
    pids: HashMap<String, u32>,
    dernier_focus: Option<(String, String, String)>,
    derniere_page: Option<(String, Instant)>,
    derniere_alerte: Option<((String, String, String), Instant)>,
}

impl Enqueteur {
    async fn app(&mut self, o: &ObjectRefOwned) -> String {
        let bus = o.name_as_str().unwrap_or("").to_string();
        if let Some(a) = self.apps.get(&bus) {
            return a.clone();
        }
        let mut nom = String::new();
        if let Ok(p) = o.as_accessible_proxy(&self.bus).await {
            if let Some(racine) = borne(p.get_application()).await {
                if let Ok(pr) = racine.as_accessible_proxy(&self.bus).await {
                    nom = nettoyer(&borne(pr.name()).await.unwrap_or_default(), 40);
                }
            }
        }
        let nom = if nom.is_empty() { "?".to_string() } else { nom };
        if self.apps.len() > 300 {
            self.apps.clear();
        }
        // Une réponse « ? » n'est pas retenue : l'application répondra peut-être la prochaine fois.
        if nom != "?" {
            self.apps.insert(bus, nom.clone());
        }
        nom
    }

    async fn infos(&mut self, o: &ObjectRefOwned) -> Option<Infos> {
        let cle = cle_objet(o);
        if let Some((quand, i)) = self.infos.get(&cle) {
            if quand.elapsed() < Duration::from_secs(5) {
                return Some(i.clone());
            }
        }
        let p = o.as_accessible_proxy(&self.bus).await.ok()?;
        let role = borne(p.get_role_name()).await?;
        let nom = borne(p.name()).await.unwrap_or_default();
        // Relecture du 12/11 : un état ILLISIBLE (GetState lent sous charge, en erreur) valait « non éditable », et ce
        // que l'utilisateur tapait partait en clair dans veille.jsonl pendant 5 s. Défaut FERMÉ : illisible = éditable, et
        // une réponse incomplète n'est jamais mise en cache.
        let etat_lu = borne(p.get_state()).await;
        drop(p);
        let (editable, complet) = editable_selon(etat_lu.map(|s| s.contains(State::Editable)));
        let app = self.app(o).await;
        let connu = if editable { secret_selon_le_modele(&self.v, &cle).await } else { Some(false) };
        let i = Infos { app, role, nom, editable, secret: connu.unwrap_or(false) };
        if self.infos.len() > 400 {
            self.infos.clear();
        }
        // Un champ que le modèle n'a pas encore lu, ou dont l'état n'a pas été lu, n'est pas retenu : on reposera
        // la question.
        if connu.is_some() && complet {
            self.infos.insert(cle, (Instant::now(), i.clone()));
        }
        Some(i)
    }

    /// Le texte d'une alerte ou d'un dialogue : son nom, sinon celui de ses enfants (12 au plus, deux niveaux).
    async fn texte_de(&self, o: &ObjectRefOwned, profondeur: u8) -> String {
        let Ok(p) = o.as_accessible_proxy(&self.bus).await else {
            return String::new();
        };
        let nom = nettoyer(&borne(p.name()).await.unwrap_or_default(), 120);
        if !nom.is_empty() || profondeur >= 2 {
            return nom;
        }
        let enfants = borne(p.get_children()).await.unwrap_or_default();
        let mut morceaux = vec![];
        for e in enfants.iter().take(12) {
            let t = Box::pin(self.texte_de(e, profondeur + 1)).await;
            if !t.is_empty() {
                morceaux.push(t);
            }
        }
        nettoyer(&morceaux.join(" / "), 120)
    }

    /// La garde de GNOME Shell (relecture finale du 04/12, C21) : après le retrait d'un bureau, un événement de GNOME
    /// Shell n'est pas enquêté — aucun proxy, aucun appel vers lui. Le pid de l'émetteur est demandé au BUS, et
    /// seulement sous suspension.
    async fn interdit(&mut self, o: &ObjectRefOwned) -> bool {
        if crate::shell::suspendue().is_none() {
            return false;
        }
        let nom = o.name_as_str().unwrap_or("").to_string();
        if let Some(p) = self.pids.get(&nom) {
            return crate::shell::interdit(Some(*p));
        }
        let pid = match (zbus::fdo::DBusProxy::new(&self.bus).await, zbus::names::BusName::try_from(nom.clone())) {
            (Ok(d), Ok(bn)) => borne(d.get_connection_unix_process_id(bn)).await,
            _ => None,
        };
        if let Some(p) = pid {
            if self.pids.len() > 300 {
                self.pids.clear();
            }
            self.pids.insert(nom, p);
        }
        crate::shell::interdit(pid)
    }

    async fn traiter(&mut self, t: Travail) {
        let sources: Vec<&ObjectRefOwned> = match &t {
            Travail::Texte { item, .. } | Travail::Focus { item } | Travail::Page { item } => vec![item],
            Travail::Enfant { parent, enfant } => vec![enfant, parent],
        };
        for o in sources.into_iter().cloned().collect::<Vec<_>>() {
            if self.interdit(&o).await {
                return;
            }
        }
        match t {
            Travail::Texte { item, insertion, longueur, texte } => {
                let Some(i) = self.infos(&item).await else { return };
                if let Some((cle, ins, sup, extrait)) =
                    retenir_texte(&i.app, &i.role, &i.nom, i.editable, i.secret, insertion, longueur, &texte)
                {
                    self.seaux.lock().unwrap_or_else(|e| e.into_inner()).compter(cle, ins, sup, &extrait);
                }
            }
            Travail::Focus { item } => {
                let Some(i) = self.infos(&item).await else { return };
                if ROLES_FOCUS_IGNORES.contains(&i.role.as_str()) {
                    return;
                }
                let nom = nettoyer(&i.nom, 80);
                let cle = (i.app.clone(), i.role.clone(), nom.clone());
                if self.dernier_focus.as_ref() == Some(&cle) {
                    return;
                }
                self.dernier_focus = Some(cle);
                self.v.emettre(
                    "atspi",
                    "focus",
                    &format!("focus : {} « {nom} » ({})", libelle(&i.role), i.app),
                    json!({"app": i.app, "role": i.role, "nom": nom}),
                );
            }
            Travail::Enfant { parent, enfant } => {
                let Ok(p) = enfant.as_accessible_proxy(&self.bus).await else { return };
                let Some(role) = borne(p.get_role_name()).await else { return };
                drop(p);
                if !ROLES_ALERTE.contains(&role.as_str()) {
                    return;
                }
                let texte = self.texte_de(&enfant, 0).await;
                let app = self.app(&parent).await;
                // La même boîte annoncée deux fois de suite (deux parents la signalent) : une seule ligne.
                let cle = (app.clone(), role.clone(), texte.clone());
                if let Some((precedente, quand)) = &self.derniere_alerte {
                    if *precedente == cle && quand.elapsed() < Duration::from_secs(2) {
                        return;
                    }
                }
                self.derniere_alerte = Some((cle, Instant::now()));
                self.v.emettre(
                    "atspi",
                    "alerte",
                    &format!("{} : « {texte} » ({app})", libelle(&role)),
                    json!({"app": app, "role": role, "texte": texte}),
                );
            }
            Travail::Page { item } => {
                let Ok(p) = item.as_accessible_proxy(&self.bus).await else { return };
                let nom = nettoyer(&borne(p.name()).await.unwrap_or_default(), 100);
                drop(p);
                if let Some((precedente, quand)) = &self.derniere_page {
                    if *precedente == nom && quand.elapsed() < Duration::from_secs(5) {
                        return;
                    }
                }
                self.derniere_page = Some((nom.clone(), Instant::now()));
                let app = self.app(&item).await;
                self.v.emettre(
                    "atspi",
                    "page",
                    &format!("page : « {nom} » chargée ({app})"),
                    json!({"app": app, "nom": nom}),
                );
            }
        }
    }
}

fn publier(v: &Veille, publications: Vec<Publication>) {
    for (ev, msg, champs) in publications {
        v.emettre("atspi", ev, &msg, champs);
    }
}

/// La tâche de la source : se connecte, écoute, se reconnecte si le bus tombe. Ne rend jamais la main.
pub async fn boucle(v: Arc<Veille>) {
    let mut erreur_dite = false;
    loop {
        // La connexion au bus est bornée : un bus qui ne répond pas ne fige pas la tâche.
        let connexion = tokio::time::timeout(Duration::from_secs(10), crate::milieu::connexion_atspi())
            .await
            .map_err(|_| "pas de réponse du bus d'accessibilité en 10 s".to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        match connexion {
            Ok(conn) => {
                erreur_dite = false;
                ecouter(&v, conn).await;
            }
            Err(e) => {
                if !erreur_dite {
                    erreur_dite = true;
                    v.emettre("atspi", "erreur", &couper(&format!("AT-SPI indisponible ({e})"), 160), json!({}));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn ecouter(v: &Arc<Veille>, conn: atspi::connection::AccessibilityConnection) {
    use atspi::events::document::LoadCompleteEvent;
    use atspi::events::object::{ChildrenChangedEvent, StateChangedEvent, TextChangedEvent};
    // Quatre familles d'événements seulement, chaque abonnement borné à 5 s.
    let abonnements = async {
        vec![
            conn.register_event::<StateChangedEvent>().await,
            conn.register_event::<TextChangedEvent>().await,
            conn.register_event::<ChildrenChangedEvent>().await,
            conn.register_event::<LoadCompleteEvent>().await,
        ]
    };
    match tokio::time::timeout(Duration::from_secs(5), abonnements).await {
        Ok(resultats) => {
            for e in resultats.into_iter().filter_map(|r| r.err()) {
                v.emettre("atspi", "erreur", &couper(&format!("AT-SPI : abonnement refusé ({e})"), 160), json!({}));
            }
        }
        Err(_) => {
            v.emettre("atspi", "erreur", "AT-SPI : abonnement sans réponse en 5 s, nouvel essai dans 10 s", json!({}));
            return;
        }
    }
    let seaux = Arc::new(Mutex::new(Seaux::default()));
    let (tx, mut rx) = mpsc::channel::<Travail>(256);
    let mut enqueteur = Enqueteur {
        v: v.clone(),
        bus: conn.connection().clone(),
        seaux: seaux.clone(),
        infos: HashMap::new(),
        apps: HashMap::new(),
        pids: HashMap::new(),
        dernier_focus: None,
        derniere_page: None,
        derniere_alerte: None,
    };
    let enquete = tokio::spawn(async move {
        while let Some(t) = rx.recv().await {
            // Chaque appel est borné à 400 ms ; l'enquête entière (une alerte et ses enfants) l'est à 3 s : une
            // application figée ne retient pas la file.
            let _ = tokio::time::timeout(Duration::from_secs(3), enqueteur.traiter(t)).await;
        }
    });
    let mut flux = std::pin::pin!(conn.event_stream());
    let mut tic = tokio::time::interval(PERIODE_TEXTE);
    let mut textes = Plafond::nouveau(MAX_TEXTE_PAR_S);
    let mut enfants = Plafond::nouveau(MAX_ENFANTS_PAR_S);
    loop {
        tokio::select! {
            ev = flux.next() => {
                let Some(ev) = ev else { break };
                let Ok(ev) = ev else { continue };
                let travail = match ev {
                    Event::Object(ObjectEvents::TextChanged(t)) => {
                        if !textes.passe() {
                            seaux.lock().unwrap_or_else(|e| e.into_inner()).ignorer();
                            continue;
                        }
                        Travail::Texte {
                            insertion: t.operation == atspi::Operation::Insert,
                            longueur: t.length,
                            texte: t.text,
                            item: t.item,
                        }
                    }
                    Event::Object(ObjectEvents::StateChanged(s)) if s.state == State::Focused && s.enabled => {
                        Travail::Focus { item: s.item }
                    }
                    Event::Object(ObjectEvents::ChildrenChanged(c)) if c.operation == atspi::Operation::Insert => {
                        if !enfants.passe() {
                            continue;
                        }
                        Travail::Enfant { parent: c.item, enfant: c.child }
                    }
                    Event::Document(DocumentEvents::LoadComplete(l)) => Travail::Page { item: l.item },
                    _ => continue,
                };
                // La file pleine (une application qui ne répond plus) : on compte, on n'attend jamais ici.
                if let Err(mpsc::error::TrySendError::Full(Travail::Texte { .. })) = tx.try_send(travail) {
                    seaux.lock().unwrap_or_else(|e| e.into_inner()).ignorer();
                }
            }
            _ = tic.tick() => {
                let p = seaux.lock().unwrap_or_else(|e| e.into_inner()).vider();
                publier(v, p);
            }
        }
    }
    enquete.abort();
    let p = seaux.lock().unwrap_or_else(|e| e.into_inner()).vider();
    publier(v, p);
}

#[cfg(test)]
mod tests {

    /// Relecture du 12/11 : un état AT-SPI illisible ne fait jamais entrer le texte d'un champ au journal.
    #[test]
    fn un_etat_illisible_vaut_editable() {
        assert_eq!(editable_selon(Some(false)), (false, true));
        assert_eq!(editable_selon(Some(true)), (true, true));
        assert_eq!(editable_selon(None), (true, false), "illisible : éditable, et pas mis en cache");
        let (editable, _) = editable_selon(None);
        let r = retenir_texte("chrome", "entry", "Nom du client", editable, false, true, 6, "DUPONT").expect("compté");
        assert_eq!(r.3, "", "aucun extrait : le texte tapé n'entre pas au journal");
        assert_eq!(r.1, 6, "seulement le nombre de caractères");
    }

    use super::*;

    fn cle(app: &str, role: &str, nom: &str, editable: bool) -> Cle {
        (app.into(), role.into(), nom.into(), editable)
    }

    /// Port de `test_veille.py:AtspiTest.test_seaux_vides_en_un_evenement_par_champ`.
    #[test]
    fn seaux_vides_en_un_evenement_par_champ() {
        let mut a = Seaux::default();
        a.compter(cle("Terminal", "terminal", "", false), 12, 0, "Ran 131 tests");
        a.compter(cle("Terminal", "terminal", "", false), 5, 2, "OK");
        a.compter(cle("Firefox", "entry", "Rechercher", true), 7, 0, "");
        for _ in 0..3 {
            a.ignorer();
        }
        let sortie = a.vider();
        assert_eq!(
            sortie.iter().map(|(_, m, _)| m.as_str()).collect::<Vec<_>>(),
            [
                "texte : +17/−2 car. dans Terminal terminal : « OK »",
                "texte : +7/−0 car. dans Firefox champ « Rechercher »",
                "texte : 3 événements non détaillés (flot > 50/s)",
            ]
        );
        assert_eq!(sortie[1].2["editable"], true);
        assert_eq!(sortie[1].2["extrait"], "", "champ éditable : pas d'extrait (un champ vide est omis du journal)");
        assert_eq!(sortie.iter().map(|(e, _, _)| *e).collect::<Vec<_>>(), ["texte", "texte", "flot"]);
        assert!(a.vider().is_empty());
    }

    /// Port de `test_veille.py:AtspiTest.test_un_libelle_reecrit_a_l_identique_est_tu_puis_resume`.
    #[test]
    fn un_libelle_reecrit_a_l_identique_est_tu_puis_resume() {
        let mut a = Seaux::default();
        let c = cle("charli.py", "label", "", false);
        a.compter(c.clone(), 1366, 1367, "CONTEXTE Fenêtre");
        assert_eq!(a.vider().len(), 1);
        let mut resumes = vec![];
        for _ in 0..REPETITIONS_RESUME * 2 {
            a.compter(c.clone(), 1366, 1367, "CONTEXTE Fenêtre");
            resumes.extend(a.vider());
        }
        assert_eq!(
            resumes.iter().map(|(_, m, _)| m.as_str()).collect::<Vec<_>>(),
            [
                "texte : charli.py texte réécrit à l'identique ×30",
                "texte : charli.py texte réécrit à l'identique ×60",
            ]
        );
        a.compter(c, 10, 0, "autre chose");
        assert_eq!(a.vider()[0].1, "texte : +10/−0 car. dans charli.py texte : « autre chose »");
    }

    /// LE garde-fou : ce qui est tapé dans un champ n'entre jamais au journal ; un mot de passe, pas même compté.
    #[test]
    fn jamais_le_contenu_d_un_champ_editable_ni_d_un_mot_de_passe() {
        // Champ éditable : les comptes, pas le texte.
        let (c, ins, sup, extrait) =
            retenir_texte("gedit", "entry", "Nom", true, false, true, 6, "DUPONT").expect("champ ordinaire");
        assert_eq!((c, ins, sup, extrait.as_str()), (cle("gedit", "entry", "Nom", true), 6, 0, ""));
        let (_, ins, sup, extrait) = retenir_texte("gedit", "entry", "Nom", true, false, false, 2, "NT").expect("retrait");
        assert_eq!((ins, sup, extrait.as_str()), (0, 2, ""));
        // Texte non éditable (un libellé de résultat) et terminal : l'extrait, borné à 120 caractères.
        let (_, _, _, extrait) = retenir_texte("app", "label", "", false, false, true, 9, "  Ran 131\n tests ").expect("libellé");
        assert_eq!(extrait, "Ran 131 tests");
        let (_, _, _, extrait) =
            retenir_texte("term", "terminal", "", true, false, true, 300, &"x".repeat(300)).expect("terminal");
        assert_eq!(extrait.chars().count(), 120);
        // Un retrait ne cite jamais le texte retiré.
        assert_eq!(retenir_texte("app", "label", "", false, false, false, 3, "abc").map(|r| r.3), Some(String::new()));
        // Mot de passe : par son rôle, ou par son nom (GTK 4 l'expose en rôle `text`).
        assert_eq!(retenir_texte("zenity", "password text", "", true, false, true, 1, "s"), None);
        assert_eq!(retenir_texte("zenity", "text", "Mot de passe", true, false, true, 1, "s"), None);
        assert_eq!(retenir_texte("chrome", "entry", "Password", true, false, true, 1, "s"), None);
        // GTK 4 : rôle « text box », nom vide ; c'est le modèle (libellé associé, ou `remplir --secret`) qui le dit.
        assert_eq!(retenir_texte("zenity", "text box", "", true, true, true, 21, "x"), None);
        assert!(retenir_texte("zenity", "text box", "", true, false, true, 21, "x").is_some());
        // Et le message publié pour un champ éditable ne contient que des comptes.
        let mut a = Seaux::default();
        let (c, ins, sup, extrait) =
            retenir_texte("gedit", "entry", "Nom", true, false, true, 6, "DUPONT").expect("champ ordinaire");
        a.compter(c, ins, sup, &extrait);
        let p = a.vider();
        assert_eq!(p[0].1, "texte : +6/−0 car. dans gedit champ « Nom »");
        assert!(!p[0].1.contains("DUPONT") && !p[0].2.to_string().contains("DUPONT"));
    }

    #[test]
    fn plafond_par_seconde() {
        let mut p = Plafond::nouveau(3);
        assert_eq!((0..5).map(|_| p.passe()).collect::<Vec<_>>(), [true, true, true, false, false]);
    }
}
