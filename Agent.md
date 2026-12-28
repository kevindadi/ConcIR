# Agent Guidelines

## Remote Submission Language

- All remote GitHub issues, issue comments, pull requests (titles, descriptions, review comments), and remote commit/submission content must be written strictly in English.

## Local vs. Remote Execution

- **Local machine**: code authoring, fast incremental `cargo check`, narrow crate/unit tests, formatting, and quick edit-compile iteration.
- **Remote Linux host (`kevin@192.168.188.1`, 64 vCPUs, 125 GiB RAM, `rustup` + `cargo-fuzz` + `z3`, synced via Mutagen session `concir-remote` in `one-way-replica` mode to `~/concir-remote`)**: heavy or long-running test suites, full-workspace / release builds, `cargo clippy --workspace --all-targets`, `UniPN` full tests and `cargo-fuzz`, benchmarks, Miri/sanitizers, and custom experiments.
- **Agent discretion**: The agent decides autonomously whether to run a check locally or offload it to `kevin@192.168.188.1` based on expected runtime, CPU/RAM footprint, and environment availability.

### Decision Guidelines

- Prefer running **locally** for quick syntax checks, `cargo check`, narrow single-test iteration, and formatting. Also run `concir-codegen` async `tokio` tests locally (or pass `--exclude concir-codegen` remotely) until `tokio`/`mio` are cached in the remote Cargo registry, because those tests run `cargo check --offline`.
- Prefer offloading to **`kevin@192.168.188.1`** for full-workspace builds/tests (`cargo test --workspace`, including Z3-backed `concir-smt`, `concir-repair`, and `concir-cli` suites; `z3` 4.8.15 is installed at `/usr/bin/z3`), `cargo clippy --workspace --all-targets -- -D warnings`, `bench`, `UniPN` `--all-features` test runs, `cargo-fuzz` campaigns, Miri/sanitizers, and parallel stress runs.
- File synchronization uses native **Mutagen** (`one-way-replica` mode with zstandard compression) paired with **SSH** (and `scp -r` when pulling specific remote artifacts back).

### Usage

Windows PowerShell (`scripts/remote-run.ps1`):

```powershell
# Manage the Mutagen sync session
.\scripts\remote-run.ps1 -Scenario sync-only
.\scripts\remote-run.ps1 -Scenario sync-status
.\scripts\remote-run.ps1 -Scenario sync-pause
.\scripts\remote-run.ps1 -Scenario sync-stop

# Run full workspace tests (including Z3-backed suites) or a single crate
.\scripts\remote-run.ps1 -Scenario test
.\scripts\remote-run.ps1 -Scenario test -ExtraArgs @("-p", "concir-pn")

# Run full workspace clippy checks and benchmarks remotely
.\scripts\remote-run.ps1 -Scenario clippy
.\scripts\remote-run.ps1 -Scenario bench

# Run UniPN tests with all features
.\scripts\remote-run.ps1 -Scenario unipn-test

# Run a UniPN fuzz target for 120 seconds and pull artifacts if needed
.\scripts\remote-run.ps1 -Scenario unipn-fuzz -ExtraArgs @("roundtrip_json", "120") -Pull "third_party/UniPN/fuzz/artifacts"

# Run an arbitrary command without flushing
.\scripts\remote-run.ps1 -Scenario exec -NoSync -Command "nproc && z3 --version"

# Preview sync and remote script without executing
.\scripts\remote-run.ps1 -Scenario test -ExtraArgs @("-p", "concir-pn") -DryRun
```

POSIX Bash (`scripts/remote-run.sh`):

```bash
./scripts/remote-run.sh sync-only
./scripts/remote-run.sh sync-status
./scripts/remote-run.sh sync-pause
./scripts/remote-run.sh sync-stop

./scripts/remote-run.sh test
./scripts/remote-run.sh test -- -p concir-pn
./scripts/remote-run.sh clippy
./scripts/remote-run.sh bench
./scripts/remote-run.sh unipn-test
./scripts/remote-run.sh unipn-fuzz -- roundtrip_json 120
./scripts/remote-run.sh exec --no-sync --command "nproc && z3 --version"
./scripts/remote-run.sh test --dry-run -- -p concir-pn
```

Environment overrides supported by both scripts:
- `CONCIR_REMOTE_HOST` (default: `kevin@192.168.188.1`, flag: `-RemoteHost` / `--host`)
- `CONCIR_REMOTE_DIR` (default: `~/concir-remote`, flag: `-RemoteDir` / `--dir`)
- `CONCIR_MUTAGEN_SESSION` (default: `concir-remote`, flag: `-SessionName` / `--session`)
- `CONCIR_REMOTE_TOOLCHAIN` (default: empty, flag: `-Toolchain` / `--toolchain`)

### Sync & Safety Rules

- Always sync to `~/concir-remote` (or an explicitly requested directory); **never** overwrite or mirror onto the legacy `~/ConcIR` checkout on `kevin@192.168.188.1`.
- Mutagen runs in `one-way-replica` mode so the local workspace remains the single source of truth. Anchored ignores skip `.git`, `/target`, `/third_party/UniPN/target`, and `/third_party/UniPN/fuzz/{target,corpus,artifacts}`, preserving remote incremental build caches and fuzz corpora across runs.
- Use `-Pull` / `--pull` only for specific output or artifact paths you want copied back via `scp -r`.
- Never modify files under `third_party/UniPN` unless explicitly requested.
