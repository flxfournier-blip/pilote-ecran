#!/usr/bin/python3
"""Une fausse boutique LOCALE pour l'essai `ecran api` du portage Windows (`tests/e2e.ps1`).

Copie de `tests/banc/outils/serveur_api.py` (le banc Linux de la v3), qui n'est pas publiée avec `v3/windows` ; en
plus, `/?auto=1` fait interroger le site par la page toute seule (recherche « doliprane » et panier, quantité 1,
toutes les 1,5 s) : l'essai n'a besoin ni du clavier ni d'UI Automation pour que la capture voie du trafic.

Outil de TEST (jamais utilisé par le produit). Écoute sur 127.0.0.1 seulement, sur un port libre choisi par le
système, et tient un JOURNAL de ce qu'elle a reçu : c'est le témoin indépendant des scénarios (ce que le navigateur a
VRAIMENT envoyé : paramètres, cookie de session présent ou non, jeton anti-CSRF présent ou non).

  serveur_api.py --journal J

Première ligne écrite sur la sortie : `PORT <n>`. Routes :
  /                 la page « Boutique du banc » : pose le cookie de session (HttpOnly), cherche « doliprane » au
                    chargement (fetch + X-CSRF-Token), bouton « Ajouter au panier » (POST JSON)
  /api/produits     GET ?q=&page= : 401 sans le cookie, 403 sans le jeton, sinon la liste en JSON
  /api/panier       POST JSON {cip, quantite} : mêmes exigences, 201 et le nombre de lignes
  /logo.png         une image (à écarter de la capture)
  /test/remettre    (réglage de l'essai) remet ETAT (session valide) et appelle les remises à zéro des lots

Les lots qui étendent `ecran api` ajoutent leurs routes dans la table ROUTES, comme `tests/banc/outils/serveur_api.py`
(le banc Linux) : `ROUTES[("GET"|"POST", chemin)] = f(h, q, corps)`, où `h` est la requête en cours (`h.repondre`,
`h.noter`, `h.acces`), `q` les paramètres de l'adresse et `corps` le corps reçu (octets, vide en GET). Chaque lot écrit
entre SES repères `# --- lot Lx ---`, plus bas, et ajoute sa remise à zéro à REMETTRE. ETAT est l'état partagé :
`ETAT["session"]` faux, et le cookie de session est refusé (401) comme une session perdue.
"""
import argparse
import base64
import http.server
import json
import sys
import time
import urllib.parse

SESSION = "sess-banc-7f3a9c"
CSRF = "jeton-csrf-banc-42"
CATALOGUE = {
    "doliprane": [{"cip": "3400935955838", "nom": "Doliprane 1000 mg", "prix": 2.18}],
    "ibuprofene": [{"cip": "3400934998331", "nom": "Ibuprofène 400 mg", "prix": 1.95},
                   {"cip": "3400936406551", "nom": "Ibuprofène 200 mg", "prix": 1.62}],
}
LOGO = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
PAGE = """<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>Boutique du banc</title></head>
<body><h1>Boutique du banc</h1>
<img src="/logo.png" alt="logo" width="10" height="10">
<p><button id="ajouter" onclick="ajouter()">Ajouter au panier</button></p>
<p id="resultats">…</p><p id="panier"></p>
<script>
const CSRF = "__CSRF__";
async function chercher() {
  const r = await fetch('/api/produits?q=doliprane&page=1',
    {headers: {'Accept': 'application/json', 'X-CSRF-Token': CSRF}});
  const j = await r.json();
  document.getElementById('resultats').textContent = 'Trouvé : ' + (j.resultats || []).map(x => x.nom).join(', ');
}
async function ajouter() {
  const r = await fetch('/api/panier', {method: 'POST',
    headers: {'Content-Type': 'application/json', 'X-CSRF-Token': CSRF},
    body: JSON.stringify({cip: '3400935955838', quantite: 1})});
  const j = await r.json();
  document.getElementById('panier').textContent = 'Panier : ' + j.lignes + ' ligne(s)';
}
chercher();
if (new URLSearchParams(location.search).get('auto') === '1') {
  setInterval(() => { chercher(); ajouter(); }, 1500);
}
</script></body></html>"""


# L'état partagé de la boutique et ses valeurs de départ (`/test/remettre` y revient).
ETAT_DEPART = {"session": True}
ETAT = dict(ETAT_DEPART)
# Les routes des lots : (méthode, chemin) → f(h, q, corps) ; les quatre routes de départ restent celles d'en dessous.
ROUTES = {}
# Les remises à zéro des lots, appelées par `/test/remettre`.
REMETTRE = []


