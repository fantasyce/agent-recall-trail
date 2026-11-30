use std::str::FromStr;

use art_domain::{
    agent::{AgentId, ArtPaths, HostKind},
    anchor::AnchorKind,
    memory::{MemoryPayload, SemanticPayload, Sensitivity},
};
use art_mcp::{
    ArtMcpServer, CaptureOrigin, FeedbackInput, HealthInput, KnowledgeDirectPublishInput,
    MemoryCaptureInput, MemoryConsolidateInput, MemoryScopeType, RecallInput, RelationLinkInput,
    SourceAnchorInput,
};
use art_retrieval::{RecallDetail, RetrievalMode};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::json;
use tempfile::tempdir;

fn setup_server(agent_name: &str, host: HostKind) -> (tempfile::TempDir, ArtPaths, ArtMcpServer) {
    let dir = tempdir().unwrap();
    let paths = ArtPaths::from_explicit_root(dir.path()).unwrap();
    let agent = AgentId::from_str(agent_name).unwrap();
    std::fs::create_dir_all(paths.profiles_dir()).unwrap();
    let profile = art_domain::agent::AgentProfile {
        agent_id: agent.clone(),
        host,
        schema_version: 1,
    };
    std::fs::write(
        paths.agent_profile(&agent),
        serde_json::to_vec_pretty(&profile).unwrap(),
    )
    .unwrap();
    let server = ArtMcpServer::open(&paths, agent, [7u8; 32]).unwrap();
    (dir, paths, server)
}

