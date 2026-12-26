# Changelog

## 2.0.0 - 2026-12-25

- **Space-First unified local brain**: Antigravity, Codex, and DSH share one
  project-scoped `spaces/personal/art.sqlite3` database while separate domains
  (e.g., `financial-pa`) stay physically isolated in dedicated SQLite files.
- **Radical subtraction (6 → 4 crates, ~49% smaller `src/`)**: consolidated into
  `art-core`, `art-store`, `art-mcp`, and `art-cli`; removed `governance_ui`,
  MCP Elicitation, `art-control` split-brain approvals, `backup.rs`, and
  `navigation.rs`; runtime dependencies clean (`rcgen`/`rustls` dev-only).
- **Dual-mode MCP routing**: `--space <id> --client <name>` exposes 8 clean v2
  tools (`art_recall`, `art_read`, `art_remember`, `art_playbook`,
  `art_doc_publish`, `art_consolidate`, `art_feedback` 6-value enum,
  `art_health`); `--agent <id>` keeps the exact 6-tool legacy v1 contract for
  zero-code-change downstream compatibility.
- **Incremental loopback/HTTPS hybrid vectors**: allows loopback HTTP
  (`127.0.0.1`/`localhost`/`[::1]`) and remote `https://`; pure-Rust `f32`
  cosine dot product (`#![forbid(unsafe_code)]`) with `>= 0.35` floor and
  per-item `content_hash` alignment computed strictly outside write locks.
- **ACE Playbook + atomic read-only Wiki mirror**: incremental `art_playbook`
  mutations with CAS, unified `art_feedback` helpful/harmful linkage and
  auto-deprecation, and `.wiki.lock`-guarded atomic `wiki/` exports.
- **Zero-`Jieba` `SessionStart` prefetch & safe drift probe**: read-only `art
  prefetch` (`p95 ~14ms` on 10,000 rows) wrapped in `<art-untrusted-memory>`
  with prompt-injection filtering and CJK token budgeting; pure-FS hot-path
  `drift_warning` confined to canonicalized `cwd` (no `git` subprocesses).
- **Lossless `art migrate-v2` & byte-exact `--rollback`**: active-lock
  fail-closed check, `wal_checkpoint(TRUNCATE)` + Online Backup API, binary
  backup (including symlink target), dynamic enumeration of all v0.4.0 vaults
  and portable `knowledge-vault` editions, and idempotent re-runs.

## 0.4.0 - 2026-11-30

- Added native Antigravity host support (`HostKind::Antigravity`) and one-command
  `art integration antigravity --agent <id> --apply` setup merging `mcp_config.json`
  and installing the bundled Antigravity skill.
- Added opt-in `autonomous_local` local governance mode (`art knowledge governance
  --agent <id> --mode autonomous-local --confirm`), atomic `art_knowledge_publish`
  with automatic Edition supersession and `agent_autonomous` audit receipts, plus
  direct autonomous private-memory activation, revisions, and same-title
  auto-supersede while keeping hardened credential/token and transcript rejection.
- Added adaptive `mode=auto` retrieval, bounded recency-decay scoring, and
  closed-loop `art_feedback` signal weighting in retrieval ranking.
- Added automatic entity extraction/normalization on `MemoryArtifact`, entity-match
  ranking boosts, 1-hop `memory_relations` graph expansion during recall, and
  autonomous deduplication/archival via `art_memory_consolidate` and
  `art memory consolidate`.
- Expanded the bounded MCP surface to eleven tools.

## 0.3.7 - 2026-10-02

- Added an opt-in official DSH desktop integration export with literal MCP
  paths, a self-contained recall skill and its value-standard reference.
- Reused the shared retrieval connection for candidate verification while
  preserving ranking, path confinement, hashes and revocation checks.
- Documented desktop profile ownership, safe configuration merge, rollback,
  independent test homes and compatibility with the existing CLI overlay.

## 0.3.6 - 2026-09-18

- Added a default-off, machine-wide selective automatic-memory switch that is
  writable only through the authenticated local governance page.
- Added bounded Codex `UserPromptSubmit` and `Stop` hooks, durable trigger and
  submission receipts, session limits, cooldowns, and fail-open host behavior.
- Added `art_memory_candidate_submit`; automatic content remains Candidate
  unless current file, Git, or execution-receipt evidence can be independently
  verified and no possible conflict exists.
- Added bound-Agent candidate review, edit-confirm, reject, diagnostics, and
  DSH manual-workflow compatibility coverage.
- Made the Hook value prompt explicitly neutral and required a bounded recall
  check before submission.
- Added a backend same-scope similarity gate that routes likely paraphrases or
  conflicts to human review instead of automatic activation.

## 0.3.5 - 2026-09-09

- Replaced queue shortcuts with an exact proposal-detail review workspace for
  full content, locked sources, hashes, ordered history, and Edition comparison.
