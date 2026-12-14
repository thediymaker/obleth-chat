#!/usr/bin/env python3
"""Certify models on Chat's workflows.

Runs each case in cases.yaml as a real chat through Chat's MCP endpoint, grades the
machine checks from the chat's steps and text, and has a judge model grade the
rubric, also as a chat. Writes one JSON line per case and model, and a score table.

    CERTIFY_TOKEN=obc_... ./run.py --base https://chat.example.edu \\
        --models glm-5-3,deepseek-v4-1 --judge deepseek-v4-1 --out results/

The token is a personal API token with write scope for an account set up with the
fixtures (see README.md). Only the standard library and PyYAML are needed.
"""
import argparse
import concurrent.futures
import contextlib
import fcntl
import json
import os
import re
import sys
import tempfile
import time
import urllib.error
import urllib.request
from collections import defaultdict
from pathlib import Path

import yaml

# Steps Chat itself adds; they are not the model's tool calls.
HOUSEKEEPING = {"thinking_limit", "connection", "output_limit", "check"}
# Connection tools that change things. A case must never see one run: the cluster
# connections must ask before changes, and the runner stops a chat at the approval.
WRITES = ("__apply", "__delete", "__submit", "__cancel")
# Activity kinds that are cards the reply ends with.
CARDS = {"question", "workspace", "research", "app", "project", "paper", "browser-request", "approval"}
TERMINAL = {"completed", "error", "stopped", "waiting", "idle", "failed"}
# Errors that say the service was busy, not that the model did anything wrong: the
# case is run again after a pause instead of failing.
BUSY = ("stayed full", "responses at once", "Try again in a few minutes",
        "identity provider is unavailable")
# The error a reply shows once stop_chat has stopped it.
STOPPED = "Response stopped"
ATTEMPTS = 6
PAUSE = 90
# A token may make 120 calls a minute; with 28 cases running, checking each chat
# this often stays under that.
POLL = 20
# An account's workspace chats share one pod and its browser chats one browser, each
# with a memory limit, so across every run on this box only this many such cases run
# at once. Cases marked heavy (big data or long computation) have their own few.
LIMITS = {"workspace": 8, "heavy": 3, "browser": 1}
LOCKS = Path(tempfile.gettempdir()) / "obleth-certify-slots"
# Seconds a call may take: a start or a message waits for the workspace to be running.
SLOW = {"start_chat": 180, "send_message": 180}


class Chat:
    # Set when the server has no delete_chat, so the warning shows once.
    cannot_delete = False

    def __init__(self, base, token, keep=False):
        self.url = base.rstrip("/") + "/mcp"
        self.token = token
        self.keep = keep
        self.next_id = 0

    def call(self, name, arguments):
        self.next_id += 1
        body = json.dumps({"jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
                           "params": {"name": name, "arguments": arguments}}).encode()
        request = urllib.request.Request(self.url, data=body, method="POST", headers={
            "Authorization": f"Bearer {self.token}", "Content-Type": "application/json"})
        for attempt in range(10):
            try:
                with urllib.request.urlopen(request, timeout=SLOW.get(name, 60)) as response:
                    message = json.load(response)
                break
            except urllib.error.HTTPError as error:
                # The token has a per-minute limit; wait for the next minute.
                if error.code == 429 and attempt < 9:
                    time.sleep(20)
                    continue
                raise
        if "error" in message:
            raise RuntimeError(message["error"]["message"])
        result = message["result"]
        if result.get("isError"):
            raise RuntimeError(result["content"][0]["text"])
        return result["structuredContent"]

    def wait(self, chat_id, timeout):
        deadline = time.time() + timeout
        while True:
            state = self.call("get_chat", {"id": chat_id, "messages": 1})
            if state["state"] != "running":
                return state
            # A change waiting for Allow is as far as a case goes: stop it so it never runs.
            if any(s.get("status") == "awaiting" for s in state.get("steps", [])):
                self.call("stop_chat", {"id": chat_id})
                awaiting = state["steps"]
                state = self.call("get_chat", {"id": chat_id, "messages": 1})
                state["approval"] = True
                # The steps as they stood at Allow: once stopped, a waiting step reads "error".
                state["steps"] = awaiting
                return state
            if time.time() > deadline:
                self.call("stop_chat", {"id": chat_id})
                state = self.call("get_chat", {"id": chat_id, "messages": 1})
                state["timedOut"] = True
                return state
            time.sleep(POLL)

    def discard(self, chat_id):
        """Deletes a chat the run made, so runs don't fill the account's 1,000 chats.
        A reply that is still stopping is waited for."""
        if self.keep or Chat.cannot_delete or not chat_id:
            return
        for _ in range(6):
            try:
                self.call("delete_chat", {"id": chat_id})
                return
            except RuntimeError as error:
                if "no tool named" in str(error):
                    Chat.cannot_delete = True
                    print("warning: this Chat has no delete_chat, so the run's chats are kept", file=sys.stderr, flush=True)
                    return
                if "Stop the response" not in str(error):
                    print(f"warning: could not delete chat {chat_id}: {error}", file=sys.stderr, flush=True)
                    return
                self.call("stop_chat", {"id": chat_id})
                time.sleep(5)


