# craftinator

Fast, multi-threaded Path of Exile 1 crafting simulator and odds calculator.

```
nix develop                       # rust toolchain (or use your own cargo)
cargo build --release
./target/release/craftinator mods --base "Hubris Circlet" --ilvl 86 --filter life
./target/release/craftinator calc examples/calc-circlet-chaos.json --verify 10000000
./target/release/craftinator sim  examples/helmet-alt-regal.json --runs 1000000
```

## Data

Game data comes from the RePoE exports at
[repoe-fork.github.io](https://github.com/repoe-fork/repoe-fork.github.io). That repo is
about 2.5 GB, so clone only the files we need:

```
git clone --depth 1 --filter=blob:none --no-checkout https://github.com/repoe-fork/repoe-fork.github.io repoe
cd repoe
git sparse-checkout set --no-cone /data/mods.json /data/base_items.json /data/item_classes.json \
  /data/mod_types.json /data/tags.json /data/stats.json /data/essences.json /data/fossils.json \
  /data/crafting_bench_options.json /data/cluster_jewels.json /version.txt
git checkout
```

Update with `git -C repoe pull`. Override the location with `--data DIR` or `CRAFTINATOR_DATA`.

## Commands

| command | what it does |
| --- | --- |
| `bases <text>` | search base items |
| `mods --base B [--ilvl N] [--influence shaper,elder] [--filter text]` | the mod pool with tiers, weights and per-pick odds; use it to find `type`/`id` names |
| `calc FILE [--verify N]` | exact odds that one currency application hits a target; `--verify` cross-checks with N Monte Carlo trials |
| `sim FILE [--runs N] [--seed S] [--threads T]` | Monte Carlo of a whole strategy; same seed gives the same result on any thread count |
| `serve [--addr 127.0.0.1:7878]` | web UI: flowchart strategy editor with affix autocomplete; runs sims on all cores |
| `coe-import FILE [-o OUT]` | convert a Craft of Exile simulator export into a strategy file |
| `ev FILE` | exact expected values of a whole strategy (Markov chain analysis, no simulation) |
| `plan FILE [--best OUT] [--out-dir DIR]` | write the usual recipes for "at least N of these mods" and rank them by exact EV (see [Recipe planner](#recipe-planner)) |

## Web UI

`craftinator serve`, then open http://127.0.0.1:7878. It is a flowchart editor for strategy
files:

- **Templates…** offers starter strategies: flask alt+aug, flask alt spam, helmet
  alt-regal (scour on miss), ring chaos spam, ring alch & scour, large cluster jewel alt for a
  notable, ring harvest reforge with a resistance swap, ring prefix-lock + chaos, ring essence
  spam and ring fossils. They are the `examples/*.json` files
  that have a `ui.template` title and description, compiled into the binary; add one to the
  list in `crates/cli/src/serve.rs` to ship another.
- Drag nodes by their header.
- Click a transition's IF box to edit its condition. Mod pickers search the current base's
  affix pool.
- Each state's **+ do…** box searches every crafting method: currency, harvest, bench crafts,
  essences, and **Choose fossils…** for a resonator.
- Every search box (base item, mods, + do, saved strategies) is fuzzy, fzf-style. The letters
  you type must appear in order, and word starts rank higher: `mlife` finds "+# to maximum
  Life", `scr greed` finds Screaming Essence of Greed, `twostn` finds Two-Stone Ring.
- Import and Export use the same JSON format as `craftinator sim`.
- While a simulation runs, the results panel shows progress and **Run simulation** becomes
  **Stop**, which ends it and shows the results so far. `max_steps` limits each run, not the whole
  simulation, so a target that is never or very rarely reached would otherwise make every run go
  to the step limit. The UI therefore stops by itself once at least 200 runs are in and more than
  half of them hit the step limit, and says why.
- **Prices:** press **↻ poe.ninja** to fetch current currency prices, in chaos, from poe.ninja's
  currency exchange. Pick the league in the dropdown; the default is the current softcore
  league. Prices are saved to `<data dir>/craftinator/poe-ninja-prices.json` (e.g.
  `~/.local/share/craftinator/`) and loaded at start. They refresh only when you press the
  button. Override the location with `serve --prices-file` or `CRAFTINATOR_PRICES`.
- `scripts/test-serve.sh start|stop|restart|status` runs a throwaway server for testing on port 7879,
  with its own strategies folder and a copy of the cached prices. It stops only its own process,
  so a normal `craftinator serve` session (port 7878) is never touched.
  - Individual prices are in the **Edit prices…** popup; the sidebar keeps the refresh button,
    league, chaos/div toggle and a summary. Empty price fields use the poe.ninja value. Typing a value overrides it for that strategy;
    saved strategies keep only overrides.
  - The **chaos / div** toggle switches every price and cost between chaos and divine orbs. It
    uses poe.ninja's divine rate, or the "1 div =" field if you set one.
- Name a strategy in the header and press **Save** (or Ctrl+S). Strategies are saved as
  `<name>.json` in `~/Documents/craftinator/` (created on first use; your OS's Documents
  folder; override with `serve --strategies-dir DIR` or `CRAFTINATOR_STRATEGIES`).
  **Open…** browses, filters, opens and deletes saved strategies. Saved files are ordinary
  strategy files, so `craftinator sim` can run them.
- Your current work also autosaves to the browser's localStorage. The header shows when
  there are unsaved changes.

The page is compiled into the binary from `crates/cli/web/index.html`, so rebuild after
editing it.

## Currencies

`transmutation`, `augmentation`, `alteration`, `regal`, `alchemy`, `chaos`, `exalted`,
`scouring`, `annulment`, `divine`, `dominance` (Orb of Dominance). Short aliases work too: `trans`, `aug`, `alt`, `alch`,
`exalt`, `scour`, `annul`, `div`.

## Harvest crafts

Harvest crafts are used like orbs in a state's `do` list. The mechanics match Craft of Exile's
simulator:

| action name | what it does |
| --- | --- |
| `harvest_reforge_<type>` | Reforge with at least one `<type>` mod: remove non-fractured mods, roll one `<type>` mod, then the usual rare mod count. The result is always rare (as in Craft of Exile's beta simulator). |
| `harvest_reforge_more_likely` / `_less_likely` | A normal rare reroll (random mod count). Mod types the item had are 10× / 0.1× as likely. |
| `harvest_<from>_to_<to>` (fire/cold/lightning) | Change a resistance mod to another element, same tier. |
| `harvest_augment_<type>` | Add a `<type>` mod, then remove another random mod. Non-influenced items only. Costs Sacred Lifeforce. Types: attack, caster, chaos, cold, critical, defences, fire, life, lightning, physical, speed. |
| *legacy:* `harvest_reforge_plus_<type>` | Reforge, and `<type>` mods are 10× as likely for the remaining rolls. |
| *legacy:* `harvest_reforge_keep_prefixes` / `_keep_suffixes` | Keep one side, reroll the other up to the usual mod count. |
| *legacy:* `harvest_high_tier_normal_to_magic_1` / `_2`, `harvest_high_tier_magic_to_rare_2` / `_3` / `_4` | Add mods only from the best half of each mod's tiers available at the item level. |

`<type>` is one of: `attack`, `attribute`, `caster`, `chaos`, `cold`, `critical`, `defences`,
`drop`, `elemental`, `fire`, `life`, `lightning`, `mana`, `minion`, `physical`, `speed`. These
are the game's own mod tags (RePoE `implicit_tags`).

**Legacy** crafts aren't in the game's current harvest craft list, but Craft of Exile still
simulates them, so they're kept, grouped as legacy in the UI. Their prices have to be entered
by hand.

**Prices.** The **↻ poe.ninja** button also fetches:

- the four lifeforce prices (Wild / Vivid / Primal / Sacred), from the same poe.ninja response
  as the orbs;
- each craft's lifeforce cost, from the game's `HarvestCraftOptions` table as exported by
  poewiki (cargo table `harvest_crafting_options`). RePoE doesn't export that table.

A craft's chaos price = Σ (lifeforce amount × lifeforce price). For example, Reforge Life =
75 Wild, and Augment Life = 17,500 Wild + 1 Sacred. Hover a harvest price field for the
breakdown.

EV (`ev` / Calculate EV) supports Reforge [type], Augment and the resistance swaps. It refuses
Reforge+ and Reforge more/less likely: those re-weight mods by what the item had, including
unrelated mods EV doesn't track individually. Use simulation for them.

## Crafting bench

Bench crafts go in a state's `do` list as `"bench:<ModId>"`, e.g.
`"bench:StrMasterItemGenerationCannotChangePrefixesC"`. In the UI they're in the **+ do** menu,
grouped into meta-crafts, prefixes and suffixes, with their cost. Only the crafts the bench
offers for the item's class are listed; meta-crafts have a variant per class (the `B` / `C`
suffix). `"remove_crafted"` removes all crafted mods.

The rules follow Craft of Exile's simulator:

- **Limit:** one crafted mod, or three with "Can have up to 3 Crafted Modifiers" (which counts
  as one of them).
- **Replacing:** at the one-mod limit, crafting again first removes the old crafted mod. That
  removal is charged as a `remove_crafted` craft.
- **Normal items** become magic.
- **Failures:** the craft fails with no room on its side, or when it conflicts with a mod on the
  item.
- **"Prefixes / Suffixes Cannot Be Changed":** alteration, chaos, scouring, annulment, harvest
  reforges and divine leave that side alone. The lock is itself a mod on the other side, so a
  chaos usually removes it.
- **"1 / 2 Prefixes (Suffixes) Cannot Be Changed":** alteration, chaos, scouring, annulment and
  harvest Reforge keep that many random mods of the side.
- **"Cannot Roll Attack / Caster Modifiers":** blocks mods with the attack / caster tag from
  rolling while the craft is on the item.
- **Conditions:** crafted mods never match a `tier` filter, so a crafted life mod doesn't pass
  "life T≤2". A plain `has` on the mod type does count them.

A bench craft's price is its currency cost at poe.ninja prices (hover the price field for the
breakdown). EV doesn't model the bench yet; use simulation.

`tests/bench.rs` checks these rules. Three hand-built Craft of Exile exports in `examples/`
(`coe-beta-bench-export.json`, `coe-beta-onelock-export.json`,
`coe-beta-noattack-export.json`) match Craft of Exile's own simulator within sampling noise
(`tools/coe-reference/compare.mjs`).

## Essences and fossils

**Essences** go in `do` as `"essence:<Name>"`, e.g. `"essence:Screaming Essence of Greed"`. In the
UI they're in **+ do**, grouped by tier, with the mod they add for the item's class. As in Craft of
Exile's simulator:

1. The essence rerolls the item as a rare with the usual mod count. Rarity follows the game rather
   than Craft of Exile (which doesn't check it): essences work on normal items, and only Shrieking,
   Deafening and special essences can reroll a rare. Never on magic items.
2. Its mod is always included, even when it's essence-only or above the item level. Conditions
   can target essence-only mods: they're listed as **Essence: …** in the mod search (JSON:
   `{"has": {"type": "…", "essence": true}}`, with tiers counted among the essence versions).
3. Fractured mods stay.
4. It fails if the essence mod would conflict with a mod that stays.

**Fossils** go in `do` as `"fossil:<A>+<B>"` (1 to 4 fossils, short or full names, any order),
e.g. `"fossil:Frigid+Pristine"`. In the UI, pick **+ do → Choose fossils…**. Like the game, resonators
work on normal and rare items only. As in Craft of
Exile's simulator:

1. The item is rerolled as a rare with the usual mod count.
2. Each mod's weight is multiplied by the fossils' tag effects:
   - Positive weights for the same tag add up across fossils, and a mod is multiplied by the sum
     over its tags. For example, Serrated + Aetheric: an attack mod gets 10, then × 0.15 from
     Aetheric's "fewer attack mods".
   - Negative weights multiply.
   - Tags are the game's mod tags (RePoE `implicit_tags`).
3. Sanctified makes a tier's weight × (1 + (level − 40) / 100), so higher-level tiers are more
   likely. Opulent also blocks mods without tags.

Supported: Aberrant, Aetheric, Bound, Corroded, Deft, Dense, Frigid, Fundamental, Jagged, Lucent,
Metallic, Opulent, Prismatic, Pristine, Sanctified, Scorched, Serrated, Shuddering. Not yet (they
add mods, corrupt or fracture): Bloodstained, Faceted, Fractured, Gilded, Glyphic, Hollow,
Tangled.

**Shared rules and prices.**

- Neither can be used on an item with a meta-craft (Craft of Exile's `no_metamods`).
- Essences are priced from poe.ninja.
- A fossil step is priced as its fossils plus the resonator (Primitive / Potent / Powerful /
  Prime Chaotic Resonator for 1–4 fossils).
- EV doesn't model them yet.

Checked against Craft of Exile's simulator: `examples/coe-beta-essence-export.json`,
`coe-beta-fossil-export.json` and `coe-beta-fossilmix-export.json`
(Sanctified + Pristine + Aetheric + Serrated).

## Item spec

```json
{ "base": "Hubris Circlet", "ilvl": 86, "influences": ["shaper"], "rarity": "normal",
  "mods": [{ "id": "IncreasedLife9", "fractured": true, "values": [140] }] }
```

**Cluster jewels** need an `enchant`, the kind of passives the jewel adds, because it decides
which notables can roll. Give the passive skill id or its name, e.g.
`{ "base": "Large Cluster Jewel", "ilvl": 84, "enchant": "affliction_fire_damage" }`. The UI shows
an Enchant dropdown for cluster bases, and `craftinator mods --base "Large Cluster Jewel"
--enchant "Fire Damage"` lists the pool. Cluster jewels use jewel affix limits (2 prefixes /
2 suffixes) and jewel mod counts. `cluster_jewels.json` must be in the RePoE checkout; it's in
the sparse-checkout list above.

## Conditions

Conditions are used for strategy guards and calc targets. Every object has exactly one key:

| condition | meaning |
| --- | --- |
| `{"all": [C...]}` / `{"any": [C...]}` / `{"not": C}` | boolean logic |
| `{"count": {"of": [C...], "min": 2, "max": 3}}` | how many sub-conditions hold |
| `{"has": M}` | at least one mod matches M |
| `{"count_mods": {"match": M, "min": 2}}` | how many mods match M |
| `{"stat": {"id": "base_maximum_life", "min": 90}}` | stat summed over all mods (sim only) |
| `{"rarity": "magic"}` | rarity check |
| `{"prefixes": R}` `{"suffixes": R}` `{"open_prefixes": R}` `{"open_suffixes": R}` `{"open_affixes": R}` `{"total_mods": R}` | affix counts |
| `{"ref": "name"}` | named condition from `defs` |
| `{"always": true}` | constant |

A **mod matcher M** has these optional fields. Every field you give must match:
`id`, `group`, `type`, `affix` (`prefix`/`suffix`), `text` (case-insensitive
substring), `tier` (R, where 1 is the best tier), `values` (`{"<stat id>": R}`, compared against the rolled values),
and `fractured` (bool).

**R** is `{"min": x, "max": y}`. Both bounds are inclusive and both are optional.

## Strategy files

A strategy is a state machine where each state **acts first, then routes on the result**:

1. On entering a state, its `do` currencies are applied in order.
2. The resulting item is checked against the state's `transitions`, top to bottom. The
   first one whose `if` holds (no `if` means always) sends the item to its `goto` state.

Name each state after its action, and use its routes to decide what to do with that action's
result. A state with an `outcome` ends the run. A state with no `do` is a pure check node;
it's rarely needed.

```json
"states": {
  "alt": {
    "do": ["alteration"],
    "transitions": [
      { "if": { "all": [PREFIX, SUFFIX] }, "goto": "done" },
      { "if": { "all": [{ "any": [PREFIX, SUFFIX] }, { "open_affixes": { "min": 1 } }] }, "goto": "aug" },
      { "goto": "alt" }
    ]
  },
  "aug": {
    "do": ["augmentation"],
    "transitions": [
      { "if": { "all": [PREFIX, SUFFIX] }, "goto": "done" },
      { "goto": "alt" }
    ]
  },
  "done": { "outcome": "success" }
}
```

Here `PREFIX` and `SUFFIX` stand for mod conditions such as
`{ "has": { "type": "FlaskEffectReducedDuration", "affix": "prefix", "tier": { "max": 1 } } }`.
See `examples/flask-alt-aug.json` for the full file. Named conditions (`"defs"` +
`{"ref": …}`) work in files and the CLI, but the UI editor can't edit them yet.

- Any number of states can lead into a state, and a state can lead to any number of states.
- Several states can share an outcome name.
- Runs that get stuck, reach `max_steps`, or use a currency that can't be applied are
  reported separately, together with the state where it happened.

For each outcome, `sim` reports:
- its frequency
- the expected total spend per occurrence of that outcome (total spend across all runs divided by how many runs ended there)
- cost percentiles, the cheapest and costliest run, and currency usage
- sample items (the UI keeps 24 per outcome to step through)
- in the UI, how often each mod (and each tier) ended up on the finished items

Set `"base_cost"` (chaos) to price the base item. When the strategy has prices, it is charged
for the first base and for each fresh base after an `@restart`, in both simulation and EV
(UI: Item → Base cost).

See `examples/`.

## Importing Craft of Exile exports

Two export formats are supported, and the format is detected automatically. Either:

- paste the export into the UI's **Import JSON** dialog, or
- run `craftinator coe-import export.json -o strategy.json`.

**Beta simulator exports** (beta.craftofexile.com: `{"steps": [...], "startItem": {...}}`) need
no extra data: they reference RePoE base ids, mod groups and cluster enchant tags directly.

- Each step becomes a state: its action, then its routes, tried in ascending `priority`.
- A route without requirements always matches, and the first match wins.
- If no route matches, the step's "on no valid route" setting applies: restart → `@restart`,
  loop → back to the same state, end → an "ended" outcome.
- Requirement groups combine as in Craft of Exile: `and` / `or` fold in order, `not` must not
  hold, and `matches: N` means N of the group.
- Supported actions: basic currency, harvest (Reforge, Augment, resistance conversions,
  more/less likely), bench crafts (including meta-crafts and removing crafted mods), essences
  and fossils.
- Routes that can never be taken (behind an earlier route that always matches) are listed in
  the import notes. Craft of Exile behaves the same way.

**Classic simulator exports** (`{"settings": ..., "config": [...]}`) use Craft of Exile's own
mod and base ids. Run `scripts/fetch-coe-data.sh` once to download their data file into
`coe-data/`; re-run it after game patches.

Each Craft of Exile step becomes a state with two routes, win and fail. Mods are matched to
RePoE by affix, mod group and per-tier item levels. The import notes list every mapping, plus
anything that could not be translated. Filters follow Craft of Exile's own evaluator:

- A group passes when at least `treshold` (default: all) of its conditions hold.
- `and` groups must all pass.
- `or` groups only matter when there is no `and` group.
- Any other group type fails the step if one of its conditions matches.

Craft of Exile's `restart` maps to our `"@restart"` route target: start over on a fresh base.

Supported so far: basic currency steps, `check` steps, mod tier conditions,
open/count affix conditions. Not yet: fossils, essences, harvest, bench crafts, value conditions.

## Route statistics

After a simulation, each flowchart line is labelled with the share of exits from its state that
took it, and how many times it was taken. Hover a label for the exact count and the average per
run. `sim` prints the same table. Compare these directly to Craft of Exile's per-step pass rates.

## Exact expected values (`ev` / Calculate EV)

**Calculate EV** in the UI, or `craftinator ev FILE`, computes the same numbers as a simulation,
but exactly and usually in milliseconds:

- the probability of each outcome
- the expected currency and cost per success
- each route's exact share of exits and its expected uses per run

How it works: the strategy is turned into an absorbing Markov chain. Each node is a state plus
the item, lumped like `calc` lumps it: mods any condition mentions are tracked individually,
the rest pooled per affix. States that start with a reroll (alteration, chaos, scouring) don't
depend on the incoming item, so they collapse to one node each. One linear solve then gives the
expected visits to every node.

A regression test checks the results against Monte Carlo on the example strategies. It is
marked approximate under the same conditions as `calc`. It refuses strategies whose chain
would exceed 3000 item states, and summed-stat conditions; use Run simulation for those.

## Recipe planner

**Plan…** in the UI (or **Plan recipes…** in a condition editor that has an
"AT LEAST n of these" block) writes the usual recipes for a target and ranks them by exact
EV. The command-line version is `craftinator plan`. A target is a count block: at least N of
some mod requirements, on the sidebar's base, item level, enchant and influences. The
planner writes these recipes:

| family | recipes |
| --- | --- |
| alteration | transmute, then alt until the magic item holds min(N, 2) targets, with and without augmenting (only when a missing target fits the open side). For more targets than a magic item holds: regal, with and without exalting the last missing target, and on a miss either scour or start on a fresh base. |
| chaos | alchemy, then chaos until done, with and without exalting the last missing target |
| harvest | transmute, then Reforge `<type>` until done, for every harvest type a target mod has, with and without the exalt |

Each recipe is an ordinary strategy. Ranking uses current prices (poe.ninja plus your
overrides) and includes the base cost. **Load** puts a recipe in the editor, where you can
simulate it, change it and save it. Generated recipes don't embed market prices.

`examples/plan-*.json` are requests and `examples/planned-*.json` the recipes they
recommended (also under Templates):

```
craftinator plan examples/plan-cobalt-crit.json --best best.json --out-dir recipes/
```

EV is approximate on most jewels: tags that mods add re-weight later picks, and unrelated
mods are pooled. `tests/plan.rs` checks EV against simulation on the top recipes, which
agree within about 2.5%. When two recipes are within 5%, the UI says to simulate both.
This is the start of an optimizer: it ranks fixed recipe shapes. It doesn't yet search for
the best policy.

## How `calc` works

`calc` enumerates the roll process exactly: the mod count, then weighted picks that
respect affix caps and mod groups. To keep this tractable, it lumps mods the condition
can't tell apart. Value thresholds inside `has` matchers are exact. The one
approximation applies to mods unrelated to the condition: they are pooled per affix,
and repeated picks from that pool remove their average weight. When that happens the
output says `[approximate]`; the error is typically well under 1%. Run `--verify` to
check it against Monte Carlo.

## Mod counts

Affix limits are 3 prefixes / 3 suffixes (jewels 2/2), changed by the base's implicit: a Simplex Amulet
("-2 Prefix Modifiers allowed, -1 Suffix Modifier allowed") is 1/2 when rare and 0/0 when magic, and
other Heist bases (Cogwork Rings etc.) likewise. Magic limits are 1/1 changed the same way, within
0–2, which reproduces Craft of Exile's per-base tables. "Increased Explicit Modifier magnitudes" scales
every explicit mod's values (the mod text keeps RePoE's ranges). The mod count table below is picked by
the resulting total.

Mod counts copy Craft of Exile's simulator (`affixNumberGeneration`). They live in
`crates/engine/src/rules.rs` and can be overridden in any file via `"rules"`:

| item | mods rolled |
| --- | --- |
| magic | 1 or 2, 50/50 |
| rare, 6 affixes max | 4 / 5 / 6 at 8/12, 3/12, 1/12 |
| rare, 5 affixes max | 4 / 5 at 2/3, 1/3 |
| rare, 4 affixes max (jewels, cluster jewels) | 3 / 4 at 65% / 35% |

These are Craft of Exile's values, not verified in game.

`tools/coe-reference/` checks the engine against Craft of Exile's own simulator; see
its README. `crates/sim/tests/oracle.rs` pins the rates Craft of Exile reported for the
`examples/coe-beta-*-export.json` crafts (cluster harvest, bench and meta-crafts, essences,
fossils), so `cargo test` catches drift from it.

**Known difference: abyss jewels.** Their weapon-condition mods ("while dual wielding",
"while wielding a two-handed weapon", "with bow attacks", …) add tags that change other mods'
spawn weights. For example, on a Hypnotic Eye Jewel a "while dual wielding" spell mod has weight
250 normally, 700 next to another dual-wielding mod, and 0 next to a two-handed one. We follow
the game data. Craft of Exile uses flat weights, so it can roll conflicting conditions together.
On `examples/coe-beta-abyss-export.json` (chaos until a dual-wield spell mod) that makes us about
2.5% slower than Craft of Exile; with these tags turned off we match it.

Scouring an item that has fractured mods keeps its rarity.

## Layout

- `crates/data`: RePoE loader (interned tables).
- `crates/engine`: pool, item, currencies, conditions, strategies, calc. No I/O and no threads, so it is WASM-ready for a UI.
- `crates/sim`: rayon Monte Carlo runner.
- `crates/cli`: the `craftinator` binary.

### Adding an orb

Each currency is described once, in `crates/engine/src/currency.rs`:

1. Add it to the `currencies!` list: variant and JSON name. That list generates the enum,
   `Currency::ALL` and `N_CURRENCY`, so none of them can drift apart.
2. Give it an `OrbSpec` in `Currency::spec`: the rarities it accepts, whether it needs an open
   affix, and its steps (`Clear`, `SetRarity`, `Fill`, `AddOne`, `RemoveOne`, `RerollValues`,
   `NormalIfEmpty`).

Simulation, EV and `calc` all interpret those steps, so an orb built from existing steps works
everywhere at once. A genuinely new kind of effect needs a new `Step`. The compiler then points
at the three interpreters that have to handle it: `currency::apply_step`, `ev::Model::step` and
`calc::probability`. Crafts that need per-strategy data (bench, essences, fossils) are `Action`s
with slots instead; see `action.rs`.

### Orb of Dominance

`dominance` follows Craft of Exile's simulator. It needs at least 2 influenced mods.

1. It removes a random influenced mod, skipping a side locked by "cannot be changed".
2. It upgrades a random remaining influenced mod: a T1 becomes its elevated (Maven) version, any
   other tier moves up one tier that can roll at the item level, and with neither the mod's
   values are rerolled.

Elevated mods count as T1 in tier conditions. EV and `calc` don't model it yet.
