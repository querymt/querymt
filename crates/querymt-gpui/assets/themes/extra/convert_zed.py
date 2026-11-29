#!/usr/bin/env python3
"""Converts Zed themes into gpui-kit theme files.

Six of Zed's built-in themes, the three Kanagawa variants of the Zed
extension `kanagawa-themes` (ethangilmore/zed-kanagawa, a port of
rebelot/kanagawa.nvim), and the three themes of Rosé Pine's own Zed
extension (rose-pine/zed).

Not part of the build: the JSON files next to this script are committed,
and this script is how they were made (openspec change `desktop-themes`,
design D11). Run it from this directory to reproduce them:

    python3 convert_zed.py

It fetches each source at a pinned commit (ZED_COMMIT, KANAGAWA_COMMIT,
KANAGAWA_NVIM_COMMIT, ROSE_PINE_COMMIT), so the output does not depend on
any upstream main branch.
"""
import colorsys
import json
import re
import urllib.request

ZED_COMMIT = "150c2aaeca8778c2759bba92b19247b0901d536f"
KANAGAWA_COMMIT = "e844633f3e64d208459d65f246190491ad0a61df"
KANAGAWA_NVIM_COMMIT = "bb85e4bfc8d89b0e62c8fa53ccdd13d12e2f77b3"
ROSE_PINE_COMMIT = "1446d31a2eec6bee627883d523ec63ef5c78ec9b"
KANAGAWA_PALETTE = (
    "https://raw.githubusercontent.com/rebelot/kanagawa.nvim/%s/lua/kanagawa/colors.lua"
    % KANAGAWA_NVIM_COMMIT
)
SCHEMA = "https://github.com/longbridge/gpui-kit/raw/refs/heads/main/.theme-schema.json"

# Where a set's file is fetched from (`raw`) and linked to (`blob`), by the
# file's path in its repository.
ZED = {
    "raw": "https://raw.githubusercontent.com/zed-industries/zed/%s/assets/themes/%%s" % ZED_COMMIT,
    "blob": "https://github.com/zed-industries/zed/blob/%s/assets/themes/%%s" % ZED_COMMIT,
    "author": "Zed Industries (%s)",
}
KANAGAWA = {
    "raw": "https://raw.githubusercontent.com/ethangilmore/zed-kanagawa/%s/%%s" % KANAGAWA_COMMIT,
    "blob": "https://github.com/ethangilmore/zed-kanagawa/blob/%s/%%s" % KANAGAWA_COMMIT,
    "author": "Ethan Gilmore (%s)",
}
ROSE_PINE = {
    "raw": "https://raw.githubusercontent.com/rose-pine/zed/%s/%%s" % ROSE_PINE_COMMIT,
    "blob": "https://github.com/rose-pine/zed/blob/%s/%%s" % ROSE_PINE_COMMIT,
    "author": "Rosé Pine (%s)",
}

# Kit keys taken from another key of the same Zed theme. Rosé Pine Dawn's
# elements are lighter than its editor (`#fffaf3` over `#faf4ed`), so cards
# and buttons would stand out as lighter on a light theme; its hovered
# element and ghost hover are Rosé Pine's darker `overlay` and
# `highlight med` instead.
REMAP = {
    "Rosé Pine Dawn": {
        "secondary.background": "element.hover",
        "secondary.hover.background": "ghost_element.hover",
    },
}