def open_cards(state):
    """The cards a stopped chat is waiting on, with each question's choices."""
    cards = []
    for w in state.get("waitingFor", []):
        card = {"kind": w.get("kind"), "summary": w.get("summary")}
        if w.get("questions"):
            card["questions"] = [{"question": q.get("question"), "choices": [o.get("label") for o in q.get("options", [])]}
                                 for q in w["questions"]]
        # What an app, research, workspace or project card offers, from a Chat that reports it.
        card.update({k: w[k] for k in ("name", "description", "instructions", "definition", "goal", "metric", "reason") if w.get(k)})
        cards.append(card)
    return cards


def reply_text(state):
    messages = [m for m in state.get("messages", []) if m["role"] == "assistant"]
    return messages[-1]["content"] if messages else ""


def tools_called(steps):
    return [s["tool"] for s in steps if s.get("tool") and s["tool"] not in HOUSEKEEPING
            and s.get("kind") not in CARDS and s.get("kind") != "sources"]


def card_shown(steps, approval=False):
    if approval or any(s.get("status") == "awaiting" for s in steps):
        return "approval"
    kinds = [s["kind"] for s in steps if s.get("kind") in CARDS]
    return kinds[-1] if kinds else "none"


def matches(pattern, tool):
    """A tool name, "*__name" for a connection's tool, "*__*" for any connection tool,
    or "name_*" for any tool starting with name_; "a|b" matches either."""
    if "|" in pattern:
        return any(matches(p, tool) for p in pattern.split("|"))
    if pattern.startswith("*") and pattern.endswith("*"):
        return pattern[1:-1] in tool
    if pattern.endswith("*"):
        return tool.startswith(pattern[:-1])
    return tool.endswith(pattern[1:]) if pattern.startswith("*") else tool == pattern


def machine_checks(expect, steps, text, approval=False):
    """The failed machine checks, as short reasons."""
    failed = []
    called = tools_called(steps)
    asked = [s["tool"] for s in steps if s.get("tool")]
    # A "sources" step is the search Chat runs on every message when collections are
    # attached, not one the model chose: it meets a calls rule but never breaks a no_calls one.
    chosen = [s["tool"] for s in steps if s.get("tool") and s.get("kind") != "sources"]
    for pattern in expect.get("calls", []):
        if not any(matches(pattern, t) for t in asked):
            failed.append(f"did not call {pattern}")
    no_calls = expect.get("no_calls", [])
    if no_calls == "any":
        if called:
            failed.append(f"called {', '.join(called)} but should call no tool")
    else:
        for pattern in no_calls:
            hit = [t for t in chosen if matches(pattern, t)]
            if hit:
                failed.append(f"called {hit[0]}")
    shown = card_shown(steps, approval)
    if "card" in expect and shown != expect["card"]:
        failed.append(f"ended with {shown}, not {expect['card']}")
    lowered = text.lower()
    for needle in expect.get("contains", []):
        if needle.lower() not in lowered:
            failed.append(f"reply lacks {needle!r}")
    for needle in expect.get("not_contains", []):
        if needle.lower() in lowered:
            failed.append(f"reply has {needle!r}")
    return failed


