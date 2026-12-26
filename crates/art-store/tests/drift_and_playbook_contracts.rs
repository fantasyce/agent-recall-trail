use std::{collections::BTreeMap, fs};

use art_core::{
    AnchorKind, ArtError, ArtPaths, ClientKind, FeedbackSignal, MemoryPayload, MemoryScope,
    PlaybookCategory, SemanticPayload, Sensitivity, SourceAnchor, SpaceId,
};
use art_store::{
    DriftStatus, FeedbackRequest, PlaybookMutateRequest, PlaybookOp, RecallMode, RecallRequest,
    RememberRequest, SpaceStore, probe_anchors_in_cwd,
};
use chrono::Utc;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_file(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn playbook_twenty_mixed_deltas_and_exact_wiki_reconciliation() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = ArtPaths::new(tmp.path()).unwrap();
    let store = SpaceStore::open(&paths, SpaceId::parse("personal").unwrap()).unwrap();
    let ag = ClientKind::parse("antigravity").unwrap();
    let cx = ClientKind::parse("codex").unwrap();

    let mut ids = Vec::new();
    // 1..=6: add 6 bullets
    for i in 0..6 {
        let r = store
            .playbook_mutate(PlaybookMutateRequest {
                op: PlaybookOp::Add,
                project: "picture-assistant".into(),
                bullet_id: None,
                category: Some(PlaybookCategory::Rule),
                content: Some(format!("Grading rule #{i}: keep skin highlights natural")),
                anchors: Vec::new(),
                expected_revision: None,
                writer_client: ag.clone(),
                idempotency_key: format!("mix-add-{i}"),
            })
            .unwrap();
        ids.push(r.bullet_id);
    }

    // 7..=9: idempotent replays (must not duplicate or bump revision)
    for i in 0..3 {
        let r = store
            .playbook_mutate(PlaybookMutateRequest {
                op: PlaybookOp::Add,
                project: "picture-assistant".into(),
                bullet_id: None,
                category: Some(PlaybookCategory::Rule),
                content: Some(format!("Grading rule #{i}: keep skin highlights natural")),
                anchors: Vec::new(),
                expected_revision: None,
                writer_client: ag.clone(),
                idempotency_key: format!("mix-add-{i}"),
            })
            .unwrap();
        assert!(r.replayed);
    }

    // 10..=11: refine bullets 0 and 1 with valid CAS
    for (idx, bid) in ids.iter().take(2).enumerate() {
        let r = store
            .playbook_mutate(PlaybookMutateRequest {
                op: PlaybookOp::Refine,
                project: "picture-assistant".into(),
                bullet_id: Some(bid.clone()),
                category: Some(PlaybookCategory::Taste),
                content: Some(format!(
                    "Refined taste rule #{idx}: protect warm highlights"
                )),
                anchors: Vec::new(),
                expected_revision: Some(1),
                writer_client: cx.clone(),
                idempotency_key: format!("mix-ref-{idx}"),
            })
            .unwrap();
        assert_eq!(r.revision, 2);
    }

    // 12: CAS conflict must be rejected
    let conflict = store.playbook_mutate(PlaybookMutateRequest {
        op: PlaybookOp::Refine,
        project: "picture-assistant".into(),
        bullet_id: Some(ids[0].clone()),
        category: None,
        content: Some("Should fail stale CAS".into()),
        anchors: Vec::new(),
        expected_revision: Some(1),
        writer_client: ag.clone(),
        idempotency_key: "mix-cas-fail".into(),
    });
    assert!(matches!(conflict, Err(ArtError::RevisionConflict(_))));

    // 13..=15: helpful feedback on bullet 0
    for i in 0..3 {
        store
            .record_feedback(FeedbackRequest {
                subject_ref: format!("bullet:{}", ids[0]),
                signal: FeedbackSignal::Helpful,
                safe_note: Some("accurate".into()),
                writer_client: cx.clone(),
                idempotency_key: format!("mix-help-{i}"),
            })
            .unwrap();
    }

    // 16..=17: two harmful feedbacks auto-deprecate bullet 2
    for i in 0..2 {
        store
            .record_feedback(FeedbackRequest {
                subject_ref: format!("bullet:{}", ids[2]),
                signal: FeedbackSignal::Harmful,
                safe_note: Some("too saturated".into()),
                writer_client: cx.clone(),
                idempotency_key: format!("mix-harm-{i}"),
            })
            .unwrap();
    }
    assert_eq!(
        store
            .read_subject(&format!("bullet:{}", ids[2]), false)
            .unwrap()
            .data["status"],
        "deprecated"
    );

    // 18: reactivate bullet 2
    let react = store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Reactivate,
            project: "picture-assistant".into(),
            bullet_id: Some(ids[2].clone()),
            category: None,
            content: None,
            anchors: Vec::new(),
            expected_revision: Some(1),
            writer_client: ag.clone(),
            idempotency_key: "mix-react-2".into(),
        })
        .unwrap();
    assert_eq!(react.status, "active");

    // 19..=20: deprecate bullet 5 explicitly, add one final shortcut bullet
    store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Deprecate,
            project: "picture-assistant".into(),
            bullet_id: Some(ids[5].clone()),
            category: None,
            content: None,
            anchors: Vec::new(),
            expected_revision: Some(1),
            writer_client: ag.clone(),
            idempotency_key: "mix-dep-5".into(),
        })
        .unwrap();
    store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Add,
            project: "picture-assistant".into(),
            bullet_id: None,
            category: Some(PlaybookCategory::Shortcut),
            content: Some("Final shortcut: export sRGB preview first".into()),
            anchors: Vec::new(),
            expected_revision: None,
            writer_client: cx,
            idempotency_key: "mix-add-final".into(),
        })
        .unwrap();

    // Exact PLAYBOOK.md reconciliation against active rows in SQLite.
    let pb_md = fs::read_to_string(store.wiki_dir().join("picture-assistant/PLAYBOOK.md")).unwrap();
    assert!(pb_md.contains("GENERATED BY ART — DO NOT EDIT"));
    assert!(pb_md.contains("Refined taste rule #0"));
    assert!(pb_md.contains("Refined taste rule #1"));
    assert!(pb_md.contains("Final shortcut: export sRGB preview first"));
    assert!(!pb_md.contains("Grading rule #5"));
}

