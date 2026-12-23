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

    pub fn draw_digest_key() -> Result<DigestKey, ServerError> {
        let mut key = [0; DIGEST_KEY_LEN];
        fill_random_bytes(&mut key)?;
        Ok(DigestKey(key))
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
    fn each_digest_key_is_drawn_apart_and_no_secret_is_described() -> Result<(), ServerError> {
        let drawn = [
            MatchSecrets::draw_digest_key()?,
            MatchSecrets::draw_digest_key()?,
        ];
        assert_ne!(drawn[0].0, drawn[1].0);
        assert!(drawn.iter().all(|key| key.0 != [0; DIGEST_KEY_LEN]));
        let secrets = MatchSecrets::new([7; SEED_LEN], drawn[0]);
        assert_eq!(format!("{secrets:?}"), "MatchSecrets(..)");
        Ok(())
    }
}
