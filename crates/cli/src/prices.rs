//! Currency prices from poe.ninja, cached in a file and refreshed only on request.
//!
//! Prices are in chaos. The file lives in the user's data directory
//! (e.g. `~/.local/share/craftinator/poe-ninja-prices.json`).

use anyhow::{anyhow, bail, Context, Result};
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
    }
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
