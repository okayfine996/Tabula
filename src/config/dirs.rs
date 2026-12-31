//! Where Tabula keeps its files.
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;

#[cfg(test)]
static WORKSPACE: AtomicU64 = AtomicU64::new(0);

/// Serialized UI tests need fresh connections and drafts even when Cargo
/// runs them in one process. Background tasks see the same path as the UI.
#[cfg(test)]
pub(crate) fn start_test_workspace() {
    WORKSPACE.fetch_add(1, Ordering::Relaxed);
}

/// The directories of the application, or `None` if the system does not name a home directory.
#[cfg(not(test))]
pub(crate) fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "Tabula", "Tabula")
}

/// Tests get a temporary directory for each process, so they cannot reach the files of the user.
#[cfg(test)]
pub(crate) fn project_dirs() -> Option<ProjectDirs> {
    use std::sync::OnceLock;

    static ROOT: OnceLock<Option<tempfile::TempDir>> = OnceLock::new();
    let root = ROOT.get_or_init(|| tempfile::tempdir().ok()).as_ref()?;
    ProjectDirs::from_path(
        root.path()
            .join(WORKSPACE.load(Ordering::Relaxed).to_string()),
    )
}

/// Where agents on this computer share their skills.
#[cfg(not(test))]
pub(crate) fn skills_dir() -> Option<PathBuf> {
    let home = directories::BaseDirs::new()?;
    Some(home.home_dir().join(".agents").join("skills"))
}

#[cfg(test)]
pub(crate) fn skills_dir() -> Option<PathBuf> {
    Some(project_dirs()?.data_dir().join("skills"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_keep_the_files_of_tests_away_from_the_user() {
        let dirs = project_dirs();
        let real = ProjectDirs::from("dev", "Tabula", "Tabula");
        assert!(dirs.is_some());
        assert_ne!(
            dirs.as_ref().map(|dirs| dirs.config_dir().to_owned()),
            real.as_ref().map(|dirs| dirs.config_dir().to_owned())
        );
        let root = std::env::temp_dir();
        assert!(dirs.is_some_and(|dirs| dirs.data_dir().starts_with(root)));
    }
}
