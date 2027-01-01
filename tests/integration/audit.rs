use super::*;

#[test]
fn audit_counts_adoption_and_ignores_pipes_heredocs_and_sed_edits() {
    let dir = temp_dir("audit");
    let log = dir.join("rollout-test.jsonl");
    let lines = [
        r#"{"type":"event_msg","payload":{"thread_settings":{"model":"gpt-5.4"}}}"#,
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm read Foo.swift && cat Bar.swift && sed -n '1,50p' Baz.swift\"})"}}"#,
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"rg foo | head -n 10 && cat <<EOF > out.txt && sed -i '' 's/a/b/' x.txt && git log --format=%h\"})"}}"#,
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"trm_read\":1"), "got: {json}");
    assert!(json.contains("\"cat\":1"), "got: {json}");
    assert!(json.contains("\"sed_read\":1"), "got: {json}");
    assert!(
        json.contains("\"head\":0"),
        "piped head should not count: {json}"
    );
    // `rg foo | head` is a pipeline: reported apart from adoption and bypasses
    assert!(json.contains("\"rg\":0"), "got: {json}");
    assert!(
        json.contains("\"piped\":{\"total\":1,\"native\":{\"rg\":1}"),
        "got: {json}"
    );
    assert!(json.contains("\"bypasses\":0,\"total\":1"), "got: {json}");

    assert!(json.contains("\"exact\":2"), "got: {json}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_credits_a_hook_rewritten_search_only_to_the_matching_call() {
    let dir = temp_dir("audit_fingerprint");
    let work = dir.join("work");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(work.join("f"), "alpha\n").unwrap();
    let log = dir.join("events.jsonl");
    let session = "11111111-aaaa-bbbb-cccc-000000000001";
    let cwd = fs::canonicalize(&work).unwrap();
    // `alphabet` finds nothing and logs nothing; `alpha`, seconds later, logs one event
    let call = |second: u32, command: &str, folder: Option<&std::path::Path>| {
        let cwd = folder.map_or_else(String::new, |f| format!("\"cwd\":\"{}\",", f.display()));
        format!(
            "{{{cwd}\"timestamp\":\"2020-01-01T00:00:0{second}Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":\"{command}\"}}}}]}}}}\n"
        )
    };
    let run_hooked = |args: &[&str]| {
        telemetry_command(&log)
            .env("TRM_AGENT", "claude")
            .env("TRM_SESSION", session)
            .args(args)
            .current_dir(&work)
            .output()
            .unwrap()
    };
    // What the hook runs for `grep alpha f`
    assert!(
        run_hooked(&["grep", "--max", "50", "--max-chars", "180", "alpha", "f"])
            .status
            .success()
    );
    // Put the event five seconds after the first call
    let event = fs::read_to_string(&log).unwrap();
    let (_, rest) = event.split_once(",\"cmd\"").unwrap();
    fs::write(&log, format!("{{\"ts\":1577836805,\"cmd\"{rest}")).unwrap();

    let audit = |lines: String| {
        fs::write(transcripts.join(format!("{session}.jsonl")), lines).unwrap();
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", "2020-01-01T00:00:02Z", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    // Only the call at second 3 is counted; the earlier one still competes for the event
    let report =
        audit(call(0, "grep alphabet f", Some(&cwd)) + &call(3, "grep alpha f", Some(&cwd)));
    assert!(report.contains("\"adopted\":1,"), "{report}");
    assert!(report.contains("\"exact\":0"), "{report}");

    // Without the folder, after `cd`, or with a shell variable, nothing is credited
    for (command, folder) in [
        ("grep alpha f", None),
        ("grep alpha f", Some(dir.as_path())),
        ("grep $PATTERN f", Some(cwd.as_path())),
    ] {
        let report = audit(call(3, command, folder));
        for count in ["\"adopted\":0,", "\"exact\":1"] {
            assert!(report.contains(count), "{command} {folder:?}: {report}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_tracks_rg_and_grep_adoption_without_counting_piped_grep() {
    let dir = temp_dir("audit_rg");
    let log = dir.join("rollout-rg.jsonl");
    let lines = [
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm rg foo src/ && rg bar src/ && grep -rn baz src/ && ls -la | grep swift\"})"}}"#,
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let j = String::from_utf8(out.stdout).unwrap();
    assert!(j.contains("\"trm_rg\":1"), "got: {j}");
    assert!(j.contains("\"rg\":1"), "got: {j}");
    assert!(j.contains("\"grep\":1"), "piped grep must not count: {j}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_filters_commands_by_per_line_timestamp() {
    let dir = temp_dir("audit_ts");
    let log = dir.join("rollout-ts.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let lines = [
        r#"{"timestamp":"OLD","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"cat old.swift\"})"}}"#
            .replace("OLD", &iso_utc(now - 7200)),
        r#"{"timestamp":"RECENT","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm read new.swift -r 1-20\"})"}}"#
            .replace("RECENT", &iso_utc(now - 60)),
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "1h", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let j = String::from_utf8(out.stdout).unwrap();
    assert!(
        j.contains("\"trm_read\":1"),
        "expected trm read counted: {j}"
    );
    assert!(
        j.contains("\"cat\":0"),
        "expected 2020 cat filtered out: {j}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_counts_each_claude_tool_call_once() {
    let dir = temp_dir("audit_repeats");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let session = "22222222-aaaa-bbbb-cccc-000000000002";
    // A Claude row holding Bash calls; `id` is empty for a row that has none
    let row = |kind: &str, calls: &[(&str, &str)]| {
        let content: Vec<String> = calls
            .iter()
            .map(|(id, command)| {
                let id = if id.is_empty() {
                    String::new()
                } else {
                    format!("\"id\":\"{id}\",")
                };
                format!(
                    "{{\"type\":\"tool_use\",{id}\"name\":\"Bash\",\"input\":{{\"command\":\"{command}\"}}}}"
                )
            })
            .collect();
        format!(
            "{{\"type\":\"{kind}\",\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{}]}}}}\n",
            content.join(",")
        )
    };
    let pair = [("a", "ls -l one"), ("b", "ls -l two")];
    let first = row("assistant", &pair)
        // The same calls, stored again as the request that was sent
        + &row("api-request-blob", &pair)
        + &row("api-request-blob", &pair[..1])
        // Another call with the same text is its own call
        + &row("assistant", &[("c", "ls -l one")])
        // Without an id, nothing says two rows are one call
        + &row("assistant", &[("", "ls -l")])
        + &row("assistant", &[("", "ls -l")]);
    fs::write(transcripts.join(format!("{session}.jsonl")), first).unwrap();
    // A resumed session repeats earlier calls in a new file
    fs::write(
        transcripts.join("resumed.jsonl"),
        row("assistant", &[("a", "ls -l one"), ("d", "ls -l three")]),
    )
    .unwrap();
    let out = telemetry_command(&log)
        .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report = String::from_utf8(out.stdout).unwrap();
    for count in ["\"ls\":6", "\"bypasses\":6", "\"total\":6"] {
        assert!(report.contains(count), "{count}: {report}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_credits_a_resumed_call_to_the_session_that_ran_it() {
    let dir = temp_dir("audit_resumed");
    let work = dir.join("work");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(work.join("f"), "alpha\n").unwrap();
    let cwd = fs::canonicalize(&work).unwrap();
    let sessions = [
        "33333333-aaaa-bbbb-cccc-000000000001",
        "99999999-aaaa-bbbb-cccc-000000000009",
    ];
    // Either file may be read first, so each session takes a turn as the original
    for (original, resumed) in [(sessions[0], sessions[1]), (sessions[1], sessions[0])] {
        // A resumed copy may keep the call's time or carry its own, later one
        for resumed_hour in [0, 1] {
            let log = dir.join("events.jsonl");
            let _ = fs::remove_file(&log);
            // What the hook runs for `grep alpha f`, recorded under the original only
            let hooked = telemetry_command(&log)
                .env("TRM_AGENT", "claude")
                .env("TRM_SESSION", original)
                .args(["grep", "--max", "50", "--max-chars", "180", "alpha", "f"])
                .current_dir(&work)
                .output()
                .unwrap();
            assert!(hooked.status.success());
            let event = fs::read_to_string(&log).unwrap();
            let (_, rest) = event.split_once(",\"cmd\"").unwrap();
            fs::write(&log, format!("{{\"ts\":1577836805,\"cmd\"{rest}")).unwrap();

            for (session, hour) in [(original, 0), (resumed, resumed_hour)] {
                let row = format!(
                    "{{\"cwd\":\"{}\",\"timestamp\":\"2020-01-01T0{hour}:00:00Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"shared\",\"name\":\"Bash\",\"input\":{{\"command\":\"grep alpha f\"}}}}]}}}}\n",
                    cwd.display()
                );
                fs::write(transcripts.join(format!("{session}.jsonl")), row).unwrap();
            }
            let out = telemetry_command(&log)
                .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
                .args(["audit", "--since", "all", "--json"])
                .output()
                .unwrap();
            assert!(out.status.success());
            let report = String::from_utf8(out.stdout).unwrap();
            for count in ["\"adopted\":1", "\"bypasses\":0", "\"total\":1"] {
                assert!(
                    report.contains(count),
                    "{original} first, resumed hour {resumed_hour}, {count}: {report}"
                );
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a time in seconds since 1970.
fn iso_utc(secs: u64) -> String {
    let (mut year, mut days) = (1970u64, secs / 86_400);
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let time = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        days + 1,
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

#[test]
fn audit_applies_the_cutoff_to_when_a_repeated_call_first_ran() {
    let dir = temp_dir("audit_cutoff_repeats");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    // A row for one Bash call; without a time it is a stored request
    let row = |id: &str, time: Option<&str>| {
        let time = time.map_or_else(
            || "\"type\":\"api-request-blob\",".to_string(),
            |t| format!("\"type\":\"assistant\",\"timestamp\":\"{t}\","),
        );
        format!(
            "{{{time}\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"ls -l {id}\"}}}}]}}}}\n"
        )
    };
    let audit = |since: &str| {
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", since, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{since}");
        String::from_utf8(out.stdout).unwrap()
    };
    let counted = |report: &str, total: usize| {
        let field = format!("\"total\":{total},");
        assert!(report.contains(&field), "{field}: {report}");
    };
    let write = |name: &str, rows: String| fs::write(transcripts.join(name), rows).unwrap();

    // The original may be read before or after its resumed copy
    for (original, resumed) in [("1.jsonl", "2.jsonl"), ("2.jsonl", "1.jsonl")] {
        write(original, row("a", Some("2020-01-01T00:00:00Z")));
        write(resumed, row("a", Some("2020-01-01T01:00:00Z")));
        counted(&audit("2020-01-01T00:30:00Z"), 0);
        counted(&audit("2020-01-01T00:00:00Z"), 1);

        // A stored request takes its neighbor's time only if no copy has its own
        let earlier = row("z", Some("2019-01-01T00:00:00Z"));
        write(original, row("a", Some("2020-01-01T01:00:00Z")));
        write(resumed, earlier.clone() + &row("a", None));
        counted(&audit("2020-01-01T00:30:00Z"), 1);
        write(original, row("a", Some("2020-01-01T00:00:00Z")));
        write(
            resumed,
            row("y", Some("2020-01-01T02:00:00Z")) + &row("a", None),
        );
        counted(&audit("2020-01-01T00:30:00Z"), 1); // only `y`
    }

    // A relative window skips old files. A resumed session keeps the times of the calls it copies
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let old = now - 3 * 86_400;
    write("1.jsonl", row("b", Some(&iso_utc(old))));
    write(
        "2.jsonl",
        row("b", Some(&iso_utc(old))) + &row("c", Some(&iso_utc(now - 60))),
    );
    // Old files add nothing, whatever times they hold
    write("3.jsonl", row("d", None));
    write("4.jsonl", row("e", Some(&iso_utc(now - 60))));
    for name in ["1.jsonl", "3.jsonl", "4.jsonl"] {
        fs::File::options()
            .write(true)
            .open(transcripts.join(name))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(old))
            .unwrap();
    }
    let report = audit("1d");
    counted(&report, 1); // only `c`
    assert!(report.contains("\"files_scanned\":1,"), "{report}");
    counted(&audit("7d"), 4);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_gives_each_hook_event_to_the_command_that_made_it() {
    let dir = temp_dir("audit_event_owner");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    fs::write(dir.join("f"), "x\n").unwrap();
    // One real record, to be moved to any time and session
    let made = telemetry_command(&log)
        .env("TRM_AGENT", "claude")
        .env("TRM_SESSION", "template")
        .args(["git", "--version"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(made.status.success());
    let status = telemetry_command(&log)
        .env("TRM_AGENT", "claude")
        .env("TRM_SESSION", "template")
        .args(["ls", "-l", "f"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(status.status.success());
    let template = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .find(|line| line.contains("\"cmd\":\"fs\""))
        .unwrap()
        .to_string();
    let (_, rest) = template.split_once(",\"cmd\"").unwrap();
    // 2020-01-01T00:00:00Z
    let start = 1_577_836_800u64;
    let event = |second: u64, session: &str| {
        let line = format!("{{\"ts\":{},\"cmd\"{rest}", start + second);
        line.replace(
            "\"session\":\"template\"",
            &format!("\"session\":\"{session}\""),
        ) + "\n"
    };
    let row = |id: &str, second: u64| {
        format!(
            "{{\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"ls -l f\"}}}}]}}}}\n",
            iso_utc(start + second)
        )
    };
    let audit = |files: &[(&str, String)], events: String, since: u64| {
        let _ = fs::remove_dir_all(&transcripts);
        fs::create_dir_all(&transcripts).unwrap();
        for (name, rows) in files {
            fs::write(transcripts.join(name), rows).unwrap();
        }
        fs::write(&log, events).unwrap();
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", &iso_utc(start + since), "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };

    // A call before the window keeps the event it made, even one recorded inside it
    let report = audit(
        &[("s1.jsonl", row("before", 0) + &row("inside", 20))],
        event(15, "s1") + &event(25, "s1"),
        10,
    );
    assert!(report.contains("\"adopted\":1,\"bypasses\":0"), "{report}");
    let report = audit(
        &[("s1.jsonl", row("before", 0) + &row("inside", 5))],
        event(15, "s1"),
        3,
    );
    assert!(report.contains("\"adopted\":0,\"bypasses\":1"), "{report}");

    // A call two sessions hold leaves the one-session call its only possible event
    for (resumed, own) in [("s1", "s2"), ("s2", "s1")] {
        let report = audit(
            &[
                (&format!("{own}.jsonl"), row("shared", 0) + &row("only", 5)),
                (&format!("{resumed}.jsonl"), row("shared", 0)),
            ],
            event(10, own) + &event(30, resumed),
            0,
        );
        assert!(
            report.contains("\"adopted\":2,\"bypasses\":0"),
            "{own}: {report}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_keeps_piped_commands_out_of_adoption_and_counts_them_by_form() {
    let dir = temp_dir("audit_piped");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let commands = [
        // Piped: native first command, `trm` first command, `trm` as the last stage
        "cargo test | tail",
        "cargo test 2>&1 | tail",
        "trm cargo test | tail",
        "cargo test | trm",
        "trm cargo test | trm",
        "grep -rn x . | head",
        "ls -la | grep rs",
        "cargo test |& trm",
        "cargo test |\n  trm",
        // Not piped: a quoted `|`, `||`, and plain commands
        "rg 'a|b' src",
        "cargo test || true",
        "trm rg needle src",
        // One pipeline and one direct command in the same call
        "cargo test 2>&1 | tail && trm git status",
        // Checks and diagnostics have their own count, even when wrapped.
        "git diff --check",
        "git diff --quiet",
        "git diff --exit-code --no-patch --cached",
        "trm git --raw diff --quiet -p",
        "git -C 'another checkout' diff --check -p",
        // Global Git options do not make a native call an adoption opportunity.
        "git -C repo log",
        "git --no-pager log",
        // These still request a patch or treat the option as a path.
        "git diff --exit-code",
        "git diff --exit-code --no-patch -p",
        "git diff -- --quiet",
        // `trm` shortens a diff of another folder too
        "git -C repo diff",
        // `trm` prints these as Git does, so they miss nothing
        "git status -v",
        "git status --show-stash",
        "git log -p",
        "git log --stat -5",
        "git log -5",
        "git diff --raw",
        // The file is the shell's, not an argument
        "git log </dev/null",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(transcripts.join("s.jsonl"), rows).unwrap();
    let audit = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    // Adoption includes 2 wrapped calls and 7 bypasses. Pipelines and checks stand apart.
    for expected in [
        "\"adopted\":2,\"bypasses\":7,\"total\":9,\"adoption_pct\":22.2",
        "\"piped\":{\"total\":10,\"native\":{\"cargo\":3,\"grep\":1,\"ls\":1},\"trm_first\":{\"cargo\":2},\"into_trm\":{\"cargo\":3}",
        "\"rg\":1,\"grep\":0",
        "\"swift\":0,\"cargo\":1",
        "\"git_checks\":5",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&[]);
    assert!(
        text.contains("9 tracked non-piped shell commands"),
        "{text}"
    );
    assert!(text.contains("Git checks (outside adoption): 5"), "{text}");
    assert!(text.contains("Piped (not in adoption)"), "{text}");
    assert!(text.contains("native: cargo 3, grep 1, ls 1"), "{text}");
    assert!(text.contains("trm first: cargo 2"), "{text}");
    assert!(text.contains("into trm: cargo 3"), "{text}");
    // Piped commands are no bypass to act on
    let samples = audit(&["--bypasses"]);
    assert!(!samples.contains("| tail"), "{samples}");
    assert!(!samples.contains("git diff --check"), "{samples}");
    assert!(
        samples.contains("git diff --exit-code --no-patch -p"),
        "{samples}"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn json_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

#[test]
fn audit_counts_a_literal_bar_as_a_direct_command() {
    let dir = temp_dir("audit_literal_bar");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let commands = [
        r"rg a\|b src",
        "cargo test >| log.txt",
        "cargo test 2>| log.txt",
        "cargo test | tail",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(transcripts.join("s.jsonl"), rows).unwrap();
    let out = telemetry_command(&log)
        .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    for expected in [
        "\"rg\":1,",
        // `>|` saves the output, `2>|` only the errors
        "\"cargo\":1,",
        "\"saved\":1,",
        "\"bypasses\":2,\"total\":2",
        "\"piped\":{\"total\":1,\"native\":{\"cargo\":1}",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_counts_commands_trm_leaves_exact_apart_from_adoption() {
    let dir = temp_dir("audit_exact");
    let commands = [
        "cat a && head -3 a && tail -3 a && sed -n 1,2p a && grep x a",
        "trm cat a && trm head -3 a && trm tail -3 a && trm sed -n 1,2p a && trm grep x a",
        // These do shorten output
        "trm read a && trm grep --max 5 x a && trm grep --max-chars=40 x a",
        // A real miss, and a pipeline, which stays a pipeline
        "rg x && cat a | wc -l",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(dir.join("s.jsonl"), rows).unwrap();
    let audit = |args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("claude:{}", dir.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    for expected in [
        "\"adopted\":3,\"bypasses\":1,\"total\":4,\"adoption_pct\":75.0",
        "\"trm_read\":1,\"cat\":1,\"head\":1,\"tail\":1,\"sed_read\":1,\"trm_rg\":2,\"rg\":1,\"grep\":1",
        "\"exact\":10",
        "\"native\":{\"cat\":1}",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&["--bypasses"]);
    assert!(
        text.contains(
            "Exact output (outside adoption): 10 (cat 1, head 1, tail 1, sed -n 1, grep 1, ls 0, through trm 5, saved or discarded 0)"
        ),
        "{text}"
    );
    assert!(text.contains("(rg) rg x"), "{text}");
    assert!(!text.contains("(cat)"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_reads_commands_codex_runs_through_saved_helpers() {
    let dir = temp_dir("audit_helpers");
    let scripts = [
        // Saved and used at once, then again in later calls
        r#"store('r',`async(cmd,p={})=>{let r=await tools.exec_command({cmd,...p});text(r.output)}`);await eval(load('r'))('trm git status; cargo test')"#,
        r#"await eval(load("r"))(`trm rg "a b" ${load("dir")}; sed -n '1,5p' f`,{max_output_tokens:900}); await eval( load('r') )(String.raw`rg 'x\.y' src`)"#,
        // The other way to pass the command on, and a command that was saved too
        r#"store("c","async c => text(await tools.exec_command({ cmd: c }))"); store("job",`trm cargo test`)"#,
        r#"await eval(load("c"))(load("job"))"#,
        // These run no command of their own: another tool, a script and a saved command
        r#"store('poll',`async(id,cmd)=>text(await tools.write_stdin({session_id:id}))`);await eval(load('poll'))('rg no')"#,
        r#"store('py',`async(code)=>text(await tools.exec_command({cmd:"python3 - <<'E'\n"+code+"\nE"}))`);await eval(load('py'))('rg no')"#,
        r#"text(load("job")); eval(load("unknown"))("rg no"); eval(load("job"))("rg no")"#,
        // The name now holds something else
        r#"store("c",notes); await eval(load("c"))("rg no")"#,
        // A call without a helper still counts
        r#"await tools.exec_command({cmd:"rg y"})"#,
    ];
    let row = |script: &str| {
        format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"name\":\"exec\",\"input\":{}}}}}\n",
            json_quote(script)
        )
    };
    fs::write(
        dir.join("a.jsonl"),
        scripts.iter().map(|script| row(script)).collect::<String>(),
    )
    .unwrap();
    // Another session did not save that helper
    fs::write(dir.join("b.jsonl"), row(r#"eval(load("r"))("rg no")"#)).unwrap();

    let audit = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    for expected in [
        "\"sed_read\":1,\"trm_rg\":1,\"rg\":2,",
        "\"trm_build\":1,\"swift\":0,\"cargo\":1,\"trm_git\":1,",
        "\"adopted\":3,\"bypasses\":3,\"total\":6",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&["--bypasses"]);
    assert!(text.contains(r"(rg) rg 'x\.y' src"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_counts_only_listings_trm_shortens_as_bypasses() {
    let dir = temp_dir("audit_ls");
    let commands = [
        // `trm ls` prints these as `ls` does
        "ls",
        "ls -a src",
        "ls -d /Applications/*Free* 2>/dev/null",
        "ls src docs",
        "ls -la src docs",
        "ls -lt src",
        "ls -la src > list.txt",
        "ls -l src/*.rs",
        "ls -l {src,docs}",
        "trm ls src",
        // These it shortens
        "ls -la",
        "/bin/ls -lah ~/.cache 2>/dev/null",
        "command ls -l src 2>&1",
        "trm ls -la src",
        "trm find src -name x",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(dir.join("s.jsonl"), rows).unwrap();
    let audit = |args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("claude:{}", dir.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    for expected in [
        "\"trm_fs\":2,\"ls\":3,",
        "\"adopted\":2,\"bypasses\":3,\"total\":5",
        "\"exact\":10,\"ls_exact\":9",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&["--bypasses"]);
    assert!(
        text.contains("10 (cat 0, head 0, tail 0, sed -n 0, grep 0, ls 9, through trm 1, saved or discarded 0)"),
        "{text}"
    );
    assert!(text.contains("(ls) ls -la\n"), "{text}");
    assert!(!text.contains("(ls) ls src"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_reports_what_codex_read_and_what_it_cut() {
    let dir = temp_dir("audit_output");
    let row = |time: &str, id: &str, output: &str| {
        format!(
            "{{\"timestamp\":\"2020-01-0{time}T00:00:00Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call_output\",\"call_id\":\"{id}\",\"output\":{output}}}}}\n"
        )
    };
    let text = |text: &str| format!("{{\"type\":\"input_text\",\"text\":{}}}", json_quote(text));
    // 400 bytes, ~100 tokens, are what is left of 1000 tokens
    let warning = "Warning: truncated output (original token count: 1000)\n";
    let cut = format!("{warning}{}", "x".repeat(400 - warning.len()));
    let image = r#"{"type":"input_image","image_url":"data:image/png;base64,AAAAAAAA"}"#;
    let rows = [
        // Before the window
        row("1", "old", &json_quote(&cut)),
        row("3", "a", &format!("[{},{}]", text("four"), text(&cut))),
        // A forked session holds the call again
        row("3", "a", &format!("[{},{}]", text("four"), text(&cut))),
        row("3", "b", &format!("[{image},{}]", text(&"y".repeat(396)))),
        // A file that quotes the warning was not cut
        row(
            "4",
            "c",
            &json_quote(&format!(
                "log: {warning}{}",
                "z".repeat(395 - warning.len())
            )),
        ),
        // Two cuts in one call, and an old row that holds plain text
        row("4", "d", &format!("[{},{}]", text(&cut), text(&cut))),
        row("4", "e", "null"),
    ];
    let fields = |report: &str| {
        let (_, rest) = report.split_once("\"codex_output\":").expect(report);
        rest[..=rest.find('}').unwrap()].to_string()
    };
    fs::write(dir.join("s.jsonl"), rows.concat()).unwrap();
    let audit = |agent: &str, since: &str, args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("{agent}:{}", dir.display()))
            .args(["audit", "--since", since])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        fields(&audit("codex", "2020-01-02", &["--json"])),
        "{\"calls\":5,\"tokens\":500,\"cut_calls\":2,\"hidden_tokens\":2700}"
    );
    assert_eq!(
        fields(&audit("codex", "2020-01-04", &["--json"])),
        "{\"calls\":3,\"tokens\":300,\"cut_calls\":1,\"hidden_tokens\":1800}"
    );
    let shown = audit("codex", "2020-01-02", &[]);
    assert!(
        shown.contains(
            "Codex tool output: ~500 tokens in 5 calls; Codex cut 2 of them (40.0%) and hid ~2.7K tokens"
        ),
        "{shown}"
    );
    // Other agents do not record it, and nothing is said when there is none
    for (agent, since) in [("claude", "2020-01-02"), ("codex", "2020-01-05")] {
        assert_eq!(
            fields(&audit(agent, since, &["--json"])),
            "{\"calls\":0,\"tokens\":0,\"cut_calls\":0,\"hidden_tokens\":0}"
        );
        assert!(!audit(agent, since, &[]).contains("Codex tool output"));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bypassed_commands_print_without_control_characters() {
    let dir = temp_dir("audit_controls");
    fs::write(
        dir.join("s.jsonl"),
        concat!(
            r#"{"timestamp":"2020-01-01T00:00:01Z","message":{"model":"m\u001b[8m","content":[{"type":"tool_use","name":"Bash","input":{"command":"rg \"a\u001b]0;pwned\u0007\nb\" src"}}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let out = telemetry_command(&dir.join("events.jsonl"))
        .env("TRM_AUDIT_DIR", format!("claude:{}", dir.display()))
        .args(["audit", "--since", "all", "--bypasses", "--by-model"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let bad = text.chars().find(|c| c.is_control() && *c != '\n');
    assert_eq!(bad, None, "{text:?}");
    assert!(text.contains(r"a\u{1b}]0;pwned\u{7}"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

/// 2020-01-01T00:00:00Z
const START: u64 = 1_577_836_800;

/// What `trm` logs for a run that ended `second` seconds after `START`.
fn logged(session: &str, second: u64, cmd: &str, path: &str) -> String {
    format!(
        "{{\"ts\":{},\"cmd\":\"{cmd}\",\"agent\":\"claude\",\"session\":\"{session}\",\"provider\":\"unknown\",\"model\":\"unknown\",\"path\":\"{path}\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"trimmed\",\"range\":null,\"total_lines\":1,\"raw_bytes\":72,\"out_bytes\":72,\"raw_tokens\":19,\"out_tokens\":19}}\n",
        START + second
    )
}

/// A Claude row that calls Bash. `extra` is more fields of the row, each ending in a comma.
fn claude_call(id: &str, second: u64, command: &str, extra: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",{extra}\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
        iso_utc(START + second),
        json_quote(command)
    )
}

/// `trm audit --json` over Claude transcripts, given as paths and rows, and a log.
fn claude_audit(dir: &std::path::Path, files: &[(&str, String)], events: &str) -> String {
    let transcripts = dir.join("transcripts");
    let _ = fs::remove_dir_all(&transcripts);
    for (name, rows) in files {
        let file = transcripts.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, rows).unwrap();
    }
    let log = dir.join("events.jsonl");
    fs::write(&log, events).unwrap();
    let out = telemetry_command(&log)
        .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn audit_credits_a_subagent_call_to_the_session_that_started_it() {
    let dir = temp_dir("audit_subagent");
    let event = logged("parent", 10, "git", "git:status");
    let named = "\"sessionId\":\"parent\",";
    // Claude names the session on each row; without that, the folder does
    for (file, extra) in [
        ("p/parent.jsonl", ""),
        ("p/parent/subagents/agent-1.jsonl", named),
        ("p/parent/subagents/agent-1.jsonl", ""),
        ("p/parent/subagents/workflows/w/agent-1.jsonl", ""),
        // Older versions kept these files next to the session's own
        ("p/agent-1.jsonl", named),
    ] {
        let rows = claude_call("a", 5, "git status", extra);
        let report = claude_audit(&dir, &[(file, rows)], &event);
        assert!(
            report.contains("\"adopted\":1,\"bypasses\":0"),
            "{file} {extra}: {report}"
        );
    }
    // A session and its subagent share one event: only one of two calls made it
    let report = claude_audit(
        &dir,
        &[
            ("p/parent.jsonl", claude_call("a", 5, "git status", named)),
            (
                "p/parent/subagents/agent-1.jsonl",
                claude_call("b", 6, "git status", named),
            ),
        ],
        &event,
    );
    assert!(report.contains("\"adopted\":1,\"bypasses\":1"), "{report}");
    let _ = fs::remove_dir_all(&dir);
}

/// The row that brings a call's result back. `background` is a call that still runs.
fn claude_result(id: &str, second: u64, background: bool) -> String {
    let extra = if background {
        "\"toolUseResult\":{\"backgroundTaskId\":\"b1\"},"
    } else {
        ""
    };
    format!(
        "{{\"type\":\"user\",{extra}\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",\"content\":\"done\"}}]}},\"timestamp\":\"{}\"}}\n",
        iso_utc(START + second)
    )
}

/// The row that says a background call ended.
fn claude_notice(id: &str, second: u64) -> String {
    format!(
        "{{\"type\":\"queue-operation\",\"operation\":\"enqueue\",\"timestamp\":\"{}\",\"content\":\"<task-notification>\\n<tool-use-id>{id}</tool-use-id>\\n<status>completed</status>\\n</task-notification>\"}}\n",
        iso_utc(START + second)
    )
}

#[test]
fn audit_knows_a_background_call_by_the_text_of_its_result() {
    let dir = temp_dir("audit_moved");
    // Rows of subagents have no `toolUseResult`, so only the text says that the call runs on
    let result = |second: u64, content: &str| {
        claude_result("a", second, false)
            .replace("\"content\":\"done\"", &format!("\"content\":{content}"))
    };
    let moved = "Command did not complete within its 120s timeout and was moved to the background (ID: b1). Output is being written to: /tmp/b1.output.";
    let task = format!(
        "{{\"resultType\":\"task\",\"taskId\":\"b1\",\"status\":\"working\",\"statusMessage\":\"{moved}\"}}"
    );
    let task_text = json_quote(&task);
    let notice = claude_notice("a", 300);
    let mut wrong = Vec::new();
    for (what, result, notice, event, adopted) in [
        ("task", result(120, &task_text), &*notice, 299, 1),
        ("after the notice", result(120, &task_text), &notice, 301, 0),
        ("no notice", result(2, &task_text), "", 30, 1),
        (
            "text items",
            result(2, &format!("[{{\"type\":\"text\",\"text\":{task_text}}}]")),
            "",
            30,
            1,
        ),
        ("older text", result(2, &json_quote(moved)), "", 30, 1),
        (
            "older text after some output",
            result(2, &json_quote(&format!("Compiling x\n{moved}"))),
            "",
            30,
            1,
        ),
        (
            "started in the background",
            result(
                2,
                &json_quote(
                    "Command running in background with ID: b1. Output is being written to: /tmp/b1.output.",
                ),
            ),
            "",
            30,
            1,
        ),
        // Only the notice tells
        ("other words", result(2, "\"goes on\""), &notice, 299, 1),
        (
            "a finished command that printed the message",
            result(2, &json_quote(&format!("src/a.rs:5: {moved}\n> {task}"))),
            "",
            30,
            0,
        ),
        (
            "a finished task",
            result(2, &json_quote(&task.replace("working", "completed"))),
            "",
            30,
            0,
        ),
    ] {
        let named = "\"sessionId\":\"parent\",";
        let rows = claude_call("a", 0, "cargo test", named) + &result;
        let event = logged("parent", event, "cargo", "cargo:test");
        // The notice is in the parent's file
        for files in [
            vec![
                ("p/parent.jsonl", notice.to_string()),
                ("p/parent/subagents/agent-1.jsonl", rows.clone()),
            ],
            vec![("p/parent.jsonl", rows.clone() + notice)],
        ] {
            let report = claude_audit(&dir, &files, &event);
            let expected = format!("\"adopted\":{adopted},\"bypasses\":{},", 1 - adopted);
            if !report.contains(&expected) {
                let at = report.find("\"adopted\"").unwrap();
                wrong.push(format!(
                    "{what}, {} files: want {expected} got {}",
                    files.len(),
                    &report[at..]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_waits_for_a_hook_event_as_long_as_the_call_ran() {
    let dir = temp_dir("audit_slow");
    let call = |id: &str, second: u64, command: &str| claude_call(id, second, command, "");
    let test = |second: u64| logged("s", second, "cargo", "cargo:test");
    let item = |id: &str| format!("{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",");
    let two_results = claude_result("a", 200, false).replace(
        &item("a"),
        &format!("{}\"content\":\"\"}},{}", item("a"), item("b")),
    );
    for (what, rows, events, adopted, bypasses) in [
        (
            "a slow build",
            call("a", 0, "cargo test") + &claude_result("a", 180, false),
            test(180),
            1,
            0,
        ),
        (
            "a quick command after a slow one",
            call("a", 0, "cargo test && git status") + &claude_result("a", 91, false),
            test(90) + &logged("s", 91, "git", "git:status"),
            2,
            0,
        ),
        (
            "an event after the call ended is another command's",
            call("a", 0, "cargo test") + &claude_result("a", 10, false),
            test(30),
            0,
            1,
        ),
        (
            "a slow explicit call keeps its event from a native one",
            call("a", 0, "trm cargo test")
                + &call("b", 80, "cargo test")
                + &claude_result("a", 90, false)
                + &claude_result("b", 95, false),
            test(90),
            1,
            1,
        ),
        (
            "a background call ends with its notice, not with its first result",
            call("a", 0, "cargo test") + &claude_result("a", 1, true) + &claude_notice("a", 200),
            test(199),
            1,
            0,
        ),
        (
            "a background call without a notice",
            call("a", 0, "cargo test") + &claude_result("a", 1, true),
            test(50),
            1,
            0,
        ),
        (
            "nothing says when the call ended",
            call("a", 0, "cargo test"),
            test(61),
            0,
            1,
        ),
        (
            "a stored request repeats a result later",
            call("a", 0, "cargo test")
                + &claude_result("a", 10, false)
                + &claude_result("a", 100, false).replace("\"user\"", "\"api-request-blob\""),
            test(90),
            0,
            1,
        ),
        (
            "one row brings back two calls",
            call("a", 5, "cargo test") + &call("b", 5, "cargo build") + &two_results,
            test(195) + &logged("s", 196, "cargo", "cargo:build"),
            2,
            0,
        ),
    ] {
        let report = claude_audit(&dir, &[("s.jsonl", rows)], &events);
        let expected = format!("\"adopted\":{adopted},\"bypasses\":{bypasses},");
        assert!(report.contains(&expected), "{what}: {report}");
    }
    // A slow native call and a quick hooked one inside it: the event is the quick one's
    let rows = call("slow", 0, "cargo test --lib")
        + &call("quick", 100, "cargo test --doc")
        + &claude_result("quick", 110, false)
        + &claude_result("slow", 300, false);
    claude_audit(&dir, &[("s.jsonl", rows)], &test(105));
    let out = telemetry_command(&dir.join("events.jsonl"))
        .env(
            "TRM_AUDIT_DIR",
            format!("claude:{}", dir.join("transcripts").display()),
        )
        .args(["audit", "--since", "all", "--bypasses"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("(cargo) cargo test --lib"), "{text}");
    assert!(!text.contains("(cargo) cargo test --doc"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_counts_output_no_one_reads_apart_from_adoption() {
    let dir = temp_dir("audit_saved");
    let report = |command: &str| {
        let rows = claude_call("a", 0, command, "");
        claude_audit(&dir, &[("s.jsonl", rows)], "")
    };
    let mut wrong = Vec::new();
    let mut expect = |command: &str, expected: &str| {
        let report = report(command);
        if !report.contains(expected) {
            let at = report.find("\"adopted\"").unwrap();
            wrong.push(format!("{command}: want {expected} got {}", &report[at..]));
        }
    };
    for command in [
        "rg x > out",
        "git diff > p.patch",
        "git diff >> p.patch",
        "cargo test > log 2>&1",
        "cargo test 2>&1 >log",
        "cargo test &> log",
        "swift build >| log",
        "find src -name x 1>out",
        "cd a && git log >\"$OUT\" 2>/dev/null",
        // Thrown away, errors too
        "cargo build >/dev/null 2>&1",
        "git diff >/dev/null",
    ] {
        expect(
            command,
            "\"adopted\":0,\"bypasses\":0,\"total\":0,\"adoption_pct\":0.0",
        );
        expect(command, "\"exact\":1,\"ls_exact\":0,\"saved\":1,");
    }
    // `trm` saves nothing there either
    for command in ["trm git diff > p", "trm rg x &>o", "trm read a -s f > o"] {
        expect(command, "\"adopted\":0,\"bypasses\":0,");
        expect(command, "\"exact\":1,\"ls_exact\":0,\"saved\":0,");
    }
    for command in [
        "rg x 2>/dev/null",
        "git diff 2> err",
        "git log 2>/dev/null",
        "git log 2> err",
        "git status 2>&1",
        "cargo test 2>&1",
        "cargo test >&2",
        "rg '>' src",
        "rg \"a > b\" src",
        r"rg a\>b src",
        "rg x $(git ls-files > list)",
        "git diff \"$(git log --format=\"%H -> %s\" -1)\"",
        "rg \"$(echo \"x\" | sed \"s/a > b/c/\")\" src",
        // cargo's own messages are still read, and `trm cargo` shortens them
        "cargo build >/dev/null",
    ] {
        expect(command, "\"adopted\":0,\"bypasses\":1,");
    }
    let nested = "trm rg \"$(printf \"%s\" \"a => b\")\" src";
    expect(nested, "\"adopted\":1,\"bypasses\":0,");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // A saved `trm` run logs nothing, so the event is the hooked command's
    let rows = claude_call("a", 0, "trm cargo test > log", "")
        + &claude_call("b", 10, "cargo test", "")
        + &claude_result("a", 100, false)
        + &claude_result("b", 100, false);
    let report = claude_audit(
        &dir,
        &[("s.jsonl", rows)],
        &logged("s", 50, "cargo", "cargo:test"),
    );
    assert!(report.contains("\"adopted\":1,\"bypasses\":0,"), "{report}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_does_not_count_claudes_own_find_as_a_bypass() {
    let dir = temp_dir("audit_claude_find");
    let commands = [
        // Claude Code's shell runs its own tool for these, so `trm find` is no stand-in
        "find . -name x",
        "cd src && find . -name x",
        "time find . -name x",
        // The system's
        "/usr/bin/find . -name x",
        "command find . -name x",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(dir.join("s.jsonl"), rows).unwrap();
    let audit = |args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("claude:{}", dir.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    for expected in [
        "\"find\":2,\"adopted\":0,\"bypasses\":2,\"total\":2",
        "\"exact\":3,\"ls_exact\":0,\"saved\":0,\"find_own\":3,",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&["--bypasses"]);
    assert!(text.contains("Claude's own find 3"), "{text}");
    assert!(!text.contains("(find) find"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn audit_does_not_count_claudes_own_rg_as_a_bypass_where_none_is_installed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("audit_claude_rg");
    let (none, tools) = (dir.join("none"), dir.join("tools"));
    for path in [&none, &tools] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(tools.join("rg"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(tools.join("rg"), fs::Permissions::from_mode(0o755)).unwrap();
    // The last one asks for a program, which no function stands for
    let commands = ["rg foo src", "cd src && rg bar", "command rg foo"];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(dir.join("s.jsonl"), rows).unwrap();
    let audit = |agent: &str, path: &std::path::Path, args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("{agent}:{}", dir.display()))
            .env("PATH", path)
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    // `trm rg` could not run there; with `rg` installed it stands in for each of them
    for (path, bypasses, own) in [(&none, 1, 2), (&tools, 3, 0)] {
        let json = audit("claude", path, &["--json"]);
        for expected in [
            format!("\"rg\":{bypasses},"),
            format!("\"bypasses\":{bypasses},"),
            format!("\"rg_own\":{own},"),
        ] {
            assert!(json.contains(&expected), "{expected}: {json}");
        }
    }
    let text = audit("claude", &none, &["--bypasses"]);
    assert!(text.contains("Claude's own rg 2"), "{text}");
    assert!(!text.contains("(rg) rg"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_gives_claudes_own_find_no_event_another_command_made() {
    let dir = temp_dir("audit_claude_find_event");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    fs::write(dir.join("x"), "").unwrap();
    // One real record of each program, to be moved to any time
    let [ran_find, ran_ls] = [&["find", ".", "-name", "x"][..], &["ls", "-la", "."]].map(|args| {
        let _ = fs::remove_file(&log);
        let made = telemetry_command(&log)
            .env("TRM_AGENT", "claude")
            .env("TRM_SESSION", "s1")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(made.status.success());
        let record = fs::read_to_string(&log).unwrap();
        let (_, rest) = record.trim_end().split_once(",\"cmd\"").unwrap();
        rest.to_string()
    });
    let (ran_find, ran_ls) = (ran_find.as_str(), ran_ls.as_str());
    // 2020-01-01T00:00:00Z
    let start = 1_577_836_800u64;
    let (find, ls) = ("find . -name x", "ls -la .");
    let (find_ls, ls_find) = (&format!("{find}; {ls}"), &format!("{ls}; {find}"));
    type Case<'a> = (&'a [(u64, &'a str)], &'a [(u64, &'a str)], [usize; 3]);
    // Calls and events by second, then adopted, bypasses and Claude's own finds
    let cases: [Case; 12] = [
        // The hook leaves `find` alone, so the one event is from the `ls`
        (&[(0, find_ls)], &[(0, ran_ls)], [1, 0, 1]),
        (&[(0, find), (1, ls)], &[(1, ran_ls)], [1, 0, 1]),
        (&[(0, ls_find)], &[(0, ran_ls)], [1, 0, 1]),
        // The audit does not classify these, so nothing else wants their event
        (
            &[(0, find), (1, "(trm ls -la .)")],
            &[(1, ran_ls)],
            [0, 0, 1],
        ),
        (
            &[(0, find), (1, "for d in .; do trm ls -la $d; done")],
            &[(1, ran_ls)],
            [0, 0, 1],
        ),
        (
            &[(0, find), (1, "if true; then trm ls -la .; fi")],
            &[(1, ran_ls)],
            [0, 0, 1],
        ),
        // An `ls` is known by its name in any folder, and after trm's short name
        (
            &[(0, find), (1, "/bin/ls -la .")],
            &[(1, ran_ls)],
            [1, 0, 1],
        ),
        (&[(0, "strm ls -la ."), (0, ls)], &[(0, ran_ls)], [1, 1, 0]),
        // The system's `find` is rewritten, and comes first too
        (
            &[(0, find), (1, "/usr/bin/find . -name x")],
            &[(1, ran_find)],
            [1, 0, 1],
        ),
        // An older hook rewrote both
        (&[(0, find_ls)], &[(0, ran_find), (0, ran_ls)], [2, 0, 0]),
        (
            &[(0, find), (1, ls)],
            &[(0, ran_find), (1, ran_ls)],
            [2, 0, 0],
        ),
        // An `ls` that `trm` did not run is still a bypass
        (&[(0, find_ls)], &[], [0, 1, 1]),
    ];
    let mut wrong = Vec::new();
    for (calls, events, [adopted, bypasses, own]) in cases {
        let rows: String = calls
            .iter()
            .map(|(second, command)| {
                format!(
                    "{{\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                    iso_utc(start + second),
                    json_quote(command)
                )
            })
            .collect();
        fs::write(transcripts.join("s1.jsonl"), rows).unwrap();
        let events: String = events
            .iter()
            .map(|(second, ran)| format!("{{\"ts\":{},\"cmd\"{ran}\n", start + second))
            .collect();
        fs::write(&log, &events).unwrap();
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", "all", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let json = String::from_utf8(out.stdout).unwrap();
        for expected in [
            format!("\"adopted\":{adopted},\"bypasses\":{bypasses},"),
            format!("\"find_own\":{own},"),
        ] {
            if !json.contains(&expected) {
                wrong.push(format!("{calls:?} {expected} {json}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let _ = fs::remove_dir_all(&dir);
}

/// The audit of a home folder that holds these files.
fn home_audit(name: &str, files: &[(&str, String)], extra: &[&str]) -> String {
    let home = temp_dir(name);
    for (path, text) in files {
        put_bytes(&home.join(path), text.as_bytes());
    }
    let json = audit_of(trm_command().env("TRM_HOME", &home), extra);
    let _ = fs::remove_dir_all(&home);
    json
}

fn put_bytes(path: &std::path::Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn audit_of(command: &mut std::process::Command, extra: &[&str]) -> String {
    let out = command
        .args(["audit", "--since", "all", "--json"])
        .args(extra)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{error}");
    String::from_utf8(out.stdout).unwrap()
}

/// The audit of these commands, run one after another by Claude Code.
fn commands_audit(name: &str, commands: &[&str]) -> String {
    let rows: String = commands
        .iter()
        .enumerate()
        .map(|(at, command)| claude_call(&format!("c{at}"), 0, command, ""))
        .collect();
    home_audit(name, &[(".claude/projects/p/s.jsonl", rows)], &[])
}

fn has(json: &str, counts: &[&str]) {
    for count in counts {
        assert!(json.contains(count), "{count}: {json}");
    }
}

#[test]
fn audit_reads_a_command_that_starts_with_a_redirect() {
    let json = commands_audit("audit_redirect_first", &[">a=b rg foo", ">= git diff"]);
    has(&json, &["\"saved\":2", "\"total\":0"]);
}

#[test]
fn audit_reads_commands_with_quoted_values_and_tight_redirects() {
    let json = commands_audit(
        "audit_quoted_value",
        &[
            "RUSTFLAGS=\"-D warnings\" cargo test",
            "RUSTFLAGS=-Dwarnings cargo test",
            "git diff > p.patch",
            "git diff>p.patch",
        ],
    );
    has(&json, &["\"cargo\":2", "\"saved\":2", "\"total\":2"]);
}

#[test]
fn audit_asks_the_wrappers_what_they_shorten() {
    let json = commands_audit(
        "audit_same_question",
        &[
            "git show HEAD",
            "trm git show HEAD",
            // The rest print the same with and without `trm`
            "trm git status -s",
            "git status -s",
            "trm git commit -m x",
            "trm git --raw diff",
            "trm cargo run",
            "cargo run",
            "trm cargo fmt",
            "git diff --color",
            "trm git show --color=always",
            "swiftc a.swift",
            "swift test --list-tests",
            "cargo test -- --nocapture",
            "rg --version",
            "trm rg --raw x",
            "/usr/bin/find src -print0",
            "/usr/bin/find src -ls",
            "trm find . -delete",
        ],
    );
    has(
        &json,
        &[
            "\"adopted\":1,\"bypasses\":1,\"total\":2",
            "\"trm_git\":1,\"git\":1",
            // Eight through `trm`; a plain command that `trm` would not change is in no count
            "\"exact\":8",
        ],
    );
}

#[test]
fn audit_counts_a_pi_command_once_whatever_its_length_and_neighbors() {
    let row = |calls: &str| {
        format!(
            "{{\"type\":\"message\",\"timestamp\":\"2026-12-20T10:00:00Z\",\"message\":{{\"content\":[{calls}]}}}}\n"
        )
    };
    let read = r#"{"type":"toolCall","name":"read","arguments":{"path":"a"}}"#;
    let bash = |command: &str| {
        format!(
            r#"{{"type":"toolCall","id":"b","name":"bash","arguments":{{"command":"{command}"}}}}"#
        )
    };
    let session = ".pi/agent/sessions/s.jsonl";
    let long = format!("rg {}", "x".repeat(5000));
    for (name, calls) in [
        ("audit_pi_one", bash("rg foo")),
        ("audit_pi_three", [read, read, &bash("rg foo")].join(",")),
        ("audit_pi_long", bash(&long)),
    ] {
        let json = home_audit(name, &[(session, row(&calls))], &[]);
        has(&json, &["\"rg\":1", "\"bypasses\":1"]);
    }
    // A copy of a session holds the same calls; another call has another time
    let rows = row(&bash("rg foo"));
    let copies = [
        (session, rows.clone()),
        (".pi/agent/sessions/copy.jsonl", rows.clone()),
        (
            ".pi/agent/sessions/other.jsonl",
            rows.replace("10:00", "11:00"),
        ),
    ];
    has(&home_audit("audit_pi_copy", &copies, &[]), &["\"rg\":2"]);
}

/// A chat as FreePaw saves it: one JSON object, with these commands before and after the
/// point where the chat was shortened.
fn freepaw_chat(before: &[&str], after: &[&str]) -> String {
    let calls = |name: &str, commands: &[&str]| {
        let calls: Vec<String> = commands
            .iter()
            .enumerate()
            .map(|(at, command)| {
                let arguments = json_text(&format!("{{\"command\":{}}}", json_text(command)));
                format!(
                    r#"{{"type":"function_call","name":"shell","call_id":"{name}{at}","arguments":{arguments}}},{{"type":"function_call_output","call_id":"{name}{at}","output":"{{\"model\":\"not-this\",\"timestamp\":\"2020-01-01T00:00:00Z\"}}"}}"#
                )
            })
            .collect();
        calls.join(",")
    };
    let (before, after) = (calls("a", before), calls("b", after));
    // `working` is a second copy for the model, which it may have edited
    format!(
        r#"{{"archive":[{before}],"input":[{{"role":"user","content":"say \"model\":\"nor-this\""}},{after}],"model":"gpt-6.3-astra","project":"/p","provider":"openai","working":{{"after":2,"items":[{after}]}}}}"#
    )
}

fn json_text(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[test]
fn audit_reads_the_chats_freepaw_saves() {
    let chat = freepaw_chat(
        &["trm git diff", "ls -la src"],
        &["trm rg \"a b\" src", "cd x && git diff", "cat f"],
    );
    let files = [
        (".freepaw/sessions/one.json", chat),
        // What the user attached is no chat
        (
            ".freepaw/sessions/one.attachments/two.json",
            freepaw_chat(&[], &["git diff"]).replace("\"b0\"", "\"c0\""),
        ),
        // FreePaw is still writing this one
        (".freepaw/sessions/three.7.tmp", "{\"input\":[".to_string()),
        (".freepaw/sessions/four.json", "{\"input\":[".to_string()),
    ];
    let json = home_audit("audit_freepaw", &files, &[]);
    let counts = [
        "\"trm_git\":1",
        "\"trm_rg\":1",
        "\"ls\":1",
        "\"git\":1",
        "\"cat\":1",
        "\"adopted\":2",
        "\"bypasses\":2",
    ];
    has(&json, &counts);
    let home = temp_dir("audit_freepaw_model");
    put_bytes(&home.join(files[0].0), files[0].1.as_bytes());
    let out = trm_command()
        .env("TRM_HOME", &home)
        .args(["audit", "--by-model"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("freepaw/gpt-6.3-astra"), "{text}");
    assert!(!text.contains("-this"), "{text}");
    let _ = fs::remove_dir_all(&home);
    let only = |agent| home_audit("audit_freepaw_only", &files, &["--agent", agent]);
    has(&only("freepaw"), &["\"adopted\":2"]);
    has(&only("codex"), &["\"adopted\":0"]);
}

/// FreePaw saves when each command started. Those of older chats have no time: they count if
/// the chat was used in the window, and an explicit date leaves them out.
#[test]
fn audit_reads_when_a_freepaw_command_started() {
    let home = temp_dir("audit_freepaw_started");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let ago = |minutes: u64| now - minutes * 60_000;
    // `b0` is in both parts, and `b3` has no time
    let commands = [
        "git diff b0",
        "git diff b1",
        "trm git diff b2",
        "git diff b3",
    ];
    let chat = freepaw_chat(&["git diff a0"], &commands);
    let chat = chat.replace("\"archive\":[", "\"archive\":[COPY,");
    let from = chat
        .find(r#"{"type":"function_call","name":"shell","call_id":"b0""#)
        .unwrap();
    let to = from
        + chat[from..]
            .find(r#",{"type":"function_call_output""#)
            .unwrap();
    let copy = chat[from..to].to_string();
    let chat = chat.replace("COPY", &copy);
    let audit = |times: &str, args: &[&str]| {
        let chat = chat.replacen('{', &format!("{{{times}"), 1);
        put_bytes(&home.join(".freepaw/sessions/one.json"), chat.as_bytes());
        let out = trm_command()
            .env("TRM_HOME", &home)
            .arg("audit")
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let times = format!(
        r#""command_ms":{{"b3":5}},"command_started_ms":{{"a0":{},"b0":{},"b1":{},"b2":{}}},"#,
        ago(3 * 24 * 60),
        ago(30),
        ago(10),
        ago(5)
    );
    let counted = |times: &str, since: &str| {
        let json = audit(times, &["--json", "--since", since]);
        let count = |key: &str| {
            let rest = &json[json.find(key).unwrap() + key.len()..];
            rest[..rest.find([',', '}', '\n']).unwrap()]
                .trim()
                .parse()
                .unwrap()
        };
        (count("\"adopted\":"), count("\"bypasses\":"))
    };
    let counted = |times, since| -> (usize, usize) { counted(times, since) };
    assert_eq!(counted(&times, "all"), (1, 4));
    assert_eq!(counted(&times, "24h"), (1, 3));
    assert_eq!(counted(&times, "20m"), (1, 2));
    assert_eq!(counted(&times, "2020-01-01"), (1, 3));
    // Without a time, a command ran before the next one with a time: outside 5 minutes here
    let before = format!(r#""command_started_ms":{{"b2":{}}},"#, ago(5));
    assert_eq!(counted(&before, "10m"), (1, 4));
    assert_eq!(counted(&before, "4m"), (0, 1)); // only `b3`, which came later
    assert_eq!(counted(&before, "2020-01-01"), (1, 0));
    assert!(!audit(&before, &["-b", "--since", "10m"]).contains("ago ["));
    // The newest first, and those without a time last
    let list = audit(&times, &["-b", "--since", "all"]);
    let rows: Vec<_> = list
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        .map(str::trim)
        .collect();
    let row = |age: &str, name: &str| format!("{age}[freepaw/gpt-6.3-astra] (git) git diff {name}");
    let expected = [
        row("10m ago ", "b1"),
        row("30m ago ", "b0"),
        row("3d ago ", "a0"),
        row("", "b3"),
    ];
    assert_eq!(rows, expected, "{list}");
    // No time that can be read is no time
    for times in [
        "",
        r#""command_started_ms":null,"#,
        r#""command_started_ms":[1,2],"#,
        r#""command_started_ms":{"a0":"2026","b0":null,"b1":-5,"b2":0.5},"#,
    ] {
        assert_eq!(counted(times, "24h"), (1, 4), "{times}");
        assert_eq!(counted(times, "2020-01-01"), (0, 0), "{times}");
    }
    let _ = fs::remove_dir_all(&home);
}

/// Codex compresses its older sessions, which `trm` cannot read: it says how many.
#[test]
fn audit_says_how_many_compressed_logs_it_did_not_read() {
    let home = temp_dir("audit_compressed");
    let sessions = home.join(".codex/sessions/2026/12/25");
    for name in ["a.jsonl", "b.jsonl.zst", "c.jsonl.zst"] {
        put_bytes(&sessions.join(name), b"{}\n");
    }
    // Codex moves the chats that you archive
    let archived = home.join(".codex/archived_sessions");
    put_bytes(&archived.join("d.jsonl.zst"), b"{}\n");
    put_bytes(
        &archived.join("e.jsonl"),
        br#"{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git status\"}"}"#,
    );
    fs::File::options()
        .write(true)
        .open(sessions.join("c.jsonl.zst"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400))
        .unwrap();
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    for (since, unread) in [("24h", 2), ("7d", 3), ("all", 3)] {
        let json = run(&["audit", "--json", "--since", since]);
        let fields = format!("\"files_scanned\":2,\"compressed_logs_not_read\":{unread},");
        assert!(json.contains(&fields), "{since} {json}");
        assert!(json.contains("\"git\":1,"), "{since} {json}");
        let text = run(&["audit", "--since", since]);
        assert!(
            text.contains(&format!("Not read: {unread} Codex log")),
            "{text}"
        );
        let screen = run(&["ui", "--once", "--since", since]);
        let line = format!("Compressed Codex logs, not read: {unread}");
        assert!(screen.contains(&line), "{screen}");
    }
    let claude = run(&["audit", "--agent", "claude", "--since", "all"]);
    assert!(!claude.contains("Not read"), "{claude}");
    // A date reads every other log too, whose lines have times of their own
    let tomorrow = run(&["audit", "--since", "2999-01-01"]);
    assert!(!tomorrow.contains("Not read"), "{tomorrow}");
    let past = run(&["audit", "--since", "2020-01-01"]);
    assert!(past.contains("Not read: 3 Codex logs"), "{past}");
    fs::remove_dir_all(&home).unwrap();
}

/// A chat without the times of its commands, as FreePaw saved it before.
#[test]
fn audit_counts_a_freepaw_chat_by_when_it_was_last_used() {
    let home = temp_dir("audit_freepaw_time");
    let chat = home.join(".freepaw/sessions/one.json");
    put_bytes(&chat, freepaw_chat(&[], &["trm git diff"]).as_bytes());
    let adopted = |since: &str| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .args(["audit", "--json", "--since", since])
            .output()
            .unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("\"adopted\":1")
    };
    assert!(adopted("1h") && adopted("all") && !adopted("2020-01-01"));
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    let file = fs::File::options().write(true).open(&chat).unwrap();
    file.set_modified(old).unwrap();
    assert!(!adopted("1h") && adopted("24h"));
    let _ = fs::remove_dir_all(&home);
}

/// A row of a Codex session with this item.
/// The commands ran in other folders, so what holds where the audit runs says nothing.
#[test]
fn audit_reports_the_same_from_every_folder() {
    let dir = temp_dir("audit_any_folder");
    fs::create_dir_all(dir.join("p")).unwrap();
    put_bytes(
        &dir.join("p/.cargo/config.toml"),
        b"[env]\nRUST_TEST_NOCAPTURE = \"1\"\n",
    );
    let rows = claude_call("a", 5, "cargo test", "")
        + &claude_call("b", 6, "trm cargo test", "")
        // Made by the hook, going by its event
        + &claude_call("c", 500, "cargo test -p x", "");
    put_bytes(&dir.join("t/p/s.jsonl"), rows.as_bytes());
    let log = dir.join("events.jsonl");
    let events = logged("s", 7, "cargo", "cargo:test") + &logged("s", 501, "cargo", "cargo:test");
    fs::write(&log, events).unwrap();
    for (folder, print) in [("t", None), ("p", None), ("t", Some("1"))] {
        let mut command = telemetry_command(&log);
        command
            .env(
                "TRM_AUDIT_DIR",
                format!("claude:{}", dir.join("t").display()),
            )
            .env_remove("RUST_TEST_NOCAPTURE")
            .envs(print.map(|value| ("RUST_TEST_NOCAPTURE", value)))
            .current_dir(dir.join(folder));
        let json = audit_of(&mut command, &[]);
        has(&json, &["\"adopted\":2,\"bypasses\":1", "\"exact\":0"]);
    }
    let _ = fs::remove_dir_all(&dir);
}

fn codex_row(item: &str) -> String {
    format!(
        "{{\"timestamp\":\"2026-12-20T10:00:00Z\",\"type\":\"response_item\",\"payload\":{item}}}\n"
    )
}

#[test]
fn audit_reads_every_form_of_a_codex_shell_call() {
    let call = |name: &str, args: &str| {
        let args = json_quote(args);
        codex_row(&format!(
            r#"{{"type":"function_call","name":"{name}","arguments":{args},"call_id":"c"}}"#
        ))
    };
    let old = call(
        "shell",
        r#"{"command":["bash","-lc","git diff"],"workdir":"/x"}"#,
    );
    for (name, row) in [
        ("audit_codex_shell", old.clone()),
        // Before sessions wrapped each item
        (
            "audit_codex_bare",
            r#"{"type":"function_call","name":"shell","arguments":"{\"command\":[\"git\",\"diff\"]}","call_id":"c"}"#.to_string(),
        ),
        ("audit_codex_text", call("shell_command", r#"{"command":"git diff"}"#)),
        ("audit_codex_exec", call("exec_command", r#"{"cmd":"git diff"}"#)),
        (
            "audit_codex_local",
            codex_row(r#"{"type":"local_shell_call","call_id":"c","action":{"type":"exec","command":["zsh","-lc","git diff"]}}"#),
        ),
        // A word with a blank in it stays one word
        ("audit_codex_words", call("shell", r#"{"command":["git","diff","a b; rg x"]}"#)),
    ] {
        let json = home_audit(name, &[(".codex/sessions/s.jsonl", row)], &[]);
        has(&json, &["\"git\":1", "\"total\":1"]);
    }
}

#[test]
fn audit_counts_the_calls_of_a_forked_codex_session_once() {
    let rows = codex_row(
        r#"{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git diff\"}","call_id":"c1"}"#,
    ) + &codex_row(r#"{"type":"function_call_output","call_id":"c1","output":"x"}"#);
    let later = rows.replace("10:00", "11:00").replace("c1", "c2");
    let files = [
        (".codex/sessions/a.jsonl", rows.clone()),
        (".codex/sessions/b.jsonl", rows + &later),
    ];
    let json = home_audit("audit_codex_fork", &files, &[]);
    has(&json, &["\"git\":2", "\"codex_output\":{\"calls\":2"]);
}

#[test]
fn audit_reads_the_command_key_of_a_script_as_javascript_does() {
    for (at, (script, counts)) in [
        (r#"tools.exec_command({"cmd":"git diff"})"#, ["\"git\":1", "\"total\":1"]),
        (r#"tools.exec_command({cmd : "git diff"})"#, ["\"git\":1", "\"total\":1"]),
        (
            "// cmd:\"git diff\"\ntools.exec_command({cmd:\"rg x\"})",
            ["\"rg\":1", "\"total\":1"],
        ),
        (
            "/* {cmd:\"git diff\"} */ text('{cmd:\"git diff\"}', `{cmd:'git diff'}`)",
            ["\"git\":0", "\"total\":0"],
        ),
        // Code inside a template, a quote in a pattern, and an address with `//`
        (
            r#"text(`${(await tools.exec_command({cmd:"rg x"})).output}`); s.split(/["'`]/); f({url:"http://a", 'cmd':'git diff'})"#,
            ["\"git\":1", "\"rg\":1"],
        ),
        // A pattern where a value is due, which a word or a condition says
        (
            "return /'/.test(x)||tools.exec_command({cmd:'rg a'})",
            ["\"rg\":1", "\"total\":1"],
        ),
        (
            r#"if(a)/"/.test(b);tools.exec_command({cmd:"rg a"})"#,
            ["\"rg\":1", "\"total\":1"],
        ),
    ]
    .iter()
    .enumerate()
    {
        let input = json_quote(script);
        let row = codex_row(&format!(
            r#"{{"type":"custom_tool_call","name":"exec","call_id":"c","input":{input}}}"#
        ));
        let name = format!("audit_js_{at}");
        let json = home_audit(&name, &[(".codex/sessions/s.jsonl", row)], &[]);
        has(&json, counts);
    }
}

#[test]
fn audit_counts_a_subagents_command_once_with_its_progress_row() {
    let row = claude_call("toolu_1", 0, "git diff", "");
    let progress = format!(
        "{{\"type\":\"progress\",\"sessionId\":\"sess\",\"timestamp\":\"2026-12-20T10:00:00.000Z\",\"data\":{{\"type\":\"agent_progress\",\"message\":{}}}}}\n",
        row.trim_end()
    );
    let files = [
        (".claude/projects/p/sess/subagents/agent-1.jsonl", row),
        (".claude/projects/p/sess.jsonl", progress),
    ];
    let json = home_audit("audit_progress", &files, &[]);
    has(&json, &["\"git\":1", "\"bypasses\":1"]);
}

#[test]
fn audit_reads_a_command_antigravity_encoded_twice() {
    let transcript = ".gemini/antigravity-cli/brain/b/.system_generated/logs/transcript.jsonl";
    let once = json_quote("cd /x\ngit diff -- \"a b\"");
    for (name, line) in [
        ("audit_agy_once", once.clone()),
        ("audit_agy_twice", json_quote(&once)),
        ("audit_agy_quoted", json_quote("\"git diff\"")),
        // These quotes are the command's own
        ("audit_agy_own", json_quote("\"git\" diff -- \"a b\"")),
    ] {
        let row = format!(
            "{{\"created_at\":\"2026-12-20T10:00:00Z\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":{line}}}}}]}}\n"
        );
        let json = home_audit(name, &[(transcript, row)], &[]);
        has(&json, &["\"git\":1", "\"bypasses\":1"]);
    }
}

#[test]
fn audit_keeps_quotes_inside_a_quoted_substitution_apart() {
    for (name, command, counts) in [
        (
            "audit_nested_a",
            r#"echo "$(echo "x; rg decoy")""#,
            ["\"rg\":0", "\"total\":0"],
        ),
        (
            "audit_nested_b",
            r#"rg foo "$(echo "a|b")""#,
            ["\"rg\":1", "\"piped\":{\"total\":0"],
        ),
        (
            "audit_nested_c",
            r#"echo "$(date "+(%H")" ; cargo test"#,
            ["\"cargo\":1", "\"total\":1"],
        ),
        // The word `case` as an argument
        (
            "audit_nested_d",
            r#"out="$(rg -n case src)"; git diff"#,
            ["\"git\":1", "\"total\":1"],
        ),
        (
            "audit_nested_e",
            r#"rg "$(echo case)" ; cargo test"#,
            ["\"rg\":1", "\"cargo\":1"],
        ),
    ] {
        has(&commands_audit(name, &[command]), &counts);
    }
}

#[test]
fn audit_reads_the_folders_that_codex_and_claude_are_told_to_use() {
    let dir = temp_dir("audit_moved_homes");
    let codex = codex_row(
        r#"{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git diff\"}","call_id":"c"}"#,
    );
    put_bytes(&dir.join("cx/sessions/s.jsonl"), codex.as_bytes());
    let claude = claude_call("a", 0, "rg foo", "");
    put_bytes(&dir.join("cc/projects/p/s.jsonl"), claude.as_bytes());
    let audit = |codex: &str, claude: &str| {
        audit_of(
            trm_command()
                .env("TRM_HOME", &dir)
                .env("CODEX_HOME", codex)
                .env("CLAUDE_CONFIG_DIR", claude),
            &[],
        )
    };
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    has(&audit(&at("cx"), &at("cc")), &["\"git\":1", "\"rg\":1"]);
    // Empty is not set
    has(&audit("", ""), &["\"files_scanned\":0"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audits_read_past_bytes_that_are_not_utf8() {
    let home = temp_dir("audit_not_utf8");
    let call = codex_row(
        r#"{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git diff caf~\"}","call_id":"c"}"#,
    );
    let rows: Vec<u8> = ("{\"a\":\"~\"}\n".to_string() + &call)
        .bytes()
        .map(|b| if b == b'~' { 0xff } else { b })
        .collect();
    put_bytes(&home.join(".codex/sessions/a.jsonl"), &rows);
    let audit = audit_of(trm_command().env("TRM_HOME", &home), &[]);
    has(&audit, &["\"git\":1"]);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn audit_refuses_an_agent_it_does_not_know() {
    let run = |args: &[&str]| {
        let out = trm_command().arg("audit").args(args).output().unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    for agent in ["cluade", "opencode", "cursor", "repo", ""] {
        let (ok, error) = run(&["--agent", agent]);
        assert!(!ok, "{agent}");
        assert!(
            error.contains("codex, claude, agy, copilot, pi, freepaw"),
            "{error}"
        );
    }
    // It has no rules or skills that `--context` could measure
    assert!(!run(&["--context", "--agent", "freepaw"]).0);
    for args in [
        &["--agent=Antigravity"][..],
        &["--agent", "pi"],
        &["--agent", "freepaw"],
        &["--agent", "cursor", "--context"],
        &["--context", "--agent", "repo"],
    ] {
        assert_eq!(run(args), (true, String::new()), "{args:?}");
    }
}

#[test]
fn audit_reads_a_long_command_in_linear_time() {
    for (name, command, count) in [
        ("audit_long_a", "git diff;".repeat(20_000), "\"git\":20000"),
        (
            "audit_long_b",
            "rg x |\n".repeat(20_000),
            "\"piped\":{\"total\":1",
        ),
        (
            "audit_long_c",
            "RUSTFLAGS=\"a b\" cargo test && ".repeat(8_000),
            "\"cargo\":8000",
        ),
    ] {
        let start = std::time::Instant::now();
        has(&commands_audit(name, &[&command]), &[count]);
        assert!(start.elapsed().as_secs() < 10, "{name}");
    }
}

#[test]
fn stats_and_audit_share_an_inclusive_rollout_cutoff() {
    let dir = temp_dir("rollout_cutoff");
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();
    let mut transcript = String::new();
    for (timestamp, name) in [
        ("", "undated"),
        (r#""timestamp":"2026-02-27T23:59:59Z","#, "before"),
        (r#""timestamp":"2026-02-28T02:00:00+02:00","#, "at"),
        (r#""timestamp":"2026-02-28T00:00:01Z","#, "after"),
        (r#""timestamp":"invalid","#, "invalid"),
    ] {
        transcript.push_str(&format!(
            r#"{{{timestamp}"message":{{"content":[{{"type":"tool_use","name":"Bash","input":{{"command":"ls -l {name}.txt"}}}}]}}}}"#
        ));
        transcript.push('\n');
    }
    fs::write(audit_dir.join("session.jsonl"), transcript).unwrap();

    let cutoff = 1_772_236_800_u64;
    let log = dir.join("events.jsonl");
    let events: String = [cutoff - 1, cutoff, cutoff + 1]
        .iter()
        .map(|ts| format!(
            r#"{{"ts":{ts},"cmd":"read","path":"file.txt","lang":"text","req_mode":"auto","eff_mode":"raw","total_lines":10,"raw_bytes":300,"out_bytes":200,"raw_tokens":75,"out_tokens":50}}"#
        ) + "\n")
        .collect();
    fs::write(&log, events).unwrap();

    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_AUDIT_DIR", format!("claude:{}", audit_dir.display()))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    for args in [
        &["stats", "--json", "--since=2026-02-28"][..],
        &["stats", "--json", "-s", "2026-02-28T00:00:00Z"][..],
    ] {
        let stats = run(args);
        assert!(stats.contains(r#""events":2"#), "{stats}");
    }
    let stats = run(&["stats", "--json"]);
    assert!(stats.contains(r#""events":3"#), "{stats}");

    let audit = run(&["audit", "--since=2026-02-28", "--json"]);
    assert!(
        audit.contains(&format!(r#""since_cutoff_unix_secs":{cutoff}"#)),
        "{audit}"
    );
    assert!(audit.contains(r#""bypasses":2"#), "{audit}");

    let listed = run(&["audit", "-b", "-s", "2026-02-28T00:00:00Z"]);
    for name in ["at", "after"] {
        assert!(listed.contains(&format!("ls -l {name}.txt")), "{listed}");
    }
    for name in ["before", "undated", "invalid"] {
        assert!(!listed.contains(&format!("ls -l {name}.txt")), "{listed}");
    }

    let all = run(&["audit", "-s", "all", "--json"]);
    assert!(all.contains(r#""bypasses":5"#), "{all}");
    assert!(all.contains(r#""since_cutoff_unix_secs":null"#), "{all}");
    let relative = run(&["audit", "-s", "36500d", "--json"]);
    assert!(relative.contains(r#""bypasses":5"#), "{relative}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_json_holds_the_models_and_bypasses_asked_for() {
    let dir = temp_dir("audit_json_more");
    let script = format!("rg 'x{}' src", "é".repeat(900));
    let mut rows = claude_call("old", 1, "rg \"first\\n\" src", "");
    for i in 2..23 {
        rows += &claude_call(&format!("c{i}"), i, &format!("git diff a{i}"), "");
    }
    rows += &claude_call("t", 30, "trm git diff", "");
    rows += &claude_call("s", 40, &script, "");
    fs::write(dir.join("s.jsonl"), rows).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_AUDIT_DIR", format!("claude:{}", dir.display()))
            .args(["audit", "--since", "all", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let plain = run(&[]);
    assert!(!plain.contains("by_model") && !plain.contains("recent_bypasses"));
    let full = run(&["-m", "-b"]);
    assert!(
        full.starts_with(plain.trim_end().trim_end_matches('}')),
        "{full}"
    );
    let model = "\"by_model\":{\"claude/unknown\":{\"adopted\":1,\"bypasses\":23,\"total\":24,\"adoption_pct\":4.2}}";
    assert!(full.contains(model), "{full}");
    // The latest first, a long one cut with a mark, and the number of those left out
    let (_, list) = full.split_once("\"recent_bypasses\":[").unwrap();
    let first = format!(
        "{{\"ts\":{},\"agent\":\"claude\",\"model\":\"unknown\",\"kind\":\"rg\",\"command\":\"rg 'xéé",
        START + 40
    );
    assert!(list.starts_with(&first), "{list}");
    assert!(list.contains("é…\"}"), "{list}");
    assert_eq!(list.matches("\"command\"").count(), 20);
    assert!(
        list.trim_end().ends_with("],\"older_bypasses\":3}"),
        "{list}"
    );
    fs::remove_dir_all(dir).unwrap();
}
