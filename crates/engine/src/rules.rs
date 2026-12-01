//! Tunable game rules. Defaults reflect the commonly cited PoE1 values; all of
//! them can be overridden per strategy/calc file under `"rules"`.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rules {
    /// (number of mods, weight) for transmutation / alteration results.
    pub magic_mod_count: Vec<(u8, u32)>,
    /// (number of mods, weight) for alchemy / chaos results.
    pub rare_mod_count: Vec<(u8, u32)>,
    /// Same as `rare_mod_count` but for jewels (2 prefix / 2 suffix max).
    pub jewel_rare_mod_count: Vec<(u8, u32)>,
    /// Override the rare affix caps (default 3/3, jewels 2/2).
    pub max_prefixes: Option<u8>,
    pub max_suffixes: Option<u8>,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            // 50/50 one vs two mods. Matches Craft of Exile (50.59% ± 0.84% one-mod
            // over 3544 alts on a Quicksilver Flask, 2026-11-30); not verified in game.
            magic_mod_count: vec![(1, 1), (2, 1)],
            // Widely cited: 4 mods 8/12, 5 mods 3/12, 6 mods 1/12.
            rare_mod_count: vec![(4, 8), (5, 3), (6, 1)],
            // ASSUMPTION: 3 or 4 mods, equally likely. Verify against in-game data.
            jewel_rare_mod_count: vec![(3, 1), (4, 1)],
            max_prefixes: None,
            max_suffixes: None,
        }
    }
}
