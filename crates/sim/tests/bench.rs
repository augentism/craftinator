//! Crafting bench and meta-craft rules (following Craft of Exile's simulator).
//! Skipped (passes trivially) when `repoe/data` is not present.

use craft_engine::action::{self, Action, HarvestType};
use craft_engine::currency::Currency;
use craft_engine::item::{Item, Rarity};
use craft_engine::rng::Rng;
use craft_engine::strategy::Strategy;
use craft_engine::{Affix, Db};
use std::path::PathBuf;

fn db() -> Option<Db> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../repoe/data");
    dir.exists().then(|| Db::load(&dir).expect("load RePoE"))
}

/// A ring strategy whose pool has the given bench crafts in slots 0, 1, ...
fn ring(db: &Db, rarity: &str, mods: &[&str], bench: &[&str]) -> Strategy {
    let mods: Vec<String> = mods.iter().map(|m| format!(r#"{{"id":"{m}"}}"#)).collect();
    let acts: Vec<String> = bench.iter().map(|b| format!(r#""bench:{b}""#)).collect();
    let json = format!(
        r#"{{"item":{{"base":"Two-Stone Ring","ilvl":84,"rarity":"{rarity}","mods":[{}]}},
            "start":"a","states":{{"a":{{"do":[{}],"transitions":[{{"goto":"end"}}]}},"end":{{"outcome":"x"}}}}}}"#,
        mods.join(","),
        acts.join(",")
    );
    Strategy::from_json(db, &json).unwrap()
}

fn ids(s: &Strategy, db: &Db, it: &Item, affix: Option<Affix>) -> Vec<String> {
    it.mods()
        .iter()
        .filter(|m| affix.is_none_or(|a| s.pool.mods[m.pm as usize].affix == a))
        .map(|m| s.pool.def(db, m.pm).id.clone())
        .collect()
}

const LOCK_PREFIXES: &str = "StrMasterItemGenerationCannotChangePrefixesC";
const KEEP_ONE_PREFIX: &str = "StrMasterItemGenerationCannotChangeOnePrefixesC";
const MULTIMOD: &str = "StrIntMasterItemGenerationCanHaveMultipleCraftedMods";
const NO_ATTACK: &str = "IntMasterItemGenerationCannotRollAttackAffixes";
const STR_CRAFT: &str = "HelenaMasterStrength1";
const COLD_CRAFT: &str = "HelenaMasterColdResist1_";

#[test]
fn prefix_lock_survives_chaos_and_annul() {
    let Some(db) = db() else { return };
    let s = ring(&db, "rare", &["IncreasedLife6", "IncreasedMana10", "FireResist7"], &[LOCK_PREFIXES]);
    let mut rng = Rng::seed(1);
    let mut locked = s.start_item;
    action::apply(Action::Bench(0), &s.pool, &mut locked, &mut rng).unwrap();
    let prefixes = ids(&s, &db, &locked, Some(Affix::Prefix));
    assert_eq!(prefixes.len(), 2);
    for _ in 0..2000 {
        for c in [Currency::Chaos, Currency::Annulment, Currency::Scouring] {
            let mut it = locked;
            if action::apply(Action::Orb(c), &s.pool, &mut it, &mut rng).is_ok() {
                let now = ids(&s, &db, &it, Some(Affix::Prefix));
                assert!(prefixes.iter().all(|p| now.contains(p)), "{c} removed a locked prefix: {now:?}");
            }
        }
    }
}

#[test]
fn one_prefix_lock_keeps_one_random_prefix() {
    let Some(db) = db() else { return };
    let s = ring(&db, "rare", &["IncreasedLife6", "IncreasedMana10", "FireResist7"], &[KEEP_ONE_PREFIX]);
    let mut rng = Rng::seed(2);
    let mut start = s.start_item;
    action::apply(Action::Bench(0), &s.pool, &mut start, &mut rng).unwrap();
    let (mut life, mut mana) = (0, 0);
    for _ in 0..4000 {
        let mut it = start;
        action::apply(Action::Orb(Currency::Scouring), &s.pool, &mut it, &mut rng).unwrap();
        let now = ids(&s, &db, &it, None);
        assert_eq!(now.len(), 1, "scour keeps exactly one prefix: {now:?}");
        life += now.contains(&"IncreasedLife6".to_string()) as u32;
        mana += now.contains(&"IncreasedMana10".to_string()) as u32;
    }
    assert_eq!(life + mana, 4000);
    assert!((life as f64 / 4000.0 - 0.5).abs() < 0.04, "kept prefix should be uniform: life {life}, mana {mana}");
}

#[test]
fn bench_limits_and_replacement() {
    let Some(db) = db() else { return };
    let s = ring(&db, "normal", &[], &[STR_CRAFT, COLD_CRAFT, MULTIMOD]);
    let mut rng = Rng::seed(3);
    let mut it = s.start_item;
    // Normal -> magic.
    action::apply(Action::Bench(0), &s.pool, &mut it, &mut rng).unwrap();
    assert_eq!(it.rarity, Rarity::Magic);
    assert_eq!(it.n_crafted, 1);
    // A second craft replaces the first (and is charged as a removal by the runner).
    assert!(action::bench_replaces(&it));
    action::apply(Action::Bench(1), &s.pool, &mut it, &mut rng).unwrap();
    assert_eq!(ids(&s, &db, &it, None), vec![COLD_CRAFT.to_string()]);
    // Multimod allows three crafted mods (itself included) on a rare.
    let mut r = Item::new(Rarity::Rare);
    for k in [2u8, 0, 1] {
        action::apply(Action::Bench(k), &s.pool, &mut r, &mut rng).unwrap();
    }
    assert_eq!(r.n_crafted, 3);
    assert!(!action::bench_replaces(&r));
    // Same craft again conflicts; remove crafted clears them all.
    assert!(action::check(Action::Bench(0), &s.pool, &r).is_err());
    action::apply(Action::RemoveCrafted, &s.pool, &mut r, &mut rng).unwrap();
    assert!(r.is_empty());
    assert!(action::check(Action::RemoveCrafted, &s.pool, &r).is_err());
}

#[test]
fn cannot_roll_attack_blocks_attack_mods() {
    let Some(db) = db() else { return };
    let s = ring(&db, "rare", &["IncreasedLife6"], &[NO_ATTACK]);
    let mut rng = Rng::seed(4);
    let mut start = s.start_item;
    action::apply(Action::Bench(0), &s.pool, &mut start, &mut rng).unwrap();
    let attack = |it: &Item| it.mods().iter().any(|m| s.pool.mods[m.pm as usize].htags & HarvestType::Attack.bit() != 0);
    let mut plain_hits = 0;
    for _ in 0..3000 {
        let mut it = start;
        action::apply(Action::Orb(Currency::Exalted), &s.pool, &mut it, &mut rng).unwrap();
        assert!(!attack(&it), "exalt added an attack mod under 'Cannot roll Attack Modifiers'");
        let mut free = s.start_item;
        action::apply(Action::Orb(Currency::Exalted), &s.pool, &mut free, &mut rng).unwrap();
        plain_hits += attack(&free) as u32;
    }
    assert!(plain_hits > 100, "without the meta-craft attack mods should roll ({plain_hits})");
}

#[test]
fn bench_charges_removal_when_replacing() {
    let Some(db) = db() else { return };
    let json = r#"{"item":{"base":"Two-Stone Ring","ilvl":84,"rarity":"magic"},"start":"a","states":{
        "a":{"do":["bench:HelenaMasterStrength1","bench:HelenaMasterColdResist1_"],"transitions":[{"goto":"end"}]},
        "end":{"outcome":"x"}}}"#;
    let s = Strategy::from_json(&db, json).unwrap();
    let r = s.run(&mut Rng::seed(5));
    assert_eq!(r.used[Action::RemoveCrafted.index()], 1);
    assert_eq!(s.action_name(Action::Bench(1)), "bench:HelenaMasterColdResist1_");
}

