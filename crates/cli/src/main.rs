use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use craft_data::{Affix, Db, Influence};
use craft_engine::calc;
use craft_engine::cond::{Cond, CondCompiler};
use craft_engine::action::Action;
use craft_engine::currency::Currency;
use craft_engine::display::item_block;
use craft_engine::pool::Pool;
use craft_engine::rules::Rules;
use craft_engine::strategy::{parse_prices, ItemSpec, RunEnd, Strategy};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

mod coe;
mod prices;
mod serve;
mod store;

#[derive(Parser)]
#[command(name = "craftinator", about = "Fast, multi-threaded Path of Exile 1 crafting simulator")]
struct Cli {
    /// RePoE data directory (from repoe-fork.github.io).
    #[arg(long, global = true, env = "CRAFTINATOR_DATA", default_value = "repoe/data")]
    data: PathBuf,
    /// Craft of Exile data file (poec_data.json), used to import Craft of Exile exports.
    #[arg(long, global = true, env = "CRAFTINATOR_COE_DATA", default_value = "coe-data/poec_data.json")]
    coe_data: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Search base item types by name.
    Bases { query: String },
    /// List the mods that can roll on a base, with tiers, weights and odds.
    Mods {
        #[arg(long)]
        base: String,
        #[arg(long, default_value_t = 86)]
        ilvl: u32,
        /// Comma separated: shaper,elder,crusader,hunter,redeemer,warlord
        #[arg(long = "influence", value_delimiter = ',')]
        influences: Vec<String>,
        /// Only show mods whose id, type, group or text contains this.
        #[arg(long)]
        filter: Option<String>,
        /// Cluster jewel enchant (passive id or name), e.g. affliction_maximum_life.
        #[arg(long)]
        enchant: Option<String>,
    },
    /// Monte Carlo simulation of a strategy file.
    Sim {
        file: PathBuf,
        #[arg(long, default_value_t = 100_000)]
        runs: u64,
        /// RNG seed (random if omitted). Results are reproducible per seed.
        #[arg(long)]
        seed: Option<u64>,
        /// Worker threads (default: all cores).
        #[arg(long)]
        threads: Option<usize>,
        /// Print machine-readable JSON (outcomes, per-run currency, route counts).
        #[arg(long)]
        json: bool,
    },
    /// Exact odds that one currency application hits a target.
    Calc {
        file: PathBuf,
        /// Also run N Monte Carlo trials to cross-check the result.
        #[arg(long)]
        verify: Option<u64>,
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Exact expected values of a strategy (Markov chain analysis, no simulation).
    Ev { file: PathBuf },
    /// Write and rank recipes (alt/aug/regal/exalt, chaos, harvest) for an "at least N
    /// of these mods" target, by exact EV.
    Plan {
        /// Plan request: {"item": ..., "target": {"count": {"of": [...], "min": N}},
        /// "prices": ..., "base_cost": ...}. Without prices, the cached poe.ninja prices are used.
        file: PathBuf,
        /// Write every recipe as a strategy file into this folder (<id>.json).
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// Write the recommended (cheapest) recipe here.
        #[arg(long)]
        best: Option<PathBuf>,
        /// Cached poe.ninja prices file (default: <data dir>/craftinator/poe-ninja-prices.json).
        #[arg(long, env = "CRAFTINATOR_PRICES")]
        prices_file: Option<PathBuf>,
    },
    /// Convert a Craft of Exile simulator export into a strategy file.
    CoeImport {
        file: PathBuf,
        /// Write the strategy here instead of stdout.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Start the local web UI (strategy flowchart editor).
    Serve {
        #[arg(long, default_value = "127.0.0.1:7878")]
        addr: String,
        /// Folder for saved strategies (default: <Documents>/craftinator).
        #[arg(long, env = "CRAFTINATOR_STRATEGIES")]
        strategies_dir: Option<PathBuf>,
        /// Cached poe.ninja prices file (default: <data dir>/craftinator/poe-ninja-prices.json).
        #[arg(long, env = "CRAFTINATOR_PRICES")]
        prices_file: Option<PathBuf>,
        #[arg(long)]
        threads: Option<usize>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CalcFile {
    item: ItemSpec,
    action: Currency,
    target: Cond,
    #[serde(default)]
    defs: HashMap<String, Cond>,
    #[serde(default)]
    prices: HashMap<String, f64>,
    #[serde(default)]
    rules: Rules,
}

fn load_db(dir: &Path) -> Result<Db> {
    let t = Instant::now();
    let db = Db::load(dir).with_context(|| {
        format!("loading RePoE data from {} (set --data or CRAFTINATOR_DATA)", dir.display())
    })?;
    eprintln!(
        "loaded RePoE {} ({} affixes, {} bases) in {:.2?}",
        if db.version.is_empty() { "?" } else { &db.version },
        db.mods.len(),
        db.bases.len(),
        t.elapsed()
    );
    Ok(db)
}

fn set_threads(t: Option<usize>) -> Result<()> {
    if let Some(n) = t {
        rayon::ThreadPoolBuilder::new().num_threads(n).build_global()?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Bases { query } => cmd_bases(&load_db(&cli.data)?, &query),
        Cmd::Mods { base, ilvl, influences, filter, enchant } => {
            let infs = influences
                .iter()
                .map(|s| s.parse::<Influence>().map_err(|e| anyhow!(e)))
                .collect::<Result<Vec<_>>>()?;
            cmd_mods(&load_db(&cli.data)?, &base, ilvl, &infs, enchant.as_deref(), filter.as_deref())
        }
        Cmd::Sim { file, runs, seed, threads, json } => {
            set_threads(threads)?;
            cmd_sim(&load_db(&cli.data)?, &file, runs, seed, json)
        }
        Cmd::Calc { file, verify, threads } => {
            set_threads(threads)?;
            cmd_calc(&load_db(&cli.data)?, &file, verify)
        }
        Cmd::Ev { file } => cmd_ev(&load_db(&cli.data)?, &file),
        Cmd::Plan { file, out_dir, best, prices_file } => {
            let store = prices::PriceStore::new(prices_file.unwrap_or_else(prices::default_path));
            cmd_plan(&load_db(&cli.data)?, &file, out_dir.as_deref(), best.as_deref(), &store)
        }
        Cmd::CoeImport { file, out } => {
            let db = load_db(&cli.data)?;
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            // Two Craft of Exile export formats: the beta one needs no extra data.
            let is_v2 = serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|v| coe::is_v2(&v));
            let imp = if is_v2 {
                coe::import_v2(&db, &text)?
            } else {
                coe::import(&db, &coe::CoeData::load(&cli.coe_data)?, &text)?
            };
            for n in &imp.notes {
                eprintln!("note: {n}");
            }
            let json = serde_json::to_string_pretty(&imp.strategy)?;
            match out {
                Some(p) => std::fs::write(&p, json).with_context(|| format!("writing {}", p.display()))?,
                None => println!("{json}"),
            }
            Ok(())
        }
        Cmd::Serve { addr, strategies_dir, prices_file, threads } => {
            set_threads(threads)?;
            let store = store::Store::new(strategies_dir.unwrap_or_else(store::default_dir));
            let prices = prices::PriceStore::new(prices_file.unwrap_or_else(prices::default_path));
            serve::serve(&load_db(&cli.data)?, &addr, &cli.coe_data, &store, &prices)
        }
    }
}

fn cmd_bases(db: &Db, query: &str) -> Result<()> {
    let q = query.to_lowercase();
    let mut hits: Vec<_> = db.bases.iter().filter(|b| b.released && b.name.to_lowercase().contains(&q)).collect();
    hits.sort_by(|a, b| (&a.item_class, a.drop_level).cmp(&(&b.item_class, b.drop_level)));
    for b in hits {
        let tags: Vec<&str> = b.tags.iter().map(|&t| db.tags.name(t)).collect();
        println!("{:<28} {:<16} lvl {:<3} [{}]", b.name, b.item_class, b.drop_level, tags.join(", "));
    }
    Ok(())
}

fn cmd_mods(
    db: &Db,
    base: &str,
    ilvl: u32,
    infs: &[Influence],
    enchant: Option<&str>,
    filter: Option<&str>,
) -> Result<()> {
    let pool = Pool::build(db, base, ilvl, infs, enchant, Rules::default())?;
    let w = pool.weights(0);
    let side_total = |a: Affix| -> u64 {
        pool.mods.iter().zip(w).filter(|(m, _)| m.affix == a).map(|(_, &w)| w as u64).sum()
    };
    let totals = [side_total(Affix::Prefix), side_total(Affix::Suffix)];
    let f = filter.map(|s| s.to_lowercase());
    let b = &db.bases[pool.base];
    println!("{} ({}), ilvl {}, {} mods", b.name, b.item_class, ilvl, pool.mods.len());
    if !pool.dyn_tags.is_empty() {
        let names: Vec<&str> = pool.dyn_tags.iter().map(|&t| db.tags.name(t)).collect();
        println!("weights shown for an item without dynamic tags: {}", names.join(", "));
    }
    let mut last_type = u32::MAX;
    let mut last_affix = None;
    for (i, pm) in pool.mods.iter().enumerate() {
        let d = &db.mods[pm.def as usize];
        if let Some(f) = &f {
            let hay = format!(
                "{} {} {} {}",
                d.id,
                db.types.name(d.mod_type),
                d.groups.iter().map(|&g| db.groups.name(g)).collect::<Vec<_>>().join(" "),
                d.text
            )
            .to_lowercase();
            if !hay.contains(f.as_str()) {
                continue;
            }
        }
        if last_affix != Some(pm.affix) {
            let t = totals[(pm.affix == Affix::Suffix) as usize];
            println!("\n=== {}ES (total weight {t}) ===", pm.affix.to_string().to_uppercase());
            println!("{:<5} {:>4} {:>6} {:>7}  {:<34} text", "tier", "lvl", "weight", "chance", "id");
            last_affix = Some(pm.affix);
            last_type = u32::MAX;
        }
        if d.mod_type != last_type {
            let groups: Vec<&str> = d.groups.iter().map(|&g| db.groups.name(g)).collect();
            println!("-- type {} (group {})", db.types.name(d.mod_type), groups.join(", "));
            last_type = d.mod_type;
        }
        let t = totals[(pm.affix == Affix::Suffix) as usize].max(1);
        println!(
            "T{:<2}/{:<2} {:>3} {:>6} {:>6.2}%  {:<34} {}",
            pm.tier,
            pm.tier_count,
            pm.level,
            w[i],
            100.0 * w[i] as f64 / t as f64,
            d.id,
            d.text.replace('\n', " / ")
        );
    }
    Ok(())
}

fn cmd_sim(db: &Db, file: &Path, runs: u64, seed: Option<u64>, as_json: bool) -> Result<()> {
    let json = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let s = Strategy::from_json(db, &json).with_context(|| format!("in {}", file.display()))?;
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
    let seed = seed.unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
    });
    let r = craft_sim::simulate(&s, runs, seed);
    if as_json {
        let mut edges = serde_json::Map::new();
        let mut k = 0usize;
        for (state, targets) in s.edge_layout() {
            let counts = &r.edges[k..k + targets.len()];
            k += targets.len();
            edges.insert(state, serde_json::json!({ "targets": targets, "counts": counts }));
        }
        let ends: Vec<serde_json::Value> = r
            .ends
            .iter()
            .map(|(end, e)| {
                let used: serde_json::Map<String, serde_json::Value> = Action::all()
                    .filter(|a| e.used[a.index()] > 0)
                    .map(|a| (s.action_name(a), serde_json::json!(e.used[a.index()])))
                    .collect();
                serde_json::json!({ "label": s.describe_end(end), "count": e.count, "used": used })
            })
            .collect();
        println!("{}", serde_json::json!({ "runs": r.runs, "seed": r.seed, "ends": ends, "edges": edges }));
        return Ok(());
    }
    let secs = r.elapsed.as_secs_f64();
    println!(
        "{} runs in {:.2?} on {} threads ({:.0} runs/s), seed {}",
        r.runs,
        r.elapsed,
        rayon::current_num_threads(),
        r.runs as f64 / secs.max(1e-9),
        r.seed
    );
    let unit = if s.has_prices { "cost" } else { "currency used" };
    println!("\nroutes taken (count, share of exits from that state):");
    let mut k = 0usize;
    for (state, targets) in s.edge_layout() {
        let counts: Vec<u64> = targets.iter().map(|_| { k += 1; r.edges[k - 1] }).collect();
        let total: u64 = counts.iter().sum();
        for (i, (t, c)) in targets.iter().zip(&counts).enumerate() {
            let pct = if total > 0 { 100.0 * *c as f64 / total as f64 } else { 0.0 };
            println!("   {state} #{} -> {t}: {c} ({pct:.2}%)", i + 1);
        }
    }
    for (end, e) in &r.ends {
        let name = s.describe_end(end);
        println!("\n== {name}: {} runs ({:.3}%)", e.count, 100.0 * e.count as f64 / r.runs as f64);
        if let Some(cp) = r.cost_per(end) {
            if matches!(end, RunEnd::Outcome(_)) {
                println!("   expected total {unit} per '{name}' (all runs' spend / these runs): {cp:.2}");
            }
        }
        print!("   {unit} for these runs: mean {:.2}", e.mean_cost());
        if let (Some(p50), Some(p90), Some(p99)) = (e.quantile(0.5), e.quantile(0.9), e.quantile(0.99)) {
            print!(", p50 {p50:.1}, p90 {p90:.1}, p99 {p99:.1}");
        }
        println!();
        let used: Vec<String> = Action::all()
            .filter(|c| e.used[c.index()] > 0)
            .map(|c| format!("{} {:.2}", s.action_label(c), e.mean_used(c)))
            .collect();
        if !used.is_empty() {
            println!("   mean currency: {}", used.join(", "));
        }
        println!("   mean steps: {:.1}", e.steps as f64 / e.count.max(1) as f64);
        if e.restarts > 0 {
            println!("   mean bases used: {:.2}", 1.0 + e.restarts as f64 / e.count.max(1) as f64);
        }
        if let Some((lo, hi)) = e.cost_range() {
            println!("   cheapest run {lo:.2}, costliest run {hi:.2}");
        }
        if let Some(item) = e.samples.first() {
            println!("   sample: {}", item_block(db, &s.pool, item).replace('\n', "\n   "));
        }
    }
    Ok(())
}

fn cmd_calc(db: &Db, file: &Path, verify: Option<u64>) -> Result<()> {
    let json = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let f: CalcFile = serde_json::from_str(&json).with_context(|| format!("parsing {}", file.display()))?;
    let pool = f.item.build_pool(db, f.rules.clone())?;
    let item = f.item.build_item(db, &pool)?;
    let prices = parse_prices(&f.prices, &craft_engine::strategy::SlotNames::default())?;
    let mut cc = CondCompiler::new(db, &pool, &f.defs);
    let target = cc.compile(&f.target).context("in `target`")?;
    for w in &cc.warnings {
        eprintln!("warning: {w}");
    }

    println!("start: {}", item_block(db, &pool, &item));
    println!("action: {}", f.action);
    let t = Instant::now();
    let r = calc::probability(&pool, &item, f.action, &target)?;
    let p = r.probability;
    println!(
        "\nP(hit) = {:.6}% ({}){}",
        100.0 * p,
        if p > 0.0 { format!("1 in {:.1}", 1.0 / p) } else { "impossible".into() },
        if r.approximate { "  [approximate]" } else { "  [exact]" }
    );
    if p > 0.0 {
        let price = prices[f.action.index()];
        let reroll = matches!(f.action, Currency::Alteration | Currency::Chaos);
        let what = if reroll { "expected orbs (spamming)" } else { "expected attempts on fresh identical items" };
        print!("{what}: {:.2}", 1.0 / p);
        if price > 0.0 {
            print!("  -> {:.2} cost in {}", price / p, f.action);
        }
        println!();
    }
    for n in &r.notes {
        println!("note: {n}");
    }
    println!("({} atoms, {} memo states, {:.2?})", r.atoms, r.memo_states, t.elapsed());

    if let Some(trials) = verify {
        let t = Instant::now();
        let (hits, n) = craft_sim::estimate_action(&pool, &item, f.action, &target, trials, 0xC0FFEE);
        let q = hits as f64 / n as f64;
        let se = (q * (1.0 - q) / n as f64).sqrt();
        let z = if se > 0.0 { (q - p) / se } else { 0.0 };
        println!(
            "\nverify: Monte Carlo {hits}/{n} = {:.6}% ± {:.6}% (1σ), calc deviation {z:+.2}σ, {:.2?}",
            100.0 * q,
            100.0 * se,
            t.elapsed()
        );
    }
    Ok(())
}

fn cmd_ev(db: &Db, file: &Path) -> Result<()> {
    let json = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let s = Strategy::from_json(db, &json).with_context(|| format!("in {}", file.display()))?;
    let t = Instant::now();
    let r = craft_engine::ev::analyze(&s)?;
    println!(
        "exact EV over {} chain states in {:.2?}{}",
        r.nodes,
        t.elapsed(),
        if r.approximate { " [approximate]" } else { "" }
    );
    for n in &r.notes {
        println!("note: {n}");
    }
    let unit = if s.has_prices { "cost" } else { "currency used" };
    let per_run = r.cost_per_run(&s);
    println!("expected {unit} per run: {per_run:.4}, steps {:.2}, fresh bases {:.3}", r.steps, 1.0 + r.restarts);
    for (end, p) in &r.ends {
        let name = s.describe_end(end);
        println!("\n== {name}: {:.4}%", 100.0 * p);
        if matches!(end, RunEnd::Outcome(_)) && *p > 0.0 {
            println!("   expected total {unit} per '{name}': {:.3}", per_run / p);
            let used: Vec<String> = Action::all()
                .filter(|c| r.used[c.index()] > 0.0)
                .map(|c| format!("{} {:.3}", s.action_label(c), r.used[c.index()] / p))
                .collect();
            println!("   currency per '{name}': {}", used.join(", "));
        }
    }
    println!("\nroutes (expected times per run, share of exits from that state):");
    let mut k = 0usize;
    for (state, targets) in s.edge_layout() {
        let counts = &r.edges[k..k + targets.len()];
        k += targets.len();
        let total: f64 = counts.iter().sum();
        for (i, (t, c)) in targets.iter().zip(counts).enumerate() {
            let pct = if total > 0.0 { 100.0 * c / total } else { 0.0 };
            println!("   {state} #{} -> {t}: {c:.4} ({pct:.4}%)", i + 1);
        }
    }
    Ok(())
}

fn cmd_plan(
    db: &Db,
    file: &Path,
    out_dir: Option<&Path>,
    best: Option<&Path>,
    store: &prices::PriceStore,
) -> Result<()> {
    use craft_engine::plan;
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let mut req: plan::PlanRequest =
        serde_json::from_str(&text).with_context(|| format!("parsing plan request {}", file.display()))?;
    let explicit = !req.prices.is_empty();
    if !explicit {
        req.prices = prices::flat_prices(&store.load());
        if req.prices.is_empty() {
            eprintln!("note: no prices (none in the request, no cached poe.ninja prices): ranking by currency count");
        } else {
            eprintln!("using cached poe.ninja prices from {}", store.path().display());
        }
    }
    let t = Instant::now();
    let mut results = plan::evaluate_all(db, plan::variants(db, &req)?, &req.prices);
    if explicit {
        for (v, _) in &mut results {
            v.strategy["prices"] = serde_json::json!(req.prices);
        }
    }
    println!("{} recipes priced by exact EV in {:.2?}\n", results.len(), t.elapsed());
    let unit = if req.prices.is_empty() { "currency" } else { "chaos" };
    for (k, (v, e)) in results.iter().enumerate() {
        match e {
            Ok(e) => {
                let used: Vec<String> = e.used.iter().map(|(n, x)| format!("{n} {}", fmt_count(*x))).collect();
                println!(
                    "{:>2}. {:<52} {:>12} {unit}/success{}{}",
                    k + 1,
                    v.title,
                    fmt_count(e.cost_per_success),
                    if e.success < 0.999_999 { format!("  ({:.2}% of runs succeed)", e.success * 100.0) } else { String::new() },
                    if e.approximate { "  [approximate]" } else { "" },
                );
                println!("      {}", used.join(", "));
                if !e.unpriced.is_empty() {
                    println!("      unpriced: {}", e.unpriced.join(", "));
                }
            }
            Err(err) => println!("{:>2}. {:<52} not priced: {err:#}", k + 1, v.title),
        }
    }
    if let Some(dir) = out_dir {
        std::fs::create_dir_all(dir)?;
        for (v, _) in &results {
            let p = dir.join(format!("{}.json", v.id));
            std::fs::write(&p, serde_json::to_string_pretty(&v.strategy)?)?;
        }
        eprintln!("wrote {} strategies to {}", results.len(), dir.display());
    }
    if let Some(p) = best {
        let (v, _) = results.iter().find(|(_, e)| e.is_ok()).ok_or_else(|| anyhow!("no recipe could be priced"))?;
        std::fs::write(p, serde_json::to_string_pretty(&v.strategy)?)?;
        eprintln!("wrote the recommended recipe ({}) to {}", v.title, p.display());
    }
    Ok(())
}

fn fmt_count(x: f64) -> String {
    if x >= 100.0 {
        format!("{x:.0}")
    } else if x >= 1.0 {
        format!("{x:.2}")
    } else {
        format!("{x:.4}")
    }
}
