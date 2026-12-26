use std::{collections::BTreeMap, fs, process::Command, sync::Arc, thread};

use art_core::{
    ArtError, ArtPaths, ClientKind, FeedbackSignal, MemoryPayload, MemoryScope, PlaybookCategory,
    SemanticPayload, Sensitivity, SpaceId,
};
use art_store::{
    ConsolidateRequest, DocPublishRequest, FeedbackRequest, PlaybookMutateRequest, PlaybookOp,
    RecallMode, RecallRequest, RememberRequest, SpaceStore, resolve_project,
};

fn semantic_payload(statement: &str) -> MemoryPayload {
    MemoryPayload::Semantic(SemanticPayload {
        statement: statement.into(),
        applicability: "tests".into(),
        exceptions: Vec::new(),
    })
}

fn open_personal() -> (tempfile::TempDir, SpaceStore) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = ArtPaths::new(tmp.path()).unwrap();
    let store = SpaceStore::open(&paths, SpaceId::parse("personal").unwrap()).unwrap();
    (tmp, store)
}

#[test]
fn cross_client_sharing_and_zero_cross_project_leakage() {
    let (_tmp, store) = open_personal();

    store
        .remember(RememberRequest {
            title: "Warm Portrait Grade".into(),
            summary: "Picture Assistant portrait warm preset for skin tone".into(),
            project: "Picture Assistant".into(),
            payload: semantic_payload("Keep highlight rolloff soft for warm portraits."),
            scope: MemoryScope::Repository("picture-assistant".into()),
            sensitivity: Sensitivity::Internal,
            entities: vec!["picture-assistant".into()],
            anchors: Vec::new(),
            writer_client: ClientKind::parse("antigravity").unwrap(),
            observed_at: None,
            valid_until: None,
            memory_id: None,
            expected_revision: None,
            idempotency_key: "ag-1".into(),
            reason: None,
        })
        .unwrap();

    // Unrelated project with overlapping keyword "preset"
    store
        .remember(RememberRequest {
            title: "Audio EQ Preset".into(),
            summary: "Unrelated music preset note".into(),
            project: "music-tool".into(),
            payload: semantic_payload("Boost 120Hz warm preset."),
            scope: MemoryScope::Repository("music-tool".into()),
            sensitivity: Sensitivity::Internal,
            entities: Vec::new(),
            anchors: Vec::new(),
            writer_client: ClientKind::parse("codex").unwrap(),
            observed_at: None,
            valid_until: None,
            memory_id: None,
            expected_revision: None,
            idempotency_key: "cx-1".into(),
            reason: None,
        })
        .unwrap();

    // Global background note should still be admitted
    store
        .remember(RememberRequest {
            title: "Global Warm Tone Note".into(),
            summary: "Global warm preset preference".into(),
            project: "global".into(),
            payload: semantic_payload("Prefer warm natural tones globally."),
            scope: MemoryScope::User("local".into()),
            sensitivity: Sensitivity::Internal,
            entities: Vec::new(),
            anchors: Vec::new(),
            writer_client: ClientKind::parse("dsh").unwrap(),
            observed_at: None,
            valid_until: None,
            memory_id: None,
            expected_revision: None,
            idempotency_key: "dsh-1".into(),
            reason: None,
        })
        .unwrap();

    let aliases = BTreeMap::new();
    let res = store
        .recall(&RecallRequest {
            query: "warm preset".into(),
            project: Some("picture_assistant"),
            projects: None,
            cwd: None,
            kinds: None,
            mode: RecallMode::Lexical,
            budget_tokens: 1800,
            limit: 10,
            include_candidates: false,
            aliases: &aliases,
        })
        .unwrap();

    assert_eq!(res.resolved_project, "picture-assistant");
    assert_eq!(res.effective_mode, "lexical");
    assert_eq!(res.persist_policy, "no_automatic_capture");
    assert!(res.items.iter().any(|i| i.project == "picture-assistant"));
    assert!(
        res.items
            .iter()
            .all(|i| i.project == "picture-assistant" || i.project == "global"),
        "cross-project leakage detected: {:?}",
        res.items
    );
    assert_eq!(res.items[0].project, "picture-assistant");
}

