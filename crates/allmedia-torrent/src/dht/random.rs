//! Where random numbers come from.

use ring::rand::{SecureRandom, SystemRandom};

use crate::NoRandomBytes;

/// A source of random bytes, for ids, tokens and transaction ids.
///
/// [`SystemBytes`] is the one to use. Tests that have to run the same way
/// every time bring their own: any function that fills a slice will do.
pub trait RandomBytes {
    /// Fills `bytes`.
    fn fill(&mut self, bytes: &mut [u8]) -> Result<(), NoRandomBytes>;
}

/// The system's random number generator.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemBytes;

impl RandomBytes for SystemBytes {
    fn fill(&mut self, bytes: &mut [u8]) -> Result<(), NoRandomBytes> {
        SystemRandom::new().fill(bytes).map_err(|_| NoRandomBytes)
    }
}

impl<F: FnMut(&mut [u8])> RandomBytes for F {
    fn fill(&mut self, bytes: &mut [u8]) -> Result<(), NoRandomBytes> {
        self(bytes);
        Ok(())
    }
}

/// The source a node was given.
pub(super) struct Random(Box<dyn RandomBytes + Send>);

impl Random {
    pub(super) fn new(source: impl RandomBytes + Send + 'static) -> Self {
        Self(Box::new(source))
    }

    pub(super) fn bytes<const N: usize>(&mut self) -> Result<[u8; N], NoRandomBytes> {
        let mut bytes = [0; N];
        self.0.fill(&mut bytes)?;
        Ok(bytes)
    }
}
