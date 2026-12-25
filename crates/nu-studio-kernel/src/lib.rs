//! Notebook kernel for Nushell.
//!
//! [`Kernel`] runs cells against one engine and keeps each result in a
//! [`HandleStore`]; [`Session`] puts a kernel on its own thread and answers
//! protocol [`Request`](nu_studio_protocol::Request)s from any thread.
//! [`conformance`] holds the checks every transport must pass.

pub mod conformance;
pub mod diagnostics;
pub mod kernel;
pub mod mime;
pub mod preview;
pub mod print;
pub mod session;
pub mod store;

pub use kernel::{Kernel, KernelOptions};
pub use session::{Client, Session};
pub use store::HandleStore;
