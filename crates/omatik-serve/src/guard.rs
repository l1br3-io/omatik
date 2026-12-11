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

/// The variable a token is read from when the flag does not carry
/// one. The one spelling of the name: the command reads its value
/// here and takes the variable out of the environment of runs, so a
/// typo cannot put the token back into a run's world.
pub const TOKEN_VARIABLE: &str = "OMATIK_SERVE_TOKEN";

/// What the guard says about an address the server is about to listen
/// on. Its `Debug` shows which kind it is and not the token: a guard
/// printed in a log or a panic must not carry the one thing it exists
/// to keep.
#[derive(Clone, PartialEq, Eq)]
pub enum Guard {
    /// A loopback address: the programs of one user are the only ones
    /// that reach it, and no token is needed. The token is not looked
    /// at to say so. A usable token handed in for a loopback address is
    /// honoured by the server all the same: then every request needs
    /// it. One that is empty or made of blanks only counts as no token
    /// (question 75).
    Loopback,
    /// An address others can reach: every request needs
    /// `Authorization: Bearer <token>`, and the token is compared in
    /// constant time.
    Bearer(String),
}
impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Guard::Loopback => f.write_str("Loopback"),
            Guard::Bearer(_) => f.write_str("Bearer(<token>)"),
        }
    }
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
/// blanks only (question 75). Crate-internal: `serve` asks it too, of
/// a token given for a loopback address.
pub(crate) fn is_no_token(token: &str) -> bool {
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
/// the expected token. Crate-internal: the routes' middleware calls it. The header's value is read by hand from the
/// header map; `None` is a request without the header. The scheme is
/// spelled as the page tells a client's author to spell it, `Bearer`,
/// and the tokens are compared in constant time: an answer that came
/// early or late for a wrong token of the same shape would tell an
/// attacker how much of it was right.
pub(crate) fn authorizes(expected: &str, header: Option<&str>) -> bool {
    if is_no_token(expected) {
        // An empty token is no token (question 75): nothing answers
        // it, and nothing of the machine is given away by the early
        // answer — the text is not a secret.
        return false;
    }
    let Some(header) = header else {
        return false;
    };
    // The scheme is a token read without case (RFC 7235, section
    // 2.1), and one or more spaces follow it; the token after them is
    // taken as it came. A tab is no space, and a scheme with no space
    // after it is no credentials line.
    let Some((scheme, rest)) = header.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return false;
    }
    // One space came with the split; the run of spaces after it is
    // the rest of the separator, and the token is what follows, as it
    // came. A rest that is all spaces holds no token, and the compare
    // answers no to it.
    let presented = rest.trim_start_matches(' ');
    // `ct_eq` answers not-equal for slices of different lengths, so a
    // shorter or a longer token is refused like a wrong one, and the
    // compare takes the same time for every token of one length.
    expected.as_bytes().ct_eq(presented.as_bytes()).into()
}

/// Whether what a request named in its `Host` header is a loopback
/// name: `127.0.0.1`, `localhost` or `[::1]`, each with or without a
/// port, in either letter case. A missing `Host` is a name that is
/// not loopback. One comparison and nothing secret: no constant time
/// is needed. Crate-internal: the routes' middleware calls it.
pub(crate) fn host_is_loopback(host: Option<&str>) -> bool {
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
        && is_a_bare_port(port)
    {
        name
    } else {
        host
    };
    name == "127.0.0.1" || name == "::1" || name.eq_ignore_ascii_case("localhost")
}

/// Whether the text that follows a name is a port: a colon and
/// digits, nothing else. An empty one (`:` alone) is not.
fn is_a_port(after_name: &str) -> bool {
    match after_name.split_once(':') {
        Some(("", port)) => !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
        _ => false,
    }
}

/// Whether the text is a port without its colon: digits, and not
/// empty. The plain-name branch has already split the port off, so
/// this takes it as it came and builds no string (the claim of
/// `0d0fbd8`, made true here).
fn is_a_bare_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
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

    /// The scheme is read in either letter case (RFC 7235, section
    /// 2.1), then one or more spaces, then the token as it came; a
    /// tab after the scheme is no separator. The page still spells
    /// `Bearer`; nothing here changes that.
    #[test]
    fn the_scheme_is_read_in_either_letter_case_and_one_or_more_spaces() {
        assert!(authorizes("a-token", Some("Bearer a-token")));
        assert!(authorizes("a-token", Some("bearer a-token")));
        assert!(authorizes("a-token", Some("BEARER a-token")));
        assert!(authorizes("a-token", Some("BeArEr a-token")));
        assert!(authorizes("a-token", Some("Bearer  a-token")), "two spaces");
        assert!(
            authorizes("a-token", Some("Bearer   a-token")),
            "three spaces"
        );
        // A tab is not a space, and a scheme with no space is no
        // credentials line.
        assert!(!authorizes("a-token", Some("Bearer\ta-token")));
        assert!(!authorizes("a-token", Some("BearerX a-token")));
        // The wrong token in any case is refused, as before.
        assert!(!authorizes("a-token", Some("bearer other")));
        assert!(!authorizes("a-token", Some("BEARER other")));
    }

    /// `Debug` on a `Guard` shows which kind it is and not the
    /// token: a guard printed in a log or a panic must not carry the
    /// one thing it exists to keep.
    #[test]
    fn the_debug_of_a_guard_shows_the_kind_and_not_the_token() {
        let decided = guard(on_the_network(), Some("a-long-token-value".to_owned()))
            .expect("a token was given");
        let shown = format!("{decided:?}");
        assert_eq!(shown, "Bearer(<token>)", "the kind is named: {shown}");
        assert!(
            !shown.contains("a-long-token-value"),
            "the token is not in the text: {shown}"
        );
        let shown = format!("{:?}", guard(loopback(), None).expect("loopback"));
        assert!(shown.contains("Loopback"), "{shown}");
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
