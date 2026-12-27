//! Explicit owner-selected local offline profile. No environment discovery,
//! credential collection, network, Docker invocation or user config by default.
use crate::supervisor::{FactoryError, OfflineFactory};
use serde::Deserialize;
use std::{
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
const MAX_PROFILE: u64 = 16 << 10;
const PROFILE_VERSION: u16 = 1;

fn legacy_v1() -> u16 {
    // Do not change this when a future named schema is introduced.
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    Read,
    Invalid,
    UnsupportedVersion,
    Factory,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineProfile {
    // Existing named, unversioned objects are precisely legacy v1.
    // Only absence defaults; explicit null, strings and floats are invalid.
    #[serde(default = "legacy_v1")]
    schema_version: u16,
    name: String,
    docker: PathBuf,
    private_config: PathBuf,
    image: String,
    entrypoint: String,
    args: Vec<String>,
}
impl OfflineProfile {
    /// Explicit trusted local profile path. Final symlink/nonregular files
    /// refused; trusted owner directory/namespace (not peer-supplied).
    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let meta = std::fs::symlink_metadata(path).map_err(|_| ProfileError::Read)?;
        if !meta.is_file() || meta.len() > MAX_PROFILE {
            return Err(ProfileError::Invalid);
        }
        let mut file = File::open(path).map_err(|_| ProfileError::Read)?;
        let opened = file.metadata().map_err(|_| ProfileError::Read)?;
        if !opened.is_file() || !same_meta(&meta, &opened) {
            return Err(ProfileError::Invalid);
        }

        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_PROFILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ProfileError::Read)?;
        if bytes.len() as u64 > MAX_PROFILE
            || bytes.len() as u64 != opened.len()
            || !same_meta(&opened, &file.metadata().map_err(|_| ProfileError::Read)?)
        {
            return Err(ProfileError::Invalid);
        }
        // Serde's derive also accepts positional arrays for a struct.
        // Profiles are a named JSON object contract, not an argv-like array.
        if bytes
            .iter()
            .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            != Some(&b'{')
        {
            return Err(ProfileError::Invalid);
        }
        let profile: Self = serde_json::from_slice(&bytes).map_err(|_| ProfileError::Invalid)?;
        if profile.schema_version != PROFILE_VERSION {
            return Err(ProfileError::UnsupportedVersion);
        }
        if profile.name.is_empty()
            || profile.name.len() > 64
            || !profile
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ProfileError::Invalid);
        }
        // Pure local validation; factory's Docker preflight only on explicit
        // user start. A new one-use factory is built for each deliberate turn.
        profile.factory().map_err(|_| ProfileError::Factory)?;
        Ok(profile)
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn factory(&self) -> Result<OfflineFactory, FactoryError> {
        OfflineFactory::new(
            &self.docker,
            &self.private_config,
            &self.image,
            &self.entrypoint,
            &self.args,
        )
    }
}

fn same_meta(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    (
        a.dev(),
        a.ino(),
        a.len(),
        a.mtime(),
        a.mtime_nsec(),
        a.ctime(),
        a.ctime_nsec(),
    ) == (
        b.dev(),
        b.ino(),
        b.len(),
        b.mtime(),
        b.mtime_nsec(),
        b.ctime(),
        b.ctime_nsec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    #[test]
    fn strict_explicit_profile_rejects_unknown_fields_and_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "axon-profile-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&root).unwrap();
        let cfg = root.join("docker-config");
        std::fs::create_dir(&cfg).unwrap();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = root.join("profile.json");
        let mut json = serde_json::json!({"name":"offline","docker":"/usr/bin/docker","private_config":cfg,
            "image":format!("sha256:{}","a".repeat(64)),"entrypoint":"/probe","args":["acp"]});
        std::fs::write(&file, json.to_string()).unwrap();
        assert_eq!(OfflineProfile::load(&file).unwrap().name(), "offline");
        let legacy_bytes = std::fs::read(&file).unwrap();
        assert_eq!(OfflineProfile::load(&file).unwrap().schema_version, 1);
        assert_eq!(std::fs::read(&file).unwrap(), legacy_bytes);

        json["schema_version"] = serde_json::json!(1);
        let explicit = format!(" \r\n{}\n", json);
        std::fs::write(&file, &explicit).unwrap();
        assert_eq!(OfflineProfile::load(&file).unwrap().name(), "offline");
        assert_eq!(std::fs::read(&file).unwrap(), explicit.as_bytes());
        for version in [0, 2, 65535] {
            json["schema_version"] = serde_json::json!(version);
            std::fs::write(&file, json.to_string()).unwrap();
            assert!(matches!(
                OfflineProfile::load(&file),
                Err(ProfileError::UnsupportedVersion)
            ));
        }
        for value in [
            serde_json::json!(null),
            serde_json::json!("1"),
            serde_json::json!(1.0),
            serde_json::json!(-1),
            serde_json::json!(65536),
            serde_json::json!(true),
        ] {
            json["schema_version"] = value;
            std::fs::write(&file, json.to_string()).unwrap();
            assert!(matches!(
                OfflineProfile::load(&file),
                Err(ProfileError::Invalid)
            ));
        }
        json["schema_version"] = serde_json::json!(1);
        let duplicate = format!("{{\"schema_version\":2,{}", &json.to_string()[1..]);
        std::fs::write(&file, duplicate).unwrap();
        assert!(matches!(
            OfflineProfile::load(&file),
            Err(ProfileError::Invalid)
        ));
        let positional = serde_json::json!([
            1,
            "offline",
            "/usr/bin/docker",
            cfg,
            format!("sha256:{}", "a".repeat(64)),
            "/probe",
            ["acp"]
        ]);
        std::fs::write(&file, positional.to_string()).unwrap();
        assert!(matches!(
            OfflineProfile::load(&file),
            Err(ProfileError::Invalid)
        ));
        std::fs::write(&file, json.to_string()).unwrap();
        let link = root.join("link");
        symlink(&file, &link).unwrap();
        assert!(matches!(
            OfflineProfile::load(&link),
            Err(ProfileError::Invalid)
        ));
        json["api_key"] = serde_json::json!("synthetic");
        std::fs::write(&file, json.to_string()).unwrap();
        assert!(matches!(
            OfflineProfile::load(&file),
            Err(ProfileError::Invalid)
        ));
        std::fs::write(&file, vec![b' '; (MAX_PROFILE + 1) as usize]).unwrap();
        assert!(matches!(
            OfflineProfile::load(&file),
            Err(ProfileError::Invalid)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }
}
