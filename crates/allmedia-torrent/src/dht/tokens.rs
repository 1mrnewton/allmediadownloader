//! Tokens: proof that whoever announces a peer can receive packets at the
//! address it announces.

use std::net::Ipv4Addr;
use std::time::Duration;

use ring::hmac;

use super::random::Random;
use crate::NoRandomBytes;

/// How long tokens are made from the same secret. The ones before stay valid
/// for as long again.
pub(super) const TOKEN_LIFE: Duration = Duration::from_secs(5 * 60);

/// Length of a token.
const LEN: usize = 8;

/// Makes tokens and checks them. Nothing is kept for each token: it is a
/// keyed hash of the address, under a key that changes.
pub(super) struct Tokens {
    current: hmac::Key,
    previous: Option<hmac::Key>,
    since: Duration,
}

impl Tokens {
    pub(super) fn new(random: &mut Random, now: Duration) -> Result<Self, NoRandomBytes> {
        Ok(Self {
            current: new_key(random)?,
            previous: None,
            since: now,
        })
    }

    /// Changes the secret when its time has come. Without random bytes the
    /// old one stays until there are some.
    fn turn(&mut self, random: &mut Random, now: Duration) {
        let age = now.saturating_sub(self.since);
        if age < TOKEN_LIFE {
            return;
        }
        let Ok(key) = new_key(random) else {
            return;
        };
        let last = std::mem::replace(&mut self.current, key);
        self.previous = (age < 2 * TOKEN_LIFE).then_some(last);
        self.since = now;
    }

    /// The token for a node at this address.
    pub(super) fn give(&mut self, ip: Ipv4Addr, random: &mut Random, now: Duration) -> Vec<u8> {
        self.turn(random, now);
        token(&self.current, ip).to_vec()
    }

    /// True if the token was given to this address, 5 to 10 minutes ago at
    /// most.
    pub(super) fn accept(
        &mut self,
        ip: Ipv4Addr,
        given: &[u8],
        random: &mut Random,
        now: Duration,
    ) -> bool {
        self.turn(random, now);
        let keys = [Some(&self.current), self.previous.as_ref()];
        keys.into_iter()
            .flatten()
            .any(|key| token(key, ip) == given)
    }
}

fn new_key(random: &mut Random) -> Result<hmac::Key, NoRandomBytes> {
    let secret: [u8; 32] = random.bytes()?;
    Ok(hmac::Key::new(hmac::HMAC_SHA256, &secret))
}

fn token(key: &hmac::Key, ip: Ipv4Addr) -> [u8; LEN] {
    let mut token = [0; LEN];
    let tag = hmac::sign(key, &ip.octets());
    // The tag has 32 bytes.
    token.copy_from_slice(&tag.as_ref()[..LEN]);
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: Ipv4Addr = Ipv4Addr::new(1, 2, 3, 4);
    const OTHER: Ipv4Addr = Ipv4Addr::new(1, 2, 3, 5);
    const SECOND: Duration = Duration::from_secs(1);

    /// Different bytes on every call.
    fn random() -> Random {
        let mut calls = 0u8;
        Random::new(move |bytes: &mut [u8]| {
            calls += 1;
            bytes.fill(calls);
        })
    }

    #[test]
    fn a_token_is_good_for_its_address_only() {
        let mut random = random();
        let mut tokens = Tokens::new(&mut random, Duration::ZERO).unwrap();
        let token = tokens.give(HOST, &mut random, Duration::ZERO);
        assert_eq!(token.len(), LEN);
        assert!(tokens.accept(HOST, &token, &mut random, Duration::ZERO));
        assert!(!tokens.accept(OTHER, &token, &mut random, Duration::ZERO));
        for bad in [
            &b""[..],
            b"12345678",
            &token[..7],
            &[&token[..], b"x"].concat(),
        ] {
            assert!(!tokens.accept(HOST, bad, &mut random, Duration::ZERO));
        }
    }

    #[test]
    fn the_secret_changes_every_five_minutes_and_the_last_two_count() {
        let mut random = random();
        let mut tokens = Tokens::new(&mut random, Duration::ZERO).unwrap();
        let first = tokens.give(HOST, &mut random, Duration::ZERO);
        let same = tokens.give(HOST, &mut random, TOKEN_LIFE - SECOND);
        assert_eq!(first, same);
        let second = tokens.give(HOST, &mut random, TOKEN_LIFE);
        assert_ne!(first, second);
        assert!(tokens.accept(HOST, &first, &mut random, 2 * TOKEN_LIFE - SECOND));
        assert!(!tokens.accept(HOST, &first, &mut random, 2 * TOKEN_LIFE));
        assert!(tokens.accept(HOST, &second, &mut random, 2 * TOKEN_LIFE));
        assert!(!tokens.accept(HOST, &second, &mut random, 3 * TOKEN_LIFE));
    }

    #[test]
    fn an_old_token_does_not_live_on_when_nobody_asked_for_long() {
        let mut random = random();
        let mut tokens = Tokens::new(&mut random, Duration::ZERO).unwrap();
        let old = tokens.give(HOST, &mut random, Duration::ZERO);
        assert!(!tokens.accept(HOST, &old, &mut random, 100 * TOKEN_LIFE));
    }
}
