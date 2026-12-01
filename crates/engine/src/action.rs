//! Crafting actions: basic currency orbs plus harvest crafts.
//!
//! Harvest mechanics follow Craft of Exile's simulator:
//! * **Reforge [type]**: remove non-fractured mods, make the item rare, roll one mod of the type,
//!   then roll the usual rare mod count. The result is always rare (Craft of Exile beta).
//! * **Reforge+ [type]**: as Reforge, and mods of the type are 10x as likely
//!   for the remaining rolls.
//! * **Reforge keeping prefixes/suffixes**: keep one side, reroll the other up
//!   to the usual mod count.
//! * **Reforge more/less likely**: a normal rare reroll (random mod count) where
//!   mod types the item had are 10x / 0.1x as likely.
//! * **Resistance swaps**: a fire/cold/lightning resistance mod becomes the
//!   same tier of another element.
//! * **Augment [type]**: add a mod of the type, then remove another random mod
//!   (non-influenced items only).
//! * **High-tier** (legacy): add mods only from the best half of each mod's tiers
//!   available at the item level (normal → magic with 1 or 2 mods, magic →
//!   rare adding 2, 3 or 4 mods).

use crate::currency::{self, add_random_mod_weighted, ApplyResult, Currency, N_CURRENCY};
use crate::item::{roll_mod, Item, Rarity};
use crate::pool::Pool;
use crate::rng::Rng;
use serde::Deserialize;
use std::fmt;
use std::str::FromStr;

/// Harvest mod types, in the order of `pool::HARVEST_TAGS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HarvestType {
    Attack,
    Attribute,
    Caster,
    Chaos,
    Cold,
    Critical,
    Defences,
    Drop,
    Elemental,
    Fire,
    Life,
    Lightning,
    Mana,
    Minion,
    Physical,
    Speed,
}

impl HarvestType {
    pub const ALL: [HarvestType; 16] = [
        HarvestType::Attack,
        HarvestType::Attribute,
        HarvestType::Caster,
        HarvestType::Chaos,
        HarvestType::Cold,
        HarvestType::Critical,
        HarvestType::Defences,
        HarvestType::Drop,
        HarvestType::Elemental,
        HarvestType::Fire,
        HarvestType::Life,
        HarvestType::Lightning,
        HarvestType::Mana,
        HarvestType::Minion,
        HarvestType::Physical,
        HarvestType::Speed,
    ];
    #[inline]
    pub fn bit(self) -> u16 {
        1 << self as u16
    }
    pub fn key(self) -> &'static str {
        crate::pool::HARVEST_TAGS[self as usize]
    }
    pub fn label(self) -> &'static str {
        match self {
            HarvestType::Attack => "Attack",
            HarvestType::Attribute => "Attribute",
            HarvestType::Caster => "Caster",
            HarvestType::Chaos => "Chaos",
            HarvestType::Cold => "Cold",
            HarvestType::Critical => "Critical",
            HarvestType::Defences => "Defence",
            HarvestType::Drop => "Drop",
            HarvestType::Elemental => "Elemental",
            HarvestType::Fire => "Fire",
            HarvestType::Life => "Life",
            HarvestType::Lightning => "Lightning",
            HarvestType::Mana => "Mana",
            HarvestType::Minion => "Minion",
            HarvestType::Physical => "Physical",
            HarvestType::Speed => "Speed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Element {
    Fire,
    Cold,
    Lightning,
}

impl Element {
    pub const ALL: [Element; 3] = [Element::Fire, Element::Cold, Element::Lightning];
    fn key(self) -> &'static str {
        match self {
            Element::Fire => "fire",
            Element::Cold => "cold",
            Element::Lightning => "lightning",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Element::Fire => "Fire",
            Element::Cold => "Cold",
            Element::Lightning => "Lightning",
        }
    }
    /// RePoE mod type of the plain single-element resistance mod.
    fn mod_type(self) -> &'static str {
        match self {
            Element::Fire => "FireResistance",
            Element::Cold => "ColdResistance",
            Element::Lightning => "LightningResistance",
        }
    }
}

