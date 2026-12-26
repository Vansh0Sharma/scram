"""Immutable response tapes. content contains event indices, not socket offsets."""

import json


def encode(value):
    return json.dumps(value, separators=(",", ":"))


def fixture(
    dialect="openai",
    size=1024,
    output=64,
    deltas=0,
    delay=0,
    first=0,
    cadence=0,
    fragment=65536,
    barrier=0,
    gate=False,
    tools=0,
    mode="",
    slot=0,
    text=None,
    args='{"q":"logs"}',
    tool_id="t",
):
    chat = dialect == "openai"
    stream = bool(deltas or tools and mode != "json")
    msg = {"role": "user", "content": f"{slot:04}ID0000000000000000"}
    request = {
        "model": "fixture",
        "messages": [msg],
        "stream": stream,
        "max_tokens": 8192,
    }
    if chat and stream:
        request["stream_options"] = {"include_usage": True}
    msg["content"] += "x" * (size - len(encode(request)))
    assert len(encode(request)) == size
    events, content = [], []

    def emit(kind, data, visible=False):
        if visible:
            content.append(len(events))
        prefix = "" if chat else "event: " + kind + "\n"
        if chat:
            data.update(
                id="bench", object="chat.completion.chunk", model="fixture", created=1
            )
        else:
            data.update(type=kind)
        events.append(prefix + "data: " + encode(data) + "\n\n")

    def chunk(data, visible=False, finish=None):
        emit(
            "",
            {"choices": [{"index": 0, "delta": data, "finish_reason": finish}]},
            visible,
        )

    def block(kind, index, value=None, visible=False):
        data = {"index": index}
        if kind == "start":
            data["content_block"] = value
        if kind == "delta":
            data["delta"] = value
        emit("content_block_" + kind, data, visible)

    usage = (
        {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        if chat
        else {"input_tokens": 10, "output_tokens": 2}
    )
    if mode == "cache":
        if chat:
            usage.update(prompt_tokens_details={"cached_tokens": 3})
        else:
            usage.update(
                cache_read_input_tokens=3,
                cache_creation_input_tokens=4,
                cache_creation={
                    "ephemeral_5m_input_tokens": 4,
                    "ephemeral_1h_input_tokens": 0,
                },
            )
    if mode == "missing":
        usage = {}
    if not stream:
        body = text or "y" * output
        if chat:
            assistant = {"role": "assistant", "content": body}
            if tools:
                assistant.update(
                    tool_calls=[
                        {
                            "id": tool_id,
                            "type": "function",
                            "function": {"name": "search", "arguments": args},
                        }
                    ]
                )
            data = {
                "id": "bench",
                "model": "fixture",
                "created": 1,
                "object": "chat.completion",
                "choices": [
                    {
                        "index": 0,
                        "message": assistant,
                        "finish_reason": "tool_calls" if tools else "stop",
                    }
                ],
            }
        else:
            data = {
                "id": "bench",
                "type": "message",
                "role": "assistant",
                "model": "fixture",
                "content": [{"type": "text", "text": body}],
                "stop_reason": "end_turn",
            }
        if usage:
            data.update(usage=usage)
        events.append(encode({"error": "fixture"} if mode == "error" else data))
    else:
        events.append(": heartbeat\n\n")
        if chat:
            chunk({"role": "assistant"})
        else:
            emit(
                "message_start",
                {
                    "message": {
                        "id": "m",
                        "type": "message",
                        "role": "assistant",
                        "content": [],
                        "model": "fixture",
                        "usage": {"input_tokens": 10, "output_tokens": 0}
                        if usage
                        else {},
                    }
                },
            )
            if deltas:
                block("start", 0, {"type": "text", "text": ""})
        for i in range(deltas):
            word = f"{i:04}"
            if chat:
                chunk({"content": word}, True)
            else:
                block("delta", 0, {"type": "text_delta", "text": word}, True)
        if deltas and not chat:
            block("stop", 0)
        for part in range(2):
            for j in range(tools):
                piece = args[:5] if not part else args[5:]
                idx = j + int(bool(deltas))
                if chat:
                    call = {"index": j, "function": {"arguments": piece}}
                    if not part:
                        call.update(id=f"{tool_id}{j}", type="function")
                        call["function"]["name"] = "search"
                    chunk({"tool_calls": [call]}, True)
                else:
                    if not part:
                        block(
                            "start",
                            idx,
                            {
                                "type": "tool_use",
                                "id": f"{tool_id}{j}",
                                "name": "search",
                                "input": {},
                            },
                            True,
                        )
                    block(
                        "delta",
                        idx,
                        {"type": "input_json_delta", "partial_json": piece},
                        True,
                    )
                    if part:
                        block("stop", idx)
        if chat:
            chunk({}, finish="tool_calls" if tools else "stop")
            if usage:
                emit("", {"usage": usage, "choices": []})
            events.append("data: [DONE]\n\n")
        else:
            emit(
                "message_delta",
                {
                    "delta": {"stop_reason": "tool_use" if tools else "end_turn"},
                    "usage": {"output_tokens": 2} if usage else {},
                },
            )
            emit("message_stop", {})
        if mode == "eof":
            events.pop()
    return {
        "path": "/v1/chat/completions" if chat else "/v1/messages",
        "request": encode(request),
        "events": events,
        "content": content,
        "stream": stream,
        "delay": delay,
        "first": first,
        "cadence": cadence,
        "fragment": fragment,
        "barrier": barrier,
        "gate": gate,
        "status": 503 if mode == "error" else 200,
    }


def mixed():
    return [
        fixture(d, slot=i, deltas=10 if i in (1, 2) else 0, cadence=2)
        for i, d in enumerate(["openai", "anthropic"] * 2)
    ]
