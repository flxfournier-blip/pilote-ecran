//! Ce qui se vérifie d'`e2e.ps1` SANS PowerShell ni Windows (relecture finale du 04/12/2026) : le script n'est joué
//! que par l'intégration continue, sur `windows-latest` ; ces essais lisent son texte et arrêtent, dès `cargo test`
//! (sous Linux aussi), les tournures qui l'ont déjà fait échouer là-bas.

const E2E: &str = include_str!("e2e.ps1");

/// Les lignes du script, numérotées à partir de 1, sans les lignes de commentaire.
fn lignes() -> impl Iterator<Item = (usize, &'static str)> {
    E2E.lines().enumerate().map(|(i, l)| (i + 1, l)).filter(|(_, l)| !l.trim_start().starts_with('#'))
}

/// C14 — `Invoke-RestMethod` écrit un tableau JSON en UN seul objet dans le tube (sa documentation le dit : le
/// tableau n'est pas énuméré pour la commande suivante), et `@( … )` n'y change rien : `Where-Object` recevait toute
/// la liste des onglets dans `$_`, `/json/close/ID1 ID2…` répondait 404 et aucun onglet n'était fermé. La liste se
/// range d'abord dans une variable (`$cibles = Invoke-RestMethod … ; $cibles | Where-Object …`) : jamais de tube
/// vers un filtre dans l'instruction même qui appelle `Invoke-RestMethod`.
#[test]
fn invoke_restmethod_jamais_dans_un_tube_vers_un_filtre() {
    let filtres = ["Where-Object", "ForEach-Object", "Select-Object", "Sort-Object", "Measure-Object"];
    let mut fautes = vec![];
    for (n, l) in lignes() {
        let Some(p) = l.find("Invoke-RestMethod") else { continue };
        // L'instruction s'arrête au point-virgule ; ce qui suit un tube est le filtre.
        let instruction = l[p..].split(';').next().unwrap_or("");
        let vers_un_filtre = instruction
            .split('|')
            .skip(1)
            .any(|suite| filtres.iter().any(|f| suite.trim_start().starts_with(f)));
        if vers_un_filtre {
            fautes.push(format!("ligne {n} : {}", l.trim()));
        }
    }
    assert!(fautes.is_empty(), "Invoke-RestMethod dans un tube vers un filtre :\n{}", fautes.join("\n"));
    // Les quatre endroits qui lisent la liste des onglets passent par une variable.
    let listes = lignes().filter(|(_, l)| l.contains("/json/list")).count();
    let rangees = lignes().filter(|(_, l)| l.contains("/json/list") && l.contains("= Invoke-RestMethod")).count();
    assert_eq!((listes, rangees), (4, 4), "chaque lecture de /json/list range la liste dans une variable");
}

/// Le numéro de la première ligne (hors commentaires) qui porte ce texte.
fn premiere(texte: &str) -> Option<usize> {
    lignes().find(|(_, l)| l.contains(texte)).map(|(n, _)| n)
}

/// C13 — sous Windows, un tour de surveillances et une relance MCP attendent quand la dernière entrée clavier ou
/// souris de la session a moins de 2 minutes (`GetLastInputInfo`), et les gestes de l'essai (SendInput) en sont : le
/// tour et la question de l'essai étaient reportés. L'essai impose sa dernière entrée (`ECRAN_SANS_ENTREE_ESSAI`,
/// lue hors du dossier réel seulement) avant le premier tour et avant la session MCP, éprouve d'abord la garde (une
/// entrée il y a 3 s : « reporté »), et retire la variable ensuite.
#[test]
fn la_derniere_entree_est_imposee_avant_les_tours_et_le_mcp() {
    let recente = premiere("$env:ECRAN_SANS_ENTREE_ESSAI = '3'").expect("le contre-essai : une entrée il y a 3 s");
    let reporte = premiere("reporté : Félix est actif").expect("le contre-essai attend « reporté : Félix est actif »");
    let ancienne: Vec<usize> = lignes().filter(|(_, l)| l.contains("$env:ECRAN_SANS_ENTREE_ESSAI = '600'")).map(|(n, _)| n).collect();
    let retraits: Vec<usize> = lignes().filter(|(_, l)| l.contains("Remove-Item Env:ECRAN_SANS_ENTREE_ESSAI")).map(|(n, _)| n).collect();
    let tours: Vec<usize> = lignes().filter(|(_, l)| l.contains("'api', 'surveillances', '--tour'")).map(|(n, _)| n).collect();
    let mcp = premiere("Ecran @('api', 'mcp')").expect("la session MCP");
    assert_eq!(tours.len(), 3, "le contre-essai, puis les deux tours : {tours:?}");
    assert!(recente < tours[0] && tours[0] < reporte, "le premier tour est le contre-essai (ligne {})", tours[0]);
    assert_eq!(ancienne.len(), 2, "une fois pour les tours, une fois pour le MCP : {ancienne:?}");
    assert!(tours[0] < ancienne[0] && ancienne[0] < tours[1], "600 s avant le tour qui doit relancer");
    assert!(tours[2] < retraits[0] && retraits[0] < ancienne[1], "retirée après les tours");
    assert!(ancienne[1] < mcp && mcp < retraits[1], "posée avant la session MCP, retirée après");
    assert_eq!(retraits.len(), 2);
}

