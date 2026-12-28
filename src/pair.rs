//! Pairing with a short code. SPAKE2 turns the code into a key without showing it to anyone who
//! listens or sits between, so a wrong guess costs one of the few tries that a code has.

use crate::identity::Id;
use anyhow::{Context, Result, anyhow, ensure};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::time::{Duration, Instant};

const LASTS: Duration = Duration::from_secs(10 * 60);
const TRIES: u8 = 3;

/// A code that the agent shows.
pub struct Code {
    digits: String,
    until: Instant,
    tries: u8,
}

impl Code {
    pub fn new() -> Result<Self> {
        // Numbers at the end of the range would make some codes likelier than others.
        const MOST: u32 = 100_000_000;
        let number = loop {
            let mut bytes = [0; 4];
            getrandom::fill(&mut bytes).map_err(|e| anyhow!("no random numbers: {e}"))?;
            let number = u32::from_be_bytes(bytes);
            if number < u32::MAX - u32::MAX % MOST {
                break number % MOST;
            }
        };
        Ok(Self { digits: format!("{number:08}"), until: Instant::now() + LASTS, tries: TRIES })
    }

    /// As people read it: 1234 5678.
    pub fn shown(&self) -> String {
        let (a, b) = self.digits.split_at(4);
        format!("{a} {b}")
    }

    /// Use up one try.
    pub fn take(&mut self) -> Option<String> {
        if self.tries == 0 || Instant::now() > self.until {
            return None;
        }
        self.tries -= 1;
        Some(self.digits.clone())
    }
}

/// The digits of what a person typed.
pub fn digits(typed: &str) -> Result<String> {
    let digits: String = typed.chars().filter(char::is_ascii_digit).collect();
    ensure!(digits.len() == 8, "the code has eight digits");
    Ok(digits)
}

#[derive(Clone, Copy)]
pub enum Side {
    Controller,
    Agent,
}

/// One side of pairing, after its message is made.
pub struct Half {
    state: Spake2<Ed25519Group>,
    pub message: Vec<u8>,
}

impl Half {
    pub fn new(side: Side, digits: &str) -> Self {
        let (password, controller, agent) =
            (Password::new(digits), Identity::new(b"winbench controller"), Identity::new(b"winbench agent"));
        let (state, message) = match side {
            Side::Controller => Spake2::<Ed25519Group>::start_a(&password, &controller, &agent),
            Side::Agent => Spake2::<Ed25519Group>::start_b(&password, &controller, &agent),
        };
        Self { state, message }
    }

    pub fn finish(self, message: &[u8], controller: &Id, agent: &Id) -> Result<Shared> {
        let key = self.state.finish(message).map_err(|e| anyhow!("pairing failed: {e}"))?;
        Ok(Shared { key, bound: format!("{} {}", controller.0, agent.0) })
    }
}

/// What both sides know if both had the same code. It proves the two certificates too, so that
/// nobody can sit between them with their own.
pub struct Shared {
    key: Vec<u8>,
    bound: String,
}

impl Shared {
    fn mac(&self, side: Side) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).ok().context("bad key")?;
        mac.update(match side {
            Side::Controller => b"controller ",
            Side::Agent => b"agent ",
        });
        mac.update(self.bound.as_bytes());
        Ok(mac)
    }
    pub fn prove(&self, side: Side) -> Result<Vec<u8>> {
        Ok(self.mac(side)?.finalize().into_bytes().to_vec())
    }
    pub fn check(&self, side: Side, proof: &[u8]) -> Result<()> {
        self.mac(side)?.verify_slice(proof).ok().context("the code is wrong")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meet(typed: &str, seen_by_controller: &str) -> Result<()> {
        let (controller, agent) = (Id("c".into()), Id("a".into()));
        let (a, b) = (Half::new(Side::Controller, typed), Half::new(Side::Agent, "12345678"));
        let (to_agent, to_controller) = (a.message.clone(), b.message.clone());
        let a = a.finish(&to_controller, &controller, &Id(seen_by_controller.into()))?;
        let b = b.finish(&to_agent, &controller, &agent)?;
        a.check(Side::Agent, &b.prove(Side::Agent)?)?;
        b.check(Side::Controller, &a.prove(Side::Controller)?)
    }

    #[test]
    fn the_same_code_pairs() -> Result<()> {
        meet("12345678", "a")
    }

    #[test]
    fn a_wrong_code_or_somebody_between_does_not() {
        assert!(meet("12345679", "a").is_err());
        assert!(meet("12345678", "somebody else").is_err());
    }

    #[test]
    fn a_code_has_three_tries() -> Result<()> {
        let mut code = Code::new()?;
        assert_eq!(digits(&code.shown())?.len(), 8);
        assert_eq!((0..5).filter(|_| code.take().is_some()).count(), 3);
        Ok(())
    }
}
