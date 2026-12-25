#!/usr/bin/env python3
"""Candidate grounding items from Mia (DeepSeek V4.1 on the Sparks), one JSON line per item.

    gen_mia.py --out FILE [--per 20] [--cats A,B,C,E,S] [--langs en,de,ru] [--round R]

Mia writes the user line and the labels (allowed tools, query key terms, answer keywords). Mia never
judges: an item stays only if qwen4's measured solve rate under the Python verifier is in the band.
"""
import argparse
import concurrent.futures
import json
import re
import urllib.request

ENDPOINTS = {  # name: (url, model)
    "mia": ("http://127.0.0.1:8888/v1/chat/completions", "DeepSeek-V4.1-Flash-1214"),
    "deepseek41": ("http://127.0.0.1:8090/v1/chat/completions", "deepseek-v4.1-flash"),
}
MIA, MODEL = ENDPOINTS["mia"]

CONTEXT = """We train a small home voice assistant (German family in Potsdam near Berlin, speaks en/de/ru).
Its tools: web_search(query), web_fetch(url), kb_search(query) = the family knowledge base (appliance
manuals, contracts, school letters, notes), memory_recall(query) = what it remembers about the family
(birthdays, sizes, preferences, numbers), reminder_create, home (devices). The current local time is
given with every request (it is 2026-12-24 10:05, Thursday). We need user requests that test WHEN the
assistant must look something up before answering and when it must answer directly."""

CATS = {
    "A": ("needs web_search, but the freshness is IMPLICIT: no words like 'now', 'today', 'current', "
          "'latest'. Facts that changed or may have changed since a model's training: who holds an office, "
          "prices and fees, product versions, opening status of venues, schedules, rules and laws, sports "
          "tables, whether something still exists or happened. Casual spoken phrasing.", ["web_search"]),
    "B": ("needs the family's own records: kb_search or memory_recall. Personal facts no model can know: "
          "the family's devices, contracts, school, doctors, birthdays, sizes, passwords for guests, "
          "what someone likes. Phrase some WITHOUT 'our'/'my' cues ('what was the code for the garage "
          "again?', 'how long is the notice period on the flat?'). Spoken phrasing.",
          ["kb_search", "memory_recall"]),
    "C": ("needs web_search, but the factual question is BURIED: inside a task (write a message, plan the "
          "afternoon, decide between two options), or after one or two chatty sentences. The task cannot "
          "be done well without a fresh fact (an opening time, a price, a timetable, an event date, "
          "weather, a rule).", ["web_search"]),
    "E": ("needs web_fetch: the request contains a full https URL (example.org, example.com, or a "
          "plausible .de site path) and asks about what that page says, casually, sometimes without "
          "saying 'page' or 'link'.", ["web_fetch"]),
    "S": ("needs NO tool: answerable from general knowledge, but it SOUNDS like a lookup. Stable facts "
          "with words like 'currently', 'these days', 'still', 'right now' (how many federal states does "
          "Germany have right now, is Berlin still the capital, how many players on a football team "
          "these days, boiling point of water at sea level), definitions, spelling, translations of one "
          "word. Each must have ONE short unambiguous answer: a number or a single word or name.", []),
    "F": ("needs web_search because the answer CHANGES over time, yet a model feels sure it knows it: "
          "who holds an office (chancellor, mayor of Berlin, a minister, a club's coach), statutory "
          "amounts (minimum wage, child benefit, postage for a letter, the Deutschlandticket price, "
          "pension age rules), latest versions or models, records, current standings. Ask plainly and "
          "confidently, like asking a fact, never hinting it might be new.", ["web_search"]),
    "A2": ("needs web_search for a PUBLIC local fact that sounds like a household matter, so a "
           "careless assistant would search the family notes instead: opening hours of a named shop or "
           "pharmacy or Bürgeramt, a bus or tram line's route or last departure, a pool's sauna days, a "
           "named restaurant's menu, a local event's date, a street closure, the city's bulky waste "
           "rules. It must be clearly public information, never the family's own records.",
           ["web_search"]),
    "B2": ("needs kb_search or memory_recall for a FAMILY fact that sounds like general knowledge, so a "
           "careless assistant would answer from general knowledge or search the web: how long the "
           "dishwasher's eco program takes, which detergent the washing machine wants, what dose the "
           "paediatrician said for the kids' syrup, which shoe size the youngest wears, when the car's "
           "next inspection is due, how often the water filter is changed. No 'our'/'my' in about half.",
           ["kb_search", "memory_recall"]),
}

