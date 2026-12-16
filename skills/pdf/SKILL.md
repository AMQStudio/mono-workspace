---
name: "PDF Reading & Generation (.pdf)"
description: "When extracting content from PDFs, merging/splitting PDFs, filling forms, or generating polished PDF reports — read this skill first."
enabled: true
scope: "global"
tags: ["pdf", "report", "document"]
---

# PDF Reading, Generation & Forms (.pdf)

## Mono workspace mapping

- Prefer built-in `pdf.*` capabilities for staged PDF attachments when
  available. For workspace PDFs/complex layouts use Python (`pypdf`,
  `pdfplumber`, `pymupdf`) or CLI tools (`pdftotext`, `pdftoppm`, `pdfinfo`,
  `pdfimages`, `qpdf`) via `workspace.run`.
- Install deps in `/tmp` only (`uv pip install pypdf pdfplumber pymupdf`,
  shared cache under `/opt/mono-cache`); deliverables go to
  `deliverables/<name>.pdf`. Long OCR/conversions auto-background after ~10s
  and wake you — don't poll.
- Deliver finished PDFs with `chat.send_media` (`presentation: "artifact"`).

## Reading

```python
from pypdf import PdfReader
reader = PdfReader("document.pdf")
text = "".join(p.extract_text() or "" for p in reader.pages)
print(reader.metadata.title, len(reader.pages))
```

- **Layout-faithful text & tables**: `pdfplumber` (`extract_text(x_tolerance=...)`,
  `extract_tables()`); fall back to table settings (`vertical_strategy="lines"`)
  when rules are weak. Export tables with pandas `to_excel` when the user wants
  data out.
- **Scanned PDFs**: check if text layer is empty/near-empty → OCR
  (`ocrmypdf`/`tesseract` if installed) and say so; don't present empty output
  as "no content".
- **Images**: `pdfimages -list` to inventory, extract with `pdfimages -png`
  or pymupdf pixmaps at native resolution.

## Manipulate (pypdf)

- **Merge**: append every page of each input in order into one `PdfWriter`.
- **Split/extract pages**: one writer per output page/range.
- **Rotate**: `page.rotate(90)`.
- **Watermark**: build the stamp page (reportlab), `page.merge_page(stamp)`.
- **Encrypt/decrypt**: `writer.encrypt(user_password)`; decrypt with
  `PdfReader(..., password=...)` only for files the user owns/supplied.
- Preserve metadata; don't finalize a merged file with wrong title/author.

## Fill forms (AcroForm)

1. Inspect: `reader.get_fields()` — names, types (`/Tx`, `/Btn`, `/Ch`), current values.
2. If empty, the PDF isn't fillable: detect appearance-less fields or use
   pymupdf widget iteration; flat overlays only as a last resort and say so.
3. Fill: `writer.update_page_form_field_values(page, name, value)` per page
   that carries the field (`auto_regenerate=True`), choices must match
   `/Opt` values exactly, checkboxes use their on-state name (`/Yes`).
4. Verify by re-reading `get_fields()` on the output before delivering.

## Create polished PDFs

- HTML/CSS → PDF: `weasyprint` (best CSS paged-media: `@page` margins,
  counters `Page X of Y`, `break-inside: avoid` on cards/rows) or headless
  Chromium print-to-PDF. Programmatic: `reportlab` Platypus. Conversion:
  pandoc + typst/LaTeX.
- Embed charts as ≥200 DPI PNG/SVG (see diagrams skill); set document
  metadata (title/author); consistent fonts (embed or subset).

## QA & deliver

`pdfinfo` page count + file size non-zero; render key pages with
`pdftoppm -jpeg -r 100` in `/tmp` and visually check clipping/orphan headings;
re-extract text from the output to confirm content actually landed. Then
`chat.send_media` the PDF as an artifact.

## Attribution

Adapted for Mono from Anthropic's `pdf` skill in the `anthropics/skills`
repository (Apache-2.0), rewritten around workspace tools. Upstream:
https://github.com/anthropics/skills/blob/main/skills/pdf/SKILL.md — see the
`LICENSE.txt` beside this file.
