//! Le navigateur dans pilote-écran (vague 2, `docs/conception/01-conception.md` § 2 quater).
//!
//! - [`registre`] : le registre des navigateurs d'agent et le jugement de provenance (décision 1 du 12/11/2026) ;
//! - [`bulles`] : les bulles natives de Chrome, lues dans l'arbre AT-SPI ;
//! - [`cadres`] : les cadres d'une autre origine (hors processus, ou du même processus) ;
//! - [`verbes`] : `POST /navigateur` — page, onglets, aller, retour, avancer, recharger, envoyer, telecharger,
//!   dialogue, attendre, fermer ;
//! - [`api`] : `ecran api` — le trafic du navigateur de l'agent capturé, résumé en points d'entrée et rejoué
//!   dans la page (un site sans API devient une API, 03/12/2026).

pub mod api;
pub mod bulles;
pub mod cadres;
pub mod registre;
pub mod verbes;
