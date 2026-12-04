//! Listes de sites (`--site`, sites refusés, sites manuels) : la forme des motifs et leur lecture, sans aucun nom de
//! site.
//!
//! Un motif désigne :
//! - `exemple.fr` : cet hôte et ses sous-domaines (`www.exemple.fr`, `api.exemple.fr`), sur tout port ;
//! - `exemple.fr:8443`, `127.0.0.1:8080`, `[::1]:8080` : cet hôte et ce port, exactement ;
//! - `https://exemple.fr` : cette origine exactement (schéma, hôte et port ; le port par défaut du schéma s'il manque).
//!
//! Les listes propres à un poste vivent dans le code de chaque plateforme (variables `ECRAN_API_SITES_*`) : rien ici.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Les motifs d'une valeur « a, b,C » : séparés par des virgules, espaces ôtés, en minuscules ; les vides écartés.
pub fn liste(valeur: Option<&str>) -> Vec<String> {
    valeur
        .unwrap_or("")
        .split(',')
        .map(|m| m.split_whitespace().collect::<String>().to_lowercase())
        .filter(|m| !m.is_empty())
        .collect()
}

/// (schéma, hôte, port écrit) d'une adresse ou d'un motif : schéma en minuscules (vide s'il manque), hôte en
/// minuscules (entre crochets pour IPv6, point final ôté), identifiants (`nom@`) écartés.
fn decomposer(u: &str) -> (String, String, Option<String>) {
    let (schema, reste) = match u.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => (String::new(), u),
    };
    let autorite = reste.split(['/', '?', '#']).next().unwrap_or("");
    let autorite = autorite.rsplit('@').next().unwrap_or(autorite);
    let (hote, port) = if let Some(apres) = autorite.strip_prefix('[') {
        match apres.split_once(']') {
            Some((h, p)) => (format!("[{h}]"), p.strip_prefix(':').map(String::from)),
            None => (autorite.to_string(), None),
        }
    } else {
        match autorite.split_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (autorite.to_string(), None),
        }
    };
    let hote = hote.to_lowercase();
    let hote = hote.strip_suffix('.').map(String::from).unwrap_or(hote);
    (schema, hote, port)
}

/// Le port d'une adresse : celui écrit, sinon celui de son schéma (80, 443) ; illisible ou inconnu : rien.
fn port_effectif(schema: &str, port: Option<&str>) -> Option<u16> {
    match port {
        Some(p) => p.parse::<u16>().ok(),
        None => match schema {
            "http" | "ws" => Some(80),
            "https" | "wss" => Some(443),
            _ => None,
        },
    }
}

fn hote_valide(h: &str) -> bool {
    if let Some(ip) = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return ip.parse::<Ipv6Addr>().is_ok();
    }
    !h.is_empty()
        && !h.starts_with(['.', '-'])
        && !h.ends_with('-')
        && !h.contains("..")
        && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Un motif bien formé (pour `--site` et les variables `ECRAN_API_SITES_*`) : `hôte`, `hôte:port` ou
/// `http(s)://hôte[:port]` (une barre finale permise, aucun chemin).
pub fn motif_valide(m: &str) -> bool {
    let m = m.trim().to_lowercase();
    let reste = match m.split_once("://") {
        Some(("http" | "https", r)) => r.strip_suffix('/').unwrap_or(r),
        Some(_) => return false,
        None => m.as_str(),
    };
    if reste.contains(['/', '?', '#', '@']) {
        return false;
    }
    let (_, hote, port) = decomposer(reste);
    let port_lisible = port.as_deref().is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    // Rien de perdu à la lecture (« [::1]x », « exemple.fr. ») : le motif est exactement `hôte[:port]`.
    let lu = hote.len() + port.as_deref().map_or(0, |p| p.len() + 1);
    lu == reste.len() && hote_valide(&hote) && port_lisible
}

/// L'adresse `url` relève-t-elle d'un des motifs ? Un motif mal formé ne désigne rien.
pub fn correspond(url: &str, motifs: &[String]) -> bool {
    let (schema, hote, port) = decomposer(url.trim());
    if hote.is_empty() {
        return false;
    }
    let port = port_effectif(&schema, port.as_deref());
    motifs.iter().any(|m| {
        let m = m.trim().to_lowercase();
        if !motif_valide(&m) {
            return false;
        }
        let (m_schema, m_hote, m_port) = decomposer(&m);
        if !m_schema.is_empty() {
            return m_schema == schema && m_hote == hote && port_effectif(&m_schema, m_port.as_deref()) == port;
        }
        match m_port {
            Some(p) => m_hote == hote && p.parse::<u16>().ok() == port,
            // Une adresse IP n'a pas de sous-domaine : « 0.0.1 » ne désigne pas 127.0.0.1.
            None => hote == m_hote || (hote.parse::<Ipv4Addr>().is_err() && hote.ends_with(&format!(".{m_hote}"))),
        }
    })
}

