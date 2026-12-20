#!/bin/sh
# Builds programs for Linux that need nothing installed there, on any computer with Docker:
# target/linux/emptiness-x86_64 and target/linux/emptiness-aarch64.
set -eu

if [ "${1:-}" != inside ]; then
    cd "$(dirname "$0")/.."
    mkdir -p target/linux
    commit=$(git describe --always --dirty --exclude '*' 2>/dev/null || true)
    exec docker run --rm -e EMPTINESS_COMMIT="$commit" -v "$PWD":/src:ro -v "$PWD/target/linux":/out \
        -v emptiness-linux-build:/build rust:1-alpine sh /src/scripts/build-linux.sh inside
fi

# For the processor that is not this one, clang compiles the C code. It needs the headers from there.
case $(uname -m) in
x86_64) other=aarch64 ;;
*) other=x86_64 ;;
esac
apk add --quiet --no-progress clang musl-dev linux-headers
apk add --quiet --no-progress --no-scripts --initdb --root /other --arch "$other" \
    --keys-dir "/usr/share/apk/keys/$other" --repositories-file /etc/apk/repositories musl-dev linux-headers
rustup --quiet target add "$other-unknown-linux-musl"
export "CC_${other}_unknown_linux_musl=clang"
export "CFLAGS_${other}_unknown_linux_musl=--target=$other-alpine-linux-musl --sysroot=/other"
export "CARGO_TARGET_$(echo "$other" | tr '[:lower:]' '[:upper:]')_UNKNOWN_LINUX_MUSL_LINKER=rust-lld"

cd /src
export CARGO_HOME=/build/cargo CARGO_TARGET_DIR=/build/target
cargo build --release --locked -p emptiness --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
for arch in x86_64 aarch64; do
    cp "/build/target/$arch-unknown-linux-musl/release/emptiness" "/out/emptiness-$arch"
done
