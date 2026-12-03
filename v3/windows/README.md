# ecran pour Windows — l'écran lu en données, des gestes vérifiés, un humain qui garde la main

> **In short (English).** `ecran.exe` lets an AI agent (Claude Code, Codex, any shell-driven agent) operate a
> Windows 10/11 desktop the way a careful person would. It reads the screen as **data** through UI Automation — a
> plain-text page with stable `eN` references instead of screenshots — performs **verified gestures** (click, type,
> fill, check, choose, set, scroll, drag) and re-reads the result before claiming success. A **human safeguard** is
> always on: an orange frame shows that an agent is driving, and as soon as the user moves the mouse or touches the
> keyboard everything stops (red frame) until the user agrees to resume. The agent may only act in windows it opened
> itself; the user's own windows are read-only unless explicitly named. Install: download `ecran.exe` from the
> Releases page (or `cargo build --release`), then run `ecran installer`. Use: `ecran prendre`, `ecran regard`,
> `ecran cliquer e12`, `ecran stop`. Local only (127.0.0.1 and a token), works over SSH. MIT licence.
> The rest of this page is in French.

## Ce que c'est

Un seul exécutable, `ecran.exe`, en deux rôles :

- **le service** (`ecran service`) tourne dans la session ouverte de l'utilisateur. Il lit l'écran par
  **UI Automation** (l'interface d'accessibilité de Windows), envoie les gestes (`SendInput`), affiche le **cadre**
  et tient la **vigie** ; il n'écoute que sur `127.0.0.1` ;
- **la commande** (`ecran <verbe> …`) est ce que l'agent tape : elle parle au service et imprime une réponse courte,
  lisible par un humain comme par un programme.

Ce que l'agent gagne : il ne devine plus rien sur une image. `ecran regard` lui rend une page de texte — les fenêtres,
puis la fenêtre active en plan (`bouton « Valider » e12`, `champ « Nom » = « DUPONT » e14`…) et ce qui a changé depuis
son dernier regard. Il agit sur une référence (`ecran cliquer e12`), et chaque geste qui change un état (`remplir`,
`cocher`, `choisir`, `regler`) est **relu** avant d'être déclaré fait.

Ce que l'humain garde :

- **le cadre orange** autour de l'écran, avec le nom de l'agent, tant qu'un agent tient l'écran ;
- **la souris et le clavier de l'utilisateur arrêtent tout** : le cadre passe au rouge, toute action est refusée
  (code 3) jusqu'à ce que l'utilisateur dise de reprendre (`ecran reprendre`, à sa demande seulement) ;
- **ses fenêtres sont en lecture seule** : l'agent n'agit que dans ce qu'il a ouvert lui-même (`ecran lancer`) ; une
  fenêtre de l'utilisateur ne se pilote qu'avec `--dans "Titre"`, quand l'utilisateur l'a demandé pour cette fenêtre-là.

## Installation

