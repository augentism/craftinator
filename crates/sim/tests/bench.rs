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

#[test]
fn annul_with_everything_protected_fails_like_craft_of_exile() {
    let Some(db) = db() else { return };
    // Prefixes: fractured life + crafted "Suffixes cannot be changed" (locks the suffix
    // side). Suffixes: multimod + "2 Prefixes cannot be changed" (protects both prefixes).
    let json = r#"{"item":{"base":"Two-Stone Ring","ilvl":84,"rarity":"rare","mods":[
        {"id":"IncreasedLife6","fractured":true},
        {"id":"DexMasterItemGenerationCannotChangeSuffixesC"},
        {"id":"StrIntMasterItemGenerationCanHaveMultipleCraftedMods"},
        {"id":"StrMasterItemGenerationCannotChangeTwoPrefixesC"}]},
        "start":"a","states":{"a":{"do":["annulment"],"transitions":[{"goto":"a"}]}}}"#;
    let s = Strategy::from_json(&db, json).unwrap();
    let mut rng = Rng::seed(9);
    // `check` only sees certain protection (the crafted prefix looks removable)...
    assert!(action::check(Currency::Annulment.into(), &s.pool, &s.start_item).is_ok());
    // ...but the 2-prefix lock always protects both prefixes, so nothing can go. Craft
    // of Exile's annul errors here too; the run ends as a reported failure.
    for _ in 0..200 {
        let mut it = s.start_item;
        assert!(action::apply(Currency::Annulment.into(), &s.pool, &mut it, &mut rng).is_err());
    }
}

