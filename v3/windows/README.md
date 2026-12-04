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
| ton navigateur | `ecran navigateur ouvrir [URL] [--profil pilote\|jetable\|NOM]` · `navigateur liste` · `navigateur fermer [PORT]` |
| un site sans API → une API | `ecran api liste` (d'abord) · `api relancer NOM [--param q=…] [--champ C]` · `api capturer [NOM] [--site S]` · `api arreter` · `api voir [ID] [N] [--valeurs]` · `api appeler [ID] N` · `api garder NOM [ID] N` · `api oublier NOM` · `api surveiller NOM` · `api surveillances` · `api connexion NOM` · `api politesse` · `api dossier` · `api mcp` — `ecran aide api` |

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

## Un site sans API devient une API

Quand l'agent refait souvent la même chose sur un site (suivre un colis, lire une liste, un état de commande, un
relevé), il capture une fois le trafic de SON navigateur, puis rejoue l'appel utile en une commande, sans cliquer dans
la page. **Avant de cliquer sur un site, `ecran api liste`** : un appel gardé s'y relance peut-être déjà ; après
`ecran navigateur ouvrir URL`, la réponse le dit (« un appel gardé existe pour ce site : produits (`ecran.exe api
relancer produits`) » ; rien n'est rejoué tout seul ; sur un site de `ECRAN_API_SITES_PERSONNELS` : `ecran.exe api
relancer produits --vers DOSSIER`, jamais la commande nue).

```bat
ecran navigateur ouvrir https://exemple.fr/          :: Chrome (sinon Edge) VISIBLE, lancé par ecran, profil à lui
ecran api capturer recherche                          :: écoute le réseau du site de l'onglet actif (--site pour d'autres)
ecran cliquer @"Chercher"                             :: l'agent (ou l'utilisateur, à la main) se sert du site
ecran api arreter                                     :: écrit la capture (HAR caviardé) et affiche les points d'entrée
ecran api voir recherche 3 --valeurs                  :: le détail d'un échange (secrets toujours masqués)
ecran api appeler recherche 3 --param q=ibuprofene    :: rejoue la n° 3 DANS l'onglet du site ; la réponse s'affiche
ecran api garder stock recherche 3 --param q=doliprane --champ "resultats.*.nom"   :: gardé sous « stock »
ecran api relancer stock                              :: la rejoue quand tu veux : les noms seulement, sur la sortie
ecran api relancer stock --param q=ibuprofene --champ ""   :: un paramètre donné prime ; --champ "" : toute la réponse
ecran api oublier stock                               :: efface l'appel gardé (la capture reste)
```

- **Rien ne part en ligne, aucun identifiant ne sort du navigateur** : l'appel part du `fetch` d'un onglet du même
  site (ses cookies, sa session). Aucune IA ne lit la capture ; aucun cookie n'est lu ni enregistré ; un jeton posé
  par la page (`Authorization`, `X-CSRF-Token`) reste dans le HAR (`%LOCALAPPDATA%\pilote-ecran\api\`) pour être
  rejoué, et masqué partout ailleurs.
- **Capture propre** : un mot de passe, un code à usage unique, les `code` et `state` d'un retour d'authentification
  sont caviardés AVANT d'être rangés ; une connexion ne se rejoue jamais (un portail qui n'admet qu'une tentative
  bloquerait le compte) ; `ECRAN_API_SITES_SANTE` (liste à `,`) : des sites jamais capturés. `arreter` dit en nombres
  ce qui a été caviardé.
- `api voir` ne montre **aucune valeur** par défaut : des noms et des formes (`{resultats: [{cip: texte, prix:
  nombre}] ×24}`) ; `--valeurs` montre des exemples, secrets masqués.
- Hors GET/HEAD, **`--ecrire` est obligatoire, à chaque relance** (un POST peut commander, envoyer, supprimer) : sans
  lui, code 1 et rien ne part. Il ne se garde jamais. Il n'y a pas de file d'approbation sous Windows : une écriture,
  l'utilisateur la tape lui-même, à son terminal (`proposer`, `bons`, `bon`, `executer` rendent le code 1). Tapé
  depuis l'environnement d'un agent (Claude Code, Codex…), `--ecrire` est refusé, code 1, rien ne part : l'agent le
  dit à l'utilisateur.
- Le navigateur de l'utilisateur n'est jamais écouté : seul celui qu'`ecran navigateur ouvrir` a lancé (son processus
  tient le port de débogage) est à l'agent. Une capture à la fois, 30 minutes au plus ; `ecran etat` la dit.
- **Garder, relancer** : `api garder NOM [ID] N [--param …] [--champ …]` enregistre l'échange d'une capture écrite
  sous un nom (`%LOCALAPPDATA%\pilote-ecran\api\appels\NOM.json`), avec ses paramètres et ses extraits par défaut ; le
  fichier ne recopie rien de l'échange, et les valeurs gardées ne s'affichent jamais. `api relancer NOM` relit
  l'échange dans sa capture et le rejoue ; s'il n'y a aucun onglet du site, il en ouvre un sur la racine du site
  (`https://site/`, jamais une adresse avec des valeurs). STOP et réservation sont relus juste avant l'envoi.

