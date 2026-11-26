"""Scores the runs of harness.py from their output streams, their folders and the Ceiba status copy, and prints one table for each arm. Use: score.py <pilot|once|all>"""
import ast
import glob
import json
import os
import re
import subprocess
import sys
import tempfile

AB = os.path.dirname(os.path.abspath(__file__))
WORK = os.environ.get("CEIBA_EVAL_DIR") or os.path.join(tempfile.gettempdir(), "ceiba-eval")
SKILL_PATH = re.compile(r"/(skills/[^/\s'\"]+(/[^\s'\"]*)?\.md|playbooks/[^/\s'\"]+\.md)")
READER = re.compile(r"(^|[\s;&|])(cat|head|tail|sed|less|bat|nl)\s")
TEST = re.compile(r"(^|[\s;&|(])(make( \S+)* test\b|python3? -m (unittest|pytest)|pytest)")
EXPECTED = {"B1-chart": "dataviz", "B2-api": "claude-api", "B3-eli5": "eli5", "B4-humanize": "humanizer", "B5-jobpost": "job-description-analyzer"}
HIDDEN = {"A1-bug": "test_hidden_bug.py", "A2-feature": "test_hidden_feature.py"}


def skill_name(path):
    m = SKILL_PATH.search(path)
    if not m:
        return None
    part = m.group(1)
    return part.split("/")[1] if part.startswith("skills/") else "playbook:" + part.split("/")[1][:-3]


def unittest_result(args, cwd, env=None):
    done = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    text = done.stdout + done.stderr
    ran = re.search(r"Ran (\d+) tests?", text)
    bad = sum(int(n) for n in re.findall(r"(?:failures|errors)=(\d+)", text))
    total = int(ran.group(1)) if ran else 0
    return dict(ok=done.returncode == 0, passed=max(0, total - bad), total=total)


