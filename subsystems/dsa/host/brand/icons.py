"""Every icon file DSA ships, where it goes, and the sizes it holds.

Both the generator (`generate.py`) and the size check (`check.py`) read this list, so a
file the generator writes is a file the check looks for.
"""
from pathlib import Path

BRAND = Path(__file__).resolve().parent
# subsystems/dsa/: the brand folder is in its host/ folder.
DSA = BRAND.parent.parent
ROOT = DSA.parent.parent

# The sizes a Windows .ico holds. 24 px and below are drawn from the small masters.
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SMALL_MAX = 24

# The images of a macOS .icns: (chunk type, point size, scale).
ICNS_IMAGES = [
    (b"icp4", 16, 1), (b"ic11", 16, 2),
    (b"icp5", 32, 1), (b"ic12", 32, 2),
    (b"icp6", 64, 1),
    (b"ic07", 128, 1), (b"ic13", 128, 2),
    (b"ic08", 256, 1), (b"ic14", 256, 2),
    (b"ic09", 512, 1), (b"ic10", 512, 2),
]

# The companion apps. No icon carries a badge: Settings and Files are the plain DSA symbol,
# the same drawing as DSA's own icon, because a mark in the corner is too small to read at
# 16 px and makes three icons of one program.
COMPANION_APPS = ["settings", "apk", "files"]

# Companion apps drawn from their own master instead of the plain symbol: the APK Installer
# is an open cardboard box, with no DSA mark on it. Each also has a `<master>-symbolic.svg`
# for Linux.
OWN_MASTERS = {"apk": "apk-installer"}

WINDOWS = DSA / "host" / "platform" / "windows"
LINUX_ICONS = DSA / "host" / "platform" / "linux" / "settings" / "data" / "icons" / "hicolor"
MACOS = DSA / "host" / "platform" / "macos" / "packaging" / "icon"
LINUX_ID = "io.github.thisisthepy.DSA"

# Windows: (file, companion app or None for DSA itself). Each .ico holds ICO_SIZES; the PNG
# beside it is 256 px.
WINDOWS_ICONS = [
    (WINDOWS / "installer" / "setup-ui" / "assets" / "logo", None),
    (WINDOWS / "settings" / "DsaSettings" / "Assets" / "logo", "settings"),
    (WINDOWS / "settings" / "DsaApkInstaller" / "Assets" / "apk-installer", "apk"),
    # Android's entry in Explorer's navigation pane, the plain symbol, like WSL's "Linux"
    # beside it is the plain penguin.
    (WINDOWS / "resources" / "icons" / "files", "files"),
]
# The tray icons are drawn for each host in its own idiom (Windows 11's 1 px outline, a
# filled macOS menu bar extra, an Adwaita symbolic icon), each with a state badge or none.
# A badge's name and the suffix its files carry, as the hosts' code names them.
TRAY_BADGES = {"": "", "stopped": "-stopped", "attention": "-attention"}

# The notification area: one colour, for a light and for a dark taskbar.
# The colour of the notification area glyph on each taskbar: the system glyphs' own, near
# black on a light taskbar and white on a dark one.
TRAY_COLOURS = {"light": "#1b1b1b", "dark": "#ffffff"}
WINDOWS_TRAY = {
    (theme, badge): WINDOWS / "resources" / "icons" / f"tray-{theme}{suffix}.ico"
    for theme in TRAY_COLOURS
    for badge, suffix in TRAY_BADGES.items()
}
# The sizes of the notification area icons: the small icon size at 100 % to 300 % scale
# (16, 20, 24, 28, 32, 36, 40, 48), and the eight sizes every .ico holds.
TRAY_SIZES = [16, 20, 24, 28, 32, 36, 40, 48, 64, 256]
# The glyph is drawn on two grids so its 1 px line lands on pixel centres: the 20 px grid for
# 20 and 40 px, the 16 px grid for every other size.
TRAY_GRIDS = {20: "tray-20", 40: "tray-20"}
TRAY_GRID_DEFAULT = "tray-16"
# The colour that stands for the taskbar's in the masters.
TRAY_INK = "#000000"

# Linux: the colour and the symbolic SVG of DSA and of each companion app.
LINUX_APPS = {
    None: LINUX_ID,
    "settings": LINUX_ID + ".Settings",
    "apk": LINUX_ID + ".ApkInstaller",
    "files": LINUX_ID + ".Files",
}


# The panel indicator's icon, a symbolic status icon for each badge.
LINUX_TRAY_NAMES = {
    badge: f"{LINUX_ID}.Tray{suffix}-symbolic" for badge, suffix in TRAY_BADGES.items()
}
LINUX_TRAY = {
    badge: LINUX_ICONS / "scalable" / "status" / f"{name}.svg"
    for badge, name in LINUX_TRAY_NAMES.items()
}


def linux_paths(app_id):
    return (
        LINUX_ICONS / "scalable" / "apps" / f"{app_id}.svg",
        LINUX_ICONS / "symbolic" / "apps" / f"{app_id}-symbolic.svg",
    )


MACOS_ICNS = MACOS / "DSA.icns"
# Each companion app's own .icns, with the same images as DSA.icns. The settings app is
# DSA.app itself, so Settings.icns and Files.icns are the same file as DSA.icns.
MACOS_APP_ICNS = {
    "settings": MACOS / "Settings.icns",
    "apk": MACOS / "ApkInstaller.icns",
    "files": MACOS / "Files.icns",
}
MACOS_ICON = MACOS / "DSA.icon"
MACOS_LAYERS = ["title-bar", "window"]
MACOS_LAYER_SIZE = 1024
# The menu bar image at @1x is drawn on its own grid, so the badge's marks fall on whole
# pixels; @2x is the plain master.
MACOS_GRIDS = {18: "menubar-template-18"}
# The menu bar template image, 18 points, for each badge: (file, pixels, badge).
MACOS_MENU_BAR = [
    (MACOS / f"MenuBarTemplate{suffix}{scale}.png", pixels, badge)
    for badge, suffix in TRAY_BADGES.items()
    for scale, pixels in (("", 18), ("@2x", 36))
]

# The README's logo.
README_LOGO = ROOT / ".github" / "assets" / "dsa-logo.png"
README_LOGO_SIZE = 256