def remettre():
    ETAT.clear()
    ETAT.update(ETAT_DEPART)
    for f in REMETTRE:
        f()


class Boutique(http.server.BaseHTTPRequestHandler):
    journal = ""
    lignes = 0
    server_version = "boutique-banc"

    def log_message(self, *a):  # silence : le journal est le nôtre
        pass

    def noter(self, **k):
        k["ts"] = round(time.time(), 3)
        with open(self.journal, "a", encoding="utf-8") as f:
            f.write(json.dumps(k, ensure_ascii=False) + "\n")

    def repondre(self, code, corps, type_="application/json; charset=utf-8", entetes=()):
        if isinstance(corps, (dict, list)):
            corps = json.dumps(corps, ensure_ascii=False)
        if isinstance(corps, str):
            corps = corps.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", type_)
        self.send_header("Content-Length", str(len(corps)))
        self.send_header("Cache-Control", "no-store")
        for k, v in entetes:
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(corps)

    def acces(self):
        cookies = self.headers.get("Cookie", "")
        session = ETAT.get("session", True) and f"session={SESSION}" in [c.strip() for c in cookies.split(";")]
        csrf = self.headers.get("X-CSRF-Token") == CSRF
        return session, csrf

    def do_GET(self):  # noqa: N802
        u = urllib.parse.urlsplit(self.path)
        q = dict(urllib.parse.parse_qsl(u.query))
        if u.path == "/":
            self.noter(route="/", methode="GET")
            self.repondre(200, PAGE.replace("__CSRF__", CSRF), "text/html; charset=utf-8",
                          [("Set-Cookie", f"session={SESSION}; Path=/; HttpOnly; SameSite=Lax")])
        elif u.path == "/logo.png":
            self.repondre(200, LOGO, "image/png")
        elif u.path == "/test/remettre":
            remettre()
            self.repondre(200, {"remis": True, "etat": ETAT})
        elif u.path == "/api/produits":
            session, csrf = self.acces()
            self.noter(route="/api/produits", methode="GET", q=q.get("q"), page=q.get("page"), cookie=session,
                       csrf=csrf)
            if not session:
                self.repondre(401, {"erreur": "session absente"})
            elif not csrf:
                self.repondre(403, {"erreur": "jeton absent"})
            else:
                r = CATALOGUE.get(q.get("q", ""), [])
                self.repondre(200, {"resultats": r, "total": len(r), "page": int(q.get("page", "1") or 1)})
        elif ("GET", u.path) in ROUTES:
            ROUTES[("GET", u.path)](self, q, b"")
        else:
            self.repondre(404, {"erreur": "inconnu"})

    def do_POST(self):  # noqa: N802
        u = urllib.parse.urlsplit(self.path)
        n = int(self.headers.get("Content-Length", "0") or 0)
        brut = self.rfile.read(n) if n else b""
        if u.path != "/api/panier" and ("POST", u.path) in ROUTES:
            ROUTES[("POST", u.path)](self, dict(urllib.parse.parse_qsl(u.query)), brut)
            return
        if u.path != "/api/panier":
            self.repondre(404, {"erreur": "inconnu"})
            return
        session, csrf = self.acces()
        try:
            corps = json.loads(brut or b"{}")
        except ValueError:
            corps = {}
        self.noter(route="/api/panier", methode="POST", cip=corps.get("cip"), quantite=corps.get("quantite"),
                   cookie=session, csrf=csrf)
        if not session:
            self.repondre(401, {"erreur": "session absente"})
        elif not csrf:
            self.repondre(403, {"erreur": "jeton absent"})
        else:
            Boutique.lignes += 1
            self.repondre(201, {"id": Boutique.lignes, "lignes": Boutique.lignes})


# Les routes des lots, chacun entre ses repères (ROUTES[...] = f ; REMETTRE.append(g)).
# --- lot L1 ---
# Rejeu sûr : /compte (une page qui, 1,5 s après son chargement — le temps que la capture écoute l'onglet —, lit
# /api/compte), /api/compte (JSON avec la session, sinon 302 vers /connexion : un rejeu ne doit jamais la suivre),
# /connexion (un champ de mot de passe ; notée), /test/deconnecter (la session tombe).
PAGE_COMPTE_L1 = """<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>Compte du banc</title></head>
<body><h1>Compte du banc</h1><p id="etat">…</p><script>
setTimeout(async () => {
  const r = await fetch('/api/compte', {headers: {'Accept': 'application/json'}});
  await r.text();
  document.getElementById('etat').textContent = 'prêt';
}, 1500);
</script></body></html>"""


