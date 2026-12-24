#![allow(missing_docs)]
//! Windows system integration for LDoDNS.
//!
//! This is the only crate that directly calls Windows APIs. The module body is
//! trimmed to the Windows path.
#![allow(unsafe_code)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::field_reassign_with_default,
    clippy::useless_conversion,
    clippy::permissions_set_readonly_false,
    clippy::ptr_arg,
    clippy::manual_dangling_ptr,
    clippy::too_many_arguments,
    clippy::doc_markdown,
    dead_code
)]

pub mod autostart;
mod platform_impl;
use platform_impl as platform;

pub use autostart::*;
pub use platform_impl::*;