# The Zed port of Kanagawa does not follow Zed's own layering: its
# `border.variant` is the accent, its elements are darker than the editor and
# its surface is the editor's colour. Mapped as for Zed's themes, the app's
# input borders, switches and segment fills would take the accent, buttons and
# fields would sink below the page, and the sidebar and composer would merge
# with it. So the surfaces and borders come from kanagawa.nvim itself: the
# palette entry its `lua/kanagawa/themes.lua` gives the named `ui` role, for
# each variant. Text, accent, status and syntax colours stay the port's.
KANAGAWA_UI = {
    "Kanagawa Wave": {
        "sidebar.background": "sumiInk1",  # ui.bg_dim
        "popover.background": "sumiInk0",  # ui.float.bg
        "secondary.background": "sumiInk4",  # ui.bg_p1
        "secondary.hover.background": "sumiInk5",  # ui.bg_p2
        "accent.background": "waveBlue1",  # ui.bg_visual
        "border": "sumiInk5",  # ui.bg_p2
        "input.border": "sumiInk6",  # ui.nontext
    },
    "Kanagawa Dragon": {
        "sidebar.background": "dragonBlack1",  # ui.bg_dim
        "popover.background": "dragonBlack0",  # ui.float.bg
        "secondary.background": "dragonBlack4",  # ui.bg_p1
        "secondary.hover.background": "dragonBlack5",  # ui.bg_p2
        "accent.background": "waveBlue1",  # ui.bg_visual
        "border": "dragonBlack5",  # ui.bg_p2
        "input.border": "dragonBlack6",  # ui.nontext
    },
    # Light: raised means darker, so the `bg_m*` shades, as Lotus's own
    # floats (`lotusWhite0`) are.
    "Kanagawa Lotus": {
        "sidebar.background": "lotusWhite2",  # ui.bg_m1
        "popover.background": "lotusWhite0",  # ui.float.bg
        "secondary.background": "lotusWhite1",  # ui.bg_m2
        "secondary.hover.background": "lotusWhite0",  # ui.bg_m3
        "accent.background": "lotusViolet3",  # ui.bg_visual
        "border": "lotusWhite0",  # ui.bg_m3
        "input.border": "lotusViolet1",  # ui.nontext
    },
}


def kanagawa_palette():
    """kanagawa.nvim's palette, `name = "#rrggbb"`, commented entries skipped."""
    text = urllib.request.urlopen(KANAGAWA_PALETTE).read().decode()
    table = text.split("local M", 1)[0]
    return {
        name: value.lower()
        for name, value in re.findall(r'^\s*(\w+)\s*=\s*"(#[0-9a-fA-F]{6})"', table, re.M)
    }

# (output file, set name, source, file(s) in the source, themes to take, upstream project)
SETS = [
    ("ayu-mirage.json", "Ayu Mirage", ZED, "ayu/ayu.json", ["Ayu Mirage"], "dempfi/ayu"),
    (
        "gruvbox-variants.json",
        "Gruvbox Variants",
        ZED,
        "gruvbox/gruvbox.json",
        ["Gruvbox Dark Soft", "Gruvbox Light Hard", "Gruvbox Light Soft"],
        "morhetz/gruvbox",
    ),
    ("one.json", "One", ZED, "one/one.json", ["One Dark", "One Light"], "atom/atom one-dark-ui, one-light-ui"),
    # The extension's fourth theme, plain "Kanagawa", is its own mix of the
    # palette rather than one of kanagawa.nvim's variants, so it is left out.
    (
        "kanagawa.json",
        "Kanagawa",
        KANAGAWA,
        "themes/Kanagawa.json",
        ["Kanagawa Wave", "Kanagawa Dragon", "Kanagawa Lotus"],
        "rebelot/kanagawa.nvim",
    ),
    (
        "rose-pine.json",
        "Rosé Pine",
        ROSE_PINE,
        ["themes/rose-pine.json", "themes/rose-pine-moon.json", "themes/rose-pine-dawn.json"],
        ["Rosé Pine", "Rosé Pine Moon", "Rosé Pine Dawn"],
        "rose-pine/zed",
    ),
]

# The kit's `StatusColors` and `SyntaxColors` keys (gpui-component 0.11,
# `highlighter/registry.rs`); `comment.doc` is the spelling both Zed and the
# kit's own files use.
STATUS = [
    f"{name}{suffix}"
    for name in ("error", "warning", "info", "success", "hint")
    for suffix in ("", ".background", ".border")
] + ["created", "modified", "deleted"]
SYNTAX = {
    "attribute", "boolean", "comment", "comment.doc", "constant", "constructor",
    "embedded", "emphasis", "emphasis.strong", "enum", "function", "hint",
    "keyword", "label", "link_text", "link_uri", "number", "operator",
    "predictive", "preproc", "primary", "property", "punctuation",
    "punctuation.bracket", "punctuation.delimiter", "punctuation.list_marker",
    "punctuation.special", "string", "string.escape", "string.regex",
    "string.special", "string.special.symbol", "tag", "tag.doctype",
    "text.code.span", "text.literal", "title", "type", "variable",
    "variable.special", "variant",
}
EDITOR = [
    "editor.background", "editor.foreground", "editor.active_line.background",
    "editor.line_number", "editor.active_line_number", "editor.invisible",
]


