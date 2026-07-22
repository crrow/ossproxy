#!/usr/bin/env bash
# Stop: advisory format check at turn end. Non-blocking — reports, never fails.
# format.sh keeps agent-edited files clean; this catches externally-edited files
# and nudges toward clippy/tests before a commit.
cd "${CLAUDE_PROJECT_DIR:-.}" 2>/dev/null || exit 0
unfmt=""
command -v cargo >/dev/null 2>&1 && ! cargo fmt --check >/dev/null 2>&1 && unfmt="rust "
[ -d zig/src ] && command -v zig >/dev/null 2>&1 && ! (cd zig && zig fmt --check src >/dev/null 2>&1) && unfmt="${unfmt}zig"
[ -z "$unfmt" ] && exit 0
printf '{"systemMessage":"unformatted: %s- run: cargo fmt then (cd zig; zig fmt src). Also run cargo clippy + tests before committing."}\n' "$unfmt"
exit 0
