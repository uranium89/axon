//! Explicit local owner file selection and no-clobber export. No wire commands.
use crate::{
    preview::MAX_PREVIEW_DOCUMENT,
    workspace::{CopyError, ReadError, WorkspaceRoot},
};
use std::{fs::File, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerFileError {
    Source(ReadError),
    Copy(CopyError),
    SamePath,
}
pub struct OwnerFile {
    pub(crate) root: Arc<WorkspaceRoot>,
    pub(crate) output: String,
    pub(crate) text: String,
}
impl OwnerFile {
    /// The caller must be the trusted terminal owner in a trusted local
    /// mount namespace. Browser input must never reach these arguments.
    pub fn open(root: File, source: &str, output: &str) -> Result<Self, OwnerFileError> {
        WorkspaceRoot::validate_copy_name(output).map_err(OwnerFileError::Copy)?;
        if source == output {
            return Err(OwnerFileError::SamePath);
        }
        let root =
            Arc::new(WorkspaceRoot::from_trusted_directory(root).map_err(OwnerFileError::Source)?);
        let snapshot = root
            .read(source, MAX_PREVIEW_DOCUMENT)
            .map_err(OwnerFileError::Source)?;
        Ok(Self {
            root,
            output: output.into(),
            text: snapshot.decoded.text,
        })
    }
}
