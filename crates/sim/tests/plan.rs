//! The recipe planner: generated recipes compile, EV prices them, and EV agrees with
//! simulation on the recommended one. Skipped (passes trivially) when `repoe/data` is
//! not present.

use craft_engine::plan::{self, PlanRequest};
use craft_engine::strategy::{RunEnd, Strategy};
use craft_engine::Db;
use std::collections::HashMap;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn prices() -> HashMap<String, f64> {
    [
        ("transmutation", 0.1),
        ("augmentation", 0.05),
        ("alteration", 0.2),
        ("regal", 0.5),
        ("alchemy", 0.3),
        ("chaos", 1.0),
        ("exalted", 15.0),
        ("scouring", 0.5),
        ("harvest_reforge_life", 2.0),
        ("harvest_reforge_attribute", 2.0),
        ("harvest_reforge_critical", 2.0),
        ("harvest_reforge_defences", 2.0),
        ("harvest_reforge_speed", 2.0),
        ("harvest_reforge_attack", 2.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

#[test]
fn planner_recipes_are_priced_and_match_simulation() {
    let dir = root().join("repoe/data");
    if !dir.exists() {
        eprintln!("repoe/data missing; skipping");
        return;
    }
    let db = Db::load(&dir).unwrap();
    for (example, n_families) in [("plan-cluster-life-str.json", 3), ("plan-cobalt-crit.json", 3)] {
        let text = std::fs::read_to_string(root().join("examples").join(example)).unwrap();
        let req: PlanRequest = serde_json::from_str(&text).unwrap();
        let vs = plan::variants(&db, &req).unwrap();
        let mut families: Vec<&str> = vs.iter().map(|v| v.family).collect();
        families.dedup();
        assert_eq!(families.len(), n_families, "{example}: {families:?}");
        let prices = prices();
        let results = plan::evaluate_all(&db, vs, &prices);
        for (v, e) in &results {
            let e = e.as_ref().unwrap_or_else(|err| panic!("{example} {}: {err:#}", v.id));
            assert!(e.success > 0.999, "{example} {}: success {}", v.id, e.success);
            assert!(e.unpriced.is_empty(), "{example} {}: unpriced {:?}", v.id, e.unpriced);
        }
        // Sorted by cost.
        let costs: Vec<f64> = results.iter().map(|(_, e)| e.as_ref().unwrap().cost_per_success).collect();
        assert!(costs.windows(2).all(|w| w[0] <= w[1]), "{example}: not sorted {costs:?}");

        // EV of the best two recipes against Monte Carlo.
        for (v, e) in results.iter().take(2) {
            let e = e.as_ref().unwrap();
            let mut strat = v.strategy.clone();
            strat["prices"] = serde_json::json!(prices);
            let s = Strategy::from_json(&db, &strat.to_string()).unwrap();
            let r = craft_sim::simulate(&s, 40_000, 7);
            let ok: u64 = r.ends.iter().filter(|(e, _)| matches!(e, RunEnd::Outcome(_))).map(|(_, e)| e.count).sum();
            let cost: f64 = r.ends.values().map(|x| x.cost_sum).sum::<f64>() / ok as f64;
            let rel = (cost - e.cost_per_success) / e.cost_per_success;
            eprintln!("{example} {:40} EV {:10.2}  sim {:10.2}  {:+.2}%", v.id, e.cost_per_success, cost, rel * 100.0);
            // EV is approximate here (jewel tags re-weight later picks; unrelated mods pooled):
            // within ~2.5% on these recipes.
            assert!(rel.abs() < 0.04, "{example} {}: EV {} vs sim {cost}", v.id, e.cost_per_success);
        }
    }
}

#[test]
fn planner_rejects_bad_targets() {
    let dir = root().join("repoe/data");
    if !dir.exists() {
        return;
    }
    let db = Db::load(&dir).unwrap();
    let req = |target: &str| -> PlanRequest {
        serde_json::from_str(&format!(r#"{{"item":{{"base":"Cobalt Jewel","ilvl":84}},"target":{target}}}"#)).unwrap()
    };
    let err = |t: &str| format!("{:#}", plan::variants(&db, &req(t)).unwrap_err());
    assert!(err(r#"{"all":[]}"#).contains("count"));
    assert!(err(r#"{"count":{"of":[{"has":{"id":"PercentIncreasedLifeJewel"}}],"min":2}}"#).contains("only 1"));
    let five: Vec<String> = ["PercentIncreasedLifeJewel", "CriticalStrikeMultiplierJewel", "CriticalStrikeChanceJewel", "EnergyShieldJewel", "PercentIncreasedManaJewel"]
        .iter()
        .map(|m| format!(r#"{{"has":{{"id":"{m}"}}}}"#))
        .collect();
    assert!(err(&format!(r#"{{"count":{{"of":[{}],"min":5}}}}"#, five.join(","))).contains("at most 4"));
    assert!(err(r#"{"count":{"of":[{"has":{"id":"AbyssJewelAddedLife4"}}],"min":1}}"#).contains("can't roll"));
}
