---
name: send-to-letibot
description: Get a web page your fetch cannot read (Cloudflare or another bot check, a login wall) from the operator's own browser - one card asking for it, then the page arrives as a dm with the text attached.
when_to_use: web_fetch or WebFetch answers a bot check instead of the page ("Just a moment...", "Attention Required", "Verify you are human", a 403 or 503 with a challenge body), the page needs the operator's login, or the operator says "I'll send it to you".
---

# Send to letibot

The operator has a browser extension, "Send to letibot". On a page he opened himself, one click
sends that page to a seat as a room dm: the readable text as `page.txt`, the selection alone as
`selection.txt` when he chose that, and the raw HTML as `page.html.txt` when he ticked HTML.
Nothing to install on your side; you ask, then wait.

## Ask with one card

A board row that waits on the operator. The question names the full URL, exactly as you would
fetch it: the extension finds your row by that URL and puts your seat in its "To" box.

    todo_write {"todos": [<your other rows>,
      {"content": "Read <what> from the operator's browser", "status": "in_progress",
       "needs": [{"kind": "operator",
                  "question": "Open https://example.org/docs/install and press Send to letibot",
                  "options": ["Sent", "Cannot open it"]}]}]}

`todo_write` is the whole list every time, so keep your other rows in it. One URL per row. Say
in the row what you will do with the page; do not ask for a password, a cookie or a token.

## Wait for the dm

It comes from `operator` to you, through the room waiter or the channel like any dm:

    Page from the operator's browser: <title>
    <url>
    page.txt: 18234 chars, readability
    [attachment page.txt: /path/on/this/box/page.txt]

Read the attachment path. `page.txt` starts with `URL:`, `Title:`, `Captured:` and `Extractor:`
lines, then the text as markdown. `Extractor: body` means the article finder gave up and the file
is the whole page's text. A line `Warning: the page still looked like a bot check` means he sent
the wall, not the page: ask again in the dm.

Check that `URL:` is the page you asked for, then mark the row `completed`. That clears the card.
If he answers "Cannot open it" on the card, the row is his answer: drop the page or find another
source.

## What it is not

Not a way around a paywall or a site's terms: the page is one he can read himself. Not a fetch
loop either: one card per page you need, never one per retry.
