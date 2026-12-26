use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use art_core::{
    ArtPaths, ClientKind, MemoryPayload, MemoryScope, SemanticPayload, Sensitivity, SpaceId,
    ensure_private_file,
};
use art_store::{
    EmbeddingEndpoint, EmbeddingProvider, OpenAiCompatibleEmbeddingProvider, RecallMode,
    RecallRequest, RememberRequest, SpaceStore,
};
use rcgen::generate_simple_self_signed;
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};

const DIMS: usize = 16;

fn concept_vector(text: &str) -> Vec<f32> {
    let lower = text.to_lowercase();
    let concepts: &[(&[&str], usize)] = &[
        (
            &[
                "color_grade",
                "人像肤色",
                "golden portrait",
                "晚霞人像",
                "warm portrait",
                "highlight",
            ],
            0,
        ),
        (
            &[
                "denoise",
                "高感颗粒",
                "night photo grain",
                "夜间iso",
                "iso 3200",
            ],
            1,
        ),
        (
            &[
                "export",
                "网页出图",
                "social media jpeg",
                "批量导出",
                "srgb",
            ],
            2,
        ),
        (
            &[
                "lens",
                "广角畸变",
                "wide angle barrel",
                "distortion",
                "24mm",
            ],
            3,
        ),
        (
            &[
                "banding",
                "暗部拉亮",
                "crushed dark",
                "posterization",
                "shadow recovery",
            ],
            4,
        ),
        (
            &[
                "sqlite_wal",
                "数据库并发锁",
                "database lock order",
                "并发写库",
                "busy_timeout",
            ],
            5,
        ),
        (
            &[
                "wiki_lock",
                "文档镜像原子",
                "markdown export lock",
                ".wiki.lock",
            ],
            6,
        ),
        (
            &[
                "prefetch",
                "启动只读极速",
                "cold start hook",
                "sessionstart",
            ],
            7,
        ),
        (
            &[
                "secret_guard",
                "凭据私钥",
                "credential leak",
                "private key",
                "pkcs8",
            ],
            8,
        ),
        (
            &[
                "injection",
                "提示词注入",
                "untrusted memory fence",
                "prompt injection",
            ],
            9,
        ),
        (
            &[
                "worktree",
                "多分支工作树",
                "linked branch main",
                "commondir",
            ],
            10,
        ),
        (
            &[
                "isolation",
                "金融助手独立",
                "legacy trading vault",
                "financial-pa",
            ],
            11,
        ),
        (
            &[
                "idempotency",
                "重试防重回执",
                "retry dedupe log",
                "write_receipts",
            ],
            12,
        ),
        (
            &[
                "drift",
                "锚点文件越界",
                "path escape checking",
                "canonicalize anchor",
            ],
            13,
        ),
        (
            &[
                "incremental_vec",
                "增量向量哈希",
                "full index invalidation",
                "content_hash",
            ],
            14,
        ),
    ];

    let mut vec = vec![0.0f32; DIMS];
    let mut matched = false;
    for &(markers, idx) in concepts {
        if markers.iter().any(|m| lower.contains(m)) {
            vec[idx] = 1.0;
            matched = true;
        }
    }
    if !matched {
        // Put unrelated negative queries in orthogonal dimension 15 (cosine == 0.0 with corpus).
        vec[15] = 1.0;
    }
    vec
}

#[cfg(unix)]
fn write_private(path: &Path, body: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn spawn_loopback_http_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let req = read_http_request(&mut stream);
                    let resp_body = handle_embed_body(&req);
                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(http.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}/v1/embeddings"), stop, handle)
}

fn read_http_request(stream: &mut impl Read) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let headers = String::from_utf8_lossy(&buf[..pos]);
                    for line in headers.lines() {
                        if let Some(rest) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            content_len = rest.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(hend) = header_end
                    && buf.len() >= hend + content_len
                {
                    break;
                }
            }
        }
    }
    if let Some(hend) = header_end {
        String::from_utf8_lossy(&buf[hend..]).into_owned()
    } else {
        String::new()
    }
}

fn handle_embed_body(body: &str) -> String {
    let parsed: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({ "input": [] }));
    let inputs = parsed["input"].as_array().cloned().unwrap_or_default();
    let data: Vec<Value> = inputs
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            let text = v.as_str().unwrap_or("");
            json!({ "index": i, "embedding": concept_vector(text) })
        })
        .collect();
    serde_json::to_string(&json!({ "data": data })).unwrap()
}

