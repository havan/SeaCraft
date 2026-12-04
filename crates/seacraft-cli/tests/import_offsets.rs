//! `seacraft import-offsets`, run as a user runs it: in a fresh directory holding the demo hull and
//! the table `seacraft offsets --csv` wrote from it.

use std::path::PathBuf;
use std::process::{Command, Output};

/// A fresh directory for one test, with `demo.fef` and its offsets `o.csv` written into it.
fn workdir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "seacraft-import-offsets-{}-{test}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("make the test directory");
    // The half model: its keel is on the centreline boundary, which the kernel pins, so its
    // refined keel is where its control keel is and a draft means the same height in both hulls.
    // The full demo's refined keel sits 22.5 mm above its control points, and drafts are measured
    // from the lowest control point.
    ok(&dir, &["demo", "--symmetric", "-o", "demo.fef"]);
    ok(
        &dir,
        &[
            "offsets",
            "demo.fef",
            "--stations",
            "24",
            "--waterline-steps",
            "12",
            "--buttock-steps",
            "6",
            "--csv",
            "o.csv",
        ],
    );
    dir
}

fn run(dir: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_seacraft"))
        .env("SEACRAFT_LANG", "en")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run seacraft")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn ok(dir: &PathBuf, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    text(&out.stdout)
}

fn volume(dir: &PathBuf, file: &str) -> f64 {
    let out = ok(dir, &["hydro", file, "--draft", "0.62", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    v["volume_m3"].as_f64().expect("volume_m3")
}

/// The demo's offsets read back float at the design draft with the demo's volume (the core test
/// `demo_round_trip_through_csv` holds the same numbers, `docs/oracles.md` §56).
#[test]
fn import_offsets_round_trips_the_demo() {
    let dir = workdir("round-trip");
    let out = ok(
        &dir,
        &[
            "import-offsets",
            "o.csv",
            "-o",
            "hull.fef",
            "--draft",
            "0.62",
        ],
    );
    assert!(out.contains("hull.fef"), "{out}");
    assert!(out.contains("mm"), "{out}");
    let (want, got) = (volume(&dir, "demo.fef"), volume(&dir, "hull.fef"));
    assert!((got - want).abs() / want < 0.003, "{got} vs {want}");
}

#[test]
fn import_offsets_json_reports_worst() {
    let dir = workdir("json");
    let out = run(
        &dir,
        &["import-offsets", "o.csv", "-o", "hull.fef", "--json"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", text(&out.stdout)));
    let worst = v["worst_m"].as_f64().expect("worst_m");
    assert!(worst < 0.006, "worst {worst}");
    assert_eq!(v["output"], "hull.fef");
    assert!(v["stations"].as_array().is_some_and(|s| s.len() == 26));
    assert!(text(&out.stderr).contains("wrote hull.fef"));
}

/// A file it cannot read is refused with its line, and nothing is written.
#[test]
fn import_offsets_bad_file_names_the_line() {
    let dir = workdir("bad");
    std::fs::write(
        dir.join("bad.csv"),
        "kind,station_x,ordinate,value\nfoo,1,,2\n",
    )
    .unwrap();
    let out = run(&dir, &["import-offsets", "bad.csv", "-o", "hull.fef"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("line 2"),
        "{}",
        text(&out.stderr)
    );
    assert!(!dir.join("hull.fef").exists());
}

/// A table with a slip (a waterline typed far inside the hull) is refused, and the refusal names
/// `--leave-out-problems`; with it, the slip is left out, listed, and the hull is written.
#[test]
fn leave_out_problems_gets_past_a_slip() {
    let dir = workdir("leave-out");
    std::fs::write(
        dir.join("slip.csv"),
        "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75\n\
         0,0,1,0.5,0.4,0.48,0.5\n1,0,1,0.5,0.4,0.1,0.5\n2,0,1,0.5,0.4,0.48,0.5\n3,0,1,0.5,0.4,0.48,0.5\n",
    )
    .unwrap();
    let out = run(&dir, &["import-offsets", "slip.csv", "-o", "slip.fef"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("--leave-out-problems"), "{err}");
    let out = run(
        &dir,
        &[
            "import-offsets",
            "slip.csv",
            "-o",
            "slip.fef",
            "--leave-out-problems",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let all = text(&out.stdout) + &text(&out.stderr);
    assert!(
        all.contains("left out") && all.contains("x = 1.000"),
        "{all}"
    );
    assert!(dir.join("slip.fef").exists());
    // A draft must be a positive length.
    let out = run(
        &dir,
        &[
            "import-offsets",
            "slip.csv",
            "--draft",
            "-1",
            "--leave-out-problems",
        ],
    );
    assert!(!out.status.success(), "a negative draft is refused");
}

/// The hint names `--leave-out-problems` only when leaving out gets a table that fits: here
/// leaving out the blank station would leave one station.
#[test]
fn the_leave_out_hint_is_not_a_dead_end() {
    let dir = workdir("dead-end");
    std::fs::write(
        dir.join("two.csv"),
        "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75\n\
         0,0,1,0.5,0.4,0.48,0.5\n1,0,1,0.5,,,\n",
    )
    .unwrap();
    let out = run(&dir, &["import-offsets", "two.csv", "-o", "two.fef"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(!err.contains("--leave-out-problems"), "{err}");
}

/// Without `--draft`, the notice is on stderr with `--json` too, and stdout stays JSON.
#[test]
fn the_missing_draft_notice_is_given_with_json() {
    let dir = workdir("no-draft-json");
    std::fs::write(
        dir.join("box.csv"),
        "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75\n\
         0,0,1,0.5,0.4,0.48,0.5\n1,0,1,0.5,0.4,0.48,0.5\n2,0,1,0.5,0.4,0.48,0.5\n",
    )
    .unwrap();
    let out = run(
        &dir,
        &["import-offsets", "box.csv", "-o", "box.fef", "--json"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    serde_json::from_str::<serde_json::Value>(&text(&out.stdout)).expect("stdout is JSON");
    assert!(
        text(&out.stderr).contains("--draft"),
        "{}",
        text(&out.stderr)
    );
}
