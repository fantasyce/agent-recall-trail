#!/usr/bin/env python3
"""AC-6: Real-binary `financial-pa` E2E compatibility test against compiled ART v2.0.

Uses an isolated temp ART_HOME and invokes `financial_pa.mcp_contract.call_checked`
(strict jsonschema.validate()). Never touches live `~/.across` or modifies `financial-pa`.
"""

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path

FIN_PA_SRC = os.environ.get("FINANCIAL_PA_SRC", str(Path.home() / "Documents/projects/financial-pa/src"))
if FIN_PA_SRC not in sys.path:
    sys.path.insert(0, FIN_PA_SRC)

from financial_pa import mcp_contract  # noqa: E402
from mcp import ClientSession, StdioServerParameters  # noqa: E402
from mcp.client.stdio import stdio_client  # noqa: E402


async def call_json(session, name: str, args: dict) -> dict:
    res = await mcp_contract.call_checked(session, name, args)
    text = "".join(item.text for item in res.content if item.type == "text")
    return json.loads(text)


async def run_e2e(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="art-v2-fpa-e2e-") as tmpdir:
        env = os.environ.copy()
        env["ART_HOME"] = tmpdir
        server_params = StdioServerParameters(
            command=str(binary),
            args=["mcp", "serve", "--agent", "financial-pa"],
            env=env,
        )
        async with stdio_client(server_params) as (read, write):
            async with ClientSession(read, write) as session:
                await session.initialize()
                listed = await session.list_tools()
                names = sorted(t.name for t in listed.tools)
                assert names == [
                    "art_feedback",
                    "art_health",
                    "art_memory_capture",
                    "art_memory_consolidate",
                    "art_read",
                    "art_recall",
                ], f"unexpected legacy tool list: {names}"

                # 1. art_health
                health = await call_json(session, "art_health", {})
                assert health["bound_agent_id"] == "financial-pa", health
                assert health["auto_memory"]["enabled"] is True, health
                assert health["governance_mode"] == "autonomous_local", health

                # 2. art_memory_capture (create)
                cap = await call_json(
                    session,
                    "art_memory_capture",
                    {
                        "capture_origin": "agent_initiated",
                        "value_reason": "e2e_contract_check",
                        "session_id": "sess-e2e-1",
                        "title": "FPA E2E Risk Rule",
                        "summary": "Keep single position exposure bounded.",
                        "payload": {
                            "kind": "semantic",
                            "data": {
                                "statement": "Max single position 10 percent.",
                                "applicability": "portfolio",
                            },
                        },
                        "scope_type": "repository",
                        "scope_key": "financial-pa",
                        "sensitivity": "internal",
                        "anchors": [],
                        "idempotency_key": "fpa-e2e-cap-1",
                    },
                )
                mem_id = cap["memory_id"]
                assert mem_id.startswith("artm_"), cap
                assert cap["revision"] == 1, cap
                assert cap["receipt"]["receipt_id"], cap

                # 3. Idempotent replay
                replay = await call_json(
                    session,
                    "art_memory_capture",
                    {
                        "capture_origin": "agent_initiated",
                        "value_reason": "e2e_contract_check",
                        "session_id": "sess-e2e-1",
                        "title": "FPA E2E Risk Rule",
                        "summary": "Keep single position exposure bounded.",
                        "payload": {
                            "kind": "semantic",
                            "data": {
                                "statement": "Max single position 10 percent.",
                                "applicability": "portfolio",
                            },
                        },
                        "scope_type": "repository",
                        "scope_key": "financial-pa",
                        "sensitivity": "internal",
                        "anchors": [],
                        "idempotency_key": "fpa-e2e-cap-1",
                    },
                )
                assert replay["replayed"] is True, replay

                # 4. CAS revision (artm_* preserved)
                rev2 = await call_json(
                    session,
                    "art_memory_capture",
                    {
                        "capture_origin": "agent_initiated",
                        "value_reason": "e2e_revision_check",
                        "session_id": "sess-e2e-1",
                        "title": "FPA E2E Risk Rule v2",
                        "summary": "Updated position limit note.",
                        "payload": {
                            "kind": "semantic",
                            "data": {
                                "statement": "Max single position 8 percent.",
                                "applicability": "portfolio",
                            },
                        },
                        "scope_type": "repository",
                        "scope_key": "financial-pa",
                        "sensitivity": "internal",
                        "anchors": [],
                        "memory_id": mem_id,
                        "expected_revision": 1,
                        "idempotency_key": "fpa-e2e-cap-2",
                    },
                )
                assert rev2["revision"] == 2, rev2
                assert rev2["memory_ref"] == f"memory:{mem_id}@2", rev2

                # 5. art_recall
                rec = await call_json(
                    session,
                    "art_recall",
                    {"query": "position limit", "mode": "lexical", "budget_tokens": 1800},
                )
                assert rec["effective_mode"] == "lexical", rec
                assert any(m["subject_ref"] == f"memory:{mem_id}@2" for m in rec["private_memories"]), rec

                # 6. art_read with @rev + include_anchors=True
                read_ok = await call_json(
                    session,
                    "art_read",
                    {"subject_ref": f"memory:{mem_id}@2", "include_anchors": True},
                )
                assert "anchors" in read_ok, read_ok

                # Bare ID must be rejected
                bare_failed = False
                try:
                    await call_json(
                        session,
                        "art_read",
                        {"subject_ref": f"memory:{mem_id}", "include_anchors": False},
                    )
                except Exception:
                    bare_failed = True
                assert bare_failed, "art_read must reject bare memory ID without @rev"

                # 7. art_feedback with safe_note=None
                fb = await call_json(
                    session,
                    "art_feedback",
                    {
                        "subject_ref": f"memory:{mem_id}@2",
                        "signal": "relevant",
                        "safe_note": None,
                        "idempotency_key": "fpa-e2e-fb-1",
                    },
                )
                assert fb["signal"] == "relevant", fb

                # 8. art_memory_consolidate with dry_run=True and add_relations
                cons = await call_json(
                    session,
                    "art_memory_consolidate",
                    {
                        "dry_run": True,
                        "scope_key": "financial-pa",
                        "add_relations": [],
                    },
                )
                assert cons["apply"] is False, cons

        # 9. Verify physical isolation & 0700/0600 permissions
        db_file = Path(tmpdir) / "spaces/financial-pa/art.sqlite3"
        space_dir = Path(tmpdir) / "spaces/financial-pa"
        assert db_file.is_file()
        assert not (Path(tmpdir) / "spaces/personal/art.sqlite3").exists()
        assert (space_dir.stat().st_mode & 0o777) == 0o700, oct(space_dir.stat().st_mode)
        assert (db_file.stat().st_mode & 0o777) == 0o600, oct(db_file.stat().st_mode)
        print("PASS: financial-pa real-binary E2E (all 6 legacy tools + jsonschema.validate() + isolation + 0700/0600 perms)")


if __name__ == "__main__":
    bin_path = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else Path("target/release/art").resolve()
    assert bin_path.is_file(), f"binary not found: {bin_path}"
    asyncio.run(run_e2e(bin_path))