#[test]
fn endpoint_transport_policy_allows_loopback_and_rejects_remote_http_and_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("embedding.json");

    // 1. Loopback HTTP allowed
    write_private(
        &cfg,
        serde_json::to_vec(&json!({
            "schema": "art.embedding.endpoint.v2",
            "protocol": "openai_compatible",
            "endpoint": "http://127.0.0.1:11434/v1/embeddings",
            "model": "nomic-embed-text",
            "dimensions": DIMS,
            "normalized": true,
            "timeout_ms": 1500
        }))
        .unwrap()
        .as_slice(),
    );
    assert!(EmbeddingEndpoint::load(&cfg).is_ok());

    // 2. Non-loopback plaintext HTTP rejected
    write_private(
        &cfg,
        serde_json::to_vec(&json!({
            "schema": "art.embedding.endpoint.v2",
            "protocol": "openai_compatible",
            "endpoint": "http://embedding.example.test/v1/embeddings",
            "model": "nomic-embed-text",
            "dimensions": DIMS,
            "normalized": true,
            "timeout_ms": 1500
        }))
        .unwrap()
        .as_slice(),
    );
    assert!(EmbeddingEndpoint::load(&cfg).is_err());

    // 3. Inline secret rejected
    write_private(
        &cfg,
        serde_json::to_vec(&json!({
            "schema": "art.embedding.endpoint.v2",
            "protocol": "openai_compatible",
            "endpoint": "https://embedding.example.test/v1/embeddings",
            "model": "m",
            "dimensions": DIMS,
            "timeout_ms": 1500,
            "token": "INLINE_SECRET_SHOULD_NOT_ECHO"
        }))
        .unwrap()
        .as_slice(),
    );
    let err = EmbeddingEndpoint::load(&cfg).unwrap_err().to_string();
    assert!(!err.contains("INLINE_SECRET_SHOULD_NOT_ECHO"));

    // 4. Symlink config rejected
    let link = tmp.path().join("link.json");
    std::os::unix::fs::symlink(&cfg, &link).unwrap();
    assert!(EmbeddingEndpoint::load(&link).is_err());
}

#[test]
fn https_endpoint_works_with_self_signed_ca_and_token_file() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_der = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let cert_der = cert.cert.der().clone();

    let server_cfg = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der.into())
            .unwrap(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let conn = ServerConnection::new(server_cfg).unwrap();
        let mut tls = StreamOwned::new(conn, tcp);
        let req = read_http_request(&mut tls);
        let body = handle_embed_body(&req);
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = tls.write_all(http.as_bytes());
        let _ = tls.flush();
    });

    let tmp = tempfile::tempdir().unwrap();
    let ca_file = tmp.path().join("ca.pem");
    let token_file = tmp.path().join("token");
    let cfg_file = tmp.path().join("embedding.json");
    write_private(&ca_file, cert_pem.as_bytes());
    write_private(&token_file, b"secret-bearer-token\n");
    write_private(
        &cfg_file,
        serde_json::to_vec(&json!({
            "schema": "art.embedding.endpoint.v1",
            "protocol": "openai_compatible",
            "endpoint": format!("https://localhost:{port}/v1/embeddings"),
            "model": "test-model",
            "dimensions": DIMS,
            "normalized": true,
            "timeout_ms": 3000,
            "token_file": token_file,
            "ca_file": ca_file
        }))
        .unwrap()
        .as_slice(),
    );
    ensure_private_file(&cfg_file).unwrap();

    let provider = OpenAiCompatibleEmbeddingProvider::load(&cfg_file).unwrap();
    let vecs = provider.embed(&["warm portrait highlight".into()]).unwrap();
    assert_eq!(vecs.len(), 1);
    assert_eq!(vecs[0].len(), DIMS);
    handle.join().unwrap();
}

