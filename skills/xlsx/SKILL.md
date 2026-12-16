---
name: "Spreadsheets (.xlsx / .csv)"
description: "When building, analyzing, formatting, or auditing Excel workbooks (.xlsx) or financial/data models — read this skill first."
enabled: true
scope: "global"
tags: ["xlsx", "excel", "spreadsheet", "data"]
---

# Spreadsheets (.xlsx / .csv)

## Workflow

1. **Choose tools**:
   - Inspect `workspace.env_info`. Use `python3` with `openpyxl` / `pandas` / `xlsxwriter` installed in `/tmp` (via `uv`), keeping final output files inside the workspace (`deliverables/<name>.xlsx`).
2. **Spreadsheet engineering standards**:
   - Use **live Excel formulas** (`=SUM(...)`, `=AVERAGE(...)`, `=IFERROR(...)`, cross-sheet references) instead of hardcoded calculated totals whenever modeling numbers.
   - Apply explicit number formats (`#,##0`, `0.0%`, `yyyy-mm-dd`, currency formats), styled header rows, frozen top header panes (`freeze_panes`), auto-fitted column widths with safety padding (no `###` truncation), and clear color coding for assumptions vs. formulas.
   - Separate raw inputs, calculations/models, and executive summary tabs cleanly.
3. **Formula & integrity audit**:
   - Verify zero formula syntax errors (`#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`). If LibreOffice (`soffice --headless --convert-to xlsx` or PDF) is installed, recalculate/render to verify evaluated values and layout fit.
4. **Deliver**:
   - Write final `.xlsx` inside the workspace and deliver via `chat.send_media` (`path`). Summarize key findings concisely in `chat.speak` without dumping huge raw tables unless requested.
