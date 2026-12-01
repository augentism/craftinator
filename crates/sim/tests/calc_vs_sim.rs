//! Cross-checks the exact calculator against Monte Carlo on real RePoE data.
//! Skipped (passes trivially) when `repoe/data` is not present.

use craft_engine::calc;
use craft_engine::cond::{Cond, CondCompiler};
use craft_engine::currency::Currency;
use craft_engine::strategy::ItemSpec;
use craft_engine::Db;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

fn db() -> Option<&'static Db> {
    static DB: OnceLock<Option<Db>> = OnceLock::new();
    DB.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../repoe/data");
        dir.exists().then(|| Db::load(&dir).expect("load RePoE"))
    })
    .as_ref()
}

fn check(item: &str, action: Currency, target: &str) {
    let Some(db) = db() else {
        eprintln!("repoe/data missing; skipping");
        return;
    };
    let spec: ItemSpec = serde_json::from_str(item).unwrap();
    let pool = spec.build_pool(db, Default::default()).unwrap();
    let start = spec.build_item(db, &pool).unwrap();
    let cond: Cond = serde_json::from_str(target).unwrap();
    let defs = HashMap::new();
    let c = CondCompiler::new(db, &pool, &defs).compile(&cond).unwrap();

    let p = calc::probability(&pool, &start, action, &c).unwrap().probability;
    let trials = 4_000_000;
    let (hits, n) = craft_sim::estimate_action(&pool, &start, action, &c, trials, 42);
    let q = hits as f64 / n as f64;
    let se = (p * (1.0 - p) / n as f64).sqrt().max(1e-9);
    let z = (q - p) / se;
    assert!(z.abs() < 4.5, "{action}: calc {p:.6} vs MC {q:.6} ({z:+.2} sigma)");
}

const CIRCLET_MAGIC: &str = r#"{"base": "Hubris Circlet", "ilvl": 86, "rarity": "magic"}"#;
const CIRCLET_RARE: &str = r#"{"base": "Hubris Circlet", "ilvl": 86, "rarity": "rare"}"#;

#[test]
fn alteration_with_value_threshold() {
    check(
        CIRCLET_MAGIC,
        Currency::Alteration,
        r#"{"has": {"type": "LocalEnergyShieldPercent", "tier": {"max": 2},
                    "values": {"local_energy_shield_+%": {"min": 85}}}}"#,
    );
}

#[test]
fn chaos_count_block() {
    check(
        CIRCLET_RARE,
        Currency::Chaos,
        r#"{"all": [
            {"has": {"type": "IncreasedLife", "tier": {"max": 4}}},
            {"count": {"min": 2, "of": [
                {"has": {"type": "FireResistance", "tier": {"max": 3}}},
                {"has": {"type": "ColdResistance", "tier": {"max": 3}}},
                {"has": {"type": "LightningResistance", "tier": {"max": 3}}}]}}]}"#,
    );
}

#[test]
fn chaos_affix_counts() {
    check(CIRCLET_RARE, Currency::Chaos, r#"{"all": [{"prefixes": {"min": 3}}, {"suffixes": {"max": 1}}]}"#);
}

#[test]
fn exalt_on_existing_rare() {
    check(
        r#"{"base": "Hubris Circlet", "ilvl": 86, "rarity": "rare",
            "mods": [{"id": "LocalIncreasedEnergyShieldPercent7_"}, {"id": "FireResist8", "fractured": true}]}"#,
        Currency::Exalted,
        r#"{"any": [{"has": {"affix": "suffix", "text": "resistance", "fractured": false}},
                    {"has": {"type": "IncreasedLife"}}]}"#,
    );
}

#[test]
fn alchemy_with_fractured_mod() {
    check(
        r#"{"base": "Hubris Circlet", "ilvl": 86, "mods": [{"id": "IncreasedLife9", "fractured": true}]}"#,
        Currency::Alchemy,
        r#"{"has": {"type": "LocalEnergyShieldPercent", "tier": {"max": 3}}}"#,
    );
}
