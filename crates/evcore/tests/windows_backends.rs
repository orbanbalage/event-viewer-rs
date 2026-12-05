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
