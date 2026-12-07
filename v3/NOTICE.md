# NOTICE — origines du code et des idées

## Code repris

- **`service/`** : copie du service `regard` de l'ancienne version (dossier `regard/` à la racine du dépôt ; même
  auteur, licence MIT, état du
  11/11/2026 16:24 ; empreintes vérifiées à la copie), étendue du moteur d'actions `service/src/agir/`, de
  `service/src/milieu.rs` et des routes `/agir`, `/trouver`, `/journal`.
- Aucune ligne de code tierce n'est recopiée à ce jour. Tout extrait futur d'un dépôt MIT ou Apache-2.0 porte, à
  l'endroit où il est collé, un commentaire « origine : <dépôt>, <fichier>:<lignes>, <licence> » et une ligne ici.

## Idées reprises (sans code), avec leur source

| Idée | Où elle sert | Source (licence) |
|---|---|---|
| Enveloppe fermée livraison / effet / chemin / preuves, `rejouable` dérivé | `commun/src/enveloppe.rs` | Cua Driver, `action-result-contract` (MIT) ; agent-desktop, `delivery_semantics` (Apache-2.0) ; nuphus `semantic/outcome` |
| Trois états par tentative, jamais de rejeu d'un geste peut-être parti | `service/src/agir/echelle.rs` (`decider`) | computer-use-linux, `server.rs` « Never replay a dispatched command » (MIT) |
| Barreaux par action sous une échéance unique | `service/src/agir/echelle.rs` | agent-desktop, `actions/chain` (Apache-2.0) |
| Action AT-SPI choisie par son nom, jamais l'indice 0 ; relecture après action | `service/src/agir/atspi.rs` | agent-desktop (Apache-2.0) ; Cua (MIT) |
| Tables ordonnées de verbes par geste (clic, bascule, cocher/décocher avec `check` en dernier, menu contextuel), `doDefault` jamais pris pour un clic | `service/src/agir/atspi.rs` (`VERBES_*`, `choisir_verbe`) | agent-desktop 1.2.0, `crates/linux/src/tree/capabilities/action_names.rs` (Apache-2.0) — réécrit, aucune ligne copiée |
| Classement des erreurs D-Bus : application partie / refus avant exécution / incertain (`NoReply`, délai = peut-être parti) | `service/src/agir/atspi.rs` (`classer`, `tentative_d_echec`) | agent-desktop, `crates/linux/src/actions/write/mutation.rs` (Apache-2.0) |
| Bouton à popup sans verbe propre : l'action passe par son bouton bascule interne ; `SelectChild` cru sur GTK4 seulement avec la preuve comptée (`IsChildSelected(n)` refusé) | `service/src/agir/atspi.rs` (`bascule_interne`, `indice_prouve`) | agent-desktop, `actions/click.rs`, `actions/select/select_index.rs` (Apache-2.0) ; mesuré sur zenity le 11/11/2026 |
| Garde modale : une action sémantique ne passe pas derrière une boîte modale affichée de la même application | `service/src/agir/atspi.rs` (`modale_bloquante`) | agent-desktop, `tree/surfaces/modal_gate.rs` (Apache-2.0) |
| `EditableText` : `SetTextContents`, sinon `DeleteText` + `InsertText` ; longueur en octets UTF-8, en unités UTF-16 pour Qt ; Gecko refusé avant l'appel | `service/src/agir/atspi.rs` (`remplir`, `longueur_unites`) | agent-desktop, `actions/write/text_write.rs`, `text_units.rs` (Apache-2.0) |
| Relecture stable avant de conclure « inchangé » | `service/src/agir/verifier.rs` | agent-desktop `write/mutation` (Apache-2.0), mesures du poste (cartes 09, 10) |
| Clic DevTools en mouseMoved / mousePressed / mouseReleased à `clickCount` croissant ; focus + sélection + `Input.insertText` pour remplir | `service/src/agir/devtools.rs` | usage courant du protocole DevTools dans Puppeteer et Playwright (Apache-2.0), connu de mémoire : aucune ligne lue ni recopiée |
| Réserve de keycodes libres, symbole lié sur « deux colonnes identiques » (insensible à Maj), synchronisation par aller-retour après les événements XTest | `service/src/entrees.rs` (`Emprunts`, `ConnexionX::attribuer`) | enigo, `src/linux/keymap.rs`, `src/linux/x11rb.rs` (MIT) — algorithme réécrit, aucun code repris |
| Emprunts par lots avant la frappe, accusé `_NET_WM_PING` de la fenêtre avant de délier, compte exact « N sur M » en cas d'arrêt | `service/src/entrees.rs`, `service/src/agir/physique.rs` (`frapper`) | Cua Driver, `PL/input/mod.rs` (MIT) — idée seulement |
| Plan de frappe sur l'état XKB réel (groupe effectif, niveaux, verrous) plutôt que la colonne 0 | `service/src/entrees.rs` (`planifier`) | critique d'enigo (carte `depots/13`, ticket #541) |
| Garde de frappe : disposition, groupe, touche tenue et fenêtre active relus pendant la frappe | `service/src/agir/physique.rs` (`verifier_clavier`) | computer-use-linux, `X11TypingGuard` (MIT) — idée seulement |
| Survol annoncé « non vérifié » ; bouton toujours relâché, même en erreur | `service/src/agir/physique.rs` | Cua (MIT) — idée seulement |
| Contrôle de cible « cadre par cadre » : le point est prouvé dans le cadre, puis chaque document qui l'embarque confirme qu'au point se trouve bien l'`<iframe>` (pas un voile) ; entrées souris envoyées à l'onglet, décalage du cadre par la boîte de son propriétaire | `service/src/navigateur/cadres.rs` (`point_au_sommet`), `service/src/agir/devtools.rs` | Playwright, contrôle de la cible d'un clic à travers les cadres ; Puppeteer, décalage des cadres hors processus (Apache-2.0) — connu de mémoire, aucune ligne lue ni recopiée |
| Téléchargement contrôlé : dossier imposé et fichier nommé par son identifiant (`Browser.setDownloadBehavior` « allowAndName »), fin attendue sur `Browser.downloadProgress` | `service/src/navigateur/verbes.rs` (`verbe_telecharger`) | usage courant du protocole DevTools dans Playwright (Apache-2.0) — idée seulement |
| Réponse atomique d'une navigation (adresse finale, titre, chargement), refus d'un fichier absent avant l'envoi, attente d'un ÉTAT plutôt qu'une pause | `service/src/navigateur/verbes.rs` | un pont navigateur antérieur (`/goto`, `/set_files`, `/wait_for`, même auteur), via la carte 12 § 6 |
| Origine des coordonnées GTK 4 = client X11 + gauche et haut de `_GTK_FRAME_EXTENTS` | `service/src/arbre.rs` (`origine_atspi`) | agent-desktop, `tree/placement/frame_geometry.rs` (Apache-2.0), via la carte 11b § 13 — idée seulement, mesurée au banc |

Détails et références de lignes : dans les documents de conception (cartes 11 et 11b), non publiés.

## Écarté

- **OmniParser** (détecteur sous AGPL) : non repris. Rien qui serve à tromper une détection de robot ni à résoudre
  un CAPTCHA (un CAPTCHA est rendu à l'utilisateur).
- `unicode-normalization` : écarté pour sa licence Unicode-3.0 (hors de la liste MIT, Apache-2.0, BSD, Zlib, ISC,
  MPL-2.0).

## Dépendances

Crates de crates.io, toutes sous licences permissives (relevé `cargo metadata` du 11/11/2026) : MIT, Apache-2.0,
MIT OR Apache-2.0, BSD-2/3-Clause (en alternative), Zlib, Unlicense OR MIT ; `r-efi` (MIT OR Apache-2.0 OR
LGPL-2.1-or-later) est pris sous MIT ; `unicode-ident` (outil de compilation, déjà dans `regard`) porte
« (MIT OR Apache-2.0) AND Unicode-3.0 ».

Ajouts du 12/11/2026 (module « poste » : cadre et vigie en Rust), relevé `cargo metadata` : `evdev` 0.13
(Apache-2.0 OR MIT) et `ab_glyph` 0.2 (Apache-2.0), avec leurs dépendances `nix`, `bitvec`, `funty`, `radium`,
`tap`, `wyz`, `cfg_aliases` (MIT), `ab_glyph_rasterizer`, `owned_ttf_parser` (Apache-2.0) et `ttf-parser`
(MIT OR Apache-2.0). `fontdue`, essayé d'abord, a été écarté pour sa mémoire (toute la police analysée : +19 Mo).
L'étiquette du cadre est dessinée avec une police DU POSTE lue à l'exécution (DejaVu Sans Bold, sinon Ubuntu, Liberation, Noto, FreeSans) : aucune police n'est embarquée ni
redistribuée. Le cadre et la vigie reprennent le comportement de `pilote-ecran/cadre.py` et `vigie.py` (même
auteur, MIT), réécrits sans reprise de code tiers.
