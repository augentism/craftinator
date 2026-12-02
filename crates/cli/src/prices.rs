//! Currency prices from poe.ninja, cached in a file and refreshed only on request.
//!
//! Prices are in chaos. The file lives in the user's data directory
//! (e.g. `~/.local/share/craftinator/poe-ninja-prices.json`).

use anyhow::{anyhow, bail, Context, Result};
use craft_engine::action::{Action, Element, Harvest, HarvestType, AUGMENT_TYPES};
use craft_engine::currency::Currency;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const INDEX_URL: &str = "https://poe.ninja/poe1/api/data/index-state";
const EXCHANGE_URL: &str = "https://poe.ninja/poe1/api/economy/exchange/current/overview";
const USER_AGENT: &str = "craftinator (local PoE crafting simulator)";

pub fn default_path() -> PathBuf {
    dirs::data_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("craftinator")
        .join("poe-ninja-prices.json")
}

/// poe.ninja's name for each of our currencies.
fn ninja_name(c: Currency) -> &'static str {
    match c {
        Currency::Transmutation => "Orb of Transmutation",
        Currency::Augmentation => "Orb of Augmentation",
        Currency::Alteration => "Orb of Alteration",
        Currency::Regal => "Regal Orb",
        Currency::Alchemy => "Orb of Alchemy",
        Currency::Chaos => "Chaos Orb",
        Currency::Exalted => "Exalted Orb",
        Currency::Scouring => "Orb of Scouring",
        Currency::Annulment => "Orb of Annulment",
        Currency::Divine => "Divine Orb",
        Currency::Dominance => "Orb of Dominance",
    }
}

/// (key, poe.ninja name) of each lifeforce colour.
const LIFEFORCE: [(&str, &str); 4] = [
    ("wild", "Wild Crystallised Lifeforce"),
    ("vivid", "Vivid Crystallised Lifeforce"),
    ("primal", "Primal Crystallised Lifeforce"),
    ("sacred", "Sacred Crystallised Lifeforce"),
];

/// The game's harvest craft costs, exported by poewiki (cargo table
/// `harvest_crafting_options`, from HarvestCraftOptions.dat).
const WIKI_HARVEST_URL: &str = "https://www.poewiki.net/w/api.php?action=cargoquery\
    &tables=harvest_crafting_options&fields=id,cost_wild,cost_vivid,cost_primal,cost_sacred&limit=500&format=json";

/// Map a HarvestCraftOptions id (e.g. `ReforgeLife`, `ChangeFireToColdResist`,
/// `AugmentSpell`) to our action.
fn wiki_action(id: &str) -> Option<Action> {
    let ty = |s: &str| -> Option<HarvestType> {
        let s = if s == "Spell" { "caster" } else { s };
        HarvestType::ALL.into_iter().find(|t| t.key().eq_ignore_ascii_case(s))
    };
    let elem = |s: &str| Element::ALL.into_iter().find(|e| format!("{e:?}") == s);
    let h = match id {
        "ReforgeMoreLikely" => Harvest::MoreLikely,
        "ReforgeLessLikely" => Harvest::LessLikely,
        _ => {
            if let Some(rest) = id.strip_prefix("Reforge") {
                Harvest::Reforge(ty(rest)?)
            } else if let Some(rest) = id.strip_prefix("Augment") {
                let t = ty(rest)?;
                if !AUGMENT_TYPES.contains(&t) {
                    return None;
                }
                Harvest::Augment(t)
            } else {
                let rest = id.strip_prefix("Change").and_then(|r| r.strip_suffix("Resist"))?;
                let (a, b) = rest.split_once("To")?;
                Harvest::Resist(elem(a)?, elem(b)?)
            }
        }
    };
    Some(Action::Harvest(h))
}

