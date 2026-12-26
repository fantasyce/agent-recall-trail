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
assert manifest["version"] == "2.0.0"
assert manifest["skills"] == "./skills/"
assert manifest["mcpServers"] == "./.mcp.json"
assert manifest["interface"]["displayName"] == "Agent Recall Trail"

mcp = json.loads((root / ".mcp.json").read_text())["mcpServers"]["agent-recall-trail"]
assert mcp["args"][1:] == ["mcp", "serve", "--space", "personal", "--client", "codex"], mcp["args"]

hooks = json.loads((root / "hooks/hooks.json").read_text())["hooks"]
assert set(hooks) == {"SessionStart"}, set(hooks)
command = hooks["SessionStart"][0]["hooks"][0]["command"]
assert "$PLUGIN_ROOT/scripts/launch-mcp.sh" in command
assert "prefetch --space personal" in command

skill = (root / "skills/agent-recall-trail/SKILL.md").read_text()
assert skill.startswith("---\nname: agent-recall-trail\n")
for phrase in ["art_recall", "art_read", "art_remember", "art_playbook", "art_doc_publish", "art_consolidate", "art_feedback", "art_health"]:
    assert phrase in skill, phrase

policy = (root / "skills/agent-recall-trail/agents/openai.yaml").read_text()
assert "allow_implicit_invocation: true" in policy

bundle_manifest = json.loads((root.parents[1] / "packaging/mcpb/manifest.json.in").read_text())
assert len(bundle_manifest["tools"]) == 8
tool_names = {tool["name"] for tool in bundle_manifest["tools"]}
assert tool_names == {
    "art_recall",
    "art_read",
    "art_remember",
    "art_playbook",
    "art_doc_publish",
    "art_consolidate",
    "art_feedback",
    "art_health",
}
PY

cargo test -p art-mcp --test dual_mode_contracts
echo 'plugin surface contract passed'
