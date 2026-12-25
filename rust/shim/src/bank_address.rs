//! The one canonical spelling of a bank's address: scheme, host and port.
//!
//! One address can be written in many ways (`HTTPS://Bank.Example.com/`,
//! `https://bank.example.com:0443`), and all of them reach the same place.
//! Code that asks whether two addresses are the same one, or that names a
//! file after an address, uses this spelling. What a command accepts, dials
//! and prints is not decided here: `daemon_url`, `cli::connect::url`,
//! `cli::pairing::url` and the Console keep the spelling they are given.
//!
//! - Scheme and host are in small letters, an internationalised host is in
//!   punycode, an IPv4 host has four plain numbers and an IPv6 host the short
//!   form of RFC 5952.
//! - The port is a plain number and always written, `80` and `443` too.
//! - A dot at the end of a name stays: such a name is another one to TLS.
//! - `localhost`, `127.0.0.1` and `[::1]` are three addresses.
//!
//! An address with a zone (`%eth0`), an `IPvFuture` host, port 0, a path, a
//! query, a fragment or credentials has no canonical spelling.
use sha2::{Digest, Sha256};
use std::{fmt, net::Ipv6Addr};

/// A bank's address in its canonical spelling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Address(String);

/// The address has no canonical spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAnAddress;

