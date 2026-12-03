//! `seacraft floodable`, run as a user runs it.

use std::process::{Command, Output};

fn example(name: &str) -> String {
    format!("{}/../../examples/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn run_lang(lang: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_seacraft"))
        .env("SEACRAFT_LANG", lang)
        .args(args)
        .output()
        .expect("run seacraft")
}

fn stdout(lang: &str, args: &[&str]) -> String {
    let out = run_lang(lang, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8")
}

#[test]
fn floodable_json_has_three_curves_for_the_demo_hull() {
    let hull = example("demo-hull.fef");
    let text = stdout(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--bulkheads",
            "3,6,9",
            "--factor",
            "0.5",
            "--json",
        ],
    );
    let v: serde_json::Value = serde_json::from_str(&text).expect("json");
    let curves = v["curves"].as_array().expect("curves");
    assert_eq!(curves.len(), 3);
    let mus: Vec<f64> = curves
        .iter()
        .map(|c| c["permeability"].as_f64().unwrap())
        .collect();
    assert_eq!(mus, vec![0.60, 0.85, 0.95]);
    for c in curves {
        assert!(c["points"].as_array().unwrap().len() > 10);
        assert_eq!(c["checks"].as_array().unwrap().len(), 4);
    }
    assert_eq!(v["margin_m"].as_f64(), Some(0.076));
    assert_eq!(v["factor"].as_f64(), Some(0.5));
    assert!(
        v.get("profile").is_none(),
        "the profile is for the plot only"
    );
}

#[test]
fn floodable_takes_a_loading_and_one_permeability() {
    let hull = example("demo-hull.fef");
    let text = stdout(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--displacement",
            "11.0",
            "--lcg",
            "4.5",
            "--permeability",
            "0.85",
            "--csv",
        ],
    );
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("permeability,x_mid,length,x_aft,x_fwd,trim_m,draft")
    );
    let rows: Vec<&str> = lines.collect();
    assert!(rows.len() > 10);
    assert!(rows.iter().all(|r| r.starts_with("0.85,")));
}

#[test]
fn floodable_table_in_turkish_names_the_curve() {
    let hull = example("demo-hull.fef");
    let text = stdout(
        "tr",
        &["floodable", &hull, "--level", "2", "--bulkheads", "3,6,9"],
    );
    assert!(text.contains("Su alabilir boy"), "{text}");
    assert!(text.contains("Sınır hattı"), "{text}");
}

