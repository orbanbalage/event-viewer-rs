use evcore::engine::{Engine, Notice, PAGE_LEN};
use evcore::fake::{FakeBackend, fake_row};
use evcore::{Backend, LogId};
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
