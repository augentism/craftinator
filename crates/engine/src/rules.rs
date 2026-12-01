//! Tunable game rules. Defaults copy Craft of Exile's simulator
//! (`gameConstants.affixNumberGeneration` in its beta simulator); all of them can
//! be overridden per strategy/calc file under `"rules"`.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rules {
    /// (number of mods, weight) for transmutation / alteration results.
    pub magic_mod_count: Vec<(u8, u32)>,
    /// (number of mods, weight) for rare results (alchemy, chaos, reforges).
    /// Default: Craft of Exile's table for the item's maximum affix count.
    pub rare_mod_count: Option<Vec<(u8, u32)>>,
    /// Older name for the rare mod count of jewels; still honoured for jewels.
    pub jewel_rare_mod_count: Option<Vec<(u8, u32)>>,
    /// Override the rare affix caps (default 3/3, jewels 2/2).
    pub max_prefixes: Option<u8>,
    pub max_suffixes: Option<u8>,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            // Craft of Exile: affixNumberGeneration[2] = [.5, .5] (1 or 2 mods).
            // Also matched Craft of Exile's simulator: 50.59% ± 0.84% one-mod over 3544 alts.
            magic_mod_count: vec![(1, 1), (2, 1)],
            rare_mod_count: None,
            jewel_rare_mod_count: None,
            max_prefixes: None,
            max_suffixes: None,
        }
    }
}

/// Craft of Exile's rare mod count odds, keyed by the item's maximum number of
/// affixes (`gameConstants.affixNumberGeneration`). Counts run up to the maximum.
pub fn coe_rare_mod_count(max_affixes: u8) -> Vec<(u8, u32)> {
    match max_affixes {
        // [.6667, .25, .0833] for 4, 5, 6 mods
        6 => vec![(4, 8), (5, 3), (6, 1)],
        // [.6667, .3333] for 4, 5 mods
        5 => vec![(4, 2), (5, 1)],
        // [.65, .35] for 3, 4 mods (e.g. jewels)
        4 => vec![(3, 65), (4, 35)],
        // [.5, .5] for 1, 2 mods
        2 => vec![(1, 1), (2, 1)],
        // [1]: always the maximum
        n => vec![(n.max(1), 1)],
    }
}

impl Rules {
    /// Reject rules the engine can't run: affix caps beyond `item::MAX_MODS`, or empty /
    /// zero-weight / oversized mod count tables.
    pub fn validate(&self, max_prefix: u8, max_suffix: u8, rare: &[(u8, u32)]) -> anyhow::Result<()> {
        use crate::item::MAX_MODS;
        if max_prefix as usize + max_suffix as usize > MAX_MODS {
            anyhow::bail!("rules: max_prefixes + max_suffixes is {}, at most {MAX_MODS}", max_prefix + max_suffix);
        }
        let check = |name: &str, t: &[(u8, u32)], max: u8| -> anyhow::Result<()> {
            if t.iter().map(|x| x.1 as u64).sum::<u64>() == 0 {
                anyhow::bail!("rules: {name} needs at least one entry with a positive weight");
            }
            if let Some(&(n, _)) = t.iter().find(|x| x.0 == 0 || x.0 > max) {
                anyhow::bail!("rules: {name} has {n} mods; it must be between 1 and {max}");
            }
            Ok(())
        };
        check("magic_mod_count", &self.magic_mod_count, 2)?;
        check("rare_mod_count", rare, max_prefix + max_suffix)?;
        if let Some(j) = &self.jewel_rare_mod_count {
            check("jewel_rare_mod_count", j, max_prefix + max_suffix)?;
        }
        Ok(())
    }

    /// The rare mod count distribution for an item with these affix caps.
    pub fn rare_mod_count_for(&self, max_prefix: u8, max_suffix: u8, is_jewel: bool) -> Vec<(u8, u32)> {
        if is_jewel {
            if let Some(v) = &self.jewel_rare_mod_count {
                return v.clone();
            }
        }
        self.rare_mod_count.clone().unwrap_or_else(|| coe_rare_mod_count(max_prefix + max_suffix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coe_tables() {
        assert_eq!(coe_rare_mod_count(6), vec![(4, 8), (5, 3), (6, 1)]);
        assert_eq!(coe_rare_mod_count(4), vec![(3, 65), (4, 35)]);
        assert_eq!(coe_rare_mod_count(3), vec![(3, 1)]);
        let r = Rules::default();
        assert_eq!(r.rare_mod_count_for(2, 2, true), vec![(3, 65), (4, 35)]);
        assert_eq!(r.rare_mod_count_for(3, 3, false), vec![(4, 8), (5, 3), (6, 1)]);
    }
}
