//! Blob model for `PostgreSQL` database operations.
//!
//! A blob is a content-addressed lump of stored bytes. It is shared: two
//! documents, reports, or intermediates with identical bytes point at the same
//! blob, and `ref_count` tracks how many references it has. The reaper purges a
//! blob's backing object once `ref_count` reaches zero; retention is enforced by
//! each referrer releasing its reference when its window passes.

use diesel::prelude::*;
use jiff_diesel::Timestamp;
use uuid::Uuid;

use crate::schema::workspace_blobs;

/// A content-addressed, shared, ref-counted lump of stored bytes.
#[derive(Debug, Clone, PartialEq, Eq, Queryable, Selectable, Identifiable)]
#[diesel(table_name = workspace_blobs)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct Blob {
    /// Unique blob identifier.
    pub id: Uuid,
    /// Workspace the blob's bytes belong to (dedup is scoped per workspace).
    pub workspace_id: Uuid,
    /// SHA-256 of the bytes (32 bytes); the content address.
    pub content_hash: Vec<u8>,
    /// Size of the bytes in the store.
    pub file_size_bytes: i64,
    /// Object-store path the bytes live at.
    pub storage_path: String,
    /// Object-store bucket the bytes live in.
    pub storage_bucket: String,
    /// The engine's 32-byte digest of a report or intermediates blob, checked
    /// when the blob is read back. `None` for blobs the engine does not read
    /// back (documents, avatars).
    pub audit_digest: Option<Vec<u8>>,
    /// Number of live references to this blob. The reaper reclaims the object
    /// once this reaches zero.
    pub ref_count: i32,
    /// When the blob was created.
    pub created_at: Timestamp,
    /// When the blob was claimed for purge. Once set the blob no longer
    /// deduplicates, so a claim can be committed before its object is deleted.
    /// `None` means the blob is still live.
    pub purged_at: Option<Timestamp>,
    /// When the backing object was confirmed removed from the store. `None` on a
    /// claimed blob means the delete is still pending and reconcile will retry it.
    pub reclaimed_at: Option<Timestamp>,
}

/// Data for creating a new blob.
///
/// `ref_count` is not set here: a blob is inserted at zero and incremented by the
/// same transaction that records the first reference, so a blob never briefly
/// looks live before its referrer exists.
#[derive(Debug, Default, Clone, Insertable)]
#[diesel(table_name = workspace_blobs)]
#[diesel(check_for_backend(diesel::pg::Pg))]
#[must_use]
pub struct NewBlob {
    /// Workspace ID (required).
    pub workspace_id: Uuid,
    /// SHA-256 of the bytes (32 bytes).
    pub content_hash: Vec<u8>,
    /// Size of the bytes.
    pub file_size_bytes: i64,
    /// Object-store path.
    pub storage_path: String,
    /// Object-store bucket.
    pub storage_bucket: String,
    /// The engine's 32-byte digest of a report or intermediates blob; `None` for
    /// other blobs.
    pub audit_digest: Option<Vec<u8>>,
}

impl NewBlob {
    /// A minimal blob for `workspace_id`, for tests.
    ///
    /// Supplies the required storage fields and a valid 32-byte hash unique to
    /// this call, so each test blob is distinct and does not dedup onto another.
    #[cfg(any(feature = "test_util", test))]
    pub fn test(workspace_id: Uuid) -> Self {
        let id = Uuid::now_v7();
        let mut content_hash = vec![0u8; 32];
        content_hash[..16].copy_from_slice(id.as_bytes());
        Self {
            workspace_id,
            content_hash,
            file_size_bytes: 1024,
            storage_path: format!("test/{}", id.simple()),
            storage_bucket: "test-bucket".to_owned(),
            ..Default::default()
        }
    }
}
