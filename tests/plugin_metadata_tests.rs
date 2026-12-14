//! Lightweight contract validation for `plugin-metadata.json`.
//! Deterministic fallback: requested locale -> `en` -> `canonical_name`.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::path::PathBuf;

fn metadata() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin-metadata.json");
    let text = std::fs::read_to_string(&path).expect("plugin-metadata.json present");
    serde_json::from_str(&text).expect("plugin-metadata.json parses")
}

#[test]
fn metadata_contract_en_and_id_present() {
    let m = metadata();
    assert_eq!(m["schema"], 1);
    assert_eq!(m["id"], "workspace");
    assert_eq!(
        m["fallback"],
        serde_json::json!(["requested", "en", "canonical_name"])
    );
    for locale in ["en", "id"] {
        let loc = &m["locales"][locale];
        for field in [
            "display_name",
            "summary",
            "description",
            "setup_guidance",
            "permissions",
        ] {
            let v = loc[field].as_str().unwrap_or_default();
            assert!(!v.trim().is_empty(), "{locale}.{field} must be non-empty");
        }
        assert!(
            !loc["display_name"].as_str().unwrap().starts_with("Mono"),
            "{locale}.display_name must not carry the repo Mono prefix"
        );
    }

    let caps = m["technical"]["capabilities"]
        .as_array()
        .expect("technical.capabilities array");
    for required in [
        "artifact.list",
        "artifact.get",
        "artifact.write",
        "artifact.version",
    ] {
        assert!(
            caps.iter().any(|c| c.as_str() == Some(required)),
            "technical.capabilities missing {required}"
        );
    }
    for cap in caps {
        let cap_id = cap.as_str().expect("capability string");
        for locale in ["en", "id"] {
            let label = m["locales"][locale]["labels"][cap_id]
                .as_str()
                .unwrap_or_default();
            assert!(
                !label.trim().is_empty(),
                "locales.{locale}.labels missing non-empty label for {cap_id}"
            );
        }
    }
}
