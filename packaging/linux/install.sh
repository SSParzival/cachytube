#!/bin/sh
# Installs the release build for the current user and puts a launcher on the desktop.
# Usage: sh packaging/linux/install.sh            install
#        sh packaging/linux/install.sh --uninstall remove
set -e
root="$(cd "$(dirname "$0")/../.." && pwd)"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="$HOME/.local/bin"
apps="$data/applications"
icons="$data/icons/hicolor"
desk="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"
# the active icon theme wins over hicolor, so the launcher icon goes there too
theme="$(kreadconfig6 --group Icons --key Theme 2>/dev/null)"
theme_dir=""
[ -n "$theme" ] && [ -d "$data/icons/$theme/apps/scalable" ] && theme_dir="$data/icons/$theme/apps/scalable"

if [ "$1" = "--uninstall" ]; then
    rm -f "$bin/cachytube" "$apps/cachytube.desktop" "$desk/Cachytube.desktop" \
        "$icons/256x256/apps/cachytube.png" "$icons/scalable/apps/cachytube.svg"
    [ -n "$theme_dir" ] && rm -f "$theme_dir/cachytube.svg"
    echo "Cachytube removed. Data is still in $data/Cachytube"
    exit 0
fi

exe="$root/target/release/cachytube"
[ -x "$exe" ] || { echo "missing $exe: run 'cargo build --release' first" >&2; exit 1; }
ldconfig -p | grep -q 'libmpv\.so' || { echo "libmpv is missing: sudo pacman -S mpv" >&2; exit 1; }

mkdir -p "$bin" "$apps" "$icons/256x256/apps" "$icons/scalable/apps" "$desk"
install -m 755 "$exe" "$bin/cachytube"
install -m 644 "$root/assets/logo.png" "$icons/256x256/apps/cachytube.png"
install -m 644 "$root/assets/logo.svg" "$icons/scalable/apps/cachytube.svg"
if [ -n "$theme_dir" ]; then
    install -m 644 "$root/assets/logo.svg" "$theme_dir/cachytube.svg"
    touch "$data/icons/$theme"
fi
# A short font list for the app: the text system otherwise indexes every installed
# font at startup (1300+ files here, over 2 s when they aren't in the page cache).
# Inter for the UI, Noto for other scripts and emoji, DejaVu for captions (libass).
fonts="$data/Cachytube/fonts"
rm -rf "$fonts" && mkdir -p "$fonts"
for fam in "Inter" "Noto Sans" "Noto Sans CJK JP" "Noto Color Emoji" "Noto Sans Arabic" "Noto Sans Hebrew" \
    "Noto Sans Devanagari" "Noto Sans Thai" "Noto Sans Symbols" "Noto Sans Symbols 2" "Noto Sans Math" \
    "DejaVu Sans" "DejaVu Serif" "DejaVu Sans Mono"; do
    fc-list ":family=$fam" file | sed 's/: *$//' | while read -r f; do ln -sf "$f" "$fonts/"; done
done
cat > "$data/Cachytube/fonts.conf" <<CONF
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir>$fonts</dir>
  <cachedir prefix="xdg">fontconfig</cachedir>
  <alias><family>sans-serif</family><prefer><family>Noto Sans</family><family>DejaVu Sans</family><family>Noto Sans CJK JP</family></prefer></alias>
  <alias><family>serif</family><prefer><family>DejaVu Serif</family></prefer></alias>
  <alias><family>monospace</family><prefer><family>DejaVu Sans Mono</family></prefer></alias>
  <alias><family>emoji</family><prefer><family>Noto Color Emoji</family></prefer></alias>
</fontconfig>
CONF
# MALLOC_ARENA_MAX=2: glibc otherwise keeps one heap per busy thread (up to 8 per
# core), which leaves freed thumbnail and network buffers counted in RSS
sed "s|^Exec=cachytube|Exec=env MALLOC_ARENA_MAX=2 FONTCONFIG_FILE=$data/Cachytube/fonts.conf $bin/cachytube|" "$root/packaging/linux/cachytube.desktop" > "$apps/cachytube.desktop"
install -m 755 "$apps/cachytube.desktop" "$desk/Cachytube.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t -f "$icons" >/dev/null 2>&1 || true
command -v xdg-mime >/dev/null && xdg-mime default cachytube.desktop x-scheme-handler/streamtube || true
echo "installed $bin/cachytube and $desk/Cachytube.desktop"
