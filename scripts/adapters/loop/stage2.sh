#!/bin/bash
# stage2.sh ITEMS OUT UNTIL: screen every item at 4 samples, then top up the mixed ones to 8.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
items=${1:?items} out=${2:?out} until=${3:?HH:MM}
url=${URL:-http://lab1x3.fritz.box:8080}
python3 "$here/measure.py" --items "$items" --out "$out" --url "$url" --until "$until" --n 4
python3 "$here/measure.py" --items "$items" --out "$out" --url "$url" --until "$until" --n 8 --mixed-at 4
