//! The token, and the refusal to listen without one.
//!
//! A server on a loopback address is reachable by the programs of one
//! user only, and needs no token. An address that is not loopback (`0.0.0.0`,
//! a name on the network) is reachable by others, and what the server does
//! is what its user could do: it runs commands through a model, with
//! whatever the policy allows, and a client can point a run at any
//! directory that user can reach. So an address that is not loopback
//! needs a token, and without one the server refuses to start and says
//! why. With one, every request needs `Authorization: Bearer <text>`,
//! compared in constant time.

use std::net::SocketAddr;

use subtle::ConstantTimeEq;

/// What the guard says about an address the server is about to listen
/// on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// A loopback address: the programs of one user are the only ones
    /// that reach it, and no request is checked.
    Loopback,
    /// An address others can reach: every request needs
    /// `Authorization: Bearer <token>`, and the token is compared in
    /// constant time.
    Bearer(String),
}

/// The refusal to listen: the address is not loopback, and no usable
/// token was given — none at all, or one that is empty or made of
/// blanks only (question 75). Its text says which.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "no usable token was given{}: the address {address} is not loopback, and an address \
     others can reach needs a token that is not empty (--token <text> or \
     OMATIK_SERVE_TOKEN; a token that is empty or blanks only counts as none)",
    if *empty { ", and the one given is empty or blanks only" } else { "" }
)]
pub struct Refusal {
    /// The address the server was asked to listen on.
    pub address: SocketAddr,
    /// Whether a token was given but is empty or made of blanks only.
    pub empty: bool,
}

/// Whether the text counts as no token at all: empty, or made of
/// blanks only (question 75).
fn is_no_token(token: &str) -> bool {
    token.trim().is_empty()
}

/// What the guard says about listening on `address` with `token`. A
/// loopback address needs no token, whatever was given; an address that
/// is not loopback needs one, and without a usable one — none, or an
/// empty one (question 75) — the answer is a refusal.
pub fn guard(address: SocketAddr, token: Option<String>) -> Result<Guard, Refusal> {
    if address.ip().is_loopback() {
        return Ok(Guard::Loopback);
    }
    match token {
        Some(token) if is_no_token(&token) => Err(Refusal {
            address,
            empty: true,
        }),
        Some(token) => Ok(Guard::Bearer(token)),
        None => Err(Refusal {
            address,
            empty: false,
        }),
    }
}

/// Whether what a request carried in its `Authorization` header answers
/// the expected token. The header's value is read by hand from the
/// header map; `None` is a request without the header. The scheme is
/// spelled as the page tells a client's author to spell it, `Bearer`,
/// and the tokens are compared in constant time: an answer that came
/// early or late for a wrong token of the same shape would tell an
/// attacker how much of it was right.
pub fn authorizes(expected: &str, header: Option<&str>) -> bool {
    if is_no_token(expected) {
        // An empty token is no token (question 75): nothing answers
        // it, and nothing of the machine is given away by the early
        // answer — the text is not a secret.
        return false;
    }
    let Some(header) = header else {
        return false;
    };
    let Some(presented) = header.strip_prefix("Bearer ") else {
        return false;
    };
    // `ct_eq` answers not-equal for slices of different lengths, so a
    // shorter or a longer token is refused like a wrong one, and the
    // compare takes the same time for every token of one length.
    expected.as_bytes().ct_eq(presented.as_bytes()).into()
}

/// Whether what a request named in its `Host` header is a loopback
/// name: `127.0.0.1`, `localhost` or `[::1]`, each with or without a
/// port, in either letter case. A missing `Host` is a name that is
/// not loopback. One comparison and nothing secret: no constant time
/// is needed.
pub fn host_is_loopback(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    // An IPv6 name arrives bracketed, and after the right bracket a
    // port or nothing: anything else is not the name, whatever its
    // first characters say. A colon elsewhere is a port of a name, so
    // it comes off; an unbracketed IPv6 name has no loopback spelling
    // here.
    let name = if let Some(bracketed) = host.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((name, after)) if after.is_empty() || is_a_port(after) => name,
            _ => return false,
        }
    } else if let Some((name, port)) = host.rsplit_once(':')
        && is_a_port(&format!(":{port}"))
    {
        name
    } else {
        host
    };
    name == "127.0.0.1" || name == "::1" || name.eq_ignore_ascii_case("localhost")
}

