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

## Hyphenation patterns (`hyph/`)

CoolReader hyphenation dictionaries copied from `../xtc-converter.web.app/hyph/`.
Each file's XML header names its upstream source in the `hyph-utf8` package
(TeX hyphenation patterns, originally from http://www.hyphenation.org/tex);
see the header of each `.pattern` file for its title, copyright and notice.

| File | Upstream source (per file header) |
| --- | --- |
| `en.pattern` | `tex-hyph/hyph-utf8/.../hyph-en-us.tex` — American English; Copyright (C) 1990, 2004, 2005 Gerard D.C. Kuiken |
| `de.pattern` | `tex-hyph/hyph-utf8/.../hyph-de-1996.tex` — German, reformed orthography (2006); Deutschsprachige Trennmustermannschaft |
| `fr.pattern` | `tex-hyph/hyph-utf8/.../hyph-fr.tex` — French; Copyright (C) 1994-2002 Daniel Flipo, Bernard Gaulle, 2016 Arthur Reutenauer |
| `es.pattern` | `tex-hyph/hyph-utf8/.../hyph-es.tex` — Spanish; Copyright (C) 1993, 1997 Javier Bezos, 2001-2019 Javier Bezos, CervanTeX |
