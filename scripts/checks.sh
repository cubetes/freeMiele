#!/usr/bin/env bash
# The one gate for people, agents and CI. Never weaken a check to make it pass.
set -euo pipefail
cd "$(dirname "$0")/.."

# The desktop app builds on macOS, on Windows, and on Linux when Tauri's libraries are there.
skip=""
case "$(uname)" in
  Darwin | MINGW* | MSYS* | CYGWIN*) ;;
  *)
    if ! pkg-config --exists webkit2gtk-4.1 2>/dev/null; then
      if [[ "$(uname)" == Linux && -n "${CI:-}" ]]; then
        echo "CI must build the desktop app, but Tauri's system libraries are missing: check the apt step in ci.yml." >&2
        exit 1
      fi
      skip="--exclude freemiele-app"
      echo "Skipping the desktop app: Tauri's system libraries are missing (see CONTRIBUTING)."
    fi
    ;;
esac

cargo fmt --all --check
cargo test --workspace $skip

# A missing golden file is written by the tests and would pass silently. Fail if any file
# there was created or changed. An update that is committed leaves it clean, so it passes.
if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "Not a git checkout: golden-file check skipped."
elif [[ -n "$(git status --porcelain -- fixtures/golden)" ]]; then
  echo "Golden files changed or appeared: run the tests with UPDATE_GOLDEN=1 locally, check the diff, and commit them." >&2
  exit 1
fi

cargo clippy --workspace $skip --all-targets -- -D warnings

# Real serial numbers live only in git-ignored fixtures/*.json on the owner's machine.
fab() { grep -ho '"fabNumber" *: *"[0-9]*"' /dev/null "$@" 2>/dev/null | grep -o '[0-9]\{6,\}' | sort -u || true; }
serials=$(comm -23 <(fab $(ls fixtures/*.json | grep -v '\.sample\.json$')) <(fab fixtures/*.sample.json))
for s in $serials; do
  if git grep -qF "$s" || git ls-files --others --exclude-standard -z | xargs -0 grep -lF "$s" 2>/dev/null | grep -q .; then
    echo "A real serial number is in a file git would publish." >&2
    exit 1
  fi
done

echo "ALL CHECKS PASSED"