/// Lifeforce cost of every harvest craft we model: action -> {wild, vivid, primal, sacred}.
fn fetch_harvest_costs() -> Result<Vec<(Action, Value)>> {
    let data = get_json(WIKI_HARVEST_URL)?;
    let rows = data["cargoquery"].as_array().ok_or_else(|| anyhow!("unexpected poewiki response"))?;
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(0.0);
    let mut out = Vec::new();
    for r in rows {
        let t = &r["title"];
        let Some(action) = t["id"].as_str().and_then(wiki_action) else { continue };
        let cost = json!({
            "wild": num(&t["cost wild"]),
            "vivid": num(&t["cost vivid"]),
            "primal": num(&t["cost primal"]),
            "sacred": num(&t["cost sacred"]),
        });
        out.push((action, cost));
    }
    if out.is_empty() {
        bail!("poewiki returned no harvest crafts we recognise");
    }
    Ok(out)
}

fn get_json(url: &str) -> Result<Value> {
    let body = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .timeout(std::time::Duration::from_secs(20))
        .call()
        .map_err(|e| anyhow!("request to poe.ninja failed: {e}"))?
        .into_string()
        .context("reading poe.ninja response")?;
    serde_json::from_str(&body).with_context(|| format!("poe.ninja returned invalid JSON from {url}"))
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The `prices` map (action name -> chaos) of a cached price file, positive entries only.
pub fn flat_prices(v: &Value) -> std::collections::HashMap<String, f64> {
    v["prices"]
        .as_object()
        .map(|o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_f64()?)).filter(|p| p.1 > 0.0)).collect())
        .unwrap_or_default()
}

pub struct PriceStore {
    path: PathBuf,
}

