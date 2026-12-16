#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]

//! First-party S3-compatible blob storage.
//!
//! Holds Nvisy's own objects — uploaded files, detection reports, enrichment
//! intermediates, redacted output, and avatars — in a single S3 bucket, one
//! logical [`Bucket`] per key prefix. Built on `nvisy-object-store`'s
//! `object_store` client, so it targets AWS S3 or any S3-compatible server
//! (`RustFS`, `MinIO`, R2, …) by endpoint.
//!
//! Objects are already encrypted by the caller before they reach [`BlobStore`],
//! so the store only ever sees ciphertext.

mod client;
mod error;
mod key;

#[cfg(feature = "test_util")]
pub mod test_util;

pub use client::{BlobStore, GetObject, S3Config};
pub use error::{Error, Result};
pub use key::{
    AccountAvatarKey, Bucket, DocumentKey, IntermediateKey, ObjectKey, ReportKey,
    WorkspaceAvatarKey,
};
#[cfg(feature = "test_util")]
pub use test_util::TestBlobStore;
