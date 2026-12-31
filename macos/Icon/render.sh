#!/bin/bash
# macos/Icon/render.sh: draws every icon file from icon.svg, and from icon-small.svg at 32 pixels and below.
# Needs Google Chrome (the SVGs use blur filters) and ImageMagick.
set -euo pipefail
cd "$(dirname "$0")"
chrome=${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

draw() { # <svg> <out.png>
  printf '<!doctype html><style>html,body{margin:0;background:transparent}img{display:block;width:1024px}</style>' \
    > "$tmp/page.html"
  printf '<img src="file://%s">' "$1" >> "$tmp/page.html"
  "$chrome" --headless=new --user-data-dir="$tmp/profile" --allow-file-access-from-files --hide-scrollbars \
    --default-background-color=00000000 --window-size=1024,1024 --screenshot="$2" "file://$tmp/page.html" 2> /dev/null
}
draw "$PWD/icon.svg" "$tmp/large.png"
draw "$PWD/icon-small.svg" "$tmp/small.png"
# A home screen rounds the corners itself: the same picture, square, without the shadow and the rim.
sed -e 's/viewBox="0 0 1024 1024"/viewBox="100 100 824 824"/' -e 's/ clip-path="url(#sq)">/>/' \
  -e '/transform="translate(0 14)"/d' -e '/stroke="url(#rim)"/d' icon.svg > "$tmp/touch.svg"
draw "$tmp/touch.svg" "$tmp/touch.png"

set="$tmp/AppIcon.iconset"
mkdir "$set"
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    pixels=$((size * scale))
    from=large
    [ $pixels -le 32 ] && from=small
    name=icon_${size}x$size
    [ $scale = 2 ] && name=$name@2x
    magick "$tmp/$from.png" -filter Lanczos -resize ${pixels}x$pixels "$set/$name.png"
  done
done
iconutil -c icns -o ../Resources/AppIcon.icns "$set"

magick "$tmp/small.png" -trim +repage -resize 64x64 -colors 128 -strip "$tmp/favicon.png"
magick "$tmp/touch.png" -resize 180x180 -colors 256 -strip "PNG8:$tmp/touch-180.png"
# The web dashboard carries both in its page.
page=../../crates/engine/src/http/dashboard/page.html
for icon in favicon:'rel="icon"' touch-180:'rel="apple-touch-icon"'; do
  DATA=$(base64 < "$tmp/${icon%%:*}.png" | tr -d '\n') REL=${icon#*:} perl -pi -e \
    's{data:image/png;base64,[^"]*}{data:image/png;base64,$ENV{DATA}} if index($_, $ENV{REL}) >= 0' "$page"
done
if [ -n "${KEEP:-}" ]; then cp -R "$set" "$tmp"/*.png "$KEEP"; fi
