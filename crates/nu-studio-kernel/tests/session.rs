use nu_studio_kernel::{Client, KernelOptions, Session};
use nu_studio_protocol::{Display, Event, Request, Response};
use nu_utils::time::Instant;
use std::time::Duration;

#[test]
fn rows_are_readable_while_streaming_and_cancel_stops_the_cell() {
    let session = Session::spawn(KernelOptions::default()).expect("kernel starts");
    let events = session.events();
    std::thread::scope(|scope| {
        let runner = scope.spawn(|| {
            session.call(Request::RunCell {
                cell: "endless".into(),
                source: "1.. | each {|i| {i: $i}}".into(),
            })
        });

        let deadline = Instant::now() + Duration::from_secs(30);
        let handle = loop {
            match events.recv_timeout(Duration::from_secs(30)) {
                Ok(Event::CellStreaming { handle, .. }) => break handle,
                Ok(_) => {}
                Err(e) => panic!("no streaming event: {e}"),
            }
        };
        // Page the table while the cell is still producing it.
        loop {
            match session.call(Request::Rows {
                handle,
                start: 0,
                count: 10,
            }) {
                Response::Rows(page) if page.rows.len() == 10 => {
                    assert!(!page.done, "an endless stream can't be done yet");
                    break;
                }
                Response::Rows(_) => {}
                other => panic!("rows answered {other:?}"),
            }
            assert!(Instant::now() < deadline, "rows never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(session.call(Request::Cancel), Response::Ok);
        let result = match runner.join().expect("runner thread") {
            Response::CellDone(r) => r,
            other => panic!("run answered {other:?}"),
        };
        assert!(
            result.interrupted,
            "cell should report the interrupt: {:?}",
            result.display
        );
        match result.display {
            Display::Table {
                len: Some(n),
                done: true,
                ..
            } => assert!(n >= 10, "kept the {n} rows collected before cancel"),
            other => panic!("expected the partial table, got {other:?}"),
        }
    });

    // The session is still usable after a cancel.
    match session.call(Request::RunCell {
        cell: "after".into(),
        source: "40 + 2".into(),
    }) {
        Response::CellDone(r) => assert!(
            matches!(
                r.display,
                Display::Scalar {
                    value: nu_studio_protocol::Preview::Int { v: 42 }
                }
            ),
            "{:?}",
            r.display
        ),
        other => panic!("run answered {other:?}"),
    }
}
