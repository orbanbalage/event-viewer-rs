//! Runs against the real event logs. Windows only (CI runs these on windows-latest).
#![cfg(windows)]

use evcore::classic::ClassicBackend;
use evcore::modern::ModernBackend;
use evcore::{Backend, LogId};
use std::time::Instant;

fn check_backend(backend: &dyn Backend, log: &str) {
    let id = LogId::Channel(log.into());
    assert!(
        backend.supports(&id),
        "{} should support {log}",
        backend.name()
    );
    let t = Instant::now();
    let opened = backend.open(&id).expect("open");
    let count = opened.count().expect("count");
    let page = opened.read_page(0, 256).expect("first page");
    eprintln!(
        "{} {log}: {count} events, first page of {} in {:?}",
        backend.name(),
        page.len(),
        t.elapsed()
    );
    assert_eq!(page.len() as u64, count.min(256));
    if count == 0 {
        return;
    }
    // Newest first.
    if page.len() > 1 {
        assert!(page[0].time_created >= page[page.len() - 1].time_created);
    }
    // Random access to the oldest events.
    let last = opened.read_page(count - 1, 256).expect("last page");
    assert_eq!(last.len(), 1);
    let formatted = opened.format(&page[0]).expect("format");
    assert!(!formatted.message.is_empty());
    let xml = opened.details_xml(&page[0]).expect("xml");
    assert!(xml.contains("<Event"), "{xml}");
}

#[test]
fn modern_reads_system_log() {
    check_backend(&ModernBackend::new(), "System");
}

#[test]
fn modern_reads_application_log() {
    check_backend(&ModernBackend::new(), "Application");
}

#[test]
fn classic_reads_system_log() {
    check_backend(&ClassicBackend::new(), "System");
}

#[test]
fn modern_lists_logs() {
    let tree = ModernBackend::new().enumerate().expect("enumerate");
    let windows_logs = tree
        .children
        .iter()
        .find(|c| c.label == "Windows Logs")
        .expect("Windows Logs");
    assert!(windows_logs.children.iter().any(|c| c.label == "System"));
    let services = tree
        .children
        .iter()
        .find(|c| c.label == "Applications and Services Logs")
        .expect("services");
    assert!(!services.children.is_empty());
}

#[test]
fn modern_rows_carry_process_and_channel() {
    let log = ModernBackend::new()
        .open(&LogId::Channel("System".into()))
        .expect("open");
    let page = log.read_page(0, 50).expect("page");
    assert!(
        page.iter()
            .all(|r| r.channel.eq_ignore_ascii_case("System"))
    );
    assert!(page.iter().any(|r| r.process_id != 0));
    let f = log.format(&page[0]).expect("format");
    eprintln!("opcode={:?} keywords={:?}", f.opcode, f.keywords);
}

#[test]
fn xml_filter_finds_the_same_events_as_the_index() {
    let backend = ModernBackend::new();
    let log = backend
        .open(&LogId::Channel("System".into()))
        .expect("open");
    let mut ix = evcore::index::Index::default();
    let mut pos = 0;
    loop {
        let page = log.read_page(pos, 1024).expect("page");
        ix.push(&page);
        pos += page.len() as u64;
        if page.len() < 1024 {
            break;
        }
    }
    let id = ix.entries[0].event_id;
    let query = format!("*[System[(EventID={id})]]");
    let records = log.matching_records(&query).expect("query");
    let expected = ix.entries.iter().filter(|e| e.event_id == id).count();
    assert_eq!(records.len(), expected, "event {id}");
    assert_eq!(ix.mark(&records).iter().filter(|m| **m).count(), expected);
}

#[test]
fn saves_filtered_events_as_evtx_and_reopens_them() {
    let backend = ModernBackend::new();
    let log = backend
        .open(&LogId::Channel("System".into()))
        .expect("open");
    let first = log.read_page(0, 1).expect("page")[0].clone();
    let target = std::env::temp_dir().join(format!("evcore-{}.evtx", std::process::id()));
    let target = target.to_string_lossy().to_string();
    let query = format!("*[System[(EventID={})]]", first.event_id);
    log.export_evtx(Some(&query), &target).expect("export");
    let saved = backend
        .open(&LogId::File(target.clone()))
        .expect("open saved");
    let count = saved.count().expect("count");
    assert!(count >= 1);
    let page = saved.read_page(0, 256).expect("page");
    assert!(page.iter().all(|r| r.event_id == first.event_id));
    let _ = std::fs::remove_file(&target);
}

#[test]
fn custom_view_query_spans_logs_and_finds_events_again() {
    let backend = ModernBackend::new();
    let xml = evcore::filter::query_list(&["System".into(), "Application".into()], "*", None);
    let log = backend
        .open(&LogId::Query {
            name: "Test view".into(),
            xml,
        })
        .expect("open");
    assert!(!log.seekable());
    let page = log.read_page(0, 512).expect("page");
    assert!(!page.is_empty());
    let channels: std::collections::HashSet<_> = page.iter().map(|r| r.channel.clone()).collect();
    eprintln!("channels in first 512: {channels:?}");
    // Formatting re-finds the event by channel and record ID.
    let row = page.last().unwrap();
    let xml = log.details_xml(row).expect("details");
    assert!(
        xml.contains(&format!("<EventRecordID>{}</EventRecordID>", row.record_id)),
        "{xml}"
    );
}

