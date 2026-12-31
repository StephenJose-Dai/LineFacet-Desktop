#!/usr/bin/env python3
"""Turn the Android client's vector drawables into the desktop client's icon PNGs, so both share one look.

  python3 tools/gen_icons.py <android res/drawable dir> app/assets/icons

An Android vector's pathData is SVG path syntax, so each <path> becomes an SVG <path>. Icons are drawn white
(the UI tints them) at 96 px for crisp HiDPI rendering. The app logo keeps its own colours and is also written
at 256 px for the window icon. Needs cairosvg (pip install cairosvg).
"""
import os
import sys
import xml.etree.ElementTree as ET

import cairosvg

A = '{http://schemas.android.com/apk/res/android}'
ICONS = ['ic_nav_dial', 'ic_nav_call', 'ic_nav_sms', 'ic_nav_settings', 'ic_nav_more', 'ic_nav_contacts',
         'ic_call_answer', 'ic_call_hangup', 'ic_call_video', 'ic_call_camera_off', 'ic_call_mic', 'ic_call_mic_off',
         'ic_call_add_person', 'ic_call_people', 'ic_call_keypad', 'ic_call_speaker', 'ic_call_record', 'ic_call_hold']


EXTRA = {
    'ic_backspace': 'M21 4H8l-7 8 7 8h13a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2zM18 9l-6 6M12 9l6 6',
    'ic_message': 'M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z',
    'ic_paperclip': 'M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48',
    'ic_smile': 'M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM8 14s1.5 2 4 2 4-2 4-2M9 9h.01M15 9h.01',
}


def color(c, keep):
    if not c:
        return 'none'
    c = c.strip()
    if c.startswith('@'):
        return '#ffffff'
    if c.startswith('#') and len(c) == 9:  # #AARRGGBB
        a, rgb = int(c[1:3], 16), c[3:]
        if a == 0:
            return 'none'
        return ('#' + rgb if keep else '#ffffff') + (f'" fill-opacity="{a / 255:.3f}' if a < 255 and keep else '')
    return c if keep else '#ffffff'


def to_svg(path, keep_colors):
    root = ET.parse(path).getroot()
    vw, vh = root.get(A + 'viewportWidth'), root.get(A + 'viewportHeight')
    parts = []
    for p in root.iter('path'):
        d = p.get(A + 'pathData')
        fill = color(p.get(A + 'fillColor'), keep_colors)
        stroke = color(p.get(A + 'strokeColor'), keep_colors)
        attrs = [f'd="{d}"', f'fill="{fill}"', f'stroke="{stroke}"']
        if p.get(A + 'strokeWidth'):
            attrs.append(f'stroke-width="{p.get(A + "strokeWidth")}"')
        for a, s in (('strokeLineCap', 'stroke-linecap'), ('strokeLineJoin', 'stroke-linejoin')):
            if p.get(A + a):
                attrs.append(f'{s}="{p.get(A + a)}"')
        if p.get(A + 'fillType') == 'evenOdd':
            attrs.append('fill-rule="evenodd"')
        parts.append('<path ' + ' '.join(attrs) + '/>')
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {vw} {vh}">' + ''.join(parts) + '</svg>'


def main():
    src, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    for name in ICONS:
        svg = to_svg(os.path.join(src, name + '.xml'), keep_colors=False)
        cairosvg.svg2png(bytestring=svg.encode(), write_to=os.path.join(out, name + '.png'), output_width=96, output_height=96)
    # Desktop-only icons in the same outline style (Feather paths, 24-unit viewBox, 2 px stroke).
    for name, d in EXTRA.items():
        svg = ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" '
               f'stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="{d}"/></svg>')
        cairosvg.svg2png(bytestring=svg.encode(), write_to=os.path.join(out, name + '.png'), output_width=96, output_height=96)
    logo = to_svg(os.path.join(src, 'ic_linefacet.xml'), keep_colors=True)
    for size in (96, 256):
        cairosvg.svg2png(bytestring=logo.encode(), write_to=os.path.join(out, f'logo_{size}.png'), output_width=size, output_height=size)
    print(f'{len(ICONS)} icons + logo -> {out}')


if __name__ == '__main__':
    main()
