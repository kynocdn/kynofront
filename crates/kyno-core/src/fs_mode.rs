//! Creation-only mode helpers for state directories (issue #482).

use std::path::Path;

/// Create a directory tree with mode `0750`.
///
/// The mode rides on the creating call; an existing directory keeps its
/// mode (`recursive(true)` is a no-op for it).
pub fn create_dir_0750(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o750);
    }
    builder.create(dir)
}

/// The `tokio::fs` counterpart of [`create_dir_0750`].
pub async fn create_dir_0750_async(dir: &Path) -> std::io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        builder.mode(0o750);
    }
    builder.create(dir).await
}
