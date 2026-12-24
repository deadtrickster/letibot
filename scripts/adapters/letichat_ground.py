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
    return out
