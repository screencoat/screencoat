//! A new file belongs to this operation only after exclusive creation.
//! Unlike atomic replacement, collisions must leave the existing file intact.
use std::{fs::File, io, path::Path};

struct Unfinished<'a>(&'a Path);
impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(self.0)
            && err.kind() != io::ErrorKind::NotFound
        {
            log::warn!("cleanup failed for {}: {err}", self.0.display());
        }
    }
}

/// Return false on a name collision. The callback owns the handle so Windows
/// closes it before cleanup, including during unwinding.
pub(crate) fn create(
    path: &Path,
    write: impl FnOnce(File) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let file = match File::create_new(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let guard = Unfinished(path);
    write(file)?;
    std::mem::forget(guard);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collisions_preserve_contents_and_failed_writes_clean_up() {
        let path = std::env::temp_dir().join(format!(
            "snapit-create-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(create(&path, |_| anyhow::bail!("write failed")).is_err());
        assert!(!path.exists());
        assert!(
            create(&path, |mut file| {
                use std::io::Write as _;
                file.write_all(b"first")?;
                Ok(())
            })
            .unwrap()
        );
        assert!(!create(&path, |_| panic!("collision must not run writer")).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        std::fs::remove_file(path).unwrap();
    }
}
