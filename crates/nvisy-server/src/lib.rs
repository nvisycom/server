#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]
// Axum handlers take their dependencies as typed extractor arguments, a
// signature the framework fixes, so a dependency-heavy one exceeds the argument
// limit by construction. A long function that does one thing reads better whole
// than split to satisfy a line count.
#![allow(clippy::too_many_arguments, clippy::too_many_lines)]

mod args;
mod error;

pub mod domain;
pub mod extract;
pub mod handler;
pub mod middleware;
pub mod response;
pub mod service;
pub mod worker;

#[cfg(feature = "test_util")]
pub mod test_util;

pub use crate::args::ServiceArgs;
pub use crate::error::{BoxedError, Error, ErrorKind, Result};
