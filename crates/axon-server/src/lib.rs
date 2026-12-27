//! Host-side security primitives and bounded Linux localhost preview.
//! No public listener or production identity provider.
#[cfg(target_os = "linux")]
pub mod auth;
#[cfg(target_os = "linux")]
pub mod workspace;

#[cfg(target_os = "linux")]
pub mod owner_file;
#[cfg(target_os = "linux")]
pub mod preview;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod harness;
