#!/bin/sh
# Flags the mechanical cases of AGENTS.md rules in a diff, before review (#1053).
#
#   scripts/lint-agents.sh [head]     head defaults to HEAD; the base is $AGENTS_LINT_BASE
#                                     (default origin/main). Only lines the diff adds are judged.
#
# Rules (each silenced by a `// lint-allow(<rule>): <reason>` comment on the line or directly
# above it; a marker without a reason does not count):
#   wire   a new field of an event struct without `#[serde(default, skip_serializing_if =
#          "Option::is_none")]` and an Option type; of another Deserialize struct without a
#          serde default; of a `deny_unknown_fields` config struct with no mention of the
#          key in the docs/PROTOCOL.md lines the diff adds (the rollout note).
#   event  a new `Known` variant whose type name has no row in docs/PROTOCOL.md.
#   proof  a new `libc::kill`, `remove_dir_all` or `git worktree remove` call site outside
#          the modules that own the proofs (#902), test code excepted.
# Takes the head sha as its one argument, as a merge gate does. POSIX sh and awk only.
set -eu
head=${1:-HEAD}
base=${AGENTS_LINT_BASE:-origin/main}
mb=$(git merge-base "$base" "$head")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir "$tmp/added"

git diff -M -U0 --no-color "$mb" "$head" -- src docs/PROTOCOL.md >"$tmp/diff"
# Per file: the numbers of its added lines, in $tmp/added/<path, / as %>.
awk -v dir="$tmp/added" '
  /^\+\+\+ b\// { f = substr($0, 7); gsub("/", "%", f); out = dir "/" f; next }
  /^\+\+\+ / { out = ""; next }
  /^@@/ && out != "" {
    match($0, /\+[0-9]+(,[0-9]+)?/)
    split(substr($0, RSTART + 1, RLENGTH - 1), p, ",")
    n = (p[2] == "" ? 1 : p[2])
    for (i = 0; i < n; i++) print p[1] + i >> out
  }' "$tmp/diff"
git diff -U0 --no-color "$mb" "$head" -- docs/PROTOCOL.md | sed -n 's/^+\([^+].*\)$/\1/p' >"$tmp/proto_added"
git show "$head:docs/PROTOCOL.md" >"$tmp/proto" 2>/dev/null || : >"$tmp/proto"

: >"$tmp/findings"
for a in "$tmp"/added/*.rs; do
  [ -f "$a" ] || continue
  f=$(basename "$a" | tr % /)
  git show "$head:$f" | awk -v F="$f" -v ADDED="$a" -v PROTOADD="$tmp/proto_added" -v PROTO="$tmp/proto" '
    BEGIN {
      while ((getline l < ADDED) > 0) A[l] = 1
      while ((getline l < PROTOADD) > 0) pa = pa "\n" l
      while ((getline l < PROTO) > 0) proto = proto "\n" l
      event = (F ~ /(^|\/)event[^\/]*\.rs$/)
      owner = (F ~ /^src\/(retire|sweep|scan|kill|worktree|tmpdir|cache|heavy|dev)(\.rs|\/)|^src\/(cli\/kill|host\/retire|host\/disk)\.rs$/)
    }
    function allowed(rule) { return (attrs line_) ~ ("lint-allow\\(" rule "\\): [^ ]") }
    function bad(msg) { print F ":" NR ": " msg }
    {
      line_ = $0
      if (line_ ~ /^#\[cfg\(test\)\]/) intest = 1
      isattr = (line_ ~ /^[ \t]*#\[/ || line_ ~ /^[ \t]*\/\//)
      if (line_ ~ /^[ \t]*(pub(\([a-z]+\))? )?struct [A-Za-z0-9_]+[^;]*\{[ \t]*$/) {
        sattrs = attrs; sadded = (NR in A); instruct = 1; attrs = ""; next
      }
      if (line_ ~ /^pub enum Known /) inknown = 1
      else if (line_ ~ /^\}/) { instruct = 0; inknown = 0 }
      if (!intest && (NR in A)) {
        if (instruct && !sadded && line_ ~ /^[ \t]+pub(\([a-z]+\))? [a-z_0-9]+: / && sattrs ~ /Deserialize/ && !allowed("wire")) {
          name = line_; sub(/^[ \t]+pub(\([a-z]+\))? /, "", name); ty = name; sub(/:.*/, "", name); sub(/^[a-z_0-9]+: /, "", ty)
          if (event) {
            if (attrs !~ /default/ || attrs !~ /skip_serializing_if = "Option::is_none"/ || ty !~ /^Option</)
              bad("wire: new event field `" name "` must be Option with #[serde(default, skip_serializing_if = \"Option::is_none\")] (two PRs: readers first)")
          } else if (sattrs ~ /deny_unknown_fields/) {
            if (index(pa, name) == 0)
              bad("wire: new key `" name "` of a deny_unknown_fields struct has no rollout note in docs/PROTOCOL.md")
          } else if (attrs !~ /default/ && sattrs !~ /serde\(default/)
            bad("wire: new field `" name "` of a Deserialize struct needs #[serde(default)]")
        }
        if (inknown && line_ ~ /^[ \t]+[A-Z][A-Za-z0-9]*\(/ && !allowed("event")) {
          if (match(attrs, /rename = "[^"]+"/)) {
            t = substr(attrs, RSTART + 10, RLENGTH - 11)
            if (index(proto, "`" t "`") == 0) bad("event: `" t "` has no row in docs/PROTOCOL.md")
          }
        }
        if (!owner && !isattr && line_ ~ /libc::kill(pg)?\(|remove_dir_all|"worktree"[^)]*"remove"|worktree remove/ && !allowed("proof"))
          bad("proof: a new signal/delete call site outside the modules that own the proofs (#902)")
      }
      if (isattr) attrs = attrs "\n" line_; else attrs = ""
    }' >>"$tmp/findings"
done

if [ -s "$tmp/findings" ]; then
  cat "$tmp/findings"
  echo "lint-agents: AGENTS.md rules tripped; fix them, or add '// lint-allow(<rule>): <reason>' on or above the line." >&2
  exit 1
fi
