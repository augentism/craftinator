//! Human-readable formatting of items and mods.

use crate::item::{Item, RolledMod};
use crate::pool::Pool;
use craft_data::{Affix, Db};

pub fn mod_line(db: &Db, pool: &Pool, m: &RolledMod) -> String {
    let pm = &pool.mods[m.pm as usize];
    let d = &db.mods[pm.def as usize];
    let side = match pm.affix {
        Affix::Prefix => "P",
        Affix::Suffix => "S",
    };
    let vals: Vec<String> = m.values[..pm.stats().len()].iter().map(|v| v.to_string()).collect();
    format!(
        "{side} T{:<2} {}{}  [{}]  ({})",
        pm.tier,
        if m.fractured {
            "(fractured) "
        } else if pm.crafted {
            "(crafted) "
        } else {
            ""
        },
        plain(&d.text),
        vals.join(", "),
        d.id
    )
}

pub fn item_block(db: &Db, pool: &Pool, item: &Item) -> String {
    let base = &db.bases[pool.base];
    let mut s = format!("{:?} {} (ilvl {})", item.rarity, base.name, pool.ilvl);
    if !pool.influences.is_empty() {
        let inf: Vec<&str> = pool.influences.iter().map(|i| i.name()).collect();
        s.push_str(&format!(" [{}]", inf.join(", ")));
    }
    let mut mods: Vec<&RolledMod> = item.mods().iter().collect();
    mods.sort_by_key(|m| pool.mods[m.pm as usize].affix);
    for m in mods {
        s.push_str("\n    ");
        s.push_str(&mod_line(db, pool, m));
    }
    s
}

/// Mod text without RePoE's `[Id|Shown]` / `[Shown]` link markup, on one line.
pub fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        match rest[i..].find(']') {
            Some(j) => {
                let inner = &rest[i + 1..i + j];
                out.push_str(inner.rsplit('|').next().unwrap_or(inner));
                rest = &rest[i + j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.replace('\n', " / ")
}
