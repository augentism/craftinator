# Craft of Exile reference

Craft of Exile's beta simulator, run unmodified in Node, used as a source of truth for
craftinator's engine.

```
scripts/fetch-coe-reference.sh           # download into reference/coe-beta/<data version>/ (git-ignored)
node tools/coe-reference/run-coe.mjs  export.json --successes 2000    # Craft of Exile's result as JSON
node tools/coe-reference/compare.mjs  export.json --coe-successes 2000 --runs 200000
```

- **`run-coe.mjs`** does what the browser does: it loads the page bundle to import the export
  (building the craftable-items index, then `Simulation.deserialize` + `unlegacyfy`). It then
  runs the simulator worker with the same start message the page posts, and returns the
  worker's final result.
- **`compare.mjs`** imports the same export with `craftinator coe-import`, simulates it, and
  compares each step's runs per completed craft and route shares. It flags differences larger
  than Craft of Exile's sample size explains, and exits 1 if there are any.

Craft of Exile's files are their code. They are only downloaded locally for comparison, never
committed or redistributed. Re-run the fetch script after Craft of Exile updates.
