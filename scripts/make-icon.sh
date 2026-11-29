#!/usr/bin/env bash
# Build artty's app icon, light and dark, from two ink paintings:
#
#   assets/icon/art/ART/{light,dark}.png  full-bleed 1024 px paintings
#                                  (Codex image generation; art/README.md)
#   + the seal (add_seal.py)       drawn in code, so the Hangul is exact
#   assets/icon/AppIcon.icon    -> an Icon Composer icon: the light painting,
#                                  with the dark one for the dark appearance
#                                  (no glass or specular, so the painting
#                                  stays as painted; macOS applies the shape)
#   actool (Xcode 26)           -> assets/icon/Assets.car (light, dark,
#                                  tinted) and assets/artty.icns, the
#                                  fallback for macOS < 26
#
#   scripts/make-icon.sh                 the brush prompt, with the seal
#   scripts/make-icon.sh --art orchid    another painting in assets/icon/art
#   scripts/make-icon.sh --no-seal       without the seal
#
# Needs Xcode 26 (actool), rsvg-convert (brew install librsvg) and uv.
set -euo pipefail
cd "$(dirname "$0")/.."
ICON="$(pwd -P)/assets/icon"  # absolute: actool resolves relative paths oddly
SEAL_TEXT="아띠"
SEAL=1 ART=prompt
while [ $# -gt 0 ]; do
  case "$1" in
    --no-seal) SEAL=0 ;;
    --art) ART="${2:?--art needs a name}"; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done
[ -f "$ICON/art/$ART/light.png" ] && [ -f "$ICON/art/$ART/dark.png" ] \
  || { echo "no paintings in assets/icon/art/$ART" >&2; exit 1; }
rm -rf "$ICON/build"
mkdir -p "$ICON/build"

LIGHT=$ICON/art/$ART/light.png DARK=$ICON/art/$ART/dark.png
if [ "$SEAL" = 1 ]; then
  (cd "$ICON" && uv run --no-project --with pillow python add_seal.py "$LIGHT" "$DARK" "$ICON/build/sealed" "$SEAL_TEXT")
  LIGHT=$ICON/build/sealed/light.png DARK=$ICON/build/sealed/dark.png
fi

rm -rf "$ICON/AppIcon.icon"
mkdir -p "$ICON/AppIcon.icon/Assets"
cp "$LIGHT" "$ICON/AppIcon.icon/Assets/light.png"
cp "$DARK" "$ICON/AppIcon.icon/Assets/dark.png"
cat > "$ICON/AppIcon.icon/icon.json" <<'JSON'
{
  "fill" : "automatic",
  "groups" : [
    {
      "layers" : [
        {
          "glass" : false,
          "image-name-specializations" : [
            { "value" : "light.png" },
            { "appearance" : "dark", "value" : "dark.png" }
          ],
          "name" : "painting"
        }
      ],
      "shadow" : { "kind" : "neutral", "opacity" : 0.5 },
      "specular" : false,
      "translucency" : { "enabled" : false, "value" : 0.5 }
    }
  ],
  "supported-platforms" : { "squares" : "shared" }
}
JSON
xcrun actool "$ICON/AppIcon.icon" --compile "$ICON/build" --platform macosx \
  --minimum-deployment-target 12.0 --app-icon AppIcon \
  --output-partial-info-plist "$ICON/build/partial.plist" \
  --output-format human-readable-text --errors --warnings \
  | grep -v -e '^$' -e 'compilation-results' -e "$ICON/build" || true
# actool drops an image it does not understand without a word: check.
xcrun assetutil --info "$ICON/build/Assets.car" | grep -q 'AppIcon_Assets\\/dark' \
  || { echo "dark image missing from Assets.car" >&2; exit 1; }
cp "$ICON/build/Assets.car" "$ICON/Assets.car"
cp "$ICON/build/AppIcon.icns" assets/artty.icns
cp "$LIGHT" assets/icon.png
rm -rf "$ICON/build"
echo "icon ($ART): assets/icon/Assets.car (light, dark, tinted), assets/artty.icns, assets/icon.png"
