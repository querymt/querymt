#!/usr/bin/env bash
set -euo pipefail

[[ $# == 1 && -n $1 ]] || { echo 'Usage: fixture.sh DIR' >&2; exit 1; }
mkdir -p -- "$1"
cd -- "$1"
if [[ -n $(ls -A) ]]; then
    echo 'Fixture directory must be empty' >&2
    exit 1
fi
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
mkdir src test build
cat > package.json <<'EOF'
{
  "name": "textkit",
  "version": "1.0.0",
  "private": true,
  "type": "module",
  "scripts": { "test": "node --test" }
}
EOF
cat > src/wrap.js <<'EOF'
export function wrap(text, width) {
  const lines = [];
  let line = '';
  for (const word of text.match(/\S+/g) ?? []) {
    if (line && line.length + 1 + word.length > width) {
      lines.push(line);
      line = '';
    }
    line = line ? `${line} ${word}` : word;
  }
  if (line) lines.push(line);
  return lines.join('\n');
}
EOF
cat > test/wrap.test.js <<'EOF'
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { wrap } from '../src/wrap.js';

test('fits words on each line', () => {
  assert.equal(wrap('one two three', 7), 'one two\nthree');
});
test('normalizes whitespace', () => {
  assert.equal(wrap('  red\tblue  ', 8), 'red blue');
  assert.equal(wrap('  ', 8), '');
});
test('splits a word longer than width', () => {
  assert.equal(wrap('elephant', 3), 'ele\npha\nnt');
});
EOF
cat > README.md <<'EOF'
# textkit

`wrap(text, width)` wraps whitespace-separated words into lines at most `width`
characters long. `width` is a positive integer. Words longer than the width are
split; whitespace between words is normalized to a space or a line break.

Run `npm test` (no dependencies to install).
EOF
printf 'generated fixture output\n' > build/generated.txt
printf '.agents/\n' > .gitignore

git init --quiet --initial-branch=main --object-format=sha1 --template=''
git add -- .
GIT_AUTHOR_NAME='Textkit Fixture' GIT_AUTHOR_EMAIL='fixture@example.invalid' \
GIT_COMMITTER_NAME='Textkit Fixture' GIT_COMMITTER_EMAIL='fixture@example.invalid' \
GIT_AUTHOR_DATE='2000-01-01T00:00:00Z' GIT_COMMITTER_DATE='2000-01-01T00:00:00Z' \
    git -c commit.gpgSign=false commit --quiet -m 'Add textkit fixture'
