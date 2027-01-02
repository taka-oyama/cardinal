# Cardinal VM Benchmarks

`vm.card` exercises both targeted VM micro-benchmarks and small whole-program workloads, asserting exact checksums on every run.

## Run

Build a release binary and run the suite:

```bash
cargo build --release
target/release/cardinal benchmarks/vm.card
```

Options:

- `--runs <n>` — run each benchmark `n` times and report the median (default: `1`)
- `--only <text>` — run only benchmarks whose name contains `<text>`

## Compare two binaries

Save a baseline binary before making changes, then run interleaved comparisons:

```bash
cp target/release/cardinal /tmp/cardinal-base
# ... make changes ...
cargo build --release
./benchmarks/compare.sh /tmp/cardinal-base target/release/cardinal 3
```
