#!/bin/bash
# Run by Xcode while it builds the app: compiles Manx for iOS and puts it,
# its assets and a demo chart into the app, which Xcode then signs.
set -euo pipefail
cd "$(dirname "$0")/.."
APP="$TARGET_BUILD_DIR/$WRAPPER_NAME"
export PATH="$HOME/.cargo/bin:$HOME/.local/rust/bin:$PATH"

if [ "${PLATFORM_NAME:-}" != iphoneos ]; then
    echo "error: choose an iPad or iPhone as the destination, not a simulator" >&2
    exit 1
fi
TARGET=aarch64-apple-ios
if ! [ -d "$(rustc --print sysroot)/lib/rustlib/$TARGET" ]; then
    command -v rustup >/dev/null || { echo "error: this Rust has no $TARGET; install Rust with rustup" >&2; exit 1; }
    rustup target add $TARGET
fi

# Xcode's own settings point at the iOS SDK, which breaks the build scripts
# that run on the Mac; cargo finds the right SDK for each by itself.
env -u SDKROOT -u LIBRARY_PATH -u CPATH \
    IPHONEOS_DEPLOYMENT_TARGET="$IPHONEOS_DEPLOYMENT_TARGET" \
    cargo build --release --bin manx --target $TARGET

cp "target/$TARGET/release/manx" "$APP/$EXECUTABLE_NAME"
rsync -a --delete assets "$APP/"
mkdir -p "$APP/demo"
cp tests/fixtures/s57/US4MA1BD.* tests/fixtures/s57-harbour/* "$APP/demo/"
