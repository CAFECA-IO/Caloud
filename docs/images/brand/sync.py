# Info: (20261225 - Luphia) FR-UI-04 同步獨立頁面及橫式字標中的向量路徑。
import base64
import re
import xml.etree.ElementTree as ET
from pathlib import Path

brand = Path(__file__).resolve().parent
repo = brand.parents[2]


def symbol(file, size, color):
    svg = ET.parse(brand / file).getroot()
    path = svg.find("{http://www.w3.org/2000/svg}path").attrib["d"]
    return (f'<svg viewBox="{svg.attrib["viewBox"]}" width="{size}" height="{size}" aria-hidden="true">'
            f'<path fill="{color}" d="{path}"/></svg>')


def replace(path, pattern, content):
    text = path.read_text()
    updated, count = re.subn(pattern, lambda match: content, text, flags=re.S)
    if count != 1:
        raise ValueError(f"{path}: expected one match, found {count}")
    if updated != text:
        path.write_text(updated)


for theme, color in (("light", "#1454d9"), ("dark", "#80afff")):
    mark = symbol("caloud-mark.svg", 460, color)
    replace(brand / f"caloud-logo-{theme}.svg", r'(?<=aria-label="Caloud">).*?(?=<g transform="translate\(-110 0\)")',
            f'\n<g transform="translate(10 30)">{mark}</g>\n')

    word = ET.parse(brand / f"caloud-logo-{theme}.svg").getroot()[-1][0]
    word_path = " ".join(f'{key}="{value}"' for key, value in word.attrib.items())
    stacked = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1100 1120" width="275" height="280" role="img" aria-label="Caloud">\n'
               f'<g transform="translate(0 -137.5)">{symbol("caloud-mark.svg", 1100, color)}</g>\n'
               f'<g transform="translate(-572 735)"><path {word_path}/></g>\n</svg>\n')
    (brand / f"caloud-stacked-{theme}.svg").write_text(stacked)

favicon = base64.b64encode((brand / "caloud-favicon-16.svg").read_bytes()).decode()
icon = f'<link rel="icon" type="image/svg+xml" sizes="any" href="data:image/svg+xml;base64,{favicon}">'
for page in ("index", "guide"):
    path = repo / "deploy/site" / f"{page}.html"
    replace(path, r'<link rel="icon"[^>]*>', icon)
    replace(path, r'(?<=aria-label="Caloud 首頁">)\s*<svg.*?</svg>',
            "\n      " + symbol("caloud-favicon-32.svg", 28, "var(--accent)"))

edge = repo / "crates/caloud-proxy/src/pages.rs"
replace(edge, r'(?<=%HEAD%<title>%TITLE%</title>)<link rel="icon"[^>]*>', icon)
replace(edge, r'(?<=<footer class="foot"><a href="https://caloud.tw">)<svg.*?</svg>',
        symbol("caloud-favicon-16.svg", 16, "var(--accent)"))
replace(repo / "docs/design/project-review.html", r'(?<=<h2 row brand>)<svg.*?</svg>',
        symbol("caloud-favicon-32.svg", 32, "#80afff"))
replace(repo / "docs/design/service-health.html", r'(?<=<span data-mark>)<svg.*?</svg>',
        symbol("caloud-favicon-32.svg", 32, "var(--color-accent)"))
