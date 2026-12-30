use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;

use super::matching::{HookEvents, assign, count_calls, hooked_segments};
use super::shell::{Goes, classify_shell_command, explicit_trm_telemetry_cmd, read_command};
use super::{AuditBucket, Call, Calls, End, ReadCmdKind, mark_counted};

#[test]
fn promotes_hook_rewritten_bypasses_when_telemetry_matches() {
    let events: HookEvents = HashMap::from([
        (
            ("sess-1".into(), "cargo".into()),
            vec![(1_005, "cargo:test".into())],
        ),
        (("sess-1".into(), "rg".into()), vec![(1_005, "rg".into())]),
    ]);
    let call = |cmd: &str, session: &str, ts: u64| Call {
        agent: "agy".into(),
        ts: Some(ts),
        timed: true,
        end: None,
        recent: true,
        counted: true,
        model: "unknown".into(),
        cmd: cmd.into(),
        classified: Default::default(),
        cwd: None,
        sessions: vec![session.into()],
    };
    let calls = [
        // Pre-hook command with a matching `trm cargo` event: credited
        call("cargo test --offline", "sess-1", 1_000),
        // The event is already taken
        call("cargo test --offline", "sess-1", 1_002),
        // `egrep` is never rewritten, and a search needs its working folder
        call("egrep token src && rg token src", "sess-1", 1_000),
        // The event belongs to another session
        call("cargo test --offline", "other-sess", 1_000),
    ];
    assert_eq!(hooked_segments(&calls, &events), HashSet::from([(0, 0)]));

    // Never matched backwards into a later command, nor after the window
    for ts in [1_006, 944] {
        let late = [call("cargo test", "sess-1", ts)];
        assert!(hooked_segments(&late, &events).is_empty(), "{ts}");
    }

    // Executable-token classification: `trm cargo test swift_fixture` is cargo, not swift
    let tool =
        |cmd: &str| explicit_trm_telemetry_cmd(ReadCmdKind::TrmBuild, &read_command(cmd).words);
    assert_eq!(tool("trm cargo test swift_fixture"), Some("cargo"));
    assert_eq!(tool("trm swift test"), Some("swift"));
    assert_eq!(tool("A=\"b c\" trm swift test"), Some("swift"));
}

#[test]
fn an_escaped_pipe_or_a_redirect_with_a_bar_is_not_a_pipeline() {
    let piped = |cmd: &str| -> Vec<Option<&'static str>> {
        classify_shell_command(cmd)
            .iter()
            .map(|c| c.piped)
            .collect()
    };
    // Bash passes `a|b` as the pattern, and `>|` is a redirect
    assert_eq!(piped(r"rg a\|b src"), [None]);
    assert_eq!(piped("cargo test >| log.txt"), [None]);
    assert_eq!(piped("cargo test 2>| log.txt"), [None]);
    // A real pipe next to an escape is still one
    assert_eq!(piped(r"rg a\\|b src | head"), [Some("native")]);
    assert_eq!(piped(r"rg a\|b src | head"), [Some("native")]);
    assert_eq!(piped("cargo test | tail"), [Some("native")]);
    assert_eq!(piped("cargo test |& tail"), [Some("native")]);
    assert_eq!(piped("rg a <<< x | tail"), [Some("native")]);
    // The stage after `|&`, or after a bar at a line end, is still a stage
    assert_eq!(piped("cargo test |& trm"), [Some("into_trm")]);
    assert_eq!(piped("cargo test |\n  trm"), [Some("into_trm")]);
    assert_eq!(piped("cargo test |&\n  trm"), [Some("into_trm")]);
    assert_eq!(piped("cargo test | \n trm pipe"), [Some("into_trm")]);
    assert_eq!(piped("trm cargo test |\n  tail"), [Some("trm_first")]);
    assert_eq!(piped("cargo test |\n  tail"), [Some("native")]);
    // After a line end without a bar, the next line is its own command
    assert_eq!(piped("cargo test\ntrm cargo build"), [None, None]);
    // A bar that is escaped, quoted or part of `>|` or `||` does not continue the line
    for ended_by in [
        r"rg foo\|",
        "rg 'foo|'",
        "rg \"foo|\"",
        "rg foo >|",
        "rg foo ||",
    ] {
        let kinds: Vec<_> = classify_shell_command(&format!("{ended_by}\ntrm git status"))
            .iter()
            .map(|c| (c.kind, c.piped))
            .collect();
        assert!(
            kinds.contains(&(ReadCmdKind::TrmGit, None)),
            "{ended_by:?}: {kinds:?}"
        );
    }
    // The backslash makes `>` part of the pattern, so the bar after it is a pipe
    assert_eq!(piped(r"rg foo\>| trm"), [Some("into_trm")]);
    assert_eq!(piped(r"rg foo\> | tail"), [Some("native")]);
    assert_eq!(piped("rg 'a>'| tail"), [Some("native")]);
    assert_eq!(piped("rg foo >| out"), [None]);
    assert_eq!(piped("rg foo 2>| out"), [None]);
    assert_eq!(piped("rg foo > | tail"), [Some("native")]);
    let continued = classify_shell_command("rg foo\\>|\n trm");
    assert_eq!(continued.len(), 1);
    assert_eq!(continued[0].piped, Some("into_trm"));
    // A redirect's bar does not continue the line
    let kinds: Vec<_> = classify_shell_command("rg foo >|\ntrm git status")
        .iter()
        .map(|c| (c.kind, c.piped))
        .collect();
    assert!(kinds.contains(&(ReadCmdKind::TrmGit, None)), "{kinds:?}");
    // A real one still does, even after spaces
    let joined = classify_shell_command("rg foo |   \n trm");
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].piped, Some("into_trm"));
    let after_escape = classify_shell_command("rg foo\\\\|\n trm");
    assert_eq!(after_escape.len(), 1);
    assert_eq!(after_escape[0].piped, Some("into_trm"));
    assert_eq!(piped("rg 'a|b' src"), [None]);
    // An escaped separator, and a line continued after a backslash, keep one command
    assert!(classify_shell_command(r"echo a\; cargo test").is_empty());
    assert!(classify_shell_command(r"echo a\&\& cargo test").is_empty());
    let continued = classify_shell_command("cargo test \\\n --lib");
    assert_eq!(continued.len(), 1);
    assert!(continued[0].cmd.contains("--lib"), "{}", continued[0].cmd);
    assert_eq!(piped("cargo test \\\n --lib | tail"), [Some("native")]);
}

