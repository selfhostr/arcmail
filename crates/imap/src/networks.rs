//! Quelles adresses joindre. Le nom d'un serveur est choisi par l'administrateur d'un client : sans borne,
//! il ferait parler le serveur d'Arcmail à son propre réseau, ou au service de métadonnées d'un
//! hébergeur. Tout ce qui n'est pas public est donc fermé, sauf réseau ajouté exprès par l'instance.

use ipnet::IpNet;
use std::net::{IpAddr, Ipv4Addr};

/// Ce qui n'est pas l'Internet public (registres « Special-Purpose Address » de l'IANA). En IPv6, seul
/// `2000::/3` est distribué : le reste est fermé d'office.
const CLOSED: [&str; 22] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    // Multidiffusion, puis réservées et diffusion.
    "224.0.0.0/4",
    "240.0.0.0/4",
    // Boucle locale, uniques locales, lien local, multidiffusion : tout ce qui entoure `2000::/3`.
    "::/3",
    "4000::/2",
    "8000::/1",
    "2001::/23",
    "2001:db8::/32",
    // 6to4 : une adresse IPv4 quelconque s'y cache.
    "2002::/16",
    "3fff::/20",
];

fn closed() -> impl Iterator<Item = IpNet> {
    CLOSED.iter().filter_map(|net| net.parse().ok())
}

/// L'adresse vraiment jointe : une IPv4 écrite en IPv6 reste une IPv4, traduite par NAT64 comprise.
fn canonical(address: IpAddr) -> IpAddr {
    if let IpAddr::V6(v6) = address
        && let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = v6.segments()
    {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        return IpAddr::V4(Ipv4Addr::new(a, b, c, d));
    }
    address.to_canonical()
}

/// Une adresse de l'Internet public.
pub fn is_public(address: IpAddr) -> bool {
    let address = canonical(address);
    !closed().any(|net| net.contains(&address))
}

/// Une adresse fermée d'office, mais ouverte par un réseau de la liste. Un réseau qui contient aussi des
/// adresses publiques n'ouvre rien : `0.0.0.0/0` ne donne pas accès à la machine elle-même.
pub fn is_opened(networks: &[IpNet], address: IpAddr) -> bool {
    let address = canonical(address);
    networks
        .iter()
        .filter(|net| net.contains(&address))
        .any(|net| closed().any(|c| c.contains(net)))
}

/// Un serveur IMAP peut-il être là ? Liste vide : les adresses publiques. Remplie : seulement ces réseaux.
pub fn may_contact(networks: &[IpNet], address: IpAddr) -> bool {
    if is_public(address) {
        let address = canonical(address);
        networks.is_empty() || networks.iter().any(|net| net.contains(&address))
    } else {
        is_opened(networks, address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn nets(list: &[&str]) -> Vec<IpNet> {
        list.iter().map(|n| n.parse().unwrap()).collect()
    }

    /// Toutes les adresses publiques, à ajouter à une liste qui ouvre un réseau interne.
    const EVERYWHERE: [&str; 2] = ["0.0.0.0/0", "::/0"];

    const PRIVATE: [&str; 27] = [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.168.1.1",
        "198.19.0.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::127.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b:1::1",
        "fd00::1",
        "fe80::1",
        "ff02::1",
        "2002:7f00:1::1",
    ];

    #[test]
    fn everything_parses() {
        assert_eq!(closed().count(), CLOSED.len());
    }

    #[test]
    fn only_public_addresses_without_a_setting() {
        let everywhere = nets(&EVERYWHERE);
        for address in PRIVATE {
            assert!(!may_contact(&[], ip(address)), "{address}");
            // « Tout Internet » n'ouvre pas ce qui est fermé d'office.
            assert!(!may_contact(&everywhere, ip(address)), "{address}");
            assert!(!is_opened(&everywhere, ip(address)), "{address}");
        }
        for address in [
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.167.1.1",
            "223.255.255.255",
            "2001:4860:4860::8888",
            "2a00:1450::1",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
        ] {
            assert!(may_contact(&[], ip(address)), "{address}");
            assert!(may_contact(&everywhere, ip(address)), "{address}");
        }
    }

    #[test]
    fn a_list_opens_what_it_names_and_closes_the_rest() {
        let inside = nets(&["192.168.1.20/32", "fd00:1::/32"]);
        for (address, expected) in [
            ("192.168.1.20", true),
            ("::ffff:192.168.1.20", true),
            ("192.168.1.21", false),
            ("fd00:1::9", true),
            ("fd00:2::9", false),
            ("127.0.0.1", false),
            // Comme avant : remplie, la liste vaut aussi pour les adresses publiques.
            ("1.1.1.1", false),
        ] {
            assert_eq!(may_contact(&inside, ip(address)), expected, "{address}");
        }
        let both = [inside, nets(&EVERYWHERE)].concat();
        assert!(may_contact(&both, ip("1.1.1.1")) && may_contact(&both, ip("192.168.1.20")));
        assert!(!may_contact(&both, ip("192.168.1.21")));
        // Un réseau à cheval sur le public n'ouvre pas sa part privée.
        assert!(!may_contact(&nets(&["192.168.0.0/15"]), ip("192.168.1.20")));
        // L'horodatage ne se sert que de ce que la liste ouvre.
        assert!(is_opened(&nets(&["127.0.0.0/8"]), ip("127.0.0.1")));
        assert!(!is_opened(&nets(&["1.1.1.0/24"]), ip("1.1.1.1")));
    }
}
