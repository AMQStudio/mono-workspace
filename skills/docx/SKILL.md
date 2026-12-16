---
name: "Word Documents (.docx)"
description: "When creating, editing, inspecting, or converting Word documents (.docx) with python-docx, LibreOffice, or pandoc — read this skill first."
enabled: true
scope: "global"
tags: ["docx", "document", "word", "office"]
---

# Word Documents (.docx)

## Workflow

1. **Inspect environment first**: Call `workspace.env_info` to check available toolchains (`python3`, `uv`, `pandoc`, `libreoffice`). Install Python packages on demand inside `/tmp` with `uv pip install` or `uvx` (or `pip install` into a `/tmp/.venv`) so workspace quota is preserved for final deliverables.
2. **Generate clean `.docx` via `python-docx`** (preferred for custom styles, tables, headers/footers, embedded charts/images) or `pandoc` (for Markdown -> `.docx` conversion with a reference template):
   - Use semantic Heading 1/2/3 styles, clean typography, generous table cell padding, explicit column widths, and page margins (`0.75in–1.0in`).
   - Add running header/footer page numbers when producing multi-page reports.
   - Insert charts or PNG diagrams generated beforehand via `add_picture(..., width=Inches(...))`.
3. **Visual QA before delivering**:
   - Inspect text structure with `python -c "import docx; ..."` to confirm headings, tables, and zero placeholder text.
   - If LibreOffice (`soffice`) + `pdftoppm` are available, render pages to PNG in `/tmp` and verify layout cleanliness.
4. **Deliver to the user cleanly**:
   - Write the final `.docx` inside the workspace (e.g. `deliverables/<name>.docx`).
   - Call `chat.send_media` with `path` set to that `.docx` (plus `caption` and `presentation: "inline"` or `"dedicated"` if producing a primary document card) rather than inventing download links.
