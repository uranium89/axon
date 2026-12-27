//! Private transport test harness. No public listener or production identity provider.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod harness;
