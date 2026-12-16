---
name: "Interactive Frontend & Web Apps"
description: "When building interactive web apps, dashboards, visualizations, React/HTML/CSS/JS bundles, or dedicated UI artifacts — read this skill first."
enabled: true
scope: "global"
tags: ["frontend", "web", "ui", "html", "react", "artifact"]
---

# Interactive Frontend & Web Apps

## Workflow

1. **Choose output structure**:
   - For self-contained interactive tools, calculators, dashboards, games, or landing prototypes: build either a clean single-file HTML/CSS/JS artifact or a multi-file `project` artifact bundle via `artifact.write` (`bundle_kind: "project"` with `entry_file: "index.html"` or React/Vite build output).
   - For framework builds (React, Tailwind, Three.js, etc.), install deps via `pnpm`/`npm` in `/tmp` or workspace with shared cache env vars, build production bundle, and verify zero build/console errors before writing/updating the artifact.
2. **High-craft UI & UX standards**:
   - Establish intentional visual hierarchy, coherent typography, responsive desktop/mobile layout, accessible contrast, crisp spacing, smooth micro-interactions, and realistic domain data (never placeholder `Lorem ipsum` or dead buttons).
   - Wire every visible control (filters, tabs, sliders, forms, exports) to real state updates.
3. **Verify before presenting**:
   - Syntax-check and bundle-check JS/TS (`node --check` or Vite/esbuild) and run headless Chromium check if available to confirm zero runtime `console.error` / uncaught exceptions.
   - Update existing artifacts in-place (preserving artifact `id`) rather than creating duplicate artifact cards on revisions.
   - Present dedicated interactive web artifacts clearly (`chat.speak` summary + artifact reference; `presentation: "dedicated"` when delivering standalone visual media).