#[test]
fn playbook_cas_feedback_linkage_soft_cap_and_wiki_sync() {
    let (_tmp, store) = open_personal();
    let ag = ClientKind::parse("antigravity").unwrap();
    let cx = ClientKind::parse("codex").unwrap();

    let added = store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Add,
            project: "picture-assistant".into(),
            bullet_id: None,
            category: Some(PlaybookCategory::Taste),
            content: Some("Always protect skin highlights before warming shadows.".into()),
            anchors: Vec::new(),
            expected_revision: None,
            writer_client: ag.clone(),
            idempotency_key: "pb-add-1".into(),
        })
        .unwrap();
    assert_eq!(added.revision, 1);

    // Idempotent replay
    let replay = store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Add,
            project: "picture-assistant".into(),
            bullet_id: None,
            category: Some(PlaybookCategory::Taste),
            content: Some("Always protect skin highlights before warming shadows.".into()),
            anchors: Vec::new(),
            expected_revision: None,
            writer_client: ag.clone(),
            idempotency_key: "pb-add-1".into(),
        })
        .unwrap();
    assert!(replay.replayed);

    // CAS mismatch rejected
    let conflict = store.playbook_mutate(PlaybookMutateRequest {
        op: PlaybookOp::Refine,
        project: "picture-assistant".into(),
        bullet_id: Some(added.bullet_id.clone()),
        category: None,
        content: Some("Updated rule".into()),
        anchors: Vec::new(),
        expected_revision: Some(99),
        writer_client: cx.clone(),
        idempotency_key: "pb-bad-cas".into(),
    });
    assert!(matches!(conflict, Err(ArtError::RevisionConflict(_))));

    // Wiki generated with read-only header
    let pb_file = store.wiki_dir().join("picture-assistant/PLAYBOOK.md");
    let md = fs::read_to_string(&pb_file).unwrap();
    assert!(md.contains("GENERATED BY ART — DO NOT EDIT"));
    assert!(md.contains("Always protect skin highlights"));

    // Two harmful feedbacks auto-deprecate the bullet (harmful 2 >= helpful 0 + 2)
    let bref = format!("bullet:{}", added.bullet_id);
    for idx in 0..2 {
        store
            .record_feedback(FeedbackRequest {
                subject_ref: bref.clone(),
                signal: FeedbackSignal::Harmful,
                safe_note: Some("caused flat contrast".into()),
                writer_client: cx.clone(),
                idempotency_key: format!("fb-harm-{idx}"),
            })
            .unwrap();
    }
    let read_back = store.read_subject(&bref, false).unwrap();
    assert_eq!(read_back.data["status"], "deprecated");
    assert_eq!(read_back.data["harmful_count"], 2);
    // Orphan PLAYBOOK.md pruned after sole bullet became deprecated
    assert!(!pb_file.exists());

    // Reactivate works via CAS
    let react = store
        .playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Reactivate,
            project: "picture-assistant".into(),
            bullet_id: Some(added.bullet_id.clone()),
            category: None,
            content: None,
            anchors: Vec::new(),
            expected_revision: Some(1),
            writer_client: ag.clone(),
            idempotency_key: "pb-react".into(),
        })
        .unwrap();
    assert_eq!(react.status, "active");
    assert!(pb_file.exists());

    // Soft cap warning when active bullets > 50
    let mut hit_warning = false;
    for i in 0..51 {
        let r = store
            .playbook_mutate(PlaybookMutateRequest {
                op: PlaybookOp::Add,
                project: "picture-assistant".into(),
                bullet_id: None,
                category: Some(PlaybookCategory::Rule),
                content: Some(format!("Rule number {i} for picture grading")),
                anchors: Vec::new(),
                expected_revision: None,
                writer_client: ag.clone(),
                idempotency_key: format!("pb-cap-{i}"),
            })
            .unwrap();
        if r.consolidation_recommended {
            hit_warning = true;
        }
    }
    assert!(hit_warning);
}

#[test]
fn safety_redlines_enforced_across_all_four_write_surfaces() {
    let (_tmp, store) = open_personal();
    let client = ClientKind::parse("antigravity").unwrap();
    let pkcs8 = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQE";

    // 1. memories
    assert!(matches!(
        store.remember(RememberRequest {
            title: "safe".into(),
            summary: pkcs8.into(),
            project: "art".into(),
            payload: semantic_payload("ok"),
            scope: MemoryScope::Repository("art".into()),
            sensitivity: Sensitivity::Internal,
            entities: Vec::new(),
            anchors: Vec::new(),
            writer_client: client.clone(),
            observed_at: None,
            valid_until: None,
            memory_id: None,
            expected_revision: None,
            idempotency_key: "sec-1".into(),
            reason: None,
        }),
        Err(ArtError::SensitiveContent(_))
    ));

    // 2. playbook_bullets
    assert!(matches!(
        store.playbook_mutate(PlaybookMutateRequest {
            op: PlaybookOp::Add,
            project: "art".into(),
            bullet_id: None,
            category: Some(PlaybookCategory::Rule),
            content: Some(format!("leak {pkcs8}")),
            anchors: Vec::new(),
            expected_revision: None,
            writer_client: client.clone(),
            idempotency_key: "sec-2".into(),
        }),
        Err(ArtError::SensitiveContent(_))
    ));

    // 3. documents
    assert!(matches!(
        store.publish_document(DocPublishRequest {
            doc_key: "sec-doc".into(),
            project: "art".into(),
            title: "Doc".into(),
            applicability: "test".into(),
            markdown: "bad token AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe".into(),
            source_refs: Vec::new(),
            expected_revision: None,
            writer_client: client.clone(),
            idempotency_key: "sec-3".into(),
        }),
        Err(ArtError::SensitiveContent(_))
    ));

    // 4. feedback_events
    assert!(matches!(
        store.record_feedback(FeedbackRequest {
            subject_ref: "doc:sec-doc".into(),
            signal: FeedbackSignal::Relevant,
            safe_note: Some("slack xoxb-1234567890-abcdef".into()),
            writer_client: client,
            idempotency_key: "sec-4".into(),
        }),
        Err(ArtError::SensitiveContent(_))
    ));
}

