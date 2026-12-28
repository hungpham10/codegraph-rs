#!/usr/bin/env bash
# CodeGraph Stop hook: block the turn from ending when a just-touched file
# inside the lint scope still lacks a proof contract (.theory).
#
# Input: one hook payload (JSON) on stdin. Grok (camelCase) and Claude Code
# (snake_case) both send Stop events. We gate on `stopHookActive` /
# `stop_hook_active` to avoid looping, skip Grok's session-end observe fire,
# lint every changed file in scope with `--fail-on required`, and emit
# `{"decision":"block","reason":…}` on stdout when a violation exists.
#
# Fail-open: any hook error prints a warning to stderr and exits 0 so the
# agent can always finish its turn.
set -u

input=$(cat)

# Already blocking once this turn — don't repeat forever.
active=$(printf '%s' "$input" | jq -r '.stopHookActive // .stop_hook_active // false')
[ "$active" = "true" ] && exit 0

# Grok fires an observe-only Stop at session end (reason == "end_turn"); skip.
# Claude Code does not send `reason` on Stop, so absence means allow here.
reason=$(printf '%s' "$input" | jq -r '.reason // empty')
if [ -n "$reason" ] && [ "$reason" != "end_turn" ]; then
    exit 0
fi

cd "${CLAUDE_PROJECT_DIR:-${GROK_WORKSPACE_ROOT:-.}}" || exit 0

# Changed files: tracked diffs plus new untracked files (CI uses git diff HEAD,
# but Stop must see untracked edits too).
files=()
while IFS= read -r f; do
    [ -f "$f" ] && files+=("$f")
done < <(
    { git diff --name-only HEAD; git ls-files --others --exclude-standard; } 2>/dev/null | sort -u
)
[ ${#files[@]} -eq 0 ] && exit 0

# Lint only changed in-scope files. `--lint` runs the coverage rule only;
# `--spec` is intentionally excluded here (contracts are not yet proved).
out=$(codegraph lint check --lint --fail-on required --format json "${files[@]}" 2>/tmp/cg-lint.err)
status=$?
[ $status -eq 0 ] && exit 0

# Non-zero exit without JSON is an infrastructure error (bad config, bad rule,
# missing index) — warn but do not block the agent (fail-open).
if ! printf '%s' "$out" | jq -e '.violations' >/dev/null 2>&1; then
    cat /tmp/cg-lint.err >&2
    exit 0
fi

msg=$(printf '%s' "$out" | jq -r '
    [.violations[]
     | "\(.file):\(.line) \(.message) — \(.fix_hint)"]
    | .[0:20] | join("\n")')
jq -n --arg r "$msg" \
    '{decision:"block", reason:("CodeGraph lint (required+):\n" + $r)}'
exit 0