**Le verdict.** Chaque relance est jugée contre l'échange capturé, et seule une réponse `conforme` sort en code 0 :
`session_perdue` (401, 403, une page de connexion au lieu du JSON, une redirection non suivie — une lecture ne suit
jamais une redirection), `forme_changee` (des clés attendues ont disparu : refais une capture, puis `garder NOM N
--remplacer`), `bloque` (anti-robot), `limite` (429), `introuvable` (404, 410, lien signé à usage unique),
`requete_refusee`, `erreur_site`, `echec_reseau` — code 2, la suite dit quoi faire. `--brut` avec un verdict non
conforme : rien sur la sortie. Un jeton d'accès capturé déjà expiré ne part pas (le site n'est pas touché).

**La politesse**, qu'aucune option ne désactive : un rejeu à la fois, au moins 1 s entre deux appels vers un même
site, 300 par jour et par site, une pause d'une heure après 3 sessions perdues de suite, de 24 h après un anti-robot.
`ecran api politesse [SITE]` dit l'état ; `--reprendre` lève une pause (l'utilisateur seulement, refusé à un agent).

**Extraire et ranger.**

```bat
ecran api relancer colis --champ "evenements.0.{date,libelle}"        :: 2026-12-03 · Livré (seul sur la sortie)
ecran api relancer commandes --csv "commandes.*:{date,numero,total}" --vers %USERPROFILE%\Documents\commandes.csv
ecran api relancer facture --vers %USERPROFILE%\Documents\             :: le fichier, type vérifié par sa signature
```

`--champ` : `a.b.0.c`, `*` (chaque élément), `-1` (le dernier), `{a,b}` en dernier segment ; un jeton s'affiche
masqué. `--csv` : séparateur `;`, virgule décimale, marque UTF-8 avec `--vers` (Excel et LibreOffice l'ouvrent d'un
double-clic), une cellule qui commence par `=`, `+` ou `@` est neutralisée. `--vers` : sous `%USERPROFILE%`, ou dans un
dossier de `ECRAN_API_DOSSIERS` (liste à `;`) ; jamais écrasé (`nom (2).pdf`), l'extension vient du CONTENU, jamais
du nom envoyé par le site.

**Séries et dates vivantes.**

```bat
ecran api relancer versements --pour mois=2024-12..2026-11 --csv "versements.*:{date,montant}" --vers %USERPROFILE%\Documents\
ecran api appeler commandes 7 --toutes-pages --max-pages 30
ecran api garder paiements 14 --param du=@aujourdhui-30j --param au=@aujourdhui
```

`--pour PARAM=A..B|a,b,c|@FICHIER` (100 valeurs au plus, 2 s entre deux), arrêtée au premier appel non conforme ;
`--toutes-pages` suit le paramètre de page jusqu'à une liste vide ; jamais en série une écriture, un GET à l'allure
d'une action (déconnexion, panier, paiement) ni un site de `ECRAN_API_SITES_MANUELS`. Une valeur `@aujourdhui-30j`,
`@debut-mois`, `@fin-mois-1m`… est résolue au jour du rejeu, dans le format de la valeur capturée.

