//! The 1M-row benchmark from the design: how fast a client can page, inspect
//! and drill into a million-row table held by the kernel.
//!
//! cargo run --release -p nu-studio-kernel --example bench_1m

use nu_studio_kernel::{Client, KernelOptions, Session};
use nu_studio_protocol::{Display, HandleId, PathMember, Request, Response};
use nu_utils::time::Instant;
use std::time::Duration;

fn rss_mib() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib / 1024.0)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn median_ms(mut f: impl FnMut(), runs: usize) -> f64 {
    let mut times: Vec<f64> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            ms(t.elapsed())
        })
        .collect();
    times.sort_by(|a, b| a.total_cmp(b));
    times[runs / 2]
}

fn run(session: &Session, cell: &str, source: &str) -> (Display, Option<String>, f64) {
    let t = Instant::now();
    match session.call(Request::RunCell {
        cell: cell.into(),
        source: source.into(),
    }) {
        Response::CellDone(r) => {
            if let Display::Error { diagnostic } = &r.display {
                panic!("{cell} failed:\n{}", diagnostic.rendered);
            }
            (r.display, r.var, ms(t.elapsed()))
        }
        other => panic!("{cell}: {other:?}"),
    }
}

fn page(session: &Session, handle: HandleId, start: u64) {
    match session.call(Request::Rows {
        handle,
        start,
        count: 100,
    }) {
        Response::Rows(p) => assert_eq!(p.rows.len(), 100),
        other => panic!("rows: {other:?}"),
    }
}

fn main() {
    let rss0 = rss_mib();
    let t = Instant::now();
    let session = Session::spawn(KernelOptions::default()).expect("kernel starts");
    let startup = ms(t.elapsed());

    let mut rows = Vec::new();
    rows.push(("kernel start (with std library)".to_string(), startup));

    let (display, var, build) = run(
        &session,
        "build",
        "1..1_000_000 | each {|i| {i: $i, sq: ($i * $i), name: $'row ($i)'}}",
    );
    let Display::Table {
        handle,
        len: Some(1_000_000),
        ..
    } = display
    else {
        panic!("expected a 1M-row table, got {display:?}");
    };
    let var = var.expect("bound");
    rows.push(("run cell: build 1M records with `each`".into(), build));
    let rss1 = rss_mib();

    rows.push((
        "page 100 rows at the start".into(),
        median_ms(|| page(&session, handle, 0), 51),
    ));
    rows.push((
        "page 100 rows in the middle".into(),
        median_ms(|| page(&session, handle, 500_000), 51),
    ));
    rows.push((
        "page 100 rows at the end".into(),
        median_ms(|| page(&session, handle, 999_900), 51),
    ));
    rows.push((
        "schema".into(),
        median_ms(
            || {
                assert!(matches!(
                    session.call(Request::Schema { handle }),
                    Response::Schema(_)
                ));
            },
            51,
        ),
    ));
    rows.push((
        "follow one cell (row 777777, name)".into(),
        median_ms(
            || match session.call(Request::Follow {
                handle,
                path: vec![PathMember::Index(777_777), PathMember::Name("name".into())],
            }) {
                Response::Followed(_) => {}
                other => panic!("follow: {other:?}"),
            },
            51,
        ),
    ));
    let (_, _, filter) = run(
        &session,
        "filter",
        &format!("${var} | where i mod 1000 == 0 | length"),
    );
    rows.push((
        format!("run cell: `${var} | where i mod 1000 == 0 | length`"),
        filter,
    ));

    let (display, _, simple) = run(&session, "wrap", "1..1_000_000 | wrap i");
    assert!(matches!(
        display,
        Display::Table {
            len: Some(1_000_000),
            ..
        }
    ));
    rows.push(("run cell: `1..1_000_000 | wrap i`".into(), simple));

    println!("| step | ms |\n|---|---:|");
    for (name, v) in &rows {
        println!("| {name} | {v:.2} |");
    }
    if let (Some(a), Some(b)) = (rss0, rss1) {
        println!("\nResident memory: {a:.0} MiB at start, {b:.0} MiB holding the 1M-row table.");
    }
}
