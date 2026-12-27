//! Host-side security primitives and private transport tests.
//! No public listener or production identity provider.
#[cfg(target_os = "linux")]
pub mod auth;
#[cfg(target_os = "linux")]
pub mod workspace;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod harness;
