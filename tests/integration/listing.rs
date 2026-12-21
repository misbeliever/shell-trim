use super::*;

#[cfg(unix)]
#[test]
fn ls_with_directory_sections_is_native_output() {
    let dir = temp_dir("ls_sections");
    for sub in ["d1", "d2", "d1/nested"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
        // Enough entries for the compact forms to be shorter than native output
        for i in 0..90 {
            fs::write(dir.join(sub).join(format!("file{i:02}")), "x").unwrap();
        }
    }
    for args in [
        &["-l", "d1", "d2"][..],
        &["-lR", "d1"],
        &["-l", "-R", "."],
        &["d1", "d2"],
        &["-R", "d1"],
        &["-l", "d1/file00", "d2"],
    ] {
        let real = native(&dir, "ls", args);
        let ours = trm_command()
            .arg("ls")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(ours.status.success(), "{args:?}");
        assert_eq!(ours.stdout, real, "{args:?}");
    }
    // One directory is still trimmed
    let one = trm_command()
        .args(["ls", "-l", "d2"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(one.stdout.len() < native(&dir, "ls", &["-l", "d2"]).len());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ls_find_and_ui_once_work() {
    let dir = temp_dir("fs_ui");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join(".git/objects")).unwrap();
    fs::write(dir.join("src/app.rs"), "fn main() {}\n").unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(dir.join(".git/config"), "[core]\n").unwrap();
    fs::write(dir.join(".git/objects/abc123"), "blob\n").unwrap();

    let ls = trm_command()
        .args(["ls", "-la", dir.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(ls.status.success());
    let ls_s = String::from_utf8(ls.stdout).unwrap();
    assert!(ls_s.contains("dirs ("), "got: {ls_s}");

    let fnd = trm_command()
        .args(["find", dir.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(fnd.status.success());
    let fnd_s = String::from_utf8(fnd.stdout).unwrap();
    assert!(fnd_s.contains("app.rs"), "got: {fnd_s}");
    assert!(!fnd_s.contains(".git/HEAD"), "should hide .git: {fnd_s}");

    let ui = trm_command()
        .env("TRM_LOG_PATH", dir.join("events.jsonl"))
        .args(["ui", "--once"])
        .output()
        .unwrap();
    assert!(ui.status.success());
    let ui_s = String::from_utf8(ui.stdout).unwrap();
    assert!(ui_s.contains("1 Overview"), "got: {ui_s}");
    assert!(ui_s.contains("5 Context"), "got: {ui_s}");
    assert!(ui_s.contains("Est. net reduction:"), "got: {ui_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ui_without_a_terminal_prints_one_frame_and_exits() {
    let dir = temp_dir("ui_no_terminal");
    let frame = dir.join("frame.txt");
    let mut ui = trm_command()
        .env("HOME", &dir)
        .env("TRM_LOG_PATH", dir.join("events.jsonl"))
        .arg("ui")
        .stdin(std::process::Stdio::null())
        .stdout(fs::File::create(&frame).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = ui.try_wait().unwrap() {
            break Some(status);
        }
        if started.elapsed().as_secs() >= 10 {
            let _ = ui.kill();
            let _ = ui.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.is_some_and(|s| s.success()), "got: {status:?}");
    let shown = fs::read_to_string(&frame).unwrap();
    assert_eq!(shown.matches("1 Overview").count(), 1, "got: {shown}");
    assert!(!shown.contains("\x1b[?1049h"), "got: {shown}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn small_find_shows_every_path() {
    let dir = temp_dir("small_find_git");
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(dir.join("a.rs"), "fn main() {}\n").unwrap();

    // A notice would be longer than the paths it replaced
    let out = trm_command()
        .current_dir(&dir)
        .args(["find", ".", "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("a.rs"), "expected a.rs in output: {s}");
    assert!(s.contains(".git/HEAD"), "expected the full list: {s}");

    // `--all` should include .git
    let all = trm_command()
        .current_dir(&dir)
        .args(["find", "--all", ".", "--no-stats"])
        .output()
        .unwrap();
    assert!(all.status.success());
    let all_s = String::from_utf8(all.stdout).unwrap();
    assert!(all_s.contains(".git"), "--all should show .git: {all_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn find_prints_native_bytes_when_a_name_is_not_utf8() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("find_not_utf8");
    // macOS refuses such names, so a stand-in `find` prints them
    let find = dir.join("find");
    fs::write(
        &find,
        "#!/bin/sh\ni=0\nwhile [ $i -lt 40 ]; do printf 'long-directory-name/file\\377%s\\0' $i; i=$((i+1)); done\n",
    )
    .unwrap();
    fs::set_permissions(&find, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let expected: Vec<u8> = (0..40)
        .flat_map(|i| {
            let mut line = b"long-directory-name/file\xff".to_vec();
            line.extend_from_slice(format!("{i}\n").as_bytes());
            line
        })
        .collect();
    for args in [&["find", "."][..], &["find", "--all", "."]] {
        let out = trm_command()
            .args(args)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        assert_eq!(out.stdout, expected, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn ls_forms_that_are_not_shortened_become_ls_itself() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let dir = temp_dir("ls_exec");
    let ls = dir.join("ls");
    fs::write(&ls, "#!/bin/sh\necho $$\n").unwrap();
    fs::set_permissions(&ls, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    for args in [&["ls", "-li"][..], &["ls", "-G"], &["ls", "--raw", "-l"]] {
        let child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("{pid}\n"),
            "{args:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
