# pilote-ecran

**Computer use, en local, pour un agent IA sur un bureau Linux (X11) ou Windows.** `ecran` donne à un agent (Claude
Code, Codex, un agent local…) le contrôle du bureau, avec des garde-fous pensés pour un poste réellement utilisé par un
humain : l'écran lu en données (accessibilité, DevTools), l'image et l'OCR en repli, des gestes relus avant d'être
annoncés faits, un cadre orange tant qu'un agent pilote, et l'humain qui reprend la main d'un geste de souris.

*Local computer-use for AI agents on a Linux (X11) or Windows desktop: the screen read as text with stable references,
image and OCR as a fallback, verified gestures, and a human safeguard. The current version is `v3/` (Rust); the Python
tool at the root is the previous version. Documentation is in French.*

Le pilote d'écran de la série vidéo « Des IA dans la maison » (YouTube : https://youtu.be/FKNa3MhNZEs).

## La version actuelle : `v3/` (Rust)

| Système | Comment l'obtenir | Mode d'emploi |
|---|---|---|
| **Linux** (X11 ; Ubuntu 24.04, GNOME sur Xorg) | à compiler : `cd v3 && cargo build --release` (Rust stable et `build-essential`) | [`v3/README.md`](v3/README.md) : prérequis, installation, réglages |
| **Windows 10/11** | à télécharger : `ecran.exe`, release [`ecran-windows-v0.2.0`](../../releases/tag/ecran-windows-v0.2.0) | [`v3/windows/README.md`](v3/windows/README.md) |

Ce que fait la v3, sur les deux systèmes :

- `ecran regard` : l'écran en une page de texte avec des références `eN` (AT-SPI sous Linux, UI Automation sous
  Windows, DevTools pour Chrome) ; l'image et le texte lu dessus quand une fenêtre ne dit rien ;
- des verbes (`cliquer`, `remplir`, `cocher`, `choisir`, `regler`, `taper`, `touche`…) dont l'effet est relu avant
  d'être annoncé ; une réponse qui dit par quel chemin le geste est passé ;
- un Chrome visible piloté par DevTools (`ecran navigateur`), et `ecran api` : un site sans API, capturé une fois puis
  rejoué depuis sa propre page (ses cookies, sa session ; aucun identifiant ne sort du navigateur) ;
- les garde-fous : un seul agent à la fois (`ecran prendre` … `ecran stop`), un cadre orange qui le dit, un STOP au
  premier geste de souris de l'humain, ses fenêtres en lecture seule, aucun CAPTCHA résolu, tout en local
  (127.0.0.1 et un jeton).

Sous Linux s'y ajoute la veille : l'écran transcrit en événements (fenêtres, focus, texte modifié, alertes, processus),
sans image.

## L'ancienne version : l'outil Python, à la racine

L'outil d'origine, en Python (`ecran`, `ecran.py`, `veille.py`, `cadre.py`, `regard/`, `flux/`…), reste à la racine du
dépôt. Il n'évolue plus : la v3 le remplace, verbe pour verbe.

```bash
sudo apt install python3-gi gir1.2-atspi-2.0 xdotool python3-pil tesseract-ocr tesseract-ocr-fra
git clone <ce dépôt> ~/pilote-ecran
ln -s ~/pilote-ecran/ecran ~/.local/bin/ecran          # python3 SYSTÈME (gi, PIL)
ecran aide
```

La couche Vulkan facultative (`flux/`) se construit avec `flux/construire.sh` après
`git clone --depth 1 https://github.com/KhronosGroup/Vulkan-Headers.git flux/Vulkan-Headers`. Les tests :
`/usr/bin/python3 -m unittest discover tests` (ceux qui dépendent de captures non publiées sont à ignorer).

## Licence

MIT (fichier `LICENSE`).