#[test]
fn invalid_rules_and_start_items_are_rejected() {
    let Some(db) = db() else { return };
    let with = |extra: &str, mods: &str| {
        Strategy::from_json(
            &db,
            &format!(
                r#"{{"item":{{"base":"Two-Stone Ring","ilvl":84,"rarity":"rare","mods":[{mods}]}},{extra}
                    "start":"a","states":{{"a":{{"do":["chaos"],"transitions":[{{"goto":"a"}}]}}}}}}"#
            ),
        )
    };
    assert!(with(r#""rules":{"max_prefixes":5,"max_suffixes":5},"#, "").is_err());
    assert!(with(r#""rules":{"magic_mod_count":[]},"#, "").is_err());
    assert!(with(r#""rules":{"rare_mod_count":[[9,1]]},"#, "").is_err());
    assert!(with("", r#"{"id":"IncreasedLife6","values":[500]}"#).is_err());
    assert!(with("", r#"{"id":"IncreasedLife6","values":[90]}"#).is_ok());
}

#[test]
fn essence_and_fossil_rarity_follow_the_game() {
    let Some(db) = db() else { return };
    let s = strat_with(
        &db,
        &["essence:Weeping Essence of Greed", "essence:Deafening Essence of Greed", "fossil:Pristine"],
    );
    let (weeping, deafening, fossil) = (Action::Essence(0), Action::Essence(1), Action::Fossil(0));
    let normal = s.start_item;
    let mut magic = normal;
    action::apply(Currency::Transmutation.into(), &s.pool, &mut magic, &mut Rng::seed(1)).unwrap();
    let mut rare = normal;
    action::apply(Currency::Alchemy.into(), &s.pool, &mut rare, &mut Rng::seed(1)).unwrap();
    for a in [weeping, deafening, fossil] {
        assert!(action::check(a, &s.pool, &normal).is_ok());
        assert!(action::check(a, &s.pool, &magic).is_err(), "{a:?} on a magic item");
    }
    assert!(action::check(weeping, &s.pool, &rare).is_err(), "Weeping essence on a rare");
    assert!(action::check(deafening, &s.pool, &rare).is_ok());
    assert!(action::check(fossil, &s.pool, &rare).is_ok());
}

#[test]
fn ev_refuses_start_mods_it_cannot_model() {
    let Some(db) = db() else { return };
    // A rare ring whose starting prefix only essences can add (zero spawn weight).
    let probe = strat_with(&db, &["chaos"]);
    let Some(id) = probe
        .pool
        .essences
        .iter()
        .map(|&(_, pm)| pm)
        .find(|&pm| !probe.pool.mods[pm as usize].rollable)
        .map(|pm| probe.pool.def(&db, pm).id.clone())
    else {
        panic!("rings should have an essence-only mod");
    };
    let json = format!(
        r#"{{"item":{{"base":"Two-Stone Ring","ilvl":84,"rarity":"rare","mods":[{{"id":"{id}"}}]}},
            "start":"a","states":{{"a":{{"do":["exalted"],"transitions":[{{"goto":"end"}}]}},"end":{{"outcome":"x"}}}}}}"#
    );
    let s = Strategy::from_json(&db, &json).unwrap();
    let err = craft_engine::ev::analyze(&s).expect_err("EV should refuse, not guess or panic");
    assert!(err.to_string().contains("can't model"), "{err}");
}

#[test]
fn conditions_can_target_essence_only_mods() {
    let Some(db) = db() else { return };
    // Essence of Horror's helmet mod only comes from that essence.
    let json = r#"{"item":{"base":"Hubris Circlet","ilvl":84},"start":"e","states":{
        "e":{"do":["essence:Essence of Horror"],"transitions":[
          {"if":{"has":{"type":"SocketedGemsDealMoreElementalDamage","essence":true,"tier":{"max":1}}},"goto":"done"},
          {"goto":"miss"}]},
        "done":{"outcome":"hit"},"miss":{"outcome":"miss"}}}"#;
    let s = Strategy::from_json(&db, json).unwrap();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    let r = s.run(&mut Rng::seed(3));
    assert_eq!(s.describe_end(&r.end), "hit");
}

#[test]
fn dominance_removes_one_influenced_mod_and_upgrades_another() {
    let Some(db) = db() else { return };
    let json = r#"{"item":{"base":"Archdemon Crown","ilvl":84,"influences":["shaper"],"rarity":"rare","mods":[
        {"id":"SocketedGemsDealMoreElementalDamageEssence1"},
        {"id":"IncreasedChillEffectSupportedUber1"},
        {"id":"SocketedSpellCriticalStrikeChanceUber1_"}]},
        "start":"a","states":{"a":{"do":["dominance"],"transitions":[{"goto":"a"}]}}}"#;
    let s = Strategy::from_json(&db, json).unwrap();
    let mut rng = Rng::seed(11);
    let (mut kept_hypo, mut kept_crit) = (0, 0);
    for _ in 0..4000 {
        let mut it = s.start_item;
        action::apply(Currency::Dominance.into(), &s.pool, &mut it, &mut rng).unwrap();
        let now = ids(&s, &db, &it, None);
        assert!(now.contains(&"SocketedGemsDealMoreElementalDamageEssence1".to_string()), "not influenced: stays");
        assert_eq!(now.len(), 2, "{now:?}");
        // The survivor moves up one tier (T3 -> T2).
        if now.contains(&"IncreasedChillEffectSupportedUber2".to_string()) {
            kept_hypo += 1;
        } else {
            assert!(now.contains(&"SocketedSpellCriticalStrikeChanceUber2".to_string()), "{now:?}");
            kept_crit += 1;
        }
    }
    assert!((kept_hypo as f64 / 4000.0 - 0.5).abs() < 0.04, "{kept_hypo} / {kept_crit}");
    // T1 elevates to the Maven version, which counts as T1 for conditions.
    let top = s.pool.lookup(&db, "SocketedSpellCriticalStrikeChanceUber3").unwrap();
    let up = s.pool.mods[top as usize].upgrade.expect("T1 has an elevated version");
    assert_eq!(s.pool.def(&db, up).id, "SocketedSpellCriticalStrikeChanceUberMaven");
    assert_eq!(s.pool.mods[up as usize].tier, 1);
}

#[test]
fn base_implicits_change_affix_limits_and_magnitudes() {
    let Some(db) = db() else { return };
    let pool = |base: &str| {
        craft_engine::pool::Pool::build(&db, base, 86, &[], None, craft_engine::rules::Rules::default()).unwrap()
    };
    // Simplex Amulet: -2 prefixes, -1 suffix, 100% increased explicit magnitudes
    // (Craft of Exile: rare 1/2, magic 0/0).
    let p = pool("Simplex Amulet");
    assert_eq!((p.max_prefix, p.max_suffix, p.magic_max_prefix, p.magic_max_suffix), (1, 2, 0, 0));
    assert_eq!(p.rare_mod_count(), &[(3, 1)], "3 affixes max: always 3 mods");
    let life = p.lookup(&db, "IncreasedLife7").unwrap();
    let s = p.mods[life as usize].stats()[0];
    assert_eq!((s.min, s.max), (200, 228), "+(100-114) life doubled");
    // Cogwork Ring: -1 prefix, +1 suffix, 25% increased suffix magnitudes (Craft of
    // Exile: rare 2/4, magic 0/2).
    let c = pool("Cogwork Ring");
    assert_eq!((c.max_prefix, c.max_suffix, c.magic_max_prefix, c.magic_max_suffix), (2, 4, 0, 2));
    let fire = c.mods[c.lookup(&db, "FireResist8").unwrap() as usize].stats()[0];
    assert_eq!((fire.min, fire.max), (57, 60), "suffix +(46-48) scaled by 25%");
    let life = c.mods[c.lookup(&db, "IncreasedLife7").unwrap() as usize].stats()[0];
    assert_eq!((life.min, life.max), (100, 114), "prefixes unchanged");
    // A normal amulet is unchanged.
    let a = pool("Onyx Amulet");
    assert_eq!((a.max_prefix, a.max_suffix, a.magic_max_prefix, a.magic_max_suffix), (3, 3, 1, 1));
}

/// The pre-optimisation mod pick (scan every rollable mod), as a reference.
fn reference_pick(pool: &craft_engine::pool::Pool, item: &Item, rng: &mut Rng, mult: &dyn Fn(usize) -> f64) -> Option<usize> {
    let open_p = item.open_prefixes(pool) > 0;
    let open_s = item.open_suffixes(pool) > 0;
    if !open_p && !open_s {
        return None;
    }
    let weights = pool.weights(item.mask);
    let eligible = |i: usize| -> f64 {
        let w = weights[i];
        let pm = &pool.mods[i];
        let open = if pm.affix == Affix::Prefix { open_p } else { open_s };
        if w == 0 || !open || pm.blocked_by(&item.groups) || craft_engine::currency::meta_blocks(pool, item, i) {
            0.0
        } else {
            w as f64 * mult(i)
        }
    };
    let total: f64 = (0..pool.n_rollable).map(eligible).sum();
    if total <= 0.0 {
        return None;
    }
    let mut r = rng.unit() * total;
    let mut pick = None;
    for i in 0..pool.n_rollable {
        let w = eligible(i);
        if w <= 0.0 {
            continue;
        }
        pick = Some(i);
        if r < w {
            break;
        }
        r -= w;
    }
    pick
}

#[test]
fn grouped_mod_picks_match_the_per_mod_scan() {
    let Some(db) = db() else { return };
    for base in ["Two-Stone Ring", "Archdemon Crown", "Vaal Regalia"] {
        let s = Strategy::from_json(
            &db,
            &format!(r#"{{"item":{{"base":"{base}","ilvl":86}},"start":"a","states":{{"a":{{"do":["alchemy"],"transitions":[{{"goto":"a"}}]}}}}}}"#),
        )
        .unwrap();
        let pool = &s.pool;
        let mut gen = Rng::seed(42);
        for _ in 0..3000 {
            // A random partial item: alchemy, then maybe annul a couple of mods.
            let mut it = s.start_item;
            action::apply(Currency::Alchemy.into(), pool, &mut it, &mut gen).unwrap();
            for _ in 0..gen.below(3) {
                let _ = action::apply(Currency::Annulment.into(), pool, &mut it, &mut gen);
            }
            // Integer picks: same RNG state, same mod.
            let seed = gen.next_u64();
            let mut a = it;
            let got = craft_engine::currency::add_random_mod(pool, &mut a, &mut Rng::seed(seed));
            let want_total: u64 = (0..pool.n_rollable)
                .map(|i| {
                    let pm = &pool.mods[i];
                    let open = if pm.affix == Affix::Prefix { it.open_prefixes(pool) > 0 } else { it.open_suffixes(pool) > 0 };
                    let ok = open && !pm.blocked_by(&it.groups) && !craft_engine::currency::meta_blocks(pool, &it, i);
                    if ok { pool.weights(it.mask)[i] as u64 } else { 0 }
                })
                .sum();
            assert_eq!(got, want_total > 0, "{base}: add_random_mod success");
            if got {
                let mut rr = Rng::seed(seed);
                let mut r = rr.below(want_total);
                let want = (0..pool.n_rollable)
                    .find(|&i| {
                        let pm = &pool.mods[i];
                        let open = if pm.affix == Affix::Prefix { it.open_prefixes(pool) > 0 } else { it.open_suffixes(pool) > 0 };
                        let ok = open && !pm.blocked_by(&it.groups) && !craft_engine::currency::meta_blocks(pool, &it, i);
                        let w = if ok { pool.weights(it.mask)[i] as u64 } else { 0 };
                        if r < w {
                            return true;
                        }
                        r -= w;
                        false
                    })
                    .unwrap();
                assert_eq!(a.mods().last().unwrap().pm as usize, want, "{base}: add_random_mod pick");
            }
            // Weighted picks (harvest-style multipliers).
            let mult = |i: usize| if pool.mods[i].htags & HarvestType::Life.bit() != 0 { 10.0 } else { 1.0 };
            let mut b = it;
            let got = craft_engine::currency::add_random_mod_weighted(pool, &mut b, &mut Rng::seed(seed), mult);
            let want = reference_pick(pool, &it, &mut Rng::seed(seed), &mult);
            assert_eq!(got.then(|| b.mods().last().unwrap().pm as usize), want, "{base}: weighted pick");
        }
    }
}

/// Alchemy once; if `cond` holds the run succeeds, otherwise it loops to the step limit.
fn step_limit_strategy(db: &Db, cond: &str) -> Strategy {
    let json = format!(
        r#"{{"item":{{"base":"Two-Stone Ring","ilvl":84}},"start":"a","max_steps":30,"states":{{
            "a":{{"do":["alchemy"],"transitions":[{{"if":{cond},"goto":"done"}},{{"goto":"trap"}}]}},
            "trap":{{"transitions":[{{"goto":"trap"}}]}},"done":{{"outcome":"ok"}}}}}}"#
    );
    Strategy::from_json(db, &json).unwrap()
}