def l1_compte_page(h, q, corps):
    h.repondre(200, PAGE_COMPTE_L1, "text/html; charset=utf-8")


def l1_compte(h, q, corps):
    session, _ = h.acces()
    h.noter(route="/api/compte", methode="GET", cookie=session)
    if session:
        h.repondre(200, {"titulaire": "DUPONT BANC", "solde": 12.5})
    else:
        h.repondre(302, "", "text/html; charset=utf-8", [("Location", "/connexion")])


def l1_connexion(h, q, corps):
    h.noter(route="/connexion", methode="GET")
    h.repondre(200, '<form><input name="id"><input type="password" name="mdp"></form>', "text/html; charset=utf-8")


def l1_deconnecter(h, q, corps):
    ETAT["session"] = False
    h.repondre(200, {"session": False})


ROUTES[("GET", "/compte")] = l1_compte_page
ROUTES[("GET", "/api/compte")] = l1_compte
ROUTES[("GET", "/connexion")] = l1_connexion
ROUTES[("GET", "/test/deconnecter")] = l1_deconnecter

# --- lot L2 ---
# Capture propre : une connexion à caviarder (la même que `boutique_capture.py` du banc Linux).
#   GET  /connexion/formulaire  identifiant, motdepasse (type=password), champ caché csrf, <meta name=csrf-token>,
#                               précédés de deux pièges du balayage (apostrophe dans un commentaire, script `i<n`) ;
#                               `?auto=1` : la page lit le mot de passe d'essai sur http://localhost:PORT/test/mdp (une
#                               autre origine), se connecte par l'API (fetch JSON), lit un PDF, puis envoie le formulaire
#   POST /connexion             302 vers /connexion/retour?code=…&state=… (tirés au hasard, notés `emis`), puis vers /
#   POST /api/connexion         JSON {email, password} → {access_token, refresh_token} tirés au hasard, notés `emis`
#   GET  /api/releve.pdf        un petit PDF
# Le journal ne note jamais le mot de passe reçu : seulement s'il est le bon (`mdp_ok`).
import secrets  # noqa: E402

MDP_L2 = "mdp-banc-ne-doit-jamais-fuiter-91"
EMIS_L2 = []
PDF_L2 = (b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj\n"
          b"trailer<</Root 1 0 R>>\n%%EOF\n")
FORMULAIRE_L2 = """<!doctype html><html lang="fr"><head><meta charset="utf-8">
<!-- Formulaire d'identification du banc -->
<meta name="csrf-token" content="meta-csrf-banc-66"><title>Connexion du banc</title></head>
<body><h1>Connexion du banc</h1>
<script>var n = 0; for (var i=0;i<n;i++) {} var accueil = 'Vous n\\'êtes pas connecté';</script>
<form id="f" method="post" action="/connexion">
<p><label for="identifiant">Identifiant</label> <input id="identifiant" name="identifiant" type="text" autocomplete="off"></p>
<p><label for="motdepasse">Mot de passe</label> <input id="motdepasse" name="motdepasse" type="password" autocomplete="off"></p>
<input type="hidden" name="csrf" value="csrf-formulaire-banc-55">
<p><button id="envoyer" type="submit">Valider la connexion</button></p>
</form>
<p id="etat">…</p>
<script>
async function auto() {
  const r = await fetch('http://localhost:' + location.port + '/test/mdp');
  const mdp = (await r.json()).mdp;
  document.getElementById('identifiant').value = 'dupont@banc.invalid';
  document.getElementById('motdepasse').value = mdp;
  const c = await fetch('/api/connexion', {method: 'POST', headers: {'Content-Type': 'application/json'},
    body: JSON.stringify({email: 'dupont@banc.invalid', password: mdp})});
  await c.json();
  await (await fetch('/api/releve.pdf')).arrayBuffer();
  document.getElementById('f').submit();
}
// 2 s : l'onglet, ouvert pendant la capture, est écouté dès qu'il est vu (0,7 s au plus) avant que la page agisse.
if (new URLSearchParams(location.search).get('auto') === '1') { setTimeout(auto, 2000); }
</script></body></html>"""


def _formulaire_l2(h, q, corps):
    h.noter(route="/connexion/formulaire", methode="GET", auto=q.get("auto") == "1")
    h.repondre(200, FORMULAIRE_L2, "text/html; charset=utf-8")


