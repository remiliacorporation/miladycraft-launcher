use anyhow::{Context, Result, anyhow, bail};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use ss_types::ChannelPointerV1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeypairHex {
    pub public_key_hex: String,
    pub secret_key_hex: String,
}

pub fn generate_keypair() -> KeypairHex {
    let signing = SigningKey::generate(&mut OsRng);
    let verifying = signing.verifying_key();
    KeypairHex {
        public_key_hex: hex::encode(verifying.as_bytes()),
        secret_key_hex: hex::encode(signing.to_bytes()),
    }
}

pub fn public_key_from_secret(secret_key_hex: &str) -> Result<String> {
    let secret_bytes = hex::decode(secret_key_hex.trim()).context("invalid secret key hex")?;
    let key_array: [u8; 32] = secret_bytes
        .try_into()
        .map_err(|_| anyhow!("Ed25519 secret key must be 32 bytes (64 hex chars)"))?;
    let signing = SigningKey::from_bytes(&key_array);
    Ok(hex::encode(signing.verifying_key().as_bytes()))
}

pub fn sign_pointer(pointer: &mut ChannelPointerV1, secret_key_hex: &str) -> Result<String> {
    let secret_bytes = hex::decode(secret_key_hex.trim()).context("invalid secret key hex")?;
    let key_array: [u8; 32] = secret_bytes
        .try_into()
        .map_err(|_| anyhow!("Ed25519 secret key must be 32 bytes (64 hex chars)"))?;
    let signing = SigningKey::from_bytes(&key_array);
    let payload = pointer.signing_payload();
    let sig: Signature = signing.sign(&payload);
    let sig_hex = hex::encode(sig.to_bytes());
    pointer.signature_ed25519 = Some(sig_hex.clone());
    Ok(sig_hex)
}

pub fn verify_pointer(pointer: &ChannelPointerV1, public_key_hex: &str) -> Result<()> {
    let sig_hex = pointer
        .signature_ed25519
        .as_deref()
        .ok_or_else(|| anyhow!("channel pointer is unsigned"))?;
    let pub_bytes = hex::decode(public_key_hex.trim()).context("invalid public key hex")?;
    let pub_array: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| anyhow!("Ed25519 public key must be 32 bytes (64 hex chars)"))?;
    let verifying = VerifyingKey::from_bytes(&pub_array).context("invalid Ed25519 public key")?;
    let sig_bytes = hex::decode(sig_hex.trim()).context("invalid signature hex")?;
    let sig_array: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| anyhow!("Ed25519 signature must be 64 bytes (128 hex chars)"))?;
    let sig = Signature::from_bytes(&sig_array);
    let payload = pointer.signing_payload();
    verifying
        .verify(&payload, &sig)
        .map_err(|_| anyhow!("channel pointer Ed25519 signature verification failed"))?;
    Ok(())
}

/// Verifies monotonic sequence number to protect players from silent downgrade attacks.
pub fn check_anti_rollback(
    pointer: &ChannelPointerV1,
    current_seq: u64,
    allow_downgrade: bool,
) -> Result<()> {
    if !allow_downgrade && current_seq > 0 && pointer.seq < current_seq {
        bail!(
            "refusing pack rollback on channel '{}': installed seq {} > remote seq {}",
            pointer.channel,
            current_seq,
            pointer.seq
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ss_types::pack::CHANNEL_POINTER_SCHEMA;

    #[test]
    fn ed25519_sign_and_verify_detects_tampering() {
        let kp = generate_keypair();
        let mut ptr = ChannelPointerV1 {
            schema: CHANNEL_POINTER_SCHEMA.to_owned(),
            channel: "smp".to_owned(),
            seq: 12,
            published_at: "2026-12-07T00:00:00Z".to_owned(),
            pack_version: "1.6.0".to_owned(),
            manifest_sha256: "a".repeat(64),
            manifest_url: "https://update.miladycraft.net/manifests/aaa.json".to_owned(),
            min_launcher: Some("0.1.0".to_owned()),
            requires: Vec::new(),
            changelog_summary: None,
            signature_ed25519: None,
        };
        sign_pointer(&mut ptr, &kp.secret_key_hex).unwrap();
        verify_pointer(&ptr, &kp.public_key_hex).unwrap();

        let mut tampered = ptr.clone();
        tampered.seq = 13;
        assert!(verify_pointer(&tampered, &kp.public_key_hex).is_err());
    }
}
