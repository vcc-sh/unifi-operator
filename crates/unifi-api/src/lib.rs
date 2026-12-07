#![doc = include_str!("../README.md")]

// `pub mod types` (progenitor) and `pub mod op` (our generator), both from the vendored OpenAPI
// document; see `build.rs`. Everything in `types` mirrors the document one to one; type names are
// the schema titles with spaces removed. `op` has one struct per operation, named after its
// `operationId`.
include!(concat!(env!("OUT_DIR"), "/codegen.rs"));

mod client;
mod error;
mod operation;
mod page;
pub mod redact;
mod retry;

pub use client::{
    ApiKey, Client, ClientBuilder, ConsoleAddress, DEFAULT_TIMEOUT, INTEGRATION_PATH,
};
pub use error::{Error, Result};
pub use operation::{Decode, Encode, Operation, Paged};
pub use page::{MAX_PAGE_SIZE, Page, PageParts};
pub use redact::Secret;
/// The HTTP method type of [`Operation::METHOD`], re-exported so an `Operation` can be
/// implemented without a direct reqwest dependency.
pub use reqwest::Method;
/// The HTTP status type in [`Error`], so callers need no reqwest dependency of their own.
pub use reqwest::StatusCode;
/// The metrics crate whose `Metrics` handle [`ClientBuilder::metrics`] takes, re-exported so callers
/// do not need a matching dependency.
pub use reqwest_metered;
pub use retry::RetryConfig;

/// Version of the OpenAPI document this crate was generated from.
pub const SPEC_VERSION: &str = "11.1.61";
