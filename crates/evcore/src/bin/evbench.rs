//! Benchmarks the readers on real logs and prints a Markdown table.
//!
//! ```text
//! evbench [LOG ...]        default: System Application
//! ```
//!
//! For each log and each reader that supports it, measures what the UI depends on:
//! opening (count only), the first screen, random jumps (dragging the scroll bar), scrolling, formatting
//! visible rows, and a full read of every event (roughly what a viewer that loads everything up front pays).

#[cfg(not(windows))]
fn main() {
    eprintln!("evbench runs on Windows only.");
}

#[cfg(windows)]
fn main() {
    bench::run();
}

#[cfg(windows)]
mod bench {
    use evcore::classic::ClassicBackend;
    use evcore::engine::{Engine, Notice};
    use evcore::modern::ModernBackend;
    use evcore::{Backend, LogId};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    const PAGE: u32 = 256;
    const JUMPS: usize = 30;
    const SCROLL_PAGES: u64 = 40;
    const FORMAT_ROWS: usize = 100;
    const FULL_READ_CAP: u64 = 2_000_000;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n.max(1)
        }
    }

    fn ms(d: Duration) -> String {
        format!("{:.1}", d.as_secs_f64() * 1000.0)
    }

    fn percentile(sorted: &[Duration], p: f64) -> Duration {
        if sorted.is_empty() {
            return Duration::ZERO;
        }
        sorted[((sorted.len() - 1) as f64 * p).round() as usize]
    }

    pub fn run() {
        let mut logs: Vec<String> = std::env::args().skip(1).collect();
        if logs.is_empty() {
            logs = vec!["System".into(), "Application".into()];
        }
        let readers: Vec<Arc<dyn Backend>> = vec![
            Arc::new(ModernBackend::new()),
            Arc::new(ClassicBackend::new()),
        ];

        println!(
            "| Log | Reader | Events | Open (ms) | First page (ms) | Jump p50 / p95 (ms) | Scroll (rows/s) | Format (ms/row) | Full read (s) | Full read (rows/s) | Index (s) | Index (MB) |"
        );
        println!("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
        let mut scaling = Vec::new();
        for log in &logs {
            let id = LogId::Channel(log.clone());
            for reader in &readers {
                if !reader.supports(&id) {
                    continue;
                }
                match measure(reader, &id) {
                    Ok(row) => {
                        println!("{row}");
                        scaling.push((log.clone(), reader.clone()));
                    }
                    Err(e) => println!(
                        "| {log} | {} | error: {e} | | | | | | | | | |",
                        reader.name()
                    ),
                }
            }
        }

        // How a full read scales with parallel readers (large logs only): shows whether the reader or the
        // event log service is the bottleneck.
        println!();
        println!("| Log | Reader | 1 reader (s) | 2 readers (s) | 3 readers (s) | 4 readers (s) |");
        println!("|---|---|---:|---:|---:|---:|");
        for (log, reader) in scaling {
            let id = LogId::Channel(log.clone());
            let mut cells = Vec::new();
            for n in 1..=4u64 {
                cells.push(match parallel_read(reader.as_ref(), &id, n) {
                    Ok(Some(d)) => format!("{:.2}", d.as_secs_f64()),
                    Ok(None) => break,
                    Err(e) => format!("error: {e}"),
                });
            }
            if !cells.is_empty() {
                println!("| {log} | {} | {} |", reader.name(), cells.join(" | "));
            }
        }
    }

    /// Reads the whole log with `n` readers, each over its own slice. `None` for small logs.
    fn parallel_read(
        reader: &dyn Backend,
        id: &LogId,
        n: u64,
    ) -> Result<Option<Duration>, evcore::Error> {
        let total = reader.open(id)?.count().unwrap_or(0).min(FULL_READ_CAP);
        if total < 50_000 {
            return Ok(None);
        }
        let span = total.div_ceil(n);
        let t = Instant::now();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..n)
                .map(|k| {
                    scope.spawn(move || -> Result<(), evcore::Error> {
                        let log = reader.open(id)?;
                        let (mut pos, end) = (k * span, ((k + 1) * span).min(total));
                        while pos < end {
                            let page = log.read_page(pos, (end - pos).min(1024) as u32)?;
                            if page.is_empty() {
                                break;
                            }
                            pos += page.len() as u64;
                        }
                        Ok(())
                    })
                })
                .collect();
            handles.into_iter().try_for_each(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(evcore::Error::new("panic")))
            })
        })?;
        Ok(Some(t.elapsed()))
    }

    fn engine_index(
        reader: Arc<dyn Backend>,
        id: &LogId,
    ) -> Result<(Duration, u64), evcore::Error> {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let engine = Engine::new(vec![reader], move |n| {
            let _ = tx.lock().unwrap().send(n);
        });
        let t = Instant::now();
        let generation = engine.open(id.clone());
        loop {
            match rx.recv_timeout(Duration::from_secs(600)) {
                Ok(Notice::IndexReady {
                    generation: g, len, ..
                }) if g == generation => {
                    return Ok((t.elapsed(), len));
                }
                Ok(Notice::IndexFailed {
                    generation: g,
                    error,
                }) if g == generation => return Err(error),
                Ok(Notice::OpenFailed {
                    generation: g,
                    error,
                }) if g == generation => return Err(error),
                Ok(_) => {}
                Err(_) => return Err(evcore::Error::new("index timed out")),
            }
        }
    }

    fn measure(reader: &Arc<dyn Backend>, id: &LogId) -> Result<String, evcore::Error> {
        let t = Instant::now();
        let log = reader.open(id)?;
        let open = t.elapsed();
        let count = log.count().unwrap_or(0);

        let t = Instant::now();
        let first = log.read_page(0, PAGE)?;
        let first_page = t.elapsed();

        // Random jumps, like dragging the scroll bar.
        let mut rng = Rng(0x5eed);
        let mut jumps = Vec::with_capacity(JUMPS);
        for _ in 0..JUMPS {
            let pos = rng.next(count.saturating_sub(PAGE as u64).max(1));
            let t = Instant::now();
            log.read_page(pos, PAGE)?;
            jumps.push(t.elapsed());
        }
        jumps.sort();

        // Scrolling: consecutive pages from a random start.
        let start = rng.next(count.saturating_sub(SCROLL_PAGES * PAGE as u64).max(1));
        let t = Instant::now();
        let mut rows = 0u64;
        for i in 0..SCROLL_PAGES {
            let page = log.read_page(start + i * PAGE as u64, PAGE)?;
            rows += page.len() as u64;
            if page.len() < PAGE as usize {
                break;
            }
        }
        let scroll_rate = rows as f64 / t.elapsed().as_secs_f64().max(1e-9);

        // Formatting what's on screen (cold caches first, as on first open).
        let n = first.len().min(FORMAT_ROWS);
        let t = Instant::now();
        for row in &first[..n] {
            log.format(row)?;
        }
        let format_per_row = if n > 0 {
            t.elapsed() / n as u32
        } else {
            Duration::ZERO
        };

        // Reading every event, capped.
        let total = count.min(FULL_READ_CAP);
        let t = Instant::now();
        let mut pos = 0u64;
        while pos < total {
            let page = log.read_page(pos, PAGE)?;
            if page.is_empty() {
                break;
            }
            pos += page.len() as u64;
        }
        let full = t.elapsed();
        let full_rate = pos as f64 / full.as_secs_f64().max(1e-9);

        // The background index as the engine builds it: from opening the log to IndexReady,
        // including the short delay that keeps the first page fast and the parallel readers.
        let (index_time, index_len) = engine_index(reader.clone(), id)?;
        let index_mb =
            (index_len as usize * std::mem::size_of::<evcore::index::Entry>()) as f64 / 1e6;

        Ok(format!(
            "| {} | {} | {} | {} | {} | {} / {} | {:.0} | {:.2} | {:.2} | {:.0} | {:.2} | {:.1} |",
            id,
            reader.name(),
            count,
            ms(open),
            ms(first_page),
            ms(percentile(&jumps, 0.5)),
            ms(percentile(&jumps, 0.95)),
            scroll_rate,
            format_per_row.as_secs_f64() * 1000.0,
            full.as_secs_f64(),
            full_rate,
            index_time.as_secs_f64(),
            index_mb,
        ))
    }
}