impl PriceStore {
    pub fn new(path: PathBuf) -> PriceStore {
        PriceStore { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The cached prices, or `null` if never fetched.
    pub fn load(&self) -> Value {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(|mut v| {
                v["path"] = json!(self.path.display().to_string());
                v
            })
            .unwrap_or(Value::Null)
    }

    /// Fetch current prices from poe.ninja for `league` (default: the current
    /// softcore challenge league), save them and return them.
    pub fn refresh(&self, league: Option<&str>) -> Result<Value> {
        let index = get_json(INDEX_URL)?;
        let leagues: Vec<String> = index["economyLeagues"]
            .as_array()
            .ok_or_else(|| anyhow!("poe.ninja index has no economyLeagues"))?
            .iter()
            .filter_map(|l| l["name"].as_str().map(str::to_string))
            .collect();
        let league = match league.filter(|l| !l.is_empty()) {
            Some(l) => l.to_string(),
            None => leagues
                .iter()
                .find(|l| !l.contains("Hardcore") && l.as_str() != "Standard" && !l.starts_with("HC"))
                .or_else(|| leagues.first())
                .cloned()
                .ok_or_else(|| anyhow!("poe.ninja lists no economy leagues"))?,
        };

        let url = format!("{EXCHANGE_URL}?league={}&type=Currency", url_encode(&league));
        let data = get_json(&url)?;
        if data["core"]["primary"].as_str() != Some("chaos") {
            bail!("poe.ninja exchange data is not priced in chaos (primary = {})", data["core"]["primary"]);
        }
        let mut id_by_name = std::collections::HashMap::new();
        for it in data["items"].as_array().into_iter().flatten() {
            if let (Some(id), Some(name)) = (it["id"].as_str(), it["name"].as_str()) {
                id_by_name.insert(name.to_string(), id.to_string());
            }
        }
        let mut value_by_id = std::collections::HashMap::new();
        for l in data["lines"].as_array().into_iter().flatten() {
            if let (Some(id), Some(v)) = (l["id"].as_str(), l["primaryValue"].as_f64()) {
                value_by_id.insert(id.to_string(), v);
            }
        }
        // Essences, fossils and resonators: other pages of the same exchange data.
        let mut extra_warn = Vec::new();
        for kind in ["Essence", "Fossil", "Resonator"] {
            let url = format!("{EXCHANGE_URL}?league={}&type={kind}", url_encode(&league));
            match get_json(&url) {
                Ok(d) => {
                    for it in d["items"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(name)) = (it["id"].as_str(), it["name"].as_str()) {
                            id_by_name.insert(name.to_string(), id.to_string());
                        }
                    }
                    for l in d["lines"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(v)) = (l["id"].as_str(), l["primaryValue"].as_f64()) {
                            value_by_id.insert(id.to_string(), v);
                        }
                    }
                }
                Err(e) => extra_warn.push(format!("{kind} prices unavailable: {e:#}")),
            }
        }

        let mut prices = Map::new();
        let mut missing = Vec::new();
        for c in Currency::ALL {
            let v = if c == Currency::Chaos {
                Some(1.0)
            } else {
                id_by_name.get(ninja_name(c)).and_then(|id| value_by_id.get(id)).copied()
            };
            match v {
                Some(v) if v > 0.0 => {
                    prices.insert(c.name().to_string(), json!(v));
                }
                _ => missing.push(c.name()),
            }
        }
        // Harvest: lifeforce prices from the same poe.ninja response, craft costs
        // (lifeforce per craft) from the game's HarvestCraftOptions table via poewiki.
        let price_of = |name: &str| id_by_name.get(name).and_then(|id| value_by_id.get(id)).copied();
        let mut lifeforce = Map::new();
        for (key, name) in LIFEFORCE {
            if let Some(v) = price_of(name) {
                lifeforce.insert(key.to_string(), json!(v));
            }
        }
        let mut warnings: Vec<String> = extra_warn;
        let mut harvest_costs = Map::new();
        match fetch_harvest_costs() {
            Ok(costs) => {
                for (action, cost) in costs {
                    let mut chaos = 0.0;
                    let mut complete = true;
                    for (key, _) in LIFEFORCE {
                        let n = cost[key].as_f64().unwrap_or(0.0);
                        if n > 0.0 {
                            match lifeforce.get(key).and_then(|v| v.as_f64()) {
                                Some(p) => chaos += n * p,
                                None => complete = false,
                            }
                        }
                    }
                    if complete && chaos > 0.0 {
                        prices.insert(action.name(), json!(chaos));
                    }
                    harvest_costs.insert(action.name(), cost);
                }
            }
            Err(e) => warnings.push(format!("harvest craft costs unavailable: {e:#}")),
        }
        // Every currency by name (bench crafts cost e.g. "Divine Orb", "Orb of Fusing").
        let mut by_name = Map::new();
        by_name.insert("Chaos Orb".into(), json!(1.0));
        for (name, id) in &id_by_name {
            if let Some(&v) = value_by_id.get(id) {
                if v > 0.0 {
                    by_name.insert(name.clone(), json!(v));
                }
            }
        }
        let divine = prices
            .get("divine")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| anyhow!("poe.ninja has no Divine Orb price for {league}"))?;
        let fetched_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let out = json!({
            "source": "poe.ninja",
            "league": league,
            "leagues": leagues,
            "fetched_at": fetched_at,
            "divine_chaos": divine,
            "prices": prices,
            "missing": missing,
            "lifeforce": lifeforce,
            "by_name": by_name,
            "harvest_costs": harvest_costs,
            "warnings": warnings,
        });

        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&out)?).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).with_context(|| format!("saving {}", self.path.display()))?;
        Ok(self.load())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_league_names() {
        assert_eq!(url_encode("Hardcore Covens"), "Hardcore%20Covens");
        assert_eq!(url_encode("Standard"), "Standard");
    }

    #[test]
    fn every_currency_has_a_ninja_name() {
        for c in Currency::ALL {
            assert!(!ninja_name(c).is_empty());
        }
    }
}

#[cfg(test)]
mod harvest_tests {
    use super::*;

    #[test]
    fn maps_wiki_ids() {
        let n = |id: &str| wiki_action(id).map(|a| a.name());
        assert_eq!(n("ReforgeLife").as_deref(), Some("harvest_reforge_life"));
        assert_eq!(n("ReforgeSpell").as_deref(), Some("harvest_reforge_caster"));
        assert_eq!(n("ReforgeDefences").as_deref(), Some("harvest_reforge_defences"));
        assert_eq!(n("ReforgeMoreLikely").as_deref(), Some("harvest_reforge_more_likely"));
        assert_eq!(n("ChangeColdToFireResist").as_deref(), Some("harvest_cold_to_fire"));
        assert_eq!(n("AugmentSpell").as_deref(), Some("harvest_augment_caster"));
        assert_eq!(n("ReforgeSupportGemRespectColour"), None);
        assert_eq!(n("RerollFossils"), None);
    }
}
