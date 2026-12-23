use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, VerifyingKey};
use playdqmj1_core::proto::{
    ALG_MASK_ED25519, AuthChallenge, CHALLENGE_NONCE_LEN, ClientAuth, KeyId, Nickname,
    PUBLIC_KEY_LEN, ProtoError, RULES_DIGEST_LEN, SIGNATURE_LEN, ServerHello, ServerName,
    SignatureAlgorithm, SignatureVerifier, Version, verify_client_auth,
};

use crate::error::ServerError;

const SERVER_VERSION: Version = Version {
    major: number(env!("CARGO_PKG_VERSION_MAJOR")),
    minor: number(env!("CARGO_PKG_VERSION_MINOR")),
    patch: number(env!("CARGO_PKG_VERSION_PATCH")),
};

const fn number(text: &str) -> u16 {
    match u16::from_str_radix(text, 10) {
        Ok(number) => number,
        Err(_) => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Player {
    pub key_id: KeyId,
    pub public_key: [u8; PUBLIC_KEY_LEN],
    pub alg: SignatureAlgorithm,
    pub nickname: Nickname,
}

#[derive(Debug, Clone, Copy)]
pub struct Ed25519Verifier;

impl SignatureVerifier for Ed25519Verifier {
    fn verify(
        &self,
        alg: SignatureAlgorithm,
        public_key: &[u8; PUBLIC_KEY_LEN],
        message: &[u8],
        signature: &[u8; SIGNATURE_LEN],
    ) -> bool {
        if alg != SignatureAlgorithm::Ed25519 {
            return false;
        }
        let Ok(verifying_key) = VerifyingKey::from_bytes(public_key) else {
            return false;
        };
        let sig = Signature::from_bytes(signature);
        verifying_key.verify_strict(message, &sig).is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginChallenge {
    pub terms: AuthChallenge,
    pub server_time_ms: u64,
}

impl LoginChallenge {
    pub fn generate(lifetime: Duration, pow_difficulty: u8) -> Result<Self, ServerError> {
        let mut nonce = [0u8; CHALLENGE_NONCE_LEN];
        fill_random_bytes(&mut nonce)?;
        let server_time_ms = unix_timestamp_ms();
        let lifetime_ms = u64::try_from(lifetime.as_millis()).unwrap_or(u64::MAX);
        Ok(Self {
            terms: AuthChallenge {
                nonce,
                expires_at_ms: server_time_ms.saturating_add(lifetime_ms),
                pow_difficulty,
            },
            server_time_ms,
        })
    }

    pub const fn hello(&self, rules_digest: [u8; RULES_DIGEST_LEN]) -> ServerHello {
        ServerHello {
            challenge_nonce: self.terms.nonce,
            rules_digest,
            server_time_ms: self.server_time_ms,
            expires_at_ms: self.terms.expires_at_ms,
            pow_difficulty: self.terms.pow_difficulty,
            supported_alg_mask: ALG_MASK_ED25519,
            server_version: SERVER_VERSION,
            capabilities: 0,
        }
    }

    pub fn verify(
        &self,
        server_name: &ServerName,
        now_ms: u64,
        auth: &ClientAuth,
    ) -> Result<Player, ProtoError> {
        verify_client_auth(server_name, &self.terms, now_ms, auth, &Ed25519Verifier)?;
        Ok(Player {
            key_id: auth.claims.key_id,
            public_key: auth.claims.public_key,
            alg: auth.claims.alg,
            nickname: auth.claims.nickname,
        })
    }
}

pub fn fill_random_bytes(dst: &mut [u8]) -> Result<(), ServerError> {
    getrandom::fill(dst).map_err(|e| ServerError::Entropy(format!("{e}")))
}

pub fn random_u32() -> Result<u32, ServerError> {
    let mut bytes = [0u8; 4];
    fill_random_bytes(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

pub fn unix_timestamp_secs() -> u64 {
    unix_timestamp_ms() / 1_000
}
