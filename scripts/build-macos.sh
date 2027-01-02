#!/bin/sh
# Builds the program for Macs with Apple silicon, which Homebrew installs: target/macos/emptiness-macos-aarch64.
set -eu
cd "$(dirname "$0")/.."

# For every macOS since 11, and without the folders of the one who builds it.
export MACOSX_DEPLOYMENT_TARGET=11.0 CARGO_TARGET_DIR="$PWD/target/macos"
RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/src"
EMPTINESS_COMMIT=$(git describe --always --dirty --exclude '*' 2>/dev/null || true)
export RUSTFLAGS EMPTINESS_COMMIT
cargo build --release --locked -p emptiness --target aarch64-apple-darwin
cp target/macos/aarch64-apple-darwin/release/emptiness target/macos/emptiness-macos-aarch64
