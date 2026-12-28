use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{OilError, Result};

/// Where `oil install` puts packages. Images bind /state/oil here, so
/// packages and the database below survive reboots and share /state snapshots.
pub const PACKAGE_ROOT: &str = "/opt/oil";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub install_date: i64,
    pub pinned: bool,
    /// Files written by the last install, relative to the package root.
    #[serde(default)]
    pub files: Vec<String>,
    /// An interrupted or failed repair must be retried even if all paths exist.
    #[serde(default)]
    pub repair_pending: bool,
}

/// The package root, honouring OIL_SYSTEM_PREFIX for staged roots.
pub fn package_root() -> Result<PathBuf> {
    crate::util::security::resolve_install_dest(None, Path::new(PACKAGE_ROOT))
}

fn state_path_in(root: &Path) -> PathBuf {
    root.join("var/lib/oil/installed.json")
}

pub struct InstallState {
    packages: HashMap<String, InstalledPackage>,
    /// Database file; always the one under the root it describes.
    path: PathBuf,
    _lock: Option<std::fs::File>,
}

impl InstallState {
    pub fn new() -> Result<Self> {
        Self::at(&package_root()?)
    }

    /// The database for packages installed under `root`.
    pub fn at(root: &Path) -> Result<Self> {
        let path = state_path_in(root);
        let packages = if path.try_exists()? {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str(&raw).map_err(|e| {
                crate::error::OilError::Install(format!(
                    "corrupt install state {}: {e}",
                    path.display()
                ))
            })?
        } else {
            if root == Path::new(PACKAGE_ROOT) {
                if let Some(home) = std::env::var_os("HOME") {
                    let legacy = PathBuf::from(home).join(".oil/installed.json");
                    if legacy.try_exists()? {
                        return Err(OilError::Install(format!(
                            "legacy inventory {} found; review a trusted copy, remove records for other destinations, then run oil system import-inventory FILE (or move the old inventory aside to start fresh)",
                            legacy.display()
                        )));
                    }
                }
            }
            HashMap::new()
        };
        Ok(Self {
            packages,
            path,
            _lock: None,
        })
    }

    /// Serialize writers before loading their snapshot, through extraction and save.
    pub fn at_locked(root: &Path) -> Result<Self> {
        let lock = Self::lock(root)?;
        let mut state = Self::at(root)?;
        state._lock = Some(lock);
        Ok(state)
    }

