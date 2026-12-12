# Extraction

- Source: MonoHarness@`292c7435`, path `plugins/workspace/` → repository root.
- History attribution: `EXTRACTION-HISTORY.txt` (`git log --follow -- plugins/workspace`; `git-filter-repo` unavailable, no history rewrite in source).
- Package/binary: `plugin-workspace` `0.1.0`, edition 2024, Apache-2.0. Gateway plugin id stays `workspace`.
- Manifest changes vs source (only): standalone `[workspace]` root + explicit versions, per-package lints matching MonoHarness, `monoharness-body-kit`/`monoharness-body-sdk` → `{ version = "0.1.0", path = "../Mono-SDK/..." }`, independent `Cargo.lock`. No `.rs` changes in the extraction commit.
- PDF consolidation (separate commit, per MonoHarness OpenSpec change `merge-pdf-into-workspace`): `plugins/pdf-reader` sources merged in as `src/pdf_body.rs`, `src/pdf_config.rs`, `src/pdf_rag.rs` behind combined `WorkspacePdfBody`; canonical identity `plugin-workspace`/`cap:workspace`; config only via `workspace.toml` `[pdf]` + `pdf_enabled`; deps added `base64`, `lopdf`, `reqwest`. No standalone `pdf-reader` plugin id, config file, state path, alias, or shim (owner: unreleased, clean canonical only). The temporary standalone `Mono-PDFReader` staging tree was left untouched and superseded.
- Localized metadata: `plugin-metadata.json` + `tests/plugin_metadata_tests.rs` (en + id, fallback requested→en→canonical_name; display names carry no Mono prefix).

## Compatibility contract

- Waist-2 `monoharness.body.v1`, protocol `1.0`; compat `(M_msg == M_gw) && (m_msg <= m_gw)` (authority: MonoHarness `crates/protocol`).
- Binary `plugin-workspace` (Gateway discovery by name), config `workspace.toml` via `MONOHARNESS_PLUGIN_CONFIG`, state via `MONOHARNESS_PLUGIN_STATE_DIR`/`MONOHARNESS_BODY_STATE_DIR`; `--root`/`--body-id`/`--place` args unchanged. PDF capabilities (`pdf.*`) keep ids, audience/place/access checks, held-action flow, and blob/get SHA-256 verification, independently permissioned per capability and toggleable via `pdf_enabled`. No migration (clean canonical distribution).

## Gates

1. **SDK publication:** `Mono-SDK` crates unpublished — needs `../Mono-SDK` sibling until crates.io publication.
2. **Conformance:** `monoharness-conformance body --level must` from MonoHarness (`scripts/conformance.sh`).
3. **Cutover:** MonoHarness `plugins/workspace` stays until owner-approved cutover verified. No remote/push/publication.
- OpenSpec: MonoHarness changes `extract-remaining-first-party-plugins` (extends `extract-telegram-whatsapp-pilots`) and `merge-pdf-into-workspace`.
- Verification pending (owner RAM pause; coordinator runs builds): merged-handler tests in `tests/workspace_pdf_tests.rs`, full `cargo test`, clippy, offline discover, B-MUST conformance. `Cargo.lock` will be refreshed by the first build after the PDF deps were added.
