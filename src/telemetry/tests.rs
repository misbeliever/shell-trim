use std::env;
use std::fs;
use std::io::Write;

use crate::config::{Config, ConfigSnapshot};

use super::stats::*;
use super::store::*;

#[test]
fn provider_model_uses_the_recorded_agent_when_both_are_unknown() {
    for (agent, provider, model, expected) in [
        ("ghostty", "unknown", "unknown", "ghostty"),
        ("antigravity", "unknown", "unknown", "agy"),
        ("unknown", "unknown", "unknown", "unknown"),
        ("", "unknown", "unknown", "unknown"),
        ("agy", "google", "unknown", "google/unknown"),
        ("agy", "google", "gemini", "google/gemini"),
        ("agy", "unknown", "gemini", "gemini"),
    ] {
        let line = format!(
            r#"{{"ts":1,"cmd":"fs","path":"ls","agent":"{agent}","provider":"{provider}","model":"{model}","lang":"text","req_mode":"raw","eff_mode":"raw","raw_bytes":0,"out_bytes":0,"raw_tokens":0,"out_tokens":0}}"#
        );
        assert_eq!(parse_event(&line).unwrap().model_key(), expected);
    }
}

#[test]
fn unknown_slice_totals_serialize_as_null_and_skip_coverage() {
    let event = Event {
        ts: 1,
        cmd: "read".into(),
        agent: "codex".into(),
        session: None,
        provider: "unknown".into(),
        model: "unknown".into(),
        path: "large.log".into(),
        fp: None,
        lang: "text".into(),
        req_mode: "auto".into(),
        eff_mode: "raw".into(),
        range: Some("tail:5".into()),
        total_lines: 0,
        raw_bytes: 10,
        out_bytes: 10,
        raw_tokens: 2,
        out_tokens: 2,
        map_output_tokens: None,
        search_tuning: 0,
        config_profiles: None,
        location: None,
    };
    let json = serialize_event(&event);
    assert!(json.contains("\"total_lines\":null"));
    assert_eq!(parse_event(&json).unwrap().total_lines, 0);
    assert_eq!(range_coverage(Some("1-5"), 0), None);
    assert_eq!(range_coverage(Some("tail:5"), 10_000), None);
}

