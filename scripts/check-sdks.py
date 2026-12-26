"""Opt-in loopback integration check. See SDK-QUICKSTART.md."""
import argparse
import json
import os
import subprocess
import threading
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import anthropic
import httpx
import openai


ARGS = {"query": "ledger"}
TOOL = {"name": "search_docs", "description": "Search fixture documents"}
SCHEMA = {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}
MESSAGES = [{"role": "user", "content": "Search the fixture"}]
CHAT_ARGS = dict(model="fixture", messages=MESSAGES,
                 tools=[{"type": "function", "function": {**TOOL, "parameters": SCHEMA}}])
MSG_ARGS = dict(model="fixture", messages=MESSAGES, max_tokens=32,
                tools=[{**TOOL, "input_schema": SCHEMA}])
TEXT = "Searching."
ROOT = Path(__file__).resolve().parents[1]


def chat_payloads(number, stream):
    tool = {"id": f"search-{number}", "type": "function",
            "function": {"name": TOOL["name"], "arguments": json.dumps(ARGS)}}
    base = {"id": f"chat-{number}", "model": "fixture", "created": 1}
    usage = {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
    if not stream:
        message = {"role": "assistant", "content": TEXT, "tool_calls": [tool]}
        return {**base, "object": "chat.completion", "usage": usage,
                "choices": [{"index": 0, "message": message, "finish_reason": "tool_calls"}]}

    def chunk(delta, finish=None):
        return {**base, "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}

    return [(None, chunk({"role": "assistant", "content": TEXT})),
            (None, chunk({"tool_calls": [{**tool, "index": 0}]})),
            (None, chunk({}, "tool_calls")),
            (None, {**base, "object": "chat.completion.chunk", "choices": [], "usage": usage}),
            (None, "[DONE]")]


def message_payloads(number, stream):
    tool = {"type": "tool_use", "id": f"use-{number}", "name": TOOL["name"], "input": ARGS}
    message = {"id": f"msg-{number}", "type": "message", "role": "assistant",
               "model": "fixture", "stop_reason": "tool_use", "stop_sequence": None,
               "usage": {"input_tokens": 10, "output_tokens": 2},
               "content": [{"type": "text", "text": TEXT}, tool]}
    if not stream:
        return message
    events = [
        ("message_start", {"message": {**message, "content": [], "stop_reason": None,
                                       "usage": {"input_tokens": 10, "output_tokens": 0}}}),
        ("content_block_start", {"index": 0, "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": TEXT}}),
        ("content_block_stop", {"index": 0}),
        ("content_block_start", {"index": 1, "content_block": {**tool, "input": {}}}),
        ("content_block_delta", {"index": 1, "delta": {"type": "input_json_delta",
                                                      "partial_json": json.dumps(ARGS)}}),
        ("content_block_stop", {"index": 1}),
        ("message_delta", {"delta": {"stop_reason": "tool_use", "stop_sequence": None},
                           "usage": {"output_tokens": 2}}),
        ("message_stop", {}),
    ]
    return [(kind, {"type": kind, **data}) for kind, data in events]


def fake(stack, path, make_payloads, gate=None):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path != path:
                self.send_error(404)
                return
            server.requests += 1
            body = json.loads(self.rfile.read(int(self.headers["content-length"])))
            stream = body.get("stream", False)
            payload = make_payloads(server.requests, stream)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
            self.end_headers()
            if not stream:
                self.wfile.write(json.dumps(payload).encode())
                return
            for i, (event, data) in enumerate(payload):
                prefix = f"event: {event}\n" if event else ""
                value = data if data == "[DONE]" else json.dumps(data)
                self.wfile.write(f"{prefix}data: {value}\n\n".encode())
                self.wfile.flush()
                if i == 0 and gate is not None and not gate.wait(6):
                    return  # A buffering client fails the SDK assertions below.

    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
    server.requests = 0
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return server


def run(binary, work, missing_model=False):
    work.mkdir(parents=True, exist_ok=True)
    db, routes = work / "sdk.sqlite", work / "routes.toml"
    if db.exists() or routes.exists():
        raise SystemExit("Choose a fresh work directory (sdk.sqlite or routes.toml already exists).")
    print(f"openai={openai.__version__} anthropic={anthropic.__version__} httpx={httpx.__version__}")
    with ExitStack() as stack:
        gate = threading.Event()
        chat = fake(stack, "/v1/chat/completions", chat_payloads, gate)
        msgs = fake(stack, "/provider/v1/messages", message_payloads)
        config = (ROOT / "examples/routes.toml").read_text()
        routes.write_text(config.replace(":9001", f":{chat.server_port}")
                          .replace(":9002", f":{msgs.server_port}"))
        options = ["--semantic-model", work / "missing-model"] if missing_model else []
        proc = stack.enter_context(subprocess.Popen(
            [binary, "serve", *options, "--budget", "0.000500", "--port", "0", "--routes", routes, "--db", db, "--headless"],
            env={**os.environ, "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"},
            stdout=subprocess.PIPE, text=True))
        stack.callback(proc.terminate)
        ready = proc.stdout.readline().strip()
        if not ready.startswith("listening on http://127.0.0.1:"):
            raise RuntimeError(f"Scram did not start: {ready!r}")
        base = ready.split()[-1]
        responses = []
        http = stack.enter_context(httpx.Client(trust_env=False, timeout=10,
                                               event_hooks={"response": [responses.append]}))
        session = "sdk-breaker"
        researcher = openai.OpenAI(api_key="dummy", base_url=base + "/v1", http_client=http,
                                   default_headers={"X-Agent-Session": session,
                                                    "X-Agent-Node": "researcher",
                                                    "X-Scram-Upstream": "chat"})
        planner = anthropic.Anthropic(api_key="dummy", base_url=base, http_client=http,
                                      default_headers={"X-Agent-Session": session,
                                                       "X-Agent-Node": "planner",
                                                       "X-Scram-Upstream": "messages"})
        turns = []
        for _ in range(2):
            reply = researcher.chat.completions.create(**CHAT_ARGS).choices[0].message
            assert reply.content == TEXT and len(reply.tool_calls) == 1
            fn = reply.tool_calls[0].function
            assert fn.name == TOOL["name"] and json.loads(fn.arguments) == ARGS
            turns.append(int(responses[-1].headers["x-scram-call-id"]))

        text, name, arguments = "", "", ""
        with researcher.chat.completions.create(**CHAT_ARGS, stream=True,
                                               stream_options={"include_usage": True}) as chunks:
            for chunk in chunks:
                for choice in chunk.choices:
                    if choice.delta.content:
                        assert not gate.is_set()
                        print(f"first SDK delta={choice.delta.content!r} upstream completion gate=closed")
                        text += choice.delta.content
                        gate.set()
                    for tool in choice.delta.tool_calls or []:
                        name += tool.function.name or ""
                        arguments += tool.function.arguments or ""
        assert (text, name, json.loads(arguments)) == (TEXT, TOOL["name"], ARGS)
        turns.append(int(responses[-1].headers["x-scram-call-id"]))

        planner_calls = 0

        def request_plan(client):
            nonlocal planner_calls
            planner_calls += 1
            return client.messages.create(**MSG_ARGS)

        refusals = 0
        for policy, client, attempts in [("default", planner, 3),
                                         ("disabled", planner.with_options(max_retries=0), 1)]:
            calls_before = planner_calls
            start = len(responses)
            before = (chat.requests, msgs.requests)
            try:
                request_plan(client)
            except anthropic.RateLimitError as exc:
                error_class = f"{type(exc).__module__}.{type(exc).__name__}"
                code = exc.response.json()["error"]["code"]
                assert (exc.status_code, code) == (429, "agent_circuit_breaker_tripped")
            else:
                raise AssertionError("planner admission succeeded")
            blocked = responses[start:]
            assert len(blocked) == attempts
            assert all(r.status_code == 429 and str(r.url) == base + "/v1/messages" for r in blocked)
            after = (chat.requests, msgs.requests)
            dispatches = sum(after) - sum(before)
            application_calls = planner_calls - calls_before
            assert application_calls == 1 and before == after == (3, 0)
            refusals += len(blocked)
            print(f"{policy}: {error_class} "
                  f"status={blocked[-1].status_code} code={code} application_calls={application_calls} "
                  f"http_attempts={len(blocked)} upstream_dispatches={dispatches} upstream_counts={after}")

        report = json.loads(subprocess.check_output(
            [binary, "report", "--db", db, "--session", session, "--format", "json"]))
        reason = report["reason"]["ToolLoop"]
        assert reason == {"node": "researcher", "turns": turns}
        assert report["triggering_turn"] == turns[-1] and report["status"] == "tripped"
        assert [(c["turn"], c["status"], c["cost_microdollars"]) for c in report["calls"]] == [
            (t, "settled", 140) for t in turns]
        assert report["settled_microdollars"] == 420 and report["outstanding_microdollars"] == 0
        assert report["prevention"]["recorded_blocked_requests"] == refusals
        admissions = report["prevention"]["admissions"]
        assert len(admissions) == refusals and all(b["after_trip"] and b["node"] == "planner"
                                                   for b in admissions)
        print("report", json.dumps({k: report[k] for k in
              ("status", "triggering_turn", "reason", "settled_microdollars")} |
              {"recorded_blocked_requests": refusals}))

        healthy = planner.with_options(default_headers={"X-Agent-Session": "sdk-healthy"})
        def check_message(msg):
            first, second = msg.content
            assert first.type == "text" and first.text == TEXT
            assert (second.type, second.name, second.input) == ("tool_use", TOOL["name"], ARGS)
        check_message(healthy.messages.create(**MSG_ARGS))
        with healthy.messages.stream(**MSG_ARGS) as stream:
            assert "".join(stream.text_stream) == TEXT
            check_message(stream.get_final_message())
        assert msgs.requests == 2
        print("Both SDKs parsed text and search_docs in ordinary and streamed responses.")
        model = "gpt-4.1-mini-2025-04-14"
        researcher.with_options(default_headers={"X-Agent-Session": "sdk-catalog"}).chat.completions.create(
            **{**CHAT_ARGS, "model": model})
        report = json.loads(subprocess.check_output(
            [binary, "report", "--db", db, "--session", "sdk-catalog", "--format", "json"]))
        call, = report["calls"]
        assert call["pricing"]["requested_model"] == model and call["pricing"]["origin"] == "catalog"
        assert (call["input_tokens"], call["output_tokens"], call["cost_picodollars"]) == (10, 2, 7_200_000)
        print(f"catalog {model} input=10 output=2 cost_picodollars={call['cost_picodollars']}")
        # Two calls per node stay below the repeat threshold. Together they
        # settle 560 microdollars across providers against a 500 microdollar cap.
        shared = {"X-Agent-Session": "sdk-shared-budget"}
        chat_client = researcher.with_options(default_headers=shared)
        msg_client = planner.with_options(default_headers=shared, max_retries=0)
        for _ in range(2):
            chat_client.chat.completions.create(**CHAT_ARGS)
            msg_client.messages.create(**MSG_ARGS)
        before = (chat.requests, msgs.requests)
        try:
            msg_client.messages.create(**MSG_ARGS)
        except anthropic.RateLimitError as exc:
            error = exc.response.json()["error"]
            assert (exc.status_code, error["scope"], error["limit"], error["observed"]) == (
                429, "session", 500, 560)
        else:
            raise AssertionError("shared session budget was not enforced")
        assert before == (chat.requests, msgs.requests)
        print("Shared session budget: 560/500 microdollars, HTTP 429, zero dispatches")
        print(f"Database: {db}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--missing-model", action="store_true")
    args = parser.parse_args()
    run(args.binary.resolve(), args.work_dir.resolve(), args.missing_model)