1. Télécharge `ecran.exe` depuis la page **Releases** du dépôt (aucune dépendance : rien d'autre à installer), ou
   compile-le : `cd v3/windows && cargo build --release` (Rust stable, cible `x86_64-pc-windows-msvc`) →
   `target\release\ecran.exe`.
2. Range-le où il restera (par exemple `%LOCALAPPDATA%\Programs\ecran\`) et ajoute ce dossier au `PATH`.
3. Dans la session de l'utilisateur (pas par SSH) :

   ```bat
   ecran installer
   ```

   Rien n'est copié : la commande inscrit `"<chemin de ecran.exe>" service --detache` à l'ouverture de session
   (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, valeur `PiloteEcran`), démarre le service tout de suite, sans
   fenêtre, et attend qu'il réponde. Si tu déplaces `ecran.exe`, relance `ecran installer`.
4. `ecran etat` dit que le service répond. Pour tout retirer : `ecran desinstaller` (retire la valeur et arrête le
   service en marche).

Sans installation, pour un essai : `ecran service` dans une console de la session ouverte (Ctrl+C pour l'arrêter).

## Trois gestes

```bat
set PILOTE_AGENT=claude             :: ton nom (PowerShell : $env:PILOTE_AGENT = "claude")
ecran prendre                       :: 1. réserver l'écran — le cadre orange s'affiche
ecran regard [--fenetre MOTIF]      :: 2. LIRE l'écran : une page de texte, des références eN
ecran <verbe> <cible> [valeur]      :: 3. AGIR ; la réponse dit ✓ fait et relu, ou ✗ et quoi faire
ecran stop                          :: finir : libère l'écran, retire le cadre (obligatoire)
```

Sans `PILOTE_AGENT`, l'agent s'appelle `claude` sous Claude Code, sinon `inconnu`. Une action, puis sa réponse ; s'il
te faut l'écran d'après, `ecran regard`. Jamais trois gestes à l'aveugle.

**La cible** d'un verbe, par ordre de préférence :

- `eN` — une référence lue dans `ecran regard` (stable tant que l'objet vit ; inconnue = relis l'écran) ;
- `@"libellé"` — un texte visible : cherché dans les données, puis sur l'image (`--n K` pour la K-ième occurrence) ;
- `X Y` — un point de l'écran en pixels physiques, en dernier recours.

En PowerShell, écris la cible texte entre apostrophes : `ecran cliquer '@Valider'`, `ecran remplir '@Nom' "DUPONT"`
(`@"…"` y ouvre une chaîne multiligne). Dans `cmd.exe` et par SSH, `@"Valider"` passe tel quel.

## Les verbes

| Pour | Commande |
|---|---|
| cliquer, survoler | `ecran cliquer e12` · `cliquer @"Valider"` · `--double` `--triple` `--droit` `--milieu` `--avec ctrl` · `ecran survoler e12` |
| écrire dans un champ, relu | `ecran remplir e14 "DUPONT" [--tab\|--entree]` · `--ajouter` · `ecran vider e14` |
| un secret | `type secret.txt \| ecran remplir e15 --stdin --secret` — jamais en argument |
| cases, listes, curseurs | `ecran cocher e20` · `decocher` · `ecran choisir e25 "Belgique"` · `ecran regler e30 7` |
| taper là où est le focus | `ecran taper "texte"` · `ecran touche ctrl+s Return` · texte long : `ecran taper --stdin --coller` |
| défiler, glisser, montrer | `ecran defiler bas 5 [--a e40]` · `ecran glisser e50 e51` · `ecran montrer e60` (hors vue) |
| lire, attendre | `ecran lire e70` (texte complet) · `ecran attendre --texte "Enregistré" --max 20` · `ecran champs` |
| fenêtres, applis | `ecran fenetres` · `ecran fenetre "Titre"` · `ecran lancer notepad` |
| repli par l'image | `ecran voir [--fenetre-active \| --zone X Y L H] [--sans-ocr]` · `ecran texte` · `ecran chercher "…"` |
| presse-papiers | `ecran copier` · `ecran coller` · `ecran presse-papiers [--vider]` |
| savoir | `ecran etat` · `ecran journal [N]` · `ecran aide [COMMANDE]` · `ecran --version` |
| le service | `ecran installer` · `ecran desinstaller` · `ecran service` |

Sur tout verbe d'action : `--dans "Titre"` (la fenêtre où le geste doit tomber), `--verifier "texte attendu"`
(code 2 s'il n'apparaît pas), `--delai S` (15 s par défaut, 120 au plus), `--json` (la réponse en JSON) ; `--lent`
pour un trajet de souris progressif (environ 2 s). Les noms de touches sont ceux de xdotool : `Return`, `Tab`,
`Escape`, `BackSpace`, `Delete`, `F1`…`F24`, `ctrl+a`, `alt+F4`, `super`… Un nom inconnu est refusé avant tout envoi.

## Lire la réponse

```
✓ cliqué « Valider » (e12) — chemin : uia (invoke) — vérifié : « clics=0 » → « clics=1 »
✗ « Envoyer » introuvable — chemin : uia : 0 correspondance · texte lu : 0
  → relis l'écran (`ecran regard`) : le libellé exact, ou un eN
```

- `✓` fait (code 0). `— vérifié` : l'effet a été relu ; `— non vérifié` : envoyé, relis toi-même.
- `✗` pas fait : la ligne `→` dit la suite. Code 1 : usage ou garde-fou · code 2 : introuvable, non conforme, délai.
- `⛔` arrêt : code 3 = STOP de l'utilisateur · code 4 = un autre agent tient l'écran (attends ; tu peux lire).
- `⚠ peut-être parti` : on ne sait pas si le geste est arrivé. **Relis l'écran, ne rejoue jamais.**

Un succès sort sur la sortie standard, un échec sur la sortie d'erreur ; le code de sortie est toujours celui du
tableau ci-dessus (0 à 4).

## Les règles

1. **Un seul pilote** : `prendre` au début, `stop` à la fin. Écran pris par un autre agent : attends, ou préviens
   l'utilisateur. Une réservation inactive plus de 30 minutes expire.
2. **Si l'utilisateur bouge la souris ou touche le clavier, tout s'arrête** (cadre rouge, code 3). Arrête-toi et
   parle-lui ; `ecran reprendre` seulement quand il te dit de continuer. `ecran stop` ne lève jamais un arrêt.
3. **Ses fenêtres ne se touchent pas** : lecture seule — ni `fenetre`, ni clic, ni frappe — sauf `--dans "Titre"` à sa
   demande explicite pour cette fenêtre-là. Ce que TU lances (`ecran lancer`) est à toi.
4. **Rien d'irréversible sans son accord** : envoi, paiement, suppression, formulaire validé.
5. **Aucun secret en argument** : `--stdin --secret` ; il n'est jamais affiché, ni journalisé, ni relu en clair
   (vérifié par sa longueur seulement).
6. Une fenêtre réduite ne reçoit aucun geste : `ecran fenetre "Titre"` d'abord.

## Par SSH

```bash
ssh poste ecran regard
ssh poste ecran cliquer e12
```

Une session SSH n'a pas de bureau : la commande y parle au **service de la session ouverte** de l'utilisateur, par
`127.0.0.1`. Il faut le même compte Windows que cette session : le jeton est lu dans
`%LOCALAPPDATA%\pilote-ecran\jeton` (ou dans la variable `ECRAN_JETON`). `ecran installer` lancé par SSH inscrit le
service sans le démarrer : il démarrera à la prochaine ouverture de session. Le service, lui, refuse de tourner dans
une session sans bureau.

## Sécurité

- **Rien n'écoute sur le réseau** : le service se lie à `127.0.0.1` seulement (port 8793, `PILOTE_REGARD_PORT` pour
  un autre). Pour piloter à distance, on passe par SSH, jamais par un port ouvert.
- **Jeton** : 64 caractères aléatoires créés par le service au premier démarrage dans
  `%LOCALAPPDATA%\pilote-ecran\jeton` ; toute route sauf `/sante` l'exige (en-tête `X-Ecran-Jeton`), comparé à temps
  constant. La commande ne l'affiche jamais.
- **Aucune page web ne pilote le poste** : une requête qui porte un en-tête `Origin` est refusée, même avec le jeton.
- **Fenêtres de l'utilisateur en lecture seule** sans `--dans "Titre"` (règle 3).
- **Journal sans valeur** : `ecran journal` dit qui a fait quoi, où et avec quel résultat, jamais le texte tapé ni un
  secret (seulement sa longueur).
- Dossier d'état : `%LOCALAPPDATA%\pilote-ecran` (`PILOTE_ETAT` pour un autre) — jeton, `service.json`, réservation,
  STOP, journal, dernière capture.

## Limites connues

- **Appli muette** (jeu, vidéo, certaines vieilles applis) : UI Automation n'y voit rien. `@"libellé"` descend alors
  seul vers le texte lu sur l'image (OCR intégré à Windows : il faut une langue d'OCR installée, sinon `voir --sans-ocr`
  donne seulement la capture) ; `ecran voir` pour regarder.
- **Fenêtres d'un processus administrateur** : Windows interdit à un processus ordinaire de les lire en détail et de
  leur envoyer des entrées (UIPI). Lance alors le service en administrateur, en connaissance de cause.
- **Logiciel de prise en main à distance** : ses entrées sont injectées comme celles de l'agent ; la vigie ne les
  reconnaît pas comme humaines et ne s'arrête donc pas quand quelqu'un bouge la souris à distance.
- Coordonnées en pixels **physiques** (le service est « Per-Monitor DPI aware ») : à 150 %, un point de l'écran
  n'est pas un point logique de l'appli.
- `fenetre --deplacer`, le navigateur piloté par DevTools et les zones « barre / dock » de la version Linux ne sont
  pas portés.

## Construire et tester

```bat
cd v3\windows
cargo build --release
cargo test
powershell -NoProfile -ExecutionPolicy Bypass -File tests\e2e.ps1 -Exe target\release\ecran.exe -Sortie resultats\e2e.txt
```

`tests\e2e.ps1` démarre un service d'essai (port 8893, dossier d'état temporaire : le service du poste n'est pas
touché), ouvre le banc `tests\banc.ps1` (une fenêtre WinForms « Banc ecran »), enchaîne les gestes et les garde-fous,
et écrit une ligne `OK|ECHEC|AVERT  étape  code=N  sortie` par étape ; son code de sortie est le nombre d'ECHEC.
L'intégration continue (`ci/ecran-windows.yml`) le joue à chaque envoi sur `windows-latest` et publie les résultats
sur la branche `ci-resultats` (`windows/dernier.txt`).

## Licence

MIT.