def _connexion_l2(h, q, brut):
    f = dict(urllib.parse.parse_qsl(brut.decode("utf-8", "replace")))
    code, etat = "code-" + secrets.token_urlsafe(12), "etat-" + secrets.token_urlsafe(9)
    EMIS_L2.append(code)
    h.noter(route="/connexion", methode="POST", mdp_ok=f.get("motdepasse") == MDP_L2, emis=[code, etat])
    h.repondre(302, b"", "text/plain; charset=utf-8",
               [("Location", "/connexion/retour?" + urllib.parse.urlencode({"code": code, "state": etat})),
                ("Set-Cookie", f"session={SESSION}; Path=/; HttpOnly; SameSite=Lax")])


def _retour_l2(h, q, corps):
    h.noter(route="/connexion/retour", methode="GET", code_ok=q.get("code") in EMIS_L2)
    h.repondre(302, b"", "text/plain; charset=utf-8", [("Location", "/")])


def _api_connexion_l2(h, q, brut):
    try:
        j = json.loads(brut or b"{}")
    except ValueError:
        j = {}
    acces, renouv = "acces-" + secrets.token_urlsafe(16), "renouv-" + secrets.token_urlsafe(16)
    h.noter(route="/api/connexion", methode="POST", mdp_ok=j.get("password") == MDP_L2, emis=[acces, renouv])
    h.repondre(200, {"access_token": acces, "refresh_token": renouv, "token_type": "Bearer", "expires_in": 900})


def _releve_l2(h, q, corps):
    h.noter(route="/api/releve.pdf", methode="GET")
    h.repondre(200, PDF_L2, "application/pdf")


def _mdp_l2(h, q, corps):
    h.repondre(200, {"mdp": MDP_L2}, "application/json; charset=utf-8", [("Access-Control-Allow-Origin", "*")])


ROUTES[("GET", "/connexion/formulaire")] = _formulaire_l2
ROUTES[("POST", "/connexion")] = _connexion_l2
ROUTES[("GET", "/connexion/retour")] = _retour_l2
ROUTES[("POST", "/api/connexion")] = _api_connexion_l2
ROUTES[("GET", "/api/releve.pdf")] = _releve_l2
ROUTES[("GET", "/test/mdp")] = _mdp_l2
REMETTRE.append(EMIS_L2.clear)

# --- lot L3 ---
# Extraire et ranger (`--vers`) : GET /api/facture/7.pdf, un PDF valide écrit à la main, nommé « facture n°7.pdf » par
# son Content-Disposition (RFC 5987) ; la page `?auto=1` le demande aussi, pour qu'il soit dans la capture.
def pdf_l3(texte):
    """Un PDF minimal et valide (une page, une ligne de texte), sa table des renvois exacte."""
    flux = f"BT /F1 18 Tf 20 50 Td ({texte}) Tj ET"
    objets = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] /Contents 4 0 R "
        "/Resources << /Font << /F1 5 0 R >> >> >>",
        f"<< /Length {len(flux)} >>\nstream\n{flux}\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    s = "%PDF-1.4\n"
    renvois = []
    for i, o in enumerate(objets):
        renvois.append(len(s))
        s += f"{i + 1} 0 obj\n{o}\nendobj\n"
    xref = len(s)
    s += f"xref\n0 {len(objets) + 1}\n0000000000 65535 f \n"
    for r in renvois:
        s += f"{r:010d} 00000 n \n"
    s += f"trailer\n<< /Size {len(objets) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    return s.encode("ascii")


def facture_l3(h, q, corps):
    session, _ = h.acces()
    h.noter(route="/api/facture/7.pdf", methode="GET", cookie=session)
    if not session:
        h.repondre(401, {"erreur": "session absente"})
    else:
        h.repondre(200, pdf_l3("Facture 7"), "application/pdf",
                   [("Content-Disposition", "attachment; filename=\"facture n7.pdf\"; "
                                            "filename*=UTF-8''facture%20n%C2%B07.pdf")])


# GET /api/releve.xlsx : un classeur XLSX valide (zip écrit à la main) au type officiel, où « xml » ne dit pas du
# texte (`…openxmlformats…`) ; nommé « relevé novembre.xlsx » par son Content-Disposition. La page le demande aussi.
import io  # noqa: E402
import zipfile  # noqa: E402

