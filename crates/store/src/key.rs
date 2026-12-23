use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
use std::fmt;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

// Écrits dans tous les packs existants par leur effet : ne jamais changer ces deux textes.
const CONTEXT_ENCRYPTION: &str = "arcmail.store v1 2026-12-21 chiffrement des trames";
const CONTEXT_MAC: &str = "arcmail.store v1 2026-12-21 authentification des en-tetes";

/// Clé d'un client, fournie en clair par l'appelant. Effacée de la mémoire à la destruction.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct TenantKey([u8; 32]);

impl TenantKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for TenantKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TenantKey(***)")
    }
}

/// Sous-clés d'un client. Une clé par usage : la clé reçue ne sert jamais directement.
pub(crate) struct Keys {
    pub cipher: XChaCha20Poly1305,
    mac: Zeroizing<[u8; 32]>,
}

impl Keys {
    pub fn derive(key: &TenantKey) -> Self {
        let encryption = Zeroizing::new(blake3::derive_key(CONTEXT_ENCRYPTION, &key.0));
        let cipher_key: &Key = (&*encryption).into();
        Self {
            cipher: XChaCha20Poly1305::new(cipher_key),
            mac: Zeroizing::new(blake3::derive_key(CONTEXT_MAC, &key.0)),
        }
    }

    /// `blake3::Hash` se compare en temps constant.
    pub fn mac(&self, data: &[u8]) -> blake3::Hash {
        blake3::keyed_hash(&self.mac, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_key() {
        let shown = format!("{:?}", TenantKey::from_bytes([0xAB; 32]));
        assert_eq!(shown, "TenantKey(***)");
    }
}
