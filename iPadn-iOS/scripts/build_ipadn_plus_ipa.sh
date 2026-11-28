#!/bin/bash
# Build an unsigned IPADN+ IPA for sideloading with Feather / SideStore.
# Requires Xcode. Never signs, never decrypts, and does not compile
# TestFlight's closed AppleAuth module (that source is not in this tree).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
IOS="$ROOT/iPadn-iOS"
DERIVED="${DERIVED_DATA_PATH:-$IOS/build/DerivedData-ipadnplus}"
OUT="${IPA_OUTPUT:-$IOS/build/IPADN+-0.3.0-unsigned.ipa}"
MARKETING_VERSION="${MARKETING_VERSION:-0.3.0}"
CURRENT_PROJECT_VERSION="${CURRENT_PROJECT_VERSION:-3}"

cd "$IOS"

# Copy committed SAP runtime resources into the app tree (offline).
python3 "$IOS/scripts/assemble_runtime.py"

# Fetch Swift package deps used by the iPadn scheme (ZIPFoundation, etc.).
xcodebuild -resolvePackageDependencies -project iPadn.xcodeproj -scheme iPadn

python3 - <<'PY'
import json, pathlib
changed = 0
for path in pathlib.Path(".").rglob("*.xcstrings"):
    if "DerivedData" in path.parts or "build" in path.parts:
        continue
    raw = path.read_bytes()
    bak = pathlib.Path(str(path) + ".ipadnplus.bak")
    if not bak.exists():
        bak.write_bytes(raw)
    data = json.loads(raw)

    def walk(o):
        if isinstance(o, dict):
            return {k: walk(v) for k, v in o.items()}
        if isinstance(o, list):
            return [walk(x) for x in o]
        if isinstance(o, str):
            return o.replace("iPadn", "IPADN+")
        return o

    path.write_text(json.dumps(walk(data), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    changed += 1
print("rebranded", changed, "xcstrings catalogs")
PY

restore_strings() {
    python3 - <<'PY'
import pathlib
for bak in pathlib.Path(".").rglob("*.xcstrings.ipadnplus.bak"):
    dest = pathlib.Path(str(bak)[:-len(".ipadnplus.bak")])
    dest.write_bytes(bak.read_bytes())
    bak.unlink()
    print("restored", dest)
PY
}
trap restore_strings EXIT

# Build only the main iPadn target (skip the Live Activity extension).
# Avoid -derivedDataPath here: Xcode 26 requires -scheme with that flag,
# and a shared PRODUCT_NAME would make both targets write the same .app.
xcodebuild -project iPadn.xcodeproj -target iPadn -configuration Release \
  -sdk iphoneos -destination 'generic/platform=iOS' \
  SYMROOT="$DERIVED/Build/Products" \
  OBJROOT="$DERIVED/Build/Intermediates.noindex" \
  -skipPackagePluginValidation \
  CODE_SIGNING_ALLOWED=NO \
  CODE_SIGN_IDENTITY= \
  CODE_SIGNING_REQUIRED=NO \
  DEVELOPMENT_TEAM= \
  MARKETING_VERSION="$MARKETING_VERSION" \
  CURRENT_PROJECT_VERSION="$CURRENT_PROJECT_VERSION" \
  OTHER_SWIFT_FLAGS='$(inherited) -DIPADN_PLUS' \
  INFOPLIST_KEY_CFBundleDisplayName='IPADN+' \
  INFOPLIST_KEY_CFBundleName='IPADN+' \
  INFOPLIST_KEY_UIFileSharingEnabled=YES \
  INFOPLIST_KEY_LSSupportsOpeningDocumentsInPlace=YES \
  TARGETED_DEVICE_FAMILY=1,2 \
  build

APP="$(find "$DERIVED/Build/Products" \( -name 'IPADNPlus.app' -o -name 'iPadn.app' \) -type d | head -n 1)"
if [[ -z "${APP:-}" ]]; then
    echo "error: built .app not found under $DERIVED/Build/Products" >&2
    find "$DERIVED/Build/Products" -maxdepth 4 -type d -name '*.app' || true
    exit 1
fi

STAGE="$(mktemp -d)"
mkdir -p "$STAGE/Payload"
cp -R "$APP" "$STAGE/Payload/IPADN+.app"
PLIST="$STAGE/Payload/IPADN+.app/Info.plist"
set_or_add() {
    local key="$1" kind="$2" value="$3"
    /usr/libexec/PlistBuddy -c "Set :$key $value" "$PLIST" 2>/dev/null \
      || /usr/libexec/PlistBuddy -c "Add :$key $kind $value" "$PLIST"
}
set_or_add CFBundleDisplayName string 'IPADN+'
set_or_add CFBundleName string 'IPADN+'
set_or_add CFBundleIdentifier string com.oblivion.ipadn-plus
set_or_add UIFileSharingEnabled bool true
set_or_add LSSupportsOpeningDocumentsInPlace bool true

mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
ABS_OUT="$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$OUT")"
(cd "$STAGE" && zip -qry "$ABS_OUT" Payload)
echo "wrote $ABS_OUT ($(du -h "$ABS_OUT" | awk '{print $1}'))"