    fn lock(root: &Path) -> Result<std::fs::File> {
        let directory = root.join("var/lib/oil");
        std::fs::create_dir_all(&directory)?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("installed.lock"))?;
        lock.lock()?;
        // On first install, syncing installed.json's own parent alone would
        // not persist the newly created var/lib/oil path back to the root.
        if !state_path_in(root).try_exists()? {
            for parent in directory.ancestors().skip(1).take(3) {
                std::fs::File::open(parent)?.sync_all()?;
            }
        }
        Ok(lock)
    }

    pub fn import_inventory(root: &Path, source: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let lock = Self::lock(root)?;
        let path = state_path_in(root);
        if path.try_exists()? {
            return Err(OilError::Install("root inventory already exists".into()));
        }
        let file = std::fs::File::open(source)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != lock.metadata()?.uid() || meta.mode() & 0o022 != 0 {
            return Err(OilError::Install("use a trusted copy owned by the inventory owner and not writable by group or others".into()));
        }
        let mut packages: HashMap<String, InstalledPackage> = serde_json::from_reader(file)?;
        for (name, pkg) in &mut packages {
            if name.is_empty() || name != &pkg.name || pkg.version.is_empty() {
                return Err(OilError::Install("invalid legacy package identity".into()));
            }
            // Home inventories cannot attest to paths or completed writes in this root.
            pkg.files.clear();
            pkg.repair_pending = true;
        }
        Self {
            packages,
            path,
            _lock: Some(lock),
        }
        .save()
    }

    pub fn load(&self) -> Result<HashMap<String, InstalledPackage>> {
        Ok(self.packages.clone())
    }

    pub fn save(&self) -> Result<()> {
        let parent = self.path.parent().expect("database path has a parent");
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(file.as_file_mut(), &self.packages)?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|e| e.error)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub fn mark_installed(&mut self, name: &str, version: Option<&str>) {
        let version_str = version.unwrap_or_default();
        let install_date = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Some(pkg) = self.packages.get_mut(name) {
            pkg.version.clear();
            pkg.version.push_str(version_str);
            pkg.install_date = install_date;
            pkg.repair_pending = false;
        } else {
            let pkg = InstalledPackage {
                name: name.to_string(),
                version: version_str.to_string(),
                install_date,
                pinned: false,
                files: Vec::new(),
                repair_pending: false,
            };
            self.packages.insert(name.to_string(), pkg);
        }
    }

    pub fn mark_repair_pending(&mut self, name: &str) {
        if let Some(pkg) = self.packages.get_mut(name) {
            pkg.repair_pending = true;
        }
    }

    pub fn record_extraction(
        &mut self,
        name: &str,
        version: &str,
        root: &Path,
        extract: impl FnOnce() -> Result<Vec<PathBuf>>,
    ) -> Result<()> {
        // Roll forward to the intended version, even for an interrupted first install.
        self.mark_installed(name, Some(version));
        self.mark_repair_pending(name);
        self.save()?;
        let files = extract()?;
        self.set_files(name, root, &files);
        self.mark_installed(name, Some(version));
        self.save()
    }

    /// Record the files an install wrote (absolute paths under `root`).
    pub fn set_files(&mut self, name: &str, root: &Path, files: &[PathBuf]) {
        if let Some(pkg) = self.packages.get_mut(name) {
            pkg.files = files
                .iter()
                .filter_map(|f| f.strip_prefix(root).ok())
                .map(|f| f.to_string_lossy().into_owned())
                .collect();
        }
    }

    /// Installed packages with at least one recorded file missing from `root`,
    /// e.g. after /state was restored or a transaction was interrupted.
    pub fn broken_packages(&self, root: &Path) -> Vec<String> {
        let mut broken: Vec<String> = self
            .packages
            .values()
            .filter(|pkg| {
                pkg.repair_pending
                    || pkg
                        .files
                        .iter()
                        .any(|f| std::fs::symlink_metadata(root.join(f)).is_err())
            })
            .map(|pkg| pkg.name.clone())
            .collect();
        broken.sort();
        broken
    }

    pub fn remove(&mut self, name: &str) -> Result<()> {
        self.packages.remove(name);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.packages.clear();
    }

    pub fn get(&self, name: &str) -> Option<&InstalledPackage> {
        self.packages.get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::home_env_lock;

    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        original_home: Option<std::ffi::OsString>,
        original_prefix: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let lock = home_env_lock();
            let original_home = std::env::var_os("HOME");
            let original_prefix = std::env::var_os("OIL_SYSTEM_PREFIX");
            Self {
                _lock: lock,
                original_home,
                original_prefix,
            }
        }

        /// Point both HOME and the package root prefix at `dir`.
        fn isolate(&self, dir: &Path) {
            std::env::set_var("HOME", dir);
            std::env::set_var("OIL_SYSTEM_PREFIX", dir);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in [
                ("HOME", &self.original_home),
                ("OIL_SYSTEM_PREFIX", &self.original_prefix),
            ] {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn state_lives_under_the_package_root() -> Result<()> {
        // The database must sit next to the files it describes, under the
        // root that images bind from /state, not in RAM-backed $HOME.
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());
        std::env::set_var("HOME", temp_dir.path().join("ram-home"));

        assert_eq!(package_root()?, temp_dir.path().join("opt/oil"));
        let mut state = InstallState::new()?;
        state.mark_installed("pkg", Some("1.0"));
        state.save()?;
        assert!(temp_dir
            .path()
            .join("opt/oil/var/lib/oil/installed.json")
            .exists());
        assert!(!temp_dir.path().join("ram-home/.oil").exists());
        Ok(())
    }

    #[test]
    fn legacy_home_state_does_not_leak_into_staged_roots() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());
        let legacy = temp_dir.path().join(".oil");
        std::fs::create_dir_all(&legacy)?;
        std::fs::write(
            legacy.join("installed.json"),
            r#"{"old":{"name":"old","version":"1","install_date":0,"pinned":false}}"#,
        )?;

        let state = InstallState::new()?;
        assert!(state.get("old").is_none());
        state.save()?;
        assert!(InstallState::at(&temp_dir.path().join("another-root"))?
            .get("old")
            .is_none());
        assert!(std::fs::read_to_string(legacy.join("installed.json"))?.contains("old"));
        Ok(())
    }

    #[test]
    fn legacy_handoff_requires_trusted_input_and_repair() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("opt/oil");
        let legacy = dir.path().join("legacy.json");
        std::fs::write(
            &legacy,
            r#"{"old":{"name":"old","version":"1","install_date":0,"pinned":true,"files":["/untrusted"]}}"#,
        )?;
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o666))?;
        assert!(InstallState::import_inventory(&root, &legacy).is_err());
        assert!(!state_path_in(&root).exists());
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600))?;
        InstallState::import_inventory(&root, &legacy)?;
        let state = InstallState::at(&root)?;
        let old = state.get("old").unwrap();
        assert_eq!(old.version, "1");
        assert!(old.pinned && old.files.is_empty());
        assert_eq!(state.broken_packages(&root), ["old"]);
        assert!(InstallState::import_inventory(&root, &legacy).is_err());
        Ok(())
    }

    #[test]
    fn interrupted_writes_remain_pending_even_when_all_paths_exist() -> Result<()> {
        for previous in [None, Some("1"), Some("2")] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let path = root.join("tool");
            let mut state = InstallState::at_locked(root)?;
            if let Some(version) = previous {
                state.mark_installed("pkg", Some(version));
                state.set_files("pkg", root, std::slice::from_ref(&path));
                state.save()?;
            }
            let result = state.record_extraction("pkg", "2", root, || {
                let on_disk = InstallState::at(root)?;
                assert_eq!(on_disk.get("pkg").unwrap().version, "2");
                assert!(on_disk.get("pkg").unwrap().repair_pending);
                std::fs::write(&path, "partial")?;
                Err(OilError::Install("interrupted".into()))
            });
            assert!(result.is_err());
            drop(state);
            let mut retry = InstallState::at_locked(root)?;
            assert_eq!(retry.broken_packages(root), ["pkg"]);
            retry.record_extraction("pkg", "2", root, || {
                std::fs::write(&path, "complete")?;
                Ok(vec![path])
            })?;
            let saved = InstallState::at(root)?;
            assert!(saved.broken_packages(root).is_empty());
            assert_eq!(saved.get("pkg").unwrap().files, ["tool"]);
        }
        Ok(())
    }

    #[test]
    fn waiting_writer_loads_the_inventory_after_the_previous_writer_saves() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut first = InstallState::at_locked(root.path())?;
        first.mark_installed("first", Some("1"));
        let competing_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.path().join("var/lib/oil/installed.lock"))?;
        assert!(matches!(
            competing_lock.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));

        let next_root = root.path().to_path_buf();
        let next = std::thread::spawn(move || -> Result<()> {
            let mut second = InstallState::at_locked(&next_root)?;
            assert_eq!(second.get("first").unwrap().version, "1");
            second.mark_installed("second", Some("2"));
            second.save()
        });
        first.save()?;
        drop(first);
        next.join().expect("second writer")?;
        let saved = InstallState::at(root.path())?;
        assert_eq!(saved.get("first").unwrap().version, "1");
        assert_eq!(saved.get("second").unwrap().version, "2");
        Ok(())
    }

    #[test]
    fn broken_packages_lists_only_packages_with_missing_files() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());
        let root = temp_dir.path().join("root");
        std::fs::create_dir_all(root.join("usr/bin"))?;
        std::fs::write(root.join("usr/bin/ok"), "")?;
        std::os::unix::fs::symlink("ok", root.join("usr/bin/ok-link"))?;
        std::os::unix::fs::symlink("gone", root.join("usr/bin/dangling"))?;

        let mut state = InstallState::new()?;
        for name in ["intact", "half", "untracked", "linked"] {
            state.mark_installed(name, Some("1"));
        }
        state.set_files("intact", &root, &[root.join("usr/bin/ok")]);
        state.set_files(
            "half",
            &root,
            &[root.join("usr/bin/ok"), root.join("usr/bin/missing")],
        );
        // A dangling symlink is still the file the package installed.
        state.set_files(
            "linked",
            &root,
            &[root.join("usr/bin/ok-link"), root.join("usr/bin/dangling")],
        );
        assert_eq!(state.broken_packages(&root), vec!["half".to_string()]);
        Ok(())
    }

    #[test]
    fn test_install_state_new() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());

        let state = InstallState::new().expect("Failed to create new InstallState");
        assert!(
            state.packages.is_empty(),
            "New state should have empty packages"
        );
        Ok(())
    }

    #[test]
    fn test_install_state_rejects_corrupt_json() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());
        let oil_dir = temp_dir.path().join("opt/oil/var/lib/oil");
        std::fs::create_dir_all(&oil_dir).expect("create .oil");
        std::fs::write(oil_dir.join("installed.json"), "{not-json").expect("write corrupt state");

        match InstallState::new() {
            Err(crate::error::OilError::Install(msg)) => {
                assert!(
                    msg.contains("corrupt install state"),
                    "unexpected error: {msg}"
                );
            }
            Ok(_) => panic!("corrupt state must not load as empty"),
            Err(other) => panic!("Expected OilError::Install, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn test_install_state_save_load() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());

        let mut state = InstallState::new().expect("Failed to create new InstallState");
        state.mark_installed("pkg-a", Some("1.0.0"));
        state.mark_installed("pkg-b", None);
        state.save().expect("Failed to save state");

        let loaded_state = InstallState::new().expect("Failed to load InstallState");

        let pkg_a = loaded_state.get("pkg-a").expect("pkg-a should exist");
        assert_eq!(pkg_a.name, "pkg-a");
        assert_eq!(pkg_a.version, "1.0.0");

        let pkg_b = loaded_state.get("pkg-b").expect("pkg-b should exist");
        assert_eq!(pkg_b.name, "pkg-b");
        assert_eq!(pkg_b.version, "");
        Ok(())
    }

    #[test]
    fn test_install_state_operations() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());

        let mut state = InstallState::new().expect("Failed to create new InstallState");

        state.mark_installed("pkg-c", Some("2.0.0"));
        let pkg = state.get("pkg-c").expect("pkg-c should exist");
        assert_eq!(pkg.name, "pkg-c");
        assert_eq!(pkg.version, "2.0.0");

        state.mark_installed("pkg-c", Some("2.1.0"));
        let pkg = state
            .get("pkg-c")
            .expect("pkg-c should exist and be updated");
        assert_eq!(pkg.version, "2.1.0");

        state.remove("pkg-c").expect("Failed to remove pkg-c");
        assert!(state.get("pkg-c").is_none(), "pkg-c should be removed");

        state.mark_installed("pkg-d", Some("3.0.0"));
        state.clear();
        assert!(
            state.packages.is_empty(),
            "State should be empty after clear"
        );

        Ok(())
    }

    #[test]
    fn test_install_state_load_method() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());

        let mut state = InstallState::new().expect("Failed to create new InstallState");

        // Before adding anything
        let loaded = state.load().expect("Failed to load");
        assert!(loaded.is_empty());

        // Add some packages
        state.mark_installed("pkg-x", Some("1.0.0"));
        state.mark_installed("pkg-y", Some("2.0.0"));

        let loaded = state.load().expect("Failed to load");
        assert_eq!(loaded.len(), 2);

        let pkg_x = loaded
            .get("pkg-x")
            .expect("pkg-x should exist in loaded map");
        assert_eq!(pkg_x.name, "pkg-x");
        assert_eq!(pkg_x.version, "1.0.0");

        let pkg_y = loaded
            .get("pkg-y")
            .expect("pkg-y should exist in loaded map");
        assert_eq!(pkg_y.name, "pkg-y");
        assert_eq!(pkg_y.version, "2.0.0");
        assert!(!pkg_y.pinned);

        assert_eq!(loaded, state.packages);

        Ok(())
    }

    #[test]
    fn test_install_state_clear() -> Result<()> {
        let guard = EnvGuard::new();
        let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
        guard.isolate(temp_dir.path());

        let mut state = InstallState::new().expect("Failed to create new InstallState");

        state.mark_installed("pkg-1", Some("1.0.0"));
        state.mark_installed("pkg-2", Some("2.0.0"));

        assert_eq!(state.packages.len(), 2);

        state.clear();

        assert!(state.packages.is_empty(), "State should be empty after clear");

        Ok(())
    }

    #[test]
    fn test_install_state_save_io_error() -> Result<()> {
        use std::io::ErrorKind;

        for (blocked_path, expected_kind) in [
            ("opt/oil/var/lib/oil", ErrorKind::AlreadyExists),
            ("opt/oil/var/lib/oil/installed.json", ErrorKind::IsADirectory),
        ] {
            let guard = EnvGuard::new();
            let home = tempfile::tempdir()?;
            guard.isolate(home.path());
            let mut state = InstallState::new()?;
            state.mark_installed("pkg-error", Some("1.2.3"));
            let blocked = home.path().join(blocked_path);
            if expected_kind == ErrorKind::AlreadyExists {
                std::fs::create_dir_all(blocked.parent().unwrap())?;
                std::fs::write(&blocked, "not a directory")?;
            } else {
                std::fs::create_dir_all(&blocked)?;
            }
            match state.save() {
                Err(crate::error::OilError::Io(error)) => assert_eq!(error.kind(), expected_kind),
                other => panic!("Expected IO error for {blocked_path}, got {other:?}"),
            }
            if expected_kind == ErrorKind::AlreadyExists {
                assert_eq!(std::fs::read_to_string(&blocked)?, "not a directory");
                std::fs::remove_file(&blocked)?;
            } else {
                assert!(blocked.is_dir());
                std::fs::remove_dir(&blocked)?;
            }
            state.save()?;
            assert_eq!(InstallState::new()?.get("pkg-error"), state.get("pkg-error"));
        }
        Ok(())
    }
}
