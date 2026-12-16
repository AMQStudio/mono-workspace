---
name: "Presentations (.pptx)"
description: "When creating, redesigning, or converting slide decks (.pptx) with python-pptx or PptxGenJS — read this skill first."
enabled: true
scope: "global"
tags: ["pptx", "slides", "presentation", "deck"]
---

# Presentations (.pptx)

A `.pptx` is a ZIP of XML parts. **Create** with `pptxgenjs` (Node, in `/tmp`)
or `python-pptx` (via `uv`); **edit** existing decks by unpacking → editing
`ppt/slides/slideN.xml` → rezipping; **read** by extracting slide text/tables
with python-pptx.

## Mono workspace mapping

- Inspect `workspace.env_info` first. Deps install in `/tmp` only
  (`pnpm add pptxgenjs` with the shared store, or `uv` venv) — deliverable
  `.pptx` lands in `deliverables/<deck>.pptx`.
- Renders/conversions >10s: `workspace.run` auto-promotes to background and
  wakes you — never poll in a loop.
- Deliver verified decks via `chat.send_media` (`presentation: "artifact"`).

## pptxgenjs gotchas (creation)

- **Set `pres.layout` before adding slides.** Default `LAYOUT_16x9` is
  10" × 5.625"; `LAYOUT_WIDE` is 13.3" × 7.5". Shapes past the edge are
  written, not clamped — they silently vanish.
- **Hex colors: never `#`, never 8 digits** (`"FF0000"`, not `"#FF0000"` or
  `"00000020"` — both corrupt the file). Translucency: `transparency: 0-100`
  on fills/images, `opacity: 0.0-1.0` on shadows.
- **pptxgenjs mutates option objects in place** — build a fresh options/shadow
  object per call; never share. One `new pptxgen()` per output file.
- Shadow `offset` must be ≥ 0 (negative corrupts); cast upward with
  `angle: 270` + positive offset. The letter-spacing option is `charSpacing`,
  not `letterSpacing` (silently ignored).
- **Lists**: `bullet: true` per item, never a literal `•`; `breakLine: true`
  on every array item except the last; space paragraphs with
  `paraSpaceAfter`, not `lineSpacing`.
- `rectRadius` only works on `ROUNDED_RECTANGLE`. No gradient fills — use a
  gradient image as background. Every `addText` without a placeholder needs
  `isTextBox: true` (accessibility) and `margin: 0` when aligning with shapes.
- Speaker notes: `slide.addNotes("...")` once per slide — never a text box.
- **Keep charts native** (`addChart`): style them (`showTitle`+`title`,
  `showValue: true` + `dataLabelPosition`, `chartColors` from your palette,
  quiet gridlines). On stacked bars `dataLabelPosition` must be `ctr`,
  `inEnd`, or `inBase` (`outEnd` corrupts). Combo charts with
  `secondaryValAxis` also need both `valAxes` and `catAxes` declared or
  PowerPoint discards the chart. Only non-native chart types (Sankey, chord,
  network) go in as rendered images.
- Icons: render SVG icons, rasterize ≥256px, insert as
  `addImage({ data: "image/png;base64," + buf })`.
- `pres.company` and slide-master titles are written unescaped — escape `&`
  as `&amp;` there or the XML breaks.

## Structured decks (default for new decks)

1. **Theme first**: named fonts + a scheme palette (`dk1/lt1/dk2/lt2`,
   `accent1…6`). Titles take the heading font, body the body font (chart text
   is hard-coded Arial — use `+mn-lt`/`+mj-lt` theme refs there).
2. **Layouts as frames**: one slide layout per frame type (title, section
   divider, title-only, chart+commentary, table); footer/logo/page number on
   the layout, never per slide. Fill placeholders **by name** and trust the
   layout's styling; a misspelled placeholder name fails silently.
3. **Sections**: add a section before its first slide; every slide declares
   its section or it lands in a stray default section.

## Editing existing decks/templates

- Do structural work (add/delete/reorder slides) **before** editing slide
  content; duplicate slides with proper package bookkeeping (never copy slide
  XML files by hand); run orphan cleanup after deletions; rezip from inside
  the unpacked dir after removing the old archive.
- python-pptx limits: can't duplicate slides, `text_frame.text = "..."`
  collapses formatting (assign `run.text`), can't read SVG/EMF template art.
- Template slots ≠ source items: fewer people than slots → delete the whole
  extra group (image + text boxes), don't just clear text. One `<a:p>` per
  list item; bullets inherit from the layout — never literal `•`.

## Content & design

- **One message per slide.** Pyramid structure: main message → executive
  summary preview → sections → conclusion with next steps. Size to the talk
  (~1.5–2 min/slide for a live deck; pre-read decks carry the narrative).
- **Dominance over equality**: one ground color at 60–70% weight, 1–2
  supporting tones, one sharp accent. Dark/light sandwich (dark title +
  closing, light content) or commit to dark throughout.
- Pick ONE visual motif and repeat it (rounded image frames, icons in colored
  circles). Never a color bar/accent stripe as the motif.
- Type hierarchy: titles ≥26pt bold, body ≥13pt, max 3–5 short bullets per
  zone, generous whitespace, no overflow past slide margins.

## QA & deliver

Audit slide count, non-empty titles, bounding boxes inside the canvas;
render thumbnails (`soffice --headless --convert-to pdf` → `pdftoppm`) in
`/tmp` and eyeball them. Then `chat.send_media` the `.pptx` as an artifact.

## Attribution

Adapted for Mono from Anthropic's `pptx` skill in the `anthropics/skills`
repository (Apache-2.0), rewritten around workspace tools. Upstream:
https://github.com/anthropics/skills/blob/main/skills/pptx/SKILL.md — see the
`LICENSE.txt` beside this file.