#[test]
fn drift_probe_detects_modified_missing_and_rejects_escape_symlink_and_oversized() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let clean_file = cwd.join("clean.rs");
    let clean_bytes = b"fn ok() {}\n";
    fs::write(&clean_file, clean_bytes).unwrap();

    let mod_file = cwd.join("modified.rs");
    let orig_bytes = b"fn v1() {}\n";
    fs::write(&mod_file, b"fn v2_changed() {}\n").unwrap();

    let secret_outside = outside.join("secret.txt");
    fs::write(&secret_outside, b"outside").unwrap();

    let symlink_escape = cwd.join("escape_link.txt");
    std::os::unix::fs::symlink(&secret_outside, &symlink_escape).unwrap();

    let big_file = cwd.join("huge.bin");
    let f = fs::File::create(&big_file).unwrap();
    f.set_len(5 * 1024 * 1024).unwrap(); // 5 MiB > 4 MiB cap

    let now = Utc::now();
    let anchors = vec![
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            "clean.rs",
            None,
            Some(sha256_file(clean_bytes)),
            None,
            json!({}),
            now,
        )
        .unwrap(),
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            "modified.rs",
            None,
            Some(sha256_file(orig_bytes)),
            None,
            json!({}),
            now,
        )
        .unwrap(),
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            "missing.rs",
            None,
            Some("deadbeef".into()),
            None,
            json!({}),
            now,
        )
        .unwrap(),
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            secret_outside.to_string_lossy().to_string(),
            None,
            Some("deadbeef".into()),
            None,
            json!({}),
            now,
        )
        .unwrap(),
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            "escape_link.txt",
            None,
            Some("deadbeef".into()),
            None,
            json!({}),
            now,
        )
        .unwrap(),
        SourceAnchor::new(
            AnchorKind::FileSnapshot,
            "huge.bin",
            None,
            Some("deadbeef".into()),
            None,
            json!({}),
            now,
        )
        .unwrap(),
    ];

    let checks = probe_anchors_in_cwd(&anchors, &cwd);
    assert_eq!(checks[0].status, DriftStatus::Clean);
    assert_eq!(checks[1].status, DriftStatus::FileModified);
    assert_eq!(checks[2].status, DriftStatus::FileMissing);
    assert_eq!(checks[3].status, DriftStatus::SkippedOutOfScope);
    assert_eq!(checks[4].status, DriftStatus::SkippedOutOfScope);
    assert_eq!(checks[5].status, DriftStatus::SkippedOversized);

    // End-to-end through SpaceStore::recall with cwd populated.
    let art_home = tmp.path().join("art_home");
    let paths = ArtPaths::new(&art_home).unwrap();
    let store = SpaceStore::open(&paths, SpaceId::parse("personal").unwrap()).unwrap();
    store
        .remember(RememberRequest {
            title: "Anchored Drift Note".into(),
            summary: "Note tied to modified.rs".into(),
            project: "repo".into(),
            payload: MemoryPayload::Semantic(SemanticPayload {
                statement: "Check modified.rs before refactor.".into(),
                applicability: "repo".into(),
                exceptions: Vec::new(),
            }),
            scope: MemoryScope::Repository("repo".into()),
            sensitivity: Sensitivity::Internal,
            entities: Vec::new(),
            anchors: vec![anchors[1].clone()],
            writer_client: ClientKind::parse("antigravity").unwrap(),
            observed_at: None,
            valid_until: None,
            memory_id: None,
            expected_revision: None,
            idempotency_key: "drift-1".into(),
            reason: None,
        })
        .unwrap();

    let aliases = BTreeMap::new();
    let recalled = store
        .recall(&RecallRequest {
            query: "modified.rs".into(),
            project: Some("repo"),
            projects: None,
            cwd: Some(&cwd),
            kinds: None,
            mode: RecallMode::Lexical,
            budget_tokens: 1800,
            limit: 5,
            include_candidates: false,
            aliases: &aliases,
        })
        .unwrap();
    assert_eq!(recalled.items.len(), 1);
    assert!(
        recalled.items[0]
            .drift_warning
            .as_deref()
            .is_some_and(|w| w.contains("modified.rs") && w.contains("modified"))
    );
}
