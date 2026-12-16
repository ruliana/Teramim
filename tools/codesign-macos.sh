#!/bin/sh
# Sign a macOS tera with the hardened runtime (what notarization needs)
# and the entitlement its JIT needs. CODESIGN_IDENTITY names a Developer
# ID for a release; the default, `-`, signs ad hoc, which the hardened
# runtime still enforces: CI runs the tests on a binary signed this way.
# Usage: tools/codesign-macos.sh FILE
set -e
cd "$(dirname "$0")/.."
codesign --force --options runtime --entitlements tools/macos-entitlements.plist -s "${CODESIGN_IDENTITY:--}" "${1:?usage: tools/codesign-macos.sh FILE}"