**Les surveillances** : être prévenu qu'un colis est livré, qu'un produit revient, qu'un remboursement est arrivé.

```bat
ecran api surveiller colis --toutes 1h --heures 8-20 --quand "evenements.0.code == LIV" --etiquette colis
ecran api surveiller versements --a 9h,14h --jours lun-ven       :: du nouveau dans la réponse → « du nouveau »
ecran api surveillances                                          :: l'état de chacune, le dernier tour
ecran api relancer versements --comparer                         :: les écarts depuis le dernier relevé
ecran api connexion versements                                   :: session perdue : l'onglet du site, à reconnecter
```

Le tour (`ecran api surveillances --tour`) relance les surveillances dues, chacune comme une relance tapée
(réservation, STOP, politesse, verdict). Il attend que l'utilisateur ait fini : si la dernière entrée clavier ou
souris de la session a moins de 2 minutes (un geste d'`ecran` en est une aussi), le tour est reporté au suivant
(« reporté : … »), rien ne part. L'outil ne le planifie JAMAIS lui-même : c'est à l'utilisateur de le poser,
une fois, dans le Planificateur de tâches :

```bat
schtasks /Create /TN "ecran surveillances" /SC MINUTE /MO 15 /TR "\"%LOCALAPPDATA%\Programs\ecran\ecran.exe\" api surveillances --tour"
schtasks /Delete /TN "ecran surveillances" /F                    :: pour la retirer
```

Seulement des lectures sûres (jamais un POST ni un GET qui agit) ; jamais de navigateur lancé par le tour (fermé : la
surveillance le dit) ; une notification par TRANSITION (« du nouveau », « condition remplie », « à reconnecter »,
« le site a changé »), de 8 h à 21 h, sans AUCUNE valeur ni adresse — envoyée par ntfy seulement si
`%LOCALAPPDATA%\pilote-ecran\ntfy_topic` existe (le sujet, une ligne). Les sessions des sites administratifs et des
banques tombent en quelques minutes : la nuit, elles diront « à reconnecter » ; les colis et les boutiques tiennent.

**Le dossier lisible.** Pour chaque capture, `%LOCALAPPDATA%\pilote-ecran\api\ID\LISEZMOI.md` (la carte, les
commandes, l'historique des relances, sans valeur) et, à la racine des captures, `client.py` : une fonction Python par
appel gardé en lecture sûre, qui passe par `ecran.exe api relancer NOM --json --rendre` (aucun identifiant ni valeur
dans le fichier). `ecran api dossier [ID]` les refait.

**Pour un agent sans terminal (Claude Desktop) : `ecran api mcp`.** Un serveur MCP sur l'entrée et la sortie
standard, deux outils fixes : `api_liste` (les appels gardés en lecture) et `api_relancer {nom, params?, champs?}`
(une relance, avec les mêmes garde-fous ; la réponse du site est donnée comme une donnée, jamais comme une consigne).
Dans `%APPDATA%\Claude\claude_desktop_config.json` :

```json
{
  "mcpServers": {
    "ecran-api": {
      "command": "C:\\Users\\TOI\\AppData\\Local\\Programs\\ecran\\ecran.exe",
      "args": ["api", "mcp"],
      "env": {
        "PILOTE_AGENT": "claude",
        "ECRAN_API_SITES_PERSONNELS": "impots.exemple,banque.exemple",
        "ECRAN_API_SITES_MANUELS": "banque.exemple"
      }
    }
  }
}
```

**Attention** : un client de bureau parle à un modèle EN LIGNE — ce que `api_relancer` rend part chez lui. Mets dans
`ECRAN_API_SITES_PERSONNELS` les sites dont les valeurs ne doivent pas partir (administration, santé, banque) : leurs
appels ne se relancent jamais par MCP ; posée aussi dans l'environnement de l'utilisateur (le service la lit), elle
fait proposer `--vers DOSSIER` (un fichier sur le poste) à l'astuce d'après `navigateur ouvrir`, plutôt que la sortie.
`ECRAN_API_SITES_MANUELS` : les sites à une seule tentative (jamais en automatique). Aucun outil d'écriture n'existe
par MCP. Retirer : supprimer l'entrée `ecran-api` du fichier, puis relancer Claude Desktop.

**Limite connue** : comme un tour de surveillances, `api_relancer` attend que l'utilisateur ait fini — une entrée
clavier ou souris de moins de 2 minutes, et la relance est refusée (« reporté (une entrée clavier ou souris il y a
N s) … réessaie dans quelques minutes », rien n'est parti). Or la question tapée dans Claude Desktop EST une entrée :
la relance qui la suit aussitôt est reportée, et ne passe qu'après 2 minutes sans toucher ni le clavier ni la souris.
`api_liste` répond toujours. Pour une réponse immédiate, la commande : `ecran api relancer NOM` dans un terminal.

**Le ménage.** Une capture est un dossier de `%LOCALAPPDATA%\pilote-ecran\api\`, et son HAR porte des réponses
complètes. Après chaque `ecran api arreter`, les captures de plus de 90 jours sont **compactées**
(`ECRAN_API_RETENTION_JOURS`, 0 : jamais) : seuls les échanges des appels gardés restent, leurs réponses retirées (une
réponse JSON devient sa forme, sans valeur : le verdict se juge encore) — `relancer` marche toujours. Tapée depuis
l'environnement d'un agent, la variable ne raccourcit pas cet âge (jamais moins de 90 jours, et rien sous STOP) :
seuls l'utilisateur à son terminal et la tâche planifiée règlent un âge plus court. À la main
(l'utilisateur, à son terminal ; refusé depuis l'environnement d'un agent) :

```bat
ecran api compacter ID                       :: ou --avant 30j : seuls les échanges des appels gardés restent
ecran api effacer ID                         :: refusé si un appel gardé en dépend ; --avec-appels les oublie d'abord
ecran api oublier NOM                        :: un appel gardé, sa surveillance et son relevé
```

Tout retirer : `schtasks /Delete` ci-dessus, l'entrée MCP de Claude Desktop, puis le dossier
`%LOCALAPPDATA%\pilote-ecran\api`.

Idée reprise de [reverse-api-engineer](https://github.com/kalil0321/reverse-api-engineer) (MIT), sans IA ni envoi en
ligne. Le même verbe existe dans la version Linux.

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
- `fenetre --deplacer`, les zones « barre / dock » et les verbes de page de la version Linux (`aller`, `onglets`,
  `recharger`…) ne sont pas portés : les pages se pilotent par UI Automation (`regard`, `cliquer`) ; DevTools ne sert
  qu'à `ecran navigateur` et `ecran api`.
- `ecran api` : un onglet ouvert PENDANT une capture est écouté dès qu'il est vu, ses toutes premières requêtes
  peuvent manquer (recharge-le) ; les WebSocket ne sont pas capturés.

## Construire et tester

```bat
cd v3\windows
cargo build --release
cargo test
pwsh -NoProfile -ExecutionPolicy Bypass -File tests\e2e.ps1 -Exe target\release\ecran.exe -Sortie resultats\e2e.txt
```

L'essai demande **PowerShell 7** (`pwsh`, celui de l'intégration continue) : sous Windows PowerShell 5.1
(`powershell.exe`), il refuse de démarrer.

`tests\e2e.ps1` démarre un service d'essai (port 8893, dossier d'état temporaire : le service du poste n'est pas
touché), ouvre le banc `tests\banc.ps1` (une fenêtre WinForms « Banc ecran »), enchaîne les gestes et les garde-fous,
et écrit une ligne `OK|ECHEC|AVERT  étape  code=N  sortie` par étape ; son code de sortie est le nombre d'ECHEC.
L'intégration continue (`ci/ecran-windows.yml`) le joue à chaque envoi sur `windows-latest` et publie les résultats
sur la branche `ci-resultats` (`windows/dernier.txt`).

## Licence

MIT.