#[test]
fn the_size_limit_covers_every_log_copy_oldest_first() {
    let dir = env::temp_dir().join(format!("trm_log_prune_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let record = |ts: u64, path: &str| {
        format!(
            r#"{{"ts":{ts},"cmd":"rg","agent":"a","session":null,"provider":"p","model":"m","path":"{path}","fp":"ffff","lang":"search","req_mode":"auto","eff_mode":"raw","range":null,"total_lines":1,"raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}}"#
        )
    };
    let primary = dir.join("events.jsonl");
    let migrated = dir.join("events.migrated-1-1.jsonl");
    let ancient = dir.join("events.migrated-0-0.jsonl");
    fs::write(&primary, record(40, "rg") + "\n" + &record(20, "rg") + "\n").unwrap();
    fs::write(&migrated, record(30, "rg:secret-text") + "\n{\"torn").unwrap();
    fs::write(&ancient, record(10, "rg:secret-text") + "\n").unwrap();
    // Room for two records once pruned to four fifths
    let one = record(40, "rg").len() + 1;
    let paths = [primary.clone(), migrated.clone(), ancient.clone()];
    prune_logs(&paths, one * 3);

    let kept = fs::read_to_string(&primary).unwrap();
    assert!(
        kept.contains("\"ts\":40") && !kept.contains("\"ts\":20"),
        "{kept}"
    );
    let older = fs::read_to_string(&migrated).unwrap();
    assert!(older.contains("\"ts\":30"), "{older}");
    assert!(
        !older.contains("secret-text") && !older.contains("ffff"),
        "{older}"
    );
    assert!(!ancient.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn private_log_open_creates_and_repairs_permissions() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = env::temp_dir().join(format!("trm_log_privacy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let private_dir = dir.join("trm");
    fs::create_dir(&private_dir).unwrap();
    fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(prepare_private_dir(&private_dir));
    assert_eq!(fs::metadata(&private_dir).unwrap().mode() & 0o777, 0o700);

    let path = private_dir.join("events.jsonl");
    {
        let mut file = open_log(&path).unwrap();
        writeln!(file, "old event").unwrap();
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    {
        let mut file = open_log(&path).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        writeln!(file, "new event").unwrap();
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "old event\nnew event\n");
    assert_eq!(
        fs::metadata(&path).unwrap().uid(),
        crate::sys::effective_uid()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn private_log_open_rejects_symlink_without_touching_target() {
    let dir = env::temp_dir().join(format!("trm_log_symlink_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("target");
    let link = dir.join("events.jsonl");
    fs::write(&target, "keep me\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(open_log(&link).is_none());
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn new_fallback_log_rejects_symlink_without_touching_target() {
    let dir = env::temp_dir().join(format!("trm_fallback_symlink_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("target");
    let link = dir.join("events.jsonl");
    fs::write(&target, "keep me\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(!append_line(&link, "event"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn legacy_fallback_symlink_is_not_claimed() {
    let dir = env::temp_dir().join(format!("trm_legacy_symlink_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("target");
    let legacy = dir.join("legacy.jsonl");
    let claimed = dir.join("legacy.jsonl.claimed");
    fs::write(&target, "keep me\n").unwrap();
    std::os::unix::fs::symlink(&target, &legacy).unwrap();
    assert!(!claim_legacy_fallback(&legacy, &claimed));
    assert!(
        fs::symlink_metadata(&legacy)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!claimed.exists());
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn fallback_migration_is_one_atomic_permanent_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = env::temp_dir().join(format!("trm_atomic_migration_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("fallback.jsonl");
    fs::write(&source, "{\"event\":1}\n").unwrap();

    assert!(move_fallback(&source, &dir));
    assert!(!source.exists());
    let migrated = migrated_log_paths_in(&dir);
    assert_eq!(migrated.len(), 1);
    assert_eq!(fs::read_to_string(&migrated[0]).unwrap(), "{\"event\":1}\n");
    assert_eq!(
        fs::metadata(&migrated[0]).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn fallback_migration_leaves_symlink_source_and_target_untouched() {
    let dir = env::temp_dir().join(format!("trm_atomic_symlink_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("target.jsonl");
    let source = dir.join("fallback.jsonl");
    fs::write(&target, "keep\n").unwrap();
    std::os::unix::fs::symlink(&target, &source).unwrap();

    assert!(!move_fallback(&source, &dir));
    assert!(
        fs::symlink_metadata(&source)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
    assert!(migrated_log_paths_in(&dir).is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn log_override_does_not_discover_default_migrated_logs() {
    let dir = env::temp_dir().join(format!("trm_migrated_override_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("events.migrated-old.jsonl"), "default history\n").unwrap();

    assert!(migrated_log_paths_for(Some(&dir), false).is_empty());
    assert_eq!(migrated_log_paths_for(Some(&dir), true).len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn primary_lock_creates_fresh_private_home_before_locking() {
    use std::os::unix::fs::PermissionsExt;

    let home = env::temp_dir().join(format!("trm_fresh_home_{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let primary = home.join(".local/share/trm/events.jsonl");
    let _lock = primary_telemetry_lock_for(&primary, true, false).unwrap();
    assert_eq!(
        fs::metadata(primary.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let mut file = open_log(&primary).unwrap();
    writeln!(file, "first event").unwrap();
    assert_eq!(fs::read_to_string(&primary).unwrap(), "first event\n");
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn reset_reports_file_deletion_errors() {
    let dir = env::temp_dir().join(format!("trm_reset_error_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let primary = dir.join("events.jsonl");
    fs::create_dir(&primary).unwrap();

    assert!(reset_telemetry_files(&primary, None).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn per_language_token_estimation_scales_as_expected() {
    assert_eq!(estimate_tokens_for_lang(0, "json"), 0);
    assert_eq!(estimate_tokens_for_lang(0, "markdown"), 0);

    let bytes = 3_800;
    let json_tok = estimate_tokens_for_lang(bytes, "json");
    let rust_tok = estimate_tokens_for_lang(bytes, "rust");
    let md_tok = estimate_tokens_for_lang(bytes, "markdown");
    assert!(json_tok > rust_tok, "json={json_tok} rust={rust_tok}");
    assert!(rust_tok > md_tok, "rust={rust_tok} md={md_tok}");
    assert_eq!(rust_tok, 1_000);
}

#[test]
fn recommendations_flag_high_miss_rate_language_and_rg_block() {
    let mut events = Vec::new();
    for i in 0..5 {
        events.push(Event {
            fp: None,
            ts: 100 + i,
            cmd: "read".into(),
            agent: "codex".into(),
            session: None,
            provider: "openai".into(),
            model: "gpt-5".into(),
            path: format!("/tmp/f{i}.swift"),
            lang: "swift".into(),
            req_mode: "auto".into(),
            eff_mode: "outline".into(),
            range: None,
            total_lines: 400,
            raw_bytes: 8000,
            out_bytes: 800,
            raw_tokens: 2000,
            out_tokens: 200,
            map_output_tokens: None,
            search_tuning: 0,
            config_profiles: None,
            location: None,
        });
        events.push(Event {
            fp: None,
            ts: 200 + i,
            cmd: "rg".into(),
            agent: "codex".into(),
            session: None,
            provider: "openai".into(),
            model: "gpt-5".into(),
            path: format!("q{i}"),
            lang: "search".into(),
            req_mode: "auto".into(),
            eff_mode: "block".into(),
            range: None,
            total_lines: 20,
            raw_bytes: 1000,
            out_bytes: 300,
            raw_tokens: 250,
            out_tokens: 75,
            map_output_tokens: None,
            search_tuning: 0,
            config_profiles: None,
            location: None,
        });
    }
    let misses = vec![TrimMiss {
        session: None,
        ts: 101,
        cmd: "read".into(),
        path: "/tmp/f0.swift".into(),
        agent: "codex".into(),
        model_key: "openai/gpt-5".into(),
        first_requested_mode: "auto".into(),
        first_search_tuning: 0,
        first_config_profiles: None,
        first_mode: "outline".into(),
        followup_mode: "raw".into(),
        followup_range: None,
        total_lines: 400,
        delta_secs: 10,
        wasted_tokens: 200,
    }];
    let recommendations = collect_recommendations(
        &events,
        &StatsSnapshot {
            misses,
            ..StatsSnapshot::default()
        },
        &ConfigSnapshot::fixture(Config::default()),
        &Default::default(),
    );
    assert!(
        recommendations.actions.iter().any(|recommendation| {
            recommendation.title == "Inspect swift trim misses"
                && recommendation
                    .evidence
                    .contains("1 of 5 trimmed swift reads")
                && recommendation
                    .next_step
                    .as_deref()
                    .is_some_and(|step| step.contains("trm stats --by-lang --misses"))
        }),
        "got: {recommendations:?}"
    );
    assert!(
        recommendations
            .working_well
            .iter()
            .any(|item| item.title == "rg --block" && item.evidence.contains("5 expansions")),
        "got: {recommendations:?}"
    );
}

#[test]
fn outline_recommendation_uses_matched_reads_and_effective_threshold() {
    let config = ConfigSnapshot::fixture(Config {
        outline_lines: 220,
        outline_bytes: 1_024,
        ..Config::default()
    });
    let profiles = config.trial_profiles(["outline", "delta"]);
    let mut events = Vec::new();
    let mut misses = Vec::new();
    for (idx, total_lines) in [210, 230, 230, 230, 230].into_iter().enumerate() {
        let event = Event {
            ts: 100 + idx as u64,
            cmd: "read".into(),
            agent: "codex".into(),
            session: Some("session".into()),
            provider: "openai".into(),
            model: "gpt-5".into(),
            path: format!("/tmp/read-{idx}.yaml"),
            fp: None,
            lang: "yaml".into(),
            req_mode: "auto".into(),
            eff_mode: "outline".into(),
            range: None,
            total_lines,
            raw_bytes: 1_000,
            out_bytes: 500,
            raw_tokens: 250,
            out_tokens: 125,
            map_output_tokens: None,
            search_tuning: 0,
            config_profiles: profiles.clone(),
            location: None,
        };
        misses.push(TrimMiss {
            ts: event.ts,
            cmd: event.cmd.clone(),
            path: event.path.clone(),
            agent: event.agent.clone(),
            session: event.session.clone(),
            model_key: event.model_key(),
            first_requested_mode: "auto".into(),
            first_search_tuning: 0,
            first_config_profiles: profiles.clone(),
            first_mode: "outline".into(),
            followup_mode: "raw".into(),
            followup_range: None,
            total_lines,
            delta_secs: 1,
            wasted_tokens: event.out_tokens,
        });
        events.push(event);
    }
    let mut explicit = events[1].clone();
    explicit.ts = 200;
    explicit.path = "/tmp/explicit.yaml".into();
    explicit.req_mode = "outline".into();
    let mut byte_triggered = events[2].clone();
    byte_triggered.ts = 201;
    byte_triggered.path = "/tmp/bytes.yaml".into();
    byte_triggered.raw_bytes = 10_240;
    for event in [explicit, byte_triggered] {
        let mut miss = misses[1].clone();
        miss.ts = event.ts;
        miss.path = event.path.clone();
        misses.push(miss);
        events.push(event);
    }
    let snap = StatsSnapshot {
        misses,
        ..StatsSnapshot::default()
    };

    let report = collect_recommendations(&events, &snap, &config, &Default::default());
    let outline = report
        .actions
        .iter()
        .find(|item| item.title.contains("outline threshold"))
        .unwrap();
    assert_eq!(
        outline.title,
        "Review the outline threshold for 221–260 line files"
    );
    assert_eq!(
        outline.evidence,
        "4 of 4 outlined reads in this range were followed by a raw retry."
    );
    assert_eq!(
        outline.next_step.as_deref(),
        Some("Consider: outline_lines = 260")
    );

    let config = ConfigSnapshot::fixture(Config {
        outline_lines: 260,
        outline_bytes: 1_024,
        ..Config::default()
    });
    let report = collect_recommendations(&events, &snap, &config, &Default::default());
    assert!(
        !report
            .actions
            .iter()
            .any(|item| item.title.contains("outline threshold"))
    );
}

fn delta_fixture_event() -> Event {
    Event {
        ts: 100,
        cmd: "read".into(),
        agent: "codex".into(),
        session: Some("first".into()),
        provider: "unknown".into(),
        model: "unknown".into(),
        path: "src/main.rs".into(),
        fp: None,
        lang: "rust".into(),
        req_mode: "auto".into(),
        eff_mode: "raw".into(),
        range: None,
        total_lines: 20,
        raw_bytes: 1200,
        out_bytes: 1200,
        raw_tokens: 300,
        out_tokens: 300,
        map_output_tokens: None,
        search_tuning: 0,
        config_profiles: None,
        location: None,
    }
}

#[test]
fn delta_recommendation_requires_enough_stubs_and_raw_followups() {
    let config = ConfigSnapshot::fixture(Config {
        delta: true,
        ..Config::default()
    });
    let profiles = config.trial_profiles(["outline", "delta"]);
    for (delta_stubs, delta_raw_followups, expected) in [
        (4, 4, None),
        (5, 1, None),
        (5, 2, Some("2 of 5 delta stubs")),
        (10, 3, Some("3 of 10 delta stubs")),
    ] {
        let event = Event {
            eff_mode: "delta".into(),
            config_profiles: profiles.clone(),
            ..delta_fixture_event()
        };
        let events = vec![event; delta_stubs];
        let snap = StatsSnapshot {
            delta_retries: vec![(100, config.trial_profile("delta")); delta_raw_followups],
            ..StatsSnapshot::default()
        };
        let report = collect_recommendations(&events, &snap, &config, &Default::default());
        let hint = report
            .actions
            .iter()
            .find(|hint| hint.next_step.as_deref() == Some("Run: trm delta off"));
        assert_eq!(hint.is_some(), expected.is_some());
        if let Some(expected) = expected {
            assert!(hint.unwrap().evidence.contains(expected));
        }
    }
}

#[test]
fn recommends_delta_for_repeated_qualifying_activity() {
    let config = ConfigSnapshot::fixture(Config::default());
    let read = Event {
        config_profiles: config.trial_profiles(["outline", "delta"]),
        ..delta_fixture_event()
    };
    let mut repeats = vec![read.clone(); 6];
    repeats[0].req_mode = "raw".into();
    repeats[5].ts += crate::read_delta::TTL_SECS;
    let snap = StatsSnapshot::default();
    let recommends_delta = |events: &[Event], enabled| {
        let config = ConfigSnapshot::fixture(Config {
            delta: enabled,
            ..Config::default()
        });
        collect_recommendations(events, &snap, &config, &Default::default())
            .actions
            .iter()
            .any(|hint| {
                hint.next_step
                    .as_deref()
                    .is_some_and(|step| step.contains("trm delta on"))
            })
    };
    assert!(recommends_delta(&repeats, false));
    let delta = collect_recommendations(&repeats, &snap, &config, &Default::default())
        .actions
        .into_iter()
        .find(|hint| {
            hint.next_step
                .as_deref()
                .is_some_and(|step| step.contains("trm delta on"))
        })
        .unwrap();
    assert!(
        delta
            .evidence
            .contains("5 of 5 eligible automatic full reads repeated at the same size")
    );
    assert!(!recommends_delta(&repeats, true));
    assert!(!recommends_delta(&repeats[..5], false));
    repeats[5].ts += 1;
    assert!(!recommends_delta(&repeats, false));
    repeats[5].ts -= 1;
    repeats[2].path = "AGENTS.md".into();
    assert!(!recommends_delta(&repeats, false));
}
