# Changelog

## Unreleased

### Added
- Added `mono.plugin.toml` declaring `activation_events = ["on_startup"]`, `[contributes.ui]` (`chat_panels`: `artifacts`, `files`; `message_parts`: `artifact`; `composer_actions`: `attach_artifact`), `[contributes.capabilities]` metadata (`kind`, `spill`, `label`) for all 30 capabilities, and `[contributes.events] observe = ["session.deleted"]`.
- Added static, zero-build, sandbox-safe bilingual (`en`/`id`) UI bundle under `ui/` (`bridge.js`, `styles.css`, `artifacts.html`, `files.html`, `artifact-card.html`, `attach-artifact.html`) communicating via `postMessage` with `event.source === window.parent` checks.
- Added inbound Waist-2 `blob/get` support for `ws/<actor>/<rel_path>` and `artifact/<actor>/<id>` handles with sandbox enforcement and SHA-256 verification.
- Added `session.deleted` lifecycle event handling (`event/notify`, `event/deliver`, `plugin/event`) to delete artifacts belonging to the removed session.
- Added manifest coverage and `blob/get` / `session.deleted` tests in `tests/plugin_metadata_tests.rs`.
