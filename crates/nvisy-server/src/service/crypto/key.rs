//! Encryption key management.

use std::fmt;

use hkdf::Hkdf;
use nvisy_core::REDACTED;
#[cfg(test)]
use rand::Rng;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::error::{CryptoError, CryptoResult};

/// The size of an XChaCha20-Poly1305 key in bytes.
pub const KEY_SIZE: usize = 32;

/// Domain separation string for workspace key derivation.
const WORKSPACE_KEY_INFO: &[u8] = b"nvisy-workspace-encryption-key-v1";

/// A 256-bit encryption key for XChaCha20-Poly1305.
///
/// Its bytes are wiped when it, or any clone of it, is dropped, and its
/// `Debug` output is [`REDACTED`].
#[derive(Clone)]
pub struct EncryptionKey {
    bytes: Zeroizing<[u8; KEY_SIZE]>,
}

impl EncryptionKey {
    /// Creates a new encryption key from raw bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::InvalidKeyLength`] if the slice is not exactly 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> CryptoResult<Self> {
        if bytes.len() != KEY_SIZE {
            return Err(CryptoError::InvalidKeyLength);
        }
        // Copied straight into the wiped buffer, so no unwiped array of the
        // key is left on the stack.
        let mut key = Zeroizing::new([0u8; KEY_SIZE]);
        key.copy_from_slice(bytes);
        Ok(Self { bytes: key })
    }

    /// Generates a new random encryption key using a cryptographically secure RNG.
    #[cfg(test)]
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0u8; KEY_SIZE]);
        rand::rng().fill_bytes(bytes.as_mut());
        Self { bytes }
    }

    /// Returns the raw key bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; KEY_SIZE] {
        &self.bytes
    }

    /// Derives a workspace-specific encryption key using HKDF-SHA256.
    ///
    /// This creates a unique encryption key for each workspace by combining
    /// the master key with the workspace ID.
    #[must_use]
    pub fn derive_workspace_key(&self, workspace_id: Uuid) -> Self {
        let hkdf = Hkdf::<Sha256>::new(Some(workspace_id.as_bytes()), self.bytes.as_ref());

        let mut bytes = Zeroizing::new([0u8; KEY_SIZE]);
        hkdf.expand(WORKSPACE_KEY_INFO, bytes.as_mut())
            .expect("HKDF expand should not fail for 32-byte output");

        Self { bytes }
    }
}

impl fmt::Debug for EncryptionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptionKey")
            .field("bytes", &REDACTED)
            .finish()
    }
}

impl TryFrom<&[u8]> for EncryptionKey {
    type Error = CryptoError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        Self::from_bytes(bytes)
    }
}

impl TryFrom<Vec<u8>> for EncryptionKey {
    type Error = CryptoError;

    /// Reads the key from `bytes`, then wipes them.
    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        Self::from_bytes(&Zeroizing::new(bytes))
    }
}

impl AsRef<[u8]> for EncryptionKey {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_bytes_valid() {
        let bytes = [0u8; KEY_SIZE];
        let key = EncryptionKey::from_bytes(&bytes).unwrap();
        assert_eq!(key.as_bytes(), &bytes);
    }

    #[test]
    fn test_from_bytes_invalid_length() {
        let short = [0u8; 16];
        assert!(matches!(
            EncryptionKey::from_bytes(&short),
            Err(CryptoError::InvalidKeyLength)
        ));

        let long = [0u8; 64];
        assert!(matches!(
            EncryptionKey::from_bytes(&long),
            Err(CryptoError::InvalidKeyLength)
        ));
    }

    #[test]
    fn test_debug_redacts_key() {
        let key = EncryptionKey::generate();
        let debug = format!("{key:?}");
        assert!(debug.contains(REDACTED));
        assert!(!debug.contains(&format!("{:?}", key.as_bytes())));
    }

    #[test]
    fn test_derive_workspace_key_deterministic() {
        let master_key = EncryptionKey::generate();
        let workspace_id = Uuid::new_v4();

        let derived1 = master_key.derive_workspace_key(workspace_id);
        let derived2 = master_key.derive_workspace_key(workspace_id);

        assert_eq!(derived1.as_bytes(), derived2.as_bytes());
    }

    #[test]
    fn test_derive_workspace_key_different_workspaces() {
        let master_key = EncryptionKey::generate();
        let workspace1 = Uuid::new_v4();
        let workspace2 = Uuid::new_v4();

        let derived1 = master_key.derive_workspace_key(workspace1);
        let derived2 = master_key.derive_workspace_key(workspace2);

        assert_ne!(derived1.as_bytes(), derived2.as_bytes());
    }

    #[test]
    fn test_derive_workspace_key_different_masters() {
        let master1 = EncryptionKey::generate();
        let master2 = EncryptionKey::generate();
        let workspace_id = Uuid::new_v4();

        let derived1 = master1.derive_workspace_key(workspace_id);
        let derived2 = master2.derive_workspace_key(workspace_id);

        assert_ne!(derived1.as_bytes(), derived2.as_bytes());
    }

    #[test]
    fn test_derived_key_differs_from_master() {
        let master_key = EncryptionKey::generate();
        let workspace_id = Uuid::new_v4();

        let derived = master_key.derive_workspace_key(workspace_id);
        assert_ne!(derived.as_bytes(), master_key.as_bytes());
    }
}
