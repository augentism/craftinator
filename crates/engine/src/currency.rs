//! Basic PoE1 currency orbs.

use crate::item::{reroll_values, roll_mod, Item, Rarity};
use crate::pool::Pool;
use crate::rng::Rng;
use craft_data::Affix;
use serde::Deserialize;
use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Currency {
    Transmutation,
    Augmentation,
    Alteration,
    Regal,
    Alchemy,
    Chaos,
    Exalted,
    Scouring,
    Annulment,
    Divine,
}

pub const N_CURRENCY: usize = 10;

impl Currency {
    pub const ALL: [Currency; N_CURRENCY] = [
        Currency::Transmutation,
        Currency::Augmentation,
        Currency::Alteration,
        Currency::Regal,
        Currency::Alchemy,
        Currency::Chaos,
        Currency::Exalted,
        Currency::Scouring,
        Currency::Annulment,
        Currency::Divine,
    ];

    #[inline]
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Currency::Transmutation => "transmutation",
            Currency::Augmentation => "augmentation",
            Currency::Alteration => "alteration",
            Currency::Regal => "regal",
            Currency::Alchemy => "alchemy",
            Currency::Chaos => "chaos",
            Currency::Exalted => "exalted",
            Currency::Scouring => "scouring",
            Currency::Annulment => "annulment",
            Currency::Divine => "divine",
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Currency {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "transmutation" | "transmute" | "trans" => Currency::Transmutation,
            "augmentation" | "augment" | "aug" => Currency::Augmentation,
            "alteration" | "alt" => Currency::Alteration,
            "regal" => Currency::Regal,
            "alchemy" | "alch" => Currency::Alchemy,
            "chaos" => Currency::Chaos,
            "exalted" | "exalt" | "ex" => Currency::Exalted,
            "scouring" | "scour" => Currency::Scouring,
            "annulment" | "annul" => Currency::Annulment,
            "divine" | "div" => Currency::Divine,
            _ => return Err(format!("unknown currency '{s}'")),
        })
    }
}

impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

pub type ApplyResult = Result<(), &'static str>;

fn need(item: &Item, r: Rarity) -> ApplyResult {
    if item.rarity == r {
        Ok(())
    } else {
        Err(match r {
            Rarity::Normal => "item must be normal",
            Rarity::Magic => "item must be magic",
            Rarity::Rare => "item must be rare",
        })
    }
}

fn has_room(pool: &Pool, item: &Item) -> ApplyResult {
    if item.open_prefixes(pool) > 0 || item.open_suffixes(pool) > 0 {
        Ok(())
    } else {
        Err("no open affix")
    }
}

/// Check whether `c` can be applied to `item`, without changing it.
pub fn check(c: Currency, pool: &Pool, item: &Item) -> ApplyResult {
    match c {
        Currency::Transmutation | Currency::Alchemy => need(item, Rarity::Normal),
        Currency::Alteration | Currency::Regal => need(item, Rarity::Magic),
        Currency::Augmentation => need(item, Rarity::Magic).and_then(|_| has_room(pool, item)),
        Currency::Chaos => need(item, Rarity::Rare),
        Currency::Exalted => need(item, Rarity::Rare).and_then(|_| has_room(pool, item)),
        Currency::Scouring | Currency::Divine => {
            if item.rarity == Rarity::Normal {
                Err("item must be magic or rare")
            } else {
                Ok(())
            }
        }
        Currency::Annulment => {
            if item.rarity == Rarity::Normal {
                Err("item must be magic or rare")
            } else if item.mods().iter().all(|m| m.fractured) {
                Err("no removable mod")
            } else {
                Ok(())
            }
        }
    }
}

