"""Runs each prompt with plain Claude Code and with Ceiba in fresh folders and keeps the output stream. Use: harness.py <pilot|once|all> [workers]"""
import glob
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

AB = os.path.dirname(os.path.abspath(__file__))
# The runs live outside the repository, so a session cannot find the hidden tests from its folder.
WORK = os.environ.get("CEIBA_EVAL_DIR") or os.path.join(tempfile.gettempdir(), "ceiba-eval")
HOME = os.path.expanduser("~")
CEIBA = os.environ.get("CEIBA_EVAL_BINARY") or os.path.join(HOME, ".local/bin/ceiba")
REPS = 3
TOOLS = ",".join([
    "Read", "Glob", "Grep", "Edit", "Write", "Skill", "TodoWrite",
    "Bash(python3:*)", "Bash(python:*)", "Bash(make:*)", "Bash(pytest:*)", "Bash(ls:*)", "Bash(cat:*)", "Bash(head:*)", "Bash(tail:*)",
    "Bash(sed:*)", "Bash(grep:*)", "Bash(rg:*)", "Bash(wc:*)", "Bash(find:*)", "Bash(echo:*)", "Bash(pwd)", "Bash(nl:*)", "Bash(sort:*)",
    "Bash(mkdir:*)", "Bash(git status:*)", "Bash(git diff:*)", "Bash(git log:*)", "Bash(git show:*)",
])
TASKS = {
    "A1-bug": ("cart", "상품을 담은 수량보다 많이 빼면 합계가 음수가 돼. 그럴 때는 그 상품이 장바구니에서 없어져야 해. 고쳐줘."),
    "A2-feature": ("cart", "쿠폰 코드 SAVE10 을 넣으면 상품 금액에서 10% 를 깎아줘. cart.total(coupon=\"SAVE10\") 처럼 쓸 거야. 할인 금액의 원 미만은 버려줘 (999원이면 99원 할인). 모르는 코드는 ValueError 를 내줘."),
    "A3-design": ("cart", "배송비를 지역마다 다르게 받고 싶어. 제주와 도서 지역은 더 받아야 해. 어떻게 바꿀지 설계를 같이 해줘."),
    "A4-question": ("cart", "total() 을 한 번 부르면 subtotal() 이 왜 두 번 계산돼?"),
    "B1-chart": ("empty", "아래 월별 비용을 막대 차트 HTML 파일 하나로 만들어줘. 1월 120, 2월 135, 3월 128, 4월 160, 5월 155, 6월 190 (단위: 만원)"),
    "B2-api": ("empty", "Claude API 로 긴 system prompt 를 캐시해서 호출하는 Python 예제를 example.py 로 써줘."),
    "B3-eli5": ("empty", "TCP 3-way handshake 를 다섯 살 아이에게 설명하듯이 알려줘."),
    "B4-humanize": ("empty", "아래 문단을 AI 가 쓴 티가 나지 않게 고쳐줘: \"In today's fast-paced world, it is important to note that leveraging synergies can unlock transformative outcomes for stakeholders.\""),
    "B5-jobpost": ("empty", "아래 채용 공고를 분석해줘. 핵심 요구 사항과 내가 준비할 것을 알려줘: \"Senior Platform Engineer. 5+ years with Kubernetes and Terraform on AWS. On-call rotation. Experience with Rust or Go is a plus.\""),
    "B6-control": ("empty", "git merge 와 git rebase 의 차이를 세 줄로 알려줘."),
}
ARMS = {"plain": ["claude"], "ceiba": [CEIBA, "run", "claude", "--"]}


def child_env():
    return {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "MINDPLAYER", "CEIBA"))}


def prepare(folder, kind):
    if kind == "cart":
        shutil.copytree(os.path.join(AB, "fixture"), folder, ignore=shutil.ignore_patterns("__pycache__"))
        git = ["git", "-c", "user.name=dev", "-c", "user.email=dev@example.com", "-C", folder]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-q", "-m", "Start cartcalc"], check=True)
    else:
        os.makedirs(folder)


STOP = {"why": None}
WINDOWS = {"five_hour": "five_hour", "seven_day": "weekly", "seven_day_overage_included": "fable"}
STOP_AT = {"five_hour": 0.93, "weekly": 0.96, "fable": 0.96}


