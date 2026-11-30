#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
plugin="$repo_root/plugin/agent-recall-trail"

python3 - "$plugin" <<'PY'
import json
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
manifest = json.loads((root / ".codex-plugin/plugin.json").read_text())
assert manifest["name"] == "agent-recall-trail"
assert manifest["version"] == "0.4.0"
assert manifest["skills"] == "./skills/"
assert manifest["mcpServers"] == "./.mcp.json"
assert manifest["interface"]["displayName"] == "Agent Recall Trail"
mcp = json.loads((root / ".mcp.json").read_text())["mcpServers"]["agent-recall-trail"]
assert mcp["args"][1:] == ["mcp", "serve", "--agent", "codex-primary"]
hooks = json.loads((root / "hooks/hooks.json").read_text())["hooks"]
assert set(hooks) == {"UserPromptSubmit", "Stop"}
for event in hooks.values():
    command = event[0]["hooks"][0]["command"]
    assert "$PLUGIN_ROOT/scripts/launch-mcp.sh" in command
    assert "auto-memory hook --agent codex-primary" in command
skill = (root / "skills/agent-recall-trail/SKILL.md").read_text()
assert skill.startswith("---\nname: agent-recall-trail\n")
assert "Basic Memory" not in skill
assert "approve" in skill and "publish" in skill
assert "full_scan" in skill and "semantic" in skill and "hybrid" in skill
assert "optional" in skill
assert "art_knowledge_governance" in skill
assert "Elicitation" in skill
for phrase in [
    "art_governance_ui_open",
    "delegated_local",
    "approve_and_publish",
    "AgentDelegated",
    "default-off",
    "unambiguous",
]:
    assert phrase in skill, phrase
assert "CLI fallback" not in skill
anchor_kinds = [
    "host_session_range",
    "user_statement",
    "file_snapshot",
    "git_object",
    "command_receipt",
    "test_receipt",
    "log_excerpt",
    "external_document",
]
for kind in anchor_kinds:
    assert kind in skill, ("bundled skill", kind)
for integration in [
    root.parents[1] / "integrations/codex/art-recall/SKILL.md",
    root.parents[1] / "integrations/dsh/art-recall/SKILL.md",
]:
    content = integration.read_text()
    for phrase in ["art_governance_ui_open", "delegated_local", "approve_and_publish", "AgentDelegated"]:
        assert phrase in content, (integration, phrase)
    assert "CLI fallback" not in content
    for kind in anchor_kinds:
        assert kind in content, (integration, kind)
policy = (root / "skills/agent-recall-trail/agents/openai.yaml").read_text()
assert "allow_implicit_invocation: true" in policy
bundle_manifest = json.loads((root.parents[1] / "packaging/mcpb/manifest.json.in").read_text())
assert len(bundle_manifest["tools"]) == 11
tool_names = {tool["name"] for tool in bundle_manifest["tools"]}
assert "art_memory_candidate_submit" in tool_names
assert "art_knowledge_governance" in tool_names
assert "art_knowledge_publish" in tool_names
assert "art_memory_consolidate" in tool_names
assert "art_governance_ui_open" in tool_names
PY

python3 "$repo_root/tests/scripts/test_plugin_launch.py"
cargo test -p art-mcp --test mcp_contracts tool_surface_is_exactly_nine_agent_safe_tools
echo 'plugin surface contract passed'
