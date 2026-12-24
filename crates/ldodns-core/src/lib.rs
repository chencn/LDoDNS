#![allow(missing_docs)]
//! Core data types, configuration, paths, hosts management and certificates.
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
pub mod certs;
pub mod config;
pub mod hosts;
pub mod hosts_store;
pub mod paths;
pub mod runtime_log;
pub mod state;