#[test]
fn bilingual_benchmark_lift_cosine_floor_incremental_non_invalidation_and_fallback() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/bilingual_benchmark.json")).unwrap();
    let (url, stop, server_handle) = spawn_loopback_http_server();

    let tmp = tempfile::tempdir().unwrap();
    let paths = ArtPaths::new(tmp.path()).unwrap();
    fs::create_dir_all(paths.config_dir()).unwrap();
    let cfg_path = paths.embedding_config();
    write_private(
        &cfg_path,
        serde_json::to_vec(&json!({
            "schema": "art.embedding.endpoint.v2",
            "protocol": "openai_compatible",
            "endpoint": url,
            "model": "bilingual-contract",
            "dimensions": DIMS,
            "normalized": true,
            "timeout_ms": 2000
        }))
        .unwrap()
        .as_slice(),
    );

    let store = SpaceStore::open(&paths, SpaceId::parse("personal").unwrap()).unwrap();
    assert!(store.has_embedding_provider());
    let ag = ClientKind::parse("antigravity").unwrap();

    let mut id_map = BTreeMap::new();
    for item in fixture["corpus"].as_array().unwrap() {
        let fid = item["id"].as_str().unwrap();
        let proj = item["project"].as_str().unwrap();
        let title = item["title"].as_str().unwrap();
        let summary = item["summary"].as_str().unwrap();
        let concept = item["concept"].as_str().unwrap();
        let res = store
            .remember(RememberRequest {
                title: title.into(),
                summary: summary.into(),
                project: proj.into(),
                payload: MemoryPayload::Semantic(SemanticPayload {
                    statement: format!("{summary} ({concept})"),
                    applicability: proj.into(),
                    exceptions: Vec::new(),
                }),
                scope: MemoryScope::Repository(proj.into()),
                sensitivity: Sensitivity::Internal,
                entities: Vec::new(),
                anchors: Vec::new(),
                writer_client: ag.clone(),
                observed_at: None,
                valid_until: None,
                memory_id: None,
                expected_revision: None,
                idempotency_key: format!("bench-{fid}"),
                reason: None,
            })
            .unwrap();
        id_map.insert(fid.to_owned(), res.memory_id);
    }

    let queries = fixture["queries"].as_array().unwrap();
    assert!(queries.len() >= 30);
    let aliases = BTreeMap::new();
    let mut lex_hits = 0usize;
    let mut hyb_hits = 0usize;
    for q in queries {
        let qtext = q["q"].as_str().unwrap();
        let proj = q["project"].as_str().unwrap();
        let expected_id = &id_map[q["expected"].as_str().unwrap()];

        let lex = store
            .recall(&RecallRequest {
                query: qtext.into(),
                project: Some(proj),
                projects: None,
                cwd: None,
                kinds: None,
                mode: RecallMode::Lexical,
                budget_tokens: 1800,
                limit: 5,
                include_candidates: false,
                aliases: &aliases,
            })
            .unwrap();
        if lex.items.iter().any(|i| &i.id == expected_id) {
            lex_hits += 1;
        }

        let hyb = store
            .recall(&RecallRequest {
                query: qtext.into(),
                project: Some(proj),
                projects: None,
                cwd: None,
                kinds: None,
                mode: RecallMode::Hybrid,
                budget_tokens: 1800,
                limit: 5,
                include_candidates: false,
                aliases: &aliases,
            })
            .unwrap();
        assert_eq!(hyb.effective_mode, "hybrid");
        assert!(hyb.fallback_reason.is_none());
        if hyb.items.iter().any(|i| &i.id == expected_id) {
            hyb_hits += 1;
        }
    }

    #[allow(clippy::cast_precision_loss)]
    let lex_recall = lex_hits as f64 / queries.len() as f64;
    #[allow(clippy::cast_precision_loss)]
    let hyb_recall = hyb_hits as f64 / queries.len() as f64;
    assert!(
        hyb_recall >= lex_recall + 0.20,
        "expected >= 20% Recall@5 lift: lex={lex_recall:.2}, hyb={hyb_recall:.2}"
    );

    // Negative queries must be filtered out by cosine >= 0.35 floor.
    for neg in fixture["negative_queries"].as_array().unwrap() {
        let qtext = neg["q"].as_str().unwrap();
        let proj = neg["project"].as_str().unwrap();
        let res = store
            .recall(&RecallRequest {
                query: qtext.into(),
                project: Some(proj),
                projects: None,
                cwd: None,
                kinds: None,
                mode: RecallMode::Semantic,
                budget_tokens: 1800,
                limit: 5,
                include_candidates: false,
                aliases: &aliases,
            })
            .unwrap();
        assert!(
            res.items.is_empty(),
            "negative query '{qtext}' leaked semantic hits: {:?}",
            res.items
        );
    }

    // Incremental non-invalidation: insert 1 new memory without calling reindex -> existing vectors stay usable.
    let no_vec_store = SpaceStore::open(&paths, SpaceId::parse("personal").unwrap()).unwrap();
    // Insert a brand-new row directly using a store with NO embedding provider so no vector is added for it.
    let raw_conn = no_vec_store.raw_conn();
    {
        let g = raw_conn.lock().unwrap();
        g.execute(
            "INSERT INTO memories(id, space_id, project, kind, title, summary, payload_json, scope_json, sensitivity, entities_json, anchors_json, writer_client, observed_at, ingested_at, revision, status, content_hash)
             VALUES ('artm_01NEWROWUNINDEXED000000000', 'personal', 'art', 'semantic', 'Brand New Unindexed', 'Fresh note without vector', '{}', '{}', 'internal', '[]', '[]', 'codex', '2026-12-25T00:00:00Z', '2026-12-25T00:00:00Z', 1, 'active', 'hash_new')",
            [],
        )
        .unwrap();
    }
    let after = store
        .recall(&RecallRequest {
            query: "数据库并发锁等待顺序".into(),
            project: Some("art"),
            projects: None,
            cwd: None,
            kinds: None,
            mode: RecallMode::Hybrid,
            budget_tokens: 1800,
            limit: 5,
            include_candidates: false,
            aliases: &aliases,
        })
        .unwrap();
    assert_eq!(after.effective_mode, "hybrid");
    assert!(after.items.iter().any(|i| i.id == id_map["m6"]));

    // Offline / unreachable endpoint fallback test.
    stop.store(true, Ordering::Release);
    server_handle.join().unwrap();

    let fallback = store
        .recall(&RecallRequest {
            query: "SQLite Busy Timeout Ordering".into(),
            project: Some("art"),
            projects: None,
            cwd: None,
            kinds: None,
            mode: RecallMode::Hybrid,
            budget_tokens: 1800,
            limit: 5,
            include_candidates: false,
            aliases: &aliases,
        })
        .unwrap();
    assert_eq!(fallback.effective_mode, "lexical");
    assert_eq!(
        fallback.fallback_reason.as_deref(),
        Some("embedding_endpoint_unreachable")
    );
    assert!(!fallback.items.is_empty());
}
