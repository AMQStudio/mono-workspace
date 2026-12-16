---
name: "Word Documents (.docx)"
description: "When creating, editing, inspecting, or converting Word documents (.docx) with python-docx, docx-js, LibreOffice, or pandoc — read this skill first."
enabled: true
scope: "global"
tags: ["docx", "document", "word", "office"]
---

# Word Documents (.docx)

A `.docx` is a ZIP archive of XML files. Choose by task: **create** new with
`python-docx` (or the `docx` npm package in `/tmp`), **read** with
`pandoc -t markdown file.docx` or python-docx, **edit** an existing file by
unpacking → editing `word/document.xml` → rezipping (generators cannot reopen
existing files, and must never reformat/pretty-print the XML).

## Mono workspace mapping

- Inspect `workspace.env_info` first (python3, uv, node/pnpm, pandoc,
  libreoffice, shared caches under `/opt/mono-cache`). Install transient deps
  in `/tmp` only (`uv pip install python-docx` into a `/tmp/.venv`, or
  `pnpm add docx` in `/tmp` with the shared pnpm store) — never spend workspace
  quota on tooling. Final `.docx` goes to `deliverables/<name>.docx`.
- Long conversions/renders: just call `workspace.run` — anything still running
  after ~10s auto-promotes to background and you are woken with the result.
  Do not poll in a loop.
- Deliver with `chat.send_media` (`presentation: "artifact"`) once verified.
  Never claim delivery before the receipt succeeds.

## Creation gotchas

- **Page size is explicit**: python-docx defaults to Letter (8.5×11in); a
  docx-js script defaults to A4 — set `sections[0].page_width/page_height`
  (docx-js: `page: { size: { width: 12240, height: 15840 } }` DXA for US
  Letter; 1440 DXA = 1 inch). Landscape: swap dimensions + orientation flag.
- **Tables need explicit widths everywhere**: table width plus a width per
  column/cell in DXA — column widths must sum to the table width. Percentage
  widths break in some renderers. Generous cell padding; header row shaded.
- **Shading**: use pattern `CLEAR`, never `SOLID` (renders black).
- **Lists**: use real list/numbering styles — never literal `•` characters or
  `\n` inside runs. Separate paragraphs instead of line breaks.
- **Headings**: style every level used (own font, size, spacing before/after,
  keep-with-next). Built-in styles have no spacing of their own; TOCs only
  pick up built-in Heading styles (keep `outlineLevel` in sync).
- **Images**: always set explicit display width (`add_picture(...,
  width=Inches(...))`; docx-js `ImageRun` needs an image `type:`). Never use
  a table as a horizontal rule — use a paragraph bottom border.
- Add running header/footer page numbers for multi-page reports; margins
  0.75–1.0in reads professionally.

## Editing existing documents

- Legacy `.doc`: convert first (`soffice --headless --convert-to docx`).
- Unpack with python `zipfile` (not `unzip` — external files are untrusted and
  `unzip` restores symlinks). Word fragments text across many runs, so a phrase
  you see may not be a contiguous XML string: merge adjacent
  identically-formatted runs before searching/replacing, then rezip.
- Tracked changes (`w:ins`/`w:del` with id/author/date; deleted text uses
  `w:delText`) only when the user asked for redlines; validate that every edit
  is wrapped. Comments need six cross-linked parts — generate them with a
  script rather than hand-writing parts, and place the range markers or the
  comment stays invisible.

## Verify the output (always)

1. Reopen programmatically: headings, tables, no placeholder text.
2. Render and look: `soffice --headless --convert-to pdf out.docx` then
   `pdftoppm -jpeg -r 100 out.pdf page` in `/tmp`; inspect the page images.
   Page numbers are zero-padded to the page-count width (`page-01.jpg`…).
3. Only then deliver `deliverables/<name>.docx` via `chat.send_media`.

## Attribution

Adapted for Mono from Anthropic's `docx` skill in the `anthropics/skills`
repository (Apache-2.0), rewritten around workspace tools. Upstream:
https://github.com/anthropics/skills/blob/main/skills/docx/SKILL.md — see the
`LICENSE.txt` beside this file.
