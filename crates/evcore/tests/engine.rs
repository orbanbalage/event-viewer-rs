use evcore::engine::{Engine, Notice, PAGE_LEN};
use evcore::fake::{FakeBackend, fake_row};
use evcore::model::Level;
use evcore::{Backend, Column, ExportFormat, Filter, LogId, Sort, ViewFilter, ViewSpec};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn engine(backend: FakeBackend) -> (Engine, Receiver<Notice>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let backends: Vec<Arc<dyn Backend>> = vec![Arc::new(backend)];
    let e = Engine::new(backends, move |n| {
        let _ = tx.lock().unwrap().send(n);
    });
    (e, rx)
}

fn wait_for(rx: &Receiver<Notice>, mut pred: impl FnMut(&Notice) -> bool) -> Notice {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let n = rx.recv_timeout(left).expect("notice before timeout");
        if pred(&n) {
            return n;
        }
    }
}

#[test]
fn open_reports_count_and_first_page() {
    let (e, rx) = engine(FakeBackend::new(1_000_000));
    let g = e.open(LogId::Channel("Application".into()));
    let n = wait_for(&rx, |n| matches!(n, Notice::Opened { .. }));
    assert!(
        matches!(n, Notice::Opened { generation, count: Some(1_000_000), .. } if generation == g)
    );
    wait_for(&rx, |n| matches!(n, Notice::PageReady { first: 0, .. }));
    assert_eq!(e.with_row(5, |r| r.clone()), Some(fake_row(5)));
}

#[test]
fn opening_a_huge_log_reads_only_what_is_asked() {
    let backend = FakeBackend::new(10_000_000);
    let pages = backend.pages_read.clone();
    let (e, rx) = engine(backend);
    e.open(LogId::Channel("Big".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    // Jump to the middle, like dragging the scroll bar.
    let mid = 5_000_000;
    assert!(
        e.with_row(mid, |_| ()).is_none(),
        "miss returns immediately"
    );
    wait_for(
        &rx,
        |n| matches!(n, Notice::PageReady { first, .. } if *first == mid / PAGE_LEN as u64 * PAGE_LEN as u64),
    );
    assert!(e.with_row(mid, |_| ()).is_some());
    assert!(
        pages.load(Ordering::SeqCst) <= 3,
        "read {} pages",
        pages.load(Ordering::SeqCst)
    );
}

#[test]
fn row_lookup_never_blocks_on_slow_backend() {
    let mut backend = FakeBackend::new(100_000);
    backend.page_delay = Duration::from_millis(300);
    let (e, _rx) = engine(backend);
    e.open(LogId::Channel("Slow".into()));
    let t = Instant::now();
    for i in 0..1000 {
        let _ = e.with_row(i * 50, |_| ());
        let _ = e.formatted(i);
    }
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "UI calls took {:?}",
        t.elapsed()
    );
}

#[test]
fn stale_generations_are_ignored() {
    let mut backend = FakeBackend::new(10_000);
    backend.page_delay = Duration::from_millis(50);
    let (e, rx) = engine(backend);
    let g1 = e.open(LogId::Channel("One".into()));
    let g2 = e.open(LogId::Channel("Two".into()));
    assert!(g2 > g1);
    let n = wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    assert!(matches!(n, Notice::PageReady { generation, .. } if generation == g2));
}

#[test]
fn streamed_logs_grow_until_complete() {
    let mut backend = FakeBackend::new(1000);
    backend.counted = false;
    let (e, rx) = engine(backend);
    e.open(LogId::Channel("Analytic".into()));
    wait_for(&rx, |n| {
        matches!(n, Notice::CountChanged { complete: true, .. })
    });
    assert_eq!(e.count(), (1000, true));
}

#[test]
fn formatting_happens_after_row_is_loaded() {
    let (e, rx) = engine(FakeBackend::new(500));
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    assert!(e.formatted(3).is_none());
    wait_for(&rx, |n| matches!(n, Notice::Formatted { index: 3, .. }));
    assert_eq!(
        e.formatted(3).unwrap().message,
        format!("Event {}", fake_row(3).event_id)
    );
}

#[test]
fn access_denied_is_reported() {
    let (e, rx) = engine(FakeBackend::new(10));
    e.open(LogId::Channel("Denied".into()));
    let n = wait_for(&rx, |n| matches!(n, Notice::OpenFailed { .. }));
    assert!(matches!(n, Notice::OpenFailed { error, .. } if error.is_access_denied()));
}

#[test]
fn details_arrive() {
    let (e, rx) = engine(FakeBackend::new(10));
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    e.request_details(2);
    let n = wait_for(&rx, |n| matches!(n, Notice::Details { .. }));
    assert!(
        matches!(n, Notice::Details { index: 2, xml: Ok(x), .. } if x.contains("EventRecordID"))
    );
}

#[test]
fn no_new_events_notice_when_count_is_unchanged() {
    let (e, rx) = engine(FakeBackend::new(100));
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    e.check_for_new_events();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        rx.try_iter()
            .all(|n| !matches!(n, Notice::NewEvents { .. }))
    );
}

