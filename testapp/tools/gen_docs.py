#!/usr/bin/env python3
"""Regenerates testapp/layout.json and the generated tables in testapp/README.md from the app
itself (`CUTestApp --dump-layout`), so the docs can never drift from the code.

    ./build.sh && python3 tools/gen_docs.py
"""
import json
import os
import re
import subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
APP = os.path.join(ROOT, "build", "CUTestApp.app", "Contents", "MacOS", "CUTestApp")


def fmt_rect(r):
    if r is None:
        return "—"
    return f"{r['x']:g}, {r['y']:g}, {r['width']:g}×{r['height']:g}"


def esc(s):
    return str(s).replace("|", "\\|").replace("\n", " ")


def controls_table(layout):
    rows = ["| id | kind | AX role | container | frame (x, y, w×h) | initial value | behaviour |",
            "|---|---|---|---|---|---|---|"]
    for c in layout["controls"]:
        container = c["container"] + (f" / tab {c['tab']}" if "tab" in c else "")
        rows.append(f"| `{c['id']}` | {c['kind']} | {c['role'] if c['accessible'] else '*(none)*'} | {container} | "
                    f"{fmt_rect(c['frame'])} | `{esc(json.dumps(c['initial_value']))}` | {esc(c['behavior'])} |")
    return "\n".join(rows)


def menus_table(layout):
    rows = ["| id | path | key equivalent | behaviour |", "|---|---|---|---|"]
    for m in layout["menus"]:
        key = f"`{m['key_equivalent']}`" if m.get("key_equivalent") else ""
        rows.append(f"| `{m['id']}` | {esc(' ▸ '.join(m['path']))} | {key} | {esc(m['behavior'])} |")
    return "\n".join(rows)


def canvas_table(layout):
    rows = ["| name | kind | rect in canvas | rect in window | colour | text / font |", "|---|---|---|---|---|---|"]
    for it in layout["canvas_items"]:
        text = f"\"{it['text']}\" ({it['font']['name']} {it['font']['size']:g})" if "text" in it else ""
        rows.append(f"| `{it['name']}` | {it['kind']} | {fmt_rect(it['rect'])} | {fmt_rect(it['rect_in_window'])} | "
                    f"`{it['color']}` | {esc(text)} |")
    return "\n".join(rows)


def replace_block(text, name, body):
    pat = re.compile(rf"(<!-- BEGIN GENERATED: {name} -->).*?(<!-- END GENERATED: {name} -->)", re.S)
    if not pat.search(text):
        raise SystemExit(f"README is missing the {name} markers")
    return pat.sub(lambda m: m.group(1) + "\n" + body + "\n" + m.group(2), text)


def main():
    out = subprocess.run([APP, "--dump-layout", "--no-socket"], check=True, capture_output=True, text=True).stdout
    layout = json.loads(out)
    with open(os.path.join(ROOT, "layout.json"), "w") as fh:
        json.dump(layout, fh, indent=2, sort_keys=True, ensure_ascii=False)
        fh.write("\n")
    readme_path = os.path.join(ROOT, "README.md")
    with open(readme_path) as fh:
        readme = fh.read()
    readme = replace_block(readme, "controls", controls_table(layout))
    readme = replace_block(readme, "menus", menus_table(layout))
    readme = replace_block(readme, "canvas", canvas_table(layout))
    with open(readme_path, "w") as fh:
        fh.write(readme)
    print(f"wrote layout.json ({len(layout['controls'])} controls, {len(layout['menus'])} menu items) and README tables")


if __name__ == "__main__":
    main()
