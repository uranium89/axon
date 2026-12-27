//! Portable M0 smoke test shared by Node and the browser.
use axon_core::{Document, EditError};
mod remote;

// SAFETY: this crate owns the unique axon_edit_smoke export.
#[no_mangle]
pub extern "C" fn axon_edit_smoke() -> bool {
    let mut doc = Document::new("A界\r\n".into());
    let rev = doc.snapshot().0;
    doc.replace(rev, 1..4, "🦀").is_ok()
        && doc.replace(rev, 0..1, "") == Err(EditError::Stale)
        && doc.snapshot().1 == "A🦀\r\n"
}

#[test]
fn portable_edit() {
    assert!(axon_edit_smoke());
}
