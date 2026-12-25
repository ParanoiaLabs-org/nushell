use std::process::Command;

fn studio() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nu-studio"))
}

#[test]
fn runs_the_tour_and_binds_outputs() {
    let tour = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/tour.nu");
    let out = studio().args(["run", tour]).output().expect("runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("→ $out1"), "{stdout}");
    // Sum of squares of even numbers below 1000.
    assert!(stdout.contains("166167000"), "{stdout}");
    assert!(stdout.contains("[image/png, 16 B]"), "{stdout}");
    assert!(stdout.contains("[text/markdown]"), "{stdout}");
    assert!(
        stdout.contains("nix cells aren't supported yet"),
        "{stdout}"
    );
}

#[test]
fn a_failing_cell_fails_the_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let nb = dir.path().join("bad.nu");
    std::fs::write(&nb, "# %%\n1 + 1\n# %%\nerror make {msg: 'nope'}\n").expect("write");
    let out = studio().args(["run"]).arg(&nb).output().expect("runs");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("nope"));
}

#[test]
fn check_mode_reports_parse_errors_without_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("ran");
    let nb = dir.path().join("check.nu");
    std::fs::write(
        &nb,
        format!(
            "# %%\n'x' | save {:?}\n# %%\nls | where\n",
            marker.display().to_string()
        ),
    )
    .expect("write");
    let out = studio()
        .args(["run", "--check", "--json"])
        .arg(&nb)
        .output()
        .expect("runs");
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!marker.exists(), "--check must not run cells");
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["ok"], true);
    assert_eq!(lines[1]["ok"], false);
}
