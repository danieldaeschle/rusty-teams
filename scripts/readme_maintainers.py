#!/usr/bin/env python3
"""Builds the README maintainer card (light and dark) with the current GitHub avatars.

Usage: python3 scripts/readme_maintainers.py
"""
import base64
import pathlib
import urllib.request

MAINTAINERS = [
    ("danieldaeschle", "Daniel Däschle", "Creator, maintainer"),
    ("d0dg3r", "Joe Mild", "Maintainer"),
]
THEMES = {
    "light": ("#1f2328", "#59636e"),
    "dark": ("#f0f6fc", "#9198a1"),
}
OUTPUT_DIR = pathlib.Path(__file__).resolve().parent.parent / "site" / "assets" / "img"
CELL_WIDTH = 200
AVATAR_SIZE = 100
TOP_MARGIN = 8
FONT = "-apple-system, BlinkMacSystemFont, 'Segoe UI', 'Noto Sans', Helvetica, Arial, sans-serif"


def avatar_data_uri(login):
    data = urllib.request.urlopen(f"https://github.com/{login}.png?size=200").read()
    kind = "png" if data[:4] == b"\x89PNG" else "jpeg"
    return f"data:image/{kind};base64," + base64.b64encode(data).decode()


def card(avatars, name_color, role_color):
    width = CELL_WIDTH * len(MAINTAINERS)
    height = TOP_MARGIN + AVATAR_SIZE + 62
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        f"<style>text{{font-family:{FONT};text-anchor:middle}}.name{{font-size:15px;font-weight:600;fill:{name_color}}}.role{{font-size:12px;fill:{role_color}}}</style>",
    ]
    for index, (login, name, role) in enumerate(MAINTAINERS):
        center_x = CELL_WIDTH * index + CELL_WIDTH // 2
        center_y = TOP_MARGIN + AVATAR_SIZE // 2
        parts.append(f'<clipPath id="c{index}"><circle cx="{center_x}" cy="{center_y}" r="{AVATAR_SIZE // 2}"/></clipPath>')
        parts.append(
            f'<image x="{center_x - AVATAR_SIZE // 2}" y="{TOP_MARGIN}" width="{AVATAR_SIZE}" height="{AVATAR_SIZE}" '
            f'clip-path="url(#c{index})" href="{avatars[login]}" xlink:href="{avatars[login]}"/>'
        )
        parts.append(f'<text class="name" x="{center_x}" y="{TOP_MARGIN + AVATAR_SIZE + 26}">{name}</text>')
        parts.append(f'<text class="role" x="{center_x}" y="{TOP_MARGIN + AVATAR_SIZE + 46}">{role}</text>')
    parts.append("</svg>")
    return "\n".join(parts) + "\n"


def main():
    avatars = {login: avatar_data_uri(login) for login, _, _ in MAINTAINERS}
    for theme, (name_color, role_color) in THEMES.items():
        path = OUTPUT_DIR / f"maintainers-{theme}.svg"
        path.write_text(card(avatars, name_color, role_color))
        print(path)


if __name__ == "__main__":
    main()
