# ART — Agent Recall Trail v2.0

ART is a local-first, **Space-First** unified brain for coding agents. Antigravity, Codex, and DeepSeek Harness (DSH) share one project-scoped SQLite database (`spaces/personal/art.sqlite3`), while separate business domains (such as `financial-pa`) remain physically isolated in their own SQLite file.

## Highlights

- **Space-First Architecture**: one physical SQLite file per Space (`<ART_HOME>/spaces/<space>/art.sqlite3`), scoped by normalized `project` slug (worktree-safe pure-FS inference via `.art-project`, `gitdir`/`commondir`, and `origin` remote).
- **4 Focused Crates (`#![forbid(unsafe_code)]`)**: `art-core`, `art-store`, `art-mcp`, and `art-cli` — ~50% smaller than v0.4.0 with no governance web UI, Elicitation state machine, or split-brain control DB.
- **Dual-Mode MCP Server**:
  - **Mode A (`--space <id> --client <name>`)**: 8 clean v2 tools — `art_recall`, `art_read`, `art_remember`, `art_playbook`, `art_doc_publish`, `art_consolidate`, `art_feedback` (`helpful|harmful|relevant|stale|conflict|unsafe`), and `art_health`.
  - **Mode B (`--agent <id>`)**: exact 6-tool legacy v1 contract (`art_health`, `art_recall`, `art_read`, `art_memory_capture`, `art_feedback`, `art_memory_consolidate`) preserving `artm_*` IDs and strict JSON Schema compatibility.
- **ACE Playbook & Read-Only Wiki Mirror**: incremental bullet rules with CAS, `art_feedback`-driven helpful/harmful ranking and auto-deprecation, plus `.wiki.lock`-guarded atomic `wiki/<project>/{PLAYBOOK.md,docs/<slug>.md}` snapshots.
- **Incremental Local Hybrid Vectors**: OpenAI-compatible embedding adapter allowing loopback `http://` (`127.0.0.1`/`localhost`/`[::1]`) and remote `https://`; pure-Rust normalized `f32` cosine dot product with `>= 0.35` floor, per-item `content_hash` sync computed outside write locks, and graceful lexical fallback.
- **Zero-`Jieba` `SessionStart` Prefetch**: read-only `art prefetch` loads project Playbook rules and recent decisions in < 15ms P95 on 10,000-row stores, fenced inside `<art-untrusted-memory>` with prompt-injection filtering and CJK-aware token budgeting.
- **Safe Drift Probe**: hot-path `art_recall` checks `cwd`-confined `file_snapshot` SHA-256 digests without spawning `git` (rejecting symlinks and files > 4 MiB); `art dream --check-anchors` batches `git cat-file --batch-check`.
- **Unbypassable Safety Redlines**: unified `art-core::safety::check_content_safety` enforced across all 4 write surfaces (blocks credentials, PKCS#8/RSA/EC/OpenSSH private keys, cloud tokens, JWTs, and multi-turn raw transcripts). Owner-only `0700`/`0600` file permissions, no symlinks, and `no_automatic_capture` on recalled evidence.

## Quick Start

```bash
cargo build --release --locked
./target/release/art --home /path/to/art-home init --confirm
./target/release/art --home /path/to/art-home doctor --space personal --json
./target/release/art --home /path/to/art-home mcp serve --space personal --client codex
./target/release/art --home /path/to/art-home prefetch --space personal --cwd . --budget 600 --format codex-hook
```

## Migrating from v0.4.0

```bash
# 1. Read-only dry-run audit
art migrate-v2 --from ~/.across --binary ~/.local/bin/art --dry-run

# 2. Lossless migration with active-lock check, Online Backup, and binary backup
art migrate-v2 --from ~/.across --binary ~/.local/bin/art --confirm

# 3. Byte-exact rollback (removes spaces/ and restores config/art, data/art, and old binary)
art migrate-v2 --rollback ~/.across/backups/v0.4.0-<timestamp> --to ~/.across --binary ~/.local/bin/art --confirm
```

## Community & Feedback

- Submit a [verified install report](https://github.com/fantasyce/agent-recall-trail/issues/new?template=verified-install.yml) (no credentials, private knowledge, or full transcripts).
- Report issues or suggestions on [GitHub Issues](https://github.com/fantasyce/agent-recall-trail/issues).

## License

Apache-2.0
