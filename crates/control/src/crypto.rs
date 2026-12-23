use crate::{ControlError, Result};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use rand::{TryRng, rngs::SysRng};
use std::fmt;
use zeroize::Zeroizing;

/// Clé de 32 octets, effacée à la libération, jamais affichée.
#[derive(Clone)]
pub struct SecretKey(Zeroizing<[u8; 32]>);

impl SecretKey {
    pub(crate) fn random() -> Result<Self> {
        let mut key = Zeroizing::new([0u8; 32]);
        fill(&mut key[..])?;
        Ok(Self(key))
    }

    pub(crate) fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut key = Zeroizing::new([0u8; 32]);
        if bytes.len() != key.len() {
            return None;
        }
        key.copy_from_slice(bytes);
        Some(Self(key))
    }

    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }

    /// Sous-clé à usage unique : une même clé ne sert jamais directement à deux choses.
    pub(crate) fn derive(&self, context: &str) -> Self {
        let derived = Zeroizing::new(blake3::derive_key(context, &self.0[..]));
        Self(derived)
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(***)")
    }
}

/// Texte secret (jeton, forme de secours, réglage chiffré), effacé à la libération.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

pub(crate) fn fill(buf: &mut [u8]) -> Result<()> {
    SysRng.try_fill_bytes(buf).map_err(|_| ControlError::Random)
}

/// Données associées : chaque champ est préfixé de sa longueur, deux découpages différents ne
/// donnent jamais les mêmes octets.
pub(crate) fn aad(fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        out.extend_from_slice(&(field.len() as u64).to_le_bytes());
        out.extend_from_slice(field);
    }
    out
}

const FORMAT: u8 = 1;
const NONCE_LEN: usize = 24;

fn cipher(key: &SecretKey) -> Result<XChaCha20Poly1305> {
    XChaCha20Poly1305::new_from_slice(key.expose()).map_err(|_| ControlError::Decrypt)
}

/// Rend `[format][nonce 24][chiffré + étiquette]`.
pub(crate) fn seal(key: &SecretKey, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    fill(&mut nonce)?;
    let sealed = cipher(key)?
        .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad })
        .map_err(|_| ControlError::Invalid("contenu trop grand"))?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
    out.push(FORMAT);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub(crate) fn open(key: &SecretKey, sealed: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (&format, rest) = sealed.split_first().ok_or(ControlError::Decrypt)?;
    if format != FORMAT {
        return Err(ControlError::Decrypt);
    }
    let (nonce, body) = rest
        .split_at_checked(NONCE_LEN)
        .ok_or(ControlError::Decrypt)?;
    let nonce = XNonce::try_from(nonce).map_err(|_| ControlError::Decrypt)?;
    cipher(key)?
        .decrypt(&nonce, Payload { msg: body, aad })
        .map(Zeroizing::new)
        .map_err(|_| ControlError::Decrypt)
}
