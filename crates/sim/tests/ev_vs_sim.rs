//! Cross-checks exact strategy EV against Monte Carlo on the example strategies.
//! Skipped (passes trivially) when `repoe/data` is not present.

use craft_engine::currency::Currency;
use craft_engine::ev;
use craft_engine::strategy::{RunEnd, Strategy};
use craft_engine::Db;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn check(db: &Db, example: &str) {
    let json = std::fs::read_to_string(root().join("examples").join(example)).unwrap();
    let s = Strategy::from_json(db, &json).unwrap();
    let r = ev::analyze(&s).unwrap();
    let sim = craft_sim::simulate(&s, 200_000, 7);
    for (end, e) in &sim.ends {
        let p_sim = e.count as f64 / sim.runs as f64;
        let p_ev = r.prob(end);
        assert!((p_sim - p_ev).abs() < 0.01, "{example} {end:?}: EV {p_ev} vs sim {p_sim}");
    }
    // Expected currency per run, for every currency used.
    for c in Currency::ALL {
        let sim_mean = sim.ends.values().map(|e| e.used[c.index()]).sum::<u64>() as f64 / sim.runs as f64;
        let ev_mean = r.used[c.index()];
        if ev_mean > 0.5 {
            let rel = (sim_mean - ev_mean).abs() / ev_mean;
            assert!(rel < 0.03, "{example} {c}: EV {ev_mean} vs sim {sim_mean} ({:.2}% off)", rel * 100.0);
        }
    }
    // Route counts.
    for (k, (&ev_n, &sim_n)) in r.edges.iter().zip(&sim.edges).enumerate() {
        let sim_mean = sim_n as f64 / sim.runs as f64;
        if ev_n > 0.5 {
            assert!((sim_mean - ev_n).abs() / ev_n < 0.03, "{example} route {k}: EV {ev_n} vs sim {sim_mean}");
        }
    }
    assert!(r.ends.iter().all(|(e, _)| matches!(e, RunEnd::Outcome(_))), "{example}: unexpected failure ends");
}

#[test]
fn ev_matches_simulation() {
    let dir = root().join("repoe/data");
    if !dir.exists() {
        eprintln!("repoe/data missing; skipping");
        return;
    }
    let db = Db::load(&dir).unwrap();
    for ex in [
        "flask-alt-spam.json",
        "flask-alt-aug.json",
        "helmet-alt-regal.json",
        "coe-flask-imported.json",
        "cluster-alt-notable.json",
        "coe-beta-cluster-imported.json",
    ] {
        check(&db, ex);
    }
}
