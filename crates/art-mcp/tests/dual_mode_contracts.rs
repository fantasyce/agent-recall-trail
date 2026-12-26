use art_core::{ArtPaths, ClientKind, SpaceId};
use art_mcp::{ArtLegacyMcpServer, ArtV2McpServer};

#[test]
fn mode_a_v2_exposes_exact_eight_tools_without_legacy_aliases() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = ArtPaths::new(tmp.path()).unwrap();
    let server = ArtV2McpServer::open(
        &paths,
        SpaceId::parse("personal").unwrap(),
        ClientKind::parse("antigravity").unwrap(),
    )
    .unwrap();
    assert_eq!(
        server.tool_names(),
        vec![
            "art_consolidate",
            "art_doc_publish",
            "art_feedback",
            "art_health",
            "art_playbook",
            "art_read",
            "art_recall",
            "art_remember",
        ]
    );

    // v2 art_feedback exposes 6-value signal enum.
    let fb_schema = server
        .tool_schemas()
        .into_iter()
        .find(|s| s["name"] == "art_feedback")
        .unwrap();
    let text = fb_schema.to_string();
    for sig in [
        "helpful", "harmful", "relevant", "stale", "conflict", "unsafe",
    ] {
        assert!(
            text.contains(sig),
            "missing v2 signal {sig} in schema: {text}"
        );
    }
}

#[test]
fn mode_b_legacy_exposes_exact_six_tools_with_four_feedback_signals() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = ArtPaths::new(tmp.path()).unwrap();
    let server = ArtLegacyMcpServer::open(&paths, "financial-pa").unwrap();
    assert_eq!(
        server.tool_names(),
        vec![
            "art_feedback",
            "art_health",
            "art_memory_capture",
            "art_memory_consolidate",
            "art_read",
            "art_recall",
        ]
    );

    // Legacy art_feedback keeps v1 4-value enum (Reviewer Nit #3).
    let fb_schema = server
        .tool_schemas()
        .into_iter()
        .find(|s| s["name"] == "art_feedback")
        .unwrap();
    let text = fb_schema.to_string();
    for sig in ["relevant", "stale", "conflict", "unsafe"] {
        assert!(text.contains(sig), "missing legacy signal {sig}: {text}");
    }
    assert!(
        !text.contains("\"helpful\""),
        "legacy schema must not expose helpful: {text}"
    );
    assert!(
        !text.contains("\"harmful\""),
        "legacy schema must not expose harmful: {text}"
    );
}