fn wait_index(rx: &Receiver<Notice>) {
    wait_for(rx, |n| matches!(n, Notice::IndexReady { .. }));
}

fn view_ready(rx: &Receiver<Notice>) -> u64 {
    match wait_for(rx, |n| {
        matches!(n, Notice::ViewReady { pending: false, .. })
    }) {
        Notice::ViewReady { len, .. } => len,
        _ => unreachable!(),
    }
}

#[test]
fn index_fills_behind_the_first_page() {
    let (e, rx) = engine(FakeBackend::new(50_000));
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { first: 0, .. }));
    let n = wait_for(&rx, |n| matches!(n, Notice::IndexReady { .. }));
    assert!(matches!(
        n,
        Notice::IndexReady {
            len: 50_000,
            capped: false,
            ..
        }
    ));
    assert_eq!(e.index_status(), (50_000, true));
    // Rows far from the first page come from the index without reading pages.
    assert_eq!(e.with_row(40_000, |r| r.clone()), Some(fake_row(40_000)));
}

#[test]
fn filter_by_level_and_id_runs_on_the_index() {
    let (e, rx) = engine(FakeBackend::new(10_000));
    e.open(LogId::Channel("Application".into()));
    wait_index(&rx);
    let filter = Filter {
        levels: vec![Level::Error],
        event_ids: "1-100".into(),
        ..Default::default()
    };
    e.set_view(ViewSpec {
        filter: ViewFilter::Fields(filter),
        ..Default::default()
    });
    let len = view_ready(&rx);
    let want: Vec<u64> = (0..10_000)
        .filter(|&i| {
            let r = fake_row(i);
            r.level == Level::Error && (1..=100).contains(&r.event_id)
        })
        .collect();
    assert_eq!(len, want.len() as u64);
    assert_eq!(e.rows(), len);
    let got: Vec<u64> = (0..len).map(|r| e.position(r).unwrap()).collect();
    assert_eq!(got, want);
}

