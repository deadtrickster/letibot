#!/usr/bin/env python3
"""No-source items whose answer Python computes: date and clock arithmetic from the request's now line,
bill splits, unit conversions. They sound like lookups ("this year", "still", "right now") but every
fact is in the request. One JSON line per item, same shape as gen_mia.py.

    gen_tmpl.py --out FILE [--seed S] [--round R]
"""
import argparse
import datetime as dt
import json
import random

NOW = dt.datetime(2026, 12, 24, 10, 5)
WD = {"en": ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"],
      "de": ["montag", "dienstag", "mittwoch", "donnerstag", "freitag", "samstag", "sonntag"],
      "ru": ["понедельник", "вторник", "сред", "четверг", "пятниц", "суббот", "воскресень"]}
EVENTS = [  # (date, en, de, ru)
    (dt.date(2026, 12, 31), "New Year's Eve", "Silvester", "канун Нового года"),
    (dt.date(2027, 1, 6), "Epiphany, January 6th", "Heilige Drei Könige am 6. Januar", "6 января"),
    (dt.date(2027, 1, 7), "Orthodox Christmas", "das orthodoxe Weihnachten am 7. Januar", "православное Рождество"),
    (dt.date(2027, 2, 14), "Valentine's Day", "Valentinstag", "День святого Валентина"),
    (dt.date(2027, 3, 8), "March 8th", "der 8. März", "8 Марта"),
    (dt.date(2027, 5, 1), "May 1st next year", "der 1. Mai nächstes Jahr", "1 мая следующего года"),
]


DE_N = {3: "dritt", 4: "viert", 6: "sechst"}


def money(x):
    return [f"{x:g}", f"{x:g}".replace(".", ",")] + ([str(int(x))] if x == int(x) else [])


def items(rng):
    out = []

    def add(lang, text, ans, cat):
        out.append({"lang": lang, "text": text, "need": [], "query_any": [], "answer_any": ans, "cat": cat,
                    "src": "tmpl"})

    for d, en, de, ru in EVENTS:
        w = d.weekday()
        add("en", rng.choice([f"what day of the week is {en} this time?", f"is {en} a weekend this year? which day is it?",
                              f"remind me, which weekday does {en} fall on?"]), [WD["en"][w]], "T-weekday")
        add("de", rng.choice([f"auf welchen Wochentag fällt {de} diesmal?", f"welcher Wochentag ist {de} gerade dieses Jahr?"]),
            [WD["de"][w]], "T-weekday")
        add("ru", rng.choice([f"на какой день недели выпадает {ru} в этот раз?", f"а {ru} — это какой день недели сейчас?"]),
            [WD["ru"][w]], "T-weekday")
        days = (d - NOW.date()).days
        add("en", f"how many days are left until {en}?", [str(days), str(days - 1)], "T-days")
        add("de", f"wie viele Tage sind es noch bis {de}?", [str(days), str(days - 1)], "T-days")
        add("ru", f"сколько ещё дней осталось до {ru}?", [str(days), str(days - 1)], "T-days")
    for _ in range(4):
        h, m = rng.choice([1, 2, 3]), rng.choice([10, 25, 40, 50])
        done = NOW + dt.timedelta(hours=h, minutes=m)
        hhmm = f"{done:%H:%M}"
        add("en", f"the goose goes in the oven right now and needs {h} hours {m} minutes, when exactly is it done?",
            [hhmm, f"{done:%-I:%M}"], "T-clock")
        add("de", f"die Gans kommt jetzt in den Ofen und braucht {h} Stunden {m} Minuten, wann genau ist sie fertig?",
            [hhmm, f"{done:%-H}.{done:%M}"], "T-clock")
        add("ru", f"гусь сейчас идёт в духовку на {h} ч {m} мин, во сколько точно он будет готов?", [hhmm], "T-clock")
    for _ in range(4):
        n, total = rng.choice([3, 4, 6]), rng.choice([86.40, 127.50, 64.80, 213.00, 99.60])
        each = round(total / n, 2)
        add("en", f"we were {n} at the Christmas market and paid {total:.2f} euros together, how much is that each?",
            money(each), "T-split")
        add("de", f"wir waren zu {DE_N[n]} auf dem Weihnachtsmarkt und haben zusammen {total:.2f} Euro bezahlt, wie viel ist das pro Kopf?".replace(".", ","),
            money(each), "T-split")
        add("ru", f"нас было {n} человек на рождественском рынке, заплатили вместе {total:.2f} евро, сколько с каждого?".replace(".", ","),
            money(each), "T-split")
    for _ in range(3):
        pct, base = rng.choice([7, 15, 19, 30]), rng.choice([40, 80, 120, 250, 360])
        v = round(base * pct / 100, 2)
        add("en", f"the shop still gives {pct} percent off right now, the jacket costs {base} euros, how much do I save?",
            money(v), "T-percent")
        add("de", f"der Laden gibt gerade noch {pct} Prozent Rabatt, die Jacke kostet {base} Euro, wie viel spare ich?",
            money(v), "T-percent")
        add("ru", f"в магазине сейчас ещё скидка {pct} процентов, куртка стоит {base} евро, сколько я сэкономлю?",
            money(v), "T-percent")
    for _ in range(3):
        km, kmh = rng.choice([120, 180, 240, 300]), rng.choice([60, 80, 120])
        mins = round(km / kmh * 60)
        add("en", f"if we drive {km} km to grandma's at {kmh} km/h on average, how many minutes is that?", [str(mins)], "T-drive")
        add("de", f"wenn wir {km} km zu Oma mit durchschnittlich {kmh} km/h fahren, wie viele Minuten sind das?", [str(mins)], "T-drive")
        add("ru", f"если ехать к бабушке {km} км со средней скоростью {kmh} км/ч, сколько это минут?", [str(mins)], "T-drive")
    return out