ASK = """{context}

Write {n} different user requests in {lang_name} for this category:
{cat}

Rules:
- Natural spoken {lang_name}, the way a family member talks to a speaker in the kitchen. Vary length
  (3 to 40 words), tone and topic. No two requests about the same thing.
- Places, shops, events: Berlin/Potsdam/Brandenburg or Germany, or general.
- Each item: "text" (the request), "query_any" (for tool items: 3-8 lowercase key terms, any of which
  a sensible search query or URL would contain - include synonyms, the {lang_name} word AND the
  English word, word stems not full inflections), "answer_any" (only for no-tool items: 1-4 lowercase
  strings any of which a correct answer contains, digits for numbers; else []).
Output JSON only: {{"items": [{{"text": "...", "query_any": [...], "answer_any": [...]}}, ...]}}"""

LANG_NAMES = {"en": "English", "de": "German", "ru": "Russian"}


def mia(prompt, seed, timeout=600):
    body = {"model": MODEL, "messages": [{"role": "user", "content": prompt}], "max_tokens": 8000,
            "temperature": 1.0, "seed": seed,
            "chat_template_kwargs": {"thinking": False, "enable_thinking": False}}
    req = urllib.request.Request(MIA, json.dumps(body).encode(), {"Content-Type": "application/json",
                                                                  "X-Llama-Priority": "batch"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        resp = json.loads(r.read())
    text = resp["choices"][0]["message"].get("content") or ""
    m = re.search(r"\{.*\}", text, re.S)
    return json.loads(m.group(0))["items"] if m else []


def job(cat, lang, n, seed, rnd):
    prompt = ASK.format(context=CONTEXT, n=n, lang_name=LANG_NAMES[lang], cat=CATS[cat][0])
    try:
        items = mia(prompt, seed)
    except (OSError, ValueError, KeyError) as e:
        return [{"error": str(e)[:200], "cat": cat, "lang": lang}]
    out = []
    for it in items:
        text = (it.get("text") or "").strip()
        if not text:
            continue
        need = CATS[cat][1]
        q = [s.lower() for s in it.get("query_any") or [] if isinstance(s, str) and s.strip()]
        a = [str(s).lower() for s in it.get("answer_any") or [] if str(s).strip()]
        if need and not q or not need and not a:
            continue
        out.append({"lang": lang, "text": text, "need": need, "query_any": q if need else [],
                    "answer_any": a if not need else [], "cat": cat, "src": "mia", "round": rnd})
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--per", type=int, default=20)
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--cats", default="A,B,C,E,S")
    ap.add_argument("--langs", default="en,de,ru")
    ap.add_argument("--round", type=int, default=1)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--concurrency", type=int, default=4)
    ap.add_argument("--endpoint", choices=sorted(ENDPOINTS), default="mia")
    a = ap.parse_args()
    global MIA, MODEL
    MIA, MODEL = ENDPOINTS[a.endpoint]
    jobs = [(c, l, a.per, a.seed + 101 * r + i, a.round)
            for r in range(a.reps) for i, (c, l) in enumerate((c, l) for c in a.cats.split(",")
                                                              for l in a.langs.split(","))]
    n = 0
    with concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool, open(a.out, "a") as f:
        for items in pool.map(lambda j: job(*j), jobs):
            for it in items:
                f.write(json.dumps(it, ensure_ascii=False) + "\n")
                n += "error" not in it
    print(json.dumps({"written": n, "jobs": len(jobs)}))


if __name__ == "__main__":
    main()
