#!/usr/bin/env bash
# Install a pre-commit hook that enforces the demo-rule scan locally.
# Usage: bash scripts/install-hooks.sh
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

HOOK=.git/hooks/pre-commit
{
  echo '#!/usr/bin/env bash'
  echo '# Installed by scripts/install-hooks.sh — demo-rule scan on commit.'
  echo 'set -euo pipefail'
  echo 'cd "$(git rev-parse --show-toplevel)"'
  echo 'if command -v gitleaks >/dev/null 2>&1; then'
  echo '  gitleaks protect --staged --no-banner --redact -c .gitleaks.toml'
  echo 'fi'
  echo 'bash scripts/scan.sh'
} > "$HOOK"
chmod +x "$HOOK"
echo "Installed $HOOK"
