use nu_studio_kernel::{KernelOptions, Session, conformance};

#[test]
fn in_process_session_passes_conformance() {
    let session = Session::spawn(KernelOptions::default()).expect("kernel starts");
    let report = conformance::run(&session);
    eprintln!("{}", report.summary());
    assert!(report.all_passed(), "{}", report.summary());
}
