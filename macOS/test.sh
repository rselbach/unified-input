#!/bin/bash
# Use loopback discovery, temporary identities and simulated desktops.
set -euo pipefail

cd "$(dirname "$0")/.."
mkdir -p target
TEMP=$(mktemp -d target/checks.XXXXXX)
trap 'rm -rf "${TEMP}"' EXIT
cargo rustc --locked --target-dir "${TEMP}" --bin unified-input -- \
  --cfg test -A unused -A dead-code
xcrun swiftc -swift-version 6 -target "$(uname -m)-apple-macosx14.0" \
  macOS/{Model,Updater,AccessSetup,Arrangement,Artwork,Menu}.swift \
  macOS/{StepGuidePanel,SystemSettingsGuide}.swift \
  macOS/Tests/*.swift -o "${TEMP}/debug/checks"
"${TEMP}/debug/checks"
