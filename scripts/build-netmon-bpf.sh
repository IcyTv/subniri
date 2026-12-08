#!/usr/bin/env bash
# Build the netmon eBPF object for development (from the dev shell).
#
# The dev shell exports SUBNIRI_NETMON_BPF pointing at this build's output, so
# run this once before `cargo check -p netmon`, and again after changing
# crates/netmon-ebpf or crates/netmon-common. Nix builds the object separately
# (see `netmonBpf` in flake.nix).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../crates/netmon-ebpf"

# The dev shell's RUSTFLAGS (lld for host builds) would replace the BPF target
# rustflags from .cargo/config.toml and break bpf-linker.
env -u RUSTFLAGS cargo build --release "$@"

echo "$PWD/target/bpfel-unknown-none/release/netmon-ebpf"
