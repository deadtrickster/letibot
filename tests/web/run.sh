#!/usr/bin/env bash
# The web look's browser checks, in the pinned Playwright container.
#
# Nothing node or npm runs on this host: the browser, its fonts and its node_modules come from the
# image, so a picture taken here and a picture taken on another box are the same picture. The image
# tag and the package version are ONE number, read from package.json, so the browser cannot drift
# from the assertions.
#
#   tests/web/run.sh                          the whole matrix
#   tests/web/run.sh -- --update-snapshots    take new reference pictures (staging only, on lab1x1)
#   tests/web/run.sh -- --project=phone-dark  one look
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "${here}/../.." && pwd)
version=$(sed -n 's/.*"@playwright\/test": "\(.*\)".*/\1/p' "${here}/package.json")
if [ -z "${version}" ]; then
	echo "run.sh: no @playwright/test version in package.json" >&2
	exit 2
fi
if ! command -v docker >/dev/null 2>&1; then
	echo "run.sh: docker is not on PATH. These tests run in the container, never on a bare host." >&2
	exit 2
fi

work=$(mktemp -d)
server=''
cleanup() {
	if [ -n "${server}" ]; then
		kill "${server}" 2>/dev/null || true
	fi
	rm -rf "${work}"
}
trap cleanup EXIT

in_container() {
	docker run --rm --init --network host --ipc host -u "$(id -u):$(id -g)" \
		-e HOME=/tmp -e npm_config_cache=/tmp/npm-cache \
		-v "${root}:/repo:ro" -v "${here}:/tests" -v "${work}:/work" -w /tests \
		"mcr.microsoft.com/playwright:v${version}-noble" "$@"
}

# Installed once, inside the container, into the tests folder - which is why node_modules is
# ignored by git: it belongs to the image's node, not to this machine's.
if [ ! -d "${here}/node_modules" ]; then
	in_container npm ci --no-audit --no-fund
fi

port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
in_container node /tests/serve.mjs --dir /repo/ui --port "${port}" >"${work}/serve.log" 2>&1 &
server=$!

ready=''
for _ in $(seq 50); do
	if curl -sf "http://127.0.0.1:${port}/" >/dev/null 2>&1; then
		ready=1
		break
	fi
	sleep 0.2
done
if [ -z "${ready}" ]; then
	echo "run.sh: the page server never answered on ${port}; its log says:" >&2
	cat "${work}/serve.log" >&2
	exit 1
fi

in_container env URL="http://127.0.0.1:${port}" npx playwright test "$@"