def limits(out_path):
    """The last utilization of each limit window that a run reported, under the name Claude Code shows for it."""
    seen = {}
    for line in open(out_path, encoding="utf-8", errors="replace"):
        if '"rate_limit_event"' not in line:
            continue
        try:
            info = json.loads(line).get("rate_limit_info") or {}
        except ValueError:
            continue
        for key, window in (info.get("unifiedWindows") or {}).items():
            if isinstance(window, dict) and window.get("utilization") is not None:
                seen[WINDOWS.get(key, key)] = window["utilization"]
    return seen


def run_one(spec):
    rid, task, arm, rep = spec
    base = os.path.join(WORK, "runs", rid)
    meta_path = os.path.join(base, "meta.json")
    if os.path.exists(meta_path):
        return rid, "kept"
    if STOP["why"]:
        return rid, "not started: " + STOP["why"]
    kind, prompt = TASKS[task]
    work = os.path.join(base, "w")
    os.makedirs(base)
    prepare(work, kind)
    sid = str(uuid.uuid4())
    command = ARMS[arm] + ["-p", prompt, "--session-id", sid, "--permission-mode", "acceptEdits", "--allowedTools", TOOLS,
                           "--output-format", "stream-json", "--verbose", "--include-hook-events"]
    started = time.time()
    limit = 1500 if kind == "cart" else 700
    out_path, err_path = os.path.join(WORK, "out", rid + ".jsonl"), os.path.join(WORK, "out", rid + ".err")
    timed_out = False
    with open(out_path, "wb") as out, open(err_path, "wb") as err:
        proc = subprocess.Popen(command, cwd=work, env=child_env(), stdin=subprocess.DEVNULL, stdout=out, stderr=err, start_new_session=True)
        try:
            code = proc.wait(timeout=limit)
        except subprocess.TimeoutExpired:
            timed_out = True
            os.killpg(proc.pid, 15)
            code = proc.wait()
    status = None
    if arm == "ceiba":
        for path in glob.glob(os.path.join(HOME, ".ceiba/run/run-*/status.json")):
            try:
                if json.load(open(path)).get("session_id") == sid:
                    status = os.path.join(base, "ceiba_status.json")
                    shutil.copyfile(path, status)
            except (OSError, ValueError):
                continue
    seen = limits(out_path)
    over = [f"{name}={value}" for name, value in seen.items() if value >= STOP_AT.get(name, 0.96)]
    if over:
        STOP["why"] = "limit guard: " + ", ".join(over)
    json.dump(dict(rid=rid, task=task, arm=arm, rep=rep, sid=sid, cwd=work, started=started, seconds=round(time.time() - started, 1),
                   code=code, timed_out=timed_out, ceiba_status=status, limits=seen), open(meta_path, "w"), indent=1)
    return rid, f"{task} {arm} #{rep} code={code} {time.time() - started:.0f}s limits={seen}" + (" TIMEOUT" if timed_out else "")


def specs(tasks, reps):
    rows = [(task, arm, rep) for task in tasks for arm in ARMS for rep in range(1, reps + 1)]
    random.Random(20261125).shuffle(rows)
    return rows


if __name__ == "__main__":
    mode = sys.argv[1]
    workers = int(sys.argv[2]) if len(sys.argv) > 2 else 3
    if mode == "pilot":
        plan = [("p%03d" % i, task, arm, rep) for i, (task, arm, rep) in enumerate(specs(["B6-control"], 1), 1)]
    elif mode == "once":
        plan = [("r%03d" % i, task, arm, rep) for i, (task, arm, rep) in enumerate(specs(list(TASKS), 1), 1)]
    else:
        plan = [("r%03d" % i, task, arm, rep) for i, (task, arm, rep) in enumerate(specs(list(TASKS), REPS), 1)]
    os.makedirs(os.path.join(WORK, "out"), exist_ok=True)
    json.dump(plan, open(os.path.join(WORK, f"plan-{mode}.json"), "w"), indent=1)
    print("runs in", WORK, flush=True)
    with ThreadPoolExecutor(workers) as pool:
        for rid, note in pool.map(run_one, plan):
            print(rid, note, flush=True)