XLSX_L3 = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
_NS_L3 = "http://schemas.openxmlformats.org"
_PARTIES_L3 = [
    ("[Content_Types].xml",
     f'<Types xmlns="{_NS_L3}/package/2006/content-types">'
     f'<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
     f'<Default Extension="xml" ContentType="application/xml"/>'
     f'<Override PartName="/xl/workbook.xml" '
     f'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
     f'<Override PartName="/xl/worksheets/sheet1.xml" '
     f'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>'),
    ("_rels/.rels",
     f'<Relationships xmlns="{_NS_L3}/package/2006/relationships"><Relationship Id="rId1" '
     f'Type="{_NS_L3}/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>'),
    ("xl/workbook.xml",
     f'<workbook xmlns="{_NS_L3}/spreadsheetml/2006/main" xmlns:r="{_NS_L3}/officeDocument/2006/relationships">'
     f'<sheets><sheet name="Relevé" sheetId="1" r:id="rId1"/></sheets></workbook>'),
    ("xl/_rels/workbook.xml.rels",
     f'<Relationships xmlns="{_NS_L3}/package/2006/relationships"><Relationship Id="rId1" '
     f'Type="{_NS_L3}/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>'),
    ("xl/worksheets/sheet1.xml",
     f'<worksheet xmlns="{_NS_L3}/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is>'
     f'<t>Montant</t></is></c></row><row r="2"><c r="A2"><v>12.5</v></c></row></sheetData></worksheet>'),
]


def releve_l3(h, q, corps):
    session, _ = h.acces()
    h.noter(route="/api/releve.xlsx", methode="GET", cookie=session)
    if not session:
        h.repondre(401, {"erreur": "session absente"})
        return
    tampon = io.BytesIO()
    with zipfile.ZipFile(tampon, "w", zipfile.ZIP_DEFLATED) as z:
        for nom, contenu in _PARTIES_L3:
            z.writestr(zipfile.ZipInfo(nom, date_time=(2026, 11, 30, 12, 0, 0)), contenu.encode("utf-8"),
                       compress_type=zipfile.ZIP_DEFLATED)
    h.repondre(200, tampon.getvalue(), XLSX_L3,
               [("Content-Disposition", "attachment; filename=\"releve.xlsx\"; "
                                        "filename*=UTF-8''relev%C3%A9%20novembre.xlsx")])


ROUTES[("GET", "/api/facture/7.pdf")] = facture_l3
ROUTES[("GET", "/api/releve.xlsx")] = releve_l3
PAGE = PAGE.replace("setInterval(() => { chercher(); ajouter(); }, 1500);",
                    "setInterval(() => { chercher(); ajouter(); fetch('/api/facture/7.pdf'); "
                    "fetch('/api/releve.xlsx'); }, 1500);")

# --- lot L4 ---

# --- lot L5 ---
# Les surveillances : une page qui lit /api/versements-l5 (genere_a et requestId changent à chaque appel) 1,5 s après
# son chargement ; /test/verser-l5 ajoute un versement en tête (montant, bénéficiaire : jamais dans une notification).
PAGE_L5 = """<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>Versements du banc</title></head>
<body><h1>Versements du banc</h1><p id="etat">…</p><script>
setTimeout(async () => {
  const r = await fetch('/api/versements-l5', {headers: {'Accept': 'application/json'}});
  await r.text();
  document.getElementById('etat').textContent = 'prêt';
}, 1500);
</script></body></html>"""
L5_DEPART = [{"id": 1, "date": "2026-11-05", "montant": 512.3, "beneficiaire": "DUPONT BANC"}]
L5 = {"versements": list(L5_DEPART), "n": 0}


def l5_page(h, q, corps):
    h.repondre(200, PAGE_L5, "text/html; charset=utf-8")


def l5_versements(h, q, corps):
    session, _ = h.acces()
    h.noter(route="/api/versements-l5", methode="GET", cookie=session)
    L5["n"] += 1
    if session:
        h.repondre(200, {"genere_a": f"{time.time():.3f}", "requestId": f"req-{L5['n']}", "versements": L5["versements"]})
    else:
        h.repondre(401, {"erreur": "session absente"})


def l5_verser(h, q, corps):
    n = max(v["id"] for v in L5["versements"]) + 1
    L5["versements"].insert(0, {"id": n, "date": "2026-12-04", "montant": 27.9, "beneficiaire": "MARTIN BANC"})
    h.repondre(200, {"versements": len(L5["versements"])})


def l5_remettre():
    L5["versements"] = list(L5_DEPART)
    L5["n"] = 0


ROUTES[("GET", "/versements-l5")] = l5_page
ROUTES[("GET", "/api/versements-l5")] = l5_versements
ROUTES[("GET", "/test/verser-l5")] = l5_verser
REMETTRE.append(l5_remettre)

# --- lot L6 ---

# --- lot L7 ---

# --- lot L8 ---


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--journal", required=True)
    a = p.parse_args()
    Boutique.journal = a.journal
    s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Boutique)
    print(f"PORT {s.server_address[1]}", flush=True)
    sys.stdout.flush()
    s.serve_forever()


if __name__ == "__main__":
    main()