#[test]
fn floodable_writes_an_svg() {
    let dir = std::env::temp_dir().join(format!("seacraft-floodable-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let svg = dir.join("demo-floodable.svg");
    let hull = example("demo-hull.fef");
    stdout(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--svg",
            svg.to_str().unwrap(),
        ],
    );
    let text = std::fs::read_to_string(&svg).unwrap();
    assert!(text.starts_with("<?xml"));
    assert_eq!(text.matches("class=\"curve").count(), 3);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn floodable_rejects_bad_bulkheads() {
    let hull = example("demo-hull.fef");
    let out = run_lang(
        "en",
        &["floodable", &hull, "--level", "2", "--bulkheads", "6,3"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("bulkhead"), "{err}");
}

/// `--project` alone reads that project's floodable layout.
#[test]
fn project_alone_gives_the_layout() {
    let dir = Scratch::new("project-alone");
    let project = dir.path("elsewhere.seacraft.json");
    std::fs::write(
        &project,
        layout_json(r#"{"bulkheads": [3.0, 8.0], "factor": 0.5}"#),
    )
    .unwrap();
    let hull = example("demo-hull.fef");
    let v = json_of(&run_lang(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--project",
            project.to_str().unwrap(),
            "--json",
        ],
    ));
    assert_eq!(v["curves"][0]["checks"].as_array().unwrap().len(), 3);
    assert_eq!(v["factor"].as_f64(), Some(0.5));
}

/// A curve with no points is reported on stderr with `--csv` too, in the chosen language, and stdout stays the
/// CSV header alone: light (2 t) the demo hull would need more than its whole volume at μ 0.05.
#[test]
fn floodable_csv_reports_an_empty_curve_on_stderr() {
    let hull = example("demo-hull.fef");
    let args = [
        "floodable",
        &hull,
        "--csv",
        "--permeability",
        "0.05",
        "--displacement",
        "2",
    ];
    for (lang, warning) in [
        (
            "en",
            "no floodable length curve found for permeability 0.05",
        ),
        (
            "tr",
            "0.05 geçirgenliği için su alabilir boy eğrisi bulunamadı",
        ),
    ] {
        let out = run_lang(lang, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.trim_end(),
            "permeability,x_mid,length,x_aft,x_fwd,trim_m,draft"
        );
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(warning), "{lang}: {stderr}");
    }
}

/// Without a curve the table still lists every compartment, not judged: light (2 t) at μ 0.05 the demo hull
/// gives no points, and the bulkheads at 3, 6 and 9 m make four compartments.
#[test]
fn floodable_table_lists_unjudged_compartments_without_a_curve() {
    let hull = example("demo-hull.fef");
    let text = stdout(
        "en",
        &[
            "floodable",
            &hull,
            "--permeability",
            "0.05",
            "--displacement",
            "2",
            "--bulkheads",
            "3,6,9",
            "--factor",
            "0.5",
        ],
    );
    assert_eq!(
        text.matches("not judged: the curve does not reach its centre")
            .count(),
        4,
        "{text}"
    );
}

/// A temporary folder, removed when dropped.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("seacraft-floodable-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }

    /// The demo hull copied in, with `sidecar` next to it when given; returns the hull's path.
    fn hull(&self, sidecar: Option<&str>) -> String {
        let hull = self.path("demo-hull.fef");
        std::fs::copy(example("demo-hull.fef"), &hull).unwrap();
        if let Some(text) = sidecar {
            std::fs::write(self.path("demo-hull.seacraft.json"), text).unwrap();
        }
        hull.to_str().unwrap().to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn layout_json(floodable: &str) -> String {
    format!(r#"{{"format": "seacraft-project", "version": 1, "floodable": {floodable}}}"#)
}

fn json_of(out: &Output) -> serde_json::Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

const SAVED: &str = r#"{"bulkheads": [3.0, 8.0], "factor": 0.5, "permeabilities": [0.85]}"#;

#[test]
fn uses_the_sidecar_layout() {
    let dir = Scratch::new("sidecar");
    let hull = dir.hull(Some(&layout_json(SAVED)));
    let out = run_lang("en", &["floodable", &hull, "--level", "2", "--json"]);
    let v = json_of(&out);
    let curves = v["curves"].as_array().unwrap();
    assert_eq!(curves.len(), 1);
    assert_eq!(curves[0]["checks"].as_array().unwrap().len(), 3);
    assert_eq!(v["factor"].as_f64(), Some(0.5));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("demo-hull.seacraft.json"), "{err}");
}

#[test]
fn a_flag_overrides_the_layout() {
    let dir = Scratch::new("override");
    let hull = dir.hull(Some(&layout_json(SAVED)));
    let v = json_of(&run_lang(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--factor",
            "0.8",
            "--json",
        ],
    ));
    assert_eq!(v["factor"].as_f64(), Some(0.8));
    assert_eq!(v["curves"][0]["checks"].as_array().unwrap().len(), 3);
    assert_eq!(v["curves"].as_array().unwrap().len(), 1);
}

#[test]
fn no_layout_ignores_it() {
    let dir = Scratch::new("no-layout");
    let hull = dir.hull(Some(&layout_json(SAVED)));
    let out = run_lang(
        "en",
        &["floodable", &hull, "--level", "2", "--no-layout", "--json"],
    );
    let v = json_of(&out);
    assert_eq!(v["curves"].as_array().unwrap().len(), 3);
    assert!(v["curves"][0]["checks"].as_array().unwrap().is_empty());
    assert!(v["factor"].is_null());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("seacraft.json"));
}

#[test]
fn saved_bulkhead_past_the_end_still_draws() {
    let dir = Scratch::new("past-end");
    let hull = dir.hull(Some(&layout_json(
        r#"{"bulkheads": [6.0, 20.0], "permeabilities": [0.85]}"#,
    )));
    let v = json_of(&run_lang(
        "en",
        &["floodable", &hull, "--level", "2", "--json"],
    ));
    let checks = v["curves"][0]["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2);
    assert!(checks[1]["passed"].is_null());
    let text = stdout("en", &["floodable", &hull, "--level", "2"]);
    assert!(text.contains("lies outside the hull"), "{text}");
}

#[test]
fn explicit_bulkhead_past_the_end_is_refused() {
    let dir = Scratch::new("explicit-past-end");
    let hull = dir.hull(Some(&layout_json(SAVED)));
    let out = run_lang(
        "en",
        &["floodable", &hull, "--level", "2", "--bulkheads", "6,20"],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("bulkhead"));
}

#[test]
fn no_sidecar_unchanged() {
    let dir = Scratch::new("no-sidecar");
    let hull = dir.hull(None);
    let out = run_lang("en", &["floodable", &hull, "--level", "2", "--json"]);
    let v = json_of(&out);
    assert_eq!(v["curves"].as_array().unwrap().len(), 3);
    assert!(v["curves"][0]["checks"].as_array().unwrap().is_empty());
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The verdict says within or over the permissible length, never pass or fail.
#[test]
fn the_table_words_the_verdict() {
    let hull = example("demo-hull.fef");
    let text = stdout(
        "en",
        &[
            "floodable",
            &hull,
            "--level",
            "2",
            "--bulkheads",
            "3,6,9",
            "--factor",
            "0.5",
        ],
    );
    assert!(text.contains("the permissible length"), "{text}");
    assert!(
        !text.contains("passes") && !text.contains("fails"),
        "{text}"
    );
}

/// `--no-layout` without `--condition` never needs the sidecar, so one SeaCraft cannot read (a newer version's,
/// or a broken one) does not stop the command, as before the layout was saved there.
#[test]
fn no_layout_runs_beside_an_unreadable_sidecar() {
    let dir = Scratch::new("unreadable");
    let hull = dir.hull(Some("{ this is not json"));
    let out = run_lang(
        "en",
        &["floodable", &hull, "--level", "1", "--no-layout", "--json"],
    );
    assert_eq!(json_of(&out)["curves"].as_array().unwrap().len(), 3);
}
