# HTML audience lenses

This renderer turns the fork's `bvr v0.5.0` reports into a static HTML bundle.
The golden tests retain the older 0.2.1 fixtures.

## Inputs

```text
.bv/runs/
|-- overview.json
|-- delivery.json
`-- economics.json   # optional, but required for the full investor lens
```

Generate the reports from one JSONL snapshot using an existing binary.

```bash
examples/contract-consumers/triad.sh
```

`render.sh` runs the existing `examples/contract-consumers/triad.sh` first,
then renders HTML. Set `BVR_HTML_SKIP_TRIAD=1` to render from existing JSON.
Set `BVR_RUNS_DIR` to read or create reports outside `.bv/runs`.

## Usage

```bash
mkdir -p .bv
cp -n examples/contract-consumers/economics.sample.json .bv/economics.json
examples/contract-consumers/html/render.sh
```

Output:

```text
.bv/audience-html/
|-- index.html
|-- engineer.html
|-- owner.html
`-- investor.html
```

Each HTML file is self-contained: CSS is inlined, no JavaScript is required,
and no remote assets are used.

## Lens mapping

- `engineer.html` reads execution state and unlock coverage from
  `overview.json`, flow sanity from `delivery.json`, and downstream reach /
  guard data from `economics.json` when available.
- `owner.html` reads flow distribution, urgency profile, and milestone
  pressure from `delivery.json`, with adjacent economics when available.
- `investor.html` reads inputs, projections, cost-of-delay, guards, and
  provenance from `economics.json`, plus capacity mix from `delivery.json`.

Missing or inconsistent hashes or versions cause each page to show a warning
and withhold the figures. A missing currency is labelled as unspecified.

## Tests

```bash
examples/contract-consumers/html/tests/run.sh
```

The harness compares four golden pages and runs the existing binary on a
test fixture. It stores all generated reports in a temporary directory.