/// Apply a currency. On error the item is unchanged.
pub fn apply(c: Currency, pool: &Pool, item: &mut Item, rng: &mut Rng) -> ApplyResult {
    check(c, pool, item)?;
    match c {
        Currency::Transmutation => {
            item.rarity = Rarity::Magic;
            fill_to(pool, item, rng, &pool.rules.magic_mod_count);
        }
        Currency::Alteration => {
            item.clear_unfractured(pool);
            fill_to(pool, item, rng, &pool.rules.magic_mod_count);
        }
        Currency::Augmentation | Currency::Exalted => {
            if !add_random_mod(pool, item, rng) {
                return Err("no eligible mod to add");
            }
        }
        Currency::Regal => {
            item.rarity = Rarity::Rare;
            add_random_mod(pool, item, rng);
        }
        Currency::Alchemy => {
            item.rarity = Rarity::Rare;
            fill_to(pool, item, rng, pool.rare_mod_count());
        }
        Currency::Chaos => {
            item.clear_unfractured(pool);
            fill_to(pool, item, rng, pool.rare_mod_count());
        }
        Currency::Scouring => scour(pool, item),
        Currency::Annulment => {
            let removable = item.mods().iter().filter(|m| !m.fractured).count();
            let mut k = rng.below(removable as u64) as usize;
            let idx = item
                .mods()
                .iter()
                .position(|m| {
                    if m.fractured {
                        return false;
                    }
                    if k == 0 {
                        return true;
                    }
                    k -= 1;
                    false
                })
                .expect("removable mod exists");
            item.remove_at(idx, pool);
        }
        Currency::Divine => {
            for m in item.mods_mut() {
                if !m.fractured {
                    reroll_values(pool, m, rng);
                }
            }
        }
    }
    Ok(())
}

/// Remove all non-fractured mods. With no mods left the item becomes normal.
pub fn scour(pool: &Pool, item: &mut Item) {
    item.clear_unfractured(pool);
    if item.is_empty() {
        item.rarity = Rarity::Normal;
    }
}

/// Roll a target mod count and add mods until the item has that many.
fn fill_to(pool: &Pool, item: &mut Item, rng: &mut Rng, dist: &[(u8, u32)]) {
    let n = rng.weighted(dist) as usize;
    while item.len() < n {
        if !add_random_mod(pool, item, rng) {
            break;
        }
    }
}

/// Add one random mod respecting affix caps, mod groups and current tag
/// weights. Returns false when nothing can be added.
pub fn add_random_mod(pool: &Pool, item: &mut Item, rng: &mut Rng) -> bool {
    let open_p = item.open_prefixes(pool) > 0;
    let open_s = item.open_suffixes(pool) > 0;
    if !open_p && !open_s {
        return false;
    }
    let weights = pool.weights(item.mask);
    let eligible = |i: usize| {
        let w = weights[i];
        if w == 0 {
            return 0;
        }
        let pm = &pool.mods[i];
        let open = match pm.affix {
            Affix::Prefix => open_p,
            Affix::Suffix => open_s,
        };
        if !open || pm.blocked_by(&item.groups) {
            0
        } else {
            w as u64
        }
    };
    let total: u64 = (0..pool.mods.len()).map(eligible).sum();
    if total == 0 {
        return false;
    }
    let mut r = rng.below(total);
    let mut pick = 0;
    for i in 0..pool.mods.len() {
        let w = eligible(i);
        if r < w {
            pick = i;
            break;
        }
        r -= w;
    }
    let rm = roll_mod(pool, pick as u16, rng);
    item.push(pool, rm);
    true
}

/// Like `add_random_mod`, but each eligible mod's weight is multiplied by
/// `mult(pool mod index)`; a multiplier of 0 excludes the mod. Used by harvest
/// crafts (forced types, "more common", "more/less likely", high tiers).
pub fn add_random_mod_weighted(pool: &Pool, item: &mut Item, rng: &mut Rng, mult: impl Fn(usize) -> f64) -> bool {
    let open_p = item.open_prefixes(pool) > 0;
    let open_s = item.open_suffixes(pool) > 0;
    if !open_p && !open_s {
        return false;
    }
    let weights = pool.weights(item.mask);
    let eligible = |i: usize| -> f64 {
        let w = weights[i];
        if w == 0 {
            return 0.0;
        }
        let pm = &pool.mods[i];
        let open = match pm.affix {
            Affix::Prefix => open_p,
            Affix::Suffix => open_s,
        };
        if !open || pm.blocked_by(&item.groups) {
            0.0
        } else {
            w as f64 * mult(i)
        }
    };
    let total: f64 = (0..pool.mods.len()).map(eligible).sum();
    if total <= 0.0 {
        return false;
    }
    let mut r = rng.unit() * total;
    let mut pick = None;
    for i in 0..pool.mods.len() {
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
    let Some(pick) = pick else { return false };
    let rm = roll_mod(pool, pick as u16, rng);
    item.push(pool, rm);
    true
}