impl Address {
    /// The canonical spelling of `value`, or [`NotAnAddress`].
    pub fn parse(value: &str) -> Result<Self, NotAnAddress> {
        // The client's own rule for an origin first: it refuses a path, a
        // query, a fragment, credentials and hidden characters as written,
        // before a URL parser could tidy any of them away.
        let origin = crate::daemon_url::validate(value).map_err(|_| NotAnAddress)?;
        if origin.contains('\\') {
            return Err(NotAnAddress);
        }
        // Then the parser that every request of this client goes through, so
        // that the spelling names the host a request really reaches.
        let url = reqwest::Url::parse(&origin).map_err(|_| NotAnAddress)?;
        if url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(NotAnAddress);
        }
        let host = url.host_str().ok_or(NotAnAddress)?;
        let host = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(ip) => format!("[{}]", ip.parse::<Ipv6Addr>().map_err(|_| NotAnAddress)?),
            None => host.to_owned(),
        };
        let port = url
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(NotAnAddress)?;
        Ok(Self(format!("{}://{host}:{port}", url.scheme())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name of this address's folder: the first 20 hexadecimal digits of
    /// the SHA-256 of its canonical spelling. It is a name on disk, so the
    /// spelling above can never change.
    pub fn key(&self) -> String {
        Sha256::digest(self.0.as_bytes())
            .iter()
            .take(10)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether two addresses are one. An address without a canonical spelling is
/// one with itself only.
pub fn same(one: &str, other: &str) -> bool {
    let plain =
        |value: &str| crate::daemon_url::validate(value).unwrap_or_else(|_| value.to_owned());
    plain(one) == plain(other)
        || Address::parse(one)
            .is_ok_and(|one| Address::parse(other).is_ok_and(|other| one == other))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_with_its_spellings_and_with_no_other() {
        for (first, spellings) in SAME {
            for spelling in *spellings {
                assert!(same(first, spelling) && same(spelling, first), "{spelling}");
            }
            for (other, _) in SAME {
                assert_eq!(same(first, other), first == other, "{first} {other}");
            }
        }
        for odd in [
            "http://[fe80::1%25eth0]:8765",
            "http://127.0.0.1:0",
            "nonsense",
            "",
        ] {
            assert!(same(odd, odd), "{odd}");
            assert!(!same(odd, "http://127.0.0.1:8765"), "{odd}");
        }
        assert!(same(
            "http://[fe80::1%25eth0]:8765/",
            "http://[fe80::1%25eth0]:8765"
        ));
    }

    /// Every spelling on a line is one address, the first one.
    const SAME: &[(&str, &[&str])] = &[
        (
            "http://127.0.0.1:8765",
            &[
                "http://127.0.0.1:8765",
                "HTTP://127.0.0.1:8765/",
                "http://127.0.0.1:08765",
                "http://127.0.0.1:8765?",
                "http://127.0.0.1:8765/#",
                "http://127.1:8765",
            ],
        ),
        (
            "https://bank.example.com:443",
            &[
                "https://bank.example.com",
                "https://bank.example.com:",
                "https://bank.example.com:443/",
                "https://BANK.Example.COM:0443",
            ],
        ),
        (
            "http://bank.example.com:80",
            &[
                "http://bank.example.com",
                "http://bank.example.com:",
                "http://bank.example.com:80",
            ],
        ),
        (
            "https://bank.example.com.:443",
            &["https://bank.example.com.", "https://Bank.Example.com.:443"],
        ),
        (
            "http://[::1]:8765",
            &[
                "http://[::1]:8765",
                "http://[0:0::1]:8765",
                "http://[0:0:0:0:0:0:0:1]:8765/",
            ],
        ),
        (
            "http://[2001:db8::1]:80",
            &["http://[2001:DB8::1]", "http://[2001:0db8:0:0::0001]:80"],
        ),
        // One formatter writes IPv6: URL libraries write the last part of
        // this one in hexadecimal, RFC 5952 as an IPv4 address.
        (
            "http://[::ffff:127.0.0.1]:8765",
            &[
                "http://[::ffff:7f00:1]:8765",
                "http://[::FFFF:127.0.0.1]:8765",
            ],
        ),
        (
            "https://xn--9ca.example:8765",
            &[
                "https://é.example:8765",
                "https://É.example:8765",
                "https://e\u{301}.example:8765",
                "https://XN--9CA.example:8765/",
            ],
        ),
    ];

    #[test]
    fn every_spelling_of_an_address_is_one_address() {
        for (canonical, spellings) in SAME {
            for spelling in *spellings {
                let address = Address::parse(spelling).unwrap_or_else(|_| panic!("{spelling}"));
                assert_eq!(address.as_str(), *canonical, "{spelling}");
                assert_eq!(Address::parse(address.as_str()).unwrap(), address);
            }
        }
    }

    #[test]
    fn addresses_that_only_look_alike_stay_apart() {
        let mut seen = std::collections::HashSet::new();
        for (canonical, _) in SAME {
            assert!(seen.insert(Address::parse(canonical).unwrap().key()));
        }
        for other in [
            "http://localhost:8765",
            "https://127.0.0.1:8765",
            "http://127.0.0.1:876",
            "https://bank.example.com.au",
            "https://bank.example.co",
        ] {
            assert!(seen.insert(Address::parse(other).unwrap().key()), "{other}");
        }
    }

    #[test]
    fn what_has_no_canonical_spelling_is_refused() {
        for value in [
            "",
            "127.0.0.1:8765",
            "ftp://bank.example.com",
            "http://",
            "http://:8765",
            "http://bank.example.com:0",
            "http://bank.example.com:00",
            "http://bank.example.com:65536",
            "http://bank.example.com:+80",
            "http://bank.example.com:8765/mcp",
            "http://bank.example.com:8765/..",
            "http://bank.example.com:8765/?a",
            "http://bank.example.com:8765#a",
            "http://user@bank.example.com",
            "http://user:word@bank.example.com",
            "http://[fe80::1%eth0]:8765",
            "http://[fe80::1%25eth0]:8765",
            "http://[v1.x]:8765",
            "http://[127.0.0.1]:8765",
            "http://[::1",
            "http://bank.example.com\\child",
            "http:\\\\bank.example.com",
            " http://bank.example.com",
            "http://bank.example.com\n",
            "http://bank\texample.com",
            "http://bank.example.com\u{ff0f}child",
        ] {
            assert_eq!(Address::parse(value), Err(NotAnAddress), "{value:?}");
        }
    }

    /// The folder names are on disk: these two never change.
    #[test]
    fn the_folder_name_of_an_address_is_fixed() {
        for (address, key) in [
            ("http://127.0.0.1:8765", "72b0e86b156f08eb458a"),
            ("HTTPS://bank.example.com/", "d4b152482b45ba1f93e3"),
        ] {
            assert_eq!(Address::parse(address).unwrap().key(), key);
        }
    }
}