#[test]
fn auto_stop_only_when_most_runs_hit_the_step_limit() {
    let Some(db) = db() else { return };
    // ~33% of runs hit the step limit: never stopped early.
    let s = step_limit_strategy(&db, r#"{"open_affixes":{"min":2}}"#);
    let ctl = craft_sim::Control::default();
    let r = craft_sim::simulate_with(&s, 60_000, 1, &ctl, true);
    assert_eq!(r.runs, 60_000, "stopped: {:?}", r.stopped);
    let lim = r.ends.get(&craft_engine::strategy::RunEnd::StepLimit).map_or(0, |e| e.count);
    assert!((0.28..0.38).contains(&(lim as f64 / 60_000.0)), "{lim}");
    // ~64%: stopped early, after a few hundred runs, with the reason.
    let s = step_limit_strategy(&db, r#"{"open_suffixes":{"min":1}}"#);
    let ctl = craft_sim::Control::default();
    let r = craft_sim::simulate_with(&s, 60_000, 1, &ctl, true);
    assert!(r.runs < 10_000, "ran {} runs", r.runs);
    assert!(r.stopped.as_deref().is_some_and(|w| w.contains("hit the step limit")), "{:?}", r.stopped);
}

#[test]
fn dominance_upgrade_of_a_fractured_mod_is_a_fresh_mod() {
    let Some(db) = db() else { return };
    // Craft of Exile's dominance removes the mod and adds the upgrade: not fractured.
    let json = r#"{"item":{"base":"Archdemon Crown","ilvl":84,"influences":["shaper"],"rarity":"rare","mods":[
        {"id":"IncreasedChillEffectSupportedUber1","fractured":true},
        {"id":"SocketedSpellCriticalStrikeChanceUber1_"}]},
        "start":"a","states":{"a":{"do":["dominance"],"transitions":[{"goto":"a"}]}}}"#;
    let s = Strategy::from_json(&db, json).unwrap();
    let mut rng = Rng::seed(12);
    let mut upgraded_hypo = 0;
    for _ in 0..2000 {
        let mut it = s.start_item;
        action::apply(Currency::Dominance.into(), &s.pool, &mut it, &mut rng).unwrap();
        for m in it.mods() {
            if s.pool.def(&db, m.pm).id == "IncreasedChillEffectSupportedUber2" {
                upgraded_hypo += 1;
                assert!(!m.fractured, "upgraded mod stayed fractured");
            }
        }
    }
    assert!(upgraded_hypo > 800, "{upgraded_hypo}");
}