/// High-tier harvest crafts: (from rarity, to rarity, mods added).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HighTier {
    NormalMagic1,
    NormalMagic2,
    MagicRare2,
    MagicRare3,
    MagicRare4,
}

impl HighTier {
    pub const ALL: [HighTier; 5] =
        [HighTier::NormalMagic1, HighTier::NormalMagic2, HighTier::MagicRare2, HighTier::MagicRare3, HighTier::MagicRare4];
    fn spec(self) -> (Rarity, Rarity, usize) {
        match self {
            HighTier::NormalMagic1 => (Rarity::Normal, Rarity::Magic, 1),
            HighTier::NormalMagic2 => (Rarity::Normal, Rarity::Magic, 2),
            HighTier::MagicRare2 => (Rarity::Magic, Rarity::Rare, 2),
            HighTier::MagicRare3 => (Rarity::Magic, Rarity::Rare, 3),
            HighTier::MagicRare4 => (Rarity::Magic, Rarity::Rare, 4),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Harvest {
    Reforge(HarvestType),
    ReforgePlus(HarvestType),
    KeepPrefixes,
    KeepSuffixes,
    MoreLikely,
    LessLikely,
    Resist(Element, Element),
    HighTier(HighTier),
    /// Add a mod of the type, then remove another random mod (non-influenced items).
    Augment(HarvestType),
}

impl Harvest {
    /// Crafts that aren't in the game's current harvest craft list
    /// (HarvestCraftOptions via poewiki); kept because Craft of Exile simulates them.
    pub fn is_legacy(self) -> bool {
        matches!(self, Harvest::ReforgePlus(_) | Harvest::KeepPrefixes | Harvest::KeepSuffixes | Harvest::HighTier(_))
    }
}

/// Types that have an Augment craft in the game.
pub const AUGMENT_TYPES: [HarvestType; 11] = [
    HarvestType::Attack,
    HarvestType::Caster,
    HarvestType::Chaos,
    HarvestType::Cold,
    HarvestType::Critical,
    HarvestType::Defences,
    HarvestType::Fire,
    HarvestType::Life,
    HarvestType::Lightning,
    HarvestType::Physical,
    HarvestType::Speed,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    Orb(Currency),
    Harvest(Harvest),
    /// A crafting bench mod: slot into `Pool::bench_slots`, which the strategy fills
    /// from `"bench:<ModId>"` names.
    Bench(u8),
    /// Crafting bench: remove all crafted mods.
    RemoveCrafted,
    /// An essence: slot into `Pool::essence_slots` (`"essence:<Name>"`).
    Essence(u8),
    /// A resonator with 1-4 fossils: slot into `Pool::fossil_slots` (`"fossil:<A>+<B>"`).
    Fossil(u8),
}

/// Bench crafts one strategy can use.
pub const MAX_BENCH: usize = 16;

const N_HARVEST: usize = 16 + 16 + 4 + 6 + 5 + AUGMENT_TYPES.len();
const BENCH_BASE: usize = N_CURRENCY + N_HARVEST;

/// Number of distinct actions (orbs, harvest crafts, bench slots): size of usage/price arrays.
const ESSENCE_BASE: usize = BENCH_BASE + MAX_BENCH + 1;
const FOSSIL_BASE: usize = ESSENCE_BASE + MAX_BENCH;
pub const N_ACTIONS: usize = FOSSIL_BASE + MAX_BENCH;

const RESIST_PAIRS: [(Element, Element); 6] = [
    (Element::Fire, Element::Cold),
    (Element::Fire, Element::Lightning),
    (Element::Cold, Element::Fire),
    (Element::Cold, Element::Lightning),
    (Element::Lightning, Element::Fire),
    (Element::Lightning, Element::Cold),
];

impl Action {
    pub fn index(self) -> usize {
        match self {
            Action::Orb(c) => c.index(),
            Action::Harvest(h) => {
                N_CURRENCY
                    + match h {
                        Harvest::Reforge(t) => t as usize,
                        Harvest::ReforgePlus(t) => 16 + t as usize,
                        Harvest::KeepPrefixes => 32,
                        Harvest::KeepSuffixes => 33,
                        Harvest::MoreLikely => 34,
                        Harvest::LessLikely => 35,
                        Harvest::Resist(a, b) => 36 + RESIST_PAIRS.iter().position(|p| *p == (a, b)).unwrap(),
                        Harvest::HighTier(t) => 42 + t as usize,
                        Harvest::Augment(t) => {
                            47 + AUGMENT_TYPES.iter().position(|x| *x == t).expect("type has an Augment craft")
                        }
                    }
            }
            Action::Bench(k) => BENCH_BASE + k as usize,
            Action::RemoveCrafted => BENCH_BASE + MAX_BENCH,
            Action::Essence(k) => ESSENCE_BASE + k as usize,
            Action::Fossil(k) => FOSSIL_BASE + k as usize,
        }
    }

    pub fn from_index(i: usize) -> Action {
        if i < N_CURRENCY {
            return Action::Orb(Currency::ALL[i]);
        }
        if i >= FOSSIL_BASE {
            return Action::Fossil((i - FOSSIL_BASE) as u8);
        }
        if i >= ESSENCE_BASE {
            return Action::Essence((i - ESSENCE_BASE) as u8);
        }
        if i >= BENCH_BASE {
            let k = i - BENCH_BASE;
            return if k < MAX_BENCH { Action::Bench(k as u8) } else { Action::RemoveCrafted };
        }
        let k = i - N_CURRENCY;
        Action::Harvest(match k {
            0..=15 => Harvest::Reforge(HarvestType::ALL[k]),
            16..=31 => Harvest::ReforgePlus(HarvestType::ALL[k - 16]),
            32 => Harvest::KeepPrefixes,
            33 => Harvest::KeepSuffixes,
            34 => Harvest::MoreLikely,
            35 => Harvest::LessLikely,
            36..=41 => {
                let (a, b) = RESIST_PAIRS[k - 36];
                Harvest::Resist(a, b)
            }
            42..=46 => Harvest::HighTier(HighTier::ALL[k - 42]),
            _ => Harvest::Augment(AUGMENT_TYPES[k - 47]),
        })
    }

    pub fn all() -> impl Iterator<Item = Action> {
        (0..N_ACTIONS).map(Action::from_index)
    }

    pub fn is_harvest(self) -> bool {
        matches!(self, Action::Harvest(_))
    }

    /// Stable JSON name (orbs keep their old names).
    pub fn name(self) -> String {
        match self {
            Action::Orb(c) => c.name().to_string(),
            Action::Harvest(h) => match h {
                Harvest::Reforge(t) => format!("harvest_reforge_{}", t.key()),
                Harvest::ReforgePlus(t) => format!("harvest_reforge_plus_{}", t.key()),
                Harvest::KeepPrefixes => "harvest_reforge_keep_prefixes".into(),
                Harvest::KeepSuffixes => "harvest_reforge_keep_suffixes".into(),
                Harvest::MoreLikely => "harvest_reforge_more_likely".into(),
                Harvest::LessLikely => "harvest_reforge_less_likely".into(),
                Harvest::Resist(a, b) => format!("harvest_{}_to_{}", a.key(), b.key()),
                Harvest::HighTier(t) => match t {
                    HighTier::NormalMagic1 => "harvest_high_tier_normal_to_magic_1".into(),
                    HighTier::NormalMagic2 => "harvest_high_tier_normal_to_magic_2".into(),
                    HighTier::MagicRare2 => "harvest_high_tier_magic_to_rare_2".into(),
                    HighTier::MagicRare3 => "harvest_high_tier_magic_to_rare_3".into(),
                    HighTier::MagicRare4 => "harvest_high_tier_magic_to_rare_4".into(),
                },
                Harvest::Augment(t) => format!("harvest_augment_{}", t.key()),
            },
            // Strategies name bench crafts "bench:<ModId>" (see `Strategy::action_name`).
            Action::Bench(k) => format!("bench_{k}"),
            Action::Essence(k) => format!("essence_{k}"),
            Action::Fossil(k) => format!("fossil_{k}"),
            Action::RemoveCrafted => "remove_crafted".into(),
        }
    }

    /// Human-readable name for the UI.
    pub fn label(self) -> String {
        match self {
            Action::Orb(c) => c.name().to_string(),
            Action::Harvest(h) => match h {
                Harvest::Reforge(t) => format!("Reforge {}", t.label()),
                Harvest::ReforgePlus(t) => format!("Reforge {}+ (more common)", t.label()),
                Harvest::KeepPrefixes => "Reforge keeping prefixes".into(),
                Harvest::KeepSuffixes => "Reforge keeping suffixes".into(),
                Harvest::MoreLikely => "Reforge, same mod types more likely".into(),
                Harvest::LessLikely => "Reforge, same mod types less likely".into(),
                Harvest::Resist(a, b) => format!("{} → {} resistance", a.label(), b.label()),
                Harvest::HighTier(t) => {
                    let (from, to, n) = t.spec();
                    format!(
                        "High-tier: {:?} → {:?} ({n} mod{})",
                        from,
                        to,
                        if n == 1 { "" } else { "s" }
                    )
                    .to_lowercase()
                    .replacen("high-tier", "High-tier", 1)
                }
                Harvest::Augment(t) => format!("Augment {} (add, remove another)", t.label()),
            },
            Action::Bench(k) => format!("Bench craft #{k}"),
            Action::Essence(k) => format!("Essence #{k}"),
            Action::Fossil(k) => format!("Fossils #{k}"),
            Action::RemoveCrafted => "Remove crafted mods".into(),
        }
    }

    /// UI grouping.
    pub fn group(self) -> &'static str {
        match self {
            Action::Orb(_) => "Currency",
            Action::Harvest(Harvest::Reforge(_)) => "Harvest: Reforge",
            Action::Harvest(Harvest::MoreLikely | Harvest::LessLikely) => "Harvest: Reforge more/less likely",
            Action::Harvest(Harvest::Resist(..)) => "Harvest: change resistance",
            Action::Harvest(Harvest::Augment(_)) => "Harvest: Augment (needs Sacred Lifeforce)",
            Action::Harvest(_) => "Harvest: legacy (not in current game data)",
            Action::Bench(_) | Action::RemoveCrafted => "Crafting bench",
            Action::Essence(_) => "Essences",
            Action::Fossil(_) => "Fossils",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

impl From<Currency> for Action {
    fn from(c: Currency) -> Action {
        Action::Orb(c)
    }
}

impl FromStr for Action {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if let Ok(c) = s.parse::<Currency>() {
            return Ok(Action::Orb(c));
        }
        let l = s.to_ascii_lowercase();
        Action::all().find(|a| a.name() == l).ok_or_else(|| format!("unknown action '{s}'"))
    }
}

impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Check whether `a` can be applied, without changing the item.
pub fn check(a: Action, pool: &Pool, item: &Item) -> ApplyResult {
    match a {
        Action::Orb(c) => currency::check(c, pool, item),
        Action::Bench(k) => bench_check(pool, item, k),
        Action::Essence(k) => essence_check(pool, item, k),
        Action::Fossil(_) => reroll_check(item, true),
        Action::RemoveCrafted => {
            if pool.bench_remove.is_none() {
                Err("the bench can't remove crafted mods from this item")
            } else if item.n_crafted == 0 {
                Err("no crafted mod to remove")
            } else {
                Ok(())
            }
        }
        Action::Harvest(h) => match h {
            Harvest::HighTier(t) => {
                let (from, _, _) = t.spec();
                if item.rarity != from {
                    return Err(match from {
                        Rarity::Normal => "item must be normal",
                        _ => "item must be magic",
                    });
                }
                Ok(())
            }
            _ => {
                if item.rarity == Rarity::Normal {
                    Err("item must be magic or rare")
                } else {
                    Ok(())
                }
            }
        },
    }
}

/// Apply an action. On error the item is unchanged.
pub fn apply(a: Action, pool: &Pool, item: &mut Item, rng: &mut Rng) -> ApplyResult {
    let h = match a {
        Action::Harvest(h) => h,
        Action::Orb(c) => return currency::apply(c, pool, item, rng),
        Action::Bench(k) => return bench_apply(pool, item, rng, k),
        Action::Essence(k) => return essence_apply(pool, item, rng, k),
        Action::Fossil(k) => return fossil_apply(pool, item, rng, k),
        Action::RemoveCrafted => {
            check(a, pool, item)?;
            item.retain(pool, |m| !pool.mods[m.pm as usize].crafted);
            return Ok(());
        }
    };
    check(a, pool, item)?;
    let count_dist = |item: &Item| -> &[(u8, u32)] {
        if item.rarity == Rarity::Magic {
            &pool.rules.magic_mod_count
        } else {
            pool.rare_mod_count()
        }
    };
    match h {
        Harvest::Reforge(t) | Harvest::ReforgePlus(t) => {
            let mut it = *item;
            it.clear_changeable(pool, rng, true);
            // "Reforge a Rare item": the result is always rare (Craft of Exile beta).
            it.rarity = Rarity::Rare;
            let n = rng.weighted(count_dist(&it)) as usize;
            if !add_random_mod_weighted(pool, &mut it, rng, |i| (pool.mods[i].htags & t.bit() != 0) as u8 as f64) {
                return Err("no mod of that type can roll on this item");
            }
            let boost = matches!(h, Harvest::ReforgePlus(_));
            while it.len() < n {
                let ok = add_random_mod_weighted(pool, &mut it, rng, |i| {
                    if boost && pool.mods[i].htags & t.bit() != 0 {
                        10.0
                    } else {
                        1.0
                    }
                });
                if !ok {
                    break;
                }
            }
            *item = it;
        }
        Harvest::KeepPrefixes | Harvest::KeepSuffixes => {
            let keep = if h == Harvest::KeepPrefixes { craft_data::Affix::Prefix } else { craft_data::Affix::Suffix };
            let mut it = *item;
            it.retain(pool, |m| m.fractured || pool.mods[m.pm as usize].affix == keep);
            let n = rng.weighted(count_dist(&it)) as usize;
            while it.len() < n {
                if !add_random_mod_weighted(pool, &mut it, rng, |i| (pool.mods[i].affix != keep) as u8 as f64) {
                    break;
                }
            }
            *item = it;
        }
        Harvest::MoreLikely | Harvest::LessLikely => {
            let mult = if h == Harvest::MoreLikely { 10.0 } else { 0.1 };
            // "Same mod type" = same RePoE `type`, i.e. any tier of a mod the item had.
            // (A fixed array, not a set: this runs on every step.)
            let mut old = [u32::MAX; crate::item::MAX_MODS];
            let mut n_old = 0;
            for m in item.mods().iter().filter(|m| !m.fractured) {
                old[n_old] = pool.mods[m.pm as usize].mod_type;
                n_old += 1;
            }
            let old_types = &old[..n_old];
            let type_of = |i: usize| pool.mods[i].mod_type;
            // A normal rare reroll (random mod count), with old mod types re-weighted
            // (Craft of Exile beta; the classic simulator kept the old mod count).
            let mut it = *item;
            it.clear_changeable(pool, rng, false);
            it.rarity = Rarity::Rare;
            let n = rng.weighted(pool.rare_mod_count()) as usize;
            while it.len() < n {
                let ok = add_random_mod_weighted(pool, &mut it, rng, |i| {
                    if old_types.contains(&type_of(i)) {
                        mult
                    } else {
                        1.0
                    }
                });
                if !ok {
                    break;
                }
            }
            *item = it;
        }
        Harvest::Resist(from, to) => {
            let from_ty = pool.type_id(from.mod_type());
            // Candidates: non-fractured mods of the source element whose converted
            // mod wouldn't conflict with the item's other mods (Craft of Exile beta).
            let cands: Vec<(usize, u16)> = (0..item.len())
                .filter_map(|k| {
                    let m = item.mods()[k];
                    if m.fractured || Some(pool.mods[m.pm as usize].mod_type) != from_ty {
                        return None;
                    }
                    let target = resist_target(pool, m.pm, to)?;
                    let mut others = *item;
                    others.remove_at(k, pool);
                    (!pool.mods[target as usize].blocked_by(&others.groups)).then_some((k, target))
                })
                .collect();
            if cands.is_empty() {
                return Err("no resistance mod of that element can be changed");
            }
            let (k, target) = cands[rng.below(cands.len() as u64) as usize];
            let mut mods: Vec<_> = item.mods().to_vec();
            mods[k] = roll_mod(pool, target, rng);
            let mut it = Item::new(item.rarity);
            for m in mods {
                it.push(pool, m);
            }
            *item = it;
        }
        Harvest::Augment(t) => {
            if !pool.influences.is_empty() {
                return Err("augment needs a non-influenced item");
            }
            let before = item.len();
            let mut it = *item;
            if !add_random_mod_weighted(pool, &mut it, rng, |i| (pool.mods[i].htags & t.bit() != 0) as u8 as f64) {
                return Err("no room for a mod of that type");
            }
            // Annul another mod (not the one just added), respecting meta-crafts.
            if !currency::annul_among(pool, &mut it, rng, before) {
                return Err("no other mod to remove");
            }
            *item = it;
        }
        Harvest::HighTier(t) => {
            let (_, to, n) = t.spec();
            let mut it = *item;
            it.rarity = to;
            let best_half = |i: usize| {
                let pm = &pool.mods[i];
                (pm.avail_rank as u32 <= (pm.avail_count as u32).div_ceil(2)) as u8 as f64
            };
            for _ in 0..n {
                if !add_random_mod_weighted(pool, &mut it, rng, best_half) {
                    break;
                }
            }
            *item = it;
        }
    }
    Ok(())
}


/// The mod a resistance swap turns `pm` into: the target element's mod of the
/// same tier (or the closest tier available), on the same affix side.
pub fn resist_target(pool: &Pool, pm: u16, to: Element) -> Option<u16> {
    let old = &pool.mods[pm as usize];
    let to_ty = pool.type_id(to.mod_type())?;
    (0..pool.n_rollable)
        .filter(|&i| pool.mods[i].mod_type == to_ty && pool.mods[i].affix == old.affix)
        .min_by_key(|&i| (pool.mods[i].tier as i32 - old.tier as i32).abs() * 2 + (pool.mods[i].tier < old.tier) as i32)
        .map(|i| i as u16)
}

impl Element {
    /// RePoE type name of the plain resistance mod for this element.
    pub fn resist_type(self) -> &'static str {
        self.mod_type()
    }
}


/// Crafting bench rules, as in Craft of Exile: one crafted mod (three with
/// "Can have up to 3 Crafted Modifiers"); with the limit at one, an existing crafted
/// mod is removed first. A normal item becomes magic. Fails without room on the
/// mod's side or when the mod conflicts with one on the item.
fn bench_check(pool: &Pool, item: &Item, k: u8) -> ApplyResult {
    let Some(&pm) = pool.bench_slots.get(k as usize) else {
        return Err("unknown bench craft");
    };
    let mut it = *item;
    bench_prepare(pool, &mut it)?;
    bench_room(pool, &it, pm)
}

fn bench_limit(item: &Item) -> u8 {
    if item.flags & crate::pool::meta::MULTIMOD != 0 {
        3
    } else {
        1
    }
}

/// Whether applying a bench craft to `item` first removes its crafted mod
/// (charged as a "remove crafted mods" craft).
pub fn bench_replaces(item: &Item) -> bool {
    bench_limit(item) == 1 && item.n_crafted > 0
}

fn bench_prepare(pool: &Pool, it: &mut Item) -> ApplyResult {
    if bench_replaces(it) {
        it.retain(pool, |m| !pool.mods[m.pm as usize].crafted);
    }
    if it.n_crafted >= bench_limit(it) {
        return Err("item already has the maximum number of crafted mods");
    }
    if it.rarity == Rarity::Normal {
        it.rarity = Rarity::Magic;
    }
    Ok(())
}

fn bench_room(pool: &Pool, it: &Item, pm: u16) -> ApplyResult {
    let m = &pool.mods[pm as usize];
    let open = match m.affix {
        craft_data::Affix::Prefix => it.open_prefixes(pool),
        craft_data::Affix::Suffix => it.open_suffixes(pool),
    };
    if open == 0 {
        return Err("no room for the crafted mod");
    }
    if m.blocked_by(&it.groups) {
        return Err("the crafted mod conflicts with a mod on the item");
    }
    Ok(())
}

fn bench_apply(pool: &Pool, item: &mut Item, rng: &mut Rng, k: u8) -> ApplyResult {
    let &pm = pool.bench_slots.get(k as usize).ok_or("unknown bench craft")?;
    let mut it = *item;
    bench_prepare(pool, &mut it)?;
    bench_room(pool, &it, pm)?;
    it.push(pool, roll_mod(pool, pm, rng));
    *item = it;
    Ok(())
}


/// Essences and fossils can't be used on an item with a meta-craft (Craft of
/// Exile's `no_metamods` constraint). Rarity follows the game, which Craft of Exile
/// doesn't check: never magic; essences below Shrieking only on normal items.
fn reroll_check(item: &Item, rare_ok: bool) -> ApplyResult {
    if item.flags != 0 {
        return Err("can't be used on an item with a meta-craft");
    }
    match item.rarity {
        Rarity::Magic => Err("item must be normal or rare"),
        Rarity::Rare if !rare_ok => Err("only Shrieking, Deafening and special essences can reforge a rare item"),
        _ => Ok(()),
    }
}

fn essence_check(pool: &Pool, item: &Item, k: u8) -> ApplyResult {
    let &(_, rare_ok) = pool.essence_slots.get(k as usize).ok_or("unknown essence")?;
    reroll_check(item, rare_ok)
}

/// Essence, as in Craft of Exile: the essence mod must not conflict with what a
/// reroll keeps; the item becomes rare with the usual mod count, the essence mod
/// included.
fn essence_apply(pool: &Pool, item: &mut Item, rng: &mut Rng, k: u8) -> ApplyResult {
    let &(pm, _) = pool.essence_slots.get(k as usize).ok_or("unknown essence")?;
    essence_check(pool, item, k)?;
    let mut it = *item;
    it.clear_changeable(pool, rng, true);
    let m = &pool.mods[pm as usize];
    if m.blocked_by(&it.groups) {
        return Err("a similar mod is already present");
    }
    it.rarity = Rarity::Rare;
    let open = match m.affix {
        craft_data::Affix::Prefix => it.open_prefixes(pool),
        craft_data::Affix::Suffix => it.open_suffixes(pool),
    };
    if open == 0 {
        return Err("no room for the essence mod");
    }
    let n = rng.weighted(pool.rare_mod_count()) as usize;
    it.push(pool, roll_mod(pool, pm, rng));
    while it.len() < n {
        if !currency::add_random_mod(pool, &mut it, rng) {
            break;
        }
    }
    *item = it;
    Ok(())
}

/// Fossils, as in Craft of Exile: reroll as a rare (full side locks only), with
/// each mod's weight multiplied by the fossils' tag effects.
fn fossil_apply(pool: &Pool, item: &mut Item, rng: &mut Rng, k: u8) -> ApplyResult {
    let mult = pool.fossil_slots.get(k as usize).ok_or("unknown fossil combination")?;
    reroll_check(item, true)?;
    let mut it = *item;
    it.clear_changeable(pool, rng, false);
    it.rarity = Rarity::Rare;
    let n = rng.weighted(pool.rare_mod_count()) as usize;
    while it.len() < n {
        if !add_random_mod_weighted(pool, &mut it, rng, |i| mult[i]) {
            break;
        }
    }
    *item = it;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn index_roundtrip_and_names_unique() {
        let mut names = HashSet::new();
        for i in 0..N_ACTIONS {
            let a = Action::from_index(i);
            assert_eq!(a.index(), i);
            assert!(names.insert(a.name()), "duplicate name {}", a.name());
            assert_eq!(a.name().parse::<Action>().unwrap(), a);
        }
        assert_eq!("alt".parse::<Action>().unwrap(), Action::Orb(Currency::Alteration));
    }
}
