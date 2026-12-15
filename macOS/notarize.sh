#!/bin/bash
# Sign the bundled helper first, then staple Apple's ticket to the enclosing app.
set -euo pipefail
umask 077

cleanup() {
  if [[ -f "${KEYCHAIN}" ]]; then
    security delete-keychain "${KEYCHAIN}" || true
  fi
  rm -rf "${WORK}"
}

import_certificate() {
  local password
  password=$(openssl rand -hex 32)
  security create-keychain -p "${password}" "${KEYCHAIN}"
  security set-keychain-settings -lut 3600 "${KEYCHAIN}"
  security unlock-keychain -p "${password}" "${KEYCHAIN}"
  printf '%s' "${MACOS_CERTIFICATE_P12_BASE64}" | base64 -D >"${WORK}/cert.p12"
  if [[ ! -s "${WORK}/cert.p12" ]]; then
    echo "The signing certificate could not be decoded." >&2
    exit 1
  fi
  security import "${WORK}/cert.p12" -k "${KEYCHAIN}" -f pkcs12 \
    -P "${MACOS_CERTIFICATE_PASSWORD}" -T /usr/bin/codesign
  rm -f "${WORK}/cert.p12"
  unset MACOS_CERTIFICATE_P12_BASE64 MACOS_CERTIFICATE_PASSWORD
  security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k "${password}" "${KEYCHAIN}" >/dev/null
  security list-keychains -d user -s "${KEYCHAIN}" login.keychain-db

  # Require one valid Developer ID Application key for the notarization team.
  SIGNER=$(security find-identity -v -p codesigning "${KEYCHAIN}" \
    | awk '/"Developer ID Application:/ && index($0, "(" ENVIRON["APPLE_TEAM_ID"] ")") {print $2}')
  if [[ ! "${SIGNER}" =~ ^[[:xdigit:]]{40}$ ]]; then
    echo "Expected one valid Developer ID Application identity for the team." >&2
    exit 1
  fi
}

notarize() {
  local app="$1" result="${WORK}/result.json" id
  local auth=(
    --apple-id "${APPLE_ID}"
    --team-id "${APPLE_TEAM_ID}"
    --password "${APPLE_APP_SPECIFIC_PASSWORD}"
  )
  ditto -c -k --keepParent "${app}" "${WORK}/submission.zip"
  if ! xcrun notarytool submit "${WORK}/submission.zip" "${auth[@]}" \
    --wait --timeout 35m --output-format json >"${result}" \
    || [[ "$(plutil -extract status raw -o - "${result}")" != Accepted ]]; then
    echo "Apple did not accept the submission." >&2
    if id=$(plutil -extract id raw -o - "${result}" 2>/dev/null); then
      xcrun notarytool log "${id}" "${auth[@]}" >&2
    fi
    return 1
  fi
  xcrun stapler staple "${app}"
}

main() {
  cd "$(dirname "$0")/.."
  local app="target/release/Unified Input.app" name version build_number archive binary requirement
  for name in APPLE_ID APPLE_APP_SPECIFIC_PASSWORD APPLE_TEAM_ID \
    MACOS_CERTIFICATE_P12_BASE64 \
    MACOS_CERTIFICATE_PASSWORD; do
    if [[ -z "${!name:-}" ]]; then
      echo "Missing release environment secret: ${name}" >&2
      exit 1
    fi
  done
  if [[ ! -s update-requirement.txt ]]; then
    echo "Missing update-requirement.txt at repository root" >&2
    exit 1
  fi
  version=$(plutil -extract CFBundleShortVersionString raw -o - \
    "${app}/Contents/Info.plist")
  build_number=$(plutil -extract CFBundleVersion raw -o - \
    "${app}/Contents/Info.plist")
  if [[ ! "${build_number}" =~ ^[1-9][0-9]*$ ]]; then
    echo "Expected a positive integer CFBundleVersion for release builds, got: ${build_number}" >&2
    exit 1
  fi
  archive="UnifiedInput-${version}-macos-arm64.zip"
  for binary in "Unified Input" unified-input; do
    if [[ "$(lipo -archs "${app}/Contents/MacOS/${binary}")" != arm64 ]]; then
      echo "Expected an arm64-only executable: ${binary}" >&2
      exit 1
    fi
  done

  WORK=$(mktemp -d "${RUNNER_TEMP}/unified-input.XXXXXX")
  KEYCHAIN="${WORK}/release.keychain-db"
  trap cleanup EXIT
  import_certificate
  for binary in "${app}/Contents/MacOS/unified-input" "${app}"; do
    codesign --force --keychain "${KEYCHAIN}" --sign "${SIGNER}" \
      --options runtime --timestamp "${binary}"
  done
  codesign --verify --deep --strict "${app}"
  notarize "${app}"

  # A ZIP cannot itself carry a ticket. Check a fresh extraction before publishing.
  ditto -c -k --sequesterRsrc --keepParent "${app}" "${WORK}/${archive}"
  ditto -x -k "${WORK}/${archive}" "${WORK}/verify"
  app="${WORK}/verify/Unified Input.app"
  requirement=$(<update-requirement.txt)
  codesign --verify --deep --strict -R="${requirement}" "${app}"
  xcrun stapler validate "${app}"
  spctl --assess --type execute "${app}"
  mkdir -p target/dist
  mv "${WORK}/${archive}" target/dist/
  cd target/dist
  shasum -a 256 "${archive}" >"${archive}.sha256"
}

main "$@"