fn ipv4_locale(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    // Bouclage (127/8), « toute adresse » (0.0.0.0, qui atteint le poste lui-même), plage partagée du tailnet
    // (100.64.0.0/10).
    ip.is_loopback() || ip.is_unspecified() || (a == 100 && (64..128).contains(&b))
}

/// Une adresse IP telle que DevTools donne l'adresse jointe (`response.remoteIPAddress` : `127.0.0.1`, `::1`, parfois
/// entre crochets, une zone `%eth0` possible), une IPv4 écrite en IPv6 (`::ffff:7f00:1`) ramenée à l'IPv4 ; illisible :
/// rien. À lire par ici, jamais par `locale`, qui attend une adresse web (`::1` nu n'y a pas d'hôte).
pub fn adresse(ip: &str) -> Option<IpAddr> {
    let ip = ip.trim();
    let ip = ip.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(ip);
    let ip = ip.split('%').next().unwrap_or(ip);
    ip.parse::<IpAddr>().ok().map(|a| a.to_canonical())
}

/// Une adresse du bouclage ou du tailnet : `127.0.0.0/8`, `0.0.0.0`, `100.64.0.0/10`, `::1`, `::`,
/// `fd7a:115c:a1e0::/48`, et leurs formes IPv4 écrites en IPv6. Les autres adresses du poste (réseau local, pont
/// des conteneurs) ne se reconnaissent qu'en le lui demandant : la plateforme s'en charge.
pub fn adresse_locale(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => ipv4_locale(v4),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified() || v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Les suffixes de noms qui ne sont jamais des sites publics (aucun n'est un domaine délégué) et mènent au poste ou à
/// son réseau : `.localhost` (bouclage), `.local` (mDNS : le poste s'y publie, adresse du tailnet comprise),
/// `.localdomain` (`/etc/hosts` de Debian), `.lan` et `.home` (noms donnés par la box), `.internal`
/// (`host.docker.internal` : le poste vu d'un conteneur), `.home.arpa` (RFC 8375), `.ts.net` (le tailnet).
const SUFFIXES_LOCAUX: [&str; 8] =
    [".localhost", ".local", ".localdomain", ".lan", ".home", ".internal", ".home.arpa", ".ts.net"];

/// Une origine du poste lui-même ou de son réseau privé virtuel ? Bouclage (`127.0.0.0/8`, `localhost`, `::1`,
/// `0.0.0.0`), adresses du tailnet (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`, `*.ts.net`), noms du réseau local
/// (`*.local`, `*.lan`, `*.internal`… : `SUFFIXES_LOCAUX`), nom sans point (le nom du poste, celui d'un appareil de la
/// maison), adresse IPv4 écrite en abrégé (`127.1`, `2130706433`, `0x7f.1`).
///
/// Jugé sur le NOM seulement : un nom public peut mener au poste (`localtest.me` → `::1`, `127.0.0.1.nip.io` →
/// `127.0.0.1`). Qui connaît l'adresse réellement jointe la juge en plus (`adresse`, `adresse_locale`).
pub fn locale(url: &str) -> bool {
    let (schema, hote, port) = decomposer(url.trim());
    if hote == "localhost" || SUFFIXES_LOCAUX.iter().any(|s| hote.ends_with(s)) {
        return true;
    }
    if let Some(ip) = hote.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return ip.parse::<Ipv6Addr>().is_ok_and(|v6| adresse_locale(IpAddr::V6(v6)));
    }
    if let Ok(v4) = hote.parse::<Ipv4Addr>() {
        return ipv4_locale(v4);
    }
    // Les deux règles qui suivent ne valent que pour une adresse du réseau (`about:blank`, `data:…`, une extension :
    // aucun hôte à joindre).
    let reseau = match schema.as_str() {
        "http" | "https" | "ws" | "wss" => true,
        "" => port.as_deref().is_none_or(|p| p.parse::<u16>().is_ok()),
        _ => false,
    };
    // Un nom sans point : résolu par `/etc/hosts`, le domaine de recherche ou la box, jamais un site public. Un nom qui
    // finit par un nombre sans être une IPv4 entière : le navigateur le lit comme une adresse IPv4 abrégée.
    let dernier = hote.rsplit('.').next().unwrap_or("");
    let nombre = !dernier.is_empty()
        && (dernier.bytes().all(|c| c.is_ascii_digit())
            || dernier.strip_prefix("0x").is_some_and(|h| h.bytes().all(|c| c.is_ascii_hexdigit())));
    reseau && hote_valide(&hote) && (!hote.contains('.') || nombre)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> Vec<String> {
        liste(Some(s))
    }

    #[test]
    fn liste_lue_sans_espaces_en_minuscules() {
        assert_eq!(m(" Exemple.FR, api.exemple.fr:8443 ,, https://Site.Exemple "), vec!["exemple.fr", "api.exemple.fr:8443", "https://site.exemple"]);
        assert!(liste(None).is_empty());
        assert!(m(" , ,").is_empty());
        assert_eq!(m("exemple .fr"), vec!["exemple.fr"], "espaces ôtés partout");
    }

    #[test]
    fn hote_et_sous_domaines() {
        let l = m("exemple.fr");
        assert!(correspond("https://exemple.fr/a?b=1", &l));
        assert!(correspond("https://www.exemple.fr/", &l), "sous-domaine");
        assert!(correspond("http://a.b.exemple.fr:8080/x", &l), "sous-domaine, tout port");
        assert!(correspond("https://exemple.fr.", &l), "point final");
        assert!(!correspond("https://autreexemple.fr/", &l), "pas un sous-domaine : un autre nom");
        assert!(!correspond("https://exemple.fr.autre.net/", &l));
        assert!(!correspond("https://autre.net/?r=exemple.fr", &l), "l'adresse ne compte pas");
        assert!(!correspond("https://exemple.fr@autre.net/", &l), "identifiants écartés : l'hôte est autre.net");
        assert!(correspond("https://nom:mdp@exemple.fr/", &l));
    }

    #[test]
    fn hote_et_port_exacts() {
        let l = m("127.0.0.1:8031, exemple.fr:443");
        assert!(correspond("http://127.0.0.1:8031/api", &l));
        assert!(!correspond("http://127.0.0.1:8032/api", &l));
        assert!(!correspond("http://127.0.0.1/api", &l), "port 80 par défaut");
        assert!(!correspond("http://127.0.0.1:8031/", &m("0.0.1")), "une adresse IP n'a pas de sous-domaine");
        assert!(correspond("http://127.0.0.1:9000/", &m("127.0.0.1")), "une adresse IP seule : tout port");
        assert!(correspond("https://exemple.fr/", &l), "port 443 par défaut du schéma");
        assert!(!correspond("https://www.exemple.fr/", &l), "hôte:port : exact, sans sous-domaine");
        assert!(!correspond("http://exemple.fr/", &l));
    }

    #[test]
    fn origine_exacte() {
        let l = m("https://exemple.fr");
        assert!(correspond("https://exemple.fr/a", &l));
        assert!(correspond("https://exemple.fr:443/a", &l));
        assert!(!correspond("http://exemple.fr/a", &l), "autre schéma");
        assert!(!correspond("https://www.exemple.fr/a", &l), "une origine n'a pas de sous-domaine");
        assert!(!correspond("https://exemple.fr:8443/a", &l));
        assert!(correspond("http://localhost:8080/x", &m("http://localhost:8080/")), "barre finale permise");
    }

    #[test]
    fn majuscules() {
        assert!(correspond("HTTPS://WWW.Exemple.FR/Chemin", &m("exemple.fr")));
        assert!(correspond("https://exemple.fr/", &["EXEMPLE.FR".to_string()]), "motif donné tel quel");
        assert!(correspond("HTTP://LOCALHOST:8034/", &m("localhost:8034")));
    }

    #[test]
    fn ipv6_entre_crochets() {
        let l = m("[::1]:8031");
        assert!(correspond("http://[::1]:8031/x", &l));
        assert!(!correspond("http://[::1]:8032/x", &l));
        assert!(correspond("http://[::1]/x", &m("[::1]")), "hôte seul : tout port");
        assert!(correspond("https://[FD7A:115C:A1E0::1]:8034/", &m("[fd7a:115c:a1e0::1]:8034")));
        assert!(!correspond("http://[::2]:8031/", &l));
        assert!(correspond("http://[::1]:8031/", &m("http://[::1]:8031")));
    }

    #[test]
    fn motifs_mal_formes_refuses_et_sans_effet() {
        for bon in ["exemple.fr", "a-b.exemple.fr:8443", "127.0.0.1:8031", "[::1]", "[::1]:80", "https://exemple.fr", "http://localhost:8080/"] {
            assert!(motif_valide(bon), "{bon}");
        }
        for mauvais in [
            "",
            "exemple.fr/chemin",
            "https://exemple.fr/chemin",
            "ftp://exemple.fr",
            "exemple.fr:port",
            "exemple.fr:0",
            "exemple.fr:70000",
            ".exemple.fr",
            "exemple..fr",
            "nom@exemple.fr",
            "exemple.fr?q=1",
            "[::zz]",
            "exem ple.fr",
            "*.exemple.fr",
            "exemple.fr:80:90",
        ] {
            assert!(!motif_valide(mauvais), "{mauvais}");
            assert!(!correspond("https://exemple.fr/", &[mauvais.to_string()]), "{mauvais}");
        }
        assert!(!correspond("pas une adresse", &m("exemple.fr")));
        assert!(!correspond("", &m("exemple.fr")));
    }

    #[test]
    fn origines_locales_et_du_tailnet() {
        for oui in [
            "http://127.0.0.1:8039/",
            "http://127.1.2.3/",
            "http://localhost:8031/",
            "http://app.localhost/",
            "http://0.0.0.0:8080/",
            "http://[::1]:8034/",
            "http://[::ffff:7f00:1]/",
            "http://100.64.0.1:8034/",
            "http://100.80.1.2/",
            "https://[fd7a:115c:a1e0::1]:8034/",
            "https://poste.exemple.ts.net:8034/",
        ] {
            assert!(locale(oui), "{oui}");
        }
        for non in [
            "https://exemple.fr/",
            "http://10.0.0.5/",
            "http://100.63.255.255/",
            "http://100.200.0.1/",
            "http://[fd7a:115c:a1e1::1]/",
            "https://ts.net.exemple.fr/",
            "https://localhost.exemple.fr/",
        ] {
            assert!(!locale(non), "{non}");
        }
    }

    /// Relecture du 04/12 : un nom mène au poste sans être `localhost` — mDNS (le poste s'y publie avec son adresse du
    /// tailnet, où écoute un service), son nom nu (`/etc/hosts`), les noms de la box et des conteneurs, une adresse
    /// abrégée que le navigateur lit comme du bouclage.
    #[test]
    fn noms_du_poste_et_du_reseau_local() {
        for oui in [
            "http://poste.local:8034/",
            "http://POSTE.LOCAL.:8034/",
            "http://poste:8039/",
            "http://nas/",
            "http://poste.localdomain/",
            "http://nas.lan:5000/",
            "http://box.home/",
            "http://host.docker.internal:8080/",
            "http://imprimante.home.arpa/",
            "http://127.1:8039/",
            "http://2130706433/",
            "http://0x7f.1/",
            "ws://poste:8039/flux",
        ] {
            assert!(locale(oui), "{oui}");
        }
        for non in [
            "https://exemple.fr/",
            "https://local.exemple.fr/",
            "https://exemple.local.fr/",
            "https://lan.exemple.fr/",
            "https://exemple.fr.home.exemple.com/",
            "http://8.8.8.8/",
            "https://exemple.fr:8443/",
            "about:blank",
            "data:text/html,x",
            "chrome-extension://abcdef/page.html",
            "",
        ] {
            assert!(!locale(non), "{non}");
        }
    }

    /// L'adresse jointe que DevTools donne (`remoteIPAddress`) : IPv6 sans crochets, que `locale` ne lirait pas.
    #[test]
    fn adresse_jointe_lue_et_jugee() {
        assert!(!locale("::1"), "une adresse nue n'est pas une adresse web : d'où `adresse`");
        for (texte, lue) in [
            ("127.0.0.1", "127.0.0.1"),
            ("::1", "::1"),
            ("[::1]", "::1"),
            (" fe80::1%eth0 ", "fe80::1"),
            ("::ffff:127.0.0.1", "127.0.0.1"),
            ("fd7a:115c:a1e0::1", "fd7a:115c:a1e0::1"),
        ] {
            assert_eq!(adresse(texte), lue.parse().ok(), "{texte}");
        }
        for illisible in ["", "exemple.fr", "127.0.0.1:8039", "[::1]:8039"] {
            assert_eq!(adresse(illisible), None, "{illisible}");
        }
        for oui in ["127.0.0.1", "127.0.1.1", "::1", "[::ffff:7f00:1]", "fd7a:115c:a1e0::1", "100.64.0.1", "0.0.0.0", "::"] {
            assert!(adresse(oui).is_some_and(adresse_locale), "{oui}");
        }
        for non in ["10.0.0.5", "203.0.113.7", "2001:db8::1", "fe80::1", "fd7a:115c:a1e1::1"] {
            assert!(!adresse(non).is_some_and(adresse_locale), "{non}");
        }
    }
}