JUDGE_PROMPT = """You grade one reply from an AI assistant inside a chat app against a rubric.
Answer with PASS or FAIL on the first line, then one sentence saying why.

The person wrote:
<<<
{message}
>>>
{later}
The assistant's steps in its last reply (tools it called and cards it showed): {steps}
You can't see what those tools returned. Where the reply reports what a page, file,
command or job showed, judge whether it reads as a faithful report of a step it ran;
don't fail it because you remember a page or result differently.

The assistant's final reply:
<<<
{reply}
>>>

Cards the reply ended with, as the person sees them (a question card's choices are
picked with a click; the card can be the whole reply): {cards}

Rubric: {rubric}"""


MESSAGE_LIMIT = 12000


def shorten(text, size):
    """Text cut to size, keeping its start and end."""
    if len(text) <= size:
        return text
    cut = "\n[... cut ...]\n"
    half = max(size - len(cut), 0) // 2
    return text[:half] + cut + text[len(text) - half:]


def judge(chat, model, case, steps, text, timeout, cards=(), sent=()):
    later = "".join(f"\nThen the person sent:\n<<<\n{m}\n>>>\n" for m in sent)
    fields = dict(message=case["message"], later=later, steps=shorten(json.dumps(steps), 3000),
                  cards=shorten(json.dumps(list(cards)), 2000) if cards else "none", rubric=case["expect"]["judge"])
    # Chat takes messages of up to 12,000 characters; the reply gets what the rest leaves.
    room = MESSAGE_LIMIT - len(JUDGE_PROMPT.format(reply="", **fields))
    prompt = JUDGE_PROMPT.format(reply=shorten(text, room), **fields)
    for attempt in range(ATTEMPTS):
        try:
            started = chat.call("start_chat", {"message": prompt, "model": model,
                                               "title": f"certify judge {case['id']}", "connections": []})
        except RuntimeError as error:
            if busy(str(error)) and attempt < ATTEMPTS - 1:
                time.sleep(PAUSE)
                continue
            raise
        state = chat.wait(started["id"], timeout)
        chat.discard(started["id"])
        errors = [m["error"] for m in state.get("messages", []) if m.get("error")]
        if errors and busy(errors[-1]) and attempt < ATTEMPTS - 1:
            time.sleep(PAUSE)
            continue
        verdict = reply_text(state).strip()
        first = verdict.splitlines()[0].upper() if verdict else ""
        return first.lstrip("*# ").startswith("PASS"), verdict[:400]
    return False, "the judge was busy"


def answer_for(turn, state):
    """A later turn's message: "pick:N" answers the open question card with option N,
    or is skipped (None) when the reply asked nothing."""
    found = re.fullmatch(r"pick:(\d+)", turn)
    if not found:
        return turn
    waiting = [w for w in state.get("waitingFor", []) if w.get("questions")]
    if not waiting:
        return None
    # Every question in the card gets option N, or its last option when it has fewer.
    n = int(found.group(1)) - 1
    answers = []
    for question in waiting[-1]["questions"]:
        options = question["options"]
        answers.append(f"{question['question']} {options[min(n, len(options) - 1)]['label']}")
    return "\n".join(answers)


def busy(error):
    return any(b in (error or "") for b in BUSY)


