use std::path::{Path, PathBuf};
use std::{fs, io};

pub(crate) fn root(path: &Path) -> Option<&Path> {
    path.ancestors().find(|dir| dir.join(".git").exists())
}

/// The git directory of the checkout at `root`, also behind the `.git` file of a linked worktree.
pub(crate) fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        Some(dot_git)
    } else {
        let meta = fs::metadata(&dot_git).ok()?;
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return None;
        }
        // Linked worktrees and submodules can point at a separate administrative directory.
        let contents = fs::read_to_string(dot_git).ok()?;
        let configured = contents
            .strip_prefix("gitdir: ")?
            .trim_end_matches(['\r', '\n']);
        if configured.is_empty() {
            return None;
        }
        let dir = root.join(configured).canonicalize().ok()?;
        if !dir.join("HEAD").is_file() {
            return None;
        }
        Some(dir)
    }
}

fn setting_path(root: &Path) -> Option<PathBuf> {
    Some(git_dir(root)?.join("trm-map"))
}

/// The checkout's map setting, and when it was set.
pub(crate) fn get(root: &Path) -> Option<(String, u64)> {
    let path = setting_path(root)?;
    read_setting(&path)
}

fn read_contents(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 64 => fs::read_to_string(path).map(Some),
        Ok(_) => Err(io::Error::other("expected a small regular preference file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse_setting(contents: &str) -> Option<(&str, u64)> {
    let (value, timestamp) = contents.trim_end().split_once(' ')?;
    Some((value, timestamp.parse().ok()?))
}

fn read_setting(path: &Path) -> Option<(String, u64)> {
    let contents = read_contents(path).ok()??;
    let (value, timestamp) = parse_setting(&contents)?;
    Some((value.into(), timestamp))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreferenceTarget {
    path: PathBuf,
    #[cfg(unix)]
    directory: (u64, u64),
}

impl PreferenceTarget {
    fn locate(root: &Path) -> Option<Self> {
        let path = setting_path(root)?;
        let parent = path.parent()?.canonicalize().ok()?;
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(&parent).ok()?;
            (meta.dev(), meta.ino())
        };
        Some(Self {
            path: parent.join(path.file_name()?),
            #[cfg(unix)]
            directory,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreferenceSnapshot {
    root: PathBuf,
    target: PreferenceTarget,
    contents: Option<String>,
    #[cfg(unix)]
    file: Option<(u64, u64)>,
}

impl PreferenceSnapshot {
    pub(crate) fn load(root: &Path) -> Option<Self> {
        let target = PreferenceTarget::locate(root)?;
        let contents = read_contents(&target.path).ok()?;
        if let Some(contents) = contents.as_deref() {
            parse_setting(contents)?;
        }
        #[cfg(unix)]
        let file = if contents.is_some() {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(&target.path).ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.dev(), meta.ino()))
        } else {
            None
        };
        Some(Self {
            root: root.into(),
            target,
            contents,
            #[cfg(unix)]
            file,
        })
    }

    pub(crate) fn value(&self) -> Option<(&str, u64)> {
        parse_setting(self.contents.as_deref()?)
    }

    pub(crate) fn action(&self, value: &'static str) -> PreferenceAction {
        PreferenceAction {
            expected: self.clone(),
            value,
        }
    }

    fn is_current(&self) -> bool {
        Self::load(&self.root).as_ref() == Some(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreferenceAction {
    expected: PreferenceSnapshot,
    value: &'static str,
}

const STALE_PREFERENCE: &str = "Checkout preference changed. Review the refreshed recommendations.";

impl PreferenceAction {
    /// What the user still has to do once this is applied.
    pub(crate) fn follow_up(&self) -> Option<&'static str> {
        (self.value == "on").then_some(crate::install::MAP_NEW_SESSION)
    }

    pub(crate) fn apply(&self) -> Result<(), String> {
        if !self.expected.is_current() {
            return Err(STALE_PREFERENCE.into());
        }
        let value = self.value;
        crate::install::set_map_note(&self.expected.root, value == "on")?;
        // Writing the same value again would restart its trial
        if self.expected.value().is_some_and(|(now, _)| now == value) {
            return Ok(());
        }
        write_setting(&self.expected.target.path, value, || {
            self.expected.is_current()
        })
    }
}

pub(crate) fn set(root: &Path, value: &str) -> Result<(), String> {
    let path = setting_path(root).ok_or("could not locate the checkout's Git directory")?;
    if read_setting(&path).is_some_and(|(current, _)| current == value) {
        return Ok(());
    }
    write_setting(&path, value, || true)
}

fn write_setting(
    path: &Path,
    value: &str,
    still_current: impl FnOnce() -> bool,
) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return Err(format!("{} is not a regular settings file", path.display()));
    }
    let timestamp = crate::telemetry::now_secs();
    crate::install::atomic_write_with_mode(
        path,
        format!("{value} {timestamp}\n").as_bytes(),
        Some(0o600),
        std::io::Write::write_all,
        |destination| {
            if destination == path && !path.is_symlink() && still_current() {
                Ok(())
            } else {
                Err(io::Error::other(STALE_PREFERENCE))
            }
        },
    )
    .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::{PreferenceSnapshot, STALE_PREFERENCE, get, set};
    use std::{env, fs, time::SystemTime};

    #[test]
    fn dashboard_actions_cannot_overwrite_newer_checkout_preferences() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "trm_preference_action_{}_{nonce}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        PreferenceSnapshot::load(&dir)
            .unwrap()
            .action("on")
            .apply()
            .unwrap();
        assert!(
            fs::read_to_string(dir.join("AGENTS.md"))
                .unwrap()
                .contains("run `trm map`")
        );
        let map = PreferenceSnapshot::load(&dir).unwrap().action("on");

        set(&dir, "off").unwrap();
        assert_eq!(map.apply().unwrap_err(), STALE_PREFERENCE);
        assert_eq!(get(&dir).unwrap().0, "off");

        let fresh = PreferenceSnapshot::load(&dir).unwrap().action("on");
        let saved = fs::read(dir.join(".git/trm-map")).unwrap();
        fs::rename(dir.join(".git"), dir.join("old-git")).unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/trm-map"), &saved).unwrap();
        assert_eq!(fresh.apply().unwrap_err(), STALE_PREFERENCE);
        assert_eq!(fs::read(dir.join(".git/trm-map")).unwrap(), saved);
        fs::remove_dir_all(dir).unwrap();
    }
}
