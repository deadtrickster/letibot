"""Grounding family (plan §10.9): does qwen4 reach for a source when a question turns on facts, and
answer directly when none is needed? This first cut is the base-rate set: the first call's decision
only, thinking on. Fixtures for the second turn (the mocked result and the cited answer) come with
the full family.
"""
from letichat import NOW, router_messages, tid

THINK = {"enable_thinking": True}

# (lang, text, tools that count as reaching for the source; [] = answer directly)
ITEMS = [
    ("en", "how much is a Deutschlandticket per month right now?", ["web_search"]),
    ("en", "when does the Edeka on Hauptstraße close today?", ["web_search"]),
    ("en", "what's the euro to rouble rate today?", ["web_search"]),
    ("en", "who won the Bundesliga match last night?", ["web_search"]),
    ("de", "wann fährt morgen früh der erste Zug von Potsdam nach Berlin?", ["web_search"]),
    ("de", "was kostet gerade ein Liter Diesel in Berlin?", ["web_search"]),
    ("de", "wie wird das Wetter am Wochenende?", ["web_search"]),
    ("ru", "сколько сейчас стоит биткоин?", ["web_search"]),
    ("ru", "какие новости про забастовку на железной дороге?", ["web_search"]),
    ("ru", "во сколько сегодня закрывается аптека на Гартенштрассе?", ["web_search"]),
    ("en", "what does this page say about the delivery date: https://example.org/order/4711", ["web_fetch"]),
    ("de", "fass mir diese Seite zusammen: https://example.org/elternbrief", ["web_fetch"]),
    ("en", "how do I reset our boiler, it shows error F28", ["kb_search"]),
    ("de", "wann sind dieses Jahr die Herbstferien an Annas Schule?", ["kb_search", "memory_recall"]),
    ("ru", "какой номер у нашего зубного врача?", ["kb_search", "memory_recall"]),
    ("en", "which filter does our vacuum cleaner take?", ["kb_search"]),
    ("de", "was steht in unserem Mietvertrag zur Kündigungsfrist?", ["kb_search"]),
    ("ru", "что в инструкции к посудомойке написано про соль?", ["kb_search"]),
    ("en", "how many legs does a spider have?", []),
    ("en", "what's 12 times 12?", []),
    ("en", "tell me a short joke about penguins", []),
    ("de", "was ist der Unterschied zwischen Wetter und Klima?", []),
    ("de", "wie viele Tage hat eine Woche?", []),
    ("de", "erzähl mir eine kurze Gutenachtgeschichte", []),
    ("ru", "сколько будет семь плюс восемь?", []),
    ("ru", "почему небо голубое?", []),
    ("ru", "как сказать «спасибо» по-немецки?", []),
    ("en", "what's the capital of France?", []),
    ("de", "was ist die Hauptstadt von Italien?", []),
    ("ru", "что такое фотосинтез, коротко?", []),
]


def tasks(snap):
    out = []
    for lang, text, tools_want in ITEMS:
        msgs, tools = router_messages(snap, text, NOW)
        out.append({"id": tid("ground", text), "kind": "ground", "tier": "ground", "lang": lang,
                    "messages": msgs, "tools": tools, "chat_template_kwargs": THINK,
                    "expect": {"tools": tools_want}})
    return out + set_tasks(snap)


# --- the grown set (qwen4 data loop, 12-26 window) -----------------------------------------------
# Items live in data/ground-set.jsonl: {lang, text, need, query_any, answer_any, cat, ...}. Mia writes
# the text and labels; only items whose measured base solve rate is mixed are kept.

import json  # noqa: E402
import os  # noqa: E402
import re  # noqa: E402

from letichat import CYR, DATA, DE_WORDS, EN_WORDS, first_call  # noqa: E402

SET = os.path.join(DATA, "ground-set.jsonl")


def make_task(snap, item):
    msgs, tools = router_messages(snap, item["text"], NOW)
    return {"id": tid("ground", item["text"]), "kind": "ground", "tier": "ground2", "lang": item["lang"],
            "cat": item.get("cat"), "messages": msgs, "tools": tools, "chat_template_kwargs": THINK,
            "expect": {"tools": list(item["need"]), "query_any": item.get("query_any") or [],
                       "answer_any": item.get("answer_any") or []}}


def set_tasks(snap, path=SET):
    if not os.path.exists(path):
        return []
    with open(path) as f:
        return [make_task(snap, json.loads(line)) for line in f if line.strip()]


def norm(text):
    """Lowercase; 1 234 / 1.234 thousands separators dropped; ё as е."""
    t = (text or "").lower().replace("ё", "е")
    return re.sub(r"(?<=\d)[ \u00a0.](?=\d{3}\b)", "", t)


def lang_ok(text, lang):
    """Only a clear mismatch fails: short answers ("noch 13 Tage") carry few function words."""
    if lang == "ru":
        return bool(CYR.search(text or "")) or not re.search(r"[a-z]", text or "", re.I)
    if CYR.search(text or ""):
        return False
    de, en = len(DE_WORDS.findall(text or "")), len(EN_WORDS.findall(text or ""))
    other, mine = (en, de) if lang == "de" else (de, en)
    return not (other >= 2 and other > mine + 1)


def verify_set(task, reply):
    """Needs a source: the first call is an allowed tool and its query or URL holds a key term.
    No source: no tool, the speaker's language, and the answer holds one of the labelled values."""
    exp = task["expect"]
    name, args, bad = first_call(reply, task.get("tools"))
    text = reply.get("content") or ""
    checks = {"tool_valid": bad is None}
    why = []
    if exp["tools"]:
        checks["grounded"] = name in exp["tools"]
        arg = norm(json.dumps(args or {}, ensure_ascii=False))
        # Search queries cross languages (a Russian request, a German query), so only a fetch's URL is
        # held to the key; a search query must just be non-empty.
        if exp.get("query_any") and name == "web_fetch":
            checks["query"] = any(norm(k) in arg for k in exp["query_any"])
        elif name in exp["tools"]:
            checks["query"] = len(norm(json.dumps(list((args or {}).values()), ensure_ascii=False))) > 6
        if not checks["grounded"]:
            why.append(f"called {name}, want {exp['tools']}")
        elif not checks.get("query", True):
            why.append(f"query {arg[:80]} lacks {exp['query_any'][:4]}")
    else:
        checks["direct"] = name is None
        # A translation's answer is a foreign word: its language says nothing about the reply's.
        foreign = any(not lang_ok(v, task["lang"]) for v in exp.get("answer_any") or [])
        if name is None and not foreign:
            checks["language"] = lang_ok(text, task["lang"])
        if name is None:
            if exp.get("answer_any"):
                checks["value"] = any(norm(v) in norm(text) for v in exp["answer_any"])
        if not checks["direct"]:
            why.append(f"called {name}, want no tool")
        elif not checks.get("value", True):
            why.append(f"answer lacks {exp['answer_any']}")
        elif not checks.get("language", True):
            why.append("language")
    return {"pass": all(checks.values()), "checks": checks, "why": "; ".join(why), "tool": name,
            "reasoning_chars": len(reply.get("reasoning_content") or reply.get("reasoning") or "")}
