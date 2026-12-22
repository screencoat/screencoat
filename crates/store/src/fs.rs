use std::path::Path;

use anyhow::{Context as _, Result};

/// Write via a sibling temp file and rename, so readers never see a torn file.
pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    screencoat_core::atomic_write(path, |writer| {
        writer.write_all(contents)?;
        #[cfg(test)]
        if BLOCKED_PATH.with_borrow(|blocked| blocked.as_deref() == Some(path)) {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
        }
        Ok(())
    })
}

// Fail after buffering, before publication. Scope the fault to one destination
// and test thread so parallel tests and candidate cleanup are unaffected.
#[cfg(test)]
thread_local! {
    static BLOCKED_PATH: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn block_writes(path: &Path) -> impl Drop + use<> {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            BLOCKED_PATH.set(None);
        }
    }
    assert!(BLOCKED_PATH.replace(Some(path.to_owned())).is_none());
    Guard
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_create_parents_and_leave_unrelated_temp_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("nested/config.toml");
        write_atomic(&config, b"old").unwrap();
        let sibling = config.with_extension("tmp");
        std::fs::write(&sibling, b"other").unwrap();
        write_atomic(&config, b"new").unwrap();
        assert_eq!(std::fs::read(config).unwrap(), b"new");
        assert_eq!(std::fs::read(sibling).unwrap(), b"other");
    }
}