#[test]
fn git_worktree_resolves_to_main_repo_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let main_repo = tmp.path().join("picture-assistant");
    let wt_dir = tmp.path().join("wt-hotfix-123");
    fs::create_dir_all(&main_repo).unwrap();

    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(&main_repo)
            .status()
            .unwrap()
            .success()
    );
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&main_repo)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&main_repo)
        .status()
        .unwrap();
    fs::write(main_repo.join("README.md"), "init").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&main_repo)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(&main_repo)
        .status()
        .unwrap();
    assert!(
        Command::new("git")
            .args(["worktree", "add", wt_dir.to_str().unwrap(), "-b", "hotfix"])
            .current_dir(&main_repo)
            .status()
            .unwrap()
            .success()
    );

    let aliases = BTreeMap::new();
    let resolved = resolve_project(None, Some(&wt_dir), &aliases);
    assert_eq!(resolved.project, "picture-assistant");
}

#[test]
fn four_independent_threads_concurrent_wal_and_wiki_consistency() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Arc::new(ArtPaths::new(tmp.path()).unwrap());
    let sid = SpaceId::parse("personal").unwrap();

    // Ensure DB is initialized first
    let init_store = SpaceStore::open(&paths, sid.clone()).unwrap();
    drop(init_store);

    let mut handles = Vec::new();
    for worker in 0..4usize {
        let p = Arc::clone(&paths);
        let s = sid.clone();
        handles.push(thread::spawn(move || {
            let store = SpaceStore::open(&p, s).unwrap();
            let client = ClientKind::parse(&format!("client-{worker}")).unwrap();
            for i in 0..8usize {
                store
                    .remember(RememberRequest {
                        title: format!("Worker {worker} Memory {i}"),
                        summary: format!("Concurrent WAL test entry {worker}-{i}"),
                        project: "art".into(),
                        payload: semantic_payload(&format!("fact {worker}-{i}")),
                        scope: MemoryScope::Repository("art".into()),
                        sensitivity: Sensitivity::Internal,
                        entities: Vec::new(),
                        anchors: Vec::new(),
                        writer_client: client.clone(),
                        observed_at: None,
                        valid_until: None,
                        memory_id: None,
                        expected_revision: None,
                        idempotency_key: format!("w{worker}-m{i}"),
                        reason: None,
                    })
                    .unwrap();
                store
                    .publish_document(DocPublishRequest {
                        doc_key: format!("doc-{worker}-{i}"),
                        project: "art".into(),
                        title: format!("Doc {worker}-{i}"),
                        applicability: "concurrency".into(),
                        markdown: format!("Body {worker}-{i}"),
                        source_refs: Vec::new(),
                        expected_revision: None,
                        writer_client: client.clone(),
                        idempotency_key: format!("w{worker}-d{i}"),
                    })
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let final_store = SpaceStore::open(&paths, sid).unwrap();
    let health = final_store.health().unwrap();
    assert!(health.integrity_ok);
    assert_eq!(health.memory_count, 32);
    assert_eq!(health.doc_count, 32);

    // Every committed document must exist in the derived wiki mirror.
    for worker in 0..4usize {
        for i in 0..8usize {
            let path = final_store
                .wiki_dir()
                .join(format!("art/docs/doc-{worker}-{i}.md"));
            assert!(path.is_file(), "missing wiki file: {}", path.display());
        }
    }

    // Dry-run consolidate changes nothing.
    let dry = final_store
        .consolidate(ConsolidateRequest {
            project: Some("art".into()),
            apply: false,
            add_relations: Vec::new(),
        })
        .unwrap();
    assert!(!dry.apply);
}