#[tokio::test]
async fn antigravity_host_autonomous_publish_and_supersede_flow() {
    let (dir, _paths, mut server) = setup_server("antigravity-primary", HostKind::Antigravity);

    // 1. Default mode is human_review -> autonomous publish must fail closed!
    let health = server
        .art_health(Parameters(HealthInput {}))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(health["governance_mode"], json!("human_review"));

    let doc_path = dir.path().join("app-sweep-v32.md");
    std::fs::write(
        &doc_path,
        "# App Sweep 3.2.0\nMenu-bar-first macOS cleaning suite with zero telemetry.\n",
    )
    .unwrap();

    let blocked = server
        .art_knowledge_publish(Parameters(KnowledgeDirectPublishInput {
            knowledge_key: "project.app-sweep.product".into(),
            title: "App Sweep 3.2.0".into(),
            applicability: "macOS 12+ local agents".into(),
            markdown: "# App Sweep 3.2.0\nMenu-bar-first macOS cleaning suite.".into(),
            sensitivity: Sensitivity::Internal,
            source_refs: vec![format!("file:{}", doc_path.display())],
            idempotency_key: "auto-pub-blocked-1".into(),
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(blocked["reason_code"], json!("AUTONOMOUS_DISABLED"));

    // 2. Enable autonomous_local -> one-shot autonomous publish succeeds with agent_autonomous audit!
    server.test_only_set_autonomous_mode(true).unwrap();
    let health2 = server
        .art_health(Parameters(HealthInput {}))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(health2["governance_mode"], json!("autonomous_local"));

    let pub1 = server
        .art_knowledge_publish(Parameters(KnowledgeDirectPublishInput {
            knowledge_key: "project.app-sweep.product".into(),
            title: "App Sweep 3.2.0 build67".into(),
            applicability: "macOS 12+ local agents".into(),
            markdown: "# App Sweep 3.2.0\nMenu-bar-first macOS cleaning suite with zero telemetry."
                .into(),
            sensitivity: Sensitivity::Internal,
            source_refs: vec![format!("file:{}", doc_path.display())],
            idempotency_key: "auto-pub-v320-1".into(),
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(pub1["status"], json!("published"));
    assert_eq!(pub1["actor_type"], json!("agent_autonomous"));
    assert_eq!(pub1["edition_number"], json!(1));

    // 3. Publish a newer edition under same knowledge_key -> auto-becomes edition 2 (current)
    let pub2 = server
        .art_knowledge_publish(Parameters(KnowledgeDirectPublishInput {
            knowledge_key: "project.app-sweep.product".into(),
            title: "App Sweep 3.2.0 build68".into(),
            applicability: "macOS 12+ local agents".into(),
            markdown: "# App Sweep 3.2.0 build68\nIncludes Darwin Clang module cache cleanup."
                .into(),
            sensitivity: Sensitivity::Internal,
            source_refs: vec![format!("file:{}", doc_path.display())],
            idempotency_key: "auto-pub-v320-2".into(),
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(pub2["status"], json!("published"));
    assert_eq!(pub2["edition_number"], json!(2));

    // 4. Recall with mode=auto finds the latest edition cleanly
    let recall = server
        .art_recall(Parameters(RecallInput {
            query: "app-sweep Darwin Clang".into(),
            mode: RetrievalMode::Auto,
            detail: RecallDetail::Recall,
            include_candidates: false,
            budget_tokens: 1_800,
            max_private_results: Some(5),
            max_knowledge_results: Some(5),
        }))
        .await
        .unwrap()
        .0
        .fields;
    let editions = recall["knowledge_editions"].as_array().unwrap();
    assert_eq!(editions.len(), 1);
    assert_eq!(editions[0]["title"], json!("App Sweep 3.2.0 build68"));
}

#[tokio::test]
async fn autonomous_memory_capture_consolidation_relation_hop_and_feedback() {
    let (_dir, _paths, mut server) = setup_server("codex-primary", HostKind::Codex);
    server.test_only_set_autonomous_mode(true).unwrap();

    // Capture memory A (even without auto_memory global toggle, autonomous_local activates directly!)
    let cap_a = server
        .art_memory_capture(Parameters(MemoryCaptureInput {
            capture_origin: Some(CaptureOrigin::AgentInitiated),
            request_basis: None,
            value_reason: Some("Record app-sweep SDK requirement for future builds".into()),
            session_id: Some("sess-1".into()),
            turn_id: Some("turn-1".into()),
            memory_id: None,
            expected_revision: None,
            title: "App Sweep SDK Requirement".into(),
            summary: "Build app-sweep with MacOSX26.5.sdk when SwiftUIMacros is missing".into(),
            payload: MemoryPayload::Semantic(SemanticPayload {
                statement: "Use MacOSX26.5.sdk for local Swift 6 builds".into(),
                applicability: "app-sweep on macOS 27 CommandLineTools".into(),
                exceptions: vec![],
            }),
            scope_type: MemoryScopeType::Repository,
            scope_key: "app-sweep".into(),
            sensitivity: Sensitivity::Internal,
            idempotency_key: "cap-a-1".into(),
            anchors: vec![SourceAnchorInput {
                kind: AnchorKind::UserStatement,
                locator: "session:sess-1".into(),
                source_version: None,
                source_digest: None,
                excerpt: Some("confirmed during local build".into()),
                metadata: json!({}),
            }],
            entities: vec!["app-sweep".into(), "swift-build".into()],
            unanchored_candidate: false,
            no_persist_provenance: false,
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(cap_a["disposition"], json!("activated"));
    let id_a = cap_a["memory_id"].as_str().unwrap().to_owned();

    // Capture near-duplicate memory B (different wording, high overlap)
    let cap_b = server
        .art_memory_capture(Parameters(MemoryCaptureInput {
            capture_origin: Some(CaptureOrigin::AgentInitiated),
            request_basis: None,
            value_reason: Some("Duplicate build note".into()),
            session_id: Some("sess-1".into()),
            turn_id: Some("turn-2".into()),
            memory_id: None,
            expected_revision: None,
            title: "App Sweep SDK Requirement Updated".into(),
            summary: "Build app-sweep with MacOSX26.5.sdk when SwiftUIMacros is missing on CLT"
                .into(),
            payload: MemoryPayload::Semantic(SemanticPayload {
                statement: "Use MacOSX26.5.sdk for local Swift 6 builds on CLT".into(),
                applicability: "app-sweep on macOS 27 CommandLineTools".into(),
                exceptions: vec![],
            }),
            scope_type: MemoryScopeType::Repository,
            scope_key: "app-sweep".into(),
            sensitivity: Sensitivity::Internal,
            idempotency_key: "cap-b-1".into(),
            anchors: vec![SourceAnchorInput {
                kind: AnchorKind::UserStatement,
                locator: "session:sess-1".into(),
                source_version: None,
                source_digest: None,
                excerpt: Some("confirmed during local build".into()),
                metadata: json!({}),
            }],
            entities: vec!["app-sweep".into()],
            unanchored_candidate: false,
            no_persist_provenance: false,
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(cap_b["disposition"], json!("activated"));
    let id_b = cap_b["memory_id"].as_str().unwrap().to_owned();

    // Capture unrelated-title neighbor C and link via relation_type = depends_on
    let cap_c = server
        .art_memory_capture(Parameters(MemoryCaptureInput {
            capture_origin: Some(CaptureOrigin::AgentInitiated),
            request_basis: None,
            value_reason: Some("Record restart process name".into()),
            session_id: Some("sess-1".into()),
            turn_id: Some("turn-3".into()),
            memory_id: None,
            expected_revision: None,
            title: "GUI Binary Process Name".into(),
            summary: "Restart binary using pkill -x AppSweepApp before replacing bundle".into(),
            payload: MemoryPayload::Semantic(SemanticPayload {
                statement: "Executable process name is AppSweepApp".into(),
                applicability: "local installation".into(),
                exceptions: vec![],
            }),
            scope_type: MemoryScopeType::Repository,
            scope_key: "app-sweep".into(),
            sensitivity: Sensitivity::Internal,
            idempotency_key: "cap-c-1".into(),
            anchors: vec![SourceAnchorInput {
                kind: AnchorKind::UserStatement,
                locator: "session:sess-1".into(),
                source_version: None,
                source_digest: None,
                excerpt: Some("verified live".into()),
                metadata: json!({}),
            }],
            entities: vec!["app-sweep".into()],
            unanchored_candidate: false,
            no_persist_provenance: false,
        }))
        .await
        .unwrap()
        .0
        .fields;
    let id_c = cap_c["memory_id"].as_str().unwrap().to_owned();

    // Consolidate (dedup A/B and link B -> C with depends_on)
    let consolidated = server
        .art_memory_consolidate(Parameters(MemoryConsolidateInput {
            dry_run: false,
            scope_key: Some("app-sweep".into()),
            entity: None,
            add_relations: vec![RelationLinkInput {
                from_memory_id: id_b.clone(),
                relation_type: "depends_on".into(),
                to_memory_id: id_c.clone(),
            }],
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(consolidated["explicit_relations_added"], json!(1));
    assert_eq!(
        consolidated["superseded_ids"].as_array().unwrap().len(),
        1,
        "Near-duplicate memory should be superseded by consolidation"
    );
    assert!(
        consolidated["superseded_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(id_a))
    );

    // Record positive feedback on B, then recall "MacOSX26.5.sdk" -> B boosted & C surfaced via 1-hop relation!
    let _ = server
        .art_feedback(Parameters(FeedbackInput {
            subject_ref: format!("memory:{id_b}"),
            signal: "relevant".into(),
            safe_note: Some("accurate sdk flag".into()),
            idempotency_key: "fb-b-1".into(),
        }))
        .await
        .unwrap();

    let recall = server
        .art_recall(Parameters(RecallInput {
            query: "MacOSX26.5.sdk".into(),
            mode: RetrievalMode::Auto,
            detail: RecallDetail::Recall,
            include_candidates: false,
            budget_tokens: 1_800,
            max_private_results: Some(5),
            max_knowledge_results: Some(5),
        }))
        .await
        .unwrap()
        .0
        .fields;
    let memories = recall["private_memories"].as_array().unwrap();
    assert!(
        memories
            .iter()
            .any(|m| m["subject_ref"].as_str().unwrap().contains(&id_b)
                && m["match_reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("feedback_boost"))),
        "Expected feedback_boost on canonical memory B: {memories:?}"
    );
    assert!(
        memories
            .iter()
            .any(|m| m["subject_ref"].as_str().unwrap().contains(&id_c)
                && m["match_reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("relation_hop:depends_on"))),
        "Expected 1-hop neighbor C via relation_hop:depends_on: {memories:?}"
    );

    // Secret guard MUST still reject secrets even in autonomous_local mode!
    let rejected = server
        .art_memory_capture(Parameters(MemoryCaptureInput {
            capture_origin: Some(CaptureOrigin::AgentInitiated),
            request_basis: None,
            value_reason: Some("secret test".into()),
            session_id: Some("sess-1".into()),
            turn_id: Some("turn-9".into()),
            memory_id: None,
            expected_revision: None,
            title: "Leaked key".into(),
            summary: "Contains sk-1234567890abcdefghijklmnop secret".into(),
            payload: MemoryPayload::Semantic(SemanticPayload {
                statement: "API_KEY=sk-1234567890abcdefghijklmnop".into(),
                applicability: "never".into(),
                exceptions: vec![],
            }),
            scope_type: MemoryScopeType::Repository,
            scope_key: "app-sweep".into(),
            sensitivity: Sensitivity::Private,
            idempotency_key: "cap-secret-1".into(),
            anchors: vec![SourceAnchorInput {
                kind: AnchorKind::UserStatement,
                locator: "session:sess-1".into(),
                source_version: None,
                source_digest: None,
                excerpt: None,
                metadata: json!({}),
            }],
            entities: vec![],
            unanchored_candidate: false,
            no_persist_provenance: false,
        }))
        .await
        .unwrap()
        .0
        .fields;
    assert_eq!(rejected["disposition"], json!("rejected"));
    assert_eq!(rejected["reason"], json!("sensitive_content"));
}
