//! Regression tests against Craft of Exile's own simulator (the oracle).
//!
//! Each case is a Craft of Exile beta export in `examples/` (imported as
//! `*-imported.json`), and the expected rate is what Craft of Exile's simulator
//! (version 3.30.0.4.3, run unmodified by `tools/coe-reference/compare.mjs`) reported:
//! how many times one action runs per completed craft. Craft of Exile's numbers come
//! from 4,000 crafts (8,000 for the cluster jewel), about ±1.6% (±1.1%) each, so the
//! tolerance is roughly four standard errors.
//!
//! Re-measure with:
//!   node tools/coe-reference/compare.mjs examples/<name>-export.json --coe-successes 4000
//!
//! Skipped (passes trivially) when `repoe/data` is not present.

use craft_engine::action::Action;
use craft_engine::strategy::{RunEnd, Strategy};
use craft_engine::Db;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Uses of the action named `action` per run ending in a success outcome.
fn per_success(db: &Db, example: &str, action: &str, runs: u64) -> f64 {
    let json = std::fs::read_to_string(root().join("examples").join(example)).unwrap();
    let s = Strategy::from_json(db, &json).unwrap();
    let a = Action::all()
        .find(|&a| s.action_name(a) == action)
        .unwrap_or_else(|| panic!("{example}: no action '{action}'"));
    let r = craft_sim::simulate(&s, runs, 2024);
    let successes: u64 = r.ends.iter().filter(|(e, _)| matches!(e, RunEnd::Outcome(_))).map(|(_, e)| e.count).sum();
    let used: u64 = r.ends.values().map(|e| e.used[a.index()]).sum();
    assert!(successes > 0, "{example}: no successes");
    used as f64 / successes as f64
}

#[test]
fn matches_craft_of_exile() {
    let dir = root().join("repoe/data");
    if !dir.exists() {
        eprintln!("repoe/data missing; skipping");
        return;
    }
    let db = Db::load(&dir).unwrap();
    // (example, action, Craft of Exile's uses per completed craft, relative tolerance)
    let cases: &[(&str, &str, f64, f64)] = &[
        // Harvest Reforge Attack on a medium cluster jewel (8,000 crafts).
        ("coe-beta-cluster-imported.json", "harvest_reforge_attack", 54.445, 0.05),
        // Bench craft replaced by "Prefixes cannot be changed", chaos with kept prefixes.
        ("coe-beta-bench-imported.json", "chaos", 8.145, 0.07),
        // "1 Prefix cannot be changed": chaos keeps one random prefix.
        ("coe-beta-onelock-imported.json", "chaos", 12.150, 0.07),
        // "Cannot roll Attack Modifiers" before an exalt.
        ("coe-beta-noattack-imported.json", "exalted", 2.085, 0.07),
        // Screaming Essence of Greed until cold resistance.
        ("coe-beta-essence-imported.json", "essence:Screaming Essence of Greed", 7.033, 0.07),
        // Frigid + Pristine fossils until life and cold resistance.
        ("coe-beta-fossil-imported.json", "fossil:Frigid+Pristine", 2.206, 0.07),
        // Sanctified + Pristine + Aetheric + Serrated until T1 life and an attack mod.
        ("coe-beta-fossilmix-imported.json", "fossil:Aetheric+Pristine+Sanctified+Serrated", 93.052, 0.07),
        // Convoking Wand, Corroded + Jagged + Metallic + Shuddering (positives cancelled by
        // negatives, e.g. Jagged physical x10 vs Metallic "no physical") until both gem levels.
        ("coe-beta-wand-imported.json", "fossil:Corroded+Jagged+Metallic+Shuddering", 11.899, 0.07),
    ];
    let mut failures = Vec::new();
    for &(example, action, coe, tol) in cases {
        let ours = per_success(&db, example, action, 50_000);
        let rel = (ours - coe) / coe;
        eprintln!("{example:40} {action:45} CoE {coe:8.3}  ours {ours:8.3}  {:+.1}%", rel * 100.0);
        if rel.abs() > tol {
            failures.push(format!("{example} {action}: CoE {coe}, ours {ours:.3} ({:+.1}%)", rel * 100.0));
        }
    }
    assert!(failures.is_empty(), "differs from Craft of Exile:\n{}", failures.join("\n"));
}
