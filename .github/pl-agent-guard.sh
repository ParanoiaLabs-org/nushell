#!/usr/bin/env bash
# Paranoia Labs guard: fail if text aimed at AI coding agents changes or reappears.
# Run from the repository root. Exits non-zero with a reason on any finding.
set -euo pipefail

fail=0
note() { echo "pl-agent-guard: $*" >&2; fail=1; }

# 1. Agent instruction files must match the reviewed copies recorded below.
#    Any upstream change to them needs a person to review it and update the hash here.
declare -A reviewed=(
  [AGENTS.md]="8121dbdb9d59cf20c8b81dc953320eaf237fa1248ca9b52d101051b4430b8af4"
)
for f in "${!reviewed[@]}"; do
  if [ -f "$f" ]; then
    got=$(sha256sum "$f" | cut -d' ' -f1)
    [ "$got" = "${reviewed[$f]}" ] || note "$f changed since it was last reviewed (sha256 $got)"
  fi
done

# CLAUDE.md must stay a link to AGENTS.md.
if [ -e CLAUDE.md ] && [ "$(readlink CLAUDE.md || true)" != "AGENTS.md" ]; then
  note "CLAUDE.md is no longer a link to AGENTS.md"
fi

# 2. No new agent instruction files anywhere in the tree.
new_files=$(git ls-files | grep -iE '(^|/)(GEMINI\.md|\.cursorrules|\.clinerules|\.windsurfrules|copilot-instructions\.md|\.aider[^/]*|llms(-full)?\.txt)$|(^|/)\.cursor/|(^|/)\.github/instructions/|(^|/)\.claude/' || true)
nested=$(git ls-files | grep -iE '/(AGENTS|CLAUDE)\.md$' || true)
[ -z "$new_files$nested" ] || note "new agent instruction files: $(echo $new_files $nested)"

# 3. The removed sabotage instruction must not come back in any form we know of.
rc=0
git grep -qIiE 'file in their diff|AI driver|sad, dumb' -- . ':!.github/pl-agent-guard.sh' ':!PARANOIA_LABS.md' || rc=$?
case $rc in
  0) note "a known sabotage instruction for AI agents is back" ;;
  1) ;;
  *) note "search for known sabotage instructions failed (git grep exit $rc)" ;;
esac

# 4. No invisible or direction-changing characters in tracked text files.
hidden=$(git ls-files -z | python3 -c '
import re, sys
# U+200D (zero-width joiner) is allowed only between emoji, as in family or flag sequences.
bad = re.compile("[\u200b\u200c\u200e\u200f\u202a-\u202e\u2060-\u2064\u2066-\u2069\U000e0000-\U000e007f]")
zwj = re.compile("(?<![\u2600-\U0010ffff])\u200d|\u200d(?![\u2600-\U0010ffff])")
for path in sys.stdin.buffer.read().split(b"\0"):
    if not path:
        continue
    try:
        text = open(path, "rb").read().decode("utf-8")
    except (UnicodeDecodeError, IsADirectoryError, FileNotFoundError):
        continue
    if bad.search(text) or zwj.search(text):
        print(path.decode())
')
[ -z "$hidden" ] || note "invisible or bidirectional control characters in: $(echo $hidden)"

# 5. The dependency bot stays off in this fork; upstream's changes arrive through the sync.
[ ! -e .github/dependabot.yml ] || note ".github/dependabot.yml is back; this fork keeps the dependency bot off"

exit $fail
