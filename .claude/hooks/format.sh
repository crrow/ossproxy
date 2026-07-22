#!/usr/bin/env bash
# PostToolUse(Write|Edit|MultiEdit): auto-format the file just touched.
# Silent, per-file, never blocks — exit 0 no matter what.
f=$(jq -r '.tool_input.file_path // .tool_response.filePath // empty' 2>/dev/null)
[ -n "$f" ] && [ -f "$f" ] || exit 0
case "$f" in
    *.rs)  rustfmt --edition 2024 "$f" 2>/dev/null ;;
    *.zig) zig fmt "$f" 2>/dev/null ;;
esac
exit 0