#[test]
fn reads_log_properties() {
    let p = evcore::modern::log_properties("Application").expect("properties");
    eprintln!("{p:?}");
    assert!(
        p.file_path
            .to_ascii_lowercase()
            .ends_with("application.evtx")
    );
    assert!(p.max_size > 0);
    assert!(p.enabled);
    assert!(
        evcore::modern::admin_channels()
            .iter()
            .any(|c| c == "System")
    );
}

/// Several logs opened from one backend share its publisher metadata, and one open log is read by several workers.
#[test]
fn threads_read_and_format_the_same_events() {
    let backend = ModernBackend::new();
    let id = LogId::Channel("System".into());
    let first = backend.open(&id).expect("open");
    let rows = first.read_page(0, 64).expect("page");
    let expected: Vec<_> = rows
        .iter()
        .map(|r| first.format(r).expect("format"))
        .collect();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let own = backend.open(&id).expect("open");
                for (row, want) in rows.iter().zip(&expected) {
                    let got = own.format(row).expect("format");
                    assert_eq!(got.message, want.message);
                    assert_eq!(got.opcode, want.opcode);
                    assert_eq!(got.keywords, want.keywords);
                    let again = first.read_page(row.locator, 1).expect("row");
                    assert_eq!(again[0].record_id, row.record_id);
                }
            });
        }
    });
}

#[test]
fn xml_filter_on_a_custom_view_finds_the_same_events_as_the_index() {
    let paths = ["System".to_string(), "Application".to_string()];
    let log = ModernBackend::new()
        .open(&LogId::Query {
            name: "Test view".into(),
            xml: evcore::filter::query_list(&paths, "*[System[(Level=2 or Level=3)]]", None),
        })
        .expect("open");
    let mut ix = evcore::index::Index::default();
    let mut pos = 0;
    loop {
        let page = log.read_page(pos, 1024).expect("page");
        if page.is_empty() {
            break;
        }
        pos += page.len() as u64;
        ix.push(&page);
    }
    let Some(id) = ix.entries.first().map(|e| e.event_id) else {
        return;
    };
    let records = log
        .matching_records(&format!("*[System[(EventID={id})]]"))
        .expect("query");
    for (e, marked) in ix.entries.iter().zip(ix.mark(&records)) {
        assert_eq!(marked, e.event_id == id, "record {}", e.record_id);
    }
    assert!(log.matching_records("*[System[(EventID=").is_err());
}

#[test]
fn summary_counts_match_the_log() {
    let id = LogId::Channel("System".into());
    let now = evcore::engine::now_filetime();
    let channels = ["System".to_string(), "No-Such-Log".to_string()];
    let s = evcore::modern::summarize(&channels, now, &|| false)
        .expect("summary")
        .expect("not cancelled");
    assert_eq!(s.unreadable, ["No-Such-Log"]);
    let log = ModernBackend::new().open(&id).expect("open");
    let day = 24 * 3600 * 10_000_000u64;
    let mut week = 0;
    let mut pos = 0;
    loop {
        let page = log.read_page(pos, 1024).expect("page");
        pos += page.len() as u64;
        week += page
            .iter()
            .filter(|r| r.time_created <= now && now - r.time_created <= 7 * day)
            .count() as u64;
        if page.len() < 1024 {
            break;
        }
    }
    let counted: u64 = s.levels.iter().map(|l| l.counts.week).sum();
    // Events can arrive between the two reads.
    assert!(counted.abs_diff(week) <= 20, "{counted} vs {week}");
    let kinds: u64 = s
        .levels
        .iter()
        .flat_map(|l| &l.kinds)
        .map(|k| k.counts.week)
        .sum();
    assert_eq!(counted, kinds);
    assert!(
        evcore::modern::summarize(&channels, now, &|| true)
            .expect("summary")
            .is_none()
    );
}

/// Creates a real task, so it runs only on CI's throwaway machines.
#[test]
fn an_attached_task_runs_when_its_event_is_logged() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipped: creates a scheduled task");
        return;
    }
    let run = |exe: &str, args: &[&str]| {
        let out = std::process::Command::new(exe)
            .args(args)
            .output()
            .expect("run");
        assert!(out.status.success(), "{exe} {args:?}: {out:?}");
    };
    let proof = std::env::temp_dir().join(format!("evcore-task-{}.txt", std::process::id()));
    let name = format!("evcore test {}", std::process::id());
    let task = evcore::task::EventTask {
        name: name.clone(),
        description: "made by a test".into(),
        channel: "Application".into(),
        provider: "EvTaskTest".into(),
        event_id: 77,
        program: "cmd.exe".into(),
        arguments: format!("/c echo ran> \"{}\"", proof.display()),
        directory: String::new(),
    };
    let event = |id: &str| {
        run(
            "eventcreate.exe",
            &[
                "/l",
                "Application",
                "/t",
                "information",
                "/so",
                "EvTaskTest",
                "/id",
                id,
                "/d",
                "x",
            ],
        );
    };
    let appears = |seconds: u64| {
        let start = Instant::now();
        while start.elapsed().as_secs() < seconds {
            if proof.exists() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        false
    };
    evcore::task::create(&task).expect("create");
    let again = evcore::task::create(&task).expect_err("same name twice");
    event("78");
    let other = appears(5);
    event("77");
    let ran = appears(30);
    let path = format!("\\{}\\{name}", evcore::task::TASK_FOLDER);
    run("schtasks.exe", &["/delete", "/f", "/tn", &path]);
    let _ = std::fs::remove_file(&proof);
    assert!(again.message.contains("already a task"), "{again}");
    assert!(!other, "another event ID must not start the task");
    assert!(ran, "the task did not run");
}
