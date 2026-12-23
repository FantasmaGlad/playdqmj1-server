use std::fmt;

use playdqmj1_core::proto::{DIGEST_KEY_LEN, DigestKey, SEED_LEN};

use crate::auth::fill_random_bytes;
use crate::error::ServerError;

#[derive(Clone, Copy)]
pub struct MatchSecrets {
    pub(super) seed: [u8; SEED_LEN],
    pub(super) digest_key: DigestKey,
}

impl MatchSecrets {
    pub const fn new(seed: [u8; SEED_LEN], digest_key: DigestKey) -> Self {
        Self { seed, digest_key }
    }

    pub fn draw() -> Result<Self, ServerError> {
        let (mut seed, mut digest_key) = ([0; SEED_LEN], [0; DIGEST_KEY_LEN]);
        fill_random_bytes(&mut seed)?;
        fill_random_bytes(&mut digest_key)?;
        Ok(Self::new(seed, DigestKey(digest_key)))
    }
}

impl fmt::Debug for MatchSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MatchSecrets(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_secret_is_drawn_apart_and_never_described() -> Result<(), ServerError> {
        let drawn = [MatchSecrets::draw()?, MatchSecrets::draw()?];
        let [first, second] = drawn;
        let secrets = [
            first.seed,
            first.digest_key.0,
            second.seed,
            second.digest_key.0,
        ];
        for (index, secret) in secrets.iter().enumerate() {
            assert_ne!(*secret, [0; SEED_LEN]);
            assert!(!secrets[..index].contains(secret));
        }
        assert_eq!(format!("{first:?}"), "MatchSecrets(..)");
        Ok(())
    }
}
