use anyhow::{Result, anyhow, ensure};
use ring::{
    aead, digest,
    rand::{SecureRandom, SystemRandom},
};

pub fn hash(raw: &str) -> String {
    hex::encode(digest::digest(&digest::SHA256, raw.as_bytes()))
}

pub fn encryption_key(config: Option<&str>) -> Result<[u8; 32]> {
    match config.filter(|s| !s.is_empty()) {
        Some(s) => Ok(hex::decode(s)?
            .try_into()
            .map_err(|_| anyhow!("Invalid token encryption key length"))?),
        None => random_bytes(),
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut data = [0; N];
    SystemRandom::new()
        .fill(&mut data)
        .map_err(|_| anyhow!("Random generator unavailable"))?;
    Ok(data)
}

pub struct IssuedToken {
    pub raw: String,
    pub encrypted: String,
    pub hash: String,
}

pub fn issue(id: i32, key_bytes: &[u8; 32]) -> Result<IssuedToken> {
    ensure!(id > 0, "Missing bot id");
    let raw = format!("{id}:{}", hex::encode(random_bytes::<32>()?));
    let iv = random_bytes::<12>()?;
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, key_bytes)
        .map_err(|_| anyhow!("Invalid encryption key"))?;
    let mut data = raw.as_bytes().to_vec();
    let tag = aead::LessSafeKey::new(key)
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(iv),
            aead::Aad::empty(),
            &mut data,
        )
        .map_err(|_| anyhow!("Token encryption failed"))?;
    Ok(IssuedToken {
        encrypted: format!(
            "{}:{}:{}",
            hex::encode(iv),
            hex::encode(tag),
            hex::encode(data)
        ),
        hash: hash(&raw),
        raw,
    })
}
