# The prompt head

What a session sends before its first message: the system sections, every built-in tool schema and
the late tier. The head is one fixed text per letibot version (`head_stable.rs` pins it), so every
session pays for all of it, and no fold makes it smaller.

Rendered with Qwen3.8's vocabulary the head is 28330 tokens, 30453 with the late tier.

    letibot prompt-head --vocab MODEL.gguf [--dir PROJECT] [--subagent]

prints the Qwen and byte columns. The vocabulary needs a build with `local`; without `--vocab`
the counts are four bytes a token. `--json` prints each part's text, which is how the DeepSeek column was
counted with that model's `tokenizer.json`. The late tier is the project's: this one is letibot's
own checkout, with no notes. `AGENTS.md` is there as an index because its text is over the budget.

A child's first turn, and a switch to another model, is refused when the window is smaller than the
head, its late tier and `[sessions] min_work_tokens` together
([leticode.toml](config/leticode.toml.md)). A session going back to its own door is not.

| part | Qwen3.8 | DeepSeek V4.1 | bytes |
|---|---:|---:|---:|
| **system** (8) | **601** | **605** | **2631** |
| tree | 164 | 165 | 736 |
| notes | 121 | 121 | 546 |
| find_and_read | 118 | 120 | 475 |
| working | 102 | 102 | 435 |
| edit_files | 52 | 52 | 205 |
| language | 18 | 18 | 93 |
| identity | 15 | 15 | 86 |
| tone | 11 | 12 | 55 |
| **tools** (66) | **27416** | **27944** | **105510** |
| todo_write | 1982 | 2012 | 7122 |
| task | 1203 | 1237 | 4720 |
| room | 1109 | 1134 | 3539 |
| monitor | 1108 | 1128 | 4083 |
| bash | 991 | 1012 | 3911 |
| task_start | 965 | 980 | 3638 |
| screen | 720 | 726 | 2388 |
| scenario | 690 | 726 | 2486 |
| flowy | 609 | 621 | 2229 |
| config | 567 | 593 | 2195 |
| plugin | 560 | 582 | 2147 |
| review_verdict | 545 | 554 | 2226 |
| room_watch | 519 | 529 | 1848 |
| decisions | 516 | 522 | 2023 |
| queue | 512 | 532 | 2045 |
| host_changelog | 511 | 518 | 1879 |
| notes | 507 | 517 | 2003 |
| ask_user_question | 505 | 506 | 2002 |
| host_config | 504 | 519 | 2021 |
| transcript | 504 | 510 | 2035 |
| read | 491 | 494 | 1866 |
| edit | 488 | 497 | 2015 |
| fanout | 483 | 500 | 1912 |
| job_list | 479 | 486 | 2109 |
| digest | 473 | 477 | 1934 |
| task_model | 461 | 463 | 1799 |
| web_search | 454 | 474 | 1773 |
| github | 446 | 460 | 1660 |
| grep | 434 | 445 | 1707 |
| hosts | 416 | 425 | 1648 |
| todo | 408 | 411 | 1547 |
| pkill | 348 | 351 | 1346 |
| task_result | 329 | 332 | 1346 |
| ps | 314 | 318 | 1166 |
| plugin_hooks | 312 | 324 | 1228 |
| task_message | 301 | 304 | 1200 |
| job_extend | 290 | 294 | 1137 |
| outline | 286 | 297 | 1114 |
| job_wait | 278 | 282 | 1167 |
| job_kill | 267 | 267 | 1058 |
| web_fetch | 262 | 265 | 1066 |
| harness | 239 | 244 | 938 |
| skill | 234 | 237 | 909 |
| say | 230 | 232 | 933 |
| goal | 226 | 226 | 865 |
| write_plan | 224 | 228 | 902 |
| glob | 214 | 220 | 864 |
| nag_pause_self | 212 | 214 | 733 |
| job_output | 209 | 211 | 845 |
| write | 208 | 209 | 901 |
| exit_plan_mode | 197 | 198 | 796 |
| merge_gate | 172 | 174 | 741 |
| host | 162 | 164 | 635 |
| reseat_self | 156 | 158 | 656 |
| read_blob | 152 | 154 | 594 |
| task_resume | 151 | 153 | 616 |
| enter_plan_mode | 148 | 150 | 637 |
| ask_code | 146 | 147 | 619 |
| job_resume | 140 | 145 | 545 |
| ask_corpus | 140 | 143 | 601 |
| lsp | 137 | 137 | 554 |
| recall | 130 | 130 | 504 |
| mcp_call | 124 | 125 | 468 |
| todo_read | 117 | 118 | 462 |
| mcp_search | 101 | 102 | 424 |
| compact_self | 100 | 101 | 430 |
| **late** (9) | **2102** | **2034** | **7754** |
| tool notes | 721 | 729 | 2534 |
| AGENTS.md | 401 | 344 | 1197 |
| standing envelope | 298 | 303 | 1361 |
| proposals | 205 | 203 | 784 |
| view | 188 | 192 | 846 |
| seat working rules | 107 | 104 | 458 |
| scratch | 91 | 80 | 324 |
| skills index | 57 | 57 | 188 |
| workspace | 34 | 22 | 62 |