- Added sanitized rendered Markdown, grouped line diffs, exact session
  authorization, stale-snapshot rejection, and no-store browser protections.
- Added accessible desktop and narrow-screen review journeys with keyboard focus,
  expiry/conflict states, required reasons, and two-step immutable publication.
- Added authoritative review and publication receipts while preserving the
  existing default-off delegated-governance semantics.

## 0.3.4 - 2026-09-07

- Expose `art_memory_capture.anchors[].kind` as the exact eight-value MCP enum
  already used by the domain model.
- Reject unknown anchor kinds at input decoding with canonical alternatives
  instead of a generic runtime validation error.
- Document the source-anchor vocabulary in the bundled Codex and DSH skills.

## 0.3.3 - 2026-09-07

- Added an ART-owned loopback governance page for Codex Desktop and DSH settings, review, publication, status, and audit.
- Added persistent, default-off delegation scoped to the canonical host binding plus Agent identity.
- Added one exact `approve_and_publish` operation for an unambiguous current user instruction, with no Agent-controlled authority fields.
- Added distinct `AgentDelegated` approval and publication receipts and direct Submitted-to-Materialized publication with no visible approved-only state.
- Preserved separate MCP form Elicitation operations for compatible clients while removing human-facing terminal fallback from Codex and DSH guidance.
- Expanded the bounded MCP surface to eight tools with `art_governance_ui_open`.

## 0.3.2 - 2026-09-06

- Added `art_knowledge_governance` as the seventh Agent-safe MCP tool.
- Added separate MCP form Elicitations for human proposal review and immutable Edition publication.
- Kept decisions, reasons, reviewer identity, and publication confirmation out of Agent-controlled tool arguments.
- Added exact Proposal snapshot revalidation, stable unsupported-client fallback, non-consent handling, replay protection, and unchanged independent-review requirements for elevated knowledge.
- Added protocol-level paired-client coverage and updated Codex/DSH guidance to prohibit treating ordinary chat as approval or executing CLI fallback decisions for the user.

## 0.3.1 - 2026-09-06

- Fixed Codex plugin startup when GUI or restricted SSH hosts omit the user-local executable directory from `PATH`.
- Added a package-relative POSIX launcher that preserves explicit `PATH` installations and falls back to the standard `~/.local/bin/art` link.
- Corrected the Codex skill's feedback tool name and documented recall parameter bounds and default behavior in both Codex and DSH guidance.
- Added launch, reconnect, missing-installation, argument-preservation, and exact MCP surface regression coverage.
- Clarified navigation alignment diagnostics and the host cache refresh required after plugin changes.
- Made the release gate honor an isolated Cargo target directory.

## 0.3.0 - 2026-08-31

- Added progressive `route -> recall -> read` retrieval with bounded, lane-local navigation projections.
- Added four explicit user-selected modes: lexical, governed full scan, optional semantic, and optional hybrid retrieval.
- Added provider-neutral OpenAI-compatible embedding configuration, isolated disposable vector projections, resumable rebuilds, and explicit health/fallback diagnostics.
- Preserved the unchanged lexical result path when semantic retrieval is unconfigured or unavailable.
- Preserved physical per-Agent memory isolation, immutable human-reviewed shared Knowledge Editions, the exactly six-tool MCP surface, and deterministic backup/recovery.

## 0.2.0 - 2026-08-31

- Added BM25-ranked broad candidate retrieval for private memories and shared Knowledge Editions.
- Added BM25-first fusion with bounded exact, Jieba-token, and CJK-bigram signals.
- Added optional private and knowledge result depths from 1 through 20 across the library, CLI, and MCP schema.
- Added reproducible full-split BEIR SciFact and NFCorpus product-path quality gates.
- Preserved lexical-only operation, per-Agent isolation, six MCP tools, backup compatibility, and explicit `vector_status=unavailable`.

## 0.1.1 - 2026-08-30

- Added deterministic, strictly allowlisted Knowledge Vault snapshots.
- Added atomic empty-home restore with portable, rebuildable projections.
- Added an age-encrypted Control Store and commitment-key recovery capsule.
- Added explicit private-Git backup and fresh-clone disaster-recovery workflows.
- Preserved per-Agent memory isolation and the exactly six-tool MCP surface.

## 0.1.0 - 2026-08-30

- Added physically separate private Agent Vaults for Codex and DSH identities.
- Added source-anchored Episode, Semantic, Procedure, and Decision memory.
- Added immutable, human-reviewed Knowledge Editions shared across ART Agents.
- Added explainable Chinese and English lexical recall without an embedding service.
- Added six Agent-safe stdio MCP tools, operator CLI, Codex plugin, and DSH overlay.
- Added reviewed Markdown migration with resumable, hash-reconciled receipts.
- Added lifecycle, recovery, stress, performance, security, and real-host E2E gates.