#[test]
fn abyss_jewel_weapon_conditions_exclude_each_other() {
    // Abyss jewels have 13 dynamic tags (weapon conditions). Following the game data
    // (not Craft of Exile, which uses flat weights here): a "while dual wielding" spell
    // mod has weight 250 on a caster abyss jewel, 700 once another dual-wielding mod is
    // present, and 0 next to a two-handed one.
    let Some(db) = db() else { return };
    let weight_with = |mods: &[&str]| {
        let mods: Vec<String> = mods.iter().map(|m| format!(r#"{{"id":"{m}"}}"#)).collect();
        let json = format!(
            r#"{{"item":{{"base":"Hypnotic Eye Jewel","ilvl":84,"rarity":"rare","mods":[{}]}},
                "start":"a","states":{{"a":{{"do":["chaos"],"transitions":[{{"goto":"end"}}]}},"end":{{"outcome":"x"}}}}}}"#,
            mods.join(",")
        );
        let s = Strategy::from_json(&db, &json).unwrap();
        let j = (0..s.pool.mods.len())
            .find(|&j| s.pool.def(&db, j as u16).id == "AbyssSpellAddedFireDamageWhileDualWieldingJewel1")
            .unwrap();
        s.pool.weights(s.start_item.mask)[j]
    };
    assert_eq!(weight_with(&[]), 250);
    assert_eq!(weight_with(&["AbyssDamageOverTimeWhileDualWieldingJewel1"]), 700);
    assert_eq!(weight_with(&["AbyssDamageOverTimeWhileWieldingTwoHandedWeaponJewel1"]), 0);
}