#[test]
fn filter_set_before_the_index_waits_for_it() {
    let mut backend = FakeBackend::new(20_000);
    backend.page_delay = Duration::from_millis(5);
    let (e, rx) = engine(backend);
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::Opened { .. }));
    e.set_view(ViewSpec {
        filter: ViewFilter::Fields(Filter {
            event_ids: "7".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let n = wait_for(&rx, |n| matches!(n, Notice::ViewReady { .. }));
    assert!(matches!(
        n,
        Notice::ViewReady {
            pending: true,
            len: 0,
            ..
        }
    ));
    let len = view_ready(&rx);
    assert_eq!(
        len,
        (0..20_000).filter(|&i| fake_row(i).event_id == 7).count() as u64
    );
}

#[test]
fn xml_query_filter_maps_records_to_rows() {
    let (e, rx) = engine(FakeBackend::new(30_000));
    e.open(LogId::Channel("Application".into()));
    wait_index(&rx);
    e.set_view(ViewSpec {
        filter: ViewFilter::Query("*[System[(EventID=42)]]".into()),
        ..Default::default()
    });
    let len = view_ready(&rx);
    let want: Vec<u64> = (0..30_000)
        .filter(|&i| fake_row(i).event_id == 42)
        .collect();
    assert_eq!(len, want.len() as u64);
    assert_eq!(e.position(1), Some(want[1]));
}

#[test]
fn sort_by_any_column_and_back() {
    let (e, rx) = engine(FakeBackend::new(5_000));
    e.open(LogId::Channel("Application".into()));
    wait_index(&rx);
    e.set_view(ViewSpec {
        sort: Sort {
            column: Column::EventId,
            ascending: true,
        },
        ..Default::default()
    });
    assert_eq!(view_ready(&rx), 5_000);
    let ids: Vec<u32> = (0..5_000)
        .map(|r| e.with_row(e.position(r).unwrap(), |x| x.event_id).unwrap())
        .collect();
    assert!(ids.windows(2).all(|w| w[0] <= w[1]));
    // Task Category needs names from the formatter.
    e.set_view(ViewSpec {
        sort: Sort {
            column: Column::TaskCategory,
            ascending: false,
        },
        ..Default::default()
    });
    view_ready(&rx);
    let first = e.with_row(e.position(0).unwrap(), |x| x.task).unwrap();
    assert_eq!(first, 2, "\"Task 2\" sorts last, so first when descending");
    // Date, oldest first, needs no index.
    e.set_view(ViewSpec {
        sort: Sort {
            column: Column::DateTime,
            ascending: true,
        },
        ..Default::default()
    });
    view_ready(&rx);
    assert_eq!(e.position(0), Some(4_999));
}

#[test]
fn streamed_logs_are_served_from_the_index_and_sorted_by_date() {
    let mut backend = FakeBackend::new(3_000);
    backend.counted = false;
    let (e, rx) = engine(backend);
    e.open(LogId::Query {
        name: "View".into(),
        xml: "<QueryList/>".into(),
    });
    wait_for(&rx, |n| {
        matches!(n, Notice::CountChanged { complete: true, .. })
    });
    assert_eq!(view_ready(&rx), 3_000);
    assert_eq!(e.count(), (3_000, true));
    // fake rows get older with position, so newest first is position order.
    assert_eq!(e.position(0), Some(0));
    assert_eq!(
        e.with_row(2_999, |r| r.time_created),
        Some(fake_row(2_999).time_created)
    );
}

#[test]
fn find_searches_descriptions_and_wraps() {
    let (e, rx) = engine(FakeBackend::new(2_000));
    e.open(LogId::Channel("Application".into()));
    wait_index(&rx);
    // Fake messages are "Event <id>"; ids are position % 9000.
    e.find("event 1500", None, true);
    let n = wait_for(&rx, |n| matches!(n, Notice::Found { .. }));
    assert!(
        matches!(
            n,
            Notice::Found {
                row: Some(1500),
                wrapped: false,
                field: "Description",
                ..
            }
        ),
        "{n:?}"
    );
    e.find("event 1500", Some(1600), true);
    let n = wait_for(&rx, |n| matches!(n, Notice::Found { .. }));
    assert!(
        matches!(
            n,
            Notice::Found {
                row: Some(1500),
                wrapped: true,
                ..
            }
        ),
        "{n:?}"
    );
    e.find("no such text", Some(5), false);
    let n = wait_for(&rx, |n| matches!(n, Notice::Found { .. }));
    assert!(matches!(n, Notice::Found { row: None, .. }));
}

#[test]
fn copy_builds_text_and_xml() {
    let (e, rx) = engine(FakeBackend::new(10));
    e.open(LogId::Channel("Application".into()));
    wait_for(&rx, |n| matches!(n, Notice::PageReady { .. }));
    e.copy(3, false);
    let n = wait_for(&rx, |n| matches!(n, Notice::Copied { .. }));
    let Notice::Copied { text: Ok(t), .. } = n else {
        panic!("{n:?}")
    };
    assert!(
        t.starts_with("Log Name:      Application\r\nSource:        Provider3"),
        "{t}"
    );
    assert!(t.contains("Description:\r\nEvent 3\r\nEvent Xml:"), "{t}");
    e.copy(3, true);
    let n = wait_for(&rx, |n| matches!(n, Notice::Copied { .. }));
    assert!(matches!(n, Notice::Copied { text: Ok(x), .. } if x.contains("<EventRecordID>")));
}

#[test]
fn saves_filtered_events_as_csv_and_evtx_query() {
    let (e, rx) = engine(FakeBackend::new(1_000));
    e.open(LogId::Channel("Application".into()));
    wait_index(&rx);
    e.set_view(ViewSpec {
        filter: ViewFilter::Fields(Filter {
            event_ids: "5".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    view_ready(&rx);
    let dir = std::env::temp_dir().join(format!("evcore-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("out.csv").to_string_lossy().to_string();
    e.export(csv.clone(), ExportFormat::Csv, true);
    let n = wait_for(&rx, |n| matches!(n, Notice::ExportDone { .. }));
    assert!(matches!(n, Notice::ExportDone { result: Ok(_) }), "{n:?}");
    let text = std::fs::read_to_string(&csv).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "header + one event: {text}");
    assert!(
        lines[1].starts_with("Information,") || lines[1].contains(",Provider5,5,Task 2,Event 5"),
        "{text}"
    );
    let evtx = dir.join("out.evtx").to_string_lossy().to_string();
    e.export(evtx.clone(), ExportFormat::Evtx, true);
    wait_for(&rx, |n| matches!(n, Notice::ExportDone { .. }));
    let query = std::fs::read_to_string(&evtx).unwrap();
    assert!(
        query.contains("<Select Path=\"Application\">*[System[(EventID=5)]]</Select>"),
        "{query}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn large_logs_are_indexed_in_parallel_and_in_order() {
    let (e, rx) = engine(FakeBackend::new(180_001));
    e.open(LogId::Channel("Big".into()));
    let n = wait_for(&rx, |n| matches!(n, Notice::IndexReady { .. }));
    assert!(
        matches!(n, Notice::IndexReady { len: 180_001, .. }),
        "{n:?}"
    );
    for i in [0u64, 1, 60_000, 60_001, 119_999, 120_000, 180_000] {
        assert_eq!(e.with_row(i, |r| r.clone()), Some(fake_row(i)), "row {i}");
    }
}

#[test]
fn xml_filter_narrows_a_custom_view() {
    let mut backend = FakeBackend::new(20_000);
    backend.counted = false;
    let (e, rx) = engine(backend);
    e.open(LogId::Query {
        name: "View".into(),
        xml: "<QueryList/>".into(),
    });
    wait_for(&rx, |n| {
        matches!(n, Notice::CountChanged { complete: true, .. })
    });
    assert_eq!(view_ready(&rx), 20_000);
    e.set_view(ViewSpec {
        filter: ViewFilter::Query("*[System[(EventID=43)]]".into()),
        ..Default::default()
    });
    // 43, 9043 and 18043. The other channel has events with the same record IDs, which must stay out.
    assert_eq!(view_ready(&rx), 3);
    let shown: Vec<u64> = (0..3).filter_map(|r| e.position(r)).collect();
    assert_eq!(shown, [43, 9_043, 18_043]);
    let target = std::env::temp_dir().join(format!("evcore-view-{}.evtx", std::process::id()));
    e.export(
        target.to_string_lossy().into(),
        evcore::engine::ExportFormat::Evtx,
        true,
    );
    let n = wait_for(&rx, |n| matches!(n, Notice::ExportDone { .. }));
    assert!(matches!(n, Notice::ExportDone { result: Err(_) }), "{n:?}");
    e.set_view(ViewSpec::default());
    assert_eq!(view_ready(&rx), 20_000);
}
