---
name: "PDF Reading & Generation (.pdf)"
description: "When extracting content from PDFs, merging/splitting PDFs, filling forms, or generating polished PDF reports — read this skill first."
enabled: true
scope: "global"
tags: ["pdf", "report", "document"]
---

# PDF Reading & Generation (.pdf)

## Workflow

1. **Reading existing PDFs**:
   - Prefer built-in `pdf.*` capabilities when available for staged PDF attachments.
   - For workspace PDFs or complex tables/layouts, use `python3` (`pypdf`, `pdfplumber`, `pymupdf`) or `pdftotext` / `pdftoppm` via `workspace.run`.
2. **Generating polished PDFs**:
   - Use `weasyprint` (HTML+CSS -> PDF), `reportlab`, `pandoc` + `typst`/LaTeX, or headless Chromium print-to-PDF depending on available tools in `workspace.env_info`.
   - Enforce clean page margins (`@page` CSS or document geometry), consistent header/footer pagination (`Page X of Y`), crisp embedded tables (`break-inside: avoid` on rows/cards), and high-DPI charts (`>= 200 DPI`).
3. **Visual QA & Delivery**:
   - Check generated page count (`pdfinfo` or `pypdf`) and ensure zero clipped sections or orphan headings. Convert key pages to PNG via `pdftoppm` in `/tmp` if available to inspect alignment.
   - Deliver the final `.pdf` via `chat.send_media` (`path` inside workspace).
