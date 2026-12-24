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

fn setting_path(root: &Path, key: &str) -> Option<PathBuf> {
    Some(git_dir(root)?.join(format!("trm-{key}")))
}

pub(crate) fn get(root: &Path, key: &str) -> Option<(String, u64)> {
    let path = setting_path(root, key)?;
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
    fn locate(root: &Path, key: &str) -> Option<Self> {
        let path = setting_path(root, key)?;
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
    key: String,
    target: PreferenceTarget,
    contents: Option<String>,
    #[cfg(unix)]
    file: Option<(u64, u64)>,
}

impl PreferenceSnapshot {
    pub(crate) fn load(root: &Path, key: &str) -> Option<Self> {
        let target = PreferenceTarget::locate(root, key)?;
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
            key: key.into(),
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
        Self::load(&self.root, &self.key).as_ref() == Some(self)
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
        (self.expected.key == "map" && self.value == "on")
            .then_some(crate::install::MAP_NEW_SESSION)
    }

    pub(crate) fn can_choose_raw(&self) -> bool {
        self.value == "outline"
    }

    pub(crate) fn apply(&self, raw: bool) -> Result<(), String> {
        if !self.expected.is_current() {
            return Err(STALE_PREFERENCE.into());
        }
        let value = if raw && self.can_choose_raw() {
            "raw"
        } else {
            self.value
        };
        if self.expected.key == "map" {
            crate::install::set_map_note(&self.expected.root, value == "on")?;
        }
        // Writing the same value again would restart its trial
        if self.expected.value().is_some_and(|(now, _)| now == value) {
            return Ok(());
        }
        write_setting(&self.expected.target.path, value, || {
            self.expected.is_current()
        })
    }
}

pub(crate) fn set(root: &Path, key: &str, value: &str) -> Result<(), String> {
    let path = setting_path(root, key).ok_or("could not locate the checkout's Git directory")?;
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

pub(crate) fn read_key(lang: &str) -> Option<String> {
    matches!(
        lang,
        "swift"
            | "ts"
            | "js"
            | "rust"
            | "python"
            | "go"
            | "c-like"
            | "kotlin"
            | "shell"
            | "yaml"
            | "json"
            | "markdown"
            | "toml"
            | "sql"
            | "code"
            | "text"
    )
    .then(|| format!("read-{lang}"))
}

pub(crate) fn supports_trial_outline(lang: &str) -> bool {
    lang == "c-like" || crate::lang::Language::from_ext(lang).supports_outline()
}

pub(crate) fn run_read_mode(mode: &str, lang: &str, dir: &str) -> Result<(), String> {
    if !matches!(mode, "outline" | "raw" | "auto" | "status") {
        return Err("read mode must be outline, raw, auto, or status".into());
    }
    let key = read_key(lang).ok_or("unknown telemetry language")?;
    if mode == "outline" && !supports_trial_outline(lang) {
        return Err(format!(
            "outline mode is unavailable for {lang}; choose raw or auto"
        ));
    }
    let path = fs::canonicalize(dir).map_err(|error| format!("{dir}: {error}"))?;
    if !path.is_dir() {
        return Err(format!("{dir} is not a directory"));
    }
    let root = root(&path).ok_or("read mode settings require a Git checkout")?;
    if mode != "status" {
        set(root, &key, mode)?;
    }
    let value = get(root, &key).map_or_else(|| "auto".into(), |(mode, _)| mode);
    outln!("{lang} read mode: {value} ({})", root.display());
    Ok(())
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
        let python = PreferenceSnapshot::load(&dir, "read-python")
            .unwrap()
            .action("outline");

        PreferenceSnapshot::load(&dir, "map")
            .unwrap()
            .action("on")
            .apply(false)
            .unwrap();
        assert!(
            fs::read_to_string(dir.join("AGENTS.md"))
                .unwrap()
                .contains("run `trm map`")
        );
        let map = PreferenceSnapshot::load(&dir, "map").unwrap().action("on");

        set(&dir, "map", "off").unwrap();
        assert_eq!(map.apply(false).unwrap_err(), STALE_PREFERENCE);
        assert_eq!(get(&dir, "map").unwrap().0, "off");

        // A change to Map does not invalidate the independent language preference.
        python.apply(true).unwrap();
        assert_eq!(get(&dir, "read-python").unwrap().0, "raw");
        assert_eq!(python.apply(false).unwrap_err(), STALE_PREFERENCE);
        assert_eq!(get(&dir, "read-python").unwrap().0, "raw");

        let replace_mode = PreferenceSnapshot::load(&dir, "read-python")
            .unwrap()
            .action("outline");
        set(&dir, "read-python", "auto").unwrap();
        assert_eq!(replace_mode.apply(false).unwrap_err(), STALE_PREFERENCE);
        assert_eq!(get(&dir, "read-python").unwrap().0, "auto");

        let fresh = PreferenceSnapshot::load(&dir, "map").unwrap().action("on");
        let saved = fs::read(dir.join(".git/trm-map")).unwrap();
        fs::rename(dir.join(".git"), dir.join("old-git")).unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/trm-map"), &saved).unwrap();
        assert_eq!(fresh.apply(false).unwrap_err(), STALE_PREFERENCE);
        assert_eq!(fs::read(dir.join(".git/trm-map")).unwrap(), saved);
        fs::remove_dir_all(dir).unwrap();
    }
}