/// Whether the text is a port: a colon and digits, nothing else. An
/// empty one (`:` alone) is not.
fn is_a_port(after_name: &str) -> bool {
    match after_name.split_once(':') {
        Some(("", port)) => !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};

    use super::{Refusal, authorizes, guard};

    /// A loopback address with no port taken.
    fn loopback() -> SocketAddr {
        SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 8931)
    }

    /// An address others can reach.
    fn on_the_network() -> SocketAddr {
        SocketAddr::new(IpAddr::from([0, 0, 0, 0]), 8931)
    }

    /// Asked about loopback, the guard asks for no token.
    #[test]
    fn a_loopback_address_needs_no_token() {
        let decided = guard(loopback(), None).expect("loopback is not refused");
        assert_eq!(decided, super::Guard::Loopback);
        // A token handed in all the same changes nothing: none is asked.
        let decided =
            guard(loopback(), Some("a-token".to_owned())).expect("loopback is not refused");
        assert_eq!(decided, super::Guard::Loopback);
    }

    /// A non-loopback address with a token gives the token to check.
    #[test]
    fn a_non_loopback_address_with_a_token_gives_the_token_to_check() {
        let decided =
            guard(on_the_network(), Some("a-token".to_owned())).expect("a token was given");
        assert_eq!(decided, super::Guard::Bearer("a-token".to_owned()));
    }

    /// A non-loopback address with no token is refused, and the reason
    /// says a token is needed.
    #[test]
    fn a_non_loopback_address_without_a_token_is_refused_and_says_why() {
        let error = guard(on_the_network(), None).expect_err("no token was given");
        assert_eq!(
            error,
            Refusal {
                address: on_the_network(),
                empty: false,
            }
        );
        let shown = error.to_string();
        assert!(
            shown.contains("token"),
            "the reason names the token: {shown}"
        );
        assert!(
            shown.contains(&on_the_network().to_string()),
            "the reason names the address: {shown}"
        );
    }

    /// The right token in the `Bearer` form is taken; anything else,
    /// with or without the header, is not.
    #[test]
    fn the_bearer_form_with_the_right_token_is_taken_and_anything_else_is_not() {
        assert!(authorizes("a-token", Some("Bearer a-token")));
        assert!(!authorizes("a-token", None), "no header at all");
        assert!(!authorizes("a-token", Some("a-token")), "no scheme");
        assert!(!authorizes("a-token", Some("bearer a-token")));
        assert!(!authorizes("a-token", Some("Bearer other")));
    }

    /// An empty token, and one made of blanks only, is no token
    /// (question 75): on loopback nothing is checked, as with none; on
    /// an address others can reach the guard refuses, and the reason
    /// says the token is empty. `authorizes` answers no to an empty
    /// expected token, whatever the request carried.
    #[test]
    fn an_empty_or_blank_token_is_no_token() {
        for token in [
            Some(String::new()),
            Some("   ".to_owned()),
            Some("\t\n".to_owned()),
        ] {
            let decided = guard(loopback(), token.clone()).expect("loopback is not refused");
            assert_eq!(decided, super::Guard::Loopback);
            let error = guard(on_the_network(), token)
                .expect_err("an empty token is none, and the address is not loopback");
            assert!(error.empty, "the refusal names the empty token: {error}");
            assert!(
                error.to_string().contains("empty"),
                "the reason says the token is empty: {error}"
            );
        }
        assert!(!authorizes("", Some("Bearer ")));
        assert!(!authorizes("   ", Some("Bearer x")));
    }

    /// The loopback `Host` names are known, with or without a port and
    /// in either letter case; anything else, and no `Host` at all, is
    /// not loopback.
    #[test]
    fn a_loopback_host_is_known_and_anything_else_is_not() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:8931",
            "localhost",
            "LocalHost:8931",
            "[::1]",
            "[::1]:8931",
        ] {
            assert!(super::host_is_loopback(Some(host)), "{host} is loopback");
        }
        for host in [
            None,
            Some("evil.example"),
            Some("evil.example:80"),
            Some("0.0.0.0"),
            Some("127.0.0.2"),
            Some("[::2]:1"),
            Some("not even a name"),
            // After the bracket, a port or nothing: anything else is
            // not the name (question 75's round, the Host note).
            Some("[::1]evil.example"),
            Some("[::1]:80evil"),
        ] {
            assert!(
                !super::host_is_loopback(host),
                "{host:?} is not a loopback name"
            );
        }
    }

    /// A token that shares its first characters with the right one is
    /// refused, whatever its length: shorter, longer, or cut mid-word,
    /// it is the wrong token.
    #[test]
    fn a_token_that_shares_its_first_characters_is_refused_whatever_its_length() {
        let expected = "a-long-token-value";
        for presented in [
            "",
            "a",
            "a-",
            "a-long",
            "a-long-token",
            "a-long-token-",
            "a-long-token-values",
            "a-long-token-value-and-more",
        ] {
            assert!(
                !authorizes(expected, Some(&format!("Bearer {presented}"))),
                "the token {presented:?} is not the right one"
            );
        }
        assert!(
            authorizes(expected, Some("Bearer a-long-token-value")),
            "the right token is taken, once, for the record"
        );
    }
}