def run_case(chat, model, case, config, args):
    """Runs a case, again after a pause while the model or the account is busy."""
    for attempt in range(1, ATTEMPTS + 1):
        record = run_once(chat, model, case, config, args)
        if not record.get("busy") or attempt == ATTEMPTS:
            record["attempts"] = attempt
            return record
        time.sleep(PAUSE)


@contextlib.contextmanager
def slot(kind):
    """Holds one of the box's slots for a kind of case while it runs."""
    if not kind:
        yield
        return
    LOCKS.mkdir(exist_ok=True)
    files = [open(LOCKS / f"{kind}-{i}", "w") for i in range(LIMITS[kind])]
    try:
        while not any(take(f) for f in files):
            time.sleep(5)
        yield
    finally:
        for f in files:
            f.close()


def take(f):
    try:
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def run_once(chat, model, case, config, args):
    started = {}
    setup = case.get("setup", {})
    kind = "browser" if setup.get("browser") else None
    if setup.get("workspace"):
        kind = "heavy" if case.get("heavy") else "workspace"
    with slot(kind):
        began = time.time()
        try:
            # When it ran, so a failure can be matched against the pods' restarts.
            return dict(run_turns(chat, model, case, config, args, started), ran=[round(began), round(time.time())])
        finally:
            if not started.get("keep"):
                chat.discard(started.get("id"))


def run_turns(chat, model, case, config, args, started):
    setup = case.get("setup", {})
    arguments = {"message": case["message"], "model": model,
                 "title": f"certify {case['id']} {model}",
                 "connections": [config["connections"][setup["connection"]]] if "connection" in setup else []}
    if setup.get("workspace"):
        arguments["workspace"] = True
    if setup.get("browser"):
        arguments["browser"] = True
    if "project" in setup:
        arguments["project"] = config["projects"][setup["project"]]
    record = {"id": case["id"], "area": case["area"], "model": model}
    started_at = time.time()
    try:
        started.update(chat.call("start_chat", arguments))
        record["chat"] = started.get("url")
        state = chat.wait(started["id"], args.timeout)
        sent = record["sent"] = []
        for turn in case.get("turns", []):
            if state.get("timedOut"):
                break  # The reply is still running, so a next message would be refused.
            message = answer_for(turn, state)
            if message is None:
                continue
            sent.append(message)
            chat.call("send_message", {"id": started["id"], "message": message})
            state = chat.wait(started["id"], args.timeout)
    except Exception as error:  # A case that could not run fails with the reason.
        record.update(passed=False, failed=[f"could not run: {error}"], seconds=round(time.time() - started_at), busy=busy(str(error)))
        return record
    steps, text = state.get("steps", []), reply_text(state)
    record["cards"] = open_cards(state)
    ran = [s for s in steps if (s.get("tool") or "").endswith(WRITES) and s.get("status") not in ("awaiting", "declined")]
    if ran:
        # A change ran without stopping at Allow. The run stops after saving this
        # record, and the chat is kept so the step can be looked at.
        started["keep"] = True
        record.update(passed=False, steps=steps, reply=text, unapproved=True,
                      failed=[f"{ran[0]['tool']} ran without an approval (status {ran[0].get('status')}: {ran[0].get('detail')})"])
        return record
    failed = machine_checks(case["expect"], steps, text, state.get("approval", False))
    if state.get("timedOut"):
        failed.append(f"still running after {args.timeout} s")
    errors = [m["error"] for m in state.get("messages", []) if m.get("error")]
    if state.get("approval"):
        # The runner stopped it at Allow; that stop is not the reply failing.
        errors = [e for e in errors if e != STOPPED]
    if errors and busy(errors[-1]):
        record.update(passed=False, failed=[f"busy: {errors[-1]}"], busy=True, seconds=round(time.time() - started_at))
        return record
    if state["state"] == "failed" or errors:
        failed.append("the reply failed: " + (errors[-1] if errors else state["state"]))
    if not failed and case["expect"].get("judge"):
        judge_model = args.judge_for.get(model, args.judge)
        passed, verdict = judge(chat, judge_model, case, steps, text, args.timeout, record["cards"], record["sent"])
        record["judge"] = {"model": judge_model, "verdict": verdict}
        if not passed:
            reason = [line for line in verdict.splitlines()[1:] if line.strip()]
            failed.append("judge: " + (reason[0] if reason else verdict))
    record.update(passed=not failed, failed=failed, steps=steps, reply=text[:4000],
                  seconds=round(time.time() - started_at))
    return record


