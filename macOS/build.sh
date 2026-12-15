#!/bin/bash
# Build a self-contained menu bar app for this Mac.
set -euo pipefail

build_icon() {
  local directory="$1" size scale pixels suffix name
  mkdir -p "${directory}"
  for size in 16 32 128 256 512; do
    for scale in 1 2; do
      pixels=$((size * scale))
      suffix=""
      if [[ ${scale} == 2 ]]; then
        suffix="@2x"
      fi
      name="icon_${size}x${size}${suffix}.png"
      sips -z "${pixels}" "${pixels}" assets/UnifiedInput.png \
        --out "${directory}/${name}" >/dev/null
    done
  done
  iconutil -c icns "${directory}" -o "$2"
}

main() {
  cd "$(dirname "$0")/.."
  local app="target/release/Unified Input.app" contents version build_number
  build_number="${BUILD_NUMBER:-0}"
  if [[ ! "${build_number}" =~ ^(0|[1-9][0-9]*)$ ]]; then
    echo "Expected BUILD_NUMBER to be a non-negative integer, got: ${build_number}" >&2
    exit 1
  fi
  cargo build --locked --release --target-dir target
  STAGING=$(mktemp -d target/release/app.XXXXXX)
  trap 'rm -rf "${STAGING}"' EXIT
  contents="${STAGING}/Unified Input.app/Contents"
  mkdir -p "${contents}/MacOS" "${contents}/Resources"
  cp macOS/Info.plist "${contents}/Info.plist"
  version=$(cargo pkgid)
  version="${version##*[#@]}"
  plutil -insert CFBundleShortVersionString -string "${version}" "${contents}/Info.plist"
  plutil -insert CFBundleVersion -string "${build_number}" "${contents}/Info.plist"
  build_icon "${STAGING}/UnifiedInput.iconset" \
    "${contents}/Resources/UnifiedInput.icns"
  cp target/release/unified-input "${contents}/MacOS/"
  xcrun swiftc -swift-version 6 -O -target "$(uname -m)-apple-macosx14.0" \
    macOS/*.swift -o "${contents}/MacOS/Unified Input"
  codesign --force --sign - "${contents}/MacOS/unified-input"
  codesign --force --sign - "${STAGING}/Unified Input.app"
  codesign --verify --deep --strict "${STAGING}/Unified Input.app"
  rm -rf "${app}"
  mv "${STAGING}/Unified Input.app" "${app}"
  printf '%s\n' "${app}"
}

main "$@"
