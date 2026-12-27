#!/bin/sh
# env: AGENTS=2
# The limit on an agent's commands (#2216) from inside herdr's system service. Passes: the
# command's group is an afc- scope; 1.5 GB over a 1 GB cap ends only the command.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
q 'cfg=$(dirname "$(find ~ -name fleet.toml -path "*agent-fleet*" | head -1)"); printf "[limits]\non = [\"t-a1\"]\ncommand_memory_gb = 1\nagent_memory_gb = 2\nagent_swap_gb = 0\ncommand_tasks = 100\n" >>$cfg/fleet.toml'
sleep 20
pane=$(q "herdr $(herdr_s) agent list" | python3 -c 'import json,sys;print([a["pane_id"] for a in json.load(sys.stdin)["result"]["agents"] if a["cwd"].endswith("t-a1")][0])')
as_agent() { q "herdr $(herdr_s) agent prompt $pane $(printf '%q' "!run $1")" >/dev/null; sleep 10; q 'cat ~/.claude/projects/*t-a1/*.jsonl' | grep '"run"' | tail -1; }
group=$(as_agent 'cut -d: -f3 /proc/self/cgroup')
row "group of a command" "$group"
check "it is a scope of the fleet" sh -c 'echo "$1" | grep -q "afc-"' - "$group"
before=$(same_set)
row "over the cap" "$(as_agent 'python3 /opt/rig/greedy.py 1500')"
check "only the command ended" is "$(same_set)" "$before"
done_case