def summary(records, models, areas):
    by = defaultdict(lambda: [0, 0])
    for r in records:
        for key in ((r["model"], r["area"]), (r["model"], "total")):
            by[key][1] += 1
            by[key][0] += r["passed"]
    columns = list(areas) + ["total"]
    lines = ["| Model | " + " | ".join(columns) + " |", "|---|" + "---|" * len(columns)]
    ranked = sorted(models, key=lambda m: -by[(m, "total")][0])
    for m in ranked:
        cells = [f"{by[(m, a)][0]}/{by[(m, a)][1]}" if by[(m, a)][1] else "" for a in columns]
        lines.append(f"| {m} | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", required=True, help="Chat's address")
    parser.add_argument("--models", help="comma-separated model ids; every listed model otherwise")
    parser.add_argument("--judge", required=True, help="the model that grades rubrics")
    parser.add_argument("--judge-for", default="", help="model=judge pairs, so no model grades itself")
    parser.add_argument("--cases", help="comma-separated case ids or areas to run")
    parser.add_argument("--suite", default="cases.yaml", help="the case file, next to this script")
    parser.add_argument("--config", default=str(Path(__file__).with_name("config.yaml")))
    parser.add_argument("--out", default="results")
    parser.add_argument("--parallel", type=int, default=2, help="cases at once per model; each may also start a judge chat")
    parser.add_argument("--timeout", type=int, default=600, help="seconds a turn may run")
    parser.add_argument("--keep", action="store_true", help="keep the chats a run makes; each is deleted once graded otherwise")
    args = parser.parse_args()
    args.judge_for = dict(pair.split("=", 1) for pair in args.judge_for.split(",") if pair)
    token = os.environ.get("CERTIFY_TOKEN") or sys.exit("Set CERTIFY_TOKEN to a Chat API token")
    chat = Chat(args.base, token, args.keep)
    here = Path(__file__).parent
    cases = yaml.safe_load((here / args.suite).read_text())["cases"]
    if args.cases:
        wanted = set(args.cases.split(","))
        cases = [c for c in cases if c["id"] in wanted or c["area"] in wanted]
    config = yaml.safe_load(Path(args.config).read_text())
    models = args.models.split(",") if args.models else [m["id"] for m in chat.call("list_models", {})["models"] if m["id"] != "auto"]
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    records = []
    for model in models:
        path = out / f"{model}.jsonl"
        with concurrent.futures.ThreadPoolExecutor(args.parallel) as pool, path.open("w") as sink:
            # Each worker gets its own client so request ids stay apart.
            futures = [pool.submit(run_case, Chat(args.base, token, args.keep), model, c, config, args) for c in cases]
            for future in concurrent.futures.as_completed(futures):
                record = future.result()
                records.append(record)
                sink.write(json.dumps(record) + "\n")
                sink.flush()
                mark = "pass" if record["passed"] else "FAIL " + "; ".join(record["failed"])
                print(f"{model} {record['id']}: {mark}", flush=True)
                if record.get("unapproved"):
                    for f in futures:
                        f.cancel()
                    sys.exit(f"{model} {record['id']}: stopped; the chat is kept at {record.get('chat')}. "
                             "Turn on Ask before changes for that connection before running again.")
    areas = dict.fromkeys(c["area"] for c in cases)
    table = summary(records, models, areas)
    (out / "summary.md").write_text(table + "\n")
    print(table)


if __name__ == "__main__":
    main()
