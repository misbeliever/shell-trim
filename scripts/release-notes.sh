#!/bin/sh
# Prints the section of CHANGELOG.md for a release tag, its title first. Fails if the tag is
# not the version in Cargo.toml or if there is nothing to say about it.
set -eu

tag=${1:?usage: release-notes.sh <tag>}
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
if [ "$tag" != "v$version" ]; then
  echo "error: the tag is $tag, but Cargo.toml has version $version" >&2
  exit 1
fi

section=$(awk -v prefix="## $tag" '
  BEGIN { len = length(prefix) }
  !found && substr($0, 1, len) == prefix && (length($0) == len || substr($0, len + 1, 1) == " ") {
    found = 1
    print substr($0, 4)
    next
  }
  found && /^## / { exit }
  found { print }
' CHANGELOG.md)
if [ -z "$(printf '%s\n' "$section" | tail -n +2 | tr -d '[:space:]')" ]; then
  echo "error: CHANGELOG.md has no notes under '## $tag'" >&2
  exit 1
fi
printf '%s\n' "$section"