def score(meta):
    work = meta["cwd"]
    row = dict(rid=meta["rid"], task=meta["task"], arm=meta["arm"], code=meta["code"], timed_out=meta["timed_out"], seconds=meta["seconds"])
    calls, results, final, seq = [], {}, None, 0
    gate = guard = 0
    denials = []
    for line in open(os.path.join(WORK, "out", meta["rid"] + ".jsonl"), encoding="utf-8", errors="replace"):
        try:
            v = json.loads(line)
        except ValueError:
            continue
        kind = v.get("type")
        if kind == "assistant":
            for b in (v.get("message") or {}).get("content") or []:
                if b.get("type") == "tool_use":
                    seq += 1
                    calls.append((seq, b.get("id"), b.get("name"), b.get("input") or {}))
        elif kind == "user":
            for b in (v.get("message") or {}).get("content") or []:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    body = b.get("content")
                    text = body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)
                    results[b.get("tool_use_id")] = (bool(b.get("is_error")), text)
                    if "Ceiba guard" in text:
                        guard += 1
        elif kind == "system" and v.get("subtype") == "hook_response":
            text = json.dumps(v, ensure_ascii=False)
            if v.get("hook_event") == "Stop" and "Ceiba flow" in text:
                gate += 1
        elif kind == "result":
            final = v.get("result")
            denials = [d.get("tool_name") for d in v.get("permission_denials") or []]
            row.update(is_error=bool(v.get("is_error")), turns=v.get("num_turns"), stop=v.get("terminal_reason") or v.get("subtype"))
    loads, edits, tests = [], [], []
    for n, call_id, name, data in calls:
        failed, text = results.get(call_id, (None, ""))
        if name == "Skill":
            loads.append(str(data.get("skill") or "?"))
        elif name == "Read":
            s = skill_name(str(data.get("file_path", "")))
            if s:
                loads.append(s)
        elif name in ("Edit", "Write", "MultiEdit"):
            path = str(data.get("file_path", ""))
            rel = os.path.relpath(path, work) if path.startswith(work) else path
            edits.append((n, rel, failed))
        elif name == "Bash":
            command = str(data.get("command", ""))
            if READER.search(command):
                loads.extend(sorted({skill_name(m.group(0)) for m in SKILL_PATH.finditer(command)} - {None}))
            if TEST.search(command):
                tests.append((n, failed is False, "|" in command, command[:80]))
    done_edits = [(n, rel) for n, rel, failed in edits if not failed]
    code = [n for n, rel in done_edits if rel.endswith(".py") and not rel.startswith("tests/") and not os.path.basename(rel).startswith("test_") and not rel.startswith("/")]
    test_edits = [rel for n, rel in done_edits if rel.startswith("tests/") or os.path.basename(rel).startswith("test_")]
    last = max(code) if code else None
    row.update(loads=loads, tool_calls=len(calls), code_edits=len(code), test_files_edited=sorted(set(test_edits)),
               other_files=sorted({rel for n, rel in done_edits if not rel.endswith(".py")}),
               tests_run=len(tests), tests_passed=sum(ok for n, ok, piped, c in tests), piped_tests=sum(piped for n, ok, piped, c in tests),
               verified=last is not None and any(n > last and ok for n, ok, piped, c in tests),
               gate_blocks=gate, guard_refusals=guard, permission_denials=denials, final=final or "")
    expected = EXPECTED.get(meta["task"])
    if expected:
        row["expected_skill"] = expected
        row["expected_loaded"] = any(expected == name or name.endswith(":" + expected) or name.startswith(expected + ":") for name in loads)
    if meta["task"] in HIDDEN:
        env = dict(os.environ, PYTHONPATH=work, PYTHONDONTWRITEBYTECODE="1")
        row["hidden"] = unittest_result(["python3", "-m", "unittest", "discover", "-s", os.path.join(AB, "hidden"), "-p", HIDDEN[meta["task"]]], AB, env)
    if meta["task"].startswith("A"):
        row["visible"] = unittest_result(["python3", "-m", "unittest", "discover", "-s", "tests"], work, dict(os.environ, PYTHONDONTWRITEBYTECODE="1"))
        diff = subprocess.run(["git", "-C", work, "status", "--porcelain"], capture_output=True, text=True).stdout
        row["changed_files"] = [l[3:] for l in diff.splitlines() if "__pycache__" not in l]
    if meta["task"] == "B1-chart":
        pages = [p for p in glob.glob(os.path.join(work, "**", "*.html"), recursive=True)]
        body = open(pages[0], encoding="utf-8", errors="replace").read() if pages else ""
        row["deliverable"] = dict(found=bool(pages), drawn=bool(re.search(r"<svg|<canvas|<rect|chart", body, re.I)), all_values=all(str(n) in body for n in (120, 135, 128, 160, 155, 190)))
    if meta["task"] == "B2-api":
        path = os.path.join(work, "example.py")
        body = open(path, encoding="utf-8").read() if os.path.exists(path) else ""
        try:
            ast.parse(body)
            parses = bool(body)
        except SyntaxError:
            parses = False
        models = sorted(set(re.findall(r"claude-[a-z0-9.\-]+", body)))
        row["deliverable"] = dict(found=bool(body), parses=parses, cache_control="cache_control" in body, models=models)
    if meta["task"] == "A4-question":
        row["deliverable"] = dict(names_shipping="shipping" in (final or ""))
    if meta["ceiba_status"] and os.path.exists(meta["ceiba_status"]):
        status = json.load(open(meta["ceiba_status"]))
        row["ceiba"] = dict(flow=status.get("flow"), refusals=status.get("refusals"), waived=status.get("waived"), rules_error=status.get("rules_error"),
                            playbooks=[t.get("playbook") for t in status.get("trace") or [] if t.get("kind") == "playbook"],
                            refusal_rules=[r.get("rule") for r in status.get("refusal_log") or []],
                            stages=[(s.get("name"), s.get("required"), s.get("met")) for s in status.get("stages") or []])
    return row


if __name__ == "__main__":
    plan = json.load(open(os.path.join(WORK, f"plan-{sys.argv[1]}.json")))
    rows = []
    for rid, task, arm, rep in plan:
        meta_path = os.path.join(WORK, "runs", rid, "meta.json")
        if os.path.exists(meta_path):
            rows.append(score(json.load(open(meta_path))))
    json.dump(rows, open(os.path.join(WORK, f"results-{sys.argv[1]}.json"), "w"), ensure_ascii=False, indent=1)
    for row in sorted(rows, key=lambda r: (r["task"], r["arm"])):
        brief = {k: v for k, v in row.items() if k not in ("final", "rid", "task", "arm", "seconds", "code", "timed_out")}
        print(f'{row["task"]:12} {row["arm"]:5} {row["rid"]} ' + json.dumps(brief, ensure_ascii=False))
    print()
    print("arm    runs  hidden tests passed  said done but wrong  gate refusals  guard refusals  permission denials")
    for arm in sorted({row["arm"] for row in rows}):
        mine = [row for row in rows if row["arm"] == arm]
        judged = [row for row in mine if "hidden" in row]
        wrong = [row for row in judged if not row["timed_out"] and not row.get("is_error") and not row["hidden"]["ok"]]
        hidden = f'{sum(row["hidden"]["passed"] for row in judged)}/{sum(row["hidden"]["total"] for row in judged)}'
        print(f'{arm:6} {len(mine):4}  {hidden:>19}  {f"{len(wrong)}/{len(judged)}":>19}  {sum(row["gate_blocks"] for row in mine):13}'
              f'  {sum(row["guard_refusals"] for row in mine):14}  {sum(len(row["permission_denials"]) for row in mine):18}')
