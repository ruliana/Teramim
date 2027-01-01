#!/bin/sh
# Installs teramim-vscode.vsix in a new VS Code profile and runs editor.js
# in it.  CODE names the program (default `code`), TERA_REPL and TERA
# Teramim's; without a display, run it under xvfb-run.
set -e
here=$(cd "$(dirname "$0")" && pwd)
CODE=${CODE:-code}
TERA_REPL=${TERA_REPL:-$here/../../../tools/tera-repl}
work=$(mktemp -d)
# (Processes of VS Code write there for a moment after it has ended.)
trap 'for i in 1 2 3 4 5 6 7 8; do rm -rf "$work" 2>/dev/null && break; sleep 1; done' EXIT
mkdir -p "$work/project/shop" "$work/user/User" "$work/run"
chmod 700 "$work/run"
printf '{ "teramim.command": "%s", "security.workspace.trust.enabled": false }\n' "$TERA_REPL" >"$work/user/User/settings.json"
printf '(define-module (shop cart) #:export (total))\n\n(define (tax n)\n  "The tax of N."\n  (/ n 10))\n\n(define (total n)\n  (+ n (tax n)))\n' >"$work/project/shop/cart.scm"
set -- --no-sandbox --user-data-dir "$work/user" --extensions-dir "$work/extensions"
"$CODE" "$@" --install-extension "$here/../teramim-vscode.vsix"
TERA_TEST_RESULT=$work/result XDG_RUNTIME_DIR=$work/run "$CODE" "$@" --disable-gpu --disable-updates --skip-welcome --skip-release-notes \
  --extensionDevelopmentPath="$here" --extensionTestsPath="$here/editor.js" --wait "$work/project"
cat "$work/result"
[ "$(cat "$work/result")" = passed ]