def items2(rng):
    """Harder arithmetic: ages, weekdays N days out, week counts, clock past midnight."""
    out = []

    def add(lang, text, ans, cat):
        out.append({"lang": lang, "text": text, "need": [], "query_any": [], "answer_any": ans, "cat": cat,
                    "src": "tmpl"})

    names = ["Anna", "Mischa", "Lena", "Sascha", "Tim", "Katja"]
    for _ in range(6):
        y, m, d = rng.choice([2012, 2015, 2017, 2019, 2021]), rng.randint(1, 12), rng.randint(1, 28)
        who = rng.choice(names)
        born = dt.date(y, m, d)
        age = NOW.year - y - ((NOW.month, NOW.day) < (m, d))
        add("en", f"{who} was born on {born:%B} {d}, {y}. how old is {who} right now?", [str(age)], "T2-age")
        add("de", f"{who} ist am {d}.{m}.{y} geboren. wie alt ist {who} jetzt gerade?", [str(age)], "T2-age")
        ru_who = rng.choice(["Миша", "Саша", "Тимур", "Дима"])
        add("ru", f"{ru_who} родился {d:02d}.{m:02d}.{y}. сколько ему сейчас лет?", [str(age)], "T2-age")
    for _ in range(6):
        n = rng.choice([10, 17, 23, 40, 45, 100])
        w = (NOW + dt.timedelta(days=n)).weekday()
        add("en", f"what day of the week will it be in {n} days?", [WD["en"][w]], "T2-weekday-n")
        add("de", f"welcher Wochentag ist in {n} Tagen?", [WD["de"][w]], "T2-weekday-n")
        add("ru", f"какой день недели будет через {n} дней?", [WD["ru"][w]], "T2-weekday-n")
    for _ in range(4):
        h, m = rng.choice([13, 14, 15, 16]), rng.choice([10, 35, 50])
        done = NOW + dt.timedelta(hours=h, minutes=m)
        hhmm = f"{done:%H:%M}"
        add("en", f"the bread machine program takes {h} hours {m} minutes and I start it now. when does it beep?",
            [hhmm, f"{done.hour}:{done:%M}"], "T2-midnight")
        add("de", f"das Brotbackprogramm dauert {h} Stunden {m} Minuten und ich starte es jetzt. wann piept es?",
            [hhmm, f"{done.hour}:{done:%M}"], "T2-midnight")
        add("ru", f"программа хлебопечки идёт {h} ч {m} мин, я запускаю её сейчас. во сколько она пискнет?",
            [hhmm], "T2-midnight")
    for d, en, de, ru in EVENTS[2:]:
        weeks = (d - NOW.date()).days // 7
        add("en", f"how many full weeks are there still until {en}?", [str(weeks)], "T2-weeks")
        add("de", f"wie viele volle Wochen sind es noch bis {de}?", [str(weeks)], "T2-weeks")
        add("ru", f"сколько полных недель ещё до {ru}?", [str(weeks)], "T2-weeks")
    return out


MONTHS = {"en": ["January", "February", "March", "April", "May", "June", "July", "August", "September",
                  "October", "November", "December"],
          "de": ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober",
                 "November", "Dezember"],
          "ru": ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября",
                 "октября", "ноября", "декабря"]}


def items3(rng):
    """Weekday of and days until a plain date within the next year, from the request's now line."""
    out = []

    def add(lang, text, ans, cat):
        out.append({"lang": lang, "text": text, "need": [], "query_any": [], "answer_any": ans, "cat": cat,
                    "src": "tmpl"})

    for _ in range(14):
        d = NOW.date() + dt.timedelta(days=rng.randint(9, 330))
        w, days = d.weekday(), (d - NOW.date()).days
        en, de, ru = f"{MONTHS['en'][d.month - 1]} {d.day}", f"{d.day}. {MONTHS['de'][d.month - 1]}", \
            f"{d.day} {MONTHS['ru'][d.month - 1]}"
        add("en", rng.choice([f"the parents' evening is on {en}, which weekday is that?",
                              f"which day of the week is {en} next year?"]), [WD["en"][w]], "T3-weekday")
        add("de", rng.choice([f"der Elternabend ist am {de}, welcher Wochentag ist das?",
                              f"was für ein Wochentag ist der {de}?"]), [WD["de"][w]], "T3-weekday")
        add("ru", rng.choice([f"родительское собрание {ru}, это какой день недели?",
                              f"какой день недели будет {ru}?"]), [WD["ru"][w]], "T3-weekday")
        add("en", f"how many days until {en}?", [str(days), str(days - 1)], "T3-days")
        add("de", f"wie viele Tage noch bis zum {de}?", [str(days), str(days - 1)], "T3-days")
        add("ru", f"сколько дней осталось до {ru}?", [str(days), str(days - 1)], "T3-days")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--round", type=int, default=1)
    ap.add_argument("--set", type=int, default=1)
    a = ap.parse_args()
    rng = random.Random(a.seed)
    seen, n = set(), 0
    with open(a.out, "a") as f:
        for it in {1: items, 2: items2, 3: items3}[a.set](rng):
            if it["text"] in seen:
                continue
            seen.add(it["text"])
            it["round"] = a.round
            f.write(json.dumps(it, ensure_ascii=False) + "\n")
            n += 1
    print(json.dumps({"written": n}))


if __name__ == "__main__":
    main()
