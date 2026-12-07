//! `docs/PORTAGE.md` doit dire la même chose que la table `PORTEES` (une seule vérité, recopiée pour les humains).
//! La table n'est pas exportée par le binaire : on la relit dans le source, ligne `p("nom", Statut, …)`.

use std::collections::BTreeMap;

fn table_du_code() -> BTreeMap<String, String> {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/portees.rs"))
        .expect("portees.rs");
    let mut t = BTreeMap::new();
    for l in src.lines() {
        let l = l.trim();
        let Some(reste) = l.strip_prefix("p(\"") else {
            continue;
        };
        let Some((nom, apres)) = reste.split_once('"') else {
            continue;
        };
        let statut = apres
            .trim_start_matches(',')
            .trim()
            .split(',')
            .next()
            .unwrap_or("")
            .trim();
        let mot = match statut {
            "Portee" => "portée",
            "AVenir" => "à venir",
            // « Partielle » et « Deleguee » n'existent plus (délégation zéro, 12/11/2026).
            autre => panic!("statut inconnu dans portees.rs : {autre}"),
        };
        t.insert(nom.to_string(), mot.to_string());
    }
    t
}

fn table_du_document() -> BTreeMap<String, String> {
    let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/PORTAGE.md"))
        .expect("PORTAGE.md");
    let mut t = BTreeMap::new();
    for l in doc.lines() {
        let cols: Vec<&str> = l.split('|').map(str::trim).collect();
        if cols.len() < 4 {
            continue;
        }
        if let Some(nom) = cols[1].strip_prefix('`').and_then(|c| c.strip_suffix('`')) {
            t.insert(nom.to_string(), cols[2].to_string());
        }
    }
    t
}

#[test]
#[ignore = "lit docs/, qui n'est pas publié"]
fn portage_md_suit_la_table_portees() {
    let code = table_du_code();
    let doc = table_du_document();
    assert!(code.len() > 30, "table lue : {code:?}");
    assert_eq!(code, doc, "docs/PORTAGE.md et cli/src/portees.rs divergent");
}

/// DÉLÉGATION ZÉRO : dans la table comme dans le document, tout est « portée » — plus une ligne « partielle »,
/// « déléguée » ou « à venir ».
#[test]
#[ignore = "lit docs/, qui n'est pas publié"]
fn tout_est_porte() {
    for (nom, statut) in table_du_code() {
        assert_eq!(statut, "portée", "{nom} (cli/src/portees.rs)");
    }
    for (nom, statut) in table_du_document() {
        assert_eq!(statut, "portée", "{nom} (docs/PORTAGE.md)");
    }
}