def rgb(hex_colour):
    h = hex_colour.lstrip("#")
    return tuple(int(h[i : i + 2], 16) / 255 for i in (0, 2, 4))


def luminance(hex_colour):
    def lin(c):
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4

    r, g, b = (lin(c) for c in rgb(hex_colour))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    la, lb = sorted((luminance(a), luminance(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def short(hex_colour):
    """`#rrggbbff` -> `#rrggbb`; translucent values keep their alpha."""
    c = hex_colour.lower()
    return c[:7] if len(c) == 9 and c.endswith("ff") else c


def hover(hex_colour, dark):
    """The accent's lightness step (design D6): +0.08 dark, -0.08 light."""
    h, l, s = colorsys.rgb_to_hls(*rgb(hex_colour))
    l = min(1.0, max(0.0, l + (0.08 if dark else -0.08)))
    r, g, b = colorsys.hls_to_rgb(h, l, s)
    return "#%02x%02x%02x" % tuple(round(c * 255) for c in (r, g, b))


def convert(theme):
    s = theme["style"]
    dark = theme["appearance"] == "dark"
    accent = short(s["text.accent"])
    page = short(s["editor.background"])
    text = short(s["text"])
    label = page if contrast(accent, page) >= contrast(accent, text) else text
    colors = {
        "background": page,
        "foreground": text,
        "border": short(s["border"]),
        "input.border": short(s["border.variant"]),
        "muted.foreground": short(s["text.muted"]),
        "sidebar.background": short(s["surface.background"]),
        "popover.background": short(s["elevated_surface.background"]),
        "popover.foreground": text,
        "secondary.background": short(s["element.background"]),
        "secondary.hover.background": short(s["element.hover"]),
        "secondary.foreground": text,
        # The highlighted row. Zed's element, surface and elevated surface are
        # one colour, so without this the row would equal its panel.
        "accent.background": short(s["element.selected"]),
        "accent.foreground": text,
        "primary.background": accent,
        "primary.hover.background": hover(accent, dark),
        "primary.foreground": label,
        "base.red": short(s["error"]),
        "base.yellow": short(s["warning"]),
        "base.green": short(s["success"]),
    }
    highlight = {k: short(s[k]) for k in EDITOR if s.get(k)}
    highlight.update({k: short(s[k]) for k in STATUS if s.get(k)})
    syntax = {}
    for key, style in s["syntax"].items():
        if key not in SYNTAX:
            continue
        entry = {k: (short(v) if k == "color" else v) for k, v in style.items()
                 if k in ("color", "font_style", "font_weight") and v is not None}
        if entry:
            syntax[key] = entry
    highlight["syntax"] = syntax
    return {
        "name": theme["name"],
        "mode": theme["appearance"],
        "colors": colors,
        "highlight": highlight,
    }


def main():
    palette = kanagawa_palette()
    for out, name, origin, source, wanted, project in SETS:
        files = [source] if isinstance(source, str) else source
        themes = {}
        for file in files:
            doc = json.load(urllib.request.urlopen(origin["raw"] % file))
            themes.update({t["name"]: t for t in doc["themes"]})
        converted = []
        for n in wanted:
            theme = convert(themes[n])
            for key, entry in KANAGAWA_UI.get(n, {}).items():
                theme["colors"][key] = palette[entry]
            for key, zed_key in REMAP.get(n, {}).items():
                theme["colors"][key] = short(themes[n]["style"][zed_key])
            converted.append(theme)
        result = {
            "$schema": SCHEMA,
            "name": name,
            "author": origin["author"] % project,
            "url": origin["blob"] % files[0].rsplit("/", 1)[0],
            "themes": converted,
        }
        with open(out, "w") as f:
            json.dump(result, f, indent=2, ensure_ascii=False)
            f.write("\n")
        print("wrote", out, [t["name"] for t in result["themes"]])


if __name__ == "__main__":
    main()