/// C29 — `--ecrire` tapé depuis l'environnement d'un agent est refusé (code 1, aucun POST) : l'essai le joue avec
/// CLAUDECODE posé, pour `relancer` et pour `appeler`, puis retire la variable. Et comme l'essai peut être lancé
/// depuis la console d'un agent, il retire d'abord de SON environnement ce qui désigne un agent — sans quoi ses
/// propres écritures (`--ecrire`, « l'utilisateur à son terminal ») seraient refusées.
#[test]
fn ecrire_d_un_agent_est_eprouve_et_l_essai_n_est_pas_un_agent() {
    let menage = premiere("Remove-Item Env:CLAUDECODE, Env:CLAUDE_CODE_ENTRYPOINT").expect("le ménage en tête de l'essai");
    let codex = premiere("'^(CODEX|HERMES)_'").expect("le ménage des variables CODEX_ et HERMES_");
    let premier_geste = premiere("Ecran @('--version')").expect("la première commande");
    assert!(menage < premier_geste && codex < premier_geste, "le ménage précède la première commande");
    // Le bloc : CLAUDECODE posé, les deux écritures, la variable retirée, le code 1 attendu des deux.
    let bloc = premiere("$env:CLAUDECODE = '1'").expect("le bloc qui pose CLAUDECODE");
    let suite: Vec<&str> = lignes().filter(|(n, _)| *n > bloc).map(|(_, l)| l).take(8).collect();
    let texte = suite.join("\n");
    assert!(texte.contains("'api', 'relancer', 'panier', '--param', 'quantite=9', '--ecrire'"), "{texte}");
    assert!(texte.contains("'--param', 'quantite=8', '--ecrire'"), "{texte}");
    assert!(texte.contains("Remove-Item Env:CLAUDECODE"), "la variable est retirée après le bloc : {texte}");
    assert!(texte.contains("$r.Code -eq 1 -and $r2.Code -eq 1"), "les deux écritures sont refusées (code 1) : {texte}");
}

/// C49 — le script ne marche qu'avec PowerShell 7 (`pwsh`) : sous Windows PowerShell 5.1, un objet seul n'a pas de
/// `.Count` (les comptes de requêtes reçues valaient `$null`, des étapes échouaient à tort). Il l'exige
/// (`#Requires`), son en-tête et le README le font lancer par `pwsh`, chaque `(Recu …)` compté est enveloppé dans
/// `@( )`, et les arguments de `Start-Process` qui portent un chemin sont cités (un nom d'utilisateur avec une
/// espace coupait `--journal` en deux : la boutique ne démarrait pas, tout le bloc api était sauté).
#[test]
fn powershell_7_exige_et_dit() {
    assert!(
        E2E.lines().any(|l| l.trim_start_matches('\u{feff}').trim() == "#Requires -Version 7.0"),
        "e2e.ps1 exige PowerShell 7 (#Requires -Version 7.0)"
    );
    let exemple = E2E.lines().find(|l| l.contains("-File e2e.ps1")).expect("l'exemple de l'en-tête");
    assert!(exemple.trim_start().starts_with("pwsh "), "l'en-tête fait lancer par pwsh : {exemple}");
    let lisezmoi = include_str!("../README.md");
    let commande = lisezmoi.lines().find(|l| l.contains(r"-File tests\e2e.ps1")).expect("la commande du README");
    assert!(commande.starts_with("pwsh "), "le README fait lancer par pwsh : {commande}");
    assert!(lisezmoi.contains("PowerShell 7"), "le README dit PowerShell 7");
    let sans_tableau: Vec<String> = lignes()
        .filter(|(_, l)| l.match_indices("(Recu ").any(|(p, _)| !l[..p].ends_with('@')))
        .map(|(n, l)| format!("ligne {n} : {}", l.trim()))
        .collect();
    assert!(sans_tableau.is_empty(), "(Recu …) hors de @( ) :\n{}", sans_tableau.join("\n"));
    let non_cites: Vec<String> = lignes()
        .filter(|(_, l)| l.contains("-ArgumentList") && (l.contains("$journalBoutique") || l.contains("$profilAutre")))
        .filter(|(_, l)| !l.contains("Citer $_"))
        .map(|(n, l)| format!("ligne {n} : {}", l.trim()))
        .collect();
    assert!(non_cites.is_empty(), "arguments de Start-Process portant un chemin, non cités :\n{}", non_cites.join("\n"));
    let cites = lignes().filter(|(_, l)| l.contains("-ArgumentList") && l.contains("Citer $_")).count();
    assert_eq!(cites, 2, "la boutique (--journal) et le navigateur de l'utilisateur (--user-data-dir)");
}
