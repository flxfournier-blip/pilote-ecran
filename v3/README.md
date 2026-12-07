# pilote-écran v3 — Linux (X11)

`ecran` donne à un agent IA (Claude Code, Codex, un agent local…) l'écran d'un bureau Linux **en données** : une page
de texte avec des références `eN`, lue dans l'arbre d'accessibilité (AT-SPI) et, pour Chrome, par DevTools ; l'image
et l'OCR ne servent qu'en repli. Chaque geste est **relu** avant d'être annoncé fait. Les garde-fous sont pensés pour
un poste où travaille aussi un humain : un cadre orange tant qu'un agent pilote, la souris de l'humain arrête tout, un
seul agent à la fois, ses fenêtres en lecture seule, rien d'irréversible sans lui, aucun CAPTCHA résolu. Tout reste
sur le poste : le service écoute sur `127.0.0.1:8793`, derrière un jeton.

*Local computer-use for AI agents on a Linux X11 desktop: the screen read as text with stable references (AT-SPI,
DevTools), image and OCR only as a fallback, every gesture verified, and a human safeguard (orange frame, any human
mouse move stops the agent, one agent at a time, the user's windows read-only). Documentation is in French.*

C'est la version actuelle de pilote-écran ; l'outil Python à la racine du dépôt en est l'ancienne version. Le portage
Windows (`ecran.exe`) est dans [`windows/`](windows/README.md).

## Ce que contient ce dossier

| Dossier | Rôle |
|---|---|
| `cli/` | `ecran`, la commande que lit l'agent (légère : elle démarre en moins de 20 ms) |
| `service/` | `ecran-service` : l'écran en données vivantes, le moteur d'actions, la veille (l'écran en événements), le cadre et la vigie |
| `commun/` | les types partagés par la commande et le service, et par le portage Windows |
| `systemd/` | l'unité utilisateur du service, son alerte de chute, la minuterie des surveillances d'`ecran api` |
| `windows/` | le portage Windows 10/11 (espace de travail à part) |

`NOTICE.md` dit d'où viennent le code et les idées reprises.

## Compiler

Il faut Rust stable (`rustup`) et un éditeur de liens C (`sudo apt install build-essential`). Aucune bibliothèque de
développement : X11, D-Bus et evdev sont parlés en Rust.

```bash
cd v3
cargo build --release      # target/release/ecran-service et target/release/ecran
cargo test                 # les essais (facultatif ; ceux qui relisent une documentation non publiée sont ignorés)
```

## Installer (Ubuntu 24.04, GNOME sur X11)

Le poste tourne sous **X11** (GNOME sur Xorg ; Wayland n'est pas pris en charge), avec le bus d'accessibilité, actif
sous GNOME. À l'exécution, le service se sert de :

- `tesseract` (avec le français) pour lire le texte sur l'image ;
- `curl` pour les notifications ntfy ;
- Google Chrome ou Chromium pour `ecran navigateur` (un Chrome visible, piloté par DevTools sur 127.0.0.1) ;
- s'ils sont là, `pactl` et `nvidia-smi` (la veille note le son et la carte graphique).

La vigie lit la souris et le clavier PHYSIQUES (evdev, sans capture exclusive) : ton compte doit être dans le groupe
`input`. Sans lui, seul le pointeur X est surveillé.

```bash
sudo apt install tesseract-ocr tesseract-ocr-fra curl
sudo usermod -aG input "$USER"            # puis rouvre la session
D=~/.local/lib/pilote-ecran/courant
mkdir -p "$D" ~/.local/bin ~/.config/systemd/user
install -m 755 target/release/ecran-service target/release/ecran systemd/alerte-chute.sh "$D"/
ln -sfn "$D/ecran" ~/.local/bin/ecran
cp systemd/pilote-ecran.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now pilote-ecran
ecran etat
```

Si l'ancienne version tourne (services `pilote-ecran-regard` et `pilote-ecran-veille`), arrête-la d'abord :
`systemctl --user disable --now pilote-ecran-regard pilote-ecran-veille`.

Les surveillances d'`ecran api` (un tour toutes les 15 minutes, notifications sans valeur), si tu t'en sers :

```bash
cp systemd/pilote-ecran-surveillances.service systemd/pilote-ecran-surveillances.timer ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now pilote-ecran-surveillances.timer
```

## Trois gestes

```bash
export PILOTE_AGENT=claude          # le nom de l'agent ; sans lui : déduit de son client, sinon « inconnu »
ecran prendre                       # 1. réserver l'écran : le cadre orange s'affiche
ecran regard [--fenetre MOTIF]      # 2. LIRE l'écran : une page de texte (pas d'image), des références eN
ecran <verbe> <cible> [valeur]      # 3. AGIR : la réponse dit ✓ fait et relu, ou ✗ et quoi faire
ecran stop                          # finir : libère l'écran, retire le cadre
```

Une action, puis on lit sa réponse ; `ecran regard` avant d'enchaîner. La **cible** d'un verbe : `eN` (une référence
lue dans `ecran regard`), `@"libellé"` (un texte visible, cherché dans les données puis sur l'image), ou `X Y` (un
point de l'écran, en dernier recours).

| Pour | Commande |
|---|---|
| cliquer, survoler | `ecran cliquer e12` · `cliquer @"Valider"` · `--double` `--droit` `--avec ctrl` · `ecran survoler e12` |
| écrire dans un champ, relu | `ecran remplir e14 "DUPONT" [--tab\|--entree]` · `ecran vider e14` |
| un secret | `tr -d '\n' < fichier \| ecran remplir e15 --stdin --secret` — jamais en argument |
| cases, listes, curseurs | `ecran cocher e20` · `decocher` · `ecran choisir e25 "France"` · `ecran regler e30 85` |
| taper là où est le focus | `ecran taper "texte"` · `ecran touche ctrl+s Return` · texte long : `ecran taper --stdin --coller` |
| défiler, glisser, montrer | `ecran defiler bas 5 [--a e40]` · `ecran glisser e50 e51` · `ecran montrer e60` |
| lire, attendre | `ecran lire e70` · `ecran attendre --texte "Reçu" --max 20` · `ecran selection` |
| fenêtres, applis | `ecran fenetres` · `ecran fenetre "Titre"` · `ecran lancer gnome-calculator` |
| le web | `ecran navigateur ouvrir URL` · `ecran aller URL` · `ecran onglets` · `ecran onglet 2` · `retour` · `recharger` |
| fichiers du web | `ecran envoyer @"Pièce jointe" /chemin/f.pdf` · `ecran telecharger e7 --vers DOSSIER` · `ecran dialogue accepter` |
| presse-papiers | `ecran copier` · `ecran coller` · `ecran presse-papiers [--vider]` |
| un site sans API | `ecran api capturer NOM` · `ecran api garder NOM ID N` · `ecran api relancer NOM` (`ecran aide api`) |
| savoir | `ecran etat` · `ecran journal` · `ecran veille 30` · `ecran aide COMMANDE` |

Sur tout verbe d'action : `--dans "Titre"`, `--verifier "texte attendu"`, `--delai S`, `--json`.

**Lire la réponse** : `✓` fait (code 0 ; « vérifié » : l'effet a été relu) · `✗` pas fait (la ligne `→` dit la
suite ; code 1 usage ou garde-fou, code 2 introuvable, sans effet ou délai) · `⛔` arrêt (code 3 : STOP de l'humain ;
code 4 : l'écran est réservé par un autre agent) · `⚠ peut-être parti` : relire l'écran, ne jamais rejouer.

## Les garde-fous

1. **Un seul pilote** : `ecran prendre` … `ecran stop` ; les autres agents peuvent lire (`regard`, `etat`, `veille`).
2. **Le cadre orange** autour de l'écran dit qu'un agent pilote, et lequel ; sans cadre, aucune action ne part.
3. **Si l'humain bouge la souris, tout s'arrête** (et son clavier, pendant une frappe d'agent) : cadre rouge, code 3 ;
   seul `ecran reprendre` lève l'arrêt, à sa demande.
4. **Ses fenêtres sont en lecture seule** (éditeur, messagerie, terminal, tout navigateur qu'il a ouvert lui-même),
   sauf `--dans "Titre"` à sa demande explicite. Ce que l'agent lance (`ecran lancer`, `ecran navigateur ouvrir`) est
   à lui et s'ouvre sur un bureau virtuel à part ; `ecran stop` ramène l'humain sur le sien.
5. **Un CAPTCHA ne se résout pas** : `ecran captcha X Y L H` l'envoie à l'humain (ntfy), qui répond lui-même.
6. **Aucun secret en argument** : `--stdin --secret` ; aucun texte tapé n'est écrit au journal.
7. Quand rien n'a marché, l'humain reçoit une notification avec la capture, sauf pour une fenêtre dont la capture ne
   doit pas sortir du poste (`ECRAN_NTFY_SANS_CAPTURE`).

## Réglages

Ceux du **service** se posent dans son unité (`systemctl --user edit pilote-ecran`, lignes `Environment=`) :

| Quoi | Comment |
|---|---|
| Notifications (STOP, échec, CAPTCHA, chute du service) | le sujet ntfy dans `~/.config/pilote-ecran/ntfy_topic` (lettres, chiffres, `-`, `_`) ; `ECRAN_NTFY=0` les coupe |
| Fenêtres dont la capture ne sort pas du poste | `ECRAN_NTFY_SANS_CAPTURE` : motifs de titre, à virgules |
| Sites jamais capturés ni rejoués par `ecran api` (données de santé de tiers) | `ECRAN_API_SITES_SANTE`, qui AJOUTE des sites à la liste par défaut |
| Le modèle de vision local (`ecran decrire`, dernier repli) | `REGARD_QWEN_URL` (défaut `http://127.0.0.1:8000`, un serveur compatible OpenAI comme vLLM) et `REGARD_QWEN_MODELE` (défaut `modele-local`) |

Ceux de la **commande** se posent dans l'environnement de la session (et dans l'unité des surveillances) :

| Quoi | Comment |
|---|---|
| Sites dont les valeurs ne vont jamais à un agent en ligne | `ECRAN_API_SITES_PERSONNELS` |
| Sites à une seule tentative, jamais d'automatique (banques, portails où un compte se bloque) | `ECRAN_API_SITES_MANUELS` |
| Où `--vers` peut écrire hors du dossier personnel | `ECRAN_API_DOSSIERS` (liste à `:`) |
| Les écritures d'`ecran api` (`ecran api proposer`) | une file d'approbation externe, non fournie : `~/.local/bin/approbation`, ou `ECRAN_APPROBATION` |

Les listes de sites AJOUTENT aux listes par défaut, elles n'en retirent rien ; dans ces listes, les banques, la
mutuelle et les allocations sont des exemples fictifs en `.example`, à compléter par les tiens.

## Licence

MIT (fichier `LICENSE` à la racine du dépôt). Les dépendances sont des crates de crates.io sous licences permissives
(`NOTICE.md`).
