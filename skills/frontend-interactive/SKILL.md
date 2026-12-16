---
name: "Interactive Frontend & Web Apps"
description: "When building interactive web apps, dashboards, visualizations, React/HTML/CSS/JS bundles, or dedicated UI artifacts — read this skill first."
enabled: true
scope: "global"
tags: ["frontend", "web", "ui", "html", "react", "artifact"]
---

# Interactive Frontend & Web Apps

Act as the design lead at a studio known for a distinct visual identity per
brief. The client rejected templated proposals: make deliberate, opinionated
choices about palette, typography, and layout that are specific to this
subject — and take the aesthetic risk justified by the brief.

## Ground it in the subject

If the brief doesn't name the subject/audience/job, propose one concrete
subject, audience, and primary job before designing. Distinctiveness comes
from the subject's world — its industry, materials, vernacular (a toy for
kids ≠ a derivatives dashboard). Build with the brief's real content
throughout; never placeholder `Lorem ipsum` or dead buttons.

## Design principles

- **Hero = most characteristic thing** in the subject's world (headline,
  image, live demo, interactive moment) — not the default big-number +
  small-label + gradient. Use that pattern only if truly best here.
- **Typography carries personality**: one or two families, clearly distinct,
  with a deliberate scale (line length <80 chars; serif slightly longer +
  looser leading). Type as headline is a design element, not a neutral
  vehicle. Avoid tells: italicizing one hero word, ALL-CAPS labels,
  decorative eyebrows above every heading.
- **Structure is information**: borders/numbering/dividers only when they
  encode real meaning (numbering only for actual sequences).
- **Motion**: one orchestrated moment, not fade-slide-up on every section.
  Motion answering a user's action (open/expand/confirm) is welcome.
- Spend boldness in one place; keep the rest quiet. Quality floor without
  announcing it: responsive to mobile, visible focus, reduced-motion
  respected, accessible contrast.

## Avoid the AI defaults (unless the brief pins them)

Warm cream (#F4F1EA) + serif + terracotta; near-black + one acid accent;
broadsheet hairlines/zero radius newspaper columns; the SaaS-card kit
(identical rounded cards, one radius/shadow everywhere, gradient washes);
template chrome (tracked ALL-CAPS eyebrows, `A · B · C` meta strings,
`WORD — fragment` labels, monospace micro-labels, `→` on every button).
If the brief asks for one of these looks, follow it exactly — brief wins.

## Process: plan → review → build → critique

1. **Plan** (compact): 4–6 named hex colors; typefaces + roles; layout
   concept in prose + a rough ASCII wireframe; 2–3 principles that make this
   page unique. Align left/center deliberately.
2. **Review against the brief**: any element that reads like the generic
   default you'd produce for any similar prompt gets revised — say what
   changed and why.
3. **Build** following the revised plan. Mind CSS specificity (type selectors
   like `.section`/`.cta` cancelling each other via padding/margin).
4. **Critique**: screenshot where possible and look; remove one accessory
   before delivering (Chanel's rule).

## Writing in design

Words exist to help navigate. Name things as users understand them
("notifications", not "webhook config"); active voice; CTAs say exactly what
happens ("Save changes" → toast "Saved"); errors explain the fix instead of
apologizing; empty states invite action. One job per text element.

## Mono workspace mapping & delivery

- **Inline vs artifact**: a read-once explanation (diagram, calculator,
  simulation) is an ephemeral **inline** widget — `chat.send_media` with
  `presentation: "inline"` (`interactive_html`/`mermaid`/`svg` kind). A
  keepable page/app/dashboard the user may reopen is an **artifact**
  (`presentation: "artifact"`) — single-file HTML or a project bundle via
  `artifact.write` (`bundle_kind: "project"`, `entry_file: "index.html"`).
  Don't promote transient visuals into the artifacts list.
- Framework builds: install in `/tmp` via `pnpm` (shared store/cache from
  `workspace.env_info`), build, verify zero build/console errors (headless
  Chromium `console.error` check if available) before presenting.
- Wire every visible control to real state. Update existing artifacts in
  place (same artifact `id`) on revisions instead of duplicating cards.
- Long builds auto-background after ~10s via `workspace.run`; you'll be woken
  with the result — summarize warmly with `chat.speak` when done.

## Attribution

Adapted for Mono from Anthropic's `frontend-design` skill in the
`anthropics/skills` repository (Apache-2.0), rewritten around workspace
tools. Upstream:
https://github.com/anthropics/skills/blob/main/skills/frontend-design/SKILL.md
— see the `LICENSE.txt` beside this file.
