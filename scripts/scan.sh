#!/usr/bin/env bash
# Demo-rule scanner for this public repo.
#
# Checks every tracked file plus every untracked (non-ignored) file for:
#   secret    secret-like tokens (GitHub/Slack/OpenAI tokens, private keys)
#   network   private/internal network addresses (RFC1918, CGNAT, *.ts.net)
#   localpath local file paths / machine-specific paths
#   email     email addresses
#   personal  personal markers
#
# Exemptions live in scripts/scan-allow.txt: one line each,
#   <file-prefix> <pattern-name>
# meaning files whose repo-relative path starts with <file-prefix> are not
# checked against <pattern-name>.
#
# Prints file:line:content for each violation. Exit 0 = clean, 1 = violations.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

ALLOW_FILE="scripts/scan-allow.txt"

PATTERN_NAMES=(secret network localpath email personal)
PATTERN_SECRET='ghp_[A-Za-z0-9]{20,}|gho_|github_pat_|xox[baprs]-[A-Za-z0-9-]{10,}|sk-[A-Za-z0-9]{16,}|-----BEGIN [A-Z ]*PRIVATE KEY-----'
PATTERN_NETWORK='10\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[0-9][0-9]|12[0-7])\.|[a-z0-9-]+\.ts\.net'
PATTERN_LOCALPATH='C:\\|C:/Users|/home/[a-z]|/c/Users|AppData'
PATTERN_EMAIL='[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'
PATTERN_PERSONAL='Hanna|Stratum Analysis|DARK-?CITADEL'

# is_allowed <file> <pattern-name> — true if the allowlist exempts it.
is_allowed() {
  local file="$1" pattern="$2"
  [ -f "$ALLOW_FILE" ] || return 1
  local line prefix name
  while read -r prefix name _; do
    # Tolerate CRLF checkouts (core.autocrlf on Windows): strip a trailing CR.
    prefix="${prefix%$'\r'}"
    name="${name%$'\r'}"
    [ -n "${prefix:-}" ] || continue
    case "$prefix" in '#'*) continue ;; esac
    if [ "$name" = "$pattern" ]; then
      case "$file" in "$prefix"*) return 0 ;; esac
    fi
  done < "$ALLOW_FILE"
  return 1
}

files=()
while IFS= read -r f; do
  files+=("$f")
done < <( { git ls-files; git ls-files --others --exclude-standard; } | sort -u )

violations=0
for file in "${files[@]}"; do
  for i in "${!PATTERN_NAMES[@]}"; do
    name="${PATTERN_NAMES[$i]}"
    if is_allowed "$file" "$name"; then
      continue
    fi
    varname="PATTERN_$(printf '%s' "$name" | tr '[:lower:]' '[:upper:]')"
    pattern="${!varname}"
    matches="$(grep -inEI "$pattern" -- "$file" || true)"
    if [ -n "$matches" ]; then
      while IFS= read -r line; do
        printf '%s:%s\n' "$file" "$line"
      done <<< "$matches"
      violations=$((violations + 1))
    fi
  done
done

if [ "$violations" -gt 0 ]; then
  echo "scan: FAIL — $violations file(s) with demo-rule violations" >&2
  exit 1
fi
echo "scan: OK — no violations"
