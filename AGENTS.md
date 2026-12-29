# Repository guidance

## Scope and sources
- Subniri is a desktop shell/environment currently targeting the niri Wayland compositor. Nix is the only packaging mechanism; Cargo builds are for development, not a replacement packaging path.
- Prefer current code, manifests, and Nix expressions over prose. Existing `docs/` and `scripts/` are mostly development artifacts: informative, not authoritative; verify their claims before relying on them.
- Put task-specific plans, scripts, captures, reports, and other outputs under `.opencode/<task>/`, not the repository root. Durable user/developer documentation belongs in `docs/`; reusable development helper scripts belong in `scripts/`.

## Development and verification
- Enter the flake environment via `direnv` (`.envrc` uses `use flake`) or `nix develop`. It supplies native libraries, `PHOSPHOR_ICONS`, and runtime library paths; a bare Rust toolchain is insufficient.
- Use `cargo check`, not Clippy, as the normal compile gate. `prek.toml` still lists Clippy, but that is not the current checking policy; do not run the aggregate hooks just to check compilation.

```sh
cargo check -p <package> --all-targets
cargo test -p <package> <test-filter>
cargo fmt --all -- --check
nix build . --no-link
```

- For deterministic Fileberg tests: `cargo test -p file-manager -- --skip disks::tests::test`. The skipped test connects to the real system D-Bus/UDisks2 service.
- Compositor tests must run through `nix-shell` with Weston, e.g. `nix-shell -p weston --run '<test command>'`, from the development environment. Use a private headless Weston host with nested niri, not the user's running desktop; isolate configuration/data and put new artifacts under `.opencode/<task>/`.
- `nix-shell -p ...` may also supply ephemeral dependencies (including Python packages); do not add task-only dependencies to the project environment.
- Nix flake builds only see Git-tracked source paths. Newly created source/assets must be included in the build input before a Nix build can validate them; Cargo seeing them is not sufficient.

## Dependencies and Nix packaging
- Updating existing forked dependencies is authorized; ask for approval only when creating a new fork. Use the existing checkouts under `~/projects/<name>` and preserve their unrelated work.
- Fork checkouts are available locally, e.g. `~/projects/iced` and `~/projects/exwlshelleventloop`. Local dependency patches are fine during iteration. A fork change is not complete until it is pushed and this repository's pinned revision/lockfile is updated; do not ship local path overrides.
- The Nix build uses crane and reads `Cargo.lock` directly (`--locked`); there is no generated Nix lock file to keep in sync. Check Nix formatting with `alejandra --check .`.
- `rust-toolchain.toml` pins the nightly used everywhere: the dev shell gets its listed components, while the Nix build uses only the minimal profile of the same nightly. Bump the date deliberately and rebuild.
- All patched wgpu-family crates (including naga) must use the same fork revision in root `Cargo.toml`; mixing registry/git sources duplicates shared types.
- `flake.nix` builds dependencies once for the whole workspace (`buildDepsOnly`, exposed as `checks.<system>.workspaceDeps`) and then each entry of its `programs` list as its own crane derivation, so unchanged programs are not rebuilt. Each program's source is the dummified workspace plus the real sources of its own crate and the workspace crates it depends on (derived from the manifests); files outside those crates must be listed in the entry's `extraSources`. `.cargo/config.toml` enables workspace feature unification so per-package builds reuse the workspace dependency artifacts. A thin wrapper derivation adds runtime wrappers and desktop entries. Adding a Cargo workspace member does not add it to the shipped bundle; extend `programs`. An untracked workspace crate that is already in `Cargo.lock` breaks the `--locked` flake build until it is tracked (`git add -N` is enough). `scripts/cachix-push.sh` pushes deps and programs to the icytv Cachix cache.

## Wiring that is easy to miss
- Cargo package names differ from binaries: `bar` → `polarbar`, `daemon` → `permafrostd`, `launcher` → `avalaunch`, `logout` → `iceout`, `settings` → `snowconf`, `indexer` → `icepickd`, `cli` → `subniri`, `file-manager` → `fileberg`, `task-manager` → `icetop`, `netmon` → `subniri-netmon`. Use package names with `cargo -p`.
- `crates/bar/src/main.rs` wires the layer-shell UI through the forked `iced_exwlshell` backend, not standard Iced/winit. Bar popup orchestration is in `crates/bar/src/popups.rs`; shared widgets/styles live in `crates/neo-widgets`.
- `crates/daemon` owns background integrations exposed over session D-Bus; `crates/daemon-common` contains shared interfaces. Keep service/protocol logic out of bar widgets.
- Shared KDL configuration is owned by `crates/config` with derives in `config-macros`/`config-traits`; Home Manager rendering is in `nix/home-manager/subniri.nix`. Configuration changes may need updates on both Rust and Nix sides.
- Config defaults to `$XDG_CONFIG_HOME/subniri/config.kdl`; `SUBNIRI_CONFIG_FILE` selects another base file. `SUBNIRI_CONFIG_OVERRIDE_FILE` selects a separate editable override: reads use it when present and writes target it. Preserve this distinction when changing settings persistence.
- `polarbar` launches `iceout` from beside its own executable during development, not via `PATH`; build `logout` too when testing that menu. The Nix `polarbar` wrapper sets the runtime `SUBNIRI_ICEOUT_BIN`/`SUBNIRI_SNOWCONF_BIN` paths (runtime, so polarbar is not rebuilt when those programs change).
- `subniri-netmon` (`crates/netmon`) is a privileged system-bus helper, not a session component: the NixOS option `services.subniri.netmon` D-Bus-activates it with only CAP_BPF/CAP_PERFMON, and it exits when idle. Its eBPF program is the separate `crates/netmon-ebpf` workspace (excluded from the root one, built for `bpfel-unknown-none` with build-std), sharing types via `crates/netmon-common`. In development, run `scripts/build-netmon-bpf.sh` before `cargo check -p netmon`; the dev shell points `SUBNIRI_NETMON_BPF` at its output. End-to-end coverage is the VM test `nix build .#checks.x86_64-linux.netmon-vm`.
