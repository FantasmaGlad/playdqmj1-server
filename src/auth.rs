use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, VerifyingKey};
use playdqmj1_core::proto::{
    ALG_MASK_ED25519, CHALLENGE_NONCE_LEN, ClientAuth, KeyId, Nickname, PUBLIC_KEY_LEN, ProtoError,
    SIGNATURE_LEN, ServerHello, SignatureAlgorithm, SignatureVerifier, verify_client_auth,
};

use crate::error::ServerError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Player {
    pub key_id: KeyId,
    pub public_key: [u8; PUBLIC_KEY_LEN],
    pub alg: SignatureAlgorithm,
    pub nickname: Nickname,
}

impl From<&ClientAuth> for Player {
    fn from(auth: &ClientAuth) -> Self {
        Self {
            key_id: auth.key_id,
            public_key: auth.public_key,
            alg: auth.alg,
            nickname: auth.nickname,
        }
    }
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
pub struct AuthChallenge {
    pub nonce: [u8; CHALLENGE_NONCE_LEN],
    pub server_time_s: u64,
    pub expires_at_s: u64,
    pub pow_difficulty: u8,
}

impl AuthChallenge {
    pub fn generate(ttl_secs: u64, pow_difficulty: u8) -> Result<Self, ServerError> {
        let mut nonce = [0u8; CHALLENGE_NONCE_LEN];
        fill_random_bytes(&mut nonce)?;
        let now_s = unix_timestamp_secs();
        Ok(Self {
            nonce,
            server_time_s: now_s,
            expires_at_s: now_s.saturating_add(ttl_secs),
            pow_difficulty,
        })
    }

    pub const fn to_server_hello(&self, rules_digest: [u8; 32]) -> ServerHello {
        ServerHello {
            challenge_nonce: self.nonce,
            rules_digest,
            server_time_s: self.server_time_s,
            expires_at_s: self.expires_at_s,
            pow_difficulty: self.pow_difficulty,
            supported_alg_mask: ALG_MASK_ED25519,
        }
    }

    pub fn verify_response(&self, now_s: u64, auth: &ClientAuth) -> Result<(), ProtoError> {
        if now_s > self.expires_at_s {
            return Err(ProtoError::SignatureRejected);
        }
        verify_client_auth(
            &self.nonce,
            self.expires_at_s,
            self.pow_difficulty,
            auth,
            &Ed25519Verifier,
        )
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

pub fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
