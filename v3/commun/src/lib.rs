//! ecran-commun — ce que la commande `ecran` et son service se disent.
//!
//! - [`Geste`] : ce que l'agent veut faire (cliquer, taper, remplir…) ;
//! - [`Cible`] : sur quoi (`eN`, `@"texte"`, `X Y`, ou une forme ancienne) ;
//! - [`Requete`] : le corps de `POST /agir` (lecteur, geste, cible, options) ;
//! - [`Enveloppe`] : la réponse, une seule forme pour toutes les actions (livraison, effet, chemin, preuves…),
//!   et sa mise en forme texte ([`forme::texte`]) conforme à `docs/conception/01-conception.md` § 2 ;
//! - [`api`] : `ecran api` (un site sans API devient une API), la partie commune à Linux et Windows ; [`mcp`] : ses
//!   appels gardés servis à un agent.
//!
//! Règles portées par les types (voir `docs/INTERFACES.md`) :
//! - `rejouable` est DÉRIVÉ de la livraison (vrai seulement si rien n'est parti), jamais saisi ;
//! - `ok` est DÉRIVÉ du code de sortie (0) ;
//! - une valeur à saisir ([`Saisie`]) ne s'affiche jamais en `Debug` : seule sa longueur sort.

pub mod api;
pub mod cible;
pub mod enveloppe;
pub mod forme;
pub mod geste;
pub mod mcp;
pub mod ntfy;
pub mod prises;
pub mod requete;

pub use cible::{Cible, Zone};
pub use enveloppe::{
    Apparu, Barreau, CibleVue, Code, Effet, Enveloppe, EtapeChemin, Livraison, Preuve,
    ResultatEtape,
};
pub use geste::{Bouton, Geste, ModeRemplir, Saisie, Sens};
pub use requete::{Options, Requete, ZoneEcran};