fn strat_with(db: &Db, actions: &[&str]) -> Strategy {
    let acts: Vec<String> = actions.iter().map(|a| format!(r#""{a}""#)).collect();
    let json = format!(
        r#"{{"item":{{"base":"Two-Stone Ring","ilvl":84}},"start":"a",
            "states":{{"a":{{"do":[{}],"transitions":[{{"goto":"end"}}]}},"end":{{"outcome":"x"}}}}}}"#,
        acts.join(",")
    );
    Strategy::from_json(db, &json).unwrap()
}

#[test]
fn essence_forces_its_mod_and_rejects_meta_crafted_items() {
    let Some(db) = db() else { return };
    let s = strat_with(&db, &["essence:Screaming Essence of Greed", &format!("bench:{NO_ATTACK}")]);
    let mut rng = Rng::seed(6);
    for _ in 0..2000 {
        let mut it = s.start_item;
        action::apply(Action::Essence(0), &s.pool, &mut it, &mut rng).unwrap();
        assert_eq!(it.rarity, Rarity::Rare);
        assert!(ids(&s, &db, &it, None).contains(&"LifeRegeneration5".to_string()));
        assert!((4..=6).contains(&it.len()));
    }
    let mut it = s.start_item;
    action::apply(Action::Essence(0), &s.pool, &mut it, &mut rng).unwrap();
    action::apply(Currency::Annulment.into(), &s.pool, &mut it, &mut rng).ok();
    if action::apply(Action::Bench(0), &s.pool, &mut it, &mut rng).is_ok() {
        assert!(action::check(Action::Essence(0), &s.pool, &it).is_err(), "essence on a meta-crafted item");
    }
}

