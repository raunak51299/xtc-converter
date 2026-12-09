# Bundled assets

Files embedded in the binary via `include_bytes!` (see `src/assets.rs`) and
extracted to a cache directory on first run.

## Fonts (`fonts/`)

Copied from `../x4converter.rho.sh/fonts/`. Each family is licensed under the
SIL Open Font License 1.1 (OFL); the matching OFL text from the `google/fonts`
repository is bundled alongside.

| File | Source | License |
| --- | --- | --- |
| `Literata-Regular.ttf`, `Literata-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `Literata-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/literata/OFL.txt) |
| `EBGaramond-Regular.ttf`, `EBGaramond-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `EBGaramond-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/ebgaramond/OFL.txt) |
| `CrimsonPro-Regular.ttf`, `CrimsonPro-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `CrimsonPro-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/crimsonpro/OFL.txt) |
| `NotoSerif-Regular.ttf`, `NotoSerif-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `NotoSerif-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/notoserif/OFL.txt) |
| `NotoSans-Regular.ttf`, `NotoSans-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `NotoSans-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/notosans/OFL.txt) |
| `SourceSerif4-Regular.ttf`, `SourceSerif4-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `SourceSerif4-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/sourceserif4/OFL.txt) |
| `Lora-Regular.ttf`, `Lora-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `Lora-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/lora/OFL.txt) |
| `OpenSans-Regular.ttf`, `OpenSans-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `OpenSans-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/opensans/OFL.txt) |
| `Merriweather-Regular.ttf`, `Merriweather-Italic.ttf` | `../x4converter.rho.sh/fonts/` | SIL OFL 1.1 — `Merriweather-OFL.txt` (https://raw.githubusercontent.com/google/fonts/main/ofl/merriweather/OFL.txt) |

Family names registered by crengine (from each TTF's name table), as used
in the settings font list: Literata, EB Garamond, Crimson Pro, Noto Serif,
Noto Sans, Source Serif 4, Lora, Open Sans, Merriweather.

## Hyphenation patterns (`hyph/`)

CoolReader hyphenation dictionaries (54 files). The original 26 came from
`../xtc-converter.web.app/hyph/` (`ar bg bn cs da de el en en-gb es fa fi fr gu
hu it mr nl pa pl pt ru ta te uk zh-latn-pinyin`) and are kept unchanged. The
28 added for full coverage — `ca cy eo et eu fur ga gl hr hy is ka la lt lv mk
no oc pms pt-br rm ro sk sl sr sv tr zu` — were copied from
`../x4converter.rho.sh/patterns/` (crengine/TeX patterns, renamed from e.g.
`Swedish.pattern` to the language code `<code>.pattern` the rho.sh dropdown
uses) and given the `title`/`lang`/`lefthyphenmin`/`righthyphenmin`
attributes crengine's `HyphDictionaryList::open` requires on
`<HyphenationDescription>` (the rho.sh copies ship without them and would
otherwise never register). Each file's XML header names its upstream source
in the `hyph-utf8` package (TeX hyphenation patterns, originally from
http://www.hyphenation.org/tex); see the header of each `.pattern` file for
its title, copyright and notice.

Examples: `en.pattern` — American English; Copyright (C) 1990, 2004, 2005
Gerard D.C. Kuiken. `de.pattern` — German, reformed orthography (2006);
Deutschsprachige Trennmustermannschaft. `fr.pattern` — French; Copyright
(C) 1994-2002 Daniel Flipo, Bernard Gaulle, 2016 Arthur Reutenauer.
`es.pattern` — Spanish; Copyright (C) 1993, 1997 Javier Bezos, 2001-2019
Javier Bezos, CervanTeX.
