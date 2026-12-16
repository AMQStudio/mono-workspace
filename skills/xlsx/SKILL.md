---
name: "Spreadsheets (.xlsx / .csv)"
description: "When building, analyzing, formatting, or auditing Excel workbooks (.xlsx) or financial/data models — read this skill first."
enabled: true
scope: "global"
tags: ["xlsx", "excel", "spreadsheet", "data"]
---

# Spreadsheets (.xlsx / .csv)

| Task | Approach |
|---|---|
| Create/edit with formulas & formatting | `openpyxl` |
| Bulk data in/out | `pandas` (`read_excel`, `to_excel`) |
| Quick look at a sheet | `python -c` dump via openpyxl (no coordinates needed to skim) |

## Mono workspace mapping

- Inspect `workspace.env_info` first. Install into `/tmp` only
  (`uv pip install openpyxl pandas`, shared cache under `/opt/mono-cache`) —
  the workspace keeps only the final `deliverables/<name>.xlsx`.
- Recalculation via LibreOffice headless may take a while: call
  `workspace.run` normally; >10s runs auto-promote to background and wake you
  with the result. Don't poll.
- Deliver with `chat.send_media` (`presentation: "artifact"`); summarize key
  findings in `chat.speak` without dumping huge raw tables.

## Requirements for every output

- **Professional font** (Calibri/Arial/Times) throughout unless told otherwise.
- **Zero formula errors.** If `recalc` (below) reports errors, fix and rerun.
  To prove an error predates you, load the *original* with `data_only=True`
  and inspect that cell.
- **Formulas, never hardcoded results**: write `=SUM(B2:B9)`, not the
  Python-computed total. The workbook must recalculate when inputs change.
- **Follow the spec literally** — exact tab names, headers, and any formula the
  user spelled out.
- **Document assumptions** where the reader sees them (cell comment or adjacent
  cell); cite sources (`Source: Annual Report FY2024, Revenue Note`); say when
  a number came from the user.
- A workbook **created for someone to fill in** gets a short legend naming the
  editable cells plus one example row. Never add an example row to a file you
  were asked to edit. **Editing existing files: match their conventions** —
  find the designated input cells (distinct color/fill), write only there,
  leave existing formulas untouched.

## Recalculate (mandatory when formulas exist)

openpyxl writes formulas with **no cached values** — until recalculation every
formula cell reads back as `None` to pandas/previewers. Recalculate with
LibreOffice headless (`soffice --headless --convert-to xlsx` turns values, or
convert to pdf/csv to read evaluated results), then verify no
`#REF!/#DIV/0!/#VALUE!/#NAME?` appears. A clean recalc proves formulas
*evaluate*, not that they are *right* — spot-check 2–3 formulas pull the values
you expect before building the whole grid.

## Formula survival rules

- Prefer Excel-2007-era functions: `SUMIFS`, `SUMPRODUCT`, `INDEX`, `MATCH`,
  `IFERROR`.
- Post-2007 functions need an `_xlfn.` prefix in the XML (openpyxl writes
  verbatim): `_xlfn.TEXTJOIN`, `_xlfn.CONCAT`, `_xlfn.IFS`, `_xlfn.SWITCH`,
  `_xlfn.MAXIFS`, `_xlfn.MINIFS` — bare names yield `#NAME?`.
- **Never use** `XLOOKUP`, `XMATCH`, `SORT`, `FILTER`, `UNIQUE`, `SEQUENCE` —
  LibreOffice in this environment cannot evaluate them and openpyxl files have
  no spill metadata. Sort/filter/dedupe in Python; look up with `INDEX`/`MATCH`.

## openpyxl gotchas

- Reading a model takes **two loads**: `data_only=True` gives cached values
  (formulas gone); default gives formulas (no values). Saving a
  `data_only=True` workbook destroys all formulas — never save from it.
- Formula cells on a just-written file read `None` until recalculated.
- Merged cells: write only the top-left anchor; others are read-only
  `MergedCell`s.
- `.xlsm` needs `keep_vba=True` or macros are lost. Saving drops text
  boxes/shapes/slicers — check `xl/drawings/` first and warn the user.
- Quote sheet names with spaces in cross-sheet refs: `='Assumptions'!$B$5`.
- Every new formula needs its own `number_format` (date, %, currency) — a
  date otherwise shows as `45337`, 30% as `0.3`.
- Charts: set `chart.legend.overlay=False`, title overlays off, and
  `x_axis.delete=False` / `y_axis.delete=False` or titles/axes get hidden.

## Financial models

Colors: blue text = hardcoded inputs, black = formulas, green = links to
another sheet, red = links to another file, yellow fill = cells to fill in.
Numbers: currency `$#,##0` with the unit in the header (`Revenue ($mm)`),
negatives in parentheses, percentages `0.0%` **stored as fractions**
(0.15 renders 15.0%), years as text. Every assumption in its own labeled cell
referenced by formulas (`=B5*(1+$B$6)`, never `=B5*1.05`); keep formulas
consistent across periods; guard zero denominators.

## Attribution

Adapted for Mono from Anthropic's `xlsx` skill in the `anthropics/skills`
repository (Apache-2.0), rewritten around workspace tools. Upstream:
https://github.com/anthropics/skills/blob/main/skills/xlsx/SKILL.md — see the
`LICENSE.txt` beside this file.