#[test]
#[allow(clippy::needless_range_loop)] // indexes three weight tables by pool mod
fn fossil_weights_follow_craft_of_exile() {
    let Some(db) = db() else { return };
    let s = strat_with(&db, &["fossil:Pristine", "fossil:Serrated+Aetheric", "fossil:Sanctified"]);
    let w = &s.pool.fossil_slots;
    let has = |pm: usize, tag: &str| {
        let t = db.tags.get(tag).unwrap();
        db.mods[s.pool.mods[pm].def as usize].implicit_tags.contains(&t)
    };
    for pm in 0..s.pool.mods.len() {
        // Pristine: life x10, defences x0.
        let want = if has(pm, "defences") { 0.0 } else if has(pm, "life") { 10.0 } else { 1.0 };
        assert!((w[0][pm] - want).abs() < 1e-9, "Pristine on {}", s.pool.def(&db, pm as u16).id);
        // Serrated + Aetheric: positives add (attack 10 + caster 10), negatives multiply (0.15 each).
        let (a, c) = (has(pm, "attack"), has(pm, "caster"));
        let pos = 10.0 * a as u8 as f64 + 10.0 * c as u8 as f64;
        let mut want = if pos > 0.0 { pos } else { 1.0 };
        if a {
            want *= 0.15;
        }
        if c {
            want *= 0.15;
        }
        assert!((w[1][pm] - want).abs() < 1e-9);
        // Sanctified: w * (1 + (level - 40) / 100).
        let lvl = s.pool.mods[pm].level as f64;
        assert!((w[2][pm] - (1.0 + (lvl - 40.0) / 100.0).max(0.0)).abs() < 1e-9);
    }
    assert_eq!(s.action_name(Action::Fossil(1)), "fossil:Aetheric+Serrated");
    assert!(Strategy::from_json(&db, r#"{"item":{"base":"Two-Stone Ring","ilvl":84},"start":"a","states":{"a":{"do":["fossil:Glyphic"],"transitions":[{"goto":"a"}]}}}"#).is_err());
}
