#!/usr/bin/env bash
# Builds luxurious with the Paper plugin bridge built in (feature `paper`, on by default).
#
#   tools/build-luxurious.sh [cargo build options, e.g. --release]
#
# 1. PatchBukkit's Java part (gradle jar) in ../patchbukkit/java. Gradle writes the jar without
#    file timestamps, so the same sources give the same jar.
# 2. cargo build of the `pumpkin` package. Its build script builds PatchBukkit's library (whose
#    own build script copies the jar into rust/resources/jassets and embeds it) with the same
#    profile and puts that library into luxurious.
#
# The bridge is required here (LUXURIOUS_PAPER_REQUIRED=1): a missing patchbukkit checkout or jar
# is a build error, not a build without the bridge as in a plain `cargo build`.
#
# Environment: JAVA_HOME (a JDK 25), CARGO_TARGET_DIR as usual, LUXURIOUS_PATCHBUKKIT_DIR to use
# a PatchBukkit `rust` folder other than ../patchbukkit/rust, LUXURIOUS_CARGO for the cargo
# command (default `cargo`, e.g. a wrapper script: LUXURIOUS_CARGO="bash /path/cargo.sh").
# Without the bridge: `cargo build -p pumpkin --no-default-features --features plugin-v0_2`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PB_RUST="${LUXURIOUS_PATCHBUKKIT_DIR:-$ROOT/../patchbukkit/rust}"

(cd "$PB_RUST/../java" && ./gradlew jar --no-daemon -q)

cd "$ROOT"
# shellcheck disable=SC2086 # LUXURIOUS_CARGO may be a command with arguments
LUXURIOUS_PAPER_REQUIRED=1 RUST_MIN_STACK="${RUST_MIN_STACK:-33554432}" \
    ${LUXURIOUS_CARGO:-cargo} build --locked -p pumpkin "$@"
