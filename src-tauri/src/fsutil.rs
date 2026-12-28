//! Small filesystem helpers shared by the modules that persist state.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every write goes through `<path>.tmp`, so two at once for the same file
/// would write into, or rename away, each other's temporary file.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Write via a temporary file and rename, so an interrupted write leaves the
/// previous file intact instead of a half-written one that parses as empty.
///
/// std::fs::rename replaces the destination on every platform we ship
/// (MoveFileEx with MOVEFILE_REPLACE_EXISTING on Windows), so the old file
/// stays readable right up to the swap. On failure the previous file is still
/// on disk untouched — only the temp file needs clearing.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap();
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let result = std::fs::write(&tmp, contents).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Move a file that no longer parses to `<path>.damaged`, so starting over
/// with a fresh one doesn't destroy what might still be recovered by hand.
pub fn set_aside(path: &Path) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".damaged");
    std::fs::rename(path, PathBuf::from(name))
}
