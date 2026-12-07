#!/bin/sh
# alerte-chute.sh — appelé par pilote-ecran.service (ExecStopPost) : quand le service TOMBE, l'utilisateur est prévenu sur son
# téléphone (ntfy), pendant que systemd le relance. Installé avec l'unité (v3/README.md).
#
#   - un arrêt demandé (SERVICE_RESULT=success, posé par systemd) ne prévient pas ;
#   - au plus une alerte par demi-heure (témoin daté dans le dossier d'exécution de l'utilisateur) : une série de
#     chutes ne fait pas une série de notifications ;
#   - le sujet ntfy est lu dans ~/.config/pilote-ecran/ntfy_topic et passé à curl par son entrée standard (option -K -) : il
#     n'apparaît ni dans ce fichier, ni dans la ligne de commande d'un processus, ni dans le journal ;
#   - ALERTE_ESSAI=fichier : rien n'est envoyé, l'alerte est écrite dans ce fichier (essais).
#
# Ne rend jamais d'erreur : une alerte qui échoue ne doit pas gêner le redémarrage du service.
resultat="${SERVICE_RESULT:-inconnu}"
[ "$resultat" = success ] && exit 0
temoin="${XDG_RUNTIME_DIR:-/tmp}/pilote-ecran-alerte"
[ -n "$(find "$temoin" -mmin -30 2>/dev/null)" ] && exit 0
: > "$temoin" 2>/dev/null
message="Le service pilote-ecran est tombe ($resultat) : systemd le relance. journalctl --user -u pilote-ecran"
if [ -n "${ALERTE_ESSAI:-}" ]; then
  printf '%s\n' "$message" >> "$ALERTE_ESSAI"
  exit 0
fi
sujet="$(cat "$HOME/.config/pilote-ecran/ntfy_topic" 2>/dev/null)"
[ -n "$sujet" ] || exit 0
printf 'url = "https://ntfy.sh/%s"\n' "$sujet" | curl -s -m 8 -o /dev/null -K - \
  -H "Title: pilote-ecran" -H "Priority: high" -H "Tags: rotating_light" -d "$message"
exit 0
