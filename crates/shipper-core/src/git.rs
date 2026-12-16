//! Read Git context and check the working tree.
//!
//! Add `shipper-core` as a direct dependency for these helpers. The
//! `shipper` install crate does not re-export this module.
//!
//! This example reads the current directory. When running elsewhere, pass
//! the workspace root to [`collect_git_context_at`](crate::git::collect_git_context_at).
//! A source archive may lack Git context, and a new repository may have no
//! commits yet.
//!
//! ```
//! use shipper_core::git::collect_git_context_at;
//! use std::path::Path;
//!
//! let workspace = Path::new(".");
//! let context = collect_git_context_at(workspace);
//! match context.as_ref().and_then(|git| git.short_commit()) {
//!     Some(commit) => println!("Workspace commit {commit}"),
//!     None => println!("Workspace commit unavailable"),
//! }
//! ```

pub use crate::ops::git::{
    collect_git_context, collect_git_context_at, ensure_git_clean, is_git_clean,
};
