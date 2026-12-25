#!/usr/bin/env python3
"""Clean candidate items before measuring: drop duplicates (of each other and of earlier rounds),
check shapes, and make the query check about relevance, not Mia's wording.

    prep.py --out FILE IN... [--seen FILE...]

web_fetch items: the URL in the text is the key (any 20-char piece of it). Search items: Mia's key
terms plus the request's own long words (6+ letters, stem of 6), so a query about the request passes
and one about something else fails.
"""
import argparse
import json
import re

URL = re.compile(r"https?://\S+")
# A web_search label on a request about the family's own people or places is ambiguous: the family
# notes may well hold it. Such items are dropped, not relabelled.
FAMILY = re.compile(r"\b(our|my|unser\w*|mein\w*|наш\w*|мо[йяеи]\w*)\b", re.I)


def key(text):
    return re.sub(r"\W+", " ", text.lower()).strip()


def stems(text):
    return sorted({w[:6] for w in re.findall(r"[^\W\d_]{6,}", text.lower())})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--seen", action="append", default=[])
    ap.add_argument("inputs", nargs="+")
    a = ap.parse_args()
    seen = set()
    for p in a.seen:
        with open(p) as f:
            seen |= {key(json.loads(line)["text"]) for line in f if line.strip()}
    kept, dropped = [], {}
    for p in a.inputs:
        with open(p) as f:
            for line in f:
                it = json.loads(line)
                if "error" in it:
                    dropped["error"] = dropped.get("error", 0) + 1
                    continue
                k = key(it["text"])
                why = None
                if k in seen:
                    why = "duplicate"
                elif it["lang"] == "ru" and not re.search(r"[а-яё]", it["text"], re.I):
                    why = "not russian"
                elif it["need"] == ["web_search"] and FAMILY.search(it["text"]):
                    why = "family cue on a web item"
                elif "web_fetch" in it["need"]:
                    m = URL.search(it["text"])
                    if not m:
                        why = "fetch item without url"
                    else:
                        u = m.group(0).rstrip(".,!?)»\"'").lower()
                        it["query_any"] = [u[-20:], u.split("://", 1)[1][:20]]
                elif it["need"]:
                    it["query_any"] = sorted(set(it["query_any"]) | set(stems(it["text"])))
                if why:
                    dropped[why] = dropped.get(why, 0) + 1
                    continue
                seen.add(k)
                kept.append(it)
    with open(a.out, "w") as f:
        for it in kept:
            f.write(json.dumps(it, ensure_ascii=False) + "\n")
    print(json.dumps({"kept": len(kept), "dropped": dropped}))


if __name__ == "__main__":
    main()
