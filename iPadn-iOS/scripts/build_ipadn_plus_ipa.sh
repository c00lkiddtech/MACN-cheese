#!/bin/bash
# Build an unsigned IPADN+ IPA for sideloading with Feather / SideStore.
# Requires Xcode. Never signs, never decrypts, and does not compile
# TestFlight's closed AppleAuth module (that source is not in this tree).
#
# Free Apple developer certificates can only sign a single App ID and
# cannot install app extensions. This script therefore drops the Live
# Activity / WidgetKit extension, strips live-activity Info.plist keys,
# and keeps entitlements empty so Feather can resign the IPA.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
IOS="$ROOT/iPadn-iOS"
DERIVED="${DERIVED_DATA_PATH:-$IOS/build/DerivedData-ipadnplus}"
OUT="${IPA_OUTPUT:-$IOS/build/IPADN+-0.4.2-unsigned.ipa}"
MARKETING_VERSION="${MARKETING_VERSION:-0.4.2}"
CURRENT_PROJECT_VERSION="${CURRENT_PROJECT_VERSION:-42}"

cd "$IOS"

# In-process macn-play for the Android tab (iOS cannot spawn a helper).
PLAY_LIB="${PLAY_LIB:-$IOS/build/playhelper/libmacn_play.a}"
bash "$IOS/scripts/build_play_helper_ios.sh" "$PLAY_LIB"

# Copy committed SAP runtime resources into the app tree (offline).
python3 "$IOS/scripts/assemble_runtime.py"

# Disconnect the Live Activity / widget extension from the iPadn target.
# `-target iPadn` still builds target dependencies and the "Embed Foundation
# Extensions" phase, which is why earlier IPAs still contained
# PlugIns/iPadnLiveActivity.appex (bundle id app.local.iPadn.LiveActivity).
python3 - <<'PY'
from pathlib import Path
p = Path("iPadn.xcodeproj/project.pbxproj")
t = p.read_text()
# Empty the Embed Foundation Extensions copy phase.
old = t
t = t.replace(
    """		6D1D40D9616D7E90F1E634C7 = {
			isa = PBXCopyFilesBuildPhase;
			buildActionMask = 2147483647;
			dstPath = "";
			dstSubfolderSpec = 13;
			files = (
				29C296BFB12C7EC437BC3604,
			);
			name = "Embed Foundation Extensions";
			runOnlyForDeploymentPostprocessing = 0;
		};""",
    """		6D1D40D9616D7E90F1E634C7 = {
			isa = PBXCopyFilesBuildPhase;
			buildActionMask = 2147483647;
			dstPath = "";
			dstSubfolderSpec = 13;
			files = (
			);
			name = "Embed Foundation Extensions";
			runOnlyForDeploymentPostprocessing = 0;
		};""",
)
# Drop the Live Activity target dependency from the iPadn app target.
t = t.replace(
    """			dependencies = (
				5F2AABE8DFB1638A4A4E9731,
			);
			name = iPadn;""",
    """			dependencies = (
			);
			name = iPadn;""",
)
if t == old:
    raise SystemExit("failed to detach iPadnLiveActivity from the iPadn target; pbxproj layout changed")
# Require both replacements so a half-patched project cannot ship an appex.
if "5F2AABE8DFB1638A4A4E9731,\n\t\t\t);\n\t\t\tname = iPadn;" in t:
    raise SystemExit("Live Activity dependency is still attached to iPadn")
if "29C296BFB12C7EC437BC3604,\n\t\t\t);\n\t\t\tname = \"Embed Foundation Extensions\";" in t:
    raise SystemExit("Embed Foundation Extensions phase still lists the appex")
p.write_text(t)
print("detached iPadnLiveActivity from the iPadn target")
PY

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

# Do not pass PRODUCT_NAME / WRAPPER_NAME: a shared name would collide if an
# extension target were ever built. Bundle id is safe now that the extension
# is detached.
xcodebuild -project iPadn.xcodeproj -target iPadn -configuration Release \
  -sdk iphoneos -destination 'generic/platform=iOS' \
  SYMROOT="$DERIVED/Build/Products" \
  OBJROOT="$DERIVED/Build/Intermediates.noindex" \
  -skipPackagePluginValidation \
  CODE_SIGNING_ALLOWED=NO \
  CODE_SIGN_IDENTITY= \
  CODE_SIGNING_REQUIRED=NO \
  DEVELOPMENT_TEAM= \
  CODE_SIGN_ENTITLEMENTS= \
  PRODUCT_BUNDLE_IDENTIFIER=com.oblivion.ipadn-plus \
  MARKETING_VERSION="$MARKETING_VERSION" \
  CURRENT_PROJECT_VERSION="$CURRENT_PROJECT_VERSION" \
  OTHER_SWIFT_FLAGS='$(inherited) -DIPADN_PLUS' \
  OTHER_LDFLAGS='$(inherited) -force_load '"$PLAY_LIB"' -framework Security -framework SystemConfiguration' \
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
APPDIR="$STAGE/Payload/IPADN+.app"
PLIST="$APPDIR/Info.plist"

# Safety net: never ship extensions, even if a future pbxproj change re-embeds one.
rm -rf "$APPDIR/PlugIns" "$APPDIR/Watch" "$APPDIR/AppClips" "$APPDIR/Extensions"
find "$APPDIR" -name '*.appex' -prune -exec rm -rf {} +

set_or_add() {
    local key="$1" kind="$2" value="$3"
    /usr/libexec/PlistBuddy -c "Set :$key $value" "$PLIST" 2>/dev/null \
      || /usr/libexec/PlistBuddy -c "Add :$key $kind $value" "$PLIST"
}
delete_key() {
    /usr/libexec/PlistBuddy -c "Delete :$1" "$PLIST" 2>/dev/null || true
}
set_or_add CFBundleDisplayName string 'IPADN+'
set_or_add CFBundleName string 'IPADN+'
set_or_add CFBundleIdentifier string com.oblivion.ipadn-plus
set_or_add UIFileSharingEnabled bool true
set_or_add LSSupportsOpeningDocumentsInPlace bool true
delete_key NSSupportsLiveActivities
delete_key NSSupportsLiveActivitiesFrequentUpdates

# Confirm the IPA is sideload-safe before zipping.
python3 - <<PY
import pathlib, plistlib, sys
app = pathlib.Path("$APPDIR")
info = plistlib.loads((app / "Info.plist").read_bytes())
errors = []
exe = info.get("CFBundleExecutable")
if not exe or not (app / exe).is_file():
    errors.append(f"CFBundleExecutable {exe!r} missing inside the app bundle")
if info.get("CFBundleIdentifier") != "com.oblivion.ipadn-plus":
    errors.append(f"unexpected bundle id {info.get('CFBundleIdentifier')!r}")
if info.get("NSSupportsLiveActivities") or info.get("NSSupportsLiveActivitiesFrequentUpdates"):
    errors.append("Live Activity Info.plist keys were not stripped")
appex = list(app.rglob("*.appex"))
plugins = app / "PlugIns"
if appex or plugins.exists():
    errors.append(f"app extensions still present: appex={appex} plugins={plugins.exists()}")
if errors:
    print("IPA validation failed:", *errors, sep="\n  ", file=sys.stderr)
    sys.exit(1)
print("IPA validation ok: no PlugIns, bundle id com.oblivion.ipadn-plus, executable", exe)
PY

mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
ABS_OUT="$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$OUT")"
(cd "$STAGE" && zip -qry "$ABS_OUT" Payload)
echo "wrote $ABS_OUT ($(du -h "$ABS_OUT" | awk '{print $1}'))"
