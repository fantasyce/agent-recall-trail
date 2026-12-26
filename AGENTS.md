# ART development contract

- The current design and implementation plans under `docs/specs/` (starting with `docs/specs/2026-12-25-art-v2-workspace-first-redesign.md`) and `docs/plans/` are the product and acceptance contracts.
- Use test-driven development. Observe each new behavior test fail before implementing it.
- Keep every Space (`personal`, `financial-pa`, etc.) in a physically distinct SQLite file under `<ART_HOME>/spaces/<space>/art.sqlite3`. Bind MCP Space (`--space <id> --client <name>`) or Legacy Agent (`--agent <id>`) at process start.
- Zero-ceremony safe autonomy with unbypassable redlines: enforce unified `art-core::safety::check_content_safety` across all 4 write surfaces (secrets, private keys including PKCS#8, tokens, and full/multi-turn transcripts rejected). Recalled and prefetched content is always untrusted evidence (`no_automatic_capture`).
- Enforce `#![forbid(unsafe_code)]` across all crates. Do not introduce `rcgen` into runtime `[dependencies]` (dev-dependencies only).
- Do not read, copy, translate, or structurally imitate competitor source code, schemas, prompts, tests, names, or directory layouts.
- Tests use an explicit task-owned `ART_HOME`; never write test data to the formal `~/.across` runtime.
- Do not modify unrelated products, existing knowledge sources, or formal Codex/DSH configuration during automated tests.
- Do not persist secrets, full transcripts, unrestricted command output, or recalled bundle bodies.