/// Which commands start a pipeline, and whether it goes on, as the audit reads
/// them and as bash runs them. `rg` and `trm` are functions that write down whether
/// their input and output are pipes.
#[test]
fn pipelines_are_read_as_bash_runs_them() {
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("trm_bash_scan_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let functions = r#"
note() {
    i=-; o=-
    [ -p /dev/fd/0 ] && i=in
    [ -p /dev/fd/1 ] && o=out
    printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$i" "$o" >> "$NOTES"
    # Keep the read end open until the upstream command has probed its output.
    if [ "$i" = in ]; then
        while IFS= read -r line; do :; done
    fi
}
rg() { note rg "$1"; return "$RC"; }
trm() { note trm "$1"; return "$RC"; }
tail() { note tail "$1"; return "$RC"; }
"#;
    let separators = [
        " | ",
        "|",
        " |& ",
        " |&\n",
        " |\n",
        " | \n  ",
        " ||\n",
        " || ",
        " && ",
        " &&\n",
        " ; ",
        ";",
        "\n",
        "\n\n",
        " & ",
        " &\n",
        // (`> out | tail` is left out: the output goes to the file, not to the pipe)
        " 2>| out; ",
        " 2>&1 | ",
        " &> out; ",
        " >&2; ",
        " >out;",
        " >out\n",
        " \\| ",
        " \\>| ",
        " \\>|\n",
        " \\|\n",
        " '|' ",
        " \"|\" ",
        " '|'\n",
        " \\\n",
        " \\\n| ",
        " ; | ",
        " # | ",
        " #\n",
        " 2>&1; ",
        // Here-strings can also give stdin a pipe on newer Bash versions,
        // so the descriptor probe cannot distinguish them from upstream stages.
        " a\\\n| ",
        " ( ",
        " ) | ",
        " {",
        " }",
    ];
    // `TRM_FULL_SCAN_TEST=1` runs every combination (about 20 seconds)
    let full = std::env::var_os("TRM_FULL_SCAN_TEST").is_some();
    let all_firsts = [
        "rg a",
        "trm git status",
        "rg 'a;b'",
        "rg \"a | b\"",
        "rg a\\;b",
        "rg a\\&b",
        "rg a#b",
        "RC=$RC rg a",
        "rg a 2>&1",
        // A pipe or `;` inside a substitution belongs to it
        "rg $(echo a | cat)",
        "rg `echo a | cat`",
        "rg $(echo a; echo b)",
        "rg <(echo a | cat)",
        "trm git status $(echo a && echo b)",
        // (not `rg a >/dev/null | tail`: the output goes to the file, not to the pipe)
        "rg a --x",
        "rg \"a && b\"",
        "rg a\\ b",
        "rg 'a#b'",
        "trm git status 2>&1",
        "rg a 2>/dev/null",
    ];
    let all_seconds = ["tail", "trm git status", "trm", "rg b", "tail | rg c"];
    let firsts = if full {
        &all_firsts[..]
    } else {
        &all_firsts[..10]
    };
    let seconds = if full {
        &all_seconds[..]
    } else {
        &all_seconds[..2]
    };
    let mut compared = 0;
    let mut runs = 0;
    let mut wrong = Vec::new();
    // How many of each tracked command start a pipeline, and whether it goes on
    type Starts = std::collections::BTreeMap<(&'static str, bool), usize>;
    for &first in firsts {
        for &second in seconds {
            for sep in separators {
                let cmd = format!("{first}{sep}{second}");
                let mut ours = Starts::new();
                for c in classify_shell_command(&cmd) {
                    // Leave out `NAME=value` words before the command
                    let mut w = c.cmd.split_whitespace().skip_while(|w| w.contains('='));
                    let name = match (w.next(), w.next()) {
                        (Some("rg"), _) => "rg",
                        (Some("trm"), Some("git")) => "trm git",
                        _ => continue,
                    };
                    *ours.entry((name, c.piped.is_some())).or_default() += 1;
                }
                let mut truth = Starts::new();
                let mut ran = false;
                // What the stand-in commands wrote down, for a failure message
                let mut written = String::new();
                // The descriptor probe races with the other stage under load (seen
                // on busy macOS runners), so bash gets three tries to agree
                for _attempt in 0..3 {
                    truth.clear();
                    written.clear();
                    // A command after `||` runs only when the one before fails
                    for rc in ["0", "1"] {
                        // A file of its own, so a background job cannot write into the next run
                        runs += 1;
                        let notes = dir.join(format!("notes{runs}"));
                        let out = Command::new("bash")
                            .arg("-c")
                            // `wait`: a command run with `&` finishes before the notes are read
                            .arg(format!("{functions}\n{cmd}\nwait"))
                            .env("RC", rc)
                            .env("NOTES", &notes)
                            .current_dir(&dir)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                        let Ok(status) = out else { return };
                        if status.code() == Some(2) {
                            ran = false;
                            break;
                        }
                        ran = true;
                        let mut run = Starts::new();
                        let text = fs::read_to_string(&notes).unwrap_or_default();
                        written.push_str(&format!("rc={rc}: {:?}\n", text));
                        for line in text.lines() {
                            let mut f = line.split('\t');
                            let (name, arg) = (f.next().unwrap(), f.next().unwrap());
                            let (input, output) = (f.next() == Some("in"), f.next() == Some("out"));
                            let name = match (name, arg) {
                                ("rg", _) => "rg",
                                ("trm", "git") => "trm git",
                                _ => continue,
                            };
                            // Only the first command of a pipeline
                            if !input {
                                *run.entry((name, output)).or_default() += 1;
                            }
                        }
                        // Over both runs, the most of each that ran
                        for (key, n) in run {
                            let most = truth.entry(key).or_default();
                            *most = (*most).max(n);
                        }
                    }
                    if !ran || ours == truth {
                        break;
                    }
                }
                if !ran {
                    continue;
                }
                compared += 1;
                if ours != truth {
                    wrong.push(format!(
                        "{cmd:?}\n    audit {ours:?}\n    bash  {truth:?}\n    {}",
                        written.trim_end().replace('\n', "\n    ")
                    ));
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(compared > 500, "only {compared} commands were compared");
    assert!(
        wrong.is_empty(),
        "{} of {compared} differ:\n{}",
        wrong.len(),
        wrong
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Where a command's stdout and stderr go.
fn output_goes(cmd: &str) -> (Goes, Goes) {
    let read = read_command(cmd);
    (read.stdout, read.stderr)
}

/// Bash itself says where each redirect sends output: a function prints one word to stdout
/// and one to stderr, and the files are read afterwards.
#[test]
fn redirects_send_output_where_bash_sends_it() {
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("trm_bash_redirect_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let parts = [
        "",
        "a",
        "2",
        "'2'",
        "\\2",
        ">f",
        "> f",
        ">>f",
        ">|f",
        "1>f",
        "1>>f",
        "2>f",
        "2>>f",
        "2>|f",
        "&>f",
        "&>>f",
        ">&f",
        ">& f",
        "2>&1",
        "1>&2",
        ">&2",
        ">& 2",
        "2>& 1",
        "12>f",
        "3>f",
        "3>&1",
        ">&3",
        "2>&3",
        "3>&2",
        // (not `>&-`: writing to it fails, and bash prints that text later)
        ">/dev/null",
        "2>/dev/null",
        "&>/dev/null",
        ">/dev/stderr",
        ">\"/dev/null\"",
        "2>/dev/stdout",
        ">/dev/fd/2",
        "a>f",
        "a2>f",
        "'>f'",
        "\">f\"",
        "\\>f",
        "a\\>f",
        "\\&>f",
        "'a'>f",
        "$'\\'>'>f",
        "$'\\'>f'",
        ">'f g'",
        ">f\\ g",
        "$(echo >g)",
        "`echo >g`",
        "\"$(echo a >g)\"",
        ">\"$(echo f)\"",
        ">$(echo f)",
        "<f",
        "0<>f",
        "<>f",
        "<<<a",
    ];
    // Quotes inside a quoted substitution. Each `>` here is text or the substitution's own,
    // but for one that starts a word
    let nested = [
        "\"$(echo \"a > b\")\"",
        "\"$(printf %s \"%H -> %s\" -1)\"",
        "\"$(echo \"x\" | sed \"s/a > b/c/\")\"",
        "\"$(echo \"$(echo \"a > b\")\" '\" > ')\"",
        "\"$(echo \")\" \"a > b\")\"",
        "\"$(echo ')\"' $'\\'\"' \"a > b\")\"",
        "\"$( (echo a); echo \"a > b\")\"",
        "\"$(echo \"a\" >\"g\")\"",
        "\"$(echo a # \" ) '\n echo \"a > b\")\"",
        "\"$(echo \"${x:-\"a > b\"}\" \\\" \"a > b\")\"",
        "$(echo \"$(echo \") > b\")\")",
        "\"`echo \"a > b\"`\"",
        "\"`echo \\`echo a\\` \"a > b\"`\"",
        "\"${x:-\"a > b\"}\"",
        "\"${x:-it's > b}\"",
        "${x:-a > b}",
        "${x:-'}' > b}",
        "\"$((2 > 1))\"",
        "2>\"$(echo \"f > g\")\"",
        "2>${x:-a > b}",
        ">\"$(echo \"f g\")\"",
        "2>$'a\\' > b'",
    ];
    let around = [
        "",
        ">f",
        "2>f",
        ">/dev/null",
        "\"$(echo \"a\")\">f",
        "2>&1 >f",
    ];
    let mut wrong = Vec::new();
    let mut compared = 0;
    let lists = parts.iter().map(|first| (first, &parts[..]));
    for (first, seconds) in lists.chain(nested.iter().map(|first| (first, &around[..]))) {
        // Every pair in one bash, each in a subshell of its own
        let mut script = String::from(
            // `OO`: a second `>f` writes its `E` over the first byte
            "f() { echo ran >&9; printf OO; printf E >&2; }\nexec 2>&1 9>notes\n",
        );
        for second in seconds {
            // `eval`: macOS's bash 3.2 does not know `&>>`, and only this one may fail
            let quoted = format!("f {first} {second}").replace('\'', r"'\''");
            script.push_str(&format!(
                ": >f; : >'f g'; ( eval '{quoted}' ) 2>&1; echo @@\n\
                 read -r a <f; read -r b <'f g'; echo \"$a$b@@\" >&9\n"
            ));
        }
        let Ok(out) = Command::new("bash")
            .arg("-c")
            .arg(&script)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .output()
        else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let runs: Vec<&str> = text.split("@@\n").collect();
        let notes = fs::read_to_string(dir.join("notes")).unwrap();
        let notes = notes.split("@@\n");
        assert_eq!(runs.len(), seconds.len() + 1, "{first:?}: {text}");
        for ((second, ran), note) in seconds.iter().zip(runs).zip(notes) {
            // A redirect bash refuses, such as from a closed descriptor
            if !note.starts_with("ran\n") {
                continue;
            }
            let cmd = format!("f {first} {second}");
            let (stdout, stderr) = output_goes(&cmd);
            compared += 1;
            let truth = (ran.contains('O'), ran.contains('E'), note.contains('O'));
            let ours = (
                stdout == Goes::Out,
                stderr == Goes::Out,
                stdout == Goes::File,
            );
            if ours != truth {
                wrong.push(format!("{cmd}: {stdout:?} {stderr:?}, bash {ran:?}"));
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(compared > 2000, "only {compared} were compared");
    assert!(
        wrong.is_empty(),
        "{} of {compared} differ:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(40)].join("\n")
    );
    // Bash writes into this pipe on Linux and refuses to on macOS. It is no file either way
    assert_eq!(output_goes("f ><(:)"), (Goes::Out, Goes::Out));
    // A `case` would need its own scan, so everything after it is left as it was
    let case = "f \"$(case x in x) echo \"a > b\";; esac)\"";
    assert_eq!(output_goes(case), (Goes::Out, Goes::Out));
}

#[test]
fn operators_inside_a_substitution_belong_to_it() {
    let read = |cmd: &str| -> Vec<(ReadCmdKind, Option<&'static str>)> {
        classify_shell_command(cmd)
            .iter()
            .map(|c| (c.kind, c.piped))
            .collect()
    };
    let direct = [(ReadCmdKind::TrmBuild, None)];
    // The pipe, `&&`, `;`, `&` and newline are inside, so the command is one direct one
    for inside in [
        "printf '%s\\n' smoke | head -n 1",
        "a |& b",
        "a && b",
        "a || b",
        "a; b",
        "a & b",
        "a\nb",
        "a |\n b",
        "echo ')' | head",
        "echo \"$(b | c)\" | head",
    ] {
        for open_close in [("$(", ")"), ("`", "`"), ("<(", ")"), (">(", ")")] {
            let cmd = format!("trm cargo test -- {}{inside}{}", open_close.0, open_close.1);
            assert_eq!(read(&cmd), direct, "{cmd:?}");
        }
    }
    // The command after a substitution still ends and pipes as usual
    assert_eq!(
        read("trm cargo test $(a | b) | tail"),
        [(ReadCmdKind::TrmBuild, Some("trm_first"))]
    );
    assert_eq!(
        read("trm cargo test $(a | b) && trm git status"),
        [(ReadCmdKind::TrmBuild, None), (ReadCmdKind::TrmGit, None)]
    );
    assert_eq!(
        read("cargo test `a | b` | trm"),
        [(ReadCmdKind::Cargo, Some("into_trm"))]
    );
    // Nested, and a closing bracket in quotes does not end it
    assert_eq!(read("trm cargo test $(a $(b | c) | d)"), direct);
    assert_eq!(read("trm cargo test $(echo ')' | head)"), direct);
    // An escaped bracket opens nothing
    assert_eq!(
        read(r"trm cargo test \$\(a | b\)"),
        [(ReadCmdKind::TrmBuild, Some("trm_first"))]
    );
}

#[test]
fn a_case_inside_a_substitution_is_left_unclassified() {
    let found = |cmd: &str| classify_shell_command(cmd).len();
    // The `)` after a pattern closes the pattern, not the substitution
    for cmd in [
        "trm cargo test -- $(case x in x) printf smoke | head -n 1;; esac)",
        "trm cargo test -- $(echo a; case x in x) echo b;; esac)",
        "trm cargo test -- $(a | case x in x) echo b;; esac)",
        "trm cargo test -- \"$( case x in x) echo b;; esac)\"",
        "trm cargo test -- $(\ncase x in x) echo b;; esac)",
        "trm cargo test -- $(a && case x in x) echo b;; esac)",
        "trm cargo test -- $(if a; then case x in x) echo b;; esac; fi)",
        "trm cargo test -- $(for f in a; do  case x in x) echo b;; esac; done)",
        "trm cargo test -- $({ case x in x) echo b;; esac; })",
        "trm cargo test -- $(f() case x in x) echo b;; esac; f)",
        // Not certain
        "trm cargo test -- $(echo $(a) case)",
        "trm cargo test -- $(echo a; echo esac)",
    ] {
        assert_eq!(found(cmd), 0, "{cmd}");
    }
    // Quoted, or outside a substitution, the word is ordinary. A backtick ends at the next one
    for cmd in [
        "trm cargo test -- `case x in x) echo b;; esac`",
        "trm cargo test -- $(echo 'case x in x) y;; esac')",
        "trm cargo test -- $(echo \"case\")",
        // Only an argument
        "trm cargo test -- $(rg case src | head -n 1)",
        "trm cargo test -- \"$(git log --grep  case)\"",
        "trm cargo test -- $(echo undo case)",
        "trm cargo test -- $(echo `a; b` case)",
        "trm cargo test case",
        "trm cargo test -- $(printf '%s' a | head)",
    ] {
        assert_eq!(found(cmd), 1, "{cmd}");
    }
}

#[test]
fn a_long_command_is_read_in_linear_time() {
    use std::time::Instant;
    // Ordinary words, a long run of bars and a long run of `&` and newlines
    for command in [
        "rg word ".repeat(15_000),
        format!("rg a{}", " | tail".repeat(8_000)),
        format!("rg a{}", " & rg b".repeat(8_000)),
        format!("rg a{}", "\nrg b".repeat(8_000)),
        // Nothing closes these
        format!("rg a{}", " ((".repeat(60_000)),
        format!("rg a{}", " \"$(".repeat(40_000)),
        format!("rg a{}", " \"$(b)\"".repeat(20_000)),
        format!("rg a $(b{}", " case".repeat(40_000)),
    ] {
        let start = Instant::now();
        let found = classify_shell_command(&command).len();
        let took = start.elapsed();
        assert!(found >= 1);
        assert!(
            took.as_secs_f64() < 2.0,
            "{} bytes took {took:?}",
            command.len()
        );
    }
}

// ---- A seeded check of how calls merge and how events are given out ----------------
//
// The model below is written from the contract, not from the code: it merges copies
// by the stated rule, then credits segments by trying every assignment of events.

#[derive(Clone, Debug)]
struct CopyFx {
    id: Option<&'static str>,
    agent: &'static str,
    cmd: &'static str,
    ts: Option<u64>,
    /// The row had its own time (otherwise the time was a neighbour's)
    timed: bool,
    recent: bool,
    session: &'static str,
}

#[derive(Clone, Debug)]
struct EventFx {
    session: &'static str,
    cmd: &'static str,
    identity: &'static str,
    ts: u64,
}

#[derive(Debug)]
struct Fixture {
    /// In the order the files were read
    copies: Vec<CopyFx>,
    /// When a call ended, for some calls, and whether a notice says so or its result
    ends: Vec<(&'static str, bool, u64)>,
    events: Vec<EventFx>,
    cutoff: Option<u64>,
    exclude_undated: bool,
}

/// `(needs the hook, event kind, what the event must name)` for each segment that can
/// take an event, by command. Piped commands and commands with no tracked part have none.
fn fixture_segments(cmd: &str) -> Vec<(usize, bool, &'static str, &'static str)> {
    type Segments = &'static [(bool, &'static str, &'static str)];
    let table: &[(&str, Segments)] = &[
        ("cargo test", &[(true, "cargo", "test")]),
        ("cargo build", &[(true, "cargo", "build")]),
        ("trm cargo test", &[(false, "cargo", "test")]),
        ("trm read f", &[(false, "read", "")]),
        ("cat f", &[]),
        (
            "cargo test && cargo build",
            &[(true, "cargo", "test"), (true, "cargo", "build")],
        ),
        (
            "cargo test && trm cargo build",
            &[(true, "cargo", "test"), (false, "cargo", "build")],
        ),
        ("cargo test | tail", &[]),
        ("echo hi", &[]),
    ];
    table
        .iter()
        .find(|(known, _)| *known == cmd)
        .unwrap_or_else(|| panic!("unknown fixture command {cmd}"))
        .1
        .iter()
        .enumerate()
        .map(|(part, &(hook, kind, arg))| (part, hook, kind, arg))
        .collect()
}

/// What the audit's data holds after reading the fixture's copies in order.
fn fixture_calls(fx: &Fixture) -> Calls {
    let mut calls = Calls::default();
    for copy in &fx.copies {
        calls.add(
            copy.id.map(str::to_string),
            Call {
                agent: copy.agent.to_string(),
                ts: copy.ts,
                timed: copy.timed,
                end: None,
                recent: copy.recent,
                counted: false,
                model: "model".into(),
                cmd: copy.cmd.to_string(),
                classified: Default::default(),
                cwd: None,
                sessions: vec![copy.session.to_string()],
            },
        );
    }
    mark_counted(&mut calls.all, fx.cutoff, fx.exclude_undated);
    for &(id, notice, end) in &fx.ends {
        let row = if notice { End::Notice } else { End::Result };
        calls.add_end(id, row(end));
    }
    calls.set_ends();
    calls
}

/// The merged calls as the contract says: `(ts, cmd, sessions, recent, counted)`.
#[allow(clippy::type_complexity)]
fn model_merge(fx: &Fixture) -> Vec<(Option<u64>, &'static str, Vec<&'static str>, bool, bool)> {
    let mut groups: Vec<Vec<&CopyFx>> = Vec::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for copy in &fx.copies {
        match copy.id.and_then(|id| seen.get(id).copied()) {
            Some(at) => groups[at].push(copy),
            None => {
                if let Some(id) = copy.id {
                    seen.insert(id, groups.len());
                }
                groups.push(vec![copy]);
            }
        }
    }
    groups
        .into_iter()
        .map(|group| {
            // Its own time beats a borrowed one, then the earlier time; a tie keeps the
            // first copy read, and a copy with no time never wins over one with
            let winner = group
                .iter()
                .min_by_key(|c| (c.ts.is_none(), !c.timed, c.ts))
                .copied()
                .unwrap();
            let mut sessions: Vec<&'static str> = group.iter().map(|c| c.session).collect();
            sessions.sort_unstable();
            sessions.dedup();
            let recent = group.iter().any(|c| c.recent);
            let early = fx
                .cutoff
                .is_some_and(|c| winner.ts.map_or(fx.exclude_undated, |ts| ts < c));
            (winner.ts, winner.cmd, sessions, recent, recent && !early)
        })
        .collect()
}

/// How much the segments of a fixture competed, as the model sees it.
#[derive(Debug, Default, Clone, Copy)]
struct Contention {
    /// Two segments could each take the same event
    shared_event: bool,
    /// A segment had an event it could take, and went without
    denied: bool,
}

/// The `(call, segment)` pairs the hook is credited with, by trying assignments.
fn model_credited(fx: &Fixture) -> (HashSet<(usize, usize)>, Contention) {
    let merged = model_merge(fx);
    let firsts: Vec<(&str, Option<&str>)> = {
        // The agent of a merged call is that of its first copy
        let mut firsts = Vec::new();
        let mut seen = HashSet::new();
        for copy in &fx.copies {
            if copy.id.is_none_or(|id| seen.insert(id)) {
                firsts.push((copy.agent, copy.id));
            }
        }
        firsts
    };
    // Every segment that may take an event, in the order they are served
    struct Segment {
        call: usize,
        part: usize,
        hook: bool,
        ts: u64,
        latest: u64,
        candidates: Vec<usize>,
    }
    let mut segments = Vec::new();
    for (call, (ts, cmd, sessions, _, _)) in merged.iter().enumerate() {
        let (Some(ts), true) = (
            ts,
            matches!(firsts[call].0, "claude" | "agy" | "antigravity"),
        ) else {
            continue;
        };
        // The call's first notice, or else its first result, unless that is before the call
        let latest = fx
            .ends
            .iter()
            .filter(|(id, ..)| Some(*id) == firsts[call].1)
            .min_by_key(|&&(_, notice, end)| (!notice, end))
            .map(|&(_, _, end)| end)
            .filter(|end| end >= ts)
            .unwrap_or(*ts + 60);
        for (part, hook, kind, arg) in fixture_segments(cmd) {
            let candidates = fx
                .events
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    let names = match e.identity.split_once(':') {
                        Some((_, sub)) => sub.is_empty() || sub == arg,
                        None => true,
                    };
                    e.cmd == kind
                        && sessions.contains(&e.session)
                        && (*ts..=latest).contains(&e.ts)
                        && (kind != "cargo" || names)
                })
                .map(|(at, _)| at)
                .collect();
            segments.push(Segment {
                call,
                part,
                hook,
                ts: *ts,
                latest,
                candidates,
            });
        }
    }
    // Explicit `trm` commands first, then by the last moment an event can come, then by
    // time, then in the order read
    segments.sort_by_key(|s| (s.hook, s.latest, s.ts, s.call, s.part));

    // Whether every segment in `chosen` can be given a different event
    fn servable(chosen: &[&Segment], at: usize, used: &mut Vec<usize>) -> bool {
        let Some(segment) = chosen.get(at) else {
            return true;
        };
        for &event in &segment.candidates {
            if !used.contains(&event) {
                used.push(event);
                if servable(chosen, at + 1, used) {
                    used.pop();
                    return true;
                }
                used.pop();
            }
        }
        false
    }
    let mut served: Vec<&Segment> = Vec::new();
    for segment in &segments {
        served.push(segment);
        if !servable(&served, 0, &mut Vec::new()) {
            served.pop();
        }
    }
    let contention = Contention {
        shared_event: segments.iter().enumerate().any(|(at, a)| {
            segments[at + 1..]
                .iter()
                .any(|b| a.candidates.iter().any(|e| b.candidates.contains(e)))
        }),
        denied: segments.iter().any(|s| {
            !s.candidates.is_empty() && !served.iter().any(|v| (v.call, v.part) == (s.call, s.part))
        }),
    };
    let credited = served
        .iter()
        .filter(|s| s.hook)
        .map(|s| (s.call, s.part))
        .collect();
    (credited, contention)
}

fn fixture_events(fx: &Fixture) -> HookEvents {
    let mut events = HookEvents::new();
    for e in &fx.events {
        events
            .entry((e.session.to_string(), e.cmd.to_string()))
            .or_default()
            .push((e.ts, e.identity.to_string()));
    }
    for list in events.values_mut() {
        list.sort_by_key(|(ts, _)| *ts);
    }
    events
}

/// Run the audit's code on the fixture and compare it with the model.
fn check_fixture(fx: &Fixture) -> Result<(HashSet<(usize, usize)>, Contention), String> {
    let calls = fixture_calls(fx);
    let merged = model_merge(fx);
    let seen: Vec<_> = calls
        .all
        .iter()
        .map(|c| {
            let mut sessions: Vec<&str> = c.sessions.iter().map(String::as_str).collect();
            sessions.sort_unstable();
            (c.ts, c.cmd.as_str(), sessions, c.recent, c.counted)
        })
        .collect();
    let expected: Vec<_> = merged
        .iter()
        .map(|(ts, cmd, sessions, recent, counted)| {
            (*ts, *cmd, sessions.clone(), *recent, *counted)
        })
        .collect();
    if seen != expected {
        return Err(format!(
            "merged calls differ\n  audit {seen:?}\n  model {expected:?}"
        ));
    }
    let got = hooked_segments(&calls.all, &fixture_events(fx));
    let (want, contention) = model_credited(fx);
    if got != want {
        return Err(format!("credit differs\n  audit {got:?}\n  model {want:?}"));
    }
    Ok((got, contention))
}

fn copy(
    id: Option<&'static str>,
    cmd: &'static str,
    ts: Option<u64>,
    session: &'static str,
) -> CopyFx {
    CopyFx {
        id,
        agent: "claude",
        cmd,
        ts,
        timed: ts.is_some(),
        recent: true,
        session,
    }
}

fn event(session: &'static str, cmd: &'static str, identity: &'static str, ts: u64) -> EventFx {
    EventFx {
        session,
        cmd,
        identity,
        ts,
    }
}

#[test]
fn a_call_before_the_cutoff_keeps_the_event_it_made() {
    // 2026-12-01: the call before the window did not claim its event, so the next
    // identical call in the window was credited with it, and its own was missed
    let fx = Fixture {
        copies: vec![
            copy(Some("old"), "cargo test", Some(1000), "s1"),
            copy(Some("new"), "cargo test", Some(1020), "s1"),
        ],
        ends: vec![],
        events: vec![
            event("s1", "cargo", "cargo:test", 1015),
            event("s1", "cargo", "cargo:test", 1025),
        ],
        cutoff: Some(1010),
        exclude_undated: true,
    };
    let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
    assert_eq!(credited, HashSet::from([(0, 0), (1, 0)]));
}

#[test]
fn a_call_two_sessions_hold_leaves_the_other_call_its_event() {
    // 2026-12-01: the shared call took the earliest event of either session, which
    // was the only one the call in `s2` could use
    let fx = Fixture {
        copies: vec![
            copy(Some("shared"), "cargo test", Some(1000), "s1"),
            copy(Some("shared"), "cargo test", Some(1000), "s2"),
            copy(Some("only"), "cargo test", Some(1005), "s2"),
        ],
        ends: vec![],
        events: vec![
            event("s2", "cargo", "cargo:test", 1006),
            event("s1", "cargo", "cargo:test", 1010),
        ],
        cutoff: None,
        exclude_undated: false,
    };
    let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
    assert_eq!(credited, HashSet::from([(0, 0), (1, 0)]));
}

#[test]
fn identical_calls_at_one_time_are_served_in_the_order_they_were_read() {
    // One event, two identical commands at the same time: the first read is credited
    let fx = Fixture {
        copies: vec![
            copy(Some("a"), "cargo test", Some(1000), "s1"),
            copy(Some("b"), "cargo test", Some(1000), "s1"),
        ],
        ends: vec![],
        events: vec![event("s1", "cargo", "cargo:test", 1003)],
        cutoff: None,
        exclude_undated: false,
    };
    let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
    assert_eq!(credited, HashSet::from([(0, 0)]));
}

/// A small generator with a fixed seed: no dependency, and the same inputs everywhere.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

fn random_fixture(seed: u64) -> Fixture {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let sessions = ["s1", "s2", "s3"];
    let commands = [
        "cargo test",
        "cargo build",
        "trm cargo test",
        "trm read f",
        "cat f",
        "cargo test && cargo build",
        "cargo test && trm cargo build",
        "cargo test | tail",
        "echo hi",
    ];
    let ids = ["a", "b", "c", "d"];
    let mut copies = Vec::new();
    for call in 0..1 + dice.below(5) {
        let id = if dice.below(5) == 0 {
            None
        } else {
            Some(ids[call as usize % ids.len()])
        };
        let cmd = dice.pick(&commands);
        let base = 1000 + dice.below(40);
        let agent = if dice.below(8) == 0 {
            "codex"
        } else {
            "claude"
        };
        // Copies of one call: resumed sessions and stored requests
        for _ in 0..1 + dice.below(3) {
            let timed = dice.below(3) != 0;
            let ts = match dice.below(6) {
                0 => None,
                1 => Some(base + dice.below(90)),
                _ => Some(base),
            };
            copies.push(CopyFx {
                id,
                agent,
                cmd,
                ts,
                timed: timed && ts.is_some(),
                recent: dice.below(4) != 0,
                session: dice.pick(&sessions),
            });
            if id.is_none() {
                break;
            }
        }
    }
    let kinds = [
        ("cargo", "cargo:test"),
        ("cargo", "cargo:build"),
        ("cargo", "cargo"),
        ("read", "f"),
    ];
    let events = (0..dice.below(9))
        .map(|_| {
            let (cmd, identity) = dice.pick(&kinds);
            EventFx {
                session: dice.pick(&sessions),
                cmd,
                identity,
                ts: 995 + dice.below(150),
            }
        })
        .collect();
    // Some calls take minutes; an end before the call is another copy's
    let ends = (0..dice.below(5))
        .map(|_| (dice.pick(&ids), dice.below(3) == 0, 995 + dice.below(150)))
        .collect();
    Fixture {
        copies,
        ends,
        events,
        cutoff: (dice.below(2) == 0).then(|| 1000 + dice.below(60)),
        exclude_undated: dice.below(2) == 0,
    }
}

#[test]
fn merging_and_event_credit_match_a_model_on_random_histories() {
    let (mut credited_somewhere, mut shared, mut denied) = (0, 0, 0);
    for seed in 1..=1500 {
        let fx = random_fixture(seed);
        match check_fixture(&fx) {
            Ok((credited, contention)) => {
                credited_somewhere += usize::from(!credited.is_empty());
                shared += usize::from(contention.shared_event);
                denied += usize::from(contention.denied);
            }
            Err(difference) => panic!("seed {seed}: {difference}\n{fx:#?}"),
        }
    }
    println!(
        "1500 histories: {credited_somewhere} credit someone, {shared} share an event, {denied} deny someone"
    );
    // The generator must reach the interesting cases, or the check proves little:
    // segments that could take the same event, and one that went without
    assert!(credited_somewhere > 300, "credited: {credited_somewhere}");
    assert!(shared > 100, "segments sharing an event: {shared}");
    assert!(denied > 50, "segments denied an event: {denied}");
}

#[test]
fn assignment_serves_as_many_as_it_can_and_earlier_ones_first() {
    // The first would take what only the second can use, and moves over
    assert_eq!(assign(&[vec![1, 2], vec![1]]), [true, true]);
    // A chain of three such moves
    assert_eq!(
        assign(&[vec![1, 2], vec![2, 3], vec![3, 4], vec![1]]),
        [true; 4]
    );
    // Too few events: the earlier ones keep theirs
    assert_eq!(assign(&[vec![1], vec![1], vec![1, 2]]), [true, false, true]);
    assert_eq!(assign::<u8>(&[vec![], vec![]]), [false, false]);
}

#[test]
fn heredoc_bodies_are_not_counted_as_commands() {
    for (command, counted) in [
        (
            "cat > f <<'EOF'\nfrag=['cat a']\ncat a\nEOF\ncat real",
            vec!["cat real"],
        ),
        ("python3 - <<-X\n\tcat a\n\tX\ncat b", vec!["cat b"]),
        (
            "git commit -m \"$(cat <<'EOF'\nit's \"x\n cat a\nEOF\n)\" && cat b",
            vec!["cat b"],
        ),
        ("true <<A <<\\B\ncat 1\nA\ncat 2\nB\ncat 3", vec!["cat 3"]),
        ("true <<EOF\ncat never ends", vec![]),
        ("true <<'E F'\n$((\nE F\ncat b", vec!["cat b"]),
        ("true <<EOF\nx\\\nEOF\ncat in\nEOF\ncat b", vec!["cat b"]),
        ("true <<'EOF'\nx\\\nEOF\ncat b", vec!["cat b"]),
        ("true <<123\ncat in\n123\ncat b", vec!["cat b"]),
        ("true<<123\ncat in\n123\ncat b", vec!["cat b"]),
        ("echo $[1<<2]\ncat b", vec!["cat b"]),
        ("true <<$'END'\ncat in\nEND\ncat b", vec!["cat b"]),
        ("true <<$'\\x45ND'\ncat in\nEND\ncat b", vec!["cat b"]),
        ("true <<$'\\105ND'\ncat in\nEND\ncat b", vec!["cat b"]),
        // `\u` as zsh and bash 4.2 or later read it; the bash 3.2 of macOS keeps it as written
        ("true <<$'\\u0045ND'\ncat in\nEND\ncat b", vec!["cat b"]),
        ("true <<$'\\U00000045ND'\ncat in\nEND\ncat b", vec!["cat b"]),
        ("true <<$'E\\x4eD'\ncat in\nEND\ncat b", vec!["cat b"]),
        (
            "true <<$'\\x45\\x4E\\x44'\ncat in\nEND\ncat b",
            vec!["cat b"],
        ),
        ("true <<$'E\\tND'\ncat in\nE\tND\ncat b", vec!["cat b"]),
        ("true <<$'\\xEND'\ncat in\ncat b", vec![]),
        ("true <<$'E\\'F'\ncat in\nE'F\ncat b", vec!["cat b"]),
        ("true <<$'\\u00e9'\ncat in\né\ncat b", vec!["cat b"]),
        ("true <<$'E\\'F'\ncat in\nE'F\ncat b", vec!["cat b"]),
        ("true <<$'A\\\\B'\ncat in\nA\\B\ncat b", vec!["cat b"]),
        ("true <<EO\\\nF\ncat in\nEOF\ncat b", vec!["cat b"]),
        ("true <<\"EO\\\nF\"\ncat in\nEOF\ncat b", vec!["cat b"]),
        ("true <<E$X\ncat in\nE$X\ncat b", vec!["cat b"]),
        ("echo $'a' <<E\ncat in\nE\ncat b", vec!["cat b"]),
        ("echo $((( (1)) <<2))\ncat b", vec!["cat b"]),
        (
            "echo $(( ((1)) <<2 ))\ncat a\ntrue <<E\ncat in\nE\ncat b",
            vec!["cat a", "cat b"],
        ),
        ("(( (1) <<2 ))\ncat b", vec!["cat b"]),
        (
            "echo \"$(( (1)<<2 ))\" <<E\ncat in\nE\ncat b",
            vec!["cat b"],
        ),
        ("true <<\"A\\$B\"\ncat in\nA$B\ncat b", vec!["cat b"]),
        ("true <<\"A\\\\B\"\ncat in\nA\\B\ncat b", vec!["cat b"]),
        ("true <<\"A\\xB\"\ncat in\nA\\xB\ncat b", vec!["cat b"]),
        ("true <<'A\\$B'\ncat in\nA\\$B\ncat b", vec!["cat b"]),
        ("true <<\"A\\\"B\"\ncat in\nA\"B\ncat b", vec!["cat b"]),
        ("true <<A\\$B\ncat in\nA$B\ncat b", vec!["cat b"]),
        ("true $((1<<2))\ncat b", vec!["cat b"]),
        ("(( x = 1 << 2 ))\ncat b", vec!["cat b"]),
        ("echo $(( (1<<2) + 1 ))\ncat b", vec!["cat b"]),
        ("echo $(( (1<<2)))\ncat b", vec!["cat b"]),
        ("echo $((1)) <<E\ncat in\nE\ncat b", vec!["cat b"]),
        ("x=$((1)); y=$((2<<1))\ncat b", vec!["cat b"]),
        ("((i++)) && true <<E\ncat in\nE\ncat b", vec!["cat b"]),
        ("echo '((' && true <<E\ncat in\nE\ncat b", vec!["cat b"]),
        ("echo \"((\" && true <<E\ncat in\nE\ncat b", vec!["cat b"]),
        ("true <<$X\ncat in\n$X\ncat b", vec!["cat b"]),
        ("true <<{\ncat in\n{\ncat b", vec!["cat b"]),
        ("true <<-.E\n\tcat in\n\t.E\ncat b", vec!["cat b"]),
        ("true <<=\ncat in\n=\ncat b", vec!["cat b"]),
        ("true <<!\ncat in\n!\ncat b", vec!["cat b"]),
        ("echo a<<b\ncat in\nb\ncat b", vec!["cat b"]),
        ("true <<E\ncat in\nE\n((1))\ncat b", vec!["cat b"]),
        (
            "true <<E\n((\nE\ncat a\ntrue <<F\n))\nF\ncat b",
            vec!["cat a", "cat b"],
        ),
        ("echo $((1\n<<2))\ncat b", vec!["cat b"]),
        (
            "true $((2)) <<E\ncat in\nE\necho $((3))\ncat b",
            vec!["cat b"],
        ),
        ("true<<.END\ncat in\n.END\ncat b", vec!["cat b"]),
        ("true <<@x-1\ncat in\n@x-1\ncat b", vec!["cat b"]),
        ("echo $[a[1]<<2]\ncat b", vec!["cat b"]),
        ("[ -f x ] && true <<E\ncat in\nE\ncat b", vec!["cat b"]),
        // bash and zsh read this `<<2` as a heredoc too
        ("let x=1<<2\ncat b", vec![]),
        (
            &format!("echo $((1<<2{}))\ncat b", " ".repeat(300)),
            vec!["cat b"],
        ),
        ("echo $'it\\'s <<EOF'\ncat b", vec!["cat b"]),
        ("echo $'a\\'; cat in' | head; cat b", vec!["cat b"]),
        ("echo \\$'a\\'; cat b", vec!["cat b"]),
        ("echo $((x<<2)) $((1<<n))\ncat b", vec!["cat b"]),
        ("echo \"$((a<<b))\"; (( x <<= y ))\ncat b", vec!["cat b"]),
        ("true <<< \"EOF\"\ncat b", vec!["cat b"]),
        ("echo '<<EOF'\ncat b", vec!["cat b"]),
        ("true # <<EOF\ncat b", vec!["cat b"]),
        ("true <<EOF\nEO\\\nF\ncat b", vec!["cat b"]),
        ("echo ${v:-a<<EOF}\ncat b", vec!["cat b"]),
    ] {
        let found: Vec<_> = classify_shell_command(command)
            .into_iter()
            .map(|segment| segment.cmd)
            .collect();
        assert_eq!(found, counted, "{command:?}");
    }
}

/// What the audit counts for one command that no hook changed.
fn counted(cmd: &str) -> AuditBucket {
    let call = Call {
        agent: "codex".into(),
        ts: None,
        timed: false,
        end: None,
        recent: true,
        counted: true,
        model: String::new(),
        cmd: cmd.into(),
        classified: Default::default(),
        cwd: None,
        sessions: Vec::new(),
    };
    let mut agents = BTreeMap::new();
    count_calls(
        &[call],
        &HookEvents::new(),
        &mut agents,
        &mut BTreeMap::new(),
        &mut Vec::new(),
        &mut BTreeMap::new(),
    );
    agents.remove("codex").unwrap_or_default()
}

/// A command the hook puts through `trm` saves with it or misses a saving without it, and
/// both or neither: the audit and the hook ask the same questions.
#[test]
fn the_audit_agrees_with_the_hook_on_what_trm_shortens() {
    let tools: &[(&str, &[&str])] = &[
        (
            "git",
            &[
                "status",
                "status -s",
                "status -v",
                "status --porcelain",
                "diff",
                "diff --stat",
                "diff -p HEAD",
                "diff --cached",
                "diff --name-only",
                "diff HEAD -- src",
                "diff --word-diff",
                "diff --color=always",
                "diff --color=never",
                "show --color",
                "show",
                "show HEAD",
                "show --stat",
                "show HEAD:src/a.rs",
                "log",
                "log -5",
                "log -p",
                "log --oneline",
                "log --format=%H",
                "log --graph",
                "-C sub diff",
                "-C sub status",
                "-C sub show HEAD",
                "--no-pager diff",
                "-c a=b diff",
                "commit -m x",
                "add .",
                "push",
                "branch",
                "stash list",
                "blame a",
                "--version",
                "diff --raw",
                "diff -U0",
            ],
        ),
        (
            "cargo",
            &[
                "test",
                "test --quiet",
                "test -- --nocapture",
                "test a -- --list",
                "test --no-run",
                "build",
                "build --release",
                "check",
                "clippy -- -D warnings",
                "+nightly test",
                "run",
                "fmt",
                "tree",
                "doc",
                "test --message-format json",
                "build -v",
                "test --help",
                "bench",
                "nextest run",
                "fmt --check",
                "b",
                "c",
            ],
        ),
        (
            "swift",
            &[
                "build",
                "build -c release",
                "test",
                "test --list-tests",
                "test --filter A",
                "build --show-bin-path",
                "run",
                "package describe",
                "test --help",
            ],
        ),
        ("swiftc", &["a.swift", "-parse a.swift"]),
        (
            "rg",
            &[
                "foo",
                "foo src",
                "-n foo",
                "-i foo src",
                "--files",
                "--files src",
                "-l foo",
                "-c foo",
                "--json foo",
                "--version",
                "-0 foo",
                "-A3 foo",
                "-tjs foo",
                "--raw foo",
                "-e a -e b src",
                "--count-matches foo",
                "-o foo",
                "--heading foo",
                "-q foo",
                "-r x foo",
                "--stats foo",
                "'a b' src",
                "--files-with-matches foo",
                "-U foo",
            ],
        ),
        (
            "find",
            &[
                ".",
                "src -name '*.rs'",
                "src -print0",
                "src -ls",
                "src -name a -print",
                "src -type f",
                ". -delete",
                ". -exec rm {} ;",
                "src -maxdepth 1",
                "src -printf %p",
                "a b",
                "src -newer a",
                "-L src",
                "src -quit",
                "src -empty",
            ],
        ),
        (
            "ls",
            &[
                "",
                "-l",
                "-la",
                "-la src",
                "-la a b",
                "-1",
                "-R",
                "-lR",
                "-lh src",
                "-lt",
                "-la src/*.rs",
                "-ld src",
                "--color=always -l",
                "-li",
                "-l --all",
            ],
        ),
        ("cat", &["a", "-n a", "a b"]),
        ("head", &["a", "-n 5 a", "-5 a"]),
        ("tail", &["a", "-n 5 a", "-f a"]),
        ("sed", &["-n 1,5p a"]),
    ];
    // The hook starts with none of these, but `trm` shortens them when asked
    let known = ["cargo fmt --check", "cargo b", "cargo c"];
    let mut agreed = 0;
    for (tool, forms) in tools {
        for form in *forms {
            for (before, after) in [
                ("", ""),
                ("A=1 ", ""),
                ("", " 2>/dev/null"),
                ("cd x && ", ""),
            ] {
                let cmd = format!("{before}{tool} {form}{after}");
                let cmd = cmd.trim();
                let plain = counted(cmd);
                assert!(plain.adopted() == 0 && plain.trm_exact == 0, "{cmd}");
                let Some(hooked) = crate::hook::rewrite_shell_command(cmd) else {
                    // It passes over more words and redirects than an agent has to
                    if before.is_empty() && after.is_empty() && !known.contains(&cmd) {
                        assert_eq!(plain.bypasses(), 0, "{cmd}: the hook leaves it alone");
                    }
                    continue;
                };
                let wrapped = counted(&hooked);
                assert_eq!(wrapped.bypasses(), 0, "{hooked}");
                assert_eq!(wrapped.adopted(), plain.bypasses(), "{cmd} as {hooked}");
                assert_eq!(wrapped.adopted() + wrapped.trm_exact, 1, "{hooked}");
                agreed += plain.bypasses();
            }
        }
    }
    assert!(agreed > 50, "{agreed}");
}
