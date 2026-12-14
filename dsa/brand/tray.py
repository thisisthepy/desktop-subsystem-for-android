"""Renders the tray icons of each host from their masters: Windows 11's notification area
outline, the macOS menu bar extra and the Linux panel's symbolic icon, each plain and with
each state badge. `generate.py` calls it.

A master holds the glyph, clipped back around the badge, and one group per badge; a variant
keeps one badge group, or none and no clip.
"""
import re

import icons


def variant(svg, badge):
    """The master `svg` with the badge `badge` ("" for none)."""
    for name in icons.TRAY_BADGES:
        if name and name != badge:
            svg = re.sub(rf'\s*<g id="badge-{name}">.*?</g>', "", svg, flags=re.S)
    if not badge:
        svg = svg.replace(' clip-path="url(#cut)"', "")
    # A master whose cut is baked into its paths has the window twice: plain, and cut back
    # around the badge.
    if '<g id="glyph-cut">' in svg:
        keep, drop = ("glyph-cut", "glyph") if badge else ("glyph", "glyph-cut")
        svg = re.sub(rf'\s*<g id="{drop}">.*?</g>', "", svg, flags=re.S)
    return svg


def windows(out, master, render, ico, write):
    for (theme, badge), path in icons.WINDOWS_TRAY.items():
        colour = icons.TRAY_COLOURS[theme]
        images = []
        for size in icons.TRAY_SIZES:
            grid = master(icons.TRAY_GRIDS.get(size, icons.TRAY_GRID_DEFAULT))
            images.append((size, render(variant(grid, badge).replace(icons.TRAY_INK, colour), size)))
        write(out, path, ico(images))


def linux(out, master, write):
    for badge, path in icons.LINUX_TRAY.items():
        write(out, path, variant(master("tray-symbolic"), badge))


def macos(out, master, render, write):
    for path, pixels, badge in icons.MACOS_MENU_BAR:
        grid = master(icons.MACOS_GRIDS.get(pixels, "menubar-template"))
        write(out, path, render(variant(grid, badge), pixels))
